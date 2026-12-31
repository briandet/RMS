//! Video files: their own library, and playing one to a sync group where a browser shows
//! the picture and a Squeezebox plays the sound (`docs/video.md`).

use crate::browser_player::{command, get, recv, send, wait_player, Browser};
use crate::common::*;
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;

/// A short video with sound: `codec` for the picture, a keyframe every two seconds.
pub(crate) fn make_video(path: &Path, codec: &str, secs: u32) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let out = std::process::Command::new("ffmpeg")
        .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i"])
        .arg(format!("testsrc=duration={secs}:size=320x240:rate=25"))
        .args(["-f", "lavfi", "-i"])
        .arg(format!("sine=frequency=440:duration={secs}"))
        .args(["-c:v", codec, "-pix_fmt", "yuv420p", "-g", "50"])
        .args(["-c:a", "aac", "-shortest"])
        .arg(path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

pub(crate) async fn patch_settings(http: u16, body: Value) -> Value {
    tokio::task::spawn_blocking(move || {
        let (code, text) = http_json(http, "PATCH", "/api/v1/settings", Some(&body.to_string()));
        assert_eq!(code, 200, "{body}: {text}");
        serde_json::from_str(&text).unwrap()
    })
    .await
    .unwrap()
}

pub(crate) async fn bytes(http: u16, path: &str) -> (u16, String, Vec<u8>) {
    let path = path.to_string();
    tokio::task::spawn_blocking(move || http_bytes(http, &path))
        .await
        .unwrap()
}

/// The top-level boxes of an MP4 (their four-letter types, in order).
fn mp4_boxes(data: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 8 <= data.len() {
        let size = u32::from_be_bytes(data[i..i + 4].try_into().unwrap()) as usize;
        out.push(String::from_utf8_lossy(&data[i + 4..i + 8]).to_string());
        if size < 8 {
            break;
        }
        i += size;
    }
    out
}

/// What ffprobe says of a stream's bytes: (codec of the picture, of the sound, seconds).
pub(crate) fn probe_stream(data: &[u8]) -> (String, String, f64) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("stream.mp4");
    std::fs::write(&file, data).unwrap();
    let out = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_streams",
            "-show_format",
        ])
        .arg(&file)
        .output()
        .unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let codec = |kind: &str| {
        v["streams"]
            .as_array()
            .and_then(|s| s.iter().find(|s| s["codec_type"] == kind))
            .and_then(|s| s["codec_name"].as_str())
            .unwrap_or_default()
            .to_string()
    };
    let secs = v["format"]["duration"]
        .as_str()
        .and_then(|d| d.parse().ok())
        .unwrap_or(0.0);
    (codec("video"), codec("audio"), secs)
}

#[tokio::test(flavor = "multi_thread")]
async fn videos_have_their_own_library_and_play_to_a_sync_group() {
    need_ffmpeg!();
    let dir = tempfile::tempdir().unwrap();
    let music = dir.path().join("music");
    let videos = dir.path().join("videos");
    std::fs::create_dir_all(&music).unwrap();
    make_video(&videos.join("Films/Clip One.mkv"), "libx264", 8);
    make_video(&videos.join("Shows/Season 1/Episode.2.avi"), "mpeg4", 5);
    // not videos: left alone
    std::fs::write(videos.join("Films/notes.txt"), "x").unwrap();
    std::fs::write(videos.join("Films/broken.mkv"), "not a video").unwrap();

    let server = start_server(&music);
    let http = server.http;
    // nothing until the video folders are set
    let list = get(http, "/api/v1/videos").await;
    assert_eq!(list["configured"], false);
    assert_eq!(list["total"], 0);
    let set = patch_settings(http, json!({"video_dirs": [videos.to_str().unwrap()]})).await;
    assert_eq!(set["video_dirs"], json!([videos.to_str().unwrap()]));
    assert_eq!(set["video_transcode"], "auto");
    let mut list = Value::Null;
    for _ in 0..100 {
        list = get(http, "/api/v1/videos").await;
        if list["total"] == 2 && list["scanning"] == false {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(list["total"], 2, "{list}");
    assert_eq!(list["configured"], true);
    assert_eq!(list["folders"], json!(["Films", "Shows"]));
    assert_eq!(list["videos"], json!([]));
    // the music library has none of it
    assert_eq!(get(http, "/api/v1/server").await["library"]["tracks"], 0);

    let films = get(http, "/api/v1/videos?folder=Films").await;
    let clip = films["videos"][0].clone();
    assert_eq!(films["videos"].as_array().unwrap().len(), 1, "{films}");
    assert_eq!(clip["title"], "Clip One");
    assert_eq!(clip["folder"], "Films");
    assert_eq!(clip["video_codec"], "h264");
    assert_eq!(clip["audio_codec"], "aac");
    assert_eq!(
        (&clip["width"], &clip["height"]),
        (&json!(320), &json!(240))
    );
    let secs = clip["duration"].as_f64().unwrap();
    assert!((7.5..8.5).contains(&secs), "{secs}");
    let clip_id = clip["id"].as_i64().unwrap();
    assert_eq!(get(http, &format!("/api/v1/videos/{clip_id}")).await, clip);
    let found = get(http, "/api/v1/videos?q=season%20epi").await;
    assert_eq!(found["videos"][0]["title"], "Episode 2");
    assert_eq!(found["videos"][0]["folder"], "Shows/Season 1");
    let episode_id = found["videos"][0]["id"].as_i64().unwrap();

    // its poster, also under the name artwork is asked for at a size
    let art = clip["artwork"].as_str().unwrap();
    for path in [format!("/{art}"), format!("/{art}_500x500_o")] {
        let (code, head, jpeg) = bytes(http, &path).await;
        assert_eq!(code, 200, "{path}");
        assert!(head.to_lowercase().contains("image/jpeg"), "{head}");
        assert_eq!(&jpeg[..2], &[0xff, 0xd8], "{path}");
    }

    // a browser that shows videos, in a sync group with a Squeezebox
    let url = format!(
        "ws://127.0.0.1:{http}/api/v1/browser-player?id=tv&name=TV&formats=flc,mp3&video=1"
    );
    let (ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
    let mut b = Browser {
        ws,
        skipped: Vec::new(),
    };
    let id = recv(&mut b, "welcome").await["player"]
        .as_str()
        .unwrap()
        .to_string();
    wait_player(http, &id, "connected", |p| p["connected"] == true).await;
    let mut sb = tokio::task::block_in_place(|| {
        let mut p = FakePlayer::connect(server.slim);
        p.expect(b"audg", Duration::from_secs(5));
        p
    });
    wait_player(http, MAC_S, "squeezebox", |p| p["connected"] == true).await;
    command(http, &id, json!({"command": "sync", "with": MAC_S})).await;

    let r = command(
        http,
        MAC_S,
        json!({"command": "enqueue", "item": {"type": "video", "id": clip_id}}),
    )
    .await;
    assert_eq!(r["count"], 1);
    // the browser is told to load the stream with the picture; the Squeezebox gets FLAC
    let load = recv(&mut b, "load").await;
    assert_eq!(load["format"], "mp4v", "{load}");
    assert_eq!(load["autostart"], false);
    let strm = tokio::task::block_in_place(|| sb.expect_strm(b's', Duration::from_secs(5)));
    assert_eq!(strm[2], b'f', "the Squeezebox's format");
    let (code, head, video) = bytes(http, load["url"].as_str().unwrap()).await;
    assert_eq!(code, 200);
    assert!(head.to_lowercase().contains("video/mp4"), "{head}");
    let boxes = mp4_boxes(&video);
    assert_eq!(&boxes[..2], ["ftyp", "moov"], "{boxes:?}");
    assert!(boxes.iter().any(|b| b == "moof"), "{boxes:?}");
    let (picture, sound, secs) = probe_stream(&video);
    assert_eq!((picture.as_str(), sound.as_str()), ("h264", "aac"));
    assert!((7.5..8.5).contains(&secs), "{secs}");
    let audio = tokio::task::block_in_place(|| fetch_stream(http, &strm));
    assert_eq!(&audio[..4], b"fLaC");

    // the queue shows it as a video, with its poster
    let queue = get(http, &format!("/api/v1/players/{MAC_S}/queue")).await;
    let item = &queue["items"][0];
    assert_eq!(item["title"], "Clip One", "{queue}");
    assert_eq!(item["format"], "vid");
    assert_eq!(item["artwork"], art);
    let d = item["duration"].as_f64().unwrap();
    assert!((7.5..8.5).contains(&d), "{d}");

    // they start together
    tokio::task::block_in_place(|| {
        sb.stat(b"STMc", 0);
        sb.stat(b"STMl", 0);
    });
    send(&mut b, json!({"type": "ready"})).await;
    recv(&mut b, "resume").await;
    tokio::task::block_in_place(|| sb.expect_strm(b'u', Duration::from_secs(5)));
    send(&mut b, json!({"type": "started"})).await;
    tokio::task::block_in_place(|| sb.stat(b"STMs", 0));
    wait_player(http, MAC_S, "playing", |p| p["mode"] == "play").await;

    // a seek in a copied picture goes to the keyframe before (every 2 s): both streams
    // start there
    command(http, MAC_S, json!({"command": "seek", "position": 5.0})).await;
    let load = recv(&mut b, "load").await;
    assert_eq!(load["format"], "mp4v");
    let strm = tokio::task::block_in_place(|| sb.expect_strm(b's', Duration::from_secs(5)));
    let (_, _, video) = bytes(http, load["url"].as_str().unwrap()).await;
    let (picture, _, secs) = probe_stream(&video);
    assert_eq!(picture, "h264");
    assert!(
        (3.5..4.5).contains(&secs),
        "from the keyframe at 4 s: {secs} s left"
    );
    let audio = tokio::task::block_in_place(|| fetch_stream(http, &strm));
    assert_eq!(&audio[..4], b"fLaC");

    // a picture that isn't H.264 is converted; a folder plays as its videos
    let r = command(
        http,
        MAC_S,
        json!({"command": "enqueue", "item": {"type": "videos", "folder": "Shows"}}),
    )
    .await;
    assert_eq!(r["count"], 1);
    let load = recv(&mut b, "load").await;
    assert_eq!(load["format"], "mp4v");
    tokio::task::block_in_place(|| sb.expect_strm(b's', Duration::from_secs(5)));
    let (_, _, video) = bytes(http, load["url"].as_str().unwrap()).await;
    let (picture, sound, _) = probe_stream(&video);
    assert_eq!((picture.as_str(), sound.as_str()), ("h264", "aac"));
    let _ = episode_id;

    // a file that goes is forgotten by the next scan
    std::fs::remove_file(videos.join("Shows/Season 1/Episode.2.avi")).unwrap();
    let done = tokio::task::spawn_blocking(move || {
        let (code, text) = http_json(http, "POST", "/api/v1/videos/rescan", None);
        assert_eq!(code, 200, "{text}");
        serde_json::from_str::<Value>(&text).unwrap()
    })
    .await
    .unwrap();
    assert_eq!(done, json!({"found": 1, "updated": 0, "removed": 1}));
    assert_eq!(
        get(http, "/api/v1/videos").await["folders"],
        json!(["Films"])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_player_without_a_screen_plays_a_videos_sound() {
    need_ffmpeg!();
    let dir = tempfile::tempdir().unwrap();
    let music = dir.path().join("music");
    let videos = dir.path().join("videos");
    std::fs::create_dir_all(&music).unwrap();
    make_video(&videos.join("Clip.mp4"), "libx264", 3);
    let server = start_server(&music);
    let http = server.http;
    let mut sb = tokio::task::block_in_place(|| {
        let mut p = FakePlayer::connect(server.slim);
        p.expect(b"audg", Duration::from_secs(5));
        p
    });
    wait_player(http, MAC_S, "squeezebox", |p| p["connected"] == true).await;
    // by URL, without a video library: probed when played
    let url = format!("file://{}", videos.join("Clip.mp4").display());
    let r = command(
        http,
        MAC_S,
        json!({"command": "enqueue", "item": {"type": "url", "url": url}}),
    )
    .await;
    assert_eq!(r["count"], 1);
    let strm = tokio::task::block_in_place(|| sb.expect_strm(b's', Duration::from_secs(5)));
    assert_eq!(strm[2], b'f');
    let audio = tokio::task::block_in_place(|| fetch_stream(http, &strm));
    assert_eq!(&audio[..4], b"fLaC");
    let queue = get(http, &format!("/api/v1/players/{MAC_S}/queue")).await;
    assert_eq!(queue["items"][0]["title"], "Clip");
    assert_eq!(queue["items"][0]["format"], "vid");
}

pub(crate) const SUBTITLES: &str = "1\n00:00:01,000 --> 00:00:03,000\nFirst line\n\n\
                         2\n00:00:41,000 --> 00:00:43,000\nForty-one\n";

/// `PATCH /api/v1/videos/{id}`: (status, body).
pub(crate) async fn patch_video(http: u16, id: i64, body: Value) -> (u16, Value) {
    tokio::task::spawn_blocking(move || {
        let path = format!("/api/v1/videos/{id}");
        let (code, text) = http_json(http, "PATCH", &path, Some(&body.to_string()));
        (code, serde_json::from_str(&text).unwrap_or(Value::Null))
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn subtitles_and_going_on_where_a_video_was_stopped() {
    need_ffmpeg!();
    let dir = tempfile::tempdir().unwrap();
    let music = dir.path().join("music");
    let videos = dir.path().join("videos");
    std::fs::create_dir_all(&music).unwrap();
    // a minute of video with English subtitles in it, and German ones next to it
    let plain = dir.path().join("plain.mkv");
    make_video(&plain, "libx264", 60);
    let srt = dir.path().join("subs.srt");
    std::fs::write(&srt, SUBTITLES).unwrap();
    std::fs::create_dir_all(&videos).unwrap();
    let out = std::process::Command::new("ffmpeg")
        .args(["-y", "-loglevel", "error", "-i"])
        .arg(&plain)
        .arg("-i")
        .arg(&srt)
        .args(["-map", "0", "-map", "1", "-c", "copy", "-c:s", "srt"])
        .args(["-metadata:s:s:0", "language=eng"])
        .arg(videos.join("Film.mkv"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::write(
        videos.join("Film.de.srt"),
        SUBTITLES.replace("First line", "Erste Zeile"),
    )
    .unwrap();
    std::fs::write(videos.join("Film 2.srt"), SUBTITLES).unwrap();

    let server = start_server(&music);
    let http = server.http;
    patch_settings(http, json!({"video_dirs": [videos.to_str().unwrap()]})).await;
    let mut list = Value::Null;
    for _ in 0..100 {
        list = get(http, "/api/v1/videos").await;
        if list["total"] == 1 && list["scanning"] == false {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let film = &list["videos"][0];
    let id = film["id"].as_i64().unwrap();
    assert_eq!(
        film["subtitles"],
        json!([
            {"id": "s0", "label": "English", "language": "en"},
            {"id": "f:de.srt", "label": "German", "language": "de"},
        ]),
        "{film}"
    );
    // none is shown until one is chosen, or the settings name a language
    assert_eq!(film.get("subtitle"), None);
    assert_eq!(film["watched"], false);
    assert_eq!(film.get("position"), None);

    // a track as WebVTT, timed for a stream that starts 40 seconds in
    let (code, head, vtt) = bytes(
        http,
        &format!("/api/v1/videos/{id}/subtitles?track=s0&offset=40"),
    )
    .await;
    let vtt = String::from_utf8(vtt).unwrap();
    assert_eq!(code, 200, "{vtt}");
    assert!(head.to_lowercase().contains("text/vtt"), "{head}");
    assert!(vtt.starts_with("WEBVTT"), "{vtt}");
    assert!(
        vtt.contains("00:00:01.000 --> 00:00:03.000\nForty-one"),
        "{vtt}"
    );
    assert!(!vtt.contains("First line"), "{vtt}");
    let (_, _, de) = bytes(
        http,
        &format!("/api/v1/videos/{id}/subtitles?track=f%3Ade.srt"),
    )
    .await;
    let de = String::from_utf8(de).unwrap();
    assert!(
        de.contains("00:00:01.000 --> 00:00:03.000\nErste Zeile"),
        "{de}"
    );
    let (code, _, _) = bytes(http, &format!("/api/v1/videos/{id}/subtitles?track=s7")).await;
    assert_eq!(code, 404);

    // the language of the settings, then the track chosen for the video
    let set = patch_settings(http, json!({"video_subtitles": "de"})).await;
    assert_eq!(set["video_subtitles"], "de");
    let film = get(http, &format!("/api/v1/videos/{id}")).await;
    assert_eq!(film["subtitle"], "f:de.srt");
    let (code, film) = patch_video(http, id, json!({"subtitle": "s0"})).await;
    assert_eq!((code, &film["subtitle"]), (200, &json!("s0")));
    let (_, film) = patch_video(http, id, json!({"subtitle": ""})).await;
    assert_eq!(film.get("subtitle"), None);
    let (_, film) = patch_video(http, id, json!({"subtitle": "auto"})).await;
    assert_eq!(film["subtitle"], "f:de.srt");
    assert_eq!(
        patch_video(http, id, json!({"subtitle": "s9"})).await.0,
        400
    );
    patch_video(http, id, json!({"subtitle": "s0"})).await;

    // a browser is told the subtitles with the video
    let url = format!(
        "ws://127.0.0.1:{http}/api/v1/browser-player?id=tv&name=TV&formats=flc,mp3&video=1"
    );
    let (ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
    let mut b = Browser {
        ws,
        skipped: Vec::new(),
    };
    let player = recv(&mut b, "welcome").await["player"]
        .as_str()
        .unwrap()
        .to_string();
    wait_player(http, &player, "connected", |p| p["connected"] == true).await;
    let play = |item: Value| {
        let player = player.clone();
        async move { command(http, &player, json!({"command": "enqueue", "item": item})).await }
    };
    play(json!({"type": "video", "id": id})).await;
    let load = recv(&mut b, "load").await;
    assert_eq!(load["format"], "mp4v", "{load}");
    let subs = &load["subtitles"];
    assert_eq!(subs["video"], id, "{load}");
    assert_eq!(subs["active"], "s0");
    assert_eq!(subs["tracks"].as_array().unwrap().len(), 2);
    assert_eq!(
        subs["tracks"][0],
        json!({"id": "s0", "label": "English", "language": "en",
               "url": format!("api/v1/videos/{id}/subtitles?track=s0&offset=0.000")})
    );
    let (code, _, _) = bytes(
        http,
        &format!("/{}", subs["tracks"][1]["url"].as_str().unwrap()),
    )
    .await;
    assert_eq!(code, 200);
    send(&mut b, json!({"type": "started"})).await;
    wait_player(http, &player, "playing", |p| p["mode"] == "play").await;

    // another track while it plays: loaded again where it is
    patch_video(http, id, json!({"subtitle": "f:de.srt"})).await;
    let load = recv(&mut b, "load").await;
    assert_eq!(load["subtitles"]["active"], "f:de.srt", "{load}");
    send(&mut b, json!({"type": "started"})).await;

    // stopped 45 seconds in: playing it goes on a little before (at 42), from the keyframe
    // before that (there is one every 2 s; the file's clock starts a moment before 0)
    let (_, film) = patch_video(http, id, json!({"position": 45})).await;
    assert_eq!(film["position"], 42.0, "{film}");
    play(json!({"type": "video", "id": id})).await;
    let load = recv(&mut b, "load").await;
    let from = |load: &Value| {
        load["subtitles"]["tracks"][0]["url"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let offset: f64 = from(&load)
        .rsplit_once("offset=")
        .unwrap()
        .1
        .parse()
        .unwrap();
    assert!((40.0..40.1).contains(&offset), "{load}");
    let (_, _, video) = bytes(http, load["url"].as_str().unwrap()).await;
    let (picture, _, secs) = probe_stream(&video);
    assert_eq!(picture, "h264");
    assert!((19.0..21.0).contains(&secs), "{secs} s left of 60 from 40");
    let np = get(http, &format!("/api/v1/players/{player}")).await;
    assert!(np["elapsed"].as_f64().unwrap() >= 40.0, "{np}");
    // or from the beginning when asked
    play(json!({"type": "video", "id": id, "restart": true})).await;
    let load = recv(&mut b, "load").await;
    assert!(from(&load).ends_with("offset=0.000"), "{load}");

    // watched: nothing to go on from
    let (_, film) = patch_video(http, id, json!({"watched": true})).await;
    assert_eq!(film["watched"], true);
    assert_eq!(film.get("position"), None);
    let (_, film) = patch_video(http, id, json!({"watched": false})).await;
    assert_eq!(film["watched"], false);
    assert_eq!(patch_video(http, id, json!({"position": -1})).await.0, 400);

    // what converts pictures: found out by trying, software where there is no GPU for it
    let set = patch_settings(http, json!({"video_encoder": "software"})).await;
    assert_eq!(set["video_encoder"], "software");
    let mut used = Value::Null;
    for _ in 0..100 {
        used = get(http, "/api/v1/settings").await["video_encoder_used"].clone();
        if used != "" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(used, "libx264");
    let (code, _) = tokio::task::spawn_blocking(move || {
        http_json(
            http,
            "PATCH",
            "/api/v1/settings",
            Some(r#"{"video_encoder": "fast"}"#),
        )
    })
    .await
    .unwrap();
    assert_eq!(code, 400);
}

/// The next `strm` that starts (`s`) or unpauses (`u`) the player.
fn next_start_or_unpause(p: &mut FakePlayer) -> u8 {
    loop {
        let strm = p.expect(b"strm", Duration::from_secs(5));
        if matches!(strm[0], b's' | b'u') {
            return strm[0];
        }
    }
}

/// A paused player holds what it was sent: playing on unpauses it, also when the whole
/// track has been sent (the last of a queue), rather than sending it again from where it
/// was.  Only when the player was stopped while paused (a seek) is the stream started
/// again.
#[tokio::test(flavor = "multi_thread")]
async fn a_paused_player_is_unpaused_not_sent_the_track_again() {
    need_ffmpeg!();
    let dir = tempfile::tempdir().unwrap();
    let music = dir.path().join("music");
    make_audio(&music.join("One.flac"), 1, &[("title", "One")]);
    let server = start_server(&music);
    let http = server.http;
    for _ in 0..100 {
        if get(http, "/api/v1/server").await["library"]["tracks"] == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mut sb = tokio::task::block_in_place(|| {
        let mut p = FakePlayer::connect(server.slim);
        p.expect(b"audg", Duration::from_secs(5));
        p
    });
    wait_player(http, MAC_S, "squeezebox", |p| p["connected"] == true).await;
    command(
        http,
        MAC_S,
        json!({"command": "enqueue", "item": {"type": "track", "id": 1}}),
    )
    .await;
    // the whole track is fetched and decoded: nothing is left to stream
    tokio::task::block_in_place(|| {
        let strm = sb.expect_strm(b's', Duration::from_secs(5));
        fetch_stream(http, &strm);
        sb.stat(b"STMc", 0);
        sb.stat(b"STMs", 0);
        sb.stat(b"STMd", 500);
    });
    // (playing, no longer getting ready to)
    wait_player(http, MAC_S, "playing", |p| {
        p["mode"] == "play" && p["elapsed"].as_f64().is_some_and(|e| e >= 0.5)
    })
    .await;

    command(http, MAC_S, json!({"command": "pause"})).await;
    tokio::task::block_in_place(|| {
        sb.expect_strm(b'p', Duration::from_secs(5));
        sb.stat(b"STMp", 600);
    });
    wait_player(http, MAC_S, "paused", |p| p["mode"] == "pause").await;
    command(http, MAC_S, json!({"command": "play"})).await;
    let how = tokio::task::block_in_place(|| next_start_or_unpause(&mut sb));
    assert_eq!(how as char, 'u', "unpaused, with what it holds");
    tokio::task::block_in_place(|| sb.stat(b"STMr", 600));
    wait_player(http, MAC_S, "playing again", |p| p["mode"] == "play").await;

    // a seek while paused stops the player: playing on starts the stream there
    command(http, MAC_S, json!({"command": "pause"})).await;
    tokio::task::block_in_place(|| {
        sb.expect_strm(b'p', Duration::from_secs(5));
        sb.stat(b"STMp", 700);
    });
    wait_player(http, MAC_S, "paused again", |p| p["mode"] == "pause").await;
    command(http, MAC_S, json!({"command": "seek", "position": 1.0})).await;
    command(http, MAC_S, json!({"command": "play"})).await;
    let how = tokio::task::block_in_place(|| next_start_or_unpause(&mut sb));
    assert_eq!(how as char, 's', "started again at the new position");
}
