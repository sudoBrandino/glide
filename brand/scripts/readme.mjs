#!/usr/bin/env node
/**
 * Builds the README artwork into brand/readme/ from brand/tokens.json, brand/src/concepts.mjs
 * and brand/fonts/: a light and a dark SVG of each piece, on GitHub's page color, with every
 * label converted to outlines so GitHub needs no fonts.
 *
 *   hero-*.svg        lockup, headline and the mark drawn as a screen
 *   sharpness-*.svg   the same text with 4:2:0 color and with full color, enlarged
 *   lanes-*.svg       what travels between the two computers
 *   *-small.svg       the same three, stacked for phones
 *   download-*.svg    the two download buttons (one version: they carry their own background)
 *
 * Usage: node brand/scripts/readme.mjs   (npm run build runs it too)
 */
import fs from 'node:fs';
import path from 'node:path';
import zlib from 'node:zlib';
import { fileURLToPath } from 'node:url';
import { Resvg } from '@resvg/resvg-js';
import opentype from 'opentype.js';
import { renderMarkInner } from '../src/concepts.mjs';
import { to420 } from './chroma.mjs';

const BRAND = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const OUT = path.join(BRAND, 'readme');
const FONTS = path.join(BRAND, 'fonts');
const tokens = JSON.parse(fs.readFileSync(path.join(BRAND, 'tokens.json'), 'utf8'));
const concept = tokens.concepts[tokens.activeConcept];
const load = (f) => opentype.loadSync(path.join(FONTS, f));
const font = {
  display: load('PlusJakartaSans-700.ttf'),
  semi: load('PlusJakartaSans-600.ttf'),
  body: load('Inter-400.ttf'),
  medium: load('Inter-500.ttf'),
  mono: load('JetBrainsMono-400.ttf'),
};

// Colors for the sample code, close to the default themes of Mac code editors.
const CODE = {
  dark: { keyword: '#FC5FA3', string: '#FC6A5D', number: '#D0BF69', name: '#67B7A4' },
  light: { keyword: '#9B2393', string: '#C41A16', number: '#1C00CF', name: '#326D74' },
};

function theme(name) {
  const c = tokens.colors[name];
  const m = concept[name];
  return { name, ...c, primary: m.primary, accent: m.accent, page: name === 'dark' ? '#0D1117' : '#FFFFFF', code: { text: c.text, ...CODE[name] } };
}

function width(f, text, size, tracking = 0) {
  return f.getAdvanceWidth(text, size) + tracking * size * text.length;
}

// Text as an outlined path. anchor: start | middle | end.
function text(f, str, x, y, size, fill, { tracking = 0, anchor = 'start' } = {}) {
  const w = width(f, str, size, tracking);
  const x0 = anchor === 'middle' ? x - w / 2 : anchor === 'end' ? x - w : x;
  const d = f.getPath(str, x0, y, size, { letterSpacing: tracking }).toPathData(1);
  return `<path d="${d}" fill="${fill}"/>`;
}

const ribbon = (d, stroke, sw, cls = '') =>
  `<path${cls && ` class="${cls}"`} d="${d}" fill="none" stroke="${stroke}" stroke-width="${sw}" stroke-linecap="round" stroke-linejoin="round"${cls && ' pathLength="1"'}/>`;

function svg(w, h, title, body, style = '', bg = '') {
  // GitHub's own page color as the background: invisible there, and the ink stays readable
  // when the page and the system theme disagree.
  const panel = bg && `<rect width="${w}" height="${h}" rx="24" fill="${bg}"/>`;
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="${h}" viewBox="0 0 ${w} ${h}" role="img"><title>${title}</title>${style && `<style>${style}</style>`}${panel}${body}</svg>\n`;
}

function lockup(x, y, h, t) {
  const s = h / 74; // the mark's ribbons span 74 units plus the stroke
  const mark = `<g transform="translate(${x - 12.75 * s} ${y - 19.75 * s}) scale(${s})">${renderMarkInner(tokens.activeConcept, { primary: t.primary, accent: t.accent })}</g>`;
  return mark + text(font.semi, 'Glide', x + 122 * s, y + 74 * s, 92 * s, t.text, { tracking: -0.02 });
}

function codeLine(parts, x, y, size, t) {
  let cx = x;
  return parts
    .map(([kind, str]) => {
      const p = str.trim() ? text(font.mono, str, cx, y, size, t.code[kind]) : '';
      cx += width(font.mono, str, size);
      return p;
    })
    .join('');
}

// ---------------------------------------------------------------------------
function hero(t, small) {
  const W = small ? 640 : 1280;
  const H = small ? 730 : 430;
  // The mark, stretched to a screen: the outer ribbon is the bezel, the inner one closes it.
  const [l, r, top, bot] = small ? [18, 622, 372, 712] : [716, 1262, 42, 388];
  const mid = top + (bot - top) * 0.56;
  const k = 54;
  const c = 16;
  const bezel = `M ${r - 10} ${top} H ${l + k} C ${l + c} ${top} ${l} ${top + c} ${l} ${top + k} V ${bot - k} C ${l} ${bot - c} ${l + c} ${bot} ${l + k} ${bot} H ${r - 112}`;
  const blade = `M ${r - 200} ${mid} H ${r - k} C ${r - c} ${mid} ${r} ${mid + c} ${r} ${mid + k} V ${bot - 44} C ${r} ${bot - 13} ${r - 13} ${bot} ${r - 44} ${bot}`;
  const lines = [
    [['keyword', 'func'], ['text', ' '], ['name', 'settle'], ['text', '(_ frame: Frame) {']],
    [['text', '  '], ['keyword', 'guard'], ['text', ' frame.isStill '], ['keyword', 'else'], ['text', ' {']],
    [['text', '    '], ['keyword', 'return'], ['text', ' send(frame, .fast)']],
    [['text', '  }']],
    [['text', '  send(frame, .sharp)']],
    [['text', '}']],
  ];
  const code = lines.map((p, i) => codeLine(p, l + 54, top + 70 + i * 43, small ? 24 : 23, t)).join('');
  const headline = ['Sit at one computer.', 'Use any other.', 'Text stays sharp.']
    .map((line, i) => text(font.display, line, small ? 9 : 14, (small ? 178 : 222) + i * 76, small ? 61 : 66, t.text, { tracking: -0.035 }))
    .join('');
  return svg(
    W,
    H,
    'Glide. Sit at one computer. Use any other. Text stays sharp.',
    lockup(small ? 14 : 18, small ? 14 : 50, 62, t) + headline + ribbon(bezel, t.primary, 15) + code + ribbon(blade, t.accent, 15, 'b'),
    '@media (prefers-reduced-motion:no-preference){.b{stroke-dasharray:1 1.2;animation:d 1.1s .5s cubic-bezier(.2,.7,.2,1) backwards}}@keyframes d{from{stroke-dashoffset:1.1}to{stroke-dashoffset:0}}',
    t.page,
  );
}

// ---------------------------------------------------------------------------
function png(px, w, h) {
  const raw = Buffer.alloc((w * 3 + 1) * h);
  for (let y = 0; y < h; y++)
    for (let x = 0; x < w; x++)
      for (let k = 0; k < 3; k++) raw[y * (w * 3 + 1) + 1 + x * 3 + k] = px[(y * w + x) * 4 + k];
  const chunk = (type, data) => {
    const body = Buffer.concat([Buffer.from(type), data]);
    const len = Buffer.alloc(4);
    const crc = Buffer.alloc(4);
    len.writeUInt32BE(data.length);
    crc.writeUInt32BE(zlib.crc32(body));
    return Buffer.concat([len, body, crc]);
  };
  const head = Buffer.alloc(13);
  head.writeUInt32BE(w, 0);
  head.writeUInt32BE(h, 4);
  head.set([8, 2, 0, 0, 0], 8);
  return Buffer.concat([
    Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
    chunk('IHDR', head),
    chunk('IDAT', zlib.deflateSync(raw, { level: 9 })),
    chunk('IEND', Buffer.alloc(0)),
  ]);
}

function sharpness(t, narrow) {
  const [w, h, zoom] = [204, 78, 3];
  const rows = [
    [['keyword', 'func'], ['text', ' '], ['name', 'settle'], ['text', '() {']],
    [['text', '  '], ['keyword', 'let'], ['text', ' name = '], ['string', '"sharp"']],
    [['text', '  send(name, '], ['number', '444'], ['text', ')']],
    [['text', '}']],
  ];
  // Real pixels: the text is rasterized at its normal size first, then enlarged.
  const small = `<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="${h}"><rect width="${w}" height="${h}" fill="${t.surface}"/>${rows
    .map((r, i) => codeLine(r, 11, 20 + i * 17, 13, t))
    .join('')}</svg>`;
  const full = new Uint8ClampedArray(new Resvg(small).render().pixels);
  const half = to420(full, w, h);
  const W = narrow ? 640 : 1280;
  const pw = w * zoom;
  const ph = h * zoom;
  const x1 = narrow ? (W - pw) / 2 : 2;
  const [x2, y2] = narrow ? [x1, ph + 142] : [W - pw - 2, 2];
  const pane = (px, x, y, id) =>
    `<clipPath id="${id}"><rect x="${x}" y="${y}" width="${pw}" height="${ph}" rx="20"/></clipPath><image x="${x}" y="${y}" width="${pw}" height="${ph}" clip-path="url(#${id})" style="image-rendering:pixelated" href="data:image/png;base64,${png(px, w, h).toString('base64')}"/><rect x="${x}" y="${y}" width="${pw}" height="${ph}" rx="20" fill="none" stroke="${t.border}" stroke-width="2"/>`;
  const label = (x, y, a, b) =>
    text(font.semi, a, x, y + ph + 48, 30, t.text, { tracking: -0.015 }) + text(font.body, b, x, y + ph + 84, narrow ? 26 : 23, t.textMuted);
  return svg(
    W,
    y2 + ph + 98,
    'The same text twice, enlarged. While the screen moves, color is slightly smeared. Once it stops, every pixel has its full color.',
    pane(half, x1, 2, 'a') +
      pane(full, x2, y2, 'b') +
      label(x1 + 2, 2, 'While the screen moves', 'Color at half resolution, so motion keeps up') +
      label(x2 + 2, y2, 'A moment after it stops', 'Full color for every pixel'),
    '',
    t.page,
  );
}

// ---------------------------------------------------------------------------
function lanes(t, small) {
  const W = small ? 640 : 1280;
  const H = small ? 640 : 500;
  const [top, bot] = [14, small ? 530 : 408];
  const arm = small ? 200 : 330;
  const k = 50;
  const c = 15;
  const R = W - 12;
  const mac = `M ${arm} ${top} H ${12 + k} C ${12 + c} ${top} 12 ${top + c} 12 ${top + k} V ${bot - k} C 12 ${bot - c} ${12 + c} ${bot} ${12 + k} ${bot} H ${arm}`;
  const pc = `M ${W - arm} ${top} H ${R - k} C ${R - c} ${top} ${R} ${top + c} ${R} ${top + k} V ${bot - k} C ${R} ${bot - c} ${R - c} ${bot} ${R - k} ${bot} H ${W - arm}`;
  const x1 = small ? 58 : 372;
  const x2 = W - x1;
  const size = small ? 29 : 26;
  const lane = ([label, dir], i) => {
    const y = small ? 188 + i * 68 : 60 + i * 76;
    const w = width(font.medium, label, size) / 2 + 20;
    const m = W / 2;
    const seg = (a, b) => `<path d="M ${a} ${y} H ${b}" stroke="${t.borderStrong}" stroke-width="4" stroke-linecap="round"/>`;
    const head = (x, s) =>
      `<path d="M ${x - 11 * s} ${y - 11} L ${x} ${y} L ${x - 11 * s} ${y + 11}" fill="none" stroke="${t.accent}" stroke-width="5" stroke-linecap="round" stroke-linejoin="round"/>`;
    return (
      seg(x1, m - w) +
      seg(m + w, x2) +
      (dir !== 'left' ? head(x2, 1) : '') +
      (dir !== 'right' ? head(x1, -1) : '') +
      text(font.medium, label, m, y + size / 3, size, t.text, { anchor: 'middle' })
    );
  };
  const name = (side, title, line) => {
    const anchor = small ? (side < 0 ? 'start' : 'end') : 'middle';
    const x = small ? (side < 0 ? 54 : W - 54) : side < 0 ? 188 : W - 188;
    return (
      text(font.display, title, x, small ? 84 : 208, 44, t.text, { tracking: -0.03, anchor }) +
      text(font.body, line, x, small ? 122 : 250, 25, t.textMuted, { anchor })
    );
  };
  const foot = small
    ? ['Directly over your network or Tailscale,', 'encrypted end to end']
    : ['Directly over your network or Tailscale, encrypted end to end'];
  return svg(
    W,
    H,
    'Screen and sound go from the computer you use to the one you sit at. Keyboard and mouse go back. Clipboard and files go both ways.',
    [
      ribbon(mac, t.primary, 15),
      ribbon(pc, t.accent, 15),
      name(-1, 'There', small ? 'the one you use' : 'the computer you use'),
      name(1, 'Here', 'where you sit'),
      ...[['Screen', 'right'], ['Sound', 'right'], ['Clipboard', 'both'], ['Files', 'both'], ['Keyboard and mouse', 'left']].map(lane),
      ...foot.map((l, i) => text(font.medium, l, W / 2, (small ? 586 : 474) + i * 36, 27, t.textMuted, { anchor: 'middle' })),
    ].join(''),
    '',
    t.page,
  );
}

// ---------------------------------------------------------------------------
function button(label, sub, primary) {
  const l = tokens.colors.light;
  const W = 300;
  const H = 72;
  const bg = primary ? l.accent : tokens.colors.dark.surfaceSubtle;
  return svg(
    W,
    H,
    `${label}. ${sub}`,
    `<rect width="${W}" height="${H}" rx="18" fill="${bg}"/>` +
      text(font.semi, label, W / 2, 33, 20, '#FFFFFF', { anchor: 'middle', tracking: -0.01 }) +
      text(font.body, sub, W / 2, 54, 14, primary ? '#E5ECFF' : '#B5C1D6', { anchor: 'middle' }),
  );
}

fs.mkdirSync(OUT, { recursive: true });
const write = (name, data) => fs.writeFileSync(path.join(OUT, name), data);
for (const name of ['light', 'dark']) {
  const t = theme(name);
  for (const small of [false, true]) {
    const suffix = `${name}${small ? '-small' : ''}.svg`;
    write(`hero-${suffix}`, hero(t, small));
    write(`sharpness-${suffix}`, sharpness(t, small));
    write(`lanes-${suffix}`, lanes(t, small));
  }
}
write('download-windows.svg', button('Download for Windows', 'Windows 10 or 11, 64-bit', true));
write('download-mac.svg', button('Download for Mac', 'macOS 15 or later', false));
console.log('Wrote README artwork to brand/readme/');
