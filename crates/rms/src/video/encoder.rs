//! What converts a video's picture to H.264: the GPU when it can, else the processor.
//!
//! The pref `videoEncoder` names it: `auto` (the first GPU encoder that works, else
//! software), `software`, or `nvenc`, `qsv`, `vaapi`.  Whether one works is found by
//! encoding a few frames with it, once; one that doesn't is replaced by software.  Decoding
//! and scaling stay on the processor, which every ffmpeg and driver can do: the encoder is
//! the expensive part.

use crate::server::Server;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use tracing::{info, warn};

/// An H.264 encoder of ffmpeg.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Encoder {
    /// libx264, on the processor.
    Software,
    /// NVIDIA.
    Nvenc,
    /// Intel Quick Sync.
    Qsv,
    /// VA-API (Intel, AMD), through a render device.
    Vaapi,
}

/// The GPU encoders, in the order `auto` tries them.
const HARDWARE: &[Encoder] = &[Encoder::Nvenc, Encoder::Qsv, Encoder::Vaapi];
const DEFAULT_VAAPI_DEVICE: &str = "/dev/dri/renderD128";

impl Encoder {
    /// Its name in the settings.
    pub fn name(self) -> &'static str {
        match self {
            Encoder::Software => "software",
            Encoder::Nvenc => "nvenc",
            Encoder::Qsv => "qsv",
            Encoder::Vaapi => "vaapi",
        }
    }

    /// ffmpeg's name for it.
    pub fn codec(self) -> &'static str {
        match self {
            Encoder::Software => "libx264",
            Encoder::Nvenc => "h264_nvenc",
            Encoder::Qsv => "h264_qsv",
            Encoder::Vaapi => "h264_vaapi",
        }
    }

    fn named(name: &str) -> Option<Encoder> {
        [Encoder::Software]
            .iter()
            .chain(HARDWARE)
            .copied()
            .find(|e| e.name() == name)
    }

    /// ffmpeg options that go before the input.
    pub fn input_args(self, vaapi_device: &str) -> Vec<String> {
        match self {
            Encoder::Vaapi => vec!["-vaapi_device".into(), vaapi_device.into()],
            _ => Vec::new(),
        }
    }

    /// The end of the picture's filter chain: the frames as this encoder takes them.
    pub fn filter_tail(self) -> &'static str {
        match self {
            Encoder::Software | Encoder::Nvenc => "format=yuv420p",
            Encoder::Qsv => "format=nv12",
            Encoder::Vaapi => "format=nv12,hwupload",
        }
    }

    /// The encoder and its settings, at `quality` (libx264's CRF; a QP near it for the
    /// others).  No B-frames: they would show the picture late (`video::sound_delay`).
    pub fn output_args(self, quality: i64) -> Vec<String> {
        let q = quality.to_string();
        let args: &[&str] = match self {
            Encoder::Software => &["-c:v", "libx264", "-preset", "veryfast", "-crf", &q],
            Encoder::Nvenc => &[
                "-c:v",
                "h264_nvenc",
                "-preset",
                "p4",
                "-rc",
                "constqp",
                "-qp",
                &q,
                // (the keyframes asked for are ones a player can start at)
                "-forced-idr",
                "1",
            ],
            Encoder::Qsv => &[
                "-c:v",
                "h264_qsv",
                "-global_quality",
                &q,
                "-forced_idr",
                "1",
            ],
            Encoder::Vaapi => &["-c:v", "h264_vaapi", "-qp", &q],
        };
        let mut out: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        out.extend(["-bf".into(), "0".into()]);
        out
    }
}

/// The render device VA-API encodes on (pref `videoVaapiDevice`).
pub fn vaapi_device(server: &Server) -> String {
    Some(server.prefs.server.get_str("videoVaapiDevice"))
        .filter(|d| !d.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_VAAPI_DEVICE.into())
}

/// Whether ffmpeg encodes with `e` here: a few frames, thrown away (blocking).
fn works(e: Encoder, vaapi_device: &str) -> bool {
    if e == Encoder::Vaapi && !Path::new(vaapi_device).exists() {
        return false;
    }
    Command::new(crate::server::ffmpeg_path())
        .args(["-hide_banner", "-loglevel", "error", "-nostdin"])
        .args(e.input_args(vaapi_device))
        .args(["-f", "lavfi", "-i", "color=c=black:s=640x360:r=25:d=0.2"])
        .args(["-vf", e.filter_tail()])
        .args(e.output_args(30))
        .args(["-f", "null", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// What `wanted` (the pref) comes to, given which encoders work.
fn choose(wanted: &str, works: impl Fn(Encoder) -> bool) -> Encoder {
    match Encoder::named(wanted) {
        Some(Encoder::Software) => Encoder::Software,
        Some(e) if works(e) => e,
        Some(e) => {
            warn!(
                "video encoder {} doesn't work here: converting on the processor",
                e.codec()
            );
            Encoder::Software
        }
        // auto
        None => HARDWARE
            .iter()
            .copied()
            .find(|e| works(*e))
            .unwrap_or(Encoder::Software),
    }
}

/// What was chosen, by what was asked for (the pref and the device).
static CHOSEN: LazyLock<Mutex<HashMap<(String, String), Encoder>>> =
    LazyLock::new(Default::default);

fn asked(server: &Server) -> (String, String) {
    let wanted = server.prefs.server.get_str("videoEncoder");
    let wanted = if wanted.is_empty() {
        "auto".into()
    } else {
        wanted
    };
    (wanted, vaapi_device(server))
}

/// The encoder to convert with (blocking the first time: the encoders are tried).
pub fn get(server: &Server) -> Encoder {
    let key = asked(server);
    if let Some(e) = CHOSEN.lock().get(&key) {
        return *e;
    }
    let e = choose(&key.0, |e| works(e, &key.1));
    info!("video is converted with {}", e.codec());
    CHOSEN.lock().insert(key, e);
    e
}

/// The encoder in use, when it has been found out already.
pub fn known(server: &Server) -> Option<Encoder> {
    CHOSEN.lock().get(&asked(server)).copied()
}

/// The names the pref takes.
pub fn is_choice(name: &str) -> bool {
    name == "auto" || Encoder::named(name).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_encoder_is_the_first_that_works() {
        assert_eq!(choose("auto", |_| false), Encoder::Software);
        assert_eq!(choose("auto", |e| e == Encoder::Vaapi), Encoder::Vaapi);
        assert_eq!(choose("auto", |_| true), Encoder::Nvenc);
        assert_eq!(choose("software", |_| true), Encoder::Software);
        assert_eq!(choose("qsv", |_| true), Encoder::Qsv);
        // one asked for that doesn't work
        assert_eq!(choose("vaapi", |_| false), Encoder::Software);
        assert!(is_choice("auto") && is_choice("nvenc") && !is_choice("gpu"));
    }

    #[test]
    fn vaapi_uploads_its_frames() {
        let e = Encoder::Vaapi;
        assert_eq!(
            e.input_args("/dev/dri/renderD129"),
            ["-vaapi_device", "/dev/dri/renderD129"]
        );
        assert_eq!(e.filter_tail(), "format=nv12,hwupload");
        assert_eq!(
            e.output_args(23),
            ["-c:v", "h264_vaapi", "-qp", "23", "-bf", "0"]
        );
        assert!(Encoder::Software.input_args("x").is_empty());
        assert_eq!(
            Encoder::Software.output_args(21),
            ["-c:v", "libx264", "-preset", "veryfast", "-crf", "21", "-bf", "0"]
        );
    }
}
