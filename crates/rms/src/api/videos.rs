//! `/api/v1/videos`: the video library ([`crate::video`], `docs/video.md`).

use super::commands::CommandError;
use super::library::LibraryError;
use super::model::{Item, SubtitleTrack, Video, VideoList, VideoPatch, VideoScan};
use crate::player::playlist::Entry;
use crate::server::Server;
use serde::Deserialize;
use std::sync::Arc;

/// Most videos a search lists.
const SEARCH_LIMIT: usize = 200;

#[derive(Debug, Deserialize, Default)]
pub struct VideoParams {
    /// The folder to list (`""` or absent: the top).
    pub folder: Option<String>,
    /// Search words: videos of every folder whose title or folder has them all.
    pub q: Option<String>,
}

/// A video as the API shows it (`language`: the settings' subtitle language).
pub fn video(v: &rms_library::Video, language: &str) -> Video {
    let tracks = crate::video::subtitles::tracks(v);
    Video {
        position: crate::video::watching::resume_position(v),
        watched: v.watched,
        subtitle: crate::video::subtitles::active(v, &tracks, language),
        subtitles: tracks
            .into_iter()
            .map(|t| SubtitleTrack {
                id: t.id,
                label: t.label,
                language: t.language,
            })
            .collect(),
        id: v.id,
        url: v.url.clone(),
        title: v.title.clone(),
        folder: v.folder.clone(),
        duration: v.duration,
        width: v.width,
        height: v.height,
        video_codec: v.video_codec.clone(),
        audio_codec: v.audio_codec.clone(),
        artwork: crate::video::thumb_path(v.id),
        size: v.size,
        added: v.added,
    }
}

fn failed(e: impl std::fmt::Display) -> LibraryError {
    LibraryError::Failed(e.to_string())
}

pub async fn list(server: &Arc<Server>, p: VideoParams) -> Result<VideoList, LibraryError> {
    let s = server.clone();
    crate::util::spawn_blocking(move || {
        let lib = &s.library;
        let folder = p.folder.unwrap_or_default().trim_matches('/').to_string();
        let (folders, videos) = match p.q.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
            Some(q) => (
                Vec::new(),
                lib.search_videos(q, SEARCH_LIMIT).map_err(failed)?,
            ),
            None => lib.videos_in(&folder).map_err(failed)?,
        };
        Ok(VideoList {
            folder,
            folders,
            videos: {
                let language = crate::video::subtitles::language(&s);
                videos.iter().map(|v| video(v, &language)).collect()
            },
            total: lib.video_count(),
            configured: !crate::video::dirs(&s).is_empty(),
            scanning: crate::video::is_scanning(),
        })
    })
    .await
    .map_err(failed)?
}

pub fn get(server: &Server, id: i64) -> Result<Video, LibraryError> {
    server
        .library
        .video(id)
        .map(|v| video(&v, &crate::video::subtitles::language(server)))
        .ok_or(LibraryError::NotFound)
}

/// Change what is kept of a video: its subtitle track, where it was stopped, whether it
/// has been watched.
pub async fn patch(server: &Arc<Server>, id: i64, p: VideoPatch) -> Result<Video, LibraryError> {
    let s = server.clone();
    let reload = crate::util::spawn_blocking(move || {
        let lib = &s.library;
        let v = lib.video(id).ok_or(LibraryError::NotFound)?;
        if let Some(at) = p.position {
            if !at.is_finite() || at < 0.0 {
                return Err(LibraryError::Invalid("position is seconds from 0".into()));
            }
        }
        let mut reload = false;
        if let Some(track) = &p.subtitle {
            let tracks = crate::video::subtitles::tracks(&v);
            // ("auto": as the settings say; "": none)
            let track = Some(track.as_str()).filter(|t| *t != "auto");
            if let Some(t) = track.filter(|t| !t.is_empty()) {
                if !tracks.iter().any(|x| x.id == t) {
                    return Err(LibraryError::Invalid(format!("no subtitle track {t}")));
                }
            }
            let language = crate::video::subtitles::language(&s);
            let before = crate::video::subtitles::active(&v, &tracks, &language);
            lib.set_video_subtitle(id, track).map_err(failed)?;
            let after = lib
                .video(id)
                .and_then(|v| crate::video::subtitles::active(&v, &tracks, &language));
            reload = before != after;
        }
        if p.position.is_some() || p.watched.is_some() {
            // (watched: nothing to go on from)
            let position = match (p.position, p.watched) {
                (Some(at), _) => Some(at).filter(|at| *at > 0.0),
                (None, Some(true)) => None,
                (None, _) => v.position,
            };
            lib.set_video_progress(id, position, p.watched, crate::util::now_secs())
                .map_err(failed)?;
        }
        Ok(reload.then_some(v.url))
    })
    .await
    .map_err(failed)??;
    if let Some(url) = reload {
        crate::video::reload(server, &url);
    }
    get(server, id)
}

/// A subtitle track as WebVTT, for a stream that starts `offset` seconds into the video.
pub async fn subtitles(
    server: &Arc<Server>,
    id: i64,
    track: String,
    offset: f64,
) -> Result<String, LibraryError> {
    let s = server.clone();
    crate::util::spawn_blocking(move || {
        let v = s.library.video(id).ok_or(LibraryError::NotFound)?;
        crate::video::subtitles::vtt(&s, &v, &track, offset).ok_or(LibraryError::NotFound)
    })
    .await
    .map_err(failed)?
}

/// The poster of a video: a JPEG file, made on first use.
pub async fn thumb(server: &Arc<Server>, id: i64) -> Result<Vec<u8>, LibraryError> {
    let s = server.clone();
    crate::util::spawn_blocking(move || {
        let v = s.library.video(id).ok_or(LibraryError::NotFound)?;
        let file = crate::video::thumb(&s, &v).ok_or(LibraryError::NotFound)?;
        std::fs::read(file).map_err(failed)
    })
    .await
    .map_err(failed)?
}

/// Scan the video folders now, and say what changed.
pub async fn rescan(server: &Arc<Server>) -> Result<VideoScan, CommandError> {
    if !server.has_ffmpeg() {
        return Err(CommandError::Failed(
            "ffmpeg isn't installed: it reads and plays the videos".into(),
        ));
    }
    let s = server.clone();
    let done = crate::util::spawn_blocking(move || crate::video::scan(&s))
        .await
        .map_err(|e| CommandError::Failed(e.to_string()))?;
    let Some(done) = done else {
        return Err(CommandError::Failed("a video scan already runs".into()));
    };
    Ok(VideoScan {
        found: done.found as u64,
        updated: done.updated as u64,
        removed: done.removed as u64,
    })
}

/// The queue entries of a video item (`video`, `videos`); `None` for any other item.
pub fn entries(server: &Server, item: &Item) -> Option<Result<Vec<Entry>, CommandError>> {
    let lib = &server.library;
    Some(match item {
        Item::Video { id, .. } => lib
            .video(*id)
            .map(|v| vec![Entry::new(v.url)])
            .ok_or_else(|| CommandError::Invalid(format!("no video {id}"))),
        Item::Videos { folder } => lib
            .videos_below(folder)
            .map(|vs| vs.into_iter().map(|v| Entry::new(v.url)).collect())
            .map_err(|e| CommandError::Failed(e.to_string())),
        _ => return None,
    })
}
