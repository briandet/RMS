// The Videos tab of the library: the video folders (Settings → Library), browsed as the
// folders they are, apart from the music.  A video plays like a track: on the selected
// player and the players synced with it.  Those with a screen (a Chromecast, this browser)
// show the picture; the others play its sound (docs/video.md).
//
// Routes (hash):
//   #/library/videos                 the top of the video folders
//   #/library/videos/<folder>        a folder (its path, encoded)
//   #/library/videos?q=<words>       the videos a search finds

import { getVideos, rescanVideos } from '../api.js';
import { browserPlayer } from '../browser-player.js';
import { withMenu } from './menu.js';
import { h, icon, fmtDuration, plural, debounce, toast } from '../util.js';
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

function videoCard(ctx, v) {
  const sub = [+v.duration ? fmtDuration(v.duration) : null, resolution(v)].filter(Boolean).join(' · ');
  const actions = actionButtons(ctx, 'video_id', v.id, v.title);
  const card = h('div', { class: 'card video-card', role: 'listitem' },
    h('button', { class: 'card-link', type: 'button', 'aria-label': `Play ${v.title}`, onclick: () => ctx.playItem('load', 'video_id', v.id, v.title) },
      lazyArt(v.artwork, { fallback: 'film' }),
      h('span', { class: 'card-title', title: v.title }, v.title),
      h('span', { class: 'card-sub' }, sub || ' ')),
    actions);
  // (no playlists or mixes: those are music)
  return withMenu(card, () => [v.title, [
    { label: 'Play now', icon: 'play', run: () => ctx.playItem('load', 'video_id', v.id, v.title) },
    { label: 'Play next', icon: 'playnext', run: () => ctx.playItem('insert', 'video_id', v.id, v.title) },
    { label: 'Add to queue', icon: 'add', run: () => ctx.playItem('add', 'video_id', v.id, v.title) },
  ]], actions);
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
        grid.append(...r.videos.map((x) => videoCard(v.ctx, x)));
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
