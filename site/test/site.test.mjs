import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';
import { latestVersion, respond } from '../src/worker.js';
import www from '../src/www.js';

const site = join(import.meta.dirname, '..');
const repo = join(site, '..');
const dist = join(site, 'dist');
execFileSync('node', [join(site, 'build.mjs')]);
const html = readFileSync(join(dist, 'index.html'), 'utf8');
const css = readFileSync(join(dist, 'styles.css'), 'utf8');

const redirect = (location) => async () => new Response(null, { status: 302, headers: location ? { Location: location } : {} });

test('downloads go to the files of the latest release', () => {
  const to = (p, v) => respond(p, v).headers.get('Location');
  assert.equal(to('/download/windows', '0.9.2'), 'https://github.com/sudoBrandino/glide/releases/download/v0.9.2/Glide-0.9.2-windows-x64.zip');
  assert.equal(to('/download/mac', '0.9.2'), 'https://github.com/sudoBrandino/glide/releases/download/v0.9.2/Glide-0.9.2-macos-arm64.dmg');
  assert.equal(to('/download/mac', null), 'https://github.com/sudoBrandino/glide/releases/latest');
  for (const p of ['/download/linux', '/download/', '/download/constructor', '/elsewhere/mac', '/']) assert.equal(respond(p, '0.9.2'), null);
});

test('www goes to the one address, with its path', () => {
  const res = www.fetch(new Request('https://www.getglide.dev/download/mac?a=1'));
  assert.equal(res.status, 301);
  assert.equal(res.headers.get('Location'), 'https://getglide.dev/download/mac?a=1');
  assert.equal(www.fetch(new Request('https://www.getglide.dev//example.com/')).headers.get('Location'), 'https://getglide.dev//example.com/');
});

test('the version is read only from this repository’s release tag', async () => {
  const tag = 'https://github.com/sudoBrandino/glide/releases/tag/';
  assert.equal(await latestVersion(redirect(`${tag}v0.9.2`)), '0.9.2');
  for (const bad of [`${tag}v0.9.2-rc1`, `${tag}v0.9.2/../x`, 'https://example.com/v0.9.2', null]) assert.equal(await latestVersion(redirect(bad)), null);
  assert.equal(await latestVersion(async () => { throw new Error('offline'); }), null);
});

test('releases still contain the files we link to', () => {
  const check = readFileSync(join(repo, 'tools/test-release-verify.sh'), 'utf8');
  for (const file of ['windows-x64.zip', 'macos-arm64.dmg']) assert.ok(check.includes(`Glide-$V-${file}`), file);
});

test('every local file and page anchor exists', () => {
  const files = [html, readFileSync(join(dist, '404.html'), 'utf8')].flatMap((t) => [...t.matchAll(/(?:href|src)="(\/[^"]+)"/g)].map((m) => m[1]));
  const fonts = [...css.matchAll(/url\(([^)]+)\)/g)].map((m) => m[1]);
  for (const f of [...files, ...fonts]) if (!f.startsWith('/download/')) assert.ok(existsSync(join(dist, f)), f);
  for (const [, id] of html.matchAll(/href="#([^"]+)"/g)) assert.ok(html.includes(`id="${id}"`), id);
});

test('links into the repository point at files that exist', () => {
  for (const [, path] of html.matchAll(/glide\/(?:blob\/)?main\/([^"<\s]+)/g)) assert.ok(existsSync(join(repo, path)), path);
});

test('the fonts contain every character on the page', () => {
  const text = html.replace(/<[^>]+>/g, '').replace(/&nbsp;/g, ' ');
  // The set brand/fonts/web was made with; see brand/scripts/web-fonts.sh.
  const odd = [...new Set(text)].filter((c) => c > '~' && !'\u00a0’“”–—…→'.includes(c));
  assert.deepEqual(odd, []);
});

test('nothing on the page needs an exception to the content policy', () => {
  assert.doesNotMatch(html, /\sstyle="|\son\w+="|<style|<script(?![^>]*src=)/);
  assert.doesNotMatch(html + css, /(?:src|url\()=?"?https?:/);
});

test('the page stays light', () => {
  const { size } = readdirSync(dist, { recursive: true, withFileTypes: true })
    .filter((f) => /\.(html|css|js|woff2)$/.test(f.name))
    .reduce((sum, f) => ({ size: sum.size + readFileSync(join(f.parentPath, f.name)).length }), { size: 0 });
  assert.ok(size < 130_000, `${size} bytes`);
});
