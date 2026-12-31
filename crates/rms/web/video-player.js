// A video on "Play in this browser": the server sends a video file as a stream with its
// picture (format `mp4v`: H.264 and AAC in fragmented MP4, see docs/video.md), and this plays
// it in a <video> element on a stage over the page: a dock in the corner, the whole window,
// or full screen.
//
// It speaks the browser player's messages (ToRenderer in, FromRenderer out) like the audio
// engines of browser-player.js, and keeps time the way a Chromecast does: it reports where
// playback is on the page's clock, starts at the moment it is told, and plays a little
// faster or slower for a while when told to skip or hold, so the picture stays in step with
// the other players of its sync group, which play the video's sound.

import { command, patchVideo } from './api.js';
import { store, on, playerElapsed } from './store.js';
import { h, icon, setIcon, fmtTime, storage, toast } from './util.js';

/** What a video's stream is (ToRenderer `format`). */
export const VIDEO_FORMAT = 'mp4v';

const THEATRE = 'rms.videoTheatre';
/** Sync adjustments up to this many ms are made by playing 5% faster or slower. */
const NUDGE_MAX = 250;
const NUDGE = 0.05;

/** Whether this browser plays the server's video streams. */
export function videoSupported() {
  try {
    const v = document.createElement('video');
    return v.canPlayType('video/mp4; codecs="avc1.640028, mp4a.40.2"') !== '';
  } catch {
    return false;
  }
}

/**
 * @param {object} options
 * @param {(msg: import('./api-types').FromRenderer) => void} options.report
 * @param {(url: string) => string} options.absolute
 * @param {(retry: () => void) => void} options.needGesture
 * @param {() => string | null} options.playerId  this browser's player id
 */
export function createVideoPlayer(options) {
  const { report, absolute, needGesture, playerId } = options;
  /** @type {HTMLVideoElement | null} */
  let video = null;
  let stage = null;
  const el = {};
  let loaded = false;
  let startedSent = false;
  let readySent = false;
  let autostart = true;
  let volume = 1;
  let muted = false;
  let progressTimer = null;
  let startTimer = null;
  let nudgeTimer = null;
  /** What play() takes to show the first frame (ms), as last seen. */
  let startLatency = 40;
  let playCalled = 0;
  let seeking = false;
  /** The subtitles that came with the loaded video (ToRenderer `subtitles`). */
  let subtitles = null;

  const me = () => store.players.find((p) => p.id === playerId()) || null;
  const send = (body) => { const id = playerId(); if (id) command(id, body).catch(() => {}); };

  function build() {
    if (stage) return;
    video = h('video', { playsinline: '', preload: 'auto' });
    video.disableRemotePlayback = true;
    el.play = h('button', { class: 'icon-btn', type: 'button', 'aria-label': 'Pause', onclick: () => send({ command: 'toggle_pause' }) }, icon('pause'));
    el.elapsed = h('span', { class: 'video-time' }, '0:00');
    el.duration = h('span', { class: 'video-time' }, '');
    el.seek = h('input', { type: 'range', class: 'range video-seek', min: 0, max: 0, step: 1, value: 0, 'aria-label': 'Seek' });
    el.seek.addEventListener('input', () => { seeking = true; el.elapsed.textContent = fmtTime(el.seek.value); });
    el.seek.addEventListener('change', () => { seeking = false; send({ command: 'seek', position: +el.seek.value }); });
    // subtitles: chosen for the video on the server, which loads it again with them (so
    // every screen that shows it changes)
    el.subs = h('select', { class: 'video-subs', 'aria-label': 'Subtitles', title: 'Subtitles', hidden: true, onchange: () => {
      if (subtitles) patchVideo(subtitles.video, { subtitle: el.subs.value }).catch((e) => toast(`Subtitles: ${e.message}`, 'error'));
    } });
    el.size = h('button', { class: 'icon-btn', type: 'button', onclick: () => setTheatre(!stage.classList.contains('theatre')) }, icon('expand'));
    el.full = h('button', { class: 'icon-btn', type: 'button', 'aria-label': 'Full screen', title: 'Full screen', onclick: fullscreen }, icon('fullscreen'));
    el.title = h('div', { class: 'video-title' });
    el.bar = h('div', { class: 'video-bar' }, el.play, el.elapsed, el.seek, el.duration, el.subs, el.size, el.full);
    stage = h('div', { id: 'video-stage', class: 'video-stage', hidden: true, role: 'region', 'aria-label': 'Video' }, video, el.title, el.bar);
    document.body.append(stage);
    setTheatre(storage.get(THEATRE) === '1', false);

    // a tap on the picture shows the controls for a while (touch has no hover)
    let hide = null;
    video.addEventListener('click', () => {
      stage.classList.add('show-bar');
      clearTimeout(hide);
      hide = setTimeout(() => stage.classList.remove('show-bar'), 3500);
    });
    video.addEventListener('dblclick', fullscreen);
    document.addEventListener('keydown', (e) => {
      if (e.key === 'Escape' && !stage.hidden && stage.classList.contains('theatre') && !document.fullscreenElement) setTheatre(false);
    });

    video.addEventListener('canplay', () => {
      if (!loaded || autostart || startedSent || readySent) return;
      readySent = true;
      report({ type: 'ready' });
    });
    video.addEventListener('playing', () => {
      if (!loaded) return;
      if (playCalled) {
        const took = performance.now() - playCalled;
        playCalled = 0;
        if (took >= 0 && took < 1000) startLatency = (startLatency + took) / 2;
      }
      if (!startedSent) {
        startedSent = true;
        report({ type: 'started' });
      } else {
        report({ type: 'resumed' });
      }
      progress();
      clearInterval(progressTimer);
      progressTimer = setInterval(progress, 1000);
    });
    video.addEventListener('pause', () => {
      clearInterval(progressTimer);
      if (loaded && startedSent && !video.ended) report({ type: 'paused' });
    });
    video.addEventListener('ended', () => {
      if (!loaded) return;
      clearInterval(progressTimer);
      progress();
      report({ type: 'ended' });
    });
    video.addEventListener('error', () => {
      if (!loaded || !video.getAttribute('src')) return;
      report({ type: 'error', message: video.error?.message || `media error ${video.error?.code || ''}`.trim() });
    });

    on('player-state', (p) => { if (p.id === playerId()) controls(); });
    setInterval(() => { if (!stage.hidden) controls(); }, 500);
  }

  function setTheatre(big, remember = true) {
    stage.classList.toggle('theatre', big);
    document.body.classList.toggle('video-theatre', big && !stage.hidden);
    setIcon(el.size, big ? 'collapse' : 'expand');
    const label = big ? 'Back to the corner' : 'Fill the window';
    el.size.title = label;
    el.size.setAttribute('aria-label', label);
    if (remember) storage.set(THEATRE, big ? '1' : '0');
  }

  function fullscreen() {
    if (document.fullscreenElement) document.exitFullscreen?.();
    else (stage.requestFullscreen || video.webkitEnterFullscreen)?.call(stage.requestFullscreen ? stage : video);
  }

  function show(visible) {
    if (!stage) return;
    stage.hidden = !visible;
    document.body.classList.toggle('video-theatre', visible && stage.classList.contains('theatre'));
    if (!visible && document.fullscreenElement === stage) document.exitFullscreen?.();
  }

  /** The controls follow the player's state as the server has it. */
  function controls() {
    const p = me();
    if (!p || !stage) return;
    const playing = p.mode === 'play';
    setIcon(el.play, playing ? 'pause' : 'play');
    el.play.setAttribute('aria-label', playing ? 'Pause' : 'Play');
    stage.classList.toggle('paused', !playing);
    el.title.textContent = p.now_playing?.title || '';
    const d = p.duration || 0;
    el.seek.max = Math.floor(d);
    el.seek.disabled = !d || p.can_seek === false;
    el.duration.textContent = d ? fmtTime(d) : '';
    if (!seeking) {
      const t = playerElapsed(p);
      el.seek.value = Math.floor(t);
      el.elapsed.textContent = fmtTime(t);
    }
    const pct = d ? (100 * +el.seek.value) / d : 0;
    el.seek.style.setProperty('--fill', `${pct}%`);
  }

  function progress() {
    if (!loaded || !video) return;
    const now = performance.now();
    report({ type: 'progress', elapsed: video.currentTime || 0, jiffies: Math.round(now) >>> 0 });
  }

  function play() {
    playCalled = performance.now();
    video.play().catch((e) => {
      playCalled = 0;
      if (e.name === 'NotAllowedError') needGesture(() => { if (loaded) play(); });
      else if (e.name !== 'AbortError') report({ type: 'error', message: e.message });
    });
  }

  function endNudge() {
    clearTimeout(nudgeTimer);
    nudgeTimer = null;
    if (video) video.playbackRate = 1;
  }

  /** Get `ms` ahead (positive) or let the others catch up (negative). */
  function adjust(ms) {
    if (!loaded || video.paused) return;
    endNudge();
    const size = Math.abs(ms);
    if (size <= NUDGE_MAX) {
      video.playbackRate = ms > 0 ? 1 + NUDGE : 1 - NUDGE;
      nudgeTimer = setTimeout(endNudge, size / NUDGE);
    } else if (ms > 0) {
      // as far as it has loaded
      const end = video.buffered.length ? video.buffered.end(video.buffered.length - 1) : 0;
      video.currentTime = Math.min(video.currentTime + ms / 1000, Math.max(video.currentTime, end - 0.5));
    } else {
      video.pause();
      nudgeTimer = setTimeout(() => { nudgeTimer = null; if (loaded) play(); }, size);
    }
  }

  /**
   * The video's subtitle tracks in the menu, and the chosen one on the picture: a WebVTT
   * track timed for this stream.
   * @param {import('./api-types').Subtitles | undefined} subs
   */
  function setSubtitles(subs) {
    subtitles = subs && subs.tracks.length ? subs : null;
    video.querySelectorAll('track').forEach((t) => t.remove());
    el.subs.hidden = !subtitles;
    if (!subtitles) return;
    el.subs.replaceChildren(h('option', { value: '' }, 'Subtitles off'),
      ...subtitles.tracks.map((t) => h('option', { value: t.id }, t.label)));
    el.subs.value = subtitles.active || '';
    const t = subtitles.tracks.find((x) => x.id === subtitles.active);
    if (!t) return;
    const track = h('track', { kind: 'subtitles', label: t.label, srclang: t.language || null, src: absolute(t.url) });
    track.default = true;
    // above the control bar, which shows over the bottom of the picture
    track.addEventListener('load', () => {
      for (const cue of track.track.cues || []) {
        cue.snapToLines = false;
        cue.line = 88;
        cue.lineAlign = 'end';
      }
    });
    video.append(track);
    track.track.mode = 'showing';
  }

  function stop() {
    loaded = false;
    startedSent = false;
    readySent = false;
    clearInterval(progressTimer);
    clearTimeout(startTimer);
    endNudge();
    if (video) {
      video.pause();
      setSubtitles(undefined);
      video.removeAttribute('src');
      video.load();
    }
    show(false);
  }

  /** @param {import('./api-types').ToRenderer} msg */
  function handle(msg) {
    build();
    switch (msg.type) {
      case 'load':
        clearTimeout(startTimer);
        endNudge();
        loaded = true;
        startedSent = false;
        readySent = false;
        autostart = !!msg.autostart;
        video.volume = volume;
        video.muted = muted;
        // (a stream from another origin: its subtitle tracks need CORS, so it too)
        if (new URL(absolute(msg.url), location.href).origin !== location.origin) video.crossOrigin = 'anonymous';
        setSubtitles(msg.subtitles);
        video.src = absolute(msg.url);
        show(true);
        controls();
        if (autostart) play();
        else video.load();
        break;
      case 'pause':
        clearTimeout(startTimer);
        endNudge();
        video.pause();
        break;
      case 'resume': {
        if (!loaded) break;
        clearTimeout(startTimer);
        // at a moment of this page's clock (a synced start), less what starting takes
        const wait = msg.at != null ? ((msg.at - (Math.round(performance.now()) >>> 0)) | 0) - startLatency : 0;
        if (wait > 2) startTimer = setTimeout(play, wait);
        else play();
        break;
      }
      case 'hold':
        adjust(-msg.ms);
        break;
      case 'skip':
        adjust(msg.ms);
        break;
      case 'stop':
        stop();
        break;
      case 'volume': {
        // the server's 0–100 is roughly logarithmic; the element's 0–1 is linear
        const v = Math.max(0, Math.min(100, msg.volume)) / 100;
        volume = v * v;
        muted = !!msg.muted;
        if (video) { video.volume = volume; video.muted = muted; }
        break;
      }
      default:
        break;
    }
  }

  return {
    handle,
    stop,
    /** A video is loaded. */
    active: () => loaded,
    // a click is what lets the page play later on
    unlock() { build(); if (!loaded) video.play().catch(() => {}); },
  };
}
