//! Server and per-player preferences.
//!
//! Preferences are stored as YAML files in the prefs directory (`server.prefs` and
//! `<mac>.prefs`), compatible in spirit with the reference server.  Values are kept as
//! `serde_json::Value` so arbitrary keys set by clients (`pref`, `playerpref`) round-trip.

use parking_lot::RwLock;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::{info, warn};

pub type PrefMap = BTreeMap<String, Value>;

/// Player prefs that are the same for every player: a player's store reads and writes
/// them in the server's (so `playerpref` and the clients that use it change them for
/// all).  Transitions, ReplayGain, Don't Stop The Music, ListenBrainz's adventurousness and
/// who to scrobble to.
pub const SERVER_WIDE: &[&str] = &[
    "transitionType",
    "transitionDuration",
    "transitionSmart",
    "transitionSampleRestriction",
    "replayGainMode",
    "replayGainSmartGain",
    "remoteReplayGain",
    "plugin.dontstopthemusic:provider",
    "adventurous",
    "scrobbleTo",
];

/// Default server preference values (subset of `Slim::Utils::Prefs::init`).
pub fn server_defaults() -> PrefMap {
    let mut m = PrefMap::new();
    let defaults = [
        ("httpport", json!(9000)),
        // the same for every player (SERVER_WIDE)
        ("transitionType", json!(0)),
        ("transitionDuration", json!(10)),
        ("transitionSmart", json!(1)),
        ("transitionSampleRestriction", json!(0)),
        ("replayGainMode", json!(0)),
        ("replayGainSmartGain", json!(1)),
        ("remoteReplayGain", json!(-5)),
        ("cliport", json!(9090)),
        ("language", json!("EN")),
        ("mediadirs", json!([])),
        ("playlistdir", json!("")),
        ("videodirs", json!([])),
        ("videoTranscode", json!("auto")),
        ("videoEncoder", json!("auto")),
        ("videoSubtitles", json!("")),
        ("ignoredarticles", json!("The El La Los Las Le Les")),
        ("splitList", json!(";")),
        ("groupdiscs", json!(1)),
        ("playtrackalbum", json!(1)),
        ("persistPlaylists", json!(1)),
        ("reshuffleOnRepeat", json!(0)),
        ("composerInArtists", json!(0)),
        ("conductorInArtists", json!(0)),
        ("bandInArtists", json!(0)),
        ("trackartistInArtists", json!(0)),
        ("variousArtistAutoIdentification", json!(1)),
        ("useUnifiedArtistsList", json!(0)),
        ("useTPE2AsAlbumArtist", json!(0)),
        ("useBandAsAlbumArtist", json!(0)),
        ("variousArtistsString", json!("Various Artists")),
        ("noGenreString", json!("No Genre")),
        ("searchSubString", json!(0)),
        ("browseagelimit", json!(100)),
        ("bufferSecs", json!(3)),
        ("remotestreamtimeout", json!(15)),
        ("maxRedirects", json!(7)),
        ("maxPlaylistLength", json!(2500)),
        ("precacheArtwork", json!(1)),
        // network devices as players (bridge::devices), and ones given by hand
        ("bridgeUpnp", json!(0)),
        ("bridgeChromecast", json!(0)),
        ("bridgeAirplay", json!(0)),
        ("upnpRenderers", json!([])),
        ("chromecastHosts", json!([])),
        ("airplayHosts", json!([])),
        // players fetch internet radio from the station themselves (Lyrion's way) instead of
        // through the server, which then can't show its spectrum bars
        ("radioDirect", json!(0)),
        // the web UI's saved Table views (api::model::TableView)
        ("tableViews", json!([])),
        // watch the music folders (Lyrion's default is off)
        ("autorescan", json!(1)),
        ("disableStatistics", json!(0)),
        ("filterHosts", json!(0)),
        ("allowedHosts", json!("")),
        ("csrfProtectionLevel", json!(0)),
        ("authorize", json!(0)),
        ("username", json!("")),
        ("password", json!("")),
        ("insecureHTTPS", json!(0)),
        ("longdateFormat", json!("%A, %B |%d, %Y")),
        ("shortdateFormat", json!("%m/%d/%Y")),
        ("timeFormat", json!("|%I:%M %p")),
        ("showArtist", json!(0)),
        ("showYear", json!(0)),
        (
            "titleFormat",
            json!([
                "TITLE",
                "DISC-TRACKNUM. TITLE",
                "TRACKNUM. TITLE",
                "TRACKNUM. ARTIST - TITLE",
                "FILE.EXT",
                "TRACKNUM. TITLE (ARTIST)"
            ]),
        ),
        ("titleFormatWeb", json!(0)),
        ("thumbSize", json!(100)),
        ("syncStartDelay", json!(200)),
        ("syncStartDelayNotify", json!(0)),
        ("libraryname", json!("")),
        ("checkVersion", json!(0)),
        ("disabledextensionsaudio", json!("")),
        ("disabledextensionsplaylist", json!("")),
        ("prioritizeNative", json!(1)),
        ("disabledformats", json!([])),
        ("coverArt", json!("")),
        ("artfolder", json!("")),
        ("onlineArtistImages", json!(0)),
        ("editFiles", json!(0)),
        ("sonicAnalysis", json!(1)),
        ("ignoreDirRE", json!("")),
        ("rank-PLUGIN_FAVORITES_MODULE_NAME", json!(5)),
        ("server_uuid", json!("")),
        ("securitySecret", json!("")),
        ("audiodir", json!("")),
        ("scannerPriority", json!(0)),
        ("transcoding", json!(1)),
        ("webproxy", json!("")),
        ("spotifyBitrate", json!(320)),
        ("spotifyNormalisation", json!(0)),
    ];
    for (k, v) in defaults {
        m.insert(k.to_string(), v);
    }
    m
}

/// Default per-player preference values (`Slim::Player::Player::defaultPrefs` + client defaults).
pub fn player_defaults() -> PrefMap {
    let mut m = PrefMap::new();
    let defaults = [
        ("playername", json!("")),
        ("volume", json!(50)),
        ("mute", json!(0)),
        ("bass", json!(50)),
        ("treble", json!(50)),
        ("pitch", json!(100)),
        ("balance", json!(0)),
        ("power", json!(1)),
        ("repeat", json!(0)),
        ("shuffle", json!(0)),
        ("maxBitrate", json!(0)),
        ("syncVolume", json!(0)),
        ("syncPower", json!(0)),
        ("syncBufferThreshold", json!(128)),
        ("bufferThreshold", json!(255)),
        ("digitalVolumeControl", json!(1)),
        ("preampVolumeControl", json!(0)),
        ("powerOffDac", json!(0)),
        ("disableDac", json!(0)),
        ("polarityInversion", json!(0)),
        ("outputChannels", json!(0)),
        ("fadeInDuration", json!(0)),
        ("playingDisplayMode", json!(0)),
        (
            "playingDisplayModes",
            json!([0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]),
        ),
        (
            "menuItem",
            json!([
                "NOW_PLAYING",
                "BROWSE_MUSIC",
                "RADIO",
                "PLUGIN_MY_APPS_MODULE_NAME",
                "FAVORITES",
                "PLUGIN_APP_GALLERY_MODULE_NAME",
                "SETTINGS"
            ]),
        ),
        ("alarmsEnabled", json!(1)),
        ("alarmDefaultVolume", json!(50)),
        ("alarmSnoozeSeconds", json!(540)),
        ("alarmTimeoutSeconds", json!(3600)),
        ("alarmfadeseconds", json!(1)),
        ("alarms", json!({})),
        ("presets", json!([])),
        ("powerOnBrightness", json!(4)),
        ("powerOffBrightness", json!(1)),
        ("idleBrightness", json!(1)),
        ("screensaver", json!("screensaver")),
        ("idlesaver", json!("nosaver")),
        ("offsaver", json!("SCREENSAVER.datetime")),
        ("screensavertimeout", json!(30)),
        ("scrollMode", json!(0)),
        ("doublesize", json!(0)),
        ("powerOnResume", json!("PauseOff-PlayOn")),
        ("startDelay", json!(0)),
        ("lameQuality", json!(9)),
        ("mp3SilencePrelude", json!(0)),
        ("titleFormatCurr", json!(1)),
        ("titleFormat", json!([5, 1, 3, 6, 0])),
        ("playlist", json!([])),
        ("playlistShuffledList", json!([])),
        ("currentSong", json!(0)),
        ("playingAtPowerOff", json!(0)),
        ("playname", json!("")),
        ("irmap", json!("default.map")),
        ("disabledirsets", json!([])),
        ("alarmSoundEnabled", json!(1)),
    ];
    for (k, v) in defaults {
        m.insert(k.to_string(), v);
    }
    m
}

/// A single namespace of prefs backed by a YAML file.
pub struct PrefStore {
    path: PathBuf,
    defaults: PrefMap,
    values: RwLock<PrefMap>,
    /// For a player's: the server's, which holds the [`SERVER_WIDE`] prefs.
    server: Option<Arc<PrefStore>>,
}

impl PrefStore {
    pub fn load(path: PathBuf, defaults: PrefMap) -> PrefStore {
        let mut values = PrefMap::new();
        if path.exists() {
            match std::fs::read_to_string(&path) {
                Ok(text) => match serde_yaml::from_str::<serde_yaml::Value>(&text) {
                    Ok(y) => {
                        if let Ok(Value::Object(obj)) = serde_json::to_value(y) {
                            values.extend(obj);
                        }
                    }
                    Err(e) => warn!("could not parse {}: {}", path.display(), e),
                },
                Err(e) => warn!("could not read {}: {}", path.display(), e),
            }
        }
        PrefStore {
            path,
            defaults,
            values: RwLock::new(values),
            server: None,
        }
    }

    /// The store that holds `key`: the server's for a [`SERVER_WIDE`] one.
    fn holder(&self, key: &str) -> Option<&PrefStore> {
        self.server
            .as_deref()
            .filter(|_| SERVER_WIDE.contains(&key))
    }

    pub fn get(&self, key: &str) -> Option<Value> {
        if let Some(s) = self.holder(key) {
            return s.get(key);
        }
        self.values
            .read()
            .get(key)
            .cloned()
            .or_else(|| self.defaults.get(key).cloned())
    }

    pub fn get_str(&self, key: &str) -> String {
        match self.get(key) {
            Some(Value::String(s)) => s,
            Some(Value::Null) | None => String::new(),
            Some(v) => v.to_string(),
        }
    }

    pub fn get_i64(&self, key: &str) -> i64 {
        match self.get(key) {
            Some(Value::Number(n)) => n
                .as_i64()
                .unwrap_or_else(|| n.as_f64().map(|f| f as i64).unwrap_or(0)),
            Some(Value::String(s)) => s.trim().parse().unwrap_or(0),
            Some(Value::Bool(b)) => b as i64,
            _ => 0,
        }
    }

    pub fn get_f64(&self, key: &str) -> f64 {
        match self.get(key) {
            Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
            Some(Value::String(s)) => s.trim().parse().unwrap_or(0.0),
            _ => 0.0,
        }
    }

    pub fn get_bool(&self, key: &str) -> bool {
        match self.get(key) {
            Some(Value::Bool(b)) => b,
            Some(Value::String(s)) => !(s.is_empty() || s == "0"),
            Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0) != 0.0,
            _ => false,
        }
    }

    pub fn get_string_list(&self, key: &str) -> Vec<String> {
        match self.get(key) {
            Some(Value::Array(a)) => a
                .into_iter()
                .filter_map(|v| match v {
                    Value::String(s) => Some(s),
                    Value::Null => None,
                    other => Some(other.to_string()),
                })
                .collect(),
            Some(Value::String(s)) if !s.is_empty() => vec![s],
            _ => Vec::new(),
        }
    }

    pub fn exists(&self, key: &str) -> bool {
        if let Some(s) = self.holder(key) {
            return s.exists(key);
        }
        self.values.read().contains_key(key) || self.defaults.contains_key(key)
    }

    /// Set a value unless one is stored already (`Slim::Utils::Prefs::Namespace::init`).
    pub fn init(&self, key: &str, value: Value) {
        if let Some(s) = self.holder(key) {
            return s.init(key, value);
        }
        {
            let mut values = self.values.write();
            if values.contains_key(key) {
                return;
            }
            values.insert(key.to_string(), value);
        }
        self.save();
    }

    /// Set a value and persist.  Returns the previous value.
    pub fn set(&self, key: &str, value: Value) -> Option<Value> {
        if let Some(s) = self.holder(key) {
            return s.set(key, value);
        }
        let old = self.values.write().insert(key.to_string(), value);
        self.save();
        old
    }

    pub fn remove(&self, key: &str) {
        if let Some(s) = self.holder(key) {
            return s.remove(key);
        }
        self.values.write().remove(key);
        self.save();
    }

    pub fn save(&self) {
        let values = self.values.read().clone();
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match serde_yaml::to_string(&values) {
            Ok(text) => {
                let tmp = self.path.with_extension("prefs.tmp");
                if let Err(e) = std::fs::write(&tmp, format!("---\n{}", text))
                    .and_then(|_| std::fs::rename(&tmp, &self.path))
                {
                    warn!("could not write {}: {}", self.path.display(), e);
                }
            }
            Err(e) => warn!("could not serialise prefs: {}", e),
        }
    }
}

/// All preference namespaces.
pub struct Prefs {
    dir: PathBuf,
    pub server: Arc<PrefStore>,
    players: RwLock<BTreeMap<String, Arc<PrefStore>>>,
}

impl Prefs {
    pub fn open(dir: &Path) -> Prefs {
        std::fs::create_dir_all(dir).ok();
        let server = PrefStore::load(dir.join("server.prefs"), server_defaults());
        if server.get_str("server_uuid").is_empty() {
            server.set(
                "server_uuid",
                json!(uuid::Uuid::new_v4().simple().to_string()),
            );
        }
        if server.get_str("securitySecret").is_empty() {
            server.set(
                "securitySecret",
                json!(uuid::Uuid::new_v4().simple().to_string()),
            );
        }
        info!("prefs directory: {}", dir.display());
        let prefs = Prefs {
            dir: dir.to_path_buf(),
            server: Arc::new(server),
            players: RwLock::new(BTreeMap::new()),
        };
        prefs.adopt_server_wide();
        prefs
    }

    /// The [`SERVER_WIDE`] prefs that versions before kept for each player: each takes the
    /// value most players had (the first player's, on a tie), once.
    fn adopt_server_wide(&self) {
        let players: Vec<PrefStore> = self
            .known_players()
            .iter()
            .map(|id| PrefStore::load(self.player_path(id), PrefMap::new()))
            .collect();
        for key in SERVER_WIDE {
            if self.server.values.read().contains_key(*key) {
                continue;
            }
            let mut counts: Vec<(Value, usize)> = Vec::new();
            for p in &players {
                let Some(v) = p.values.read().get(*key).cloned() else {
                    continue;
                };
                match counts.iter_mut().find(|(c, _)| *c == v) {
                    Some((_, n)) => *n += 1,
                    None => counts.push((v, 1)),
                }
            }
            // (the first of the most common)
            let best = counts
                .iter()
                .rev()
                .max_by_key(|(_, n)| *n)
                .map(|(v, _)| v.clone());
            if let Some(v) = best {
                info!("{key}: the same for every player now: {v}");
                self.server.set(key, v);
            }
        }
    }

    fn player_path(&self, id: &str) -> PathBuf {
        let safe: String = id
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        self.dir.join(format!("{}.prefs", safe))
    }

    /// Per-player prefs, created on first use.
    pub fn player(&self, id: &str) -> Arc<PrefStore> {
        if let Some(p) = self.players.read().get(id) {
            return p.clone();
        }
        let mut store = PrefStore::load(self.player_path(id), player_defaults());
        store.server = Some(self.server.clone());
        let store = Arc::new(store);
        self.players.write().insert(id.to_string(), store.clone());
        store
    }

    /// Forget sync groups of a single player: left behind by versions that kept the group id
    /// of the last member when the others left.  Restoring such a group on connect finds no
    /// one to sync with, but the player would still count as grouped.
    pub fn clear_lone_sync_groups(&self) {
        let mut groups: BTreeMap<i64, Vec<Arc<PrefStore>>> = BTreeMap::new();
        for id in self.known_players() {
            let p = self.player(&id);
            let gid = p.get_i64("syncgroupid");
            if gid > 0 {
                groups.entry(gid).or_default().push(p);
            }
        }
        for (gid, members) in groups {
            if let [p] = members.as_slice() {
                info!("forgetting sync group {gid} with a single player");
                p.remove("syncgroupid");
            }
        }
    }

    /// The music folders given on the command line (`--music`, `RMS_MUSIC_DIR`): the saved
    /// folders become these when they differ from what was given last time, as on the first
    /// start or after editing them there.  Otherwise the saved folders stay, so a change in
    /// the settings lasts beyond the next start.
    pub fn music_dirs_given(&self, dirs: Vec<String>) {
        let given = json!(dirs);
        match self.server.get("mediadirsGiven") {
            Some(last) if last == given => {}
            // from a version that didn't keep what was given: the saved folders are the ones
            // to keep, if any
            None if !self.server.get_string_list("mediadirs").is_empty() => {
                self.server.set("mediadirsGiven", given);
            }
            _ => {
                self.server.set("mediadirs", given.clone());
                self.server.set("mediadirsGiven", given);
            }
        }
    }

    /// Ids of players that have a prefs file on disk (used to list "known" players).
    pub fn known_players(&self) -> Vec<String> {
        let mut ids: Vec<String> = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&self.dir) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if let Some(stem) = name.strip_suffix(".prefs") {
                    if stem.len() == 17 && stem.matches('_').count() == 5 {
                        ids.push(stem.replace('_', ":"));
                    }
                }
            }
        }
        ids
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let prefs = Prefs::open(dir.path());
        assert_eq!(prefs.server.get_i64("httpport"), 9000);
        prefs.server.set("httpport", json!(9001));
        prefs.player("00:04:20:aa:bb:cc").set("volume", json!(33));
        let again = Prefs::open(dir.path());
        assert_eq!(again.server.get_i64("httpport"), 9001);
        assert_eq!(again.player("00:04:20:aa:bb:cc").get_i64("volume"), 33);
        assert_eq!(again.known_players(), vec!["00:04:20:aa:bb:cc"]);
        assert!(!again.server.get_str("server_uuid").is_empty());
    }

    #[test]
    fn music_folders_given_at_start_dont_undo_the_settings() {
        let dir = tempfile::tempdir().unwrap();
        let prefs = Prefs::open(dir.path());
        let saved = |p: &Prefs| p.server.get_string_list("mediadirs");
        // the first start sets them
        prefs.music_dirs_given(vec!["/srv/music".into()]);
        assert_eq!(saved(&prefs), ["/srv/music"]);
        // changed in the settings, they stay through starts given the same
        prefs
            .server
            .set("mediadirs", json!(["/srv/music", "/mnt/more"]));
        let again = Prefs::open(dir.path());
        again.music_dirs_given(vec!["/srv/music".into()]);
        assert_eq!(saved(&again), ["/srv/music", "/mnt/more"]);
        // given something else, they become that
        again.music_dirs_given(vec!["/data/music".into()]);
        assert_eq!(saved(&again), ["/data/music"]);
    }

    #[test]
    fn music_folders_saved_before_the_upgrade_stay() {
        let dir = tempfile::tempdir().unwrap();
        let prefs = Prefs::open(dir.path());
        prefs.server.set("mediadirs", json!(["/mnt/changed"]));
        prefs.music_dirs_given(vec!["/srv/music".into()]);
        assert_eq!(prefs.server.get_string_list("mediadirs"), ["/mnt/changed"]);
        // and a later change to what's given applies
        prefs.music_dirs_given(vec!["/data/music".into()]);
        assert_eq!(prefs.server.get_string_list("mediadirs"), ["/data/music"]);
    }

    #[test]
    fn server_wide_prefs_are_the_same_for_every_player() {
        let dir = tempfile::tempdir().unwrap();
        let prefs = Prefs::open(dir.path());
        let (a, b) = (
            prefs.player("00:04:20:00:00:01"),
            prefs.player("00:04:20:00:00:02"),
        );
        a.set("transitionType", json!(1));
        assert_eq!(b.get_i64("transitionType"), 1);
        assert_eq!(prefs.server.get_i64("transitionType"), 1);
        assert!(!b.exists("scrobbleTo"));
        b.set("scrobbleTo", json!(["me"]));
        assert_eq!(a.get_string_list("scrobbleTo"), ["me"]);
        // the rest stay each player's own
        a.set("volume", json!(20));
        assert_eq!(b.get_i64("volume"), 50);
        let again = Prefs::open(dir.path());
        assert_eq!(
            again.player("00:04:20:00:00:03").get_i64("transitionType"),
            1
        );
    }

    #[test]
    fn player_values_from_before_become_the_servers() {
        let dir = tempfile::tempdir().unwrap();
        for (mac, gain) in [
            ("00_04_20_00_00_01", 2),
            ("00_04_20_00_00_02", 1),
            ("00_04_20_00_00_03", 2),
        ] {
            std::fs::write(
                dir.path().join(format!("{mac}.prefs")),
                format!("---\nreplayGainMode: {gain}\nadventurous: 30\n"),
            )
            .unwrap();
        }
        let prefs = Prefs::open(dir.path());
        assert_eq!(prefs.server.get_i64("replayGainMode"), 2);
        assert_eq!(
            prefs.player("00:04:20:00:00:02").get_i64("replayGainMode"),
            2
        );
        assert_eq!(prefs.player("00:04:20:00:00:02").get_i64("adventurous"), 30);
        // once: a later change stands
        prefs.server.set("replayGainMode", json!(0));
        assert_eq!(Prefs::open(dir.path()).server.get_i64("replayGainMode"), 0);
    }

    #[test]
    fn sync_groups_of_one_player_are_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let prefs = Prefs::open(dir.path());
        prefs
            .player("00:04:20:00:00:01")
            .set("syncgroupid", json!(11));
        prefs
            .player("00:04:20:00:00:02")
            .set("syncgroupid", json!(11));
        prefs
            .player("00:04:20:00:00:03")
            .set("syncgroupid", json!(22));
        let again = Prefs::open(dir.path());
        again.clear_lone_sync_groups();
        assert_eq!(again.player("00:04:20:00:00:01").get_i64("syncgroupid"), 11);
        assert_eq!(again.player("00:04:20:00:00:02").get_i64("syncgroupid"), 11);
        assert_eq!(again.player("00:04:20:00:00:03").get_i64("syncgroupid"), 0);
        let reread = Prefs::open(dir.path());
        assert_eq!(reread.player("00:04:20:00:00:03").get_i64("syncgroupid"), 0);
    }
}
