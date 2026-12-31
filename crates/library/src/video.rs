//! The video library: one row per video file (`videos`), apart from the music.  The server
//! finds and probes the files (`rms::video::scan`); this is where they are kept and looked
//! up.  See `docs/video.md`.

use crate::Library;
use rusqlite::{params, OptionalExtension, Row};

/// A video file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Video {
    pub id: i64,
    /// `file://` URL: what plays it.
    pub url: String,
    pub title: String,
    /// Its directory relative to its video folder, `/`-separated (`""`: the top).
    pub folder: String,
    /// Seconds.
    pub duration: Option<f64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    /// `h264`, `hevc`, …
    pub video_codec: Option<String>,
    pub pix_fmt: Option<String>,
    /// Codec of the first audio track; `None`: the video is silent.
    pub audio_codec: Option<String>,
    /// Timestamp the file starts at (seconds).
    pub start_time: f64,
    /// How long its frames are reordered over (seconds: B-frames; 0 without).  A copy of
    /// the picture into MP4 shows it this much late.
    pub reorder_delay: f64,
    pub size: i64,
    pub mtime: i64,
    /// Unix time it was first seen.
    pub added: i64,
    /// Where it was stopped (seconds in); `None`: not begun, or played to its end.
    pub position: Option<f64>,
    /// Played to its end.
    pub watched: bool,
    /// Unix time it last played.
    pub played_at: Option<i64>,
    /// The text subtitle tracks in the file.
    pub subtitles: Vec<SubtitleStream>,
    /// The subtitle track chosen for it (an id as `rms::video` gives them); `""`: none;
    /// `None`: as the settings say.
    pub subtitle: Option<String>,
}

/// A text subtitle track in a video file.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SubtitleStream {
    /// Which of the file's subtitle streams (ffmpeg's `0:s:<index>`).
    pub index: u32,
    /// `subrip`, `ass`, `mov_text`, …
    pub codec: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub forced: bool,
}

const COLUMNS: &str = "id, url, title, folder, duration, width, height, video_codec, pix_fmt, \
                       audio_codec, start_time, size, mtime, added, reorder_delay, \
                       position, watched, played_at, subtitles, subtitle";

fn from_row(r: &Row) -> rusqlite::Result<Video> {
    Ok(Video {
        id: r.get(0)?,
        url: r.get(1)?,
        title: r.get(2)?,
        folder: r.get(3)?,
        duration: r.get(4)?,
        width: r.get(5)?,
        height: r.get(6)?,
        video_codec: r.get(7)?,
        pix_fmt: r.get(8)?,
        audio_codec: r.get(9)?,
        start_time: r.get(10)?,
        size: r.get(11)?,
        mtime: r.get(12)?,
        added: r.get(13)?,
        reorder_delay: r.get(14)?,
        position: r.get(15)?,
        watched: r.get::<_, i64>(16)? != 0,
        played_at: r.get(17)?,
        subtitles: serde_json::from_str(&r.get::<_, String>(18)?).unwrap_or_default(),
        subtitle: r.get(19)?,
    })
}

/// A title from a file name: without the extension, and with the dots or underscores of a
/// name that has no spaces turned into spaces.
pub fn title_from_file_name(name: &str) -> String {
    let stem = match name.rsplit_once('.') {
        Some((s, ext)) if !s.is_empty() && ext.len() <= 5 => s,
        _ => name,
    };
    let stem = stem.trim();
    if stem.contains(' ') {
        return stem.to_string();
    }
    let spaced: String = stem
        .chars()
        .map(|c| if c == '.' || c == '_' { ' ' } else { c })
        .collect();
    spaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Names sort as people read them: case aside, and numbers by value ("Episode 2" before
/// "Episode 10").
fn natural_key(s: &str) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    let mut text = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_ascii_digit() {
            let mut n = c.to_digit(10).unwrap_or(0) as u64;
            while let Some(d) = chars.peek().and_then(|d| d.to_digit(10)) {
                n = n.saturating_mul(10).saturating_add(d as u64);
                chars.next();
            }
            out.push((std::mem::take(&mut text), n));
        } else {
            text.extend(c.to_lowercase());
        }
    }
    out.push((text, 0));
    out
}

impl Library {
    pub fn video(&self, id: i64) -> Option<Video> {
        let c = self.conn().ok()?;
        c.query_row(
            &format!("SELECT {COLUMNS} FROM videos WHERE id = ?"),
            [id],
            from_row,
        )
        .optional()
        .ok()?
    }

    pub fn video_by_url(&self, url: &str) -> Option<Video> {
        let c = self.conn().ok()?;
        c.query_row(
            &format!("SELECT {COLUMNS} FROM videos WHERE url = ?"),
            [url],
            from_row,
        )
        .optional()
        .ok()?
    }

    pub fn video_count(&self) -> i64 {
        self.conn()
            .ok()
            .and_then(|c| {
                c.query_row("SELECT COUNT(*) FROM videos", [], |r| r.get(0))
                    .ok()
            })
            .unwrap_or(0)
    }

    /// Every video, as the scan needs them: URL → (id, size, mtime).
    pub fn video_files(
        &self,
    ) -> anyhow::Result<std::collections::HashMap<String, (i64, i64, i64)>> {
        let c = self.conn()?;
        let mut st = c.prepare("SELECT url, id, size, mtime FROM videos")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?))))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Store a video (new, or changed on disk: by URL); returns its id.  `added` and what
    /// watching it left (position, watched, the subtitle chosen) are kept for one already
    /// known.
    pub fn save_video(&self, v: &Video) -> anyhow::Result<i64> {
        let c = self.conn()?;
        Ok(c.query_row(
            "INSERT INTO videos (url, title, folder, duration, width, height, video_codec, \
             pix_fmt, audio_codec, start_time, size, mtime, added, reorder_delay, subtitles)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
             ON CONFLICT (url) DO UPDATE SET title = ?2, folder = ?3, duration = ?4, width = ?5,
               height = ?6, video_codec = ?7, pix_fmt = ?8, audio_codec = ?9, start_time = ?10,
               size = ?11, mtime = ?12, reorder_delay = ?14, subtitles = ?15
             RETURNING id",
            params![
                v.url,
                v.title,
                v.folder,
                v.duration,
                v.width,
                v.height,
                v.video_codec,
                v.pix_fmt,
                v.audio_codec,
                v.start_time,
                v.size,
                v.mtime,
                v.added,
                v.reorder_delay,
                serde_json::to_string(&v.subtitles)?
            ],
            |r| r.get(0),
        )?)
    }

    /// Note where a video is (`position`: seconds in, `None`: nowhere) and whether it has
    /// been played to its end, as of `now`.
    pub fn set_video_progress(
        &self,
        id: i64,
        position: Option<f64>,
        watched: Option<bool>,
        now: i64,
    ) -> anyhow::Result<()> {
        let c = self.conn()?;
        c.execute(
            "UPDATE videos SET position = ?2, watched = COALESCE(?3, watched), played_at = ?4
             WHERE id = ?1",
            params![id, position, watched.map(i64::from), now],
        )?;
        Ok(())
    }

    /// Choose a video's subtitle track (`""`: none; `None`: as the settings say).
    pub fn set_video_subtitle(&self, id: i64, track: Option<&str>) -> anyhow::Result<()> {
        let c = self.conn()?;
        c.execute(
            "UPDATE videos SET subtitle = ?2 WHERE id = ?1",
            params![id, track],
        )?;
        Ok(())
    }

    pub fn remove_videos(&self, ids: &[i64]) -> anyhow::Result<()> {
        let mut c = self.conn()?;
        let tx = c.transaction()?;
        for id in ids {
            tx.execute("DELETE FROM videos WHERE id = ?", [id])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// What is in `folder` (`""`: the top): the names of its sub-folders, and its videos.
    pub fn videos_in(&self, folder: &str) -> anyhow::Result<(Vec<String>, Vec<Video>)> {
        let folder = folder.trim_matches('/');
        let c = self.conn()?;
        let mut st = c.prepare(&format!("SELECT {COLUMNS} FROM videos WHERE folder = ?"))?;
        let mut videos: Vec<Video> = st
            .query_map([folder], from_row)?
            .collect::<Result<_, _>>()?;
        videos.sort_by_cached_key(|v| natural_key(&v.title));
        let mut st = c.prepare("SELECT DISTINCT folder FROM videos WHERE folder != ''")?;
        let all: Vec<String> = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
        let mut folders: Vec<String> = all
            .iter()
            .filter_map(|f| {
                let rest = if folder.is_empty() {
                    f.as_str()
                } else {
                    f.strip_prefix(folder)?.strip_prefix('/')?
                };
                rest.split('/').next().map(str::to_string)
            })
            .collect();
        folders.sort_by_cached_key(|f| natural_key(f));
        folders.dedup();
        Ok((folders, videos))
    }

    /// The videos in `folder` and the folders below it, in order (a folder's own videos,
    /// then each sub-folder's).
    pub fn videos_below(&self, folder: &str) -> anyhow::Result<Vec<Video>> {
        let folder = folder.trim_matches('/');
        let c = self.conn()?;
        let mut st = c.prepare(&format!("SELECT {COLUMNS} FROM videos"))?;
        let mut videos: Vec<Video> = st
            .query_map([], from_row)?
            .filter_map(Result::ok)
            .filter(|v| {
                folder.is_empty()
                    || v.folder == folder
                    || v.folder
                        .strip_prefix(folder)
                        .is_some_and(|r| r.starts_with('/'))
            })
            .collect();
        videos.sort_by_cached_key(|v| {
            let mut key: Vec<Vec<(String, u64)>> = v
                .folder
                .split('/')
                .filter(|s| !s.is_empty())
                .map(natural_key)
                .collect();
            // a folder's own videos before its sub-folders'
            key.push(vec![(String::new(), 0)]);
            (key, natural_key(&v.title))
        });
        Ok(videos)
    }

    /// Videos whose title or folder has every word of `q` (case aside), by title.
    pub fn search_videos(&self, q: &str, limit: usize) -> anyhow::Result<Vec<Video>> {
        let words: Vec<String> = q.split_whitespace().map(str::to_lowercase).collect();
        if words.is_empty() {
            return Ok(Vec::new());
        }
        let c = self.conn()?;
        let mut st = c.prepare(&format!("SELECT {COLUMNS} FROM videos"))?;
        let mut videos: Vec<Video> = st
            .query_map([], from_row)?
            .filter_map(Result::ok)
            .filter(|v| {
                let hay = format!("{} {}", v.title, v.folder).to_lowercase();
                words.iter().all(|w| hay.contains(w))
            })
            .collect();
        videos.sort_by_cached_key(|v| natural_key(&v.title));
        videos.truncate(limit);
        Ok(videos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn library() -> (tempfile::TempDir, Library) {
        let dir = tempfile::tempdir().unwrap();
        let lib = Library::open(
            &dir.path().join("library.sqlite"),
            &dir.path().join("cache"),
        )
        .unwrap();
        (dir, lib)
    }

    fn video(folder: &str, title: &str) -> Video {
        Video {
            url: format!("file:///videos/{folder}/{title}.mkv"),
            title: title.into(),
            folder: folder.into(),
            duration: Some(60.0),
            video_codec: Some("h264".into()),
            size: 1,
            mtime: 1,
            added: 7,
            ..Default::default()
        }
    }

    #[test]
    fn what_watching_left_survives_a_rescan() {
        let (_dir, lib) = library();
        let mut v = video("Films", "Film");
        let id = lib.save_video(&v).unwrap();
        lib.set_video_progress(id, Some(600.0), None, 99).unwrap();
        lib.set_video_subtitle(id, Some("s1")).unwrap();
        // the file changed: probed and stored again
        v.size = 2;
        v.subtitles = vec![SubtitleStream {
            index: 1,
            codec: "subrip".into(),
            language: Some("eng".into()),
            ..Default::default()
        }];
        assert_eq!(lib.save_video(&v).unwrap(), id);
        let got = lib.video(id).unwrap();
        assert_eq!((got.position, got.played_at), (Some(600.0), Some(99)));
        assert_eq!(got.subtitle.as_deref(), Some("s1"));
        assert_eq!(got.subtitles, v.subtitles);
        assert_eq!((got.size, got.added, got.watched), (2, 7, false));
        // played to its end: nowhere to go on from; then no track chosen
        lib.set_video_progress(id, None, Some(true), 100).unwrap();
        lib.set_video_subtitle(id, None).unwrap();
        let got = lib.video(id).unwrap();
        assert_eq!(
            (got.position, got.watched, got.subtitle),
            (None, true, None)
        );
    }

    #[test]
    fn titles_from_file_names() {
        assert_eq!(title_from_file_name("Big Buck Bunny.mkv"), "Big Buck Bunny");
        assert_eq!(
            title_from_file_name("big.buck_bunny.1080p.mp4"),
            "big buck bunny 1080p"
        );
        assert_eq!(
            title_from_file_name("Mr. Robot - S01E02.mkv"),
            "Mr. Robot - S01E02"
        );
        assert_eq!(title_from_file_name("noext"), "noext");
    }

    #[test]
    fn folders_and_videos_are_browsed_in_reading_order() {
        let (_dir, lib) = library();
        for (f, t) in [
            ("", "Film"),
            ("Shows/Season 1", "Episode 10"),
            ("Shows/Season 1", "Episode 2"),
            ("Shows/Season 2", "Episode 1"),
            ("Shows", "Trailer"),
            ("Concerts", "Live"),
        ] {
            lib.save_video(&video(f, t)).unwrap();
        }
        assert_eq!(lib.video_count(), 6);
        let (folders, videos) = lib.videos_in("").unwrap();
        assert_eq!(folders, ["Concerts", "Shows"]);
        assert_eq!(videos.len(), 1);
        let (folders, videos) = lib.videos_in("Shows").unwrap();
        assert_eq!(folders, ["Season 1", "Season 2"]);
        assert_eq!(videos[0].title, "Trailer");
        let (folders, videos) = lib.videos_in("Shows/Season 1").unwrap();
        assert!(folders.is_empty());
        let titles: Vec<_> = videos.iter().map(|v| v.title.as_str()).collect();
        assert_eq!(titles, ["Episode 2", "Episode 10"]);
        let below = lib.videos_below("Shows").unwrap();
        let titles: Vec<_> = below.iter().map(|v| v.title.as_str()).collect();
        assert_eq!(titles, ["Trailer", "Episode 2", "Episode 10", "Episode 1"]);
        let found = lib.search_videos("season episode 1", 10).unwrap();
        assert_eq!(found.len(), 3);
        assert!(lib.search_videos("nothing", 10).unwrap().is_empty());
    }

    #[test]
    fn a_changed_file_keeps_its_id_and_when_it_was_added() {
        let (_dir, lib) = library();
        let mut v = video("", "Film");
        let id = lib.save_video(&v).unwrap();
        v.size = 2;
        v.added = 99;
        v.title = "Film (restored)".into();
        assert_eq!(lib.save_video(&v).unwrap(), id);
        let got = lib.video_by_url(&v.url).unwrap();
        assert_eq!(
            (got.size, got.added, got.title.as_str()),
            (2, 7, "Film (restored)")
        );
        assert_eq!(lib.video_files().unwrap()[&v.url], (id, 2, 1));
        lib.remove_videos(&[id]).unwrap();
        assert!(lib.video(id).is_none());
    }
}
