// Copies the page and the brand files it uses into site/dist/. The brand kit stays the only source.
import { cpSync, mkdirSync, readFileSync, rmSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const site = dirname(fileURLToPath(import.meta.url));
const brand = join(site, '..', 'brand');
const dist = join(site, 'dist');
const copy = (from, to) => cpSync(join(brand, from), join(dist, to), { recursive: true });

rmSync(dist, { recursive: true, force: true });
mkdirSync(dist);
cpSync(join(site, 'public'), dist, { recursive: true });
copy('tokens.css', 'tokens.css');
copy('social/og-card-1200x630.png', 'og-card.png');
for (const look of ['light', 'dark']) copy(`readme/app-windows-${look}.webp`, `app-windows-${look}.webp`);
for (const f of ['favicon.ico', 'favicon.svg', 'apple-touch-icon.png', 'android-chrome-192x192.png', 'android-chrome-512x512.png', 'site.webmanifest']) copy(`favicons/${f}`, f);

const css = readFileSync(join(site, 'public', 'styles.css'), 'utf8');
for (const [, file] of css.matchAll(/url\(\/fonts\/([\w-]+\.woff2)\)/g)) copy(`fonts/web/${file}`, `fonts/${file}`);
for (const f of ['Inter', 'JetBrainsMono', 'PlusJakartaSans']) copy(`fonts/${f}-OFL.txt`, `fonts/${f}-OFL.txt`);
console.log('Built site/dist');
