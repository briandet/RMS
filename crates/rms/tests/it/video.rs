//! Video files: their own library, and playing one to a sync group where a browser shows
//! the picture and a Squeezebox plays the sound (`docs/video.md`).

use crate::browser_player::{command, get, recv, send, wait_player, Browser};
use crate::common::*;
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;

/// A short video with sound: `codec` for the picture, a keyframe every two seconds.
fn make_video(path: &Path, codec: &str, secs: u32) {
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

async fn patch_settings(http: u16, body: Value) -> Value {
    tokio::task::spawn_blocking(move || {
        let (code, text) = http_json(http, "PATCH", "/api/v1/settings", Some(&body.to_string()));
        assert_eq!(code, 200, "{body}: {text}");
        serde_json::from_str(&text).unwrap()
    })
    .await
    .unwrap()
}

async fn bytes(http: u16, path: &str) -> (u16, String, Vec<u8>) {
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
fn probe_stream(data: &[u8]) -> (String, String, f64) {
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
