import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';
import worker, { latestVersion, onlyAppleSilicon, respond } from '../src/worker.js';
import www from '../src/www.js';

const site = join(import.meta.dirname, '..');
const repo = join(site, '..');
const dist = join(site, 'dist');
execFileSync('node', [join(site, 'build.mjs')]);
const html = readFileSync(join(dist, 'index.html'), 'utf8');
const css = readFileSync(join(dist, 'styles.css'), 'utf8');
const plainText = (markup) => markup.replace(/<[^>]+>|&nbsp;/g, ' ').replace(/\s+/g, ' ');
const copy = plainText(html);

const redirect = (location) => async () => new Response(null, { status: 302, headers: location ? { Location: location } : {} });

test('downloads go to the files of the latest release', () => {
  const to = (p, v) => respond(p, v).headers.get('Location');
  assert.equal(to('/download/windows', '0.9.2'), 'https://github.com/sudoBrandino/glide/releases/download/v0.9.2/Glide-0.9.2-windows-x64.zip');
  assert.equal(to('/download/mac', '0.9.9'), 'https://github.com/sudoBrandino/glide/releases/download/v0.9.9/Glide-0.9.9-macos-universal.dmg');
  assert.equal(respond('/download/mac', '0.9.2', true).headers.get('Location'), 'https://github.com/sudoBrandino/glide/releases/download/v0.9.2/Glide-0.9.2-macos-arm64.dmg');
  assert.ok(respond('/download/windows', '0.9.2', true).headers.get('Location').endsWith('windows-x64.zip'));
  assert.equal(to('/download/mac', null), 'https://github.com/sudoBrandino/glide/releases/latest');
  for (const p of ['/download/linux', '/download/', '/download/constructor', '/elsewhere/mac', '/']) assert.equal(respond(p, '0.9.2'), null);
});

test('the Mac download is the file the release has', async () => {
  const github = (...has) => async (url) => new Response(null, { status: has.some((f) => url.endsWith(`/v0.9.8/Glide-0.9.8-${f}`)) ? 302 : 404 });
  assert.equal(await onlyAppleSilicon('0.9.8', github('macos-arm64.dmg')), true);
  assert.equal(await onlyAppleSilicon('0.9.8', github('macos-universal.dmg')), false);
  assert.equal(await onlyAppleSilicon('0.9.8', async () => { throw new Error('offline'); }), false);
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
  for (const file of ['windows-x64.zip', 'windows-x64.msi', 'macos-universal.dmg']) assert.ok(check.includes(`Glide-$V-${file}`), file);
});

test('the Mac download and system requirements agree on the public minimum', () => {
  assert.match(copy, /Download for Mac macOS 15 or later/);
  assert.match(copy, /What you need macOS 15 or later/);
  assert.doesNotMatch(copy, /macOS 14\b/);
});

test('Windows downloads distinguish ordinary sessions from Secure Screens', () => {
  assert.match(copy, /Download for Windows Windows 10 or 11, 64-bit ZIP/);
  assert.match(copy, /Windows ZIP and Microsoft Store app support ordinary sessions only/);
  assert.match(copy, /Windows ZIP and MSI are unsigned/);
  assert.ok(html.includes('href="https://github.com/sudoBrandino/glide/releases/latest">all-users MSI'));
  assert.doesNotMatch(copy, /Not yet Administrator prompts|somebody there has to answer it/);

  const section = html.match(/<div id="secure-screens">(.*?)<\/div>/s)?.[1] ?? '';
  assert.ok(section.includes('docs/WINDOWS_HOST.md#secure-screens'));
  const details = plainText(section);
  for (const requirement of ['Glide 1.1.1 on both computers', 'paired Mac', 'direct connection with control enabled',
    'all-users MSI', 'unlock a signed-in Windows session', 'answer administrator prompts',
    'each permission separately', 'off by default', 'sign in at the PC first']) {
    assert.ok(details.includes(requirement), requirement);
  }
});

test('the iPhone and iPad app is in testing without a public download', () => {
  assert.match(copy, /iPhone and iPad [^.]*in testing and can’t be downloaded yet/);
  assert.doesNotMatch(html, /href="(?:https:\/\/(?:apps|testflight)\.apple\.com|\/download\/i(?:os|phone|pad))/i);
});

test('the clip answers byte ranges, which Safari needs to play it', async () => {
  const clip = readFileSync(join(dist, 'clip.mp4'));
  const size = clip.length;
  const env = { ASSETS: { fetch: async (r) => {
    assert.equal(r.headers.get('Range'), null);
    return new Response(r.method === 'HEAD' ? null : clip, { headers: { 'Content-Type': 'video/mp4', ETag: '"a"' } });
  } } };
  const get = async (headers, method = 'GET') => {
    const res = await worker.fetch(new Request('https://getglide.dev/clip.mp4', { method, headers }), env);
    return [res.status, res.headers.get('Content-Range'), Buffer.from(await res.arrayBuffer())];
  };
  const part = async (range, from, to) => assert.deepEqual(await get({ Range: range }), [206, `bytes ${from}-${to}/${size}`, clip.subarray(from, to + 1)], range);
  await part('bytes=0-1', 0, 1);
  await part('bytes=1000-', 1000, size - 1);
  await part('bytes=-500', size - 500, size - 1);
  await part(`bytes=5-${size * 2}`, 5, size - 1);
  assert.deepEqual((await get({ Range: `bytes=${size}-` })).slice(0, 2), [416, `bytes */${size}`]);
  for (const whole of [{}, { Range: 'bytes=0-1,4-5' }, { Range: 'bytes=0-1', 'If-Range': '"old"' }]) assert.deepEqual(await get(whole), [200, null, clip]);
  assert.equal((await get({}, 'HEAD'))[0], 200);
  assert.ok(readFileSync(join(site, 'wrangler.jsonc'), 'utf8').includes('"/clip.mp4"'));
  assert.ok(size < 1_500_000, `${size} bytes`);
});

test('every local file and page anchor exists', () => {
  const files = [html, readFileSync(join(dist, '404.html'), 'utf8')].flatMap((t) => [...t.matchAll(/(?:href|src|poster)="(\/[^"]+)"/g)].map((m) => m[1]));
  const fonts = [...css.matchAll(/url\(([^)]+)\)/g)].map((m) => m[1]);
  for (const f of [...files, ...fonts]) if (!f.startsWith('/download/')) assert.ok(existsSync(join(dist, f)), f);
  for (const [, id] of html.matchAll(/href="#([^"]+)"/g)) assert.ok(html.includes(`id="${id}"`), id);
});

test('links into the repository point at files that exist', () => {
  for (const [, path] of html.matchAll(/glide\/(?:blob\/)?main\/([^"<\s#]+)/g)) assert.ok(existsSync(join(repo, path)), path);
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
