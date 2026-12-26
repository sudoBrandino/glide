# getglide.dev (Blood Edition)

Static website assets plus a pure Blood builder and HTTP server (`apps/site`, package `glide.site`).

| Path | What it is |
|---|---|
| `site/public/` | Static HTML, CSS, `robots.txt`, `_headers`, and `clip.mp4` / `clip-poster.webp` |
| `apps/site/builder.blood` | Copies `site/public/` and required `brand/` assets (tokens, favicons, fonts, OG card, screenshots) into `site/dist/` |
| `apps/site/server.blood` | Serves `site/dist/` over HTTP with `/download/windows`, `/download/mac`, `/release.json`, `www.getglide.dev` → `getglide.dev` 301 redirect, and Safari HTTP `Range` (`206 Partial Content` / `416`) support |
| `apps/site/site_tests.blood` | Tests dynamic routes, byte-range slicing, redirects, and site builds |

## Build, Test, and Serve

From the repository root:

```sh
# Test the site package
blood test apps/site

# Build the pure Blood glide-site binary
blood build glide.site.main -o target/bin/glide-site

# Build site/dist/ from site/public/ and brand/
./target/bin/glide-site build

# Serve site/dist/ locally on http://127.0.0.1:8080
./target/bin/glide-site serve site/dist 8080
```
