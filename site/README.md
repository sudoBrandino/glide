# getglide.dev

One static page and a very small Cloudflare Worker.

| Path | What it is |
|---|---|
| `public/` | The page and its styles. `clip.mp4` is the demo clip, played by `clip.js`; `version.js` fills in the newest version |
| `src/worker.js` | `/download/windows` and `/download/mac` redirect to the latest GitHub release; `/release.json` gives its version; `/clip.mp4` answers the byte ranges Safari needs |
| `src/www.js` | A second Worker (`www.jsonc`) that redirects www.getglide.dev to getglide.dev |
| `build.mjs` | Copies `public/` and the brand files it uses into `dist/`. Colors, fonts and icons come from [`brand/`](../brand/BRAND_GUIDE.md) |
| `test/` | Checks links, downloads, fonts and page size |

There is nothing to install. With Node 24:

```sh
node --test site/test/*.test.mjs
cd site && npx wrangler dev
```

A merge to `main` that touches `site/` or `brand/` runs [`site.yml`](../.github/workflows/site.yml).
It deploys when the repository has a `CLOUDFLARE_API_TOKEN` secret (a token from Cloudflare's "Edit
Cloudflare Workers" template), and otherwise stops after the tests. To deploy by hand, run
`npx wrangler deploy` and `npx wrangler deploy -c www.jsonc` in `site/`.

Say only what the README and docs say, and call previews and unsigned builds what they are. When
something changes there, change it here too.

The picture of the Windows app comes from `brand/readme/`, in light and dark. It is a real
screenshot with sample computers; replace it when the app looks different.

The clip is a real recording; only the window frame around it is drawn, and its caption says so. To
replace it, swap `clip.mp4` and `clip-poster.webp` (one of its frames) in `public/`, and update the
caption and the video's `aria-label`. A video under another name also needs its path in
`run_worker_first` in `wrangler.jsonc`.
