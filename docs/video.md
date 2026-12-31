# Video

RMS plays films and other video files next to music: they have their own folders, their own
part of the library and their own tab in the web UI, and they play through the same queue,
players and sync groups as music.  A player with a screen (a Chromecast on a TV, a web
browser) shows the video; every other player of its sync group plays the video's sound, in
step with the picture.

## How a video plays

A video is a queue entry like a track: a `file://` URL.  Everything the queue does (play,
pause, seek, next, sync, alarms, every client's controls) works on it unchanged.  Two things
differ:

1. **Its metadata comes from the video library** (`Server::track_info_for`): title, length,
   and what's in the file (`TrackInfo::video`: codec, size, whether it has sound).  Its
   content type is `vid`, which no player takes as it is, so the sound is always converted.
2. **Opening it makes two streams** (`stream::open_song`, `video::plan`):
   * the **sound**, for players that only play audio: the file's first audio track through
     ffmpeg (`-map 0:a:0 -vn`) to the group's best format, exactly as a music file that needs
     converting.  A sync group reads it once for all its audio players.
   * the **video**, for players that show it (`Song::video`): H.264 with AAC stereo sound in
     fragmented MP4, one ffmpeg per player.  `send_stream_start` gives a video player this
     stream instead of the sound as its pending stream, so the player's usual
     `/stream.mp3?player=…` request answers with `video/mp4`.  The bridge tells the renderer
     the format is `mp4v`.

Both streams start at the same moment of the file, and each player reports how far into its
own stream it is, so the server's sync (a start at a named moment, then small corrections)
keeps a TV's picture and the kitchen speaker's sound together the way it keeps two speakers
together.  Nothing about sync is special to video.

One thing is evened out when the streams are made.  A copied picture with B-frames starts
its MP4 a few frames late (the frames' reorder delay: `has_b_frames` frames, 80 ms for two
at 25 fps), and the stream's own sound with it.  The sound-only stream is delayed by as much
(`video::sound_delay`, ffmpeg's `adelay`) when a player shows the picture, so position *t*
of either stream is the same moment of the film.  A converted picture is encoded without
B-frames and needs none of that.

```
                       ┌─ ffmpeg (audio only) ─ shared ─┬─ Squeezebox
 film.mkv ─ open_song ─┤                                └─ AirPlay speaker
                       ├─ ffmpeg (H.264 + AAC, fMP4) ──── Chromecast (TV)
                       └─ ffmpeg (H.264 + AAC, fMP4) ──── browser
```

### Copying or converting the picture

`video::plan` decides per song (pref `videoTranscode`: `auto`, `always`, `never`):

* **copy** (`-c:v copy`) when the file's video is H.264, 8-bit 4:2:0 and at most 1080 lines:
  what every Chromecast and browser plays.  It costs next to nothing.  (`never` copies
  whatever the codec is, for devices known to play it.)
* **convert** otherwise: `libx264 -preset veryfast`, scaled down to 1080 lines
  (`videoMaxHeight`) when larger, quality `videoQuality` (CRF, 21).

The sound in the video stream is always AAC stereo at 48 kHz (192 kbit/s).

With `videoEncoder` (`auto`, `software`, `nvenc`, `qsv`, `vaapi`) the converting is done
by the **GPU's encoder** (`video/encoder.rs`): `auto` takes the first of NVENC, Quick Sync
and VA-API that works, else libx264.  Whether one works is found by encoding a few frames
with it, once, at startup and when the setting changes; one that is asked for and doesn't
work is replaced by libx264, with a warning in the log.  VA-API encodes on
`/dev/dri/renderD128` (`videoVaapiDevice`).  The quality number is libx264's CRF and the
others' QP.  The picture is decoded and scaled on the processor either way: every ffmpeg
and driver can do that, and encoding is the expensive part.

### Seeking

A copied picture can only start at a keyframe.  So a seek in a video that is copied goes to
the keyframe at or before the asked position (`video::keyframe_before`, an `ffprobe` of the
packets just before it), and *that* becomes the song's start for every player, the audio
ones too.  A converted video starts exactly where asked.

ffmpeg, asked to seek to a keyframe of a file with B-frames, lands on the keyframe before
it (it seeks earlier by the reorder delay), and cuts the sound where it was asked rather
than where the picture starts.  So the stream of a copied picture opens the file twice
(`video::stream_args`): the picture from a moment past the keyframe (`SEEK_PAST`, with
`-itsoffset` taking that back off its timestamps), the sound from exactly the keyframe.  A
file whose keyframes are closer together than that is converted when sought in.

### Which players show video

`video::shows(player)`:

* a **Chromecast** with a screen (as mDNS or the receiver app says).  The driver loads the
  stream with Cast's media handling (`contentType: video/mp4`), which RMS's receiver app
  already shows full screen for the visualiser video; it keeps time with the playback-rate
  nudges it uses there.  The visualiser is not started for a video.
* a **web browser** player that says it can (`video=1` on its WebSocket; "Show videos"
  under Settings → This browser, on by default).  `web/video-player.js` plays the stream in
  a `<video>` element on a stage over the page (a corner dock, the whole window, or full
  screen), reports its position on the page's clock, starts at the named moment and nudges
  the playback rate for sync corrections.

Squeezeboxes, UPnP renderers and AirPlay speakers get the sound.  A group without a video
player just plays the sound.

When a video and a music track follow each other, the renderer changes between its video
and audio players at the track change (browser: `browser-player.js` keeps the preloaded
track until the current one ends; Chromecast: the next `LOAD`).

## Subtitles

A video's subtitles are the text tracks in the file (SubRip, ASS, `mov_text`, WebVTT; found
when it is probed, `videos.subtitles`) and the subtitle files next to it (`Film.srt`,
`Film.en.srt`, `Film.de.forced.ass`, `.vtt`; looked for when asked, so one added later is
there at once).  `video/subtitles.rs` gives each an id (`s0` for the file's first subtitle
stream, `f:en.srt` for a file by the rest of its name), a label and a language.

Which one shows: the one chosen for the video (`videos.subtitle`; `PATCH
/api/v1/videos/{id}` with `subtitle`, from the video's menu in the Videos tab or the web
player's control bar), else the first in the language the settings name (`videoSubtitles`,
empty by default: none), a full track before a forced one.

The players that show the picture get them as **WebVTT**, apart from the stream (`GET
/api/v1/videos/{id}/subtitles?track=s0&offset=612.5`).  ffmpeg converts a track once, into
the cache folder; `offset` is where the player's stream starts in the video, and the cues
are moved back by it (`subtitles::shift`), because a player's clock starts at 0 with its
stream.  The list of tracks, their URLs and the one to show travel with the renderer's
`load` (`subtitles`): the browser player gives the chosen one to its `<video>` as a
`<track>`; the Chromecast driver passes them to RMS's receiver app (`customData`), which
does the same with its video element.  Both lift the lines off the bottom edge: a TV crops
it, and the web player's controls show there.  The receiver also takes its track card off
a film once it has started (it comes back while paused).

Changing the track while the video plays loads it again where it is (`video::reload`: a
seek to the current position, for the whole group), so every screen changes and nothing
needs a message of its own.  It costs a moment of buffering, and with a copied picture a
step back to the keyframe before.

## Going on where a video was stopped

While a video of the library plays, `video/watching.rs` notes every 5 seconds how far in it
is (`videos.position`, from 15 seconds in).  In its last 3% (at least 20 seconds: the
credits) it is marked watched instead and the position forgotten.

Playing a video (`enqueue` of a `video` item, to play now) starts 3 seconds before that
position, by the queue's ordinary seek-at-start, so the whole sync group starts there; with
`"restart": true` it starts at the beginning.  Adding it to the queue, playing a folder, and
the track changes of a queue start at the beginning.  The Videos tab shows a stopped video's
position on its poster and offers "Play from the beginning" and "Mark as watched" in its
menu.

## The video library

Kept apart from music at every level:

| | music | video |
|---|---|---|
| folders | `mediadirs` | `videodirs` |
| tables | `tracks`, `albums`, … | `videos` |
| scan | `rms_library::scanner` (tags) | `video::scan` (`ffprobe`) |
| API | `/api/v1/albums`, … | `/api/v1/videos` |
| web UI | Library tabs | the **Videos** tab |

`videos` (schema version 14, `crates/library/src/video.rs`) has a row per file: URL, title
(the file name tidied up: `The.Film.2019.mkv` is "The Film 2019"), the folder it is in
relative to its video folder (how the tab is browsed), length, codecs, picture size, the
timestamp the file starts at and its frames' reorder delay (both for the streams above),
size and mtime (for change detection), when it was added, and what watching it left: where
it was stopped, whether it was played to its end, and the subtitle track chosen for it.  A
file that changes keeps those.  A wipe and rescan of the music library leaves it
alone.

The scan (`video::scan`) walks `videodirs` at startup, when the folders change, with every
library rescan and on `POST /api/v1/videos/rescan`.  Files it knows with the same size and
mtime are skipped; new ones are probed with `ffprobe`; rows whose file is gone are removed.
A file played by URL that the library doesn't have is probed when it is played.

Posters (`GET /api/v1/videos/{id}/thumb`) are a frame from a tenth of the way in, made by
ffmpeg on first use and kept in the cache folder.  They are also the artwork of the queue
entry.

### API

* `GET /api/v1/videos?folder=<path>` – the sub-folders and videos of a folder (`""`: the top);
  `?q=<words>` – videos whose title has every word, in all folders.
* `GET /api/v1/videos/{id}`, `GET /api/v1/videos/{id}/thumb`
* `PATCH /api/v1/videos/{id}`: `subtitle`, `watched`, `position`
* `GET /api/v1/videos/{id}/subtitles?track=&offset=` – a subtitle track as WebVTT
* `POST /api/v1/videos/rescan`
* queue: `{"command": "enqueue", "item": {"type": "video", "id": 12}}`, or
  `{"type": "videos", "folder": "Shows/Season 1"}` for a folder's videos in order.
* settings: `video_dirs`, `video_transcode`, `video_encoder` (and `video_encoder_used`),
  `video_subtitles`.
* a queue entry or now-playing track of a video has `format: "vid"`.

Lyrion and Subsonic clients don't see the video library; they can still control a player
that plays one.

## Tested

`crates/rms/tests/it/video.rs` plays generated clips to a sync group of a browser player
and a Squeezebox: the library and its API, the two streams (fragmented MP4 with H.264 and
AAC for the browser, FLAC for the Squeezebox), the synced start, a seek to a keyframe, a
converted picture, and a video played by URL to a player without a screen; then subtitles
(tracks in the file and next to it, WebVTT at an offset, the choice travelling with the
`load`, a change while playing) and going on where a video was stopped.  The web player was
run in Chromium against the server, subtitles and resuming included.

For Chromecasts, two halves stand in for a TV:

* **The server's side**, against the tests' fake Cast device
  (`chromecast_player.rs`, `a_chromecast_with_a_screen_plays_a_video`): a Chromecast whose
  receiver says it has a screen gets the stream with the picture in a `LOAD` of
  `video/mp4`, marked as a film, with its subtitles' URLs; a seek loads it again with the
  subtitles moved; music before and after it loads as music.
* **The receiver's side**, in Chromium: `receiver/?dev&video&src=<a stream>&subs=<WebVTT>`
  puts a video through what a `LOAD` of one goes through.  Run against a server's stream
  and subtitle track from another origin, as on a TV, it shows the picture and the cues.

Not run on real hardware:

* **Chromecast.**  What the two halves above can't say: whether a TV's decoder takes the
  stream as it is made, whether Cast's player leaves the receiver's `<track>` alone, and
  how tightly a TV holds the picture to other rooms' sound.  Subtitles need the receiver
  app of this version (`receiver/`).
* **GPU encoders.**  The ffmpeg options for NVENC, Quick Sync and VA-API are written from
  their documentation; the machine this was developed on has no GPU, so only the choice
  between them and the fall back to libx264 have run.

## Not done yet

* Subtitles that are pictures (Blu-ray PGS, DVD VobSub): only text tracks are offered.
  Showing them would mean drawing them into a converted picture.
* Choosing among audio tracks, surround sound (the first audio track, as stereo).
* Decoding on the GPU: a converted picture is decoded and scaled on the processor and only
  encoded on the GPU.
* A GPU encoder that fails in the middle of a video isn't replaced (one that doesn't work at
  all is, see above).
* A Chromecast given by address is only known to have a screen once its receiver app has
  run once; until then it gets the sound.
* A visualiser TV that owns its group's visualiser stream changes to a video only when that
  stream ends.
