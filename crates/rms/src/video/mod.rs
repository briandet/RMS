//! Video files: their library (apart from the music), and how they play.  See
//! `docs/video.md`.
//!
//! A video is a queue entry like a track.  Opening it ([`crate::stream::open_song`]) makes
//! its sound a stream like any converted music file's, for players that only play audio,
//! and a second stream with the picture ([`stream_args`]: H.264 and AAC in fragmented MP4)
//! for the players that show video ([`shows`]): a Chromecast with a screen, a web browser.
//! Both start at the same moment of the file, so the group's sync keeps them together.

pub mod encoder;
pub mod subtitles;
pub mod watching;

use crate::player::song::{TrackInfo, VideoInfo};
use crate::player::Player;
use crate::server::Server;
use parking_lot::Mutex;
use rms_library::Video;
use slimproto::MacAddress;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use tracing::{debug, info, warn};

/// File extensions taken as video.
pub const EXTENSIONS: &[&str] = &[
    "mkv", "mp4", "m4v", "mov", "webm", "avi", "mpg", "mpeg", "ts", "m2ts", "wmv", "flv", "ogv",
];
/// Content type of a video in the queue: nothing plays it as it is.
pub const CONTENT_TYPE: &str = "vid";
/// Format code of the stream with the picture in it.
pub const STREAM_FORMAT: &str = "mp4v";

pub const DEFAULT_MAX_HEIGHT: i64 = 1080;
pub const DEFAULT_QUALITY: i64 = 21;

/// Browser players that show video (they said so when they connected).
static BROWSERS: LazyLock<Mutex<HashSet<MacAddress>>> = LazyLock::new(Default::default);

/// A browser player connected, showing video or not.
pub fn note_browser(mac: MacAddress, video: bool) {
    let mut b = BROWSERS.lock();
    if video {
        b.insert(mac);
    } else {
        b.remove(&mac);
    }
}

/// Whether `player` shows video: a Chromecast with a screen, or a browser that does.
/// Every other player gets a video's sound.
pub fn shows(player: &Player) -> bool {
    if BROWSERS.lock().contains(&player.id) {
        return player.state.lock().caps.model == "browser";
    }
    crate::viz::screen(&player.id) == Some(Some(true))
}

pub fn is_video_path(path: &Path) -> bool {
    EXTENSIONS.contains(&crate::util::extension(path).as_str())
}

fn ffprobe_path() -> String {
    if let Ok(p) = std::env::var("RMS_FFPROBE") {
        return p;
    }
    let ffmpeg = crate::server::ffmpeg_path();
    match ffmpeg.strip_suffix("ffmpeg") {
        Some(dir) => format!("{dir}ffprobe"),
        None => "ffprobe".into(),
    }
}

/// What `ffprobe` says of a file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Probe {
    pub duration: Option<f64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub video_codec: Option<String>,
    pub pix_fmt: Option<String>,
    pub audio_codec: Option<String>,
    pub start_time: f64,
    /// Seconds its frames are reordered over (`has_b_frames` frames).
    pub reorder_delay: f64,
    /// Its text subtitle tracks.
    pub subtitles: Vec<rms_library::video::SubtitleStream>,
}

/// Probe a file (blocking).  `None` when ffprobe can't read it.
pub fn probe(path: &Path) -> Option<Probe> {
    let out = Command::new(ffprobe_path())
        .args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_probe(&serde_json::from_slice(&out.stdout).ok()?)
}

fn parse_probe(v: &serde_json::Value) -> Option<Probe> {
    let num = |v: &serde_json::Value| v.as_f64().or_else(|| v.as_str()?.parse().ok());
    let streams = v["streams"].as_array()?;
    let of = |kind: &str| {
        streams.iter().find(|s| {
            // (a cover picture in a music file is a "video" stream too)
            s["codec_type"] == kind && s["disposition"]["attached_pic"].as_i64() != Some(1)
        })
    };
    let video = of("video");
    let text =
        |s: Option<&serde_json::Value>, k: &str| s.and_then(|s| s[k].as_str()).map(str::to_string);
    Some(Probe {
        duration: num(&v["format"]["duration"]).filter(|d| *d > 0.0),
        width: video.and_then(|s| s["width"].as_i64()),
        height: video.and_then(|s| s["height"].as_i64()),
        video_codec: text(video, "codec_name"),
        pix_fmt: text(video, "pix_fmt"),
        audio_codec: text(of("audio"), "codec_name"),
        start_time: num(&v["format"]["start_time"]).unwrap_or(0.0),
        reorder_delay: video.map_or(0.0, reorder_delay),
        subtitles: streams
            .iter()
            .filter(|s| s["codec_type"] == "subtitle")
            .enumerate()
            // (numbered among all subtitle streams, as ffmpeg's `0:s:<n>` counts them)
            .filter_map(|(n, s)| {
                let codec = s["codec_name"].as_str()?;
                let tag = |k: &str| {
                    s["tags"][k]
                        .as_str()
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                        .map(str::to_string)
                };
                subtitles::is_text_codec(codec).then(|| rms_library::video::SubtitleStream {
                    index: n as u32,
                    codec: codec.to_string(),
                    language: tag("language"),
                    title: tag("title"),
                    forced: s["disposition"]["forced"].as_i64() == Some(1),
                })
            })
            .collect(),
    })
}

/// How long a video stream's frames are reordered over: its `has_b_frames` frames at its
/// frame rate (`25/1`).
fn reorder_delay(stream: &serde_json::Value) -> f64 {
    let frames = stream["has_b_frames"].as_f64().unwrap_or(0.0);
    let fps = stream["avg_frame_rate"]
        .as_str()
        .and_then(|r| {
            let (n, d) = r.split_once('/')?;
            Some(n.parse::<f64>().ok()? / d.parse::<f64>().ok()?)
        })
        .filter(|f| f.is_finite() && *f >= 1.0);
    match fps {
        Some(fps) if frames > 0.0 => (frames / fps).min(0.5),
        _ => 0.0,
    }
}

fn info_of(v: &Video) -> VideoInfo {
    VideoInfo {
        codec: v.video_codec.clone(),
        pix_fmt: v.pix_fmt.clone(),
        width: v.width,
        height: v.height,
        has_audio: v.audio_codec.is_some(),
        start_time: v.start_time,
        reorder_delay: v.reorder_delay,
        id: v.id,
    }
}

/// Files played by URL that the video library doesn't have, as probed (`None`: no video).
static PROBED: LazyLock<Mutex<HashMap<String, Option<Arc<Video>>>>> =
    LazyLock::new(Default::default);

fn file_stat(path: &Path) -> Option<(i64, i64)> {
    let m = std::fs::metadata(path).ok()?;
    let mtime = m
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs() as i64);
    Some((m.len() as i64, mtime))
}

/// The video row of a file as probed now (blocking); `None` when it has no picture.
fn video_from_file(path: &Path, folder: &str) -> Option<Video> {
    let (size, mtime) = file_stat(path)?;
    let p = probe(path)?;
    p.video_codec.as_ref()?;
    let name = path.file_name()?.to_string_lossy();
    Some(Video {
        id: 0,
        url: crate::util::file_url_from_path(path),
        title: rms_library::video::title_from_file_name(&name),
        folder: folder.to_string(),
        duration: p.duration,
        width: p.width,
        height: p.height,
        video_codec: p.video_codec,
        pix_fmt: p.pix_fmt,
        audio_codec: p.audio_codec,
        start_time: p.start_time,
        reorder_delay: p.reorder_delay,
        subtitles: p.subtitles,
        size,
        mtime,
        added: crate::util::now_secs(),
        ..Default::default()
    })
}

/// The queue's metadata of `url` when it is a video: one of the video library, or a file
/// with a video extension the music library doesn't know (probed once).
pub fn track_info(server: &Server, url: &str) -> Option<TrackInfo> {
    let path = crate::util::path_from_file_url(url)?;
    if !is_video_path(&path) {
        return None;
    }
    let video = match server.library.video_by_url(url) {
        Some(v) => Arc::new(v),
        None => {
            // (the lock is let go before the file is probed)
            let known = PROBED.lock().get(url).cloned();
            if let Some(known) = known {
                known?
            } else {
                // (an .mp4 may be music)
                if server.library.track_by_url(url).is_some() {
                    return None;
                }
                let v = video_from_file(&path, "").map(Arc::new);
                PROBED.lock().insert(url.to_string(), v.clone());
                v?
            }
        }
    };
    Some(TrackInfo {
        url: url.to_string(),
        title: Some(video.title.clone()),
        content_type: CONTENT_TYPE.into(),
        secs: video.duration,
        filesize: Some(video.size as u64),
        artwork_url: (video.id > 0).then(|| thumb_path(video.id)),
        video: Some(info_of(&video)),
        ..Default::default()
    })
}

/// Server-relative path of a video's poster.
pub fn thumb_path(id: i64) -> String {
    format!("api/v1/videos/{id}/thumb")
}

// ------------------------------------------------------------------ playing

/// How a video's picture gets to the players that show it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Plan {
    /// The picture is copied as it is (else converted to H.264).
    pub copy: bool,
    /// Where in the file (seconds) the streams start: where asked, or for a copied picture
    /// the keyframe before.
    pub start: f64,
}

/// What every Chromecast and browser plays: H.264, 8-bit 4:2:0, up to 1080 lines.
fn plays_everywhere(v: &VideoInfo, max_height: i64) -> bool {
    v.codec.as_deref() == Some("h264")
        && matches!(v.pix_fmt.as_deref(), Some("yuv420p" | "yuvj420p"))
        && v.height.is_some_and(|h| h <= max_height.max(1080))
}

fn max_height(server: &Server) -> i64 {
    match server.prefs.server.get_i64("videoMaxHeight") {
        h if h >= 240 => h,
        _ => DEFAULT_MAX_HEIGHT,
    }
}

/// Decide how to stream the video at `path` from `start` seconds in (pref `videoTranscode`:
/// `auto`, `always`, `never`).  Blocking for a moment when a copied picture is sought in.
pub fn plan(server: &Server, v: &VideoInfo, path: &Path, start: f64) -> Plan {
    let copy = match server.prefs.server.get_str("videoTranscode").as_str() {
        "always" => false,
        "never" => true,
        _ => plays_everywhere(v, max_height(server)),
    };
    if !copy || start <= 0.0 {
        return Plan { copy, start };
    }
    match keyframe_before(path, start, v.start_time) {
        Some(k) => Plan { copy, start: k },
        None => {
            debug!(
                "{}: no keyframe found before {start:.1}s: converting",
                path.display()
            );
            Plan { copy: false, start }
        }
    }
}

/// How far back from a position its keyframe is looked for (seconds).
const KEYFRAME_WINDOW: f64 = 30.0;

/// The keyframe at or before `at` seconds into the file (blocking: ffprobe reads the
/// packets just before it, without decoding them).
pub fn keyframe_before(path: &Path, at: f64, start_time: f64) -> Option<f64> {
    let t = at + start_time;
    let from = (t - KEYFRAME_WINDOW).max(0.0);
    let out = Command::new(ffprobe_path())
        .args(["-v", "error", "-select_streams", "v:0"])
        .args(["-show_entries", "packet=pts_time,flags", "-of", "csv=p=0"])
        .args(["-read_intervals", &format!("{from:.3}%{:.3}", t + 0.5)])
        .arg(path)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    last_keyframe(&String::from_utf8_lossy(&out.stdout), t).map(|k| (k - start_time).max(0.0))
}

/// How far past a keyframe ffmpeg is asked to seek so that it lands on that keyframe: it
/// seeks a little before where it is asked (by the frames' reorder delay), and would
/// otherwise land on the keyframe before.
const SEEK_PAST: f64 = 0.2;

/// The latest keyframe at or before `t` in ffprobe's `pts_time,flags` lines.  None when
/// there is none, or when the next keyframe follows too closely to seek to this one (a
/// file of keyframes only).
fn last_keyframe(packets: &str, t: f64) -> Option<f64> {
    let keys: Vec<f64> = packets
        .lines()
        .filter_map(|l| {
            let mut f = l.split(',');
            let pts: f64 = f.next()?.trim().parse().ok()?;
            f.next()?.starts_with('K').then_some(pts)
        })
        .collect();
    let k = keys
        .iter()
        .copied()
        .filter(|pts| *pts <= t + 0.0005)
        .fold(None, |best: Option<f64>, pts| {
            Some(best.map_or(pts, |b| b.max(pts)))
        })?;
    let crowded = keys
        .iter()
        .any(|pts| *pts > k + 0.0005 && *pts < k + SEEK_PAST + 0.05);
    (!crowded).then_some(k)
}

/// ffmpeg arguments for the stream with the picture: H.264 (copied or converted) and AAC
/// stereo in fragmented MP4 on stdout, from `plan.start`.
pub fn stream_args(server: &Server, path: &Path, v: &VideoInfo, plan: Plan) -> Vec<String> {
    fn add(a: &mut Vec<String>, args: &[&str]) {
        a.extend(args.iter().map(|s| s.to_string()));
    }
    let mut a = Vec::new();
    add(&mut a, &["-hide_banner", "-loglevel", "error", "-nostdin"]);
    // (what converts the picture: the GPU when it can)
    let encoder = (!plan.copy).then(|| encoder::get(server));
    if let Some(e) = encoder {
        a.extend(e.input_args(&encoder::vaapi_device(server)));
    }
    let file = path.to_string_lossy();
    if plan.copy && plan.start > 0.0 {
        // The file is opened twice.  A copied picture starts at its keyframe, which ffmpeg
        // finds when asked for a moment past it (see SEEK_PAST; its timestamps are moved
        // back by as much); the sound is cut exactly at the keyframe.
        add(&mut a, &["-ss", &format!("{:.3}", plan.start + SEEK_PAST)]);
        add(
            &mut a,
            &["-itsoffset", &format!("{SEEK_PAST:.3}"), "-i", &file],
        );
        if v.has_audio {
            add(&mut a, &["-ss", &format!("{:.3}", plan.start), "-i", &file]);
            add(&mut a, &["-map", "0:v:0", "-map", "1:a:0"]);
        } else {
            add(&mut a, &["-map", "0:v:0"]);
        }
    } else {
        if plan.start > 0.0 {
            add(&mut a, &["-ss", &format!("{:.3}", plan.start)]);
        }
        add(&mut a, &["-i", &file, "-map", "0:v:0"]);
        if v.has_audio {
            add(&mut a, &["-map", "0:a:0"]);
        }
    }
    add(&mut a, &["-sn", "-dn"]);
    match encoder {
        None => {
            add(&mut a, &["-c:v", "copy"]);
            if v.codec.as_deref() == Some("hevc") {
                add(&mut a, &["-tag:v", "hvc1"]);
            }
        }
        Some(e) => {
            let quality = match server.prefs.server.get_i64("videoQuality") {
                q if (10..=40).contains(&q) => q,
                _ => DEFAULT_QUALITY,
            };
            let filter = format!(
                "scale=-2:'min({},ih)',{}",
                max_height(server),
                e.filter_tail()
            );
            add(&mut a, &["-vf", &filter]);
            a.extend(e.output_args(quality));
            // a keyframe every two seconds: a player starts and recovers quickly
            add(&mut a, &["-force_key_frames", "expr:gte(t,n_forced*2)"]);
        }
    }
    if v.has_audio {
        add(
            &mut a,
            &["-c:a", "aac", "-b:a", "192k", "-ac", "2", "-ar", "48000"],
        );
    }
    add(&mut a, &["-max_muxing_queue_size", "1024"]);
    add(
        &mut a,
        &["-movflags", "+frag_keyframe+empty_moov+default_base_moof"],
    );
    add(
        &mut a,
        &["-frag_duration", "1000000", "-f", "mp4", "pipe:1"],
    );
    a
}

/// How much later than a sound-only stream of the same video the stream with the picture
/// plays (seconds): a copied picture with B-frames starts after its frames' reorder delay,
/// and the stream's own sound with it.  The players without a screen get their sound
/// delayed by as much, so the group stays together.
pub fn sound_delay(v: &VideoInfo, plan: Plan) -> f64 {
    if plan.copy {
        v.reorder_delay
    } else {
        0.0
    }
}

// ------------------------------------------------------------------ posters

/// The poster of a video (a JPEG file in the cache folder), made on first use (blocking).
pub fn thumb(server: &Server, v: &Video) -> Option<PathBuf> {
    let dir = server.config.cache_dir().join("video-thumbs");
    let file = dir.join(format!("{}-{}-{}.jpg", v.id, v.mtime, v.size));
    if file.exists() {
        return Some(file);
    }
    std::fs::create_dir_all(&dir).ok()?;
    let path = crate::util::path_from_file_url(&v.url)?;
    // a tenth of the way in: past the titles, before anything is given away
    let at = v.duration.map_or(0.0, |d| (d / 10.0).min(300.0));
    let tmp = dir.join(format!("{}.tmp.jpg", v.id));
    let ok = Command::new(crate::server::ffmpeg_path())
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y"])
        .args(["-ss", &format!("{at:.2}")])
        .arg("-i")
        .arg(&path)
        .args([
            "-map",
            "0:v:0",
            "-frames:v",
            "1",
            "-vf",
            "scale=480:-2",
            "-q:v",
            "4",
        ])
        .args(["-f", "image2"])
        .arg(&tmp)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !ok || std::fs::rename(&tmp, &file).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return None;
    }
    Some(file)
}

// ------------------------------------------------------------------ the scan

/// What a scan of the video folders did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScanSummary {
    /// Video files found.
    pub found: usize,
    /// New or changed ones, probed and stored.
    pub updated: usize,
    /// Ones that are gone, removed.
    pub removed: usize,
}

static SCANNING: AtomicBool = AtomicBool::new(false);

pub fn is_scanning() -> bool {
    SCANNING.load(Ordering::SeqCst)
}

/// The video folders (pref `videodirs`).
pub fn dirs(server: &Server) -> Vec<String> {
    server.prefs.server.get_string_list("videodirs")
}

/// Bring the video library in line with the video folders (blocking): probe new and
/// changed files, forget those that are gone.  `None` when a scan already runs.
pub fn scan(server: &Server) -> Option<ScanSummary> {
    if SCANNING.swap(true, Ordering::SeqCst) {
        return None;
    }
    let result = scan_dirs(server, &dirs(server));
    SCANNING.store(false, Ordering::SeqCst);
    match result {
        Ok(s) => {
            if s.found > 0 || s.removed > 0 {
                info!(
                    "video library: {} videos ({} new or changed, {} removed)",
                    s.found, s.updated, s.removed
                );
            }
            PROBED.lock().clear();
            server
                .notifier
                .notify_owned(None, vec!["rescan".into(), "done".into()]);
            Some(s)
        }
        Err(e) => {
            warn!("video scan failed: {e:#}");
            Some(ScanSummary::default())
        }
    }
}

fn scan_dirs(server: &Server, dirs: &[String]) -> anyhow::Result<ScanSummary> {
    let lib = &server.library;
    let mut known = lib.video_files()?;
    let mut summary = ScanSummary::default();
    for root in dirs {
        let root = Path::new(root);
        let walk = walkdir::WalkDir::new(root)
            .follow_links(true)
            .into_iter()
            // (hidden files and folders are left alone, as in the music folders)
            .filter_entry(|e| e.depth() == 0 || !e.file_name().to_string_lossy().starts_with('.'));
        for entry in walk.filter_map(Result::ok) {
            let path = entry.path();
            if !entry.file_type().is_file() || !is_video_path(path) {
                continue;
            }
            let url = crate::util::file_url_from_path(path);
            let Some((size, mtime)) = file_stat(path) else {
                continue;
            };
            let seen = known.remove(&url);
            if seen.is_some_and(|(_, s, m)| (s, m) == (size, mtime)) {
                summary.found += 1;
                continue;
            }
            let folder = path
                .parent()
                .and_then(|p| p.strip_prefix(root).ok())
                .map(|p| {
                    p.components()
                        .map(|c| c.as_os_str().to_string_lossy())
                        .collect::<Vec<_>>()
                        .join("/")
                })
                .unwrap_or_default();
            match video_from_file(path, &folder) {
                Some(v) => {
                    lib.save_video(&v)?;
                    summary.found += 1;
                    summary.updated += 1;
                }
                // no picture in it (or unreadable): not a video; forgotten if it was one
                None => {
                    debug!("{}: no video in it", path.display());
                    if let Some(old) = seen {
                        known.insert(url, old);
                    }
                }
            }
        }
    }
    let gone: Vec<i64> = known.values().map(|(id, _, _)| *id).collect();
    summary.removed = gone.len();
    lib.remove_videos(&gone)?;
    Ok(summary)
}

/// Find out which encoder converts pictures, in the background (it takes a moment).
pub fn spawn_encoder_check(server: &Arc<Server>) {
    if !server.has_ffmpeg() {
        return;
    }
    let server = server.clone();
    crate::util::spawn_blocking(move || encoder::get(&server));
}

/// Load a video again where it is, on the players that play it now (its subtitle track
/// changed): a seek to the moment it is at.
pub fn reload(server: &Server, url: &str) {
    for p in server.players() {
        let c = p.controller();
        let mut c = c.lock();
        if !c.is_master(p.id) || c.is_stopped() {
            continue;
        }
        if c.playing_song().is_some_and(|s| s.track.url == url) {
            let at = c.playing_song_elapsed();
            c.jump_to_time(&format!("{at:.3}"), true);
        }
    }
}

/// Scan in the background (at startup, when the folders change, with a library rescan).
pub fn spawn_scan(server: &Arc<Server>) {
    if !server.has_ffmpeg() {
        if !dirs(server).is_empty() {
            warn!("video folders are set, but ffmpeg isn't installed: no video library");
        }
        return;
    }
    let server = server.clone();
    crate::util::spawn_blocking(move || scan(&server));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_probe_takes_the_picture_and_the_first_sound() {
        let v = serde_json::json!({
            "streams": [
                {"codec_type": "video", "codec_name": "mjpeg", "disposition": {"attached_pic": 1}},
                {"codec_type": "audio", "codec_name": "ac3"},
                {"codec_type": "video", "codec_name": "hevc", "width": 3840, "height": 2160,
                 "pix_fmt": "yuv420p10le", "disposition": {"attached_pic": 0}},
                {"codec_type": "audio", "codec_name": "aac"},
            ],
            "format": {"duration": "5400.250000", "start_time": "0.042000"},
        });
        let p = parse_probe(&v).unwrap();
        assert_eq!(p.video_codec.as_deref(), Some("hevc"));
        assert_eq!((p.width, p.height), (Some(3840), Some(2160)));
        assert_eq!(p.audio_codec.as_deref(), Some("ac3"));
        assert_eq!(p.duration, Some(5400.25));
        assert_eq!(p.start_time, 0.042);
        assert!(p.subtitles.is_empty());
        // text subtitles are kept, by their number among the subtitle streams
        let v = serde_json::json!({
            "streams": [
                {"codec_type": "video", "codec_name": "h264"},
                {"codec_type": "subtitle", "codec_name": "hdmv_pgs_subtitle",
                 "tags": {"language": "eng"}},
                {"codec_type": "subtitle", "codec_name": "subrip",
                 "tags": {"language": "ger", "title": "Deutsch"}, "disposition": {"forced": 1}},
            ],
            "format": {},
        });
        let subs = parse_probe(&v).unwrap().subtitles;
        assert_eq!(subs.len(), 1);
        assert_eq!((subs[0].index, subs[0].codec.as_str()), (1, "subrip"));
        assert_eq!(subs[0].language.as_deref(), Some("ger"));
        assert_eq!(subs[0].title.as_deref(), Some("Deutsch"));
        assert!(subs[0].forced);
        // a music file with a cover: no video in it
        let v = serde_json::json!({
            "streams": [
                {"codec_type": "audio", "codec_name": "aac"},
                {"codec_type": "video", "codec_name": "png", "disposition": {"attached_pic": 1}},
            ],
            "format": {"duration": "200.0"},
        });
        assert_eq!(parse_probe(&v).unwrap().video_codec, None);
    }

    #[test]
    fn the_keyframe_before_a_position() {
        let packets = "8.000000,K__\n8.040000,___\n10.000000,K__\n10.040000,__\n12.000000,K_\n";
        assert_eq!(last_keyframe(packets, 11.5), Some(10.0));
        assert_eq!(last_keyframe(packets, 10.0), Some(10.0));
        assert_eq!(last_keyframe(packets, 12.3), Some(12.0));
        assert_eq!(last_keyframe(packets, 7.0), None);
        assert_eq!(last_keyframe("", 7.0), None);
        // keyframes only: there is no seeking to one of them
        let intra = "1.000000,K__\n1.040000,K__\n1.080000,K__\n";
        assert_eq!(last_keyframe(intra, 1.05), None);
    }

    #[test]
    fn the_reorder_delay_of_a_picture() {
        let s = |b: i64, rate: &str| serde_json::json!({"has_b_frames": b, "avg_frame_rate": rate});
        assert!((reorder_delay(&s(2, "25/1")) - 0.08).abs() < 1e-9);
        assert!((reorder_delay(&s(1, "24000/1001")) - 0.0417).abs() < 1e-3);
        assert_eq!(reorder_delay(&s(0, "25/1")), 0.0);
        assert_eq!(reorder_delay(&s(2, "0/0")), 0.0);
    }

    #[test]
    fn what_is_copied() {
        let h264 = VideoInfo {
            codec: Some("h264".into()),
            pix_fmt: Some("yuv420p".into()),
            width: Some(1920),
            height: Some(1080),
            has_audio: true,
            start_time: 0.0,
            reorder_delay: 0.08,
            id: 0,
        };
        // the sound of a copied picture waits for its reordered frames
        let at = |copy| Plan { copy, start: 0.0 };
        assert_eq!(sound_delay(&h264, at(true)), 0.08);
        assert_eq!(sound_delay(&h264, at(false)), 0.0);
        assert!(plays_everywhere(&h264, 1080));
        assert!(!plays_everywhere(
            &VideoInfo {
                height: Some(2160),
                ..h264.clone()
            },
            1080
        ));
        let ten_bit = VideoInfo {
            pix_fmt: Some("yuv420p10le".into()),
            ..h264.clone()
        };
        assert!(!plays_everywhere(&ten_bit, 1080));
        assert!(!plays_everywhere(
            &VideoInfo {
                codec: Some("hevc".into()),
                ..h264
            },
            1080
        ));
    }
}
