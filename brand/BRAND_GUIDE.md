# Glide Brand Guide

This directory (`brand/`) is the single source of truth for Glide's visual identity. Every logo, lockup, app icon, favicon, social header, `.icns`, `.ico`, and Microsoft Store MSIX asset is generated from `brand/tokens.json` and `brand/src/concepts.mjs` by `brand/scripts/build.mjs`.

## 1. Brand Positioning

Glide is an open-source, native remote desktop built from scratch for controlling a Mac from a Windows PC (with Windows host / Mac viewer in preview). Its core promise is **pixel-sharp text at rest and fast motion in flight** via hybrid HEVC 4:2:0 / 4:4:4 streaming, over direct encrypted LAN or Tailscale connections with Noise XX key pinning and no accounts.

**Visual character:** calm, optical, hardware-grade craft. It should sit comfortably alongside modern native macOS and Windows developer tools—never gaming peripherals, noisy gradients, or generic cloud-SaaS clichés.

## 2. Logo System

### Primary Direction: Aperture (Active)

![Brand Directions](concepts/exploration-board.png)

The **Aperture** mark is a widescreen display-bezel **G** formed from two continuous, round-cap gliding ribbons:
- **Outer bezel (Optical White / Obsidian Ink):** evokes a calm 16:10 display frame.
- **Inner gliding corner (Signal Ultramarine `#4F7DFF` on dark / Deep Ultramarine `#2450E0` on light):** represents the second platform and the 4:4:4 sharp refinement layer locking seamlessly into place.

Every terminal uses the same smooth round-cap rule, with balanced vertical channels so the mark stays legible down to 16 px and in one-color monochrome.

| Asset | Dark | Light | Mono White | Mono Black |
|---|---|---|---|---|
| **Mark (SVG)** | `logo/glide-mark-dark.svg` | `logo/glide-mark-light.svg` | `logo/glide-mark-mono-white.svg` | `logo/glide-mark-mono-black.svg` |
| **Wordmark (SVG)** | `logo/glide-wordmark-dark.svg` | `logo/glide-wordmark-light.svg` | `logo/glide-wordmark-mono-white.svg` | `logo/glide-wordmark-mono-black.svg` |
| **Horizontal Lockup (SVG)** | `logo/glide-lockup-dark.svg` | `logo/glide-lockup-light.svg` | `logo/glide-lockup-mono-white.svg` | `logo/glide-lockup-mono-black.svg` |
| **Stacked Lockup (SVG)** | `logo/glide-stacked-dark.svg` | `logo/glide-stacked-light.svg` | `logo/glide-stacked-mono-white.svg` | `logo/glide-stacked-mono-black.svg` |

Matching high-resolution PNGs live next to every SVG in `brand/logo/`. Wordmarks in SVGs are converted to vector paths so they render identically everywhere (including GitHub READMEs without external fonts).

### Alternate Directions (Runners-up)

Two fully finished alternate directions remain in `brand/concepts/`:
- **`slipstream`** (`brand/concepts/slipstream/`): symmetric twin aerodynamic glide planes in teal/slate.
- **`keystone`** (`brand/concepts/keystone/`): 45-degree split optical registration frame framing a 1:1 amber center pixel.

### Rebuilding Everything from One Source

Changing the active direction is a single rebuild, not a redo:

```sh
cd brand
npm install
# Rebuild using activeConcept in brand/tokens.json:
npm run build
# Or test/switch directly to another direction:
npm run build:slipstream
npm run build:keystone
npm run build:aperture
```

The build script regenerates all `brand/` exports, `mac/Resources/AppIcon.icns`, `windows/res/glide.ico`, and all 72 Microsoft Store MSIX assets in `packaging/windows/msix/Assets/`, and runs an automated WCAG contrast audit (`brand/contrast-report.json`).

## 3. Competitor Differentiation Check

The active Aperture mark was checked against neighboring remote-desktop, gaming, and namesake products:
- **Glide Apps:** opposing bright-cyan (`#12CCE5`) abstract swooshes. Distinct in form and color.
- **ASUS GlideX:** corporate blue overlapping thin multi-device screens. Distinct in form and silhouette.
- **Jump Desktop:** bright blue/red utility icon. Distinct in form and palette.
- **Parsec:** sharp angular cosmic-purple (`#371494`) gaming emblem. Distinct in geometry and tone.
- **Logitech G / Gigabyte:** heavy neon-cyan circular gaming G / italic racing G. Glide's lighter continuous widescreen display bezel and calm ultramarine round-cap ribbon avoid gaming-peripheral cues.

## 4. Clearspace, Sizing & Misuse

![Clearspace and Misuse Rules](guides/spacing-and-misuse.png)

- **Clearspace:** Keep at least **0.5× mark width** clear on all sides (**1.0× preferred**).
- **Minimum sizes:** 16 px for the standalone mark (use the hand-snapped small masters at 16/20/24 px), 20 px height for horizontal lockups, 12 mm for print.
- **Do not:** stretch, skew, rotate, outline, apply drop shadows/neon glows to flat lockups, recolor the blade outside the approved palette, or place the mark on a bright blue tile.

## 5. Color System

![Color Palette](guides/color-palette.png)

Canonical tokens live in [`brand/tokens.json`](tokens.json) and are exported to [`brand/tokens.css`](tokens.css) and [`brand/tokens.ts`](tokens.ts). Every text/accent pairing is checked at build time against WCAG 2.1 AA/AAA (`brand/contrast-report.json`).

### Dark Mode (Primary)

| Token | Hex | Role | Contrast vs `#080B11` |
|---|---|---|---|
| `bg` | `#080B11` | Primary obsidian canvas | — |
| `surface` | `#0F141F` | Elevated surfaces, panels | — |
| `surfaceSubtle` | `#161D2B` | Cards, code blocks | — |
| `border` | `#222B3D` | Subtle hairlines | — |
| `text` | `#F5F7FA` | Primary optical white text | **18.35:1 (AAA)** |
| `textMuted` | `#9AA5B8` | Secondary body copy | **7.92:1 (AAA)** |
| `textSubtle` | `#7B879C` | Captions, metadata | **5.43:1 (AA)** |
| `accent` | `#4F7DFF` | Signal Ultramarine (brand motif, links) | **5.35:1 (AA)** |
| `accentBright` | `#6E96FF` | Highlighted ultramarine on surfaces | **6.55:1 (AA on surface)** |

### Light Mode

| Token | Hex | Role | Contrast vs `#F7F8FC` |
|---|---|---|---|
| `bg` | `#F7F8FC` | Studio paper canvas | — |
| `surface` | `#FFFFFF` | Cards, panels | — |
| `surfaceSubtle` | `#EEF1F7` | Code blocks, chips | — |
| `border` | `#D8DFEB` | Crisp hairlines | — |
| `text` | `#0B101B` | Primary obsidian ink | **17.92:1 (AAA)** |
| `textMuted` | `#47546B` | Secondary body copy | **7.20:1 (AAA)** |
| `textSubtle` | `#59677E` | Captions, metadata | **5.40:1 (AA)** |
| `accent` | `#2450E0` | Deep Ultramarine (brand motif, links, CTA) | **6.00:1 (AA)** |

## 6. Typography

All brand fonts are open source under the **SIL Open Font License 1.1** (static `.ttf` files and license texts are bundled in `brand/fonts/`):

- **Display & Wordmark:** `Plus Jakarta Sans` — Weight `600` (SemiBold, `-0.02em` tracking) for the wordmark and section headings; Weight `700` (Bold, `-0.03em`) for hero headlines.
- **UI & Body:** `Inter` — Weights `400`, `500`, `600` for copy, controls, and documentation.
- **Technical & Code:** `JetBrains Mono` — Weights `400`, `500` for commands, protocol details, latency readings, and badges.

getglide.dev uses small subsets in `brand/fonts/web/`, made by `brand/scripts/web-fonts.sh`.

`Glide.app` uses the system's fonts (SF Pro). `Glide.exe` draws its own windows with the brand's fonts, from subsets in `windows/assets/fonts/`; other scripts, message boxes and system menus use Windows' fonts.

## 7. App Icons & Platform Assets

- **macOS (`mac/Resources/AppIcon.icns`, `brand/app-icons/glide-app-icon-macos.svg`):** Apple HIG ~81% continuous squircle on top-down obsidian studio lighting with subtle inner top specular rim, soft contact shadow, and lit ultramarine gliding ribbon. Separate `tile`, `frame`, and `blade` SVG groups are ready for Icon Composer.
- **macOS Menu Bar (`brand/app-icons/menubar/`):** Single-color template glyphs rendered natively in `StatusMenu.swift`. The outer display bezel stays constant; the inner gliding ribbon indicates live state (connected, idle, dialing, paused, error).
- **macOS disk image (`mac/Resources/disk-image/`):** The picture behind the `.dmg` window, from `npm run build:disk-image`. Finder draws the icons and their names over it, always in black, so its ground is light in dark mode too.
- **Windows (`windows/res/glide.ico`, `packaging/windows/msix/Assets/`):** Full-bleed rounded tile with hand-snapped integer-pixel 16 px, 20 px, and 24 px masters for crisp notification-area tray and taskbar legibility, plus all 72 Microsoft Store MSIX scale and unplated target-size assets.
- **Favicons (`brand/favicons/`):** `favicon.svg`, `favicon.ico` (16/32/48), PNGs (16/32/48), `apple-touch-icon.png` (180×180), Android Chrome (192/512), and `site.webmanifest`.

## 8. Social Media Kit (`brand/social/`)

Every social asset was checked against current platform dimensions and UI safe areas:

| Platform | File | Dimensions | Safe-Area Notes |
|---|---|---|---|
| **X (Twitter) Header** | `x-header-1500x500.png` | 1500 × 500 px | Top/bottom 60 px clear; bottom-left avatar overlap clear |
| **Square Avatar** | `avatar-1024x1024.png` (`-400x400.png`) | 1024 × 1024 px | Centered inside circular-crop safe diameter |
| **LinkedIn Personal** | `linkedin-banner-1584x396.png` | 1584 × 396 px | Bottom-left profile photo clear; centered horizontal band |
| **LinkedIn Company** | `linkedin-company-1512x256.png` | 1512 × 256 px | Balanced wide horizontal lockup |
| **YouTube Banner** | `youtube-banner-2560x1440.png` | 2560 × 1440 px | All text & logo strictly inside central 1546 × 423 safe box |
| **Discord Server** | `discord-server-banner-960x540.png` | 960 × 540 px | Top 64 px clear for server title overlay |
| **Discord Profile** | `discord-profile-banner-680x240.png` | 680 × 240 px | Bottom-left avatar overlap clear |
| **GitHub Social Preview** | `github-social-preview-1280x640.png` | 1280 × 640 px | < 200 KB; pipeline preview + clear centered hierarchy |
| **Open Graph Card** | `og-card-1200x630.png` | 1200 × 630 px | < 200 KB; all content inside centered 1080 × 600 safe box |
| **Blank Post Template** | `post-template-1600x900.png` (`-1200x675.png`) | 1600 × 900 px | Ready-to-use branded frame for clips and release announcements |
| **Demo Clip for X** | `demo-clip-1920x1080.mp4` | 1920 × 1080 px | 19 s, 60 fps, silent. Real recording; the clip says its window frame is drawn |

## 9. README Artwork (`brand/readme/`)

`npm run build:readme` draws the README's hero, sharpness comparison, "what travels" diagram and download buttons from the same tokens and mark, each in light and dark and in a narrow version for phones. The sharpness comparison is computed, not painted: real text pixels with BT.709 4:2:0 color reduction applied (`scripts/chroma.mjs`). Keep its caption, which says it is an illustration.

The two ribbons carry meaning in every layout: the white (or ink) one is the computer you use and its screen, the blue one is the computer you sit at and the sharp layer closing the picture.

### Windows app

`app-windows-light.webp` and `app-windows-dark.webp` show the computer list at 150%, drawn by the app's own code with sample computers (`GLIDE_UI_SHOTS=<folder> cargo test --lib` writes `computers-list-<look>-1.5.png`); only the round corners and the thin border are added. The website uses the same two files.

### Clips

The main clip is a real 19-second session: a Mac with two sample windows, used from a Windows PC. Glide's title bar shows the Mac's name, so it is cropped off and a plain frame is drawn around the picture. Say so wherever the clip appears.

- Website: `site/public/clip.mp4`, with the still `clip-poster.webp`
- README: `readme/demo-clip.webp`, a silent loop, with the still `demo-clip-still.webp` for reduced motion
- X: `social/demo-clip-1920x1080.mp4`

Still to record. Don't stand in a mockup for one. Use real hardware, at the monitor's native size and a steady frame rate, with a sample file, a plain wallpaper, notifications off, and no names, addresses or other apps visible:

1. **Text settles (15 to 20 s).** Full screen, a code file with syntax colors. Scroll for a few seconds, stop, let the text sharpen, type one line.
2. **Connect (10 s).** The computer list on the PC, double-click the Mac, its desktop appears.
3. **Files across (10 s).** Drag a sample file from Explorer onto the Glide window and show it arriving on the Mac.

## 10. Voice & Tone

- **Direct and concrete.** Lead with what someone gets, in plain words ("Sit at one computer. Use any other. Text stays sharp."). Protocol and codec names (Noise, HEVC, 4:4:4) belong in the docs and further down the README.
- **Honest about status and limits.** Clearly label what is supported (macOS 15+ Apple silicon host → Windows 10/11 x64 viewer), what is preview (Windows 10/11 x64 host → macOS 15+ viewer), and when releases are self-signed or unsigned (Gatekeeper and SmartScreen warnings).
- **Zero invented claims.** Every performance number, protocol guarantee, and platform requirement must trace back to the repository docs, CHANGELOG, or measured runs.
