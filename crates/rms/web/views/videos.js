// The Videos tab of the library: the video folders (Settings → Library), browsed as the
// folders they are, apart from the music.  A video plays like a track: on the selected
// player and the players synced with it.  Those with a screen (a Chromecast, this browser)
// show the picture; the others play its sound (docs/video.md).
//
// Routes (hash):
//   #/library/videos                 the top of the video folders
//   #/library/videos/<folder>        a folder (its path, encoded)
//   #/library/videos?q=<words>       the videos a search finds

import { getVideos, rescanVideos, patchVideo } from '../api.js';
import { browserPlayer } from '../browser-player.js';
import { withMenu } from './menu.js';
import { h, icon, fmtDuration, fmtTime, plural, debounce, toast } from '../util.js';
import {
  enc, list, row, albumGrid, actionButtons, bigActions, pageHeader, emptyBox, errorBox, loadingBox, lazyArt,
} from './common.js';

const hrefOf = (folder) => `#/library/videos${folder ? '/' + enc(folder) : ''}`;

/** `1080p`, `4K`: what a picture's height is called. */
function resolution(v) {
  const lines = +v.height || 0;
  if (!lines) return null;
  if (lines >= 2000) return '4K';
  return `${[1440, 1080, 720, 576, 480].find((n) => lines >= n - 40) || lines}p`;
}

/**
 * @param {import('../api-types').Video} v
 * @param {() => void} changed  what is kept of it changed: list again
 */
function videoCard(ctx, v, changed) {
  // stopped part-way: playing it goes on from there
  const at = +v.position || 0;
  const sub = [
    at ? `${fmtTime(at)} of ${fmtTime(v.duration || 0)}` : +v.duration ? fmtDuration(v.duration) : null,
    resolution(v),
    v.subtitles.length ? 'CC' : null,
  ].filter(Boolean).join(' · ');
  const art = lazyArt(v.artwork, { fallback: 'film' });
  if (at && v.duration) {
    art.append(h('span', { class: 'video-progress', role: 'presentation' },
      h('span', { style: `width: ${Math.min(100, (100 * at) / v.duration).toFixed(1)}%` })));
  }
  if (v.watched && !at) art.append(h('span', { class: 'video-watched', title: 'Watched', 'aria-label': 'Watched' }, icon('check')));
  const actions = actionButtons(ctx, 'video_id', v.id, v.title);
  const card = h('div', { class: 'card video-card', role: 'listitem' },
    h('button', { class: 'card-link', type: 'button', 'aria-label': at ? `Go on with ${v.title} at ${fmtTime(at)}` : `Play ${v.title}`,
      onclick: () => ctx.playItem('load', 'video_id', v.id, v.title) },
    art,
    h('span', { class: 'card-title', title: v.title }, v.title),
    h('span', { class: 'card-sub' }, sub || ' ')),
    actions);
  const set = (patch, said) => async () => {
    try {
      await patchVideo(v.id, patch);
      if (said) toast(said);
      changed();
    } catch (e) {
      toast(e.message, 'error');
    }
  };
  // (no playlists or mixes: those are music)
  return withMenu(card, () => [v.title, [
    { label: at ? `Go on at ${fmtTime(at)}` : 'Play now', icon: 'play', run: () => ctx.playItem('load', 'video_id', v.id, v.title) },
    at && { label: 'Play from the beginning', icon: 'play', run: () => ctx.playItem('load', 'video_restart', v.id, v.title) },
    { label: 'Play next', icon: 'playnext', run: () => ctx.playItem('insert', 'video_id', v.id, v.title) },
    { label: 'Add to queue', icon: 'add', run: () => ctx.playItem('add', 'video_id', v.id, v.title) },
    'sep',
    v.watched && !at
      ? { label: 'Mark as not watched', icon: 'close', run: set({ watched: false }) }
      : { label: 'Mark as watched', icon: 'check', run: set({ watched: true }) },
    ...(v.subtitles.length ? ['sep',
      ...[{ id: '', label: 'No subtitles' }, ...v.subtitles].map((t) => ({
        label: t.id ? `Subtitles: ${t.label}` : t.label,
        icon: (v.subtitle || '') === t.id ? 'check' : 'blank',
        run: set({ subtitle: t.id }, t.id ? `Subtitles: ${t.label}` : 'Subtitles off'),
      }))] : []),
  ].filter(Boolean)], actions);
}

/** Where the picture shows, for the selected player: a line under the toolbar. */
function screenNote() {
  return h('p', { class: 'muted small video-note' },
    'A video plays on the selected player and the players synced with it: Chromecasts with a screen ',
    browserPlayer.enabled() && browserPlayer.video() ? 'and this browser show the picture' : 'show the picture',
    ', the others play its sound.',
    !browserPlayer.enabled() && h('span', {}, ' To watch here, turn on “Play in this browser” in ', h('a', { href: '#/settings' }, 'Settings'), '.'));
}

export function videosPage(v, id) {
  const folder = id ? String(id) : '';
  const parts = folder ? folder.split('/') : [];
  const root = { label: 'Videos', href: hrefOf('') };
  v.crumbs([root, ...parts.map((name, i) => ({ label: name, href: hrefOf(parts.slice(0, i + 1).join('/')) }))]);

  const search = h('input', { type: 'search', class: 'video-search', placeholder: 'Search videos', 'aria-label': 'Search videos', value: v.query.get('q') || '' });
  const rescan = h('button', { class: 'btn', type: 'button', onclick: async () => {
    rescan.disabled = true;
    try {
      const r = await rescanVideos();
      toast(`${plural(r.found, 'video')} found${r.removed ? `, ${r.removed} removed` : ''}`);
      if (v.alive) load();
    } catch (e) {
      toast(`Scan failed: ${e.message}`, 'error');
    } finally {
      rescan.disabled = false;
    }
  } }, icon('refresh'), 'Rescan');
  const content = h('div', { class: 'video-content' });
  v.body.append(h('div', { class: 'toolbar' }, search, rescan), content);

  let seq = 0;
  let retry = null;
  async function load() {
    clearTimeout(retry);
    const q = search.value.trim();
    const mine = ++seq;
    if (!content.childElementCount) content.replaceChildren(loadingBox());
    let r;
    try {
      r = await getVideos(q ? { q } : { folder });
    } catch (e) {
      if (v.alive && mine === seq) content.replaceChildren(errorBox(e, load));
      return;
    }
    if (!v.alive || mine !== seq) return;
    const out = [];
    if (!q && folder) {
      const name = parts[parts.length - 1];
      out.push(pageHeader({ title: name, iconName: 'folder', actions: bigActions(v.ctx, 'video_folder', folder, name) }));
    }
    if (!r.configured) {
      out.push(emptyBox(h('div', {}, h('p', {}, 'No video folders configured.'),
        h('p', { class: 'muted' }, 'Add one under Library in ', h('a', { href: '#/settings' }, 'Settings'), '.'))));
    } else if (!r.folders.length && !r.videos.length) {
      out.push(emptyBox(r.scanning ? 'Looking through the video folders…'
        : q ? `No videos match “${q}”.` : folder ? 'No videos in this folder.' : 'No videos found in the video folders.'));
    } else {
      if (!folder || q) out.push(screenNote());
      if (r.folders.length) {
        const ul = list('Folders');
        for (const name of r.folders) {
          const path = folder ? `${folder}/${name}` : name;
          ul.append(row({ href: hrefOf(path), title: name, iconName: 'folder', actions: actionButtons(v.ctx, 'video_folder', path, name, { compact: true }) }));
        }
        out.push(ul);
      }
      if (r.videos.length) {
        const grid = albumGrid();
        grid.classList.add('video-grid');
        grid.setAttribute('aria-label', 'Videos');
        grid.append(...r.videos.map((x) => videoCard(v.ctx, x, () => { if (v.alive) load(); })));
        out.push(grid);
      }
    }
    content.replaceChildren(...out);
    // (a scan in progress: more may come)
    if (r.scanning) retry = setTimeout(load, 2000);
  }
  search.addEventListener('input', debounce(load, 250));
  v.cleanup.push(() => clearTimeout(retry));
  return load();
}
