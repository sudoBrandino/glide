#!/usr/bin/env node
/**
 * Single-source brand build script for Glide.
 *
 * Reads brand/tokens.json, brand/src/concepts.mjs, and brand/fonts/*.ttf and generates:
 *   - brand/tokens.css, brand/tokens.ts, brand/contrast-report.json
 *   - brand/logo/          (marks, outlined wordmarks, horizontal & stacked lockups: SVG + PNG)
 *   - brand/concepts/      (all 3 directions + exploration comparison board)
 *   - brand/app-icons/     (macOS HIG squircle, Windows full-bleed, macOS menu bar templates)
 *   - brand/favicons/      (adaptive SVG, multi-size ICO, PNGs, Apple Touch, Android, webmanifest)
 *   - brand/social/        (X, Avatar, LinkedIn, YouTube, Discord, GitHub, OG card, Post templates)
 *   - brand/guides/        (color-palette.png, spacing-and-misuse.png)
 *   - mac/Resources/AppIcon.icns
 *   - windows/res/glide.ico
 *   - packaging/windows/msix/Assets/*.png (all 67 Store & taskbar assets)
 *
 * Usage:
 *   node brand/scripts/build.mjs [--concept aperture|slipstream|keystone] [--brand-only]
 */

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { Resvg } from '@resvg/resvg-js';
import opentype from 'opentype.js';
import {
  renderMarkInner,
  renderAppIconSvg,
  renderMenubarTemplateSvg,
  squirclePath,
} from '../src/concepts.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const BRAND_DIR = path.resolve(__dirname, '..');
const REPO_ROOT = path.resolve(BRAND_DIR, '..');
const FONTS_DIR = path.join(BRAND_DIR, 'fonts');

const args = process.argv.slice(2);
const conceptArgIdx = args.indexOf('--concept');
const conceptOverride = conceptArgIdx >= 0 ? args[conceptArgIdx + 1] : null;
const brandOnly = args.includes('--brand-only');

const tokens = JSON.parse(fs.readFileSync(path.join(BRAND_DIR, 'tokens.json'), 'utf8'));
const activeId = conceptOverride || tokens.activeConcept;
if (!tokens.concepts[activeId]) {
  throw new Error(`Unknown concept "${activeId}". Valid: ${Object.keys(tokens.concepts).join(', ')}`);
}
const activeConcept = tokens.concepts[activeId];

// Load bundled SIL OFL static fonts
const fontFiles = fs
  .readdirSync(FONTS_DIR)
  .filter((f) => f.endsWith('.ttf'))
  .map((f) => path.join(FONTS_DIR, f));

const jakarta600 = opentype.loadSync(path.join(FONTS_DIR, 'PlusJakartaSans-600.ttf'));
const jakarta700 = opentype.loadSync(path.join(FONTS_DIR, 'PlusJakartaSans-700.ttf'));

function ensureDir(dir) {
  fs.mkdirSync(dir, { recursive: true });
}

function writeFile(filePath, content) {
  ensureDir(path.dirname(filePath));
  fs.writeFileSync(filePath, content);
}

function renderRgba(svg, width) {
  const resvg = new Resvg(svg, {
    fitTo: width ? { mode: 'width', value: width } : { mode: 'original' },
    font: {
      fontFiles,
      loadSystemFonts: false,
      defaultFontFamily: 'Inter',
    },
    shapeRendering: 2,
    textRendering: 2,
    imageRendering: 0,
  });
  const rendered = resvg.render();
  return {
    width: rendered.width,
    height: rendered.height,
    pixels: rendered.pixels,
    png: Buffer.from(rendered.asPng()),
  };
}

function renderPng(svg, width) {
  return renderRgba(svg, width).png;
}

// Convert text string to pure SVG path data with exact tracking (zero font fallback everywhere)
function textToPath(font, text, fontSize, trackingEm = -0.02) {
  const scale = fontSize / font.unitsPerEm;
  const glyphs = font.stringToGlyphs(text);
  let x = 0;
  const trackingPx = fontSize * trackingEm;
  const parts = [];
  for (let i = 0; i < glyphs.length; i++) {
    const g = glyphs[i];
    const p = g.getPath(x, 0, fontSize);
    parts.push(p.toPathData(2));
    x += (g.advanceWidth || 0) * scale;
    if (i < glyphs.length - 1) {
      x += font.getKerningValue(g, glyphs[i + 1]) * scale + trackingPx;
    }
  }
  // Compute tight bounding box
  const fullPath = new opentype.Path();
  let cx = 0;
  for (let i = 0; i < glyphs.length; i++) {
    const g = glyphs[i];
    const gp = g.getPath(cx, 0, fontSize);
    fullPath.extend(gp);
    cx += (g.advanceWidth || 0) * scale;
    if (i < glyphs.length - 1) {
      cx += font.getKerningValue(g, glyphs[i + 1]) * scale + trackingPx;
    }
  }
  const bb = fullPath.getBoundingBox();
  // Cap height for optical vertical centering
  const capGlyph = font.charToGlyph('G');
  const capBB = capGlyph.getPath(0, 0, fontSize).getBoundingBox();
  return {
    d: parts.join(' '),
    bb,
    capTop: capBB.y1,
    capBottom: capBB.y2,
    capHeight: capBB.y2 - capBB.y1,
    width: bb.x2 - bb.x1,
    height: bb.y2 - bb.y1,
  };
}

// ============================================================================
// 1. WCAG 2.1 CONTRAST CHECKER + TOKEN EXPORTS
// ============================================================================
function hexToRgb(hex) {
  const h = hex.replace('#', '');
  return [
    parseInt(h.slice(0, 2), 16),
    parseInt(h.slice(2, 4), 16),
    parseInt(h.slice(4, 6), 16),
  ];
}

function relLuminance(hex) {
  const [r, g, b] = hexToRgb(hex).map((v) => {
    const s = v / 255;
    return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function contrastRatio(hex1, hex2) {
  const l1 = relLuminance(hex1);
  const l2 = relLuminance(hex2);
  const [hi, lo] = l1 > l2 ? [l1, l2] : [l2, l1];
  return Number(((hi + 0.05) / (lo + 0.05)).toFixed(2));
}

function runContrastAudit() {
  const d = tokens.colors.dark;
  const l = tokens.colors.light;
  const checks = [
    { pair: 'Dark: text on bg', fg: d.text, bg: d.bg, min: 7.0, level: 'AAA' },
    { pair: 'Dark: textMuted on bg', fg: d.textMuted, bg: d.bg, min: 7.0, level: 'AAA' },
    { pair: 'Dark: textSubtle on bg', fg: d.textSubtle, bg: d.bg, min: 4.5, level: 'AA' },
    { pair: 'Dark: text on surface', fg: d.text, bg: d.surface, min: 7.0, level: 'AAA' },
    { pair: 'Dark: accent on bg', fg: d.accent, bg: d.bg, min: 4.5, level: 'AA' },
    { pair: 'Dark: accentBright on surface', fg: d.accentBright, bg: d.surface, min: 4.5, level: 'AA' },
    { pair: 'Dark: onAccent on accentDeep', fg: d.onAccent, bg: d.accentDeep, min: 4.5, level: 'AA' },
    { pair: 'Light: text on bg', fg: l.text, bg: l.bg, min: 7.0, level: 'AAA' },
    { pair: 'Light: textMuted on bg', fg: l.textMuted, bg: l.bg, min: 7.0, level: 'AAA' },
    { pair: 'Light: textSubtle on bg', fg: l.textSubtle, bg: l.bg, min: 4.5, level: 'AA' },
    { pair: 'Light: accent on bg', fg: l.accent, bg: l.bg, min: 4.5, level: 'AA' },
    { pair: 'Light: accent on surface', fg: l.accent, bg: l.surface, min: 4.5, level: 'AA' },
    { pair: 'Light: onAccent on accent', fg: l.onAccent, bg: l.accent, min: 4.5, level: 'AA' },
  ];
  const report = checks.map((c) => {
    const ratio = contrastRatio(c.fg, c.bg);
    const pass = ratio >= c.min;
    return { ...c, ratio, pass };
  });
  const failed = report.filter((r) => !r.pass);
  writeFile(path.join(BRAND_DIR, 'contrast-report.json'), JSON.stringify(report, null, 2) + '\n');
  if (failed.length) {
    throw new Error(`Contrast check failed:\n${failed.map((f) => `  ${f.pair}: ${f.ratio}:1 < ${f.min}:1`).join('\n')}`);
  }
  console.log(`Contrast audit passed (${report.length}/${report.length} pairs meet target WCAG AA/AAA).`);
  return report;
}

function writeTokenExports() {
  const d = tokens.colors.dark;
  const l = tokens.colors.light;
  const css = `/* Generated by brand/scripts/build.mjs from brand/tokens.json — do not edit by hand. */
:root {
  --glide-font-display: "Plus Jakarta Sans", -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
  --glide-font-sans: "Inter", -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
  --glide-font-mono: "JetBrains Mono", ui-monospace, SFMono-Regular, Consolas, monospace;

  --glide-bg: ${l.bg};
  --glide-surface: ${l.surface};
  --glide-surface-subtle: ${l.surfaceSubtle};
  --glide-surface-elevated: ${l.surfaceElevated};
  --glide-border: ${l.border};
  --glide-border-strong: ${l.borderStrong};
  --glide-text: ${l.text};
  --glide-text-muted: ${l.textMuted};
  --glide-text-subtle: ${l.textSubtle};
  --glide-accent: ${l.accent};
  --glide-accent-bright: ${l.accentBright};
  --glide-accent-deep: ${l.accentDeep};
  --glide-accent-muted: ${l.accentMuted};
  --glide-on-accent: ${l.onAccent};
  --glide-success: ${l.success};
  --glide-warning: ${l.warning};
  --glide-danger: ${l.danger};
}

@media (prefers-color-scheme: dark) {
  :root:not([data-theme="light"]) {
    --glide-bg: ${d.bg};
    --glide-surface: ${d.surface};
    --glide-surface-subtle: ${d.surfaceSubtle};
    --glide-surface-elevated: ${d.surfaceElevated};
    --glide-border: ${d.border};
    --glide-border-strong: ${d.borderStrong};
    --glide-text: ${d.text};
    --glide-text-muted: ${d.textMuted};
    --glide-text-subtle: ${d.textSubtle};
    --glide-accent: ${d.accent};
    --glide-accent-bright: ${d.accentBright};
    --glide-accent-deep: ${d.accentDeep};
    --glide-accent-muted: ${d.accentMuted};
    --glide-on-accent: ${d.onAccent};
    --glide-success: ${d.success};
    --glide-warning: ${d.warning};
    --glide-danger: ${d.danger};
  }
}

:root[data-theme="dark"] {
  --glide-bg: ${d.bg};
  --glide-surface: ${d.surface};
  --glide-surface-subtle: ${d.surfaceSubtle};
  --glide-surface-elevated: ${d.surfaceElevated};
  --glide-border: ${d.border};
  --glide-border-strong: ${d.borderStrong};
  --glide-text: ${d.text};
  --glide-text-muted: ${d.textMuted};
  --glide-text-subtle: ${d.textSubtle};
  --glide-accent: ${d.accent};
  --glide-accent-bright: ${d.accentBright};
  --glide-accent-deep: ${d.accentDeep};
  --glide-accent-muted: ${d.accentMuted};
  --glide-on-accent: ${d.onAccent};
  --glide-success: ${d.success};
  --glide-warning: ${d.warning};
  --glide-danger: ${d.danger};
}
`;
  writeFile(path.join(BRAND_DIR, 'tokens.css'), css);

  const ts = `// Generated by brand/scripts/build.mjs from brand/tokens.json — do not edit by hand.
export const glideTokens = ${JSON.stringify(
    {
      activeConcept: activeId,
      colors: tokens.colors,
      typography: tokens.typography,
    },
    null,
    2
  )} as const;
`;
  writeFile(path.join(BRAND_DIR, 'tokens.ts'), ts);
}

// ============================================================================
// 2. LOGO SYSTEM BUILDERS (MARK, WORDMARK, HORIZONTAL LOCKUP, STACKED LOCKUP)
// ============================================================================
function buildMarkSvg(conceptId, { primary, accent, mono = false }) {
  return `<svg xmlns="http://www.w3.org/2000/svg" width="128" height="128" viewBox="0 0 128 128" fill="none">
  ${renderMarkInner(conceptId, { primary, accent, mono })}
</svg>\n`;
}

function buildWordmarkSvg({ fill }) {
  // Outlined Plus Jakarta Sans 600 at 84px, -0.02em tracking
  const tp = textToPath(jakarta600, 'Glide', 84, -0.02);
  const padX = 12;
  const padY = 14;
  const w = Math.ceil(tp.width + padX * 2);
  const h = Math.ceil(tp.height + padY * 2);
  const tx = (padX - tp.bb.x1).toFixed(2);
  const ty = (padY - tp.bb.y1).toFixed(2);
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="${h}" viewBox="0 0 ${w} ${h}" fill="none">
  <path d="${tp.d}" transform="translate(${tx}, ${ty})" fill="${fill}"/>
</svg>\n`;
}

function buildHorizontalLockupSvg(conceptId, { primary, accent, textFill, mono = false }) {
  // Mark optical height = 92 (from y=18..110 on 128 grid).
  // Scale mark so its visual height matches 1.24x wordmark cap height for strong balance,
  // centered strictly on the wordmark's cap-height midline, with ~2 stroke-widths gap.
  const fontSize = 86;
  const tp = textToPath(jakarta600, 'Glide', fontSize, -0.02);
  const markScale = 0.80; // visual mark box = 92 * 0.80 = 73.6px; cap height ~ 62px
  const markVisualSize = 92 * markScale;
  const strokeW = 19.5 * markScale;
  const gap = Math.round(strokeW * 1.95); // ~2 stroke widths per Fable's lockup note

  const padX = 16;
  const padY = 18;
  const totalH = Math.ceil(markVisualSize + padY * 2);
  const midY = totalH / 2;

  // Mark origin so mark center (64,64) lands at (padX + markVisualSize/2, midY)
  const markX = padX - 16 * markScale;
  const markY = midY - 64 * markScale;

  // Wordmark cap-height center lands at midY
  const textX = padX + markVisualSize + gap - tp.bb.x1;
  const capMidOffset = (tp.capTop + tp.capBottom) / 2;
  const textY = midY - capMidOffset;

  const totalW = Math.ceil(padX + markVisualSize + gap + tp.width + padX);

  return `<svg xmlns="http://www.w3.org/2000/svg" width="${totalW}" height="${totalH}" viewBox="0 0 ${totalW} ${totalH}" fill="none">
  <g transform="translate(${markX.toFixed(2)}, ${markY.toFixed(2)}) scale(${markScale})">
    ${renderMarkInner(conceptId, { primary, accent, mono })}
  </g>
  <path d="${tp.d}" transform="translate(${textX.toFixed(2)}, ${textY.toFixed(2)})" fill="${textFill}"/>
</svg>\n`;
}

function buildStackedLockupSvg(conceptId, { primary, accent, textFill, mono = false }) {
  const fontSize = 68;
  const tp = textToPath(jakarta600, 'Glide', fontSize, -0.02);
  const markScale = 1.0; // visual 92x92
  const padX = 36;
  const padY = 24;
  const gap = 24;
  const contentW = Math.max(92, tp.width);
  const totalW = Math.ceil(contentW + padX * 2);
  const totalH = Math.ceil(padY + 92 + gap + tp.height + padY);
  const markX = totalW / 2 - 64 * markScale;
  const markY = padY - 18 * markScale;
  const textX = (totalW - tp.width) / 2 - tp.bb.x1;
  const textY = padY + 92 + gap - tp.bb.y1;

  return `<svg xmlns="http://www.w3.org/2000/svg" width="${totalW}" height="${totalH}" viewBox="0 0 ${totalW} ${totalH}" fill="none">
  <g transform="translate(${markX.toFixed(2)}, ${markY.toFixed(2)}) scale(${markScale})">
    ${renderMarkInner(conceptId, { primary, accent, mono })}
  </g>
  <path d="${tp.d}" transform="translate(${textX.toFixed(2)}, ${textY.toFixed(2)})" fill="${textFill}"/>
</svg>\n`;
}

function exportLogoKit(conceptId, concept, outDir) {
  const variants = [
    { suffix: 'dark', primary: concept.dark.primary, accent: concept.dark.accent, textFill: concept.dark.primary, mono: false },
    { suffix: 'light', primary: concept.light.primary, accent: concept.light.accent, textFill: concept.light.primary, mono: false },
    { suffix: 'mono-white', primary: '#FFFFFF', accent: '#FFFFFF', textFill: '#FFFFFF', mono: true },
    { suffix: 'mono-black', primary: '#090B10', accent: '#090B10', textFill: '#090B10', mono: true },
  ];

  for (const v of variants) {
    const markSvg = buildMarkSvg(conceptId, v);
    writeFile(path.join(outDir, `glide-mark-${v.suffix}.svg`), markSvg);
    writeFile(path.join(outDir, `glide-mark-${v.suffix}.png`), renderPng(markSvg, 512));

    const wordSvg = buildWordmarkSvg({ fill: v.textFill });
    writeFile(path.join(outDir, `glide-wordmark-${v.suffix}.svg`), wordSvg);
    writeFile(path.join(outDir, `glide-wordmark-${v.suffix}.png`), renderPng(wordSvg, 800));

    const lockSvg = buildHorizontalLockupSvg(conceptId, v);
    writeFile(path.join(outDir, `glide-lockup-${v.suffix}.svg`), lockSvg);
    writeFile(path.join(outDir, `glide-lockup-${v.suffix}.png`), renderPng(lockSvg, 1200));

    const stackSvg = buildStackedLockupSvg(conceptId, v);
    writeFile(path.join(outDir, `glide-stacked-${v.suffix}.svg`), stackSvg);
    writeFile(path.join(outDir, `glide-stacked-${v.suffix}.png`), renderPng(stackSvg, 600));
  }
  // 1024 master mark PNGs
  writeFile(
    path.join(outDir, 'glide-mark-dark-1024.png'),
    renderPng(buildMarkSvg(conceptId, variants[0]), 1024)
  );
  writeFile(
    path.join(outDir, 'glide-mark-light-1024.png'),
    renderPng(buildMarkSvg(conceptId, variants[1]), 1024)
  );
}

// ============================================================================
// 3. BINARY PACKERS: ICO (Windows + Favicon), ICNS (macOS), MSIX PNGs
// ============================================================================
function rgbaToDib(n, pixels) {
  // 32-bit BGRA bottom-up DIB + zeroed 1bpp AND mask (matches classic Windows ICO & windres/rc.exe).
  const hdr = Buffer.alloc(40);
  hdr.writeUInt32LE(40, 0);      // biSize
  hdr.writeInt32LE(n, 4);        // biWidth
  hdr.writeInt32LE(n * 2, 8);    // biHeight (XOR + AND)
  hdr.writeUInt16LE(1, 12);      // biPlanes
  hdr.writeUInt16LE(32, 14);     // biBitCount
  const xorBuf = Buffer.alloc(n * n * 4);
  let dst = 0;
  for (let y = n - 1; y >= 0; y--) {
    for (let x = 0; x < n; x++) {
      const src = (y * n + x) * 4;
      xorBuf[dst++] = pixels[src + 2]; // B
      xorBuf[dst++] = pixels[src + 1]; // G
      xorBuf[dst++] = pixels[src + 0]; // R
      xorBuf[dst++] = pixels[src + 3]; // A
    }
  }
  const maskStride = Math.floor((n + 31) / 32) * 4;
  const andBuf = Buffer.alloc(maskStride * n);
  return Buffer.concat([hdr, xorBuf, andBuf]);
}

function buildIcoBuffer(entries) {
  // 256px is PNG-compressed; sizes < 256 are 32-bit BGRA DIBs for 100% windres/rc.exe/Win32 compatibility.
  const count = entries.length;
  const header = Buffer.alloc(6 + 16 * count);
  header.writeUInt16LE(0, 0); // reserved
  header.writeUInt16LE(1, 2); // type: 1 = ICO
  header.writeUInt16LE(count, 4);

  let offset = header.length;
  const chunks = [header];
  for (let i = 0; i < count; i++) {
    const { size, png, pixels } = entries[i];
    const payload = size >= 256 || !pixels ? png : rgbaToDib(size, pixels);
    const base = 6 + 16 * i;
    header.writeUInt8(size >= 256 ? 0 : size, base + 0);
    header.writeUInt8(size >= 256 ? 0 : size, base + 1);
    header.writeUInt8(0, base + 2); // palette
    header.writeUInt8(0, base + 3); // reserved
    header.writeUInt16LE(1, base + 4); // planes
    header.writeUInt16LE(32, base + 6); // bpp
    header.writeUInt32LE(payload.length, base + 8);
    header.writeUInt32LE(offset, base + 12);
    offset += payload.length;
    chunks.push(payload);
  }
  return Buffer.concat(chunks);
}

function buildIcnsBuffer(sizeToPng) {
  // macOS 10.7+ / macOS 14+ .icns container with PNG chunks for every iconset slot.
  const slots = [
    ['icp4', 16],
    ['icp5', 32],
    ['ic11', 32], // 16@2x
    ['icp6', 64],
    ['ic12', 64], // 32@2x
    ['ic07', 128],
    ['ic13', 256], // 128@2x
    ['ic08', 256],
    ['ic14', 512], // 256@2x
    ['ic09', 512],
    ['ic10', 1024], // 512@2x
  ];
  const body = [];
  for (const [tag, sz] of slots) {
    const png = sizeToPng.get(sz);
    if (!png) throw new Error(`Missing ICNS size ${sz}`);
    const hdr = Buffer.alloc(8);
    hdr.write(tag, 0, 4, 'ascii');
    hdr.writeUInt32BE(8 + png.length, 4);
    body.push(hdr, png);
  }
  const totalLen = 8 + body.reduce((s, b) => s + b.length, 0);
  const root = Buffer.alloc(8);
  root.write('icns', 0, 4, 'ascii');
  root.writeUInt32BE(totalLen, 4);
  return Buffer.concat([root, ...body]);
}

function renderCenteredOnTransparentCanvas(iconSvg, canvasW, canvasH, iconSize) {
  // Embed the icon centered at iconSize x iconSize inside a transparent canvasW x canvasH SVG
  const ox = Math.floor((canvasW - iconSize) / 2);
  const oy = Math.floor((canvasH - iconSize) / 2);
  // Extract inner content + viewBox from iconSvg
  const vbMatch = iconSvg.match(/viewBox="0 0 (\d+) (\d+)"/);
  const vbW = vbMatch ? Number(vbMatch[1]) : 128;
  const inner = iconSvg.replace(/^<svg[^>]*>/, '').replace(/<\/svg>\s*$/, '');
  const scale = iconSize / vbW;
  const wrapped = `<svg xmlns="http://www.w3.org/2000/svg" width="${canvasW}" height="${canvasH}" viewBox="0 0 ${canvasW} ${canvasH}">
    <g transform="translate(${ox}, ${oy}) scale(${scale.toFixed(6)})">${inner}</g>
  </svg>`;
  return renderPng(wrapped, canvasW);
}

function exportAppIconsAndPackaging() {
  const outDir = path.join(BRAND_DIR, 'app-icons');
  const macSvg = renderAppIconSvg(activeId, activeConcept, { platform: 'macos', size: 1024 });
  const winSvg = renderAppIconSvg(activeId, activeConcept, { platform: 'windows', size: 1024 });

  writeFile(path.join(outDir, 'glide-app-icon-macos.svg'), macSvg);
  writeFile(path.join(outDir, 'glide-app-icon-windows.svg'), winSvg);

  // macOS masters + ICNS
  const macSizes = [16, 32, 64, 128, 256, 512, 1024];
  const macPngs = new Map();
  for (const sz of macSizes) {
    const svgForSz = renderAppIconSvg(activeId, activeConcept, { platform: 'macos', size: sz });
    const png = renderPng(svgForSz, sz);
    macPngs.set(sz, png);
    writeFile(path.join(outDir, `glide-app-icon-macos-${sz}.png`), png);
  }

  // Windows masters + ICO
  const icoSizes = [16, 20, 24, 32, 40, 48, 64, 256];
  const icoEntries = [];
  for (const sz of [16, 20, 24, 32, 40, 48, 64, 128, 256, 512, 1024]) {
    const svgForSz = renderAppIconSvg(activeId, activeConcept, { platform: 'windows', size: sz });
    const rendered = renderRgba(svgForSz, sz);
    writeFile(path.join(outDir, `glide-app-icon-windows-${sz}.png`), rendered.png);
    if (icoSizes.includes(sz)) {
      icoEntries.push({ size: sz, png: rendered.png, pixels: rendered.pixels });
    }
  }

  // macOS menu bar template glyphs
  for (const phase of ['idle', 'dialing', 'connected', 'paused', 'error']) {
    const svg = renderMenubarTemplateSvg(phase);
    writeFile(path.join(outDir, 'menubar', `glide-menubar-${phase}.svg`), svg);
    writeFile(path.join(outDir, 'menubar', `glide-menubar-${phase}@2x.png`), renderPng(svg, 36));
  }

  if (!brandOnly) {
    // 1. mac/Resources/AppIcon.icns
    const icnsBuf = buildIcnsBuffer(macPngs);
    writeFile(path.join(REPO_ROOT, 'mac/Resources/AppIcon.icns'), icnsBuf);
    console.log(`Wrote mac/Resources/AppIcon.icns (${icnsBuf.length} bytes)`);

    // 2. windows/res/glide.ico
    const icoBuf = buildIcoBuffer(icoEntries);
    writeFile(path.join(REPO_ROOT, 'windows/res/glide.ico'), icoBuf);
    console.log(`Wrote windows/res/glide.ico (${icoBuf.length} bytes)`);

    // 3. packaging/windows/msix/Assets/*.png (all 67 Store & taskbar assets)
    const msixDir = path.join(REPO_ROOT, 'packaging/windows/msix/Assets');
    const SCALES = [100, 125, 150, 200, 400];
    const TARGET_SIZES = [16, 20, 24, 30, 32, 36, 40, 48, 60, 64, 72, 80, 96, 256];
    const TILE_PAD = 0.09;
    const WIDE_ICON = 0.65;
    const scaled = (base, scale) => Math.floor((base * scale) / 100 + 0.5);

    const pngCache = new Map();
    const getMsixPng = (w, h, s) => {
      const key = `${w}x${h}:${s}`;
      if (!pngCache.has(key)) {
        const iconSvg = renderAppIconSvg(activeId, activeConcept, { platform: 'windows', size: s });
        const png = w === s && h === s ? renderPng(iconSvg, s) : renderCenteredOnTransparentCanvas(iconSvg, w, h, s);
        pngCache.set(key, png);
      }
      return pngCache.get(key);
    };

    let msixCount = 0;
    for (const scale of SCALES) {
      for (const [base, prefix, pad] of [
        [50, 'StoreLogo', 0],
        [44, 'Square44x44Logo', 0],
        [71, 'Square71x71Logo', TILE_PAD],
        [150, 'Square150x150Logo', TILE_PAD],
        [310, 'Square310x310Logo', TILE_PAD],
      ]) {
        const n = scaled(base, scale);
        const s = Math.max(1, n - 2 * Math.floor(n * pad + 0.5));
        writeFile(path.join(msixDir, `${prefix}.scale-${scale}.png`), getMsixPng(n, n, s));
        msixCount++;
      }
      const w = scaled(310, scale);
      const h = scaled(150, scale);
      const s = Math.max(1, Math.floor(h * WIDE_ICON + 0.5));
      writeFile(path.join(msixDir, `Wide310x150Logo.scale-${scale}.png`), getMsixPng(w, h, s));
      msixCount++;
    }
    for (const n of TARGET_SIZES) {
      const data = getMsixPng(n, n, n);
      for (const suffix of ['', '_altform-unplated', '_altform-lightunplated']) {
        writeFile(path.join(msixDir, `Square44x44Logo.targetsize-${n}${suffix}.png`), data);
        msixCount++;
      }
    }
    console.log(`Wrote ${msixCount} MSIX assets to packaging/windows/msix/Assets/`);
  }
}

// ============================================================================
// 4. FAVICON SET
// ============================================================================
function exportFavicons() {
  const dir = path.join(BRAND_DIR, 'favicons');
  const dk = activeConcept.dark;
  const lt = activeConcept.light;

  // Adaptive favicon.svg (switches crisp light/dark tile or transparent mark automatically)
  const faviconSvg = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128">
  <style>
    .bg { fill: #0E131D; }
    .frame { fill: ${dk.primary}; }
    .blade { fill: ${dk.accent}; }
    @media (prefers-color-scheme: light) {
      .bg { fill: #0E131D; }
      .frame { fill: ${dk.primary}; }
      .blade { fill: ${dk.accent}; }
    }
  </style>
  <rect class="bg" x="4" y="4" width="120" height="120" rx="28"/>
  <g transform="translate(15, 15) scale(0.765)">
    ${renderMarkInner(activeId, { primary: dk.primary, accent: dk.accent }).replace(/fill="[^"]+"/g, (m, offset, str) => m)}
  </g>
</svg>\n`;
  // Better: clean dark squircle tile works cleanly on BOTH light and dark browser tabs without disappearing!
  const cleanFaviconSvg = renderAppIconSvg(activeId, activeConcept, { platform: 'windows', size: 64, flat: true });
  writeFile(path.join(dir, 'favicon.svg'), cleanFaviconSvg);

  const f16 = renderRgba(renderAppIconSvg(activeId, activeConcept, { platform: 'windows', size: 16 }), 16);
  const f32 = renderRgba(renderAppIconSvg(activeId, activeConcept, { platform: 'windows', size: 32 }), 32);
  const f48 = renderRgba(renderAppIconSvg(activeId, activeConcept, { platform: 'windows', size: 48 }), 48);
  const f180 = renderPng(renderAppIconSvg(activeId, activeConcept, { platform: 'windows', size: 180 }), 180);
  const f192 = renderPng(renderAppIconSvg(activeId, activeConcept, { platform: 'windows', size: 192 }), 192);
  const f512 = renderPng(renderAppIconSvg(activeId, activeConcept, { platform: 'windows', size: 512 }), 512);

  writeFile(path.join(dir, 'favicon-16x16.png'), f16.png);
  writeFile(path.join(dir, 'favicon-32x32.png'), f32.png);
  writeFile(path.join(dir, 'favicon-48x48.png'), f48.png);
  writeFile(path.join(dir, 'apple-touch-icon.png'), f180);
  writeFile(path.join(dir, 'android-chrome-192x192.png'), f192);
  writeFile(path.join(dir, 'android-chrome-512x512.png'), f512);
  writeFile(
    path.join(dir, 'favicon.ico'),
    buildIcoBuffer([
      { size: 16, png: f16.png, pixels: f16.pixels },
      { size: 32, png: f32.png, pixels: f32.pixels },
      { size: 48, png: f48.png, pixels: f48.pixels },
    ])
  );

  const manifest = {
    name: 'Glide',
    short_name: 'Glide',
    description: tokens.tagline,
    icons: [
      { src: '/android-chrome-192x192.png', sizes: '192x192', type: 'image/png' },
      { src: '/android-chrome-512x512.png', sizes: '512x512', type: 'image/png' },
    ],
    theme_color: tokens.colors.dark.bg,
    background_color: tokens.colors.dark.bg,
    display: 'standalone',
  };
  writeFile(path.join(dir, 'site.webmanifest'), JSON.stringify(manifest, null, 2) + '\n');
}

// ============================================================================
// 5. SOCIAL MEDIA KIT (CHECKED SIZES + SAFE AREAS)
// ============================================================================
function subtleGridPattern(id, spacing = 40) {
  return `
    <pattern id="${id}" width="${spacing}" height="${spacing}" patternUnits="userSpaceOnUse">
      <path d="M ${spacing} 0 L 0 0 0 ${spacing}" fill="none" stroke="#94A3B8" stroke-opacity="0.06" stroke-width="1"/>
    </pattern>
  `;
}

// Reusable calm pill accent bar (matches the unified rounded-cap motif of the Aperture mark)
function bladeBar(x, y, w, h, fill) {
  return `<rect x="${x}" y="${y}" width="${w}" height="${h}" rx="${(h / 2).toFixed(1)}" fill="${fill}"/>`;
}

function renderBannerBg(w, h, id, accentX = 0.78, accentY = 0.5) {
  const d = tokens.colors.dark;
  const dk = activeConcept.dark;
  return `
    <defs>
      <linearGradient id="bg-${id}" x1="0" y1="0" x2="1" y2="1">
        <stop offset="0%" stop-color="#0C111C"/>
        <stop offset="55%" stop-color="${d.bg}"/>
        <stop offset="100%" stop-color="#06080D"/>
      </linearGradient>
      <radialGradient id="glow-${id}" cx="${accentX}" cy="${accentY}" r="0.55">
        <stop offset="0%" stop-color="${dk.accent}" stop-opacity="0.22"/>
        <stop offset="55%" stop-color="${dk.accent}" stop-opacity="0.06"/>
        <stop offset="100%" stop-color="${dk.accent}" stop-opacity="0"/>
      </radialGradient>
      <linearGradient id="blade-${id}" x1="0" y1="0" x2="1" y2="0">
        <stop offset="0%" stop-color="${dk.accentLeft}"/>
        <stop offset="100%" stop-color="${dk.accentRight}"/>
      </linearGradient>
      ${subtleGridPattern(`grid-${id}`, 44)}
    </defs>
    <rect width="${w}" height="${h}" fill="url(#bg-${id})"/>
    <rect width="${w}" height="${h}" fill="url(#grid-${id})"/>
    <rect width="${w}" height="${h}" fill="url(#glow-${id})"/>
  `;
}

function lockupInline(x, y, scale, { primary, accent, textFill }) {
  const tp = textToPath(jakarta600, 'Glide', 86, -0.02);
  const markScale = 0.80;
  const markVisual = 92 * markScale;
  const gap = Math.round(19.5 * markScale * 1.95);
  const midY = 56;
  const capMid = (tp.capTop + tp.capBottom) / 2;
  return `
    <g transform="translate(${x}, ${y}) scale(${scale})">
      <g transform="translate(${(-16 * markScale).toFixed(2)}, ${(midY - 64 * markScale).toFixed(2)}) scale(${markScale})">
        ${renderMarkInner(activeId, { primary, accent })}
      </g>
      <path d="${tp.d}" transform="translate(${(markVisual + gap - tp.bb.x1).toFixed(2)}, ${(midY - capMid).toFixed(2)})" fill="${textFill}"/>
    </g>
  `;
}

function techPillsRow(x, y, items, accent) {
  let cx = x;
  return items
    .map((label) => {
      const w = Math.round(label.length * 8.6 + 32);
      const pill = `
        <g transform="translate(${cx}, ${y})">
          <rect width="${w}" height="32" rx="8" fill="#111827" stroke="#243047" stroke-width="1.2"/>
          <circle cx="14" cy="16" r="3.5" fill="${accent}"/>
          <text x="26" y="20.5" fill="#CBD5E1" font-family="JetBrains Mono" font-weight="500" font-size="13">${label}</text>
        </g>
      `;
      cx += w + 12;
      return pill;
    })
    .join('');
}

function exportSocialKit() {
  const dir = path.join(BRAND_DIR, 'social');
  const dk = activeConcept.dark;
  const d = tokens.colors.dark;

  // 1. Square Avatar (1024x1024 + 400x400) — full-bleed dark studio background so circular & rounded crops look razor-sharp
  const avatarSvg = `<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">
    <defs>
      <linearGradient id="av-bg" x1="0" y1="0" x2="0" y2="1">
        <stop offset="0%" stop-color="${dk.tileTop}"/>
        <stop offset="100%" stop-color="${dk.tileBottom}"/>
      </linearGradient>
      <radialGradient id="av-glow" cx="0.62" cy="0.5" r="0.40">
        <stop offset="0%" stop-color="${dk.accent}" stop-opacity="0.24"/>
        <stop offset="100%" stop-color="${dk.accent}" stop-opacity="0"/>
      </radialGradient>
      <linearGradient id="av-blade" x1="0" y1="0" x2="1" y2="0">
        <stop offset="0%" stop-color="${dk.accentLeft}"/>
        <stop offset="100%" stop-color="${dk.accentRight}"/>
      </linearGradient>
    </defs>
    <rect width="1024" height="1024" fill="url(#av-bg)"/>
    <rect width="1024" height="1024" fill="url(#av-glow)"/>
    <!-- Centered inside 66% circular-crop safe diameter -->
    <g transform="translate(212, 212) scale(4.6875)">
      ${renderMarkInner(activeId, { primary: dk.primary, accent: dk.accent, bladeFill: 'url(#av-blade)' })}
    </g>
  </svg>`;
  writeFile(path.join(dir, 'avatar-1024x1024.svg'), avatarSvg);
  writeFile(path.join(dir, 'avatar-1024x1024.png'), renderPng(avatarSvg, 1024));
  writeFile(path.join(dir, 'avatar-400x400.png'), renderPng(avatarSvg, 400));

  // 2. X Header (1500x500)
  // Safe areas: top 60px, bottom 60px, bottom-left avatar zone (x < 360, y > 300) kept completely clear!
  // Shift primary hero cleanly right of x=390 (centered-right composition) with giant subtle architectural watermark on far right.
  const xSvg = `<svg xmlns="http://www.w3.org/2000/svg" width="1500" height="500" viewBox="0 0 1500 500">
    ${renderBannerBg(1500, 500, 'xh', 0.80, 0.48)}
    <!-- Subtle oversized architectural mark watermark on right edge -->
    <g transform="translate(1090, 58) scale(3.0)" opacity="0.11">
      ${renderMarkInner(activeId, { primary: '#94A3B8', accent: dk.accent })}
    </g>
    <!-- Crisp main composition strictly inside safe zone (x: 390..1380, y: 90..410) -->
    ${lockupInline(390, 108, 0.92, { primary: dk.primary, accent: dk.accent, textFill: dk.primary })}
    <text x="392" y="256" fill="${d.text}" font-family="Plus Jakarta Sans" font-weight="600" font-size="34" letter-spacing="-0.8">
      Pixel-sharp remote desktop for Mac &amp; Windows.
    </text>
    <text x="392" y="294" fill="${d.textMuted}" font-family="Inter" font-weight="400" font-size="19">
      Native Swift + Rust · Hybrid HEVC 4:2:0 / 4:4:4 · Noise XX encrypted · Direct LAN &amp; Tailscale
    </text>
    ${techPillsRow(392, 326, ['HEVC 4:4:4', 'Encrypted UDP', 'Open Source', 'getglide.dev'], dk.accent)}
    <!-- Subtle top precision blade rule -->
    ${bladeBar(392, 92, 72, 6, 'url(#blade-xh)')}
  </svg>`;
  writeFile(path.join(dir, 'x-header-1500x500.svg'), xSvg);
  writeFile(path.join(dir, 'x-header-1500x500.png'), renderPng(xSvg, 1500));

  // 3. LinkedIn Personal Banner (1584x396) — bottom-left avatar clear (x < 440, y > 210)
  const liPersonalSvg = `<svg xmlns="http://www.w3.org/2000/svg" width="1584" height="396" viewBox="0 0 1584 396">
    ${renderBannerBg(1584, 396, 'lip', 0.82, 0.5)}
    <g transform="translate(1220, 34) scale(2.55)" opacity="0.11">
      ${renderMarkInner(activeId, { primary: '#94A3B8', accent: dk.accent })}
    </g>
    ${bladeBar(450, 74, 68, 5, 'url(#blade-lip)')}
    ${lockupInline(448, 92, 0.82, { primary: dk.primary, accent: dk.accent, textFill: dk.primary })}
    <text x="450" y="226" fill="${d.text}" font-family="Plus Jakarta Sans" font-weight="600" font-size="30" letter-spacing="-0.6">
      Native remote desktop. Razor-sharp text at rest, fast motion.
    </text>
    <text x="450" y="262" fill="${d.textMuted}" font-family="Inter" font-weight="400" font-size="17">
      Swift macOS host + Rust Windows viewer · Direct over LAN or Tailscale · MIT open source
    </text>
    ${techPillsRow(450, 290, ['Hybrid 4:4:4', 'Noise XX', 'getglide.dev'], dk.accent)}
  </svg>`;
  writeFile(path.join(dir, 'linkedin-banner-1584x396.svg'), liPersonalSvg);
  writeFile(path.join(dir, 'linkedin-banner-1584x396.png'), renderPng(liPersonalSvg, 1584));

  // 4. LinkedIn Company Banner (1512x256)
  const liCoSvg = `<svg xmlns="http://www.w3.org/2000/svg" width="1512" height="256" viewBox="0 0 1512 256">
    ${renderBannerBg(1512, 256, 'lic', 0.84, 0.5)}
    <g transform="translate(1210, -20) scale(2.2)" opacity="0.11">
      ${renderMarkInner(activeId, { primary: '#94A3B8', accent: dk.accent })}
    </g>
    ${lockupInline(112, 72, 0.92, { primary: dk.primary, accent: dk.accent, textFill: dk.primary })}
    <line x1="472" y1="74" x2="472" y2="182" stroke="#243047" stroke-width="1.5"/>
    <text x="514" y="118" fill="${d.text}" font-family="Plus Jakarta Sans" font-weight="600" font-size="28" letter-spacing="-0.6">
      Pixel-sharp remote desktop for Mac &amp; Windows
    </text>
    <text x="514" y="156" fill="${d.textMuted}" font-family="JetBrains Mono" font-weight="400" font-size="15">
      Swift + Rust · Hybrid HEVC 4:2:0 / 4:4:4 · Noise XX · getglide.dev
    </text>
  </svg>`;
  writeFile(path.join(dir, 'linkedin-company-1512x256.svg'), liCoSvg);
  writeFile(path.join(dir, 'linkedin-company-1512x256.png'), renderPng(liCoSvg, 1512));

  // 5. YouTube Channel Banner (2560x1440)
  // Strict safe area visible on ALL devices (mobile + desktop + TV): centered 1546x423 box at x=507..2053, y=508..931!
  const ytSvg = `<svg xmlns="http://www.w3.org/2000/svg" width="2560" height="1440" viewBox="0 0 2560 1440">
    ${renderBannerBg(2560, 1440, 'yt', 0.5, 0.5)}
    <!-- Extended TV ambient horizontal rails (outside safe box) -->
    <line x1="0" y1="508" x2="2560" y2="508" stroke="#1E293B" stroke-opacity="0.45" stroke-width="1"/>
    <line x1="0" y1="931" x2="2560" y2="931" stroke="#1E293B" stroke-opacity="0.45" stroke-width="1"/>
    <g transform="translate(1740, 520) scale(3.1)" opacity="0.11">
      ${renderMarkInner(activeId, { primary: '#94A3B8', accent: dk.accent })}
    </g>
    <!-- ALL branding and text strictly inside x: 560..1990, y: 550..890 -->
    ${bladeBar(600, 566, 84, 7, 'url(#blade-yt)')}
    ${lockupInline(596, 594, 1.15, { primary: dk.primary, accent: dk.accent, textFill: dk.primary })}
    <text x="600" y="766" fill="${d.text}" font-family="Plus Jakarta Sans" font-weight="600" font-size="38" letter-spacing="-0.9">
      Pixel-sharp remote desktop for Mac &amp; Windows.
    </text>
    <text x="600" y="814" fill="${d.textMuted}" font-family="Inter" font-weight="400" font-size="22">
      Native Swift + Rust · Hybrid HEVC 4:4:4 · Encrypted UDP · Direct LAN &amp; Tailscale
    </text>
    <text x="600" y="866" fill="${dk.accentRight}" font-family="JetBrains Mono" font-weight="500" font-size="18">
      getglide.dev  ·  github.com/sudoBrandino/glide
    </text>
  </svg>`;
  writeFile(path.join(dir, 'youtube-banner-2560x1440.svg'), ytSvg);
  writeFile(path.join(dir, 'youtube-banner-2560x1440.png'), renderPng(ytSvg, 2560));

  // 6. Discord Server Banner (960x540) — keep top 64px completely clear for server title overlay!
  const dcServerSvg = `<svg xmlns="http://www.w3.org/2000/svg" width="960" height="540" viewBox="0 0 960 540">
    ${renderBannerBg(960, 540, 'dcs', 0.72, 0.56)}
    <g transform="translate(620, 128) scale(2.6)" opacity="0.12">
      ${renderMarkInner(activeId, { primary: '#94A3B8', accent: dk.accent })}
    </g>
    <!-- Content starts cleanly at y=148 (well below 64px top bar) -->
    ${bladeBar(76, 152, 64, 6, 'url(#blade-dcs)')}
    ${lockupInline(74, 174, 0.96, { primary: dk.primary, accent: dk.accent, textFill: dk.primary })}
    <text x="76" y="328" fill="${d.text}" font-family="Plus Jakarta Sans" font-weight="600" font-size="30" letter-spacing="-0.6">
      Native remote desktop for Mac &amp; Windows
    </text>
    <text x="76" y="366" fill="${d.textMuted}" font-family="Inter" font-weight="400" font-size="18">
      Hybrid HEVC 4:2:0 / 4:4:4 · Noise XX encrypted · Open source
    </text>
    ${techPillsRow(76, 408, ['macOS 14+', 'Windows 10/11', 'getglide.dev'], dk.accent)}
  </svg>`;
  writeFile(path.join(dir, 'discord-server-banner-960x540.svg'), dcServerSvg);
  writeFile(path.join(dir, 'discord-server-banner-960x540.png'), renderPng(dcServerSvg, 960));

  // 7. Discord Profile Banner (680x240) — bottom-left avatar clear (x < 190, y > 130)
  const dcProfileSvg = `<svg xmlns="http://www.w3.org/2000/svg" width="680" height="240" viewBox="0 0 680 240">
    ${renderBannerBg(680, 240, 'dcp', 0.80, 0.5)}
    <g transform="translate(495, 10) scale(1.75)" opacity="0.12">
      ${renderMarkInner(activeId, { primary: '#94A3B8', accent: dk.accent })}
    </g>
    ${lockupInline(204, 46, 0.68, { primary: dk.primary, accent: dk.accent, textFill: dk.primary })}
    <text x="206" y="150" fill="${d.text}" font-family="Plus Jakarta Sans" font-weight="600" font-size="20" letter-spacing="-0.4">
      Pixel-sharp remote desktop
    </text>
    <text x="206" y="180" fill="${d.textMuted}" font-family="JetBrains Mono" font-weight="400" font-size="13">
      Swift + Rust · HEVC 4:4:4 · getglide.dev
    </text>
  </svg>`;
  writeFile(path.join(dir, 'discord-profile-banner-680x240.svg'), dcProfileSvg);
  writeFile(path.join(dir, 'discord-profile-banner-680x240.png'), renderPng(dcProfileSvg, 680));

  // 8. GitHub Repository Social Preview (1280x640)
  // Clean split: left hero identity + factual tagline + spec badges, right subtle architectural diagram card (Mac -> Encrypted UDP/TCP -> PC)
  const ghSvg = `<svg xmlns="http://www.w3.org/2000/svg" width="1280" height="640" viewBox="0 0 1280 640">
    ${renderBannerBg(1280, 640, 'gh', 0.78, 0.45)}
    <!-- Subtle outer card border -->
    <rect x="24" y="24" width="1232" height="592" rx="22" fill="none" stroke="#1E293B" stroke-width="1.5"/>

    <!-- Left column -->
    ${bladeBar(82, 92, 76, 6, 'url(#blade-gh)')}
    ${lockupInline(80, 118, 1.08, { primary: dk.primary, accent: dk.accent, textFill: dk.primary })}

    <text x="82" y="294" fill="${d.text}" font-family="Plus Jakarta Sans" font-weight="700" font-size="40" letter-spacing="-1.1">
      Sharp text at rest.
    </text>
    <text x="82" y="344" fill="${d.text}" font-family="Plus Jakarta Sans" font-weight="700" font-size="40" letter-spacing="-1.1">
      Fast motion in flight.
    </text>
    <text x="82" y="396" fill="${d.textMuted}" font-family="Inter" font-weight="400" font-size="20">
      Native remote desktop for Mac &amp; Windows, written from scratch.
    </text>
    <text x="82" y="426" fill="${d.textMuted}" font-family="Inter" font-weight="400" font-size="20">
      Direct over LAN or Tailscale. No accounts, no passwords.
    </text>

    ${techPillsRow(82, 476, ['Swift + Rust', 'Hybrid HEVC 4:4:4', 'Noise XX', 'MIT'], dk.accent)}

    <text x="82" y="566" fill="${dk.accentRight}" font-family="JetBrains Mono" font-weight="500" font-size="16">
      getglide.dev   ·   github.com/sudoBrandino/glide
    </text>

    <!-- Right column: architectural pipeline preview card -->
    <g transform="translate(804, 110)">
      <rect width="396" height="420" rx="18" fill="#0D1320" stroke="#222E44" stroke-width="1.5"/>
      <text x="28" y="42" fill="${d.textSubtle}" font-family="JetBrains Mono" font-weight="500" font-size="12" letter-spacing="1.2">HYBRID PIPELINE</text>

      <!-- Node 1: Mac Host -->
      <rect x="28" y="64" width="340" height="84" rx="12" fill="#131B2B" stroke="#26334D"/>
      <text x="48" y="96" fill="${d.text}" font-family="Plus Jakarta Sans" font-weight="600" font-size="17">Mac Host · Swift</text>
      <text x="48" y="122" fill="${d.textMuted}" font-family="JetBrains Mono" font-size="12">ScreenCaptureKit → VideoToolbox</text>
      <rect x="248" y="80" width="104" height="24" rx="6" fill="#1A2B54"/>
      <text x="300" y="96" text-anchor="middle" fill="${dk.accentRight}" font-family="JetBrains Mono" font-weight="500" font-size="11">4:2:0 + 4:4:4</text>

      <!-- Connector 1 -->
      <line x1="198" y1="148" x2="198" y2="180" stroke="${dk.accent}" stroke-width="2" stroke-dasharray="4 4"/>

      <!-- Node 2: Encrypted Transport -->
      <rect x="28" y="180" width="340" height="68" rx="12" fill="#111D38" stroke="${dk.accent}" stroke-opacity="0.55"/>
      <text x="48" y="210" fill="${dk.accentRight}" font-family="JetBrains Mono" font-weight="500" font-size="13">Noise XX · ChaCha20-Poly1305</text>
      <text x="48" y="232" fill="${d.textMuted}" font-family="Inter" font-size="13">Encrypted UDP video + TCP fallback · Pinned keys</text>

      <!-- Connector 2 -->
      <line x1="198" y1="248" x2="198" y2="280" stroke="${dk.accent}" stroke-width="2" stroke-dasharray="4 4"/>

      <!-- Node 3: Windows Viewer -->
      <rect x="28" y="280" width="340" height="84" rx="12" fill="#131B2B" stroke="#26334D"/>
      <text x="48" y="312" fill="${d.text}" font-family="Plus Jakarta Sans" font-weight="600" font-size="17">Windows Viewer · Rust</text>
      <text x="48" y="338" fill="${d.textMuted}" font-family="JetBrains Mono" font-size="12">Media Foundation → D3D11 1:1</text>
      <rect x="278" y="296" width="74" height="24" rx="6" fill="#142921"/>
      <text x="315" y="312" text-anchor="middle" fill="#4ADE80" font-family="JetBrains Mono" font-weight="500" font-size="11">NATIVE</text>

      <text x="28" y="396" fill="${d.textSubtle}" font-family="JetBrains Mono" font-size="11">Direct LAN / Tailscale · Windows host (preview)</text>
    </g>
  </svg>`;
  writeFile(path.join(dir, 'github-social-preview-1280x640.svg'), ghSvg);
  writeFile(path.join(dir, 'github-social-preview-1280x640.png'), renderPng(ghSvg, 1280));

  // 9. Open Graph Card (1200x630) — strict 1080x600 safe area (60px side margins, 15px top/bottom)
  const ogSvg = `<svg xmlns="http://www.w3.org/2000/svg" width="1200" height="630" viewBox="0 0 1200 630">
    ${renderBannerBg(1200, 630, 'og', 0.82, 0.45)}
    <g transform="translate(830, 110) scale(3.2)" opacity="0.14">
      ${renderMarkInner(activeId, { primary: '#94A3B8', accent: dk.accent })}
    </g>
    <!-- Centered inside 1080x600 safe zone (x: 84..1116, y: 40..590) -->
    ${bladeBar(86, 86, 84, 7, 'url(#blade-og)')}
    ${lockupInline(84, 116, 1.15, { primary: dk.primary, accent: dk.accent, textFill: dk.primary })}

    <text x="86" y="302" fill="${d.text}" font-family="Plus Jakarta Sans" font-weight="700" font-size="48" letter-spacing="-1.4">
      Native remote desktop for
    </text>
    <text x="86" y="362" fill="${d.text}" font-family="Plus Jakarta Sans" font-weight="700" font-size="48" letter-spacing="-1.4">
      Mac &amp; Windows.
    </text>

    <text x="86" y="422" fill="${d.textMuted}" font-family="Inter" font-weight="400" font-size="22">
      Hybrid HEVC 4:2:0 motion + 4:4:4 pixel-exact text. Direct LAN &amp; Tailscale.
    </text>

    ${techPillsRow(86, 466, ['Swift + Rust', 'Encrypted UDP', 'Noise XX', 'Open Source'], dk.accent)}

    <text x="86" y="562" fill="${dk.accentRight}" font-family="JetBrains Mono" font-weight="500" font-size="18">
      getglide.dev
    </text>
  </svg>`;
  writeFile(path.join(dir, 'og-card-1200x630.svg'), ogSvg);
  writeFile(path.join(dir, 'og-card-1200x630.png'), renderPng(ogSvg, 1200));

  // 10. Blank Post Template (1600x900 + 1200x675) — ready for dropping announcements, screenshots, or clips
  const postSvg = `<svg xmlns="http://www.w3.org/2000/svg" width="1600" height="900" viewBox="0 0 1600 900">
    ${renderBannerBg(1600, 900, 'post', 0.85, 0.2)}
    <!-- Top bar: brand lockup left, URL right -->
    ${lockupInline(72, 48, 0.56, { primary: dk.primary, accent: dk.accent, textFill: dk.primary })}
    <text x="1528" y="88" text-anchor="end" fill="${d.textSubtle}" font-family="JetBrains Mono" font-weight="500" font-size="17">getglide.dev</text>
    <!-- Clean open stage frame for content / screenshot / release card -->
    <rect x="72" y="136" width="1456" height="680" rx="22" fill="#0B101A" fill-opacity="0.72" stroke="#222E44" stroke-width="1.5"/>
    <!-- Subtle precision corner ticks inside stage -->
    ${bladeBar(104, 168, 56, 5, 'url(#blade-post)')}
    <!-- Footer bar -->
    <text x="72" y="856" fill="${d.textSubtle}" font-family="Inter" font-weight="400" font-size="16">
      Native remote desktop for Mac &amp; Windows · Open source (MIT)
    </text>
    <text x="1528" y="856" text-anchor="end" fill="${d.textSubtle}" font-family="JetBrains Mono" font-weight="400" font-size="15">
      github.com/sudoBrandino/glide
    </text>
  </svg>`;
  writeFile(path.join(dir, 'post-template-1600x900.svg'), postSvg);
  writeFile(path.join(dir, 'post-template-1600x900.png'), renderPng(postSvg, 1600));
  writeFile(path.join(dir, 'post-template-1200x675.png'), renderPng(postSvg, 1200));
}

// ============================================================================
// 6. RUNNERS-UP CONCEPTS ARCHIVE + BRAND GUIDE VISUAL SHEETS
// ============================================================================
function exportAllConceptsArchive() {
  const conceptsRoot = path.join(BRAND_DIR, 'concepts');
  for (const [id, c] of Object.entries(tokens.concepts)) {
    const cDir = path.join(conceptsRoot, id);
    exportLogoKit(id, c, cDir);
    const macSvg = renderAppIconSvg(id, c, { platform: 'macos', size: 512 });
    writeFile(path.join(cDir, `app-icon-macos.svg`), macSvg);
    writeFile(path.join(cDir, `app-icon-macos-512.png`), renderPng(macSvg, 512));
  }

  // Visual comparison board of all 3 finished directions
  const list = Object.entries(tokens.concepts);
  const boardSvg = `<svg xmlns="http://www.w3.org/2000/svg" width="1560" height="620" viewBox="0 0 1560 620">
    <rect width="1560" height="620" fill="#080B11"/>
    <text x="48" y="58" fill="#F5F7FA" font-family="Plus Jakarta Sans" font-weight="700" font-size="28" letter-spacing="-0.6">Glide Brand Directions — Single-Source Concept Archive</text>
    <text x="48" y="88" fill="#9AA5B8" font-family="Inter" font-size="15">Switch activeConcept in brand/tokens.json and run npm run build to regenerate the full kit from any direction.</text>
    ${list
      .map(([id, c], i) => {
        const x = 48 + i * 496;
        const isWinner = id === activeId;
        const badgeText = isWinner ? 'ACTIVE / SELECTED' : 'RUNNER-UP';
        const badgeBg = isWinner ? '#1A2B54' : '#181E2B';
        const badgeFg = isWinner ? '#6E96FF' : '#9AA5B8';
        const tile = squirclePath(10, 10, 108, 0.235);
        return `
        <g transform="translate(${x}, 118)">
          <rect width="472" height="462" rx="18" fill="#0F141F" stroke="${isWinner ? c.dark.accent : '#222B3D'}" stroke-width="${isWinner ? 2 : 1.2}"/>
          <rect x="24" y="22" width="${isWinner ? 148 : 96}" height="24" rx="6" fill="${badgeBg}"/>
          <text x="34" y="38" fill="${badgeFg}" font-family="JetBrains Mono" font-weight="500" font-size="11">${badgeText}</text>
          <text x="24" y="76" fill="#F5F7FA" font-family="Plus Jakarta Sans" font-weight="700" font-size="22">${c.name}</text>
          <text x="24" y="100" fill="#9AA5B8" font-family="Inter" font-size="13">${c.shortLabel || c.summary}</text>
          <!-- App icon -->
          <g transform="translate(24, 122)">
            <rect width="184" height="184" rx="14" fill="#080B11" stroke="#1E2738"/>
            <g transform="translate(14, 14) scale(1.22)">
              <path d="${tile}" fill="${c.dark.tileTop}" stroke="#28354D" stroke-width="1.2"/>
              <g transform="translate(22, 22) scale(0.65625)">
                ${renderMarkInner(id, { primary: c.dark.primary, accent: c.dark.accent })}
              </g>
            </g>
          </g>
          <!-- Mono & Light marks -->
          <g transform="translate(224, 122)">
            <rect width="224" height="86" rx="12" fill="${c.light.surface}" stroke="#D8DFEB"/>
            <g transform="translate(20, 17) scale(0.41)">
              ${renderMarkInner(id, { primary: c.light.primary, accent: c.light.accent })}
            </g>
            <g transform="translate(110, 17) scale(0.41)">
              ${renderMarkInner(id, { primary: '#090B10', mono: true })}
            </g>
            <rect y="98" width="224" height="86" rx="12" fill="${c.dark.surface}" stroke="#222B3D"/>
            <g transform="translate(20, 115) scale(0.41)">
              ${renderMarkInner(id, { primary: c.dark.primary, accent: c.dark.accent })}
            </g>
            <g transform="translate(110, 115) scale(0.41)">
              ${renderMarkInner(id, { primary: '#FFFFFF', mono: true })}
            </g>
          </g>
          <!-- Swatch strip -->
          <g transform="translate(24, 328)">
            <rect width="136" height="44" rx="8" fill="${c.dark.surface}" stroke="#2A3447"/>
            <text x="12" y="27" fill="#F5F7FA" font-family="JetBrains Mono" font-size="11">${c.dark.surface}</text>
            <rect x="148" width="136" height="44" rx="8" fill="${c.dark.accent}"/>
            <text x="160" y="27" fill="#080B11" font-family="JetBrains Mono" font-weight="500" font-size="11">${c.dark.accent}</text>
            <rect x="296" width="128" height="44" rx="8" fill="${c.light.accent}"/>
            <text x="308" y="27" fill="#FFFFFF" font-family="JetBrains Mono" font-weight="500" font-size="11">${c.light.accent}</text>
          </g>
          <text x="24" y="408" fill="#7B879C" font-family="JetBrains Mono" font-size="12">npm run build:${id}</text>
          <text x="24" y="436" fill="#7B879C" font-family="Inter" font-size="12">brand/concepts/${id}/</text>
        </g>`;
      })
      .join('')}
  </svg>`;
  writeFile(path.join(conceptsRoot, 'exploration-board.png'), renderPng(boardSvg, 1560));
}

function exportBrandGuideSheets(contrastReport) {
  const dir = path.join(BRAND_DIR, 'guides');
  const d = tokens.colors.dark;
  const l = tokens.colors.light;
  const dk = activeConcept.dark;

  // 1. Color Palette & Contrast Sheet
  const darkSwatches = [
    ['Obsidian Base', d.bg, '#F5F7FA'],
    ['Obsidian Surface', d.surface, '#F5F7FA'],
    ['Obsidian Card', d.surfaceSubtle, '#F5F7FA'],
    ['Border Hairline', d.border, '#F5F7FA'],
    ['Optical White', d.text, '#080B11'],
    ['Slate Muted', d.textMuted, '#080B11'],
    ['Signal Ultramarine', d.accent, '#FFFFFF'],
    ['Ultramarine Bright', d.accentBright, '#080B11'],
  ];
  const lightSwatches = [
    ['Studio Paper', l.bg, '#0B101B'],
    ['Pure Surface', l.surface, '#0B101B'],
    ['Soft Tint', l.surfaceSubtle, '#0B101B'],
    ['Light Hairline', l.border, '#0B101B'],
    ['Obsidian Ink', l.text, '#FFFFFF'],
    ['Ink Muted', l.textMuted, '#FFFFFF'],
    ['Deep Ultramarine', l.accent, '#FFFFFF'],
    ['Accent Tint', l.accentMuted, '#0B101B'],
  ];

  const paletteSvg = `<svg xmlns="http://www.w3.org/2000/svg" width="1440" height="820" viewBox="0 0 1440 820">
    <rect width="1440" height="820" fill="#080B11"/>
    <text x="48" y="56" fill="#F5F7FA" font-family="Plus Jakarta Sans" font-weight="700" font-size="28" letter-spacing="-0.6">Glide Color System — Verified WCAG AA / AAA</text>
    <text x="48" y="84" fill="#9AA5B8" font-family="Inter" font-size="14">Dark-first obsidian palette paired with crisp studio light surfaces and Ultramarine accent.</text>

    <text x="48" y="132" fill="#7B879C" font-family="JetBrains Mono" font-size="12" letter-spacing="1.2">DARK MODE TOKENS</text>
    ${darkSwatches
      .map(([name, hex, fg], i) => {
        const x = 48 + (i % 4) * 342;
        const y = 148 + Math.floor(i / 4) * 106;
        return `<g transform="translate(${x}, ${y})">
          <rect width="322" height="88" rx="12" fill="${hex}" stroke="#29354D"/>
          <text x="16" y="34" fill="${fg}" font-family="Plus Jakarta Sans" font-weight="600" font-size="15">${name}</text>
          <text x="16" y="64" fill="${fg}" fill-opacity="0.82" font-family="JetBrains Mono" font-size="13">${hex}</text>
        </g>`;
      })
      .join('')}

    <text x="48" y="400" fill="#7B879C" font-family="JetBrains Mono" font-size="12" letter-spacing="1.2">LIGHT MODE TOKENS</text>
    ${lightSwatches
      .map(([name, hex, fg], i) => {
        const x = 48 + (i % 4) * 342;
        const y = 416 + Math.floor(i / 4) * 106;
        return `<g transform="translate(${x}, ${y})">
          <rect width="322" height="88" rx="12" fill="${hex}" stroke="#CBD5E1"/>
          <text x="16" y="34" fill="${fg}" font-family="Plus Jakarta Sans" font-weight="600" font-size="15">${name}</text>
          <text x="16" y="64" fill="${fg}" fill-opacity="0.82" font-family="JetBrains Mono" font-size="13">${hex}</text>
        </g>`;
      })
      .join('')}

    <text x="48" y="668" fill="#7B879C" font-family="JetBrains Mono" font-size="12" letter-spacing="1.2">KEY CONTRAST RATIOS (AUTOMATED BUILD CHECK)</text>
    ${contrastReport
      .slice(0, 6)
      .map((r, i) => {
        const x = 48 + (i % 3) * 456;
        const y = 684 + Math.floor(i / 3) * 56;
        return `<g transform="translate(${x}, ${y})">
          <rect width="436" height="44" rx="10" fill="#0F141F" stroke="#222B3D"/>
          <text x="14" y="27" fill="#CBD5E1" font-family="Inter" font-size="13">${r.pair}</text>
          <text x="422" y="27" text-anchor="end" fill="#4ADE80" font-family="JetBrains Mono" font-weight="500" font-size="13">${r.ratio}:1 (${r.level})</text>
        </g>`;
      })
      .join('')}
  </svg>`;
  writeFile(path.join(dir, 'color-palette.png'), renderPng(paletteSvg, 1440));

  // 2. Spacing & Misuse Sheet
  const doDontSvg = `<svg xmlns="http://www.w3.org/2000/svg" width="1440" height="760" viewBox="0 0 1440 760">
    <rect width="1440" height="760" fill="#080B11"/>
    <text x="48" y="56" fill="#F5F7FA" font-family="Plus Jakarta Sans" font-weight="700" font-size="28" letter-spacing="-0.6">Clearspace &amp; Misuse Rules</text>
    <text x="48" y="84" fill="#9AA5B8" font-family="Inter" font-size="14">Keep at least 0.5x mark width (1.0x preferred) clear on every side. Never distort, recolor, rotate, or place on low-contrast fills.</text>

    <!-- Clearspace diagram -->
    <g transform="translate(48, 114)">
      <rect width="656" height="280" rx="16" fill="#0F141F" stroke="#222B3D"/>
      <text x="24" y="34" fill="#4ADE80" font-family="JetBrains Mono" font-weight="500" font-size="12">DO — CLEARSPACE (0.5x MIN / 1.0x PREFERRED)</text>
      <!-- Dashed clearspace box -->
      <rect x="132" y="64" width="392" height="172" rx="8" fill="none" stroke="#4F7DFF" stroke-opacity="0.55" stroke-dasharray="6 4"/>
      ${lockupInline(204, 102, 0.84, { primary: dk.primary, accent: dk.accent, textFill: dk.primary })}
      <text x="328" y="258" text-anchor="middle" fill="#7B879C" font-family="JetBrains Mono" font-size="11">Minimum digital mark: 16 px  ·  Minimum lockup height: 20 px  ·  Print: 12 mm</text>
    </g>

    <!-- Approved monochrome & adaptive -->
    <g transform="translate(736, 114)">
      <rect width="656" height="280" rx="16" fill="#0F141F" stroke="#222B3D"/>
      <text x="24" y="34" fill="#4ADE80" font-family="JetBrains Mono" font-weight="500" font-size="12">DO — APPROVED LIGHT, DARK &amp; ONE-COLOR MONO</text>
      <rect x="24" y="58" width="292" height="188" rx="12" fill="#F7F8FC"/>
      <g transform="translate(56, 108) scale(0.70)">
        ${renderMarkInner(activeId, { primary: '#0B101B', accent: '#2450E0' })}
      </g>
      <g transform="translate(184, 108) scale(0.70)">
        ${renderMarkInner(activeId, { primary: '#090B10', mono: true })}
      </g>
      <rect x="340" y="58" width="292" height="188" rx="12" fill="#080B11" stroke="#222B3D"/>
      <g transform="translate(372, 108) scale(0.70)">
        ${renderMarkInner(activeId, { primary: '#F5F7FA', accent: '#4F7DFF' })}
      </g>
      <g transform="translate(500, 108) scale(0.70)">
        ${renderMarkInner(activeId, { primary: '#FFFFFF', mono: true })}
      </g>
    </g>

    <!-- 4 Don't boxes -->
    ${[
      {
        title: "DON'T — STRETCH OR SKEW",
        content: `<g transform="translate(104, 72) scale(1.1, 0.58)">${renderMarkInner(activeId, { primary: dk.primary, accent: dk.accent })}</g>`,
      },
      {
        title: "DON'T — ROTATE OR FLIP",
        content: `<g transform="translate(160, 134) rotate(-25) translate(-64, -64) scale(0.78)">${renderMarkInner(activeId, { primary: dk.primary, accent: dk.accent })}</g>`,
      },
      {
        title: "DON'T — PUT ON BRIGHT BLUE TILE",
        content: `<rect x="96" y="58" width="128" height="128" rx="28" fill="#2563EB"/><g transform="translate(115, 77) scale(0.70)">${renderMarkInner(activeId, { primary: '#FFFFFF', accent: '#60A5FA' })}</g>`,
      },
      {
        title: "DON'T — ADD OUTLINES OR EFFECTS",
        content: `<g transform="translate(106, 68) scale(0.84)" opacity="0.55"><path d="M 103 27 H 42 C 26 27 20 33 20 49 V 79 C 20 95 26 101 42 101 H 72" fill="none" stroke="#EC4899" stroke-width="14.5" stroke-linecap="round" stroke-dasharray="10 8"/><path d="M 58 64 H 95 C 103 64 108 69 108 77 V 87 C 108 95 103 101 95 101" fill="none" stroke="#EC4899" stroke-width="14.5" stroke-linecap="round" stroke-dasharray="10 8"/></g>`,
      },
    ]
      .map((item, i) => {
        const x = 48 + i * 342;
        return `<g transform="translate(${x}, 424)">
          <rect width="322" height="288" rx="16" fill="#0F141F" stroke="#3F1F27" stroke-width="1.4"/>
          <text x="20" y="34" fill="#F87171" font-family="JetBrains Mono" font-weight="500" font-size="11">${item.title}</text>
          ${item.content}
          <line x1="28" y1="260" x2="294" y2="260" stroke="#F87171" stroke-opacity="0.25"/>
        </g>`;
      })
      .join('')}
  </svg>`;
  writeFile(path.join(dir, 'spacing-and-misuse.png'), renderPng(doDontSvg, 1440));
}

// ============================================================================
// MAIN
// ============================================================================
console.log(`Building Glide brand kit (active concept: ${activeId})...`);
const contrastReport = runContrastAudit();
writeTokenExports();
exportLogoKit(activeId, activeConcept, path.join(BRAND_DIR, 'logo'));
exportAppIconsAndPackaging();
exportFavicons();
exportSocialKit();
exportAllConceptsArchive();
exportBrandGuideSheets(contrastReport);
console.log('Done! Brand kit built cleanly from single source.');
