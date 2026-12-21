//! Subtitles of a video: the text tracks in the file and the subtitle files next to it,
//! served as WebVTT for the players that show the picture.  See `docs/video.md`.
//!
//! A player's stream of a video starts where it was last sought to, and its clock at zero
//! there, so the subtitles it loads are shifted to match ([`shift`]).  A track is converted
//! by ffmpeg once and kept in the cache folder.

use crate::bridge::{SubtitleSource, Subtitles};
use crate::server::Server;
use parking_lot::Mutex;
use rms_library::Video;
use slimproto::MacAddress;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use tracing::debug;

/// Subtitle codecs that are text (the others are pictures, which only burn into the video).
const TEXT_CODECS: &[&str] = &["subrip", "srt", "ass", "ssa", "mov_text", "webvtt", "text"];
/// Subtitle files found next to a video: `Film.srt`, `Film.en.srt`, `Film.en.forced.ass`.
const FILE_EXTENSIONS: &[&str] = &["srt", "vtt", "ass", "ssa"];

pub fn is_text_codec(codec: &str) -> bool {
    TEXT_CODECS.contains(&codec)
}

/// Where a subtitle track comes from.
#[derive(Debug, Clone, PartialEq)]
enum Source {
    /// The video file's subtitle stream `0:s:<n>`.
    Stream(u32),
    File(PathBuf),
}

/// A subtitle track of a video.
#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    /// `s<n>` for a track in the file, `f:<rest of the name>` for a file next to it.
    pub id: String,
    /// What to call it: its title, else its language.
    pub label: String,
    /// Two letters when known (`en`), else as the file says.
    pub language: Option<String>,
    source: Source,
}

/// ISO 639-2 codes (both kinds) and their two-letter code and English name.
const LANGUAGES: &[(&str, &str, &str)] = &[
    ("en", "eng", "English"),
    ("de", "ger deu", "German"),
    ("fr", "fre fra", "French"),
    ("es", "spa", "Spanish"),
    ("it", "ita", "Italian"),
    ("pt", "por", "Portuguese"),
    ("nl", "dut nld", "Dutch"),
    ("sv", "swe", "Swedish"),
    ("da", "dan", "Danish"),
    ("no", "nor nob nno", "Norwegian"),
    ("fi", "fin", "Finnish"),
    ("is", "ice isl", "Icelandic"),
    ("pl", "pol", "Polish"),
    ("cs", "cze ces", "Czech"),
    ("sk", "slo slk", "Slovak"),
    ("hu", "hun", "Hungarian"),
    ("ro", "rum ron", "Romanian"),
    ("bg", "bul", "Bulgarian"),
    ("hr", "hrv", "Croatian"),
    ("sr", "srp", "Serbian"),
    ("sl", "slv", "Slovenian"),
    ("el", "gre ell", "Greek"),
    ("tr", "tur", "Turkish"),
    ("ru", "rus", "Russian"),
    ("uk", "ukr", "Ukrainian"),
    ("he", "heb", "Hebrew"),
    ("ar", "ara", "Arabic"),
    ("fa", "per fas", "Persian"),
    ("hi", "hin", "Hindi"),
    ("th", "tha", "Thai"),
    ("vi", "vie", "Vietnamese"),
    ("id", "ind", "Indonesian"),
    ("ms", "may msa", "Malay"),
    ("zh", "chi zho", "Chinese"),
    ("ja", "jpn", "Japanese"),
    ("ko", "kor", "Korean"),
    ("et", "est", "Estonian"),
    ("lv", "lav", "Latvian"),
    ("lt", "lit", "Lithuanian"),
    ("ca", "cat", "Catalan"),
];

/// A language code as two letters when it is one we know (`eng`, `EN`, `en-US` → `en`).
pub fn language_code(code: &str) -> Option<&'static str> {
    let c = code.trim().to_lowercase();
    let c = c.split(['-', '_']).next().unwrap_or_default();
    LANGUAGES
        .iter()
        .find(|(two, three, _)| *two == c || three.split(' ').any(|t| t == c))
        .map(|(two, _, _)| *two)
}

fn language_name(code: &str) -> Option<&'static str> {
    let two = language_code(code)?;
    LANGUAGES
        .iter()
        .find(|(t, _, _)| *t == two)
        .map(|(_, _, name)| *name)
}

/// The language a track is in, tidied: two letters when known.
fn tidy_language(code: Option<&str>) -> Option<String> {
    let code = code
        .map(str::trim)
        .filter(|c| !c.is_empty() && *c != "und")?;
    Some(language_code(code).map_or_else(|| code.to_lowercase(), str::to_string))
}

/// Words in a subtitle file's name that say what it is, not its language.
fn is_flag(tag: &str) -> bool {
    matches!(
        tag,
        "forced" | "sdh" | "cc" | "hi" | "default" | "full" | "signs"
    )
}

/// The track a subtitle file next to the video `stem` is, from its name.
fn file_track(stem: &str, path: &Path) -> Option<Track> {
    let name = path.file_name()?.to_str()?;
    let rest = name.strip_prefix(stem)?.strip_prefix('.')?;
    let mut tags: Vec<&str> = rest.split('.').collect();
    let ext = tags.pop()?.to_lowercase();
    if !FILE_EXTENSIONS.contains(&ext.as_str()) || tags.len() > 3 {
        return None;
    }
    let lower: Vec<String> = tags.iter().map(|t| t.to_lowercase()).collect();
    let language = lower
        .iter()
        .find(|t| !is_flag(t) && language_code(t).is_some())
        .and_then(|t| tidy_language(Some(t)));
    let mut label = match &language {
        Some(l) => language_name(l).unwrap_or(l).to_string(),
        None if tags.is_empty() => "Subtitles".to_string(),
        None => tags.join(" "),
    };
    for flag in lower.iter().filter(|t| is_flag(t) && *t != "default") {
        label.push_str(&format!(" ({flag})"));
    }
    Some(Track {
        id: format!("f:{rest}"),
        label,
        language,
        source: Source::File(path.to_path_buf()),
    })
}

/// The subtitle tracks of a video: those in the file (as probed), then the subtitle files
/// next to it (looked for now).
pub fn tracks(v: &Video) -> Vec<Track> {
    let mut out: Vec<Track> = v
        .subtitles
        .iter()
        .map(|s| {
            let language = tidy_language(s.language.as_deref());
            let mut label = match (&s.title, &language) {
                (Some(t), _) if !t.trim().is_empty() => t.trim().to_string(),
                (_, Some(l)) => language_name(l).unwrap_or(l).to_string(),
                _ => format!("Track {}", s.index + 1),
            };
            if s.forced && !label.to_lowercase().contains("forced") {
                label.push_str(" (forced)");
            }
            Track {
                id: format!("s{}", s.index),
                label,
                language,
                source: Source::Stream(s.index),
            }
        })
        .collect();
    let Some(path) = crate::util::path_from_file_url(&v.url) else {
        return out;
    };
    let (Some(dir), Some(stem)) = (path.parent(), path.file_stem().and_then(|s| s.to_str())) else {
        return out;
    };
    let mut files: Vec<Track> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|e| file_track(stem, &e.path()))
        .collect();
    files.sort_by(|a, b| a.id.cmp(&b.id));
    out.extend(files);
    out
}

/// The track shown for a video: the one chosen for it, else the first in the language the
/// settings name (`language`; empty: none).
pub fn active(v: &Video, tracks: &[Track], language: &str) -> Option<String> {
    match v.subtitle.as_deref() {
        Some("") => None,
        Some(id) if tracks.iter().any(|t| t.id == id) => Some(id.to_string()),
        _ => {
            let want = tidy_language(Some(language))?;
            let of = |forced: bool| {
                tracks.iter().find(|t| {
                    t.language.as_deref() == Some(want.as_str())
                        && t.label.contains("(forced)") == forced
                })
            };
            // (a forced track has only the lines in another language: full ones first)
            of(false).or_else(|| of(true)).map(|t| t.id.clone())
        }
    }
}

/// The language subtitles are shown in when a video has them (pref `videoSubtitles`;
/// empty: only when chosen for a video).
pub fn language(server: &Server) -> String {
    server.prefs.server.get_str("videoSubtitles")
}

// ------------------------------------------------------------------ what a player loaded

/// The subtitles that go with each player's stream of a video, from when the stream is
/// made ([`crate::stream`]) until its renderer is told to load it ([`crate::bridge`]).
static LOADED: LazyLock<Mutex<HashMap<MacAddress, Subtitles>>> = LazyLock::new(Default::default);

pub fn set_loaded(mac: MacAddress, subtitles: Option<Subtitles>) {
    let mut l = LOADED.lock();
    match subtitles {
        Some(s) => l.insert(mac, s),
        None => l.remove(&mac),
    };
}

pub fn loaded(mac: &MacAddress) -> Option<Subtitles> {
    LOADED.lock().get(mac).cloned()
}

/// Server-relative URL of a track as WebVTT, for a stream that starts `offset` seconds in.
fn track_url(id: i64, track: &str, offset: f64) -> String {
    let track: String = url::form_urlencoded::byte_serialize(track.as_bytes()).collect();
    format!("api/v1/videos/{id}/subtitles?track={track}&offset={offset:.3}")
}

/// The subtitles for a stream of the library's video `id` that starts `start` seconds in;
/// `None` when it has none.  The track shown is made ready in the background.
pub fn for_stream(server: &std::sync::Arc<Server>, id: i64, start: f64) -> Option<Subtitles> {
    let v = server.library.video(id)?;
    let tracks = tracks(&v);
    if tracks.is_empty() {
        return None;
    }
    let active = active(&v, &tracks, &language(server));
    let v_start = v.start_time;
    if let Some(track) = active.clone() {
        let s = server.clone();
        crate::util::spawn_blocking(move || {
            let _ = full_vtt(&s, &v, &track);
        });
    }
    Some(Subtitles {
        video: id,
        tracks: tracks
            .into_iter()
            .map(|t| SubtitleSource {
                // (the stream counts from the file's first timestamp, its subtitles from 0)
                url: track_url(id, &t.id, (start + v_start).max(0.0)),
                id: t.id,
                label: t.label,
                language: t.language,
            })
            .collect(),
        active,
    })
}

// ------------------------------------------------------------------ WebVTT

/// One conversion at a time: a second request for the same track finds it done.
static CONVERTING: Mutex<()> = Mutex::new(());

fn cache_file(server: &Server, v: &Video, track: &Track) -> PathBuf {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    track.id.hash(&mut h);
    if let Source::File(f) = &track.source {
        let m = std::fs::metadata(f).ok();
        m.as_ref().map(|m| m.len()).hash(&mut h);
        m.and_then(|m| m.modified().ok()).hash(&mut h);
    }
    server.config.cache_dir().join("video-subs").join(format!(
        "{}-{}-{}-{:016x}.vtt",
        v.id,
        v.mtime,
        v.size,
        h.finish()
    ))
}

fn convert(input: &Path, map: Option<u32>, charenc: Option<&str>, out: &Path) -> bool {
    let mut c = Command::new(crate::server::ffmpeg_path());
    c.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y"]);
    if let Some(enc) = charenc {
        c.args(["-sub_charenc", enc]);
    }
    c.arg("-i").arg(input);
    if let Some(n) = map {
        c.args(["-map", &format!("0:s:{n}")]);
    }
    c.args(["-c:s", "webvtt", "-f", "webvtt"]).arg(out);
    c.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// A whole track as WebVTT, timed as the file is (blocking; converted on first use).
fn full_vtt(server: &Server, v: &Video, track_id: &str) -> Option<String> {
    let track = tracks(v).into_iter().find(|t| t.id == track_id)?;
    let file = cache_file(server, v, &track);
    let _one = CONVERTING.lock();
    if let Ok(text) = std::fs::read_to_string(&file) {
        return Some(text);
    }
    std::fs::create_dir_all(file.parent()?).ok()?;
    let tmp = file.with_extension("tmp.vtt");
    let ok = match &track.source {
        Source::Stream(n) => convert(
            &crate::util::path_from_file_url(&v.url)?,
            Some(*n),
            None,
            &tmp,
        ),
        // (a subtitle file that isn't UTF-8 is most often Windows Latin)
        Source::File(f) => convert(f, None, None, &tmp) || convert(f, None, Some("CP1252"), &tmp),
    };
    if !ok || std::fs::rename(&tmp, &file).is_err() {
        debug!("{}: subtitle track {track_id} can't be read", v.url);
        let _ = std::fs::remove_file(&tmp);
        return None;
    }
    std::fs::read_to_string(&file).ok()
}

/// A track as WebVTT for a stream that starts `offset` seconds into the video (blocking).
pub fn vtt(server: &Server, v: &Video, track_id: &str, offset: f64) -> Option<String> {
    let text = full_vtt(server, v, track_id)?;
    // (the file's own first timestamp is where its streams' clocks start)
    Some(shift(&text, offset.max(0.0)))
}

/// `hh:mm:ss.mmm` or `mm:ss.mmm` as seconds.
fn parse_time(s: &str) -> Option<f64> {
    let mut secs = 0.0;
    let parts: Vec<&str> = s.trim().split(':').collect();
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    for p in parts {
        secs = secs * 60.0 + p.replace(',', ".").parse::<f64>().ok()?;
    }
    Some(secs)
}

fn format_time(t: f64) -> String {
    let ms = (t.max(0.0) * 1000.0).round() as u64;
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

/// WebVTT with every cue `offset` seconds earlier; cues over by then are left out.
pub fn shift(vtt: &str, offset: f64) -> String {
    let text = vtt.replace("\r\n", "\n");
    let mut out: Vec<String> = Vec::new();
    for block in text.split("\n\n") {
        let Some((i, timing)) = block.lines().enumerate().find(|(_, l)| l.contains("-->")) else {
            // the header, a note, a style
            if !block.trim().is_empty() {
                out.push(block.trim_end().to_string());
            }
            continue;
        };
        let Some((from, rest)) = timing.split_once("-->") else {
            continue;
        };
        let rest = rest.trim_start();
        let (to, settings) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let (Some(from), Some(to)) = (parse_time(from), parse_time(to)) else {
            continue;
        };
        if to - offset <= 0.0 {
            continue;
        }
        let mut lines: Vec<String> = block.lines().map(str::to_string).collect();
        lines[i] = format!(
            "{} --> {}{}{}",
            format_time(from - offset),
            format_time(to - offset),
            if settings.is_empty() { "" } else { " " },
            settings.trim()
        );
        out.push(lines.join("\n"));
    }
    if !out.first().is_some_and(|b| b.starts_with("WEBVTT")) {
        out.insert(0, "WEBVTT".into());
    }
    out.join("\n\n") + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;
    use rms_library::video::SubtitleStream;

    #[test]
    fn cues_are_shifted_to_where_a_stream_starts() {
        let vtt = "WEBVTT\n\nNOTE made by ffmpeg\n\n00:01.000 --> 00:03.500\nGone by then\n\n\
                   1\n00:00:09.000 --> 00:00:12.000 line:90%\nHalf <i>over</i>\nsecond line\n\n\
                   01:00:00.250 --> 01:00:02.000\nLater\n";
        assert_eq!(
            shift(vtt, 10.0),
            "WEBVTT\n\nNOTE made by ffmpeg\n\n\
             1\n00:00:00.000 --> 00:00:02.000 line:90%\nHalf <i>over</i>\nsecond line\n\n\
             00:59:50.250 --> 00:59:52.000\nLater\n"
        );
        // nothing to shift: the same cues, in full timestamps
        assert!(shift(vtt, 0.0).contains("00:00:01.000 --> 00:00:03.500\nGone by then"));
        assert_eq!(shift("", 5.0), "WEBVTT\n");
    }

    #[test]
    fn subtitle_files_are_known_by_their_names() {
        let t = |name: &str| file_track("The Film", Path::new("/v").join(name).as_path());
        let plain = t("The Film.srt").unwrap();
        assert_eq!(
            (plain.id.as_str(), plain.label.as_str()),
            ("f:srt", "Subtitles")
        );
        assert_eq!(plain.language, None);
        let en = t("The Film.eng.srt").unwrap();
        assert_eq!(
            (en.id.as_str(), en.label.as_str()),
            ("f:eng.srt", "English")
        );
        assert_eq!(en.language.as_deref(), Some("en"));
        let forced = t("The Film.de.forced.ass").unwrap();
        assert_eq!(forced.label, "German (forced)");
        assert_eq!(
            t("The Film.Directors Cut.vtt").unwrap().label,
            "Directors Cut"
        );
        // another film's, and files that aren't subtitles
        assert_eq!(t("The Film 2.srt"), None);
        assert_eq!(t("The Film.nfo"), None);
        assert_eq!(t("The Film.mkv"), None);
    }

    #[test]
    fn the_track_shown() {
        let stream = |index, language: &str, forced| SubtitleStream {
            index,
            codec: "subrip".into(),
            language: Some(language.into()),
            title: None,
            forced,
        };
        let mut v = Video {
            url: "file:///nowhere/film.mkv".into(),
            subtitles: vec![
                stream(0, "eng", true),
                stream(1, "eng", false),
                stream(2, "ger", false),
            ],
            ..Default::default()
        };
        let tracks = tracks(&v);
        let labels: Vec<&str> = tracks.iter().map(|t| t.label.as_str()).collect();
        assert_eq!(labels, ["English (forced)", "English", "German"]);
        // by the settings' language: a full track before a forced one
        assert_eq!(active(&v, &tracks, ""), None);
        assert_eq!(active(&v, &tracks, "en").as_deref(), Some("s1"));
        assert_eq!(active(&v, &tracks, "deu").as_deref(), Some("s2"));
        assert_eq!(active(&v, &tracks, "fr"), None);
        // the one chosen for the video wins; "" is none
        v.subtitle = Some("s2".into());
        assert_eq!(active(&v, &tracks, "en").as_deref(), Some("s2"));
        v.subtitle = Some(String::new());
        assert_eq!(active(&v, &tracks, "en"), None);
        // a track that is no longer there: as the settings say
        v.subtitle = Some("f:gone.srt".into());
        assert_eq!(active(&v, &tracks, "en").as_deref(), Some("s1"));
    }
}
