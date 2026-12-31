//! The library database: schema, migrations and the connection pool.
//!
//! The schema is RMS's own (documented in `docs/library-schema.md`); the LMS queries in
//! [`crate::queries`] translate it into what Squeezebox clients expect.  `PRAGMA user_version`
//! holds the schema version and [`MIGRATIONS`] brings an older database up to date.
//!
//! A database left by an earlier RMS release, which used Lyrion's schema, is converted on
//! first open: the file is copied to `<name>.lms-backup` first, then play counts, ratings and
//! "added" dates move to `track_stats`, and sonic analysis / loudness results are kept aside
//! (`legacy_analysis`) until the next scan matches them to tracks again.  The rest of the
//! old library is rebuilt by that scan.  The conversion runs in one transaction: if anything
//! fails, the old database is left as it was.

use std::path::{Path, PathBuf};

use r2d2::Pool;
use r2d2_sqlite::SqliteConnectionManager;
use rusqlite::{Connection, OptionalExtension};

pub type DbPool = Pool<SqliteConnectionManager>;
pub type PooledConn = r2d2::PooledConnection<SqliteConnectionManager>;

/// Schema version written to `PRAGMA user_version`.
pub const SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;

/// `MIGRATIONS[n]` takes a database from version `n` to `n + 1`.
pub const MIGRATIONS: &[&str] = &[
    SCHEMA_V1,
    SCHEMA_V2_SEARCH,
    SCHEMA_V3_REMOTE,
    SCHEMA_V4_DISCOVER,
    SCHEMA_V5_SCROBBLE,
    SCHEMA_V6_RELEASES,
    SCHEMA_V7_TAG_EDITS,
    SCHEMA_V8_FILE_MOVES,
    SCHEMA_V9_RELEASE_ART,
    SCHEMA_V10_TRACK_COVERS,
    SCHEMA_V11_EFFNET,
    SCHEMA_V12_SPECTRUM,
    SCHEMA_V13_EFFNET_COLUMNS,
    SCHEMA_V14_VIDEOS,
    SCHEMA_V15_VIDEO_WATCHING,
];

const SCHEMA_V1: &str = r#"
CREATE TABLE meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
) STRICT, WITHOUT ROWID;

-- Everything the scanner found on disk: directories, audio files, cue sheets, playlist files.
CREATE TABLE files (
  id    INTEGER PRIMARY KEY,
  url   TEXT NOT NULL UNIQUE,
  kind  TEXT NOT NULL CHECK (kind IN ('dir', 'audio', 'cue', 'playlist')),
  -- how an audio file is split into tracks: whole (NULL), by its own cue sheet
  -- ('embedded') or by a separate .cue file ('external')
  cue   TEXT CHECK (cue IN ('embedded', 'external')),
  mtime INTEGER NOT NULL DEFAULT 0,
  size  INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX files_kind ON files (kind);

CREATE TABLE artists (
  id          INTEGER PRIMARY KEY,
  name        TEXT NOT NULL,
  name_sort   TEXT NOT NULL,
  name_search TEXT NOT NULL,
  mbid        TEXT,
  portrait    TEXT,  -- file URL of the artist's picture
  portrait_id TEXT   -- served at /contributor/<portrait_id>/image
) STRICT;
CREATE INDEX artists_name ON artists (name);
CREATE INDEX artists_name_sort ON artists (name_sort);
CREATE INDEX artists_name_search ON artists (name_search);
CREATE INDEX artists_mbid ON artists (mbid);
CREATE INDEX artists_portrait_id ON artists (portrait_id);

CREATE TABLE albums (
  id           INTEGER PRIMARY KEY,
  title        TEXT NOT NULL,
  title_sort   TEXT NOT NULL,
  title_search TEXT NOT NULL,
  -- title and artists' search keys, for multi-word search
  search_text  TEXT,
  -- album artist; Various Artists for a compilation
  artist_id    INTEGER REFERENCES artists (id) ON DELETE SET NULL,
  -- NULL while not yet decided by the scanner
  compilation  INTEGER CHECK (compilation IN (0, 1)),
  year         INTEGER NOT NULL DEFAULT 0,  -- 0: unknown
  disc         INTEGER,
  disc_count   INTEGER,
  release_type TEXT NOT NULL DEFAULT 'ALBUM',
  replay_gain  REAL,
  replay_peak  REAL,
  mbid         TEXT,
  artwork      TEXT  -- cover id of the track whose picture stands for the album
) STRICT;
CREATE INDEX albums_title ON albums (title);
CREATE INDEX albums_title_sort ON albums (title_sort);
CREATE INDEX albums_title_search ON albums (title_search);
CREATE INDEX albums_artist ON albums (artist_id);
CREATE INDEX albums_year ON albums (year);
CREATE INDEX albums_mbid ON albums (mbid);

CREATE TABLE works (
  id           INTEGER PRIMARY KEY,
  composer_id  INTEGER NOT NULL REFERENCES artists (id) ON DELETE CASCADE,
  title        TEXT NOT NULL,
  title_sort   TEXT NOT NULL,
  title_search TEXT NOT NULL,
  UNIQUE (composer_id, title_search)
) STRICT;

CREATE TABLE genres (
  id          INTEGER PRIMARY KEY,
  name        TEXT NOT NULL,
  name_sort   TEXT NOT NULL,
  name_search TEXT NOT NULL UNIQUE
) STRICT;
CREATE INDEX genres_name_sort ON genres (name_sort);

-- A playable track: a whole audio file, or a segment of one (cue sheets).
CREATE TABLE tracks (
  id            INTEGER PRIMARY KEY,
  file_id       INTEGER NOT NULL REFERENCES files (id) ON DELETE CASCADE,
  url           TEXT NOT NULL UNIQUE,  -- file URL, plus #start-end for a segment
  cue_start     REAL,
  cue_end       REAL,
  -- identifies the audio across moves and renames (see scanner::fingerprint)
  fingerprint   TEXT,
  title         TEXT NOT NULL,
  title_sort    TEXT NOT NULL,
  title_search  TEXT NOT NULL,
  -- title, album and artists' search keys, for multi-word search
  search_text   TEXT,
  album_id      INTEGER REFERENCES albums (id) ON DELETE SET NULL,
  artist_id     INTEGER REFERENCES artists (id) ON DELETE SET NULL,  -- primary artist
  work_id       INTEGER REFERENCES works (id) ON DELETE SET NULL,
  track_number  INTEGER,
  disc          INTEGER,
  disc_subtitle TEXT,
  year          INTEGER NOT NULL DEFAULT 0,  -- 0: unknown
  duration      REAL,                        -- seconds
  format        TEXT NOT NULL,               -- flc, mp3, mp4, alc, ogg, ops, wav, aif, …
  bitrate       INTEGER,
  vbr           INTEGER NOT NULL DEFAULT 0,
  sample_rate   INTEGER,
  sample_size   INTEGER,
  channels      INTEGER,
  lossless      INTEGER NOT NULL DEFAULT 0,
  big_endian    INTEGER,
  block_align   INTEGER,
  audio_offset  INTEGER,
  audio_size    INTEGER,
  bpm           INTEGER,
  tag_version   TEXT,
  replay_gain   REAL,
  replay_peak   REAL,
  mbid          TEXT,
  lyrics        TEXT,
  subtitle      TEXT,
  grouping      TEXT,
  performance   TEXT,
  -- embedded picture length, picture file path, or '0' for none
  cover         TEXT,
  cover_id      TEXT,
  added_at      INTEGER NOT NULL,
  updated_at    INTEGER NOT NULL
) STRICT;
CREATE INDEX tracks_file ON tracks (file_id);
CREATE INDEX tracks_album ON tracks (album_id);
CREATE INDEX tracks_artist ON tracks (artist_id);
CREATE INDEX tracks_work ON tracks (work_id);
CREATE INDEX tracks_title_sort ON tracks (title_sort);
CREATE INDEX tracks_year ON tracks (year);
CREATE INDEX tracks_cover_id ON tracks (cover_id);
CREATE INDEX tracks_fingerprint ON tracks (fingerprint);

-- `role`: 1 artist, 2 composer, 3 conductor, 4 band, 5 album artist, 6 track artist,
-- 7 lyricist, … (config::CONTRIBUTOR_ROLES)
CREATE TABLE track_artists (
  track_id  INTEGER NOT NULL REFERENCES tracks (id) ON DELETE CASCADE,
  artist_id INTEGER NOT NULL REFERENCES artists (id) ON DELETE CASCADE,
  role      INTEGER NOT NULL,
  position  INTEGER NOT NULL,  -- order of appearance in the tags
  PRIMARY KEY (track_id, role, artist_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX track_artists_artist ON track_artists (artist_id, role);

CREATE TABLE album_artists (
  album_id  INTEGER NOT NULL REFERENCES albums (id) ON DELETE CASCADE,
  artist_id INTEGER NOT NULL REFERENCES artists (id) ON DELETE CASCADE,
  role      INTEGER NOT NULL,
  PRIMARY KEY (album_id, role, artist_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX album_artists_artist ON album_artists (artist_id, role);

CREATE TABLE track_genres (
  track_id INTEGER NOT NULL REFERENCES tracks (id) ON DELETE CASCADE,
  genre_id INTEGER NOT NULL REFERENCES genres (id) ON DELETE CASCADE,
  PRIMARY KEY (track_id, genre_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX track_genres_genre ON track_genres (genre_id);

CREATE TABLE track_comments (
  track_id INTEGER NOT NULL REFERENCES tracks (id) ON DELETE CASCADE,
  position INTEGER NOT NULL,
  text     TEXT NOT NULL,
  PRIMARY KEY (track_id, position)
) STRICT, WITHOUT ROWID;

-- 'saved': in the playlist folder (listed as playlists); 'file': a playlist file elsewhere
-- (reached through folders); 'cue': a cue sheet.
CREATE TABLE playlists (
  id          INTEGER PRIMARY KEY,
  file_id     INTEGER UNIQUE REFERENCES files (id) ON DELETE CASCADE,
  url         TEXT NOT NULL UNIQUE,
  kind        TEXT NOT NULL CHECK (kind IN ('saved', 'file', 'cue')),
  name        TEXT NOT NULL,
  name_sort   TEXT NOT NULL,
  name_search TEXT NOT NULL
) STRICT;
CREATE INDEX playlists_kind ON playlists (kind, name_sort);

CREATE TABLE playlist_items (
  playlist_id INTEGER NOT NULL REFERENCES playlists (id) ON DELETE CASCADE,
  position    INTEGER NOT NULL,
  url         TEXT NOT NULL,
  PRIMARY KEY (playlist_id, position)
) STRICT, WITHOUT ROWID;
CREATE INDEX playlist_items_url ON playlist_items (url);

-- What listeners did.  Kept when tracks are rescanned or the library is wiped, and found
-- again for a moved file by MusicBrainz id or fingerprint.
CREATE TABLE track_stats (
  id          INTEGER PRIMARY KEY,
  url         TEXT NOT NULL UNIQUE,
  mbid        TEXT,
  fingerprint TEXT,
  added_at    INTEGER NOT NULL,
  rating      INTEGER,
  play_count  INTEGER NOT NULL DEFAULT 0,
  last_played INTEGER
) STRICT;
CREATE INDEX track_stats_mbid ON track_stats (mbid);
CREATE INDEX track_stats_fingerprint ON track_stats (fingerprint);

-- Sonic analysis (bliss features) and loudness per audio content.  Kept across wipes; a
-- changed or moved file finds its analysis by fingerprint.  NULL features / loudness: could
-- not be measured.  `loudness` in LUFS, `peak` linear true peak.
CREATE TABLE track_analysis (
  fingerprint TEXT PRIMARY KEY,
  version     INTEGER NOT NULL,
  features    BLOB,
  loudness    REAL,
  peak        REAL,
  analyzed_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
"#;

/// Full-text indexes over the search keys (`search_text`: title, album and artists of a
/// track or album; `name_search` of an artist), so multi-word search is an index lookup
/// instead of a scan of every row.  They hold no text of their own (`content=`) and
/// triggers keep them in step with their tables.
const SCHEMA_V2_SEARCH: &str = r#"
CREATE VIRTUAL TABLE tracks_fts USING fts5 (
  search_text, content = 'tracks', content_rowid = 'id',
  tokenize = 'unicode61 remove_diacritics 2', prefix = '1 2 3'
);
CREATE VIRTUAL TABLE albums_fts USING fts5 (
  search_text, content = 'albums', content_rowid = 'id',
  tokenize = 'unicode61 remove_diacritics 2', prefix = '1 2 3'
);
CREATE VIRTUAL TABLE artists_fts USING fts5 (
  name_search, content = 'artists', content_rowid = 'id',
  tokenize = 'unicode61 remove_diacritics 2', prefix = '1 2 3'
);

CREATE TRIGGER tracks_fts_insert AFTER INSERT ON tracks BEGIN
  INSERT INTO tracks_fts (rowid, search_text) VALUES (new.id, new.search_text);
END;
CREATE TRIGGER tracks_fts_delete AFTER DELETE ON tracks BEGIN
  INSERT INTO tracks_fts (tracks_fts, rowid, search_text) VALUES ('delete', old.id, old.search_text);
END;
CREATE TRIGGER tracks_fts_update AFTER UPDATE OF search_text ON tracks BEGIN
  INSERT INTO tracks_fts (tracks_fts, rowid, search_text) VALUES ('delete', old.id, old.search_text);
  INSERT INTO tracks_fts (rowid, search_text) VALUES (new.id, new.search_text);
END;

CREATE TRIGGER albums_fts_insert AFTER INSERT ON albums BEGIN
  INSERT INTO albums_fts (rowid, search_text) VALUES (new.id, new.search_text);
END;
CREATE TRIGGER albums_fts_delete AFTER DELETE ON albums BEGIN
  INSERT INTO albums_fts (albums_fts, rowid, search_text) VALUES ('delete', old.id, old.search_text);
END;
CREATE TRIGGER albums_fts_update AFTER UPDATE OF search_text ON albums BEGIN
  INSERT INTO albums_fts (albums_fts, rowid, search_text) VALUES ('delete', old.id, old.search_text);
  INSERT INTO albums_fts (rowid, search_text) VALUES (new.id, new.search_text);
END;

CREATE TRIGGER artists_fts_insert AFTER INSERT ON artists BEGIN
  INSERT INTO artists_fts (rowid, name_search) VALUES (new.id, new.name_search);
END;
CREATE TRIGGER artists_fts_delete AFTER DELETE ON artists BEGIN
  INSERT INTO artists_fts (artists_fts, rowid, name_search) VALUES ('delete', old.id, old.name_search);
END;
CREATE TRIGGER artists_fts_update AFTER UPDATE OF name_search ON artists BEGIN
  INSERT INTO artists_fts (artists_fts, rowid, name_search) VALUES ('delete', old.id, old.name_search);
  INSERT INTO artists_fts (rowid, name_search) VALUES (new.id, new.name_search);
END;

INSERT INTO tracks_fts (tracks_fts) VALUES ('rebuild');
INSERT INTO albums_fts (albums_fts) VALUES ('rebuild');
INSERT INTO artists_fts (artists_fts) VALUES ('rebuild');
"#;

/// Tracks heard from streaming services (`remote_tracks`, see [`crate::remote`]), the ISRC of
/// local tracks and audio fingerprints (`track_chromaprint`, see [`crate::print`]) to tell when
/// a streamed track is one the library has, and rhythm and key analysis (`track_rhythm`, see
/// [`crate::rhythm`]).  None of it comes from the music
/// folders, so a wipe keeps it; `isrc` fills in as files are rescanned.
const SCHEMA_V3_REMOTE: &str = r#"
ALTER TABLE tracks ADD COLUMN isrc TEXT;
CREATE INDEX tracks_isrc ON tracks (isrc);

-- A track of a streaming service, known from playing it: its metadata only.  `url` plays it
-- (`spotify://track:<id>`); `fingerprint` (`<source>:<source_id>`) keys its analysis in
-- `track_analysis` and `track_rhythm`, as a local track's audio fingerprint does.
-- `artist_keys`: the artists' search keys as `|key|key|`; `match_key`: first artist and
-- title search keys, to find the same song in the library when there is no ISRC.
CREATE TABLE remote_tracks (
  id          INTEGER PRIMARY KEY,
  source      TEXT NOT NULL,
  source_id   TEXT NOT NULL,
  url         TEXT NOT NULL UNIQUE,
  fingerprint TEXT NOT NULL UNIQUE,
  title       TEXT NOT NULL,
  artists     TEXT NOT NULL,  -- names, separated by U+001F
  artist_keys TEXT NOT NULL,
  match_key   TEXT NOT NULL,
  album       TEXT,
  year        INTEGER,
  duration    REAL,            -- seconds
  isrc        TEXT,
  cover       TEXT,            -- image URL
  -- the audio fingerprint of the library's copy of the same recording (by Chromaprint)
  local_match TEXT,
  added_at    INTEGER NOT NULL,
  updated_at  INTEGER NOT NULL,
  UNIQUE (source, source_id)
) STRICT;
CREATE INDEX remote_tracks_isrc ON remote_tracks (isrc);
CREATE INDEX remote_tracks_match ON remote_tracks (match_key);

-- What MusicBrainz says about the audio with that fingerprint (local tracks' audio
-- fingerprint, or `<source>:<id>` for streamed tracks), as crate::musicbrainz stores it: the
-- recording, its ISRC and genres (names separated by U+001F), how it was found
-- (`tag`, `isrc`, `acoustid`, `search`; `none`: not found).  It fills in what tags leave out.
CREATE TABLE track_musicbrainz (
  fingerprint  TEXT PRIMARY KEY,
  mbid         TEXT,
  isrc         TEXT,
  artist_mbid  TEXT,
  genres       TEXT,
  how          TEXT NOT NULL,
  looked_up_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

-- Chromaprint audio fingerprint (crate::print) of the first two minutes of the audio with that
-- fingerprint, to recognise the same recording in the library and a stream.
CREATE TABLE track_chromaprint (
  fingerprint TEXT PRIMARY KEY,
  version     INTEGER NOT NULL,
  print       BLOB,
  duration    REAL,
  analyzed_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

-- Tempo, beats, key and energy of the audio with that fingerprint (crate::rhythm), for
-- transitions; kept across wipes like `track_analysis`.  NULL `rhythm`: could not be measured.
CREATE TABLE track_rhythm (
  fingerprint TEXT PRIMARY KEY,
  version     INTEGER NOT NULL,
  bpm         REAL,
  camelot     TEXT,
  rhythm      BLOB,
  analyzed_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
"#;

/// Discovery ([`crate::discover`]): skips counted with the listening history, the
/// recordings found through ListenBrainz and what became of them, and a cache of web
/// service answers.
const SCHEMA_V4_DISCOVER: &str = r#"
-- played for less than 30 seconds before something else started
ALTER TABLE track_stats ADD COLUMN skip_count INTEGER NOT NULL DEFAULT 0;

-- A recording a mix proposed from outside what was played (similar to a seed, by a similar
-- artist): what plays it (a library file, a streamed track, or none found) and how it went:
-- `new` (not played yet), `played`, `rejected` (skipped within 30 seconds).
CREATE TABLE discovered (
  url         TEXT PRIMARY KEY,
  mbid        TEXT,
  title       TEXT NOT NULL,
  artist      TEXT NOT NULL,
  artist_key  TEXT NOT NULL,   -- the artist's search key
  artist_mbid TEXT,
  because     TEXT,            -- the seed recording or artist it is similar to
  status      TEXT NOT NULL,
  added_at    INTEGER NOT NULL,
  updated_at  INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
CREATE INDEX discovered_mbid ON discovered (mbid);
CREATE INDEX discovered_artist ON discovered (artist_key);

-- Answers of web services (ListenBrainz similarities, …), by request, for a while.
CREATE TABLE web_cache (
  key        TEXT PRIMARY KEY,
  body       TEXT NOT NULL,
  fetched_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
"#;

/// Listens waiting to be sent to a scrobbling service ([`crate::scrobble`]).
const SCHEMA_V5_SCROBBLE: &str = r#"
CREATE TABLE scrobble_queue (
  id          INTEGER PRIMARY KEY,
  account     TEXT NOT NULL,     -- `listenbrainz:<user name>`
  listened_at INTEGER NOT NULL,  -- when it started playing (Unix time)
  payload     TEXT NOT NULL,     -- the listen as the service takes it (JSON)
  attempts    INTEGER NOT NULL DEFAULT 0,
  last_error  TEXT
) STRICT;
CREATE INDEX scrobble_queue_account ON scrobble_queue (account, id);
"#;

/// Album matching ([`crate::releases`]): the MusicBrainz releases fetched, and the release
/// each track's audio was matched to.  Kept across wipes, like `track_musicbrainz`.
const SCHEMA_V6_RELEASES: &str = r#"
-- A MusicBrainz release as crate::releases::Release (JSON): title, artist, date, label,
-- media and their tracks.
CREATE TABLE mb_releases (
  mbid       TEXT PRIMARY KEY,
  body       TEXT NOT NULL,
  fetched_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

-- The release the album holding the audio with that fingerprint was matched to, and which of
-- its tracks the audio is (`medium`, `position`; NULL: none of them).  All of an album's
-- tracks are matched together.  `how`: `tag` (the tags name the release), `auto`, `user`
-- (chosen), `none` (no release found: `release_mbid` NULL).  `score` 0-1; `candidates`: the
-- releases considered, as JSON `[{"mbid": …, "score": …}]`.
CREATE TABLE track_release (
  fingerprint  TEXT PRIMARY KEY,
  release_mbid TEXT,
  medium       INTEGER,
  position     INTEGER,
  score        REAL,
  how          TEXT NOT NULL,
  candidates   TEXT,
  matched_at   INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
CREATE INDEX track_release_release ON track_release (release_mbid);
"#;

/// Tags RMS wrote into music files ([`crate::tagwrite`]), to undo them.
const SCHEMA_V7_TAG_EDITS: &str = r#"
-- One file's tags as they were (`before`) and as written (`after`): JSON objects of field
-- name to value (null: absent).  `batch` groups the files changed together (an album).
CREATE TABLE tag_edits (
  id         INTEGER PRIMARY KEY,
  batch      INTEGER NOT NULL,
  url        TEXT NOT NULL,
  album      TEXT,
  before     TEXT NOT NULL,
  after      TEXT NOT NULL,
  applied_at INTEGER NOT NULL,
  undone_at  INTEGER
) STRICT;
CREATE INDEX tag_edits_batch ON tag_edits (batch);
"#;

/// Files RMS moved or renamed ([`crate::organize`]) join the journal of tag changes.
const SCHEMA_V8_FILE_MOVES: &str = r#"
-- `tags`: `before` and `after` are tag values; `move`: a file moved, `{"url": …}` each
-- (`url` is where it went).
ALTER TABLE tag_edits ADD COLUMN kind TEXT NOT NULL DEFAULT 'tags';
"#;

/// The Cover Art Archive's front covers of releases ([`crate::releaseart`]), for albums without
/// art of their own.  Kept across wipes.
const SCHEMA_V9_RELEASE_ART: &str = r#"
-- `path`: the front cover, in the library's cache folder (`release-art/`); NULL: the archive
-- has none (asked again after a while).
CREATE TABLE release_art (
  release_mbid TEXT PRIMARY KEY,
  path         TEXT,
  fetched_at   INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
"#;

/// The release whose cover stands for a track outside a matched album
/// ([`crate::releaseart`]).  Kept across wipes.
/// What kind of music each audio is, by EffNet-Discogs ([`crate::effnet`]), keyed by the
/// audio fingerprint like `track_analysis` (kept by a wipe).
const SCHEMA_V11_EFFNET: &str = r#"
CREATE TABLE track_effnet (
  fingerprint TEXT PRIMARY KEY,
  version     INTEGER NOT NULL,
  embedding   BLOB,  -- 1280 numbers, half precision little-endian; NULL: could not be analysed
  labels      TEXT   -- JSON: styles, moods, themes, instruments
) STRICT, WITHOUT ROWID;
"#;

/// Spectrum bars ([`crate::spectrum`]) of each audio, keyed by the audio fingerprint like
/// `track_analysis` (kept by a wipe).
const SCHEMA_V12_SPECTRUM: &str = r#"
CREATE TABLE track_spectrum (
  fingerprint TEXT PRIMARY KEY,
  version     INTEGER NOT NULL,
  curve       BLOB   -- 20 readings a second, four 4-bit levels each; NULL: could not be decoded
) STRICT, WITHOUT ROWID;
"#;

/// EffNet's moods and likeliest labels as columns of `track_effnet` (also in `labels`), so
/// the Table filters and sorts on them without reading JSON; filled in from `labels`.
const SCHEMA_V13_EFFNET_COLUMNS: &str = r#"
ALTER TABLE track_effnet ADD COLUMN style TEXT;       -- likeliest Discogs style, "Genre---Style"
ALTER TABLE track_effnet ADD COLUMN theme TEXT;       -- likeliest MTG-Jamendo theme
ALTER TABLE track_effnet ADD COLUMN instrument TEXT;  -- likeliest instrument
-- moods and qualities, 0-1
ALTER TABLE track_effnet ADD COLUMN happy REAL;
ALTER TABLE track_effnet ADD COLUMN sad REAL;
ALTER TABLE track_effnet ADD COLUMN relaxed REAL;
ALTER TABLE track_effnet ADD COLUMN aggressive REAL;
ALTER TABLE track_effnet ADD COLUMN party REAL;
ALTER TABLE track_effnet ADD COLUMN acoustic REAL;
ALTER TABLE track_effnet ADD COLUMN electronic REAL;
ALTER TABLE track_effnet ADD COLUMN danceable REAL;
ALTER TABLE track_effnet ADD COLUMN voice REAL;
ALTER TABLE track_effnet ADD COLUMN approachability REAL;
ALTER TABLE track_effnet ADD COLUMN engagement REAL;
UPDATE track_effnet SET
  style = json_extract(labels, '$.styles[0][0]'),
  theme = json_extract(labels, '$.themes[0][0]'),
  instrument = json_extract(labels, '$.instruments[0][0]'),
  happy = (SELECT json_extract(x.value, '$[1]') FROM json_each(labels, '$.moods') x WHERE json_extract(x.value, '$[0]') = 'happy'),
  sad = (SELECT json_extract(x.value, '$[1]') FROM json_each(labels, '$.moods') x WHERE json_extract(x.value, '$[0]') = 'sad'),
  relaxed = (SELECT json_extract(x.value, '$[1]') FROM json_each(labels, '$.moods') x WHERE json_extract(x.value, '$[0]') = 'relaxed'),
  aggressive = (SELECT json_extract(x.value, '$[1]') FROM json_each(labels, '$.moods') x WHERE json_extract(x.value, '$[0]') = 'aggressive'),
  party = (SELECT json_extract(x.value, '$[1]') FROM json_each(labels, '$.moods') x WHERE json_extract(x.value, '$[0]') = 'party'),
  acoustic = (SELECT json_extract(x.value, '$[1]') FROM json_each(labels, '$.moods') x WHERE json_extract(x.value, '$[0]') = 'acoustic'),
  electronic = (SELECT json_extract(x.value, '$[1]') FROM json_each(labels, '$.moods') x WHERE json_extract(x.value, '$[0]') = 'electronic'),
  danceable = (SELECT json_extract(x.value, '$[1]') FROM json_each(labels, '$.moods') x WHERE json_extract(x.value, '$[0]') = 'danceable'),
  voice = (SELECT json_extract(x.value, '$[1]') FROM json_each(labels, '$.moods') x WHERE json_extract(x.value, '$[0]') = 'voice'),
  approachability = (SELECT json_extract(x.value, '$[1]') FROM json_each(labels, '$.moods') x WHERE json_extract(x.value, '$[0]') = 'approachability'),
  engagement = (SELECT json_extract(x.value, '$[1]') FROM json_each(labels, '$.moods') x WHERE json_extract(x.value, '$[0]') = 'engagement')
WHERE labels IS NOT NULL;
"#;

/// Video files (`video.rs`): apart from the music, and left alone by a wipe of it.
const SCHEMA_V14_VIDEOS: &str = r#"
CREATE TABLE videos (
  id          INTEGER PRIMARY KEY,
  url         TEXT NOT NULL UNIQUE,
  title       TEXT NOT NULL,
  folder      TEXT NOT NULL,             -- its directory, relative to its video folder ('': the top)
  duration    REAL,                      -- seconds
  width       INTEGER,
  height      INTEGER,
  video_codec TEXT,                      -- 'h264', 'hevc', ...
  pix_fmt     TEXT,                      -- 'yuv420p', ...
  audio_codec TEXT,                      -- of the first audio track; NULL: silent
  start_time  REAL NOT NULL DEFAULT 0,   -- timestamp the file starts at
  reorder_delay REAL NOT NULL DEFAULT 0, -- seconds its frames are reordered over (B-frames)
  size        INTEGER NOT NULL,
  mtime       INTEGER NOT NULL,
  added       INTEGER NOT NULL
) STRICT;
CREATE INDEX videos_folder ON videos (folder);
"#;

/// Watching videos: where one was stopped, and its subtitles.
const SCHEMA_V15_VIDEO_WATCHING: &str = r#"
ALTER TABLE videos ADD COLUMN position REAL;        -- seconds in, where it was stopped; NULL: not begun, or finished
ALTER TABLE videos ADD COLUMN watched INTEGER NOT NULL DEFAULT 0;  -- 1: played to its end
ALTER TABLE videos ADD COLUMN played_at INTEGER;    -- Unix time it last played
ALTER TABLE videos ADD COLUMN subtitles TEXT NOT NULL DEFAULT '[]';  -- its text subtitle tracks (JSON, see video.rs)
ALTER TABLE videos ADD COLUMN subtitle TEXT;        -- the track chosen for it; '': none; NULL: as the settings say
-- (probed again by the next scan, for their subtitle tracks)
UPDATE videos SET mtime = 0;
"#;

const SCHEMA_V10_TRACK_COVERS: &str = r#"
-- For the audio with that fingerprint: the release of its recording whose front cover it shows
-- when it has no art of its own and isn't on a confidently matched album (the album its tags
-- name, else the recording's original album).  NULL: none fits (asked again after a while).
CREATE TABLE track_cover_release (
  fingerprint   TEXT PRIMARY KEY,
  release_mbid  TEXT,
  release_group TEXT,
  chosen_at     INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
"#;

/// Library tables a wipe empties (user data, `track_stats` and `track_analysis`, stays).
pub const CLEAR: &str = r#"
DELETE FROM playlist_items;
DELETE FROM playlists;
DELETE FROM track_comments;
DELETE FROM track_genres;
DELETE FROM album_artists;
DELETE FROM track_artists;
DELETE FROM tracks;
DELETE FROM works;
DELETE FROM albums;
DELETE FROM genres;
DELETE FROM artists;
DELETE FROM files;
DELETE FROM meta WHERE key = 'last_scan';
"#;

pub fn init_connection(c: &mut Connection) -> rusqlite::Result<()> {
    c.busy_timeout(std::time::Duration::from_secs(30))?;
    c.execute_batch(
        "PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -20000;",
    )?;
    // journal_mode returns a row
    let _: String = c.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
    c.create_collation("perllocale", crate::text::collate_cmp)?;
    Ok(())
}

pub fn open_pool(path: &Path) -> anyhow::Result<DbPool> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    {
        let mut c = Connection::open(path)?;
        init_connection(&mut c)?;
        if is_lms_schema(&c)? {
            let backup = backup_path(path);
            tracing::info!(
                "converting the library database to the RMS schema (backup: {})",
                backup.display()
            );
            // VACUUM INTO writes a consistent copy, WAL included
            c.execute("VACUUM INTO ?", [backup.to_string_lossy().as_ref()])?;
            convert_lms(&mut c)?;
        }
        migrate(&mut c)?;
    }
    let manager = SqliteConnectionManager::file(path).with_init(init_connection);
    let pool = Pool::builder().max_size(8).build(manager)?;
    Ok(pool)
}

/// Bring the schema up to [`SCHEMA_VERSION`], one transaction per step.
pub fn migrate(c: &mut Connection) -> rusqlite::Result<()> {
    let mut version: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    while (version as usize) < MIGRATIONS.len() {
        let tx = c.transaction()?;
        tx.execute_batch(MIGRATIONS[version as usize])?;
        version += 1;
        tx.pragma_update(None, "user_version", version)?;
        tx.commit()?;
    }
    Ok(())
}

/// A database written with Lyrion's schema (RMS before its own schema).
fn is_lms_schema(c: &Connection) -> rusqlite::Result<bool> {
    let version: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    Ok(version == 0 && table_exists(c, "metainformation")?)
}

pub fn table_exists(c: &Connection, name: &str) -> rusqlite::Result<bool> {
    Ok(c.query_row(
        "SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?",
        [name],
        |_| Ok(()),
    )
    .optional()?
    .is_some())
}

/// `<db>.lms-backup`, or `<db>.lms-backup.<n>` when that exists already.
fn backup_path(db: &Path) -> PathBuf {
    let base = format!("{}.lms-backup", db.display());
    let mut p = PathBuf::from(&base);
    let mut n = 1;
    while p.exists() {
        p = PathBuf::from(format!("{}.{}", base, n));
        n += 1;
    }
    p
}

/// Turn a Lyrion-schema database into an empty RMS one that keeps the listening history and
/// the analysis results.  All or nothing.
fn convert_lms(c: &mut Connection) -> rusqlite::Result<()> {
    // dropping tables in any order: no foreign key checks while converting
    c.execute_batch("PRAGMA foreign_keys = OFF")?;
    let res = (|| {
        let tx = c.transaction()?;
        let keep_stats = table_exists(&tx, "tracks_persistent")?;
        if keep_stats {
            tx.execute_batch("ALTER TABLE tracks_persistent RENAME TO legacy_stats")?;
        }
        let keep_analysis = table_exists(&tx, "track_analysis")?
            && tx
                .prepare("SELECT urlmd5, timestamp, filesize, loudness, peak FROM track_analysis LIMIT 0")
                .is_ok();
        if keep_analysis {
            tx.execute_batch("ALTER TABLE track_analysis RENAME TO legacy_analysis")?;
        }
        let old: Vec<String> = {
            let mut st = tx.prepare(
                "SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
                   AND name NOT IN ('legacy_stats', 'legacy_analysis')",
            )?;
            let names = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
            names
        };
        for t in old {
            tx.execute_batch(&format!("DROP TABLE \"{}\"", t.replace('"', "\"\"")))?;
        }
        tx.execute_batch(SCHEMA_V1)?;
        if keep_stats {
            // one row per URL; the most played wins when LMS kept duplicates
            tx.execute_batch(
                "INSERT OR IGNORE INTO track_stats (url, mbid, added_at, rating, play_count, last_played)
                 SELECT url, NULLIF(musicbrainz_id, ''), COALESCE(added, CAST(strftime('%s', 'now') AS INTEGER)),
                        NULLIF(rating, 0), COALESCE(playCount, 0), lastPlayed
                 FROM legacy_stats WHERE url IS NOT NULL AND url != ''
                 ORDER BY COALESCE(playCount, 0) DESC, lastPlayed DESC;
                 DROP TABLE legacy_stats;",
            )?;
        }
        tx.pragma_update(None, "user_version", 1)?;
        tx.commit()
    })();
    c.execute_batch("PRAGMA foreign_keys = ON")?;
    res
}

pub fn get_meta(c: &Connection, key: &str) -> Option<String> {
    c.query_row("SELECT value FROM meta WHERE key = ?", [key], |r| {
        r.get::<_, String>(0)
    })
    .ok()
}

pub fn set_meta(c: &Connection, key: &str, value: &str) -> rusqlite::Result<()> {
    c.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES (?, ?)",
        [key, value],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// EffNet's moods and likeliest labels, stored before they had columns, are copied out of
    /// their JSON.
    #[test]
    fn effnet_columns_are_filled_in_from_the_labels() {
        let mut c = Connection::open_in_memory().unwrap();
        init_connection(&mut c).unwrap();
        let before = MIGRATIONS
            .iter()
            .position(|m| *m == SCHEMA_V13_EFFNET_COLUMNS)
            .unwrap();
        for m in &MIGRATIONS[..before] {
            c.execute_batch(m).unwrap();
        }
        c.pragma_update(None, "user_version", before as i64)
            .unwrap();
        let labels = r#"{"styles": [["Jazz---Hard Bop", 0.7], ["Jazz---Bop", 0.2]],
            "moods": [["happy", 0.25], ["sad", 0.5], ["engagement", 0.9]],
            "themes": [["night", 0.3]], "instruments": []}"#;
        c.execute(
            "INSERT INTO track_effnet (fingerprint, version, labels) VALUES ('a', 1, ?)",
            [labels],
        )
        .unwrap();
        c.execute(
            "INSERT INTO track_effnet (fingerprint, version, labels) VALUES ('b', 1, NULL)",
            [],
        )
        .unwrap();
        migrate(&mut c).unwrap();
        let row = c
            .query_row(
                "SELECT style, theme, instrument, happy, sad, engagement, party FROM track_effnet WHERE fingerprint = 'a'",
                [],
                |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<f64>>(3)?,
                        r.get::<_, Option<f64>>(4)?,
                        r.get::<_, Option<f64>>(5)?,
                        r.get::<_, Option<f64>>(6)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(
            row,
            (
                Some("Jazz---Hard Bop".into()),
                Some("night".into()),
                None,
                Some(0.25),
                Some(0.5),
                Some(0.9),
                None
            )
        );
        let none: Option<f64> = c
            .query_row(
                "SELECT happy FROM track_effnet WHERE fingerprint = 'b'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(none, None);
        // every mood has its column
        for m in crate::effnet::MOODS {
            c.query_row(&format!("SELECT {m} FROM track_effnet LIMIT 1"), [], |_| {
                Ok(())
            })
            .unwrap();
        }
    }
}
