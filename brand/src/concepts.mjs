// Single-source geometric definitions for Glide's three logo directions
// (Aperture = refined primary winner; Slipstream & Keystone = refined runners-up).
// All master geometry is defined on a clean 128x128 coordinate grid.

// Continuous Apple-style superellipse squircle path inside [x, x+s] x [y, y+s]
export function squirclePath(x, y, s, k = 0.235) {
  const r = s * k;
  const c = r * 0.44;
  const x0 = x;
  const y0 = y;
  const x1 = x + s;
  const y1 = y + s;
  return [
    `M ${(x0 + r).toFixed(2)} ${y0.toFixed(2)}`,
    `H ${(x1 - r).toFixed(2)}`,
    `C ${(x1 - c).toFixed(2)} ${y0.toFixed(2)} ${x1.toFixed(2)} ${(y0 + c).toFixed(2)} ${x1.toFixed(2)} ${(y0 + r).toFixed(2)}`,
    `V ${(y1 - r).toFixed(2)}`,
    `C ${x1.toFixed(2)} ${(y1 - c).toFixed(2)} ${(x1 - c).toFixed(2)} ${y1.toFixed(2)} ${(x1 - r).toFixed(2)} ${y1.toFixed(2)}`,
    `H ${(x0 + r).toFixed(2)}`,
    `C ${(x0 + c).toFixed(2)} ${y1.toFixed(2)} ${x0.toFixed(2)} ${(y1 - c).toFixed(2)} ${x0.toFixed(2)} ${(y1 - r).toFixed(2)}`,
    `V ${(y0 + r).toFixed(2)}`,
    `C ${x0.toFixed(2)} ${(y0 + c).toFixed(2)} ${(x0 + c).toFixed(2)} ${y0.toFixed(2)} ${(x0 + r).toFixed(2)} ${y0.toFixed(2)}`,
    'Z',
  ].join(' ');
}

// ============================================================================
// PRIMARY DIRECTION: APERTURE (Refined Twin-Ribbon Display G)
// Widescreen display-bezel proportions (centerlines x: 20..108, y: 27..101),
// calm 14.5-unit continuous stroke, unified round-cap terminals throughout,
// mathematically equal 22.5-unit vertical channels above & below the midline (y=64),
// and a clean 1.0-stroke-width bottom channel between the two gliding ribbons.
// ============================================================================
export const APERTURE_FRAME_STROKE =
  'M 103 27 H 42 C 26 27 20 33 20 49 V 79 C 20 95 26 101 42 101 H 72';

export const APERTURE_BLADE_STROKE =
  'M 58 64 H 95 C 103 64 108 69 108 77 V 87 C 108 95 103 101 95 101';

export const APERTURE_STROKE_WIDTH = 14.5;

// Hand-snapped pixel-perfect small masters for 16, 20, and 24 px Windows tray / favicon
function apertureSmallTile(size, { primary, accent, tileBg, mono = false, withTile = true }) {
  const c2 = mono ? primary : accent;
  if (size === 16) {
    // 16x16 exact integer grid (2px crisp strokes, 2px clear gaps, zero subpixel mud):
    // Outer tile: 16x16 rx=3.5
    // White bezel: top y=3, left x=3, bottom y=13 (stroke 2 -> spans 2..4 and 12..14, x=2..13)
    // Blue gliding corner: y=8, x=7..13 -> down x=13, y=8..13 -> return x=11..13
    const tile = withTile
      ? `<rect x="0" y="0" width="16" height="16" rx="3.5" fill="${tileBg}"/>`
      : '';
    return `
      ${tile}
      <path d="M 12.5 3.5 H 5.5 C 4 3.5 3.5 4 3.5 5.5 V 10.5 C 3.5 12 4 12.5 5.5 12.5 H 8.8"
            fill="none" stroke="${primary}" stroke-width="2" stroke-linecap="round"/>
      <path d="M 7.5 8 H 11.2 C 12.1 8 12.5 8.4 12.5 9.3 V 11.3 C 12.5 12.1 12.1 12.5 11.4 12.5"
            fill="none" stroke="${c2}" stroke-width="2" stroke-linecap="round"/>
    `;
  }
  if (size === 20) {
    const tile = withTile
      ? `<rect x="0" y="0" width="20" height="20" rx="4.5" fill="${tileBg}"/>`
      : '';
    return `
      ${tile}
      <path d="M 15.5 4.25 H 6.75 C 4.75 4.25 4 5 4 7 V 13 C 4 15 4.75 15.75 6.75 15.75 H 11"
            fill="none" stroke="${primary}" stroke-width="2.4" stroke-linecap="round"/>
      <path d="M 9 10 H 14.25 C 15.4 10 16 10.6 16 11.75 V 14 C 16 15.1 15.3 15.75 14.3 15.75"
            fill="none" stroke="${c2}" stroke-width="2.4" stroke-linecap="round"/>
    `;
  }
  if (size === 24) {
    const tile = withTile
      ? `<rect x="0" y="0" width="24" height="24" rx="5.5" fill="${tileBg}"/>`
      : '';
    return `
      ${tile}
      <path d="M 18.8 5.2 H 8.2 C 5.6 5.2 4.6 6.2 4.6 8.8 V 15.2 C 4.6 17.8 5.6 18.8 8.2 18.8 H 13.2"
            fill="none" stroke="${primary}" stroke-width="2.8" stroke-linecap="round"/>
      <path d="M 10.8 12 H 17.2 C 18.6 12 19.4 12.8 19.4 14.2 V 16.5 C 19.4 17.9 18.6 18.8 17.3 18.8"
            fill="none" stroke="${c2}" stroke-width="2.8" stroke-linecap="round"/>
    `;
  }
  return null;
}

// ============================================================================
// RUNNER-UP 1: SLIPSTREAM (Refined per Fable 5.2)
// Exact 180-degree rotational symmetry (identical blade width, chord, curve
// tension), clean rounded corners, no left-tip hook, off Supabase jade.
// ============================================================================
export const SLIPSTREAM_TOP_CLEAN =
  'M 21.5 54 C 25.5 31 44.5 18 73 18 H 106.5 C 109.1 18 110.7 20.8 109.4 23 L 95.8 46.5 C 93.1 51.1 88.2 54 82.8 54 H 21.5 Z';

export const SLIPSTREAM_BOT_CLEAN =
  'M 106.5 74 C 102.5 97 83.5 110 55 110 H 21.5 C 18.9 110 17.3 107.2 18.6 105 L 32.2 81.5 C 34.9 76.9 39.8 74 45.2 74 H 106.5 Z';

// ============================================================================
// RUNNER-UP 2: KEYSTONE (Refined per Fable 5.2)
// Exact 45-degree parallel diagonal cuts (zero channel taper), consistent
// corner radii, neutral graphite tile with illuminated 1:1 center pixel.
// ============================================================================
export const KEYSTONE_TOP_LEFT =
  'M 18 32 C 18 22.6 22.6 18 32 18 H 92 L 75 35 H 41 C 37.7 35 35 37.7 35 41 V 75 L 18 92 V 32 Z';

export const KEYSTONE_BOT_RIGHT =
  'M 110 96 C 110 105.4 105.4 110 96 110 H 36 L 53 93 H 87 C 90.3 93 93 90.3 93 87 V 53 L 110 36 V 96 Z';

export const KEYSTONE_PIXEL = '<rect x="50" y="50" width="28" height="28" rx="6"';

export function renderMarkInner(conceptId, { primary, accent, mono = false, bladeFill = null, frameId = null, bladeId = null } = {}) {
  const c2 = mono ? primary : (bladeFill || accent);
  const fAttr = frameId ? ` id="${frameId}"` : '';
  const bAttr = bladeId ? ` id="${bladeId}"` : '';

  if (conceptId === 'aperture') {
    return `
      <g${fAttr}><path d="${APERTURE_FRAME_STROKE}" fill="none" stroke="${primary}" stroke-width="${APERTURE_STROKE_WIDTH}" stroke-linecap="round" stroke-linejoin="round"/></g>
      <g${bAttr}><path d="${APERTURE_BLADE_STROKE}" fill="none" stroke="${c2}" stroke-width="${APERTURE_STROKE_WIDTH}" stroke-linecap="round" stroke-linejoin="round"/></g>
    `;
  }
  if (conceptId === 'slipstream') {
    return `
      <g${fAttr}><path d="${SLIPSTREAM_TOP_CLEAN}" fill="${primary}"/></g>
      <g${bAttr}><path d="${SLIPSTREAM_BOT_CLEAN}" fill="${c2}"/></g>
    `;
  }
  if (conceptId === 'keystone') {
    return `
      <g${fAttr}>
        <path d="${KEYSTONE_TOP_LEFT}" fill="${primary}"/>
        <path d="${KEYSTONE_BOT_RIGHT}" fill="${primary}"/>
      </g>
      <g${bAttr}>${KEYSTONE_PIXEL} fill="${c2}"/></g>
    `;
  }
  throw new Error(`Unknown concept: ${conceptId}`);
}

// App Icon SVG generator (both macOS HIG ~81% squircle and Windows full-bleed)
export function renderAppIconSvg(conceptId, conceptTokens, { platform = 'macos', size = 1024, flat = false } = {}) {
  const dk = conceptTokens.dark;

  // Hand-snapped crisp pixel masters for small Windows/favicon sizes (<= 24px)
  if (conceptId === 'aperture' && size <= 24 && platform !== 'macos') {
    const inner = apertureSmallTile(size, {
      primary: dk.primary,
      accent: dk.accent,
      tileBg: '#0E131D',
      withTile: true,
    });
    if (inner) {
      return `<svg xmlns="http://www.w3.org/2000/svg" width="${size}" height="${size}" viewBox="0 0 ${size} ${size}">${inner}</svg>`;
    }
  }

  const isMac = platform === 'macos';
  const tile = isMac ? squirclePath(10, 10, 108, 0.235) : squirclePath(3, 3, 122, 0.22);
  const tileRim = isMac ? squirclePath(10.8, 10.8, 106.4, 0.235) : squirclePath(3.8, 3.8, 120.4, 0.22);
  const markScale = isMac ? 0.672 : 0.775;
  const markOffset = (128 - 128 * markScale) / 2;
  const useFlat = flat || size <= 32;

  const glowPos =
    conceptId === 'aperture'
      ? 'cx="0.65" cy="0.54" r="0.36"'
      : conceptId === 'keystone'
        ? 'cx="0.5" cy="0.5" r="0.28"'
        : 'cx="0.52" cy="0.62" r="0.36"';

  const bladeFill = useFlat ? dk.accent : `url(#blade-grad-${conceptId})`;
  const shadowAttr = useFlat ? '' : ` filter="url(#mark-shadow-${conceptId})"`;
  const defs = useFlat
    ? ''
    : `
    <defs>
      <linearGradient id="tile-bg-${conceptId}" x1="0" y1="0" x2="0" y2="1">
        <stop offset="0%" stop-color="${dk.tileTop}"/>
        <stop offset="100%" stop-color="${dk.tileBottom}"/>
      </linearGradient>
      <linearGradient id="tile-rim-${conceptId}" x1="0" y1="0" x2="0" y2="1">
        <stop offset="0%" stop-color="#FFFFFF" stop-opacity="0.16"/>
        <stop offset="35%" stop-color="#FFFFFF" stop-opacity="0.04"/>
        <stop offset="100%" stop-color="#000000" stop-opacity="0.28"/>
      </linearGradient>
      <radialGradient id="blade-glow-${conceptId}" ${glowPos}>
        <stop offset="0%" stop-color="${dk.accent}" stop-opacity="0.22"/>
        <stop offset="100%" stop-color="${dk.accent}" stop-opacity="0"/>
      </radialGradient>
      <linearGradient id="blade-grad-${conceptId}" x1="0" y1="0" x2="1" y2="1">
        <stop offset="0%" stop-color="${dk.accentLeft}"/>
        <stop offset="100%" stop-color="${dk.accentRight}"/>
      </linearGradient>
      <filter id="mark-shadow-${conceptId}" x="-20%" y="-20%" width="140%" height="150%">
        <feDropShadow dx="0" dy="2.5" stdDeviation="2.5" flood-color="#000000" flood-opacity="0.46"/>
      </filter>
    </defs>`;

  return `<svg xmlns="http://www.w3.org/2000/svg" width="${size}" height="${size}" viewBox="0 0 128 128">
  ${defs}
  <g id="tile">
    <path d="${tile}" fill="${useFlat ? dk.tileBottom : `url(#tile-bg-${conceptId})`}"/>
    ${useFlat ? '' : `<path d="${tile}" fill="url(#blade-glow-${conceptId})"/>`}
    ${useFlat ? `<path d="${tileRim}" fill="none" stroke="#253047" stroke-width="1.5"/>` : `<path d="${tileRim}" fill="none" stroke="url(#tile-rim-${conceptId})" stroke-width="1.2"/>`}
  </g>
  <g id="mark" transform="translate(${markOffset.toFixed(2)}, ${markOffset.toFixed(2)}) scale(${markScale})"${shadowAttr}>
    ${renderMarkInner(conceptId, { primary: dk.primary, accent: dk.accent, bladeFill, frameId: 'frame', bladeId: 'blade' })}
  </g>
</svg>`;
}

// macOS Menu Bar Template Icons (18x18 pt, single-color black template for macOS auto light/dark)
// Outer display bezel stays constant; inner gliding corner indicates live connection state!
export function renderMenubarTemplateSvg(phase = 'connected', conceptId = 'aperture') {
  const scale = 'translate(0.5, 0.5) scale(0.1328125)';
  if (conceptId !== 'aperture') {
    const base = renderMarkInner(conceptId, { primary: '#000000', mono: true });
    const badge =
      phase === 'dialing'
        ? '<circle cx="15" cy="15" r="2.2" fill="#000000"/>'
        : phase === 'paused'
          ? '<rect x="12.5" y="11.8" width="1.6" height="5" rx="0.6" fill="#000000"/><rect x="15.2" y="11.8" width="1.6" height="5" rx="0.6" fill="#000000"/>'
          : phase === 'error'
            ? '<rect x="14" y="10.2" width="1.8" height="4.2" rx="0.6" fill="#000000"/><circle cx="14.9" cy="16.2" r="1.1" fill="#000000"/>'
            : '';
    return `<svg xmlns="http://www.w3.org/2000/svg" width="18" height="18" viewBox="0 0 18 18">
      <g transform="${scale}" opacity="${phase === 'idle' ? '0.6' : '1'}">${base}</g>
      ${badge}
    </svg>`;
  }
  const frameOnly = `<path d="${APERTURE_FRAME_STROKE}" fill="none" stroke="#000000" stroke-width="15.5" stroke-linecap="round" stroke-linejoin="round"/>`;
  const blade = `<path d="${APERTURE_BLADE_STROKE}" fill="none" stroke="#000000" stroke-width="15.5" stroke-linecap="round" stroke-linejoin="round"/>`;

  if (phase === 'connected') {
    // Full Twin-Ribbon Display G: bezel + locked-in gliding ribbon (active session)
    return `<svg xmlns="http://www.w3.org/2000/svg" width="18" height="18" viewBox="0 0 18 18">
      <g transform="${scale}">${frameOnly}${blade}</g>
    </svg>`;
  }
  if (phase === 'idle') {
    // Calm display bezel waiting for a viewer (subtle open lower-right corner)
    return `<svg xmlns="http://www.w3.org/2000/svg" width="18" height="18" viewBox="0 0 18 18">
      <g transform="${scale}">
        <path d="M 103 27 H 42 C 26 27 20 33 20 49 V 79 C 20 95 26 101 42 101 H 96"
              fill="none" stroke="#000000" stroke-width="15.5" stroke-linecap="round"/>
      </g>
    </svg>`;
  }
  if (phase === 'dialing') {
    // Bezel + pulsing/centered target dot inside the aperture
    return `<svg xmlns="http://www.w3.org/2000/svg" width="18" height="18" viewBox="0 0 18 18">
      <g transform="${scale}">
        ${frameOnly}
        <circle cx="88" cy="74" r="11" fill="#000000"/>
      </g>
    </svg>`;
  }
  if (phase === 'paused') {
    // Bezel + two crisp vertical pause bars
    return `<svg xmlns="http://www.w3.org/2000/svg" width="18" height="18" viewBox="0 0 18 18">
      <g transform="${scale}">
        ${frameOnly}
        <line x1="78" y1="62" x2="78" y2="96" stroke="#000000" stroke-width="14" stroke-linecap="round"/>
        <line x1="104" y1="62" x2="104" y2="96" stroke="#000000" stroke-width="14" stroke-linecap="round"/>
      </g>
    </svg>`;
  }
  if (phase === 'error') {
    // Bezel + crisp exclamation indicator inside the lower-right aperture
    return `<svg xmlns="http://www.w3.org/2000/svg" width="18" height="18" viewBox="0 0 18 18">
      <g transform="${scale}">
        ${frameOnly}
        <line x1="92" y1="54" x2="92" y2="79" stroke="#000000" stroke-width="14" stroke-linecap="round"/>
        <circle cx="92" cy="100" r="7.5" fill="#000000"/>
      </g>
    </svg>`;
  }
  throw new Error(`Unknown phase: ${phase}`);
}
