// Runs for the paths listed in wrangler.jsonc; every other request is a static file.
//   /download/windows and /download/mac  redirect to the file in the latest GitHub release
//   /release.json                        the latest version number
//   /clip.mp4                            the demo clip, with the byte ranges Safari needs
const LATEST = 'https://github.com/sudoBrandino/glide/releases/latest';
const FILES = { windows: 'windows-x64.zip', mac: 'macos-arm64.dmg' };

// GitHub answers "latest" with a redirect to the release's tag. No token or API quota needed.
export async function latestVersion(fetcher = fetch) {
  try {
    const res = await fetcher(LATEST, { redirect: 'manual', headers: { 'User-Agent': 'getglide.dev' }, signal: AbortSignal.timeout(5000) });
    return /^https:\/\/github\.com\/sudoBrandino\/glide\/releases\/tag\/v(\d+\.\d+\.\d+)$/.exec(res.headers.get('Location') ?? '')?.[1] ?? null;
  } catch {
    return null;
  }
}

// Without a version, a download goes to the release page, where the same files are listed.
export function respond(pathname, version) {
  const headers = { 'Cache-Control': `public, max-age=${version ? 300 : 30}`, 'X-Content-Type-Options': 'nosniff' };
  if (pathname === '/release.json') return Response.json({ version }, { headers });
  const file = Object.hasOwn(FILES, pathname.slice(10)) && pathname.startsWith('/download/') ? FILES[pathname.slice(10)] : null;
  if (!file) return null;
  const to = version ? `https://github.com/sudoBrandino/glide/releases/download/v${version}/Glide-${version}-${file}` : LATEST;
  return new Response(null, { status: 302, headers: { ...headers, Location: to } });
}

// Safari only plays video from a server that answers byte ranges, and static files don't. `full` is the whole file.
export async function ranged(request, full) {
  const headers = new Headers(full.headers);
  headers.set('Accept-Ranges', 'bytes');
  const m = /^bytes=(\d*)-(\d*)$/.exec(request.headers.get('Range') ?? '');
  const ifRange = request.headers.get('If-Range');
  if (request.method !== 'GET' || full.status !== 200 || !m || (!m[1] && !m[2]) || (ifRange && ifRange !== headers.get('ETag'))) {
    return new Response(full.body, { status: full.status, headers });
  }
  const bytes = await full.arrayBuffer(), size = bytes.byteLength;
  const start = m[1] ? Number(m[1]) : Math.max(0, size - Number(m[2]));
  const end = m[1] && m[2] ? Math.min(Number(m[2]), size - 1) : size - 1;
  headers.delete('Content-Length');
  if (start > end) {
    headers.set('Content-Range', `bytes */${size}`);
    return new Response(null, { status: 416, headers });
  }
  headers.set('Content-Range', `bytes ${start}-${end}/${size}`);
  return new Response(bytes.slice(start, end + 1), { status: 206, headers });
}

export default {
  async fetch(request, env, ctx) {
    const { pathname, origin } = new URL(request.url);
    if (pathname.endsWith('.mp4')) {
      const whole = new Request(request);
      whole.headers.delete('Range');
      return ranged(request, await env.ASSETS.fetch(whole));
    }
    if (!respond(pathname, null)) return env.ASSETS.fetch(request);
    if (request.method !== 'GET' && request.method !== 'HEAD') return new Response(null, { status: 405, headers: { Allow: 'GET, HEAD' } });

    const key = new Request(`${origin}/release.json`);
    const cached = await caches.default.match(key);
    if (cached) return respond(pathname, (await cached.json()).version);
    const version = await latestVersion();
    ctx.waitUntil(caches.default.put(key, respond('/release.json', version)));
    return respond(pathname, version);
  },
};
