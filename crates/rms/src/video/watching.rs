//! Where videos were stopped, so they can go on from there (`videos.position`), and which
//! have been played to their end (`videos.watched`).  Noted every few seconds while a
//! video of the library plays.

use crate::server::Server;
use rms_library::Video;
use std::sync::Arc;
use std::time::Duration;

const EVERY: Duration = Duration::from_secs(5);
/// A video stopped this soon has not been begun.
const BEGUN: f64 = 15.0;
/// Going on starts this much before where it was stopped.
const BACK: f64 = 3.0;

/// What to keep of a video that is `elapsed` seconds in: where it is, and whether it has
/// been played to its end (the credits count: the last 3%, at least 20 seconds).  `None`:
/// nothing yet.
fn progress(elapsed: f64, duration: Option<f64>) -> Option<(Option<f64>, Option<bool>)> {
    if elapsed < BEGUN {
        return None;
    }
    match duration {
        Some(d) if d - elapsed < (d * 0.03).max(20.0) => Some((None, Some(true))),
        _ => Some((Some(elapsed), None)),
    }
}

/// Where playing `v` goes on from; `None`: from its beginning.
pub fn resume_position(v: &Video) -> Option<f64> {
    v.position
        .filter(|p| *p >= BEGUN)
        .map(|p| (p - BACK).max(0.0))
}

/// The library videos playing now: (id, seconds in, length), one per sync group.
fn playing(server: &Server) -> Vec<(i64, f64, Option<f64>)> {
    let mut out = Vec::new();
    for p in server.players() {
        let c = p.controller();
        let c = c.lock();
        if !c.is_master(p.id) || !c.is_playing(true) {
            continue;
        }
        let Some(song) = c.playing_song() else {
            continue;
        };
        if let Some(id) = song.track.video.as_ref().map(|v| v.id).filter(|id| *id > 0) {
            out.push((id, c.playing_song_elapsed(), song.track.secs));
        }
    }
    out
}

fn note(server: &Server) {
    let now = crate::util::now_secs();
    for (id, elapsed, duration) in playing(server) {
        if let Some((position, watched)) = progress(elapsed, duration) {
            let _ = server
                .library
                .set_video_progress(id, position, watched, now);
        }
    }
}

/// Keep noting where the playing videos are.
pub fn start(server: &Arc<Server>) {
    let server = server.clone();
    crate::util::spawn(async move {
        let mut tick = tokio::time::interval(EVERY);
        loop {
            tick.tick().await;
            let s = server.clone();
            let _ = crate::util::spawn_blocking(move || note(&s)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_kept_of_a_video_that_plays() {
        let film = Some(6000.0);
        assert_eq!(progress(5.0, film), None);
        assert_eq!(progress(1234.0, film), Some((Some(1234.0), None)));
        // in the credits: watched, and nowhere to go on from
        assert_eq!(progress(5900.0, film), Some((None, Some(true))));
        // a short clip: its last 20 seconds
        assert_eq!(progress(30.0, Some(60.0)), Some((Some(30.0), None)));
        assert_eq!(progress(45.0, Some(60.0)), Some((None, Some(true))));
        assert_eq!(progress(45.0, None), Some((Some(45.0), None)));
    }

    #[test]
    fn a_video_goes_on_a_little_before_where_it_stopped() {
        let at = |position| Video {
            position,
            ..Default::default()
        };
        assert_eq!(resume_position(&at(Some(600.0))), Some(597.0));
        assert_eq!(resume_position(&at(Some(4.0))), None);
        assert_eq!(resume_position(&at(None)), None);
    }
}
