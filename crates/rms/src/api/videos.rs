//! `/api/v1/videos`: the video library ([`crate::video`], `docs/video.md`).

use super::commands::CommandError;
use super::library::LibraryError;
use super::model::{Item, Video, VideoList, VideoScan};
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

pub fn video(v: &rms_library::Video) -> Video {
    Video {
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
            videos: videos.iter().map(video).collect(),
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
        .map(|v| video(&v))
        .ok_or(LibraryError::NotFound)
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
        Item::Video { id } => lib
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
