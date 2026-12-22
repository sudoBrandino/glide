# getglide.dev

One static page and a very small Cloudflare Worker.

| Path | What it is |
|---|---|
| `public/` | The page and its styles. The Mac screen on it is plain HTML text; `version.js` fills in the newest version |
| `src/worker.js` | `/download/windows` and `/download/mac` redirect to the latest GitHub release; `/release.json` gives its version |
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

To add the demo clip, put the MP4 and a poster image in `public/`, show them in a `<video>` in
place of the `.screen` block in `index.html`, remove the note that calls it an illustration, and add `media-src 'self'` to the policy in `public/_headers`.
