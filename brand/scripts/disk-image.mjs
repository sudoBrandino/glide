#!/usr/bin/env node
/**
 * The picture behind the Mac disk image's window: mac/Resources/disk-image/background.png and @2x.
 *
 *   npm run build:disk-image     (add `-- --preview FILE.png` for a sketch with the two icons)
 *
 * Finder draws the icons and their names itself, at the places in tools/disk_image.py. Over a picture the
 * names are black in light and dark mode, so the ground is light, in the gray of Glide's windows.
 */
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { Resvg } from '@resvg/resvg-js';
import opentype from 'opentype.js';

const BRAND = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const OUT = path.resolve(BRAND, '../mac/Resources/disk-image');
const font = (n) => opentype.loadSync(path.join(BRAND, 'fonts', n));
const jakarta = font('PlusJakartaSans-600.ttf');
const inter = font('Inter-400.ttf');

// The window shows 660 x 400; a few lines more for title bars that are lower than macOS 27's.
const W = 660, H = 440;
const LEFT = 180, RIGHT = 480, ICONS = 228;
const GROUND = '#EFEFF2', INK = '#111114', MUTED = '#52525B', BLUE = '#2450E0';

function line(f, text, size, y, fill, tracking = 0) {
  const width = f.getAdvanceWidth(text, size, { letterSpacing: tracking });
  const d = f.getPath(text, (W - width) / 2, y, size, { letterSpacing: tracking }).toPathData(3);
  return `<path d="${d}" fill="${fill}"/>`;
}

const arrow = (() => {
  const from = LEFT + 100, to = RIGHT - 100, head = 15;
  return `<path d="M${from} ${ICONS}H${to}M${to - head} ${ICONS - head}L${to} ${ICONS}L${to - head} ${ICONS + head}"
    fill="none" stroke="${BLUE}" stroke-width="6" stroke-linecap="round" stroke-linejoin="round"/>`;
})();

const picture = (extra = '') => `<svg xmlns="http://www.w3.org/2000/svg" width="${W}" height="${H}" viewBox="0 0 ${W} ${H}">
  <rect width="${W}" height="${H}" fill="${GROUND}"/>
  ${line(jakarta, 'Drag Glide to Applications', 24, 82, INK, -0.02)}
  ${line(inter, 'Or double-click Glide and let it move itself.', 13, 108, MUTED)}
  ${arrow}${extra}
</svg>`;

const png = (svg, scale) => new Resvg(svg, { fitTo: { mode: 'width', value: W * scale } }).render().asPng();

const i = process.argv.indexOf('--preview');
if (i > 0) {
  const icon = fs.readFileSync(path.join(BRAND, 'app-icons/glide-app-icon-macos-256.png')).toString('base64');
  const name = (t, x) => `<path d="${inter.getPath(t, x - inter.getAdvanceWidth(t, 13) / 2, ICONS + 84, 13).toPathData(3)}"/>`;
  fs.writeFileSync(process.argv[i + 1], png(picture(`
    <image href="data:image/png;base64,${icon}" x="${LEFT - 64}" y="${ICONS - 64}" width="128" height="128"/>
    <path d="M${RIGHT - 54} ${ICONS - 40}h38l10 10h60v78h-108z" fill="#62B5E8"/>${name('Glide', LEFT)}${name('Applications', RIGHT)}`), 2));
} else {
  fs.mkdirSync(OUT, { recursive: true });
  fs.writeFileSync(path.join(OUT, 'background.png'), png(picture(), 1));
  fs.writeFileSync(path.join(OUT, 'background@2x.png'), png(picture(), 2));
}
