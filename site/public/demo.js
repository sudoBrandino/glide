// The sharpness comparison. Text is drawn small, its color is reduced the way video does it
// (chroma.mjs, shared with the README artwork), and the blue bar divides the two versions.
import { to420 } from './chroma.js';

const $ = (id) => document.getElementById(id);
const screen = $('screen');
const canvas = $('pixels');
const grip = $('grip');
const still = matchMedia('(prefers-reduced-motion: reduce)');

// k keyword, s string, n number, f name, everything else plain.
const CODE = `|k:func| |f:show|(f: |f:Frame|) {
  |k:let| wait = |n:200
  |k:let| moving = |s:"fast"
  |k:let| still = |s:"sharp"
  |k:if| f.rests(wait) {
    send(f, still)
  } |k:else| {
    send(f, moving)
  }
}

|k:func| |f:watch|() {
  |k:let| color = |n:444
  |k:for| f |k:in| |f:frames| {
    show(f)
  }
}
`.split('\n').map((line) => line.split('|').filter(Boolean).map((p) => (/^[ksnf]:/.test(p) ? [p[0], p.slice(2)] : ['t', p])));

const view = document.createElement('canvas').getContext('2d', { willReadFrequently: true });
const out = canvas.getContext('2d');
let box, colors, full, half;
let offset = 0; // how far the code has scrolled, in text pixels
let bar = 0; // 0: the bar is at the top and everything is sharp. 1: at the bottom, all smeared.
let run = 0; // the animation in progress

function layout() {
  const css = getComputedStyle(document.documentElement);
  const v = (name) => css.getPropertyValue(name).trim();
  colors = { t: v('--glide-text'), k: v('--code-keyword'), s: v('--code-string'), n: v('--code-number'), f: v('--code-name'), bg: v('--glide-bg') };
  const w = screen.clientWidth;
  if (w < 200) return;
  const h = screen.clientHeight;
  const small = w < 791; // the labels sit outside the frame (same width as in styles.css)
  const zoom = small ? (w < 560 ? 2 : 3) : w < 1010 ? 3 : 4; // whole numbers keep every pixel square
  const s = parseFloat(getComputedStyle($('bezel')).strokeWidth);
  const pad = small ? 15 : 48;
  box = { w, h, s, small, zoom, size: zoom > 2 ? 13 : w < 330 ? 10 : 12, row: zoom > 2 ? 20 : 18 };
  box.x = s / 2 + pad;
  box.cw = Math.floor((w - box.x - s - 4) / zoom);
  // Whole rows only, centered, so no line is cut in half.
  box.rows = Math.floor((h - s * 2 - (small ? 48 : 40)) / zoom / box.row);
  box.ch = box.rows * box.row;
  box.y = (h - box.ch * zoom) / 2;
  // The handle goes right of the longest line. A phone has no room there, so it goes left, and
  // the bar's ends leave space for it.
  view.font = `${box.size}px "JetBrains Mono", monospace`;
  const end = box.x + Math.max(...CODE.map((line) => view.measureText(line.map((p) => p[1]).join('')).width)) * zoom;
  box.grip = small && end + 52 > w - s ? s * 0.9 : end + 12;
  // At either end the bar clears the text.
  box.min = box.y - (small ? 13 : 2);
  box.max = h - box.min;
  for (const c of [view.canvas, canvas]) Object.assign(c, { width: box.cw, height: box.ch });
  Object.assign(canvas.style, { left: `${box.x}px`, top: `${box.y}px`, width: `${box.cw * zoom}px`, height: `${box.ch * zoom}px` });
  offset = Math.round(offset / box.row) * box.row;
  drawText();
  drawBar();
}

function drawText() {
  const { cw, ch, size, row } = box;
  view.fillStyle = colors.bg;
  view.fillRect(0, 0, cw, ch);
  view.font = `${size}px "JetBrains Mono", monospace`;
  view.textBaseline = 'middle';
  const total = CODE.length * row;
  for (let i = 0; i < CODE.length * 2; i++) {
    const y = Math.round(i * row + row * 0.5 - (offset % total));
    if (y < -row || y > ch + row) continue;
    let x = 0;
    for (const [kind, text] of CODE[i % CODE.length]) {
      view.fillStyle = colors[kind];
      view.fillText(text, x, y);
      x += view.measureText(text).width;
    }
  }
  full = view.getImageData(0, 0, cw, ch);
  half = new ImageData(to420(full.data, cw, ch), cw, ch);
}

function drawBar() {
  const { w, h, s, small, zoom, cw, ch } = box;
  const y = box.min + (box.max - box.min) * bar;
  const cut = bar <= 0 ? 0 : bar >= 1 ? ch : Math.max(0, Math.min(ch, Math.round((y - box.y) / zoom)));
  out.putImageData(half, 0, 0);
  out.putImageData(full, 0, 0, 0, cut, cw, ch - cut);

  // The Glide mark, stretched to a screen. The bar is its blue ribbon.
  const [a, b, r, c] = [s / 2, h - s / 2, w - s / 2, small ? 40 : 56];
  const join = w * 0.8;
  const turn = Math.min(c, (b - y) * 0.5);
  $('bezel').setAttribute('d', `M${r - 8} ${a}H${a + c}C${a + c * 0.28} ${a} ${a} ${a + c * 0.28} ${a} ${a + c}V${b - c}C${a} ${b - c * 0.28} ${a + c * 0.28} ${b} ${a + c} ${b}H${join}`);
  $('blade').setAttribute('d', `M${a + s * 1.9} ${y}H${r - turn}C${r - turn * 0.28} ${y} ${r} ${y + turn * 0.28} ${r} ${y + turn}V${b - turn}C${r} ${b - turn * 0.28} ${r - turn * 0.28} ${b} ${r - turn} ${b}`);
  grip.style.top = `${y}px`;
  grip.firstElementChild.style.left = `${box.grip}px`;
  $('tag-moving').style.top = small ? '-28px' : `${y - s / 2 - 36}px`;
  $('tag-still').style.top = small ? `${h + 12}px` : `${y + s / 2 + 16}px`;
  $('tag-moving').classList.toggle('off', bar < 0.05);
  $('tag-still').classList.toggle('off', bar > 0.95);
  const pct = Math.round(bar * 100);
  grip.setAttribute('aria-valuenow', 100 - pct); // how much is sharp, so Up raises it
  grip.setAttribute('aria-valuetext', pct === 0 ? 'All still: sharp' : pct === 100 ? 'All moving: smeared color' : `Top ${pct}% moving, the rest still and sharp`);
}

const ease = (t) => 1 - (1 - t) ** 3;
const wait = (ms) => new Promise((done) => setTimeout(done, ms));
function animate(ms, step) {
  const id = run;
  return new Promise((done) => {
    const start = performance.now();
    const tick = (now) => {
      if (id !== run) return;
      const t = Math.min(1, Math.max(0, (now - start) / ms));
      step(t);
      if (t < 1) requestAnimationFrame(tick);
      else done();
    };
    requestAnimationFrame(tick);
  });
}
const moveBar = (to, ms) => {
  const from = bar;
  return animate(ms, (t) => { bar = from + (to - from) * ease(t); drawBar(); });
};

function set(value) {
  run++;
  const line = Math.round(offset / box.row) * box.row;
  if (offset !== line) {
    offset = line;
    drawText();
  }
  bar = Math.min(1, Math.max(0, value));
  drawBar();
}

const follow = (e) => set((e.clientY - screen.getBoundingClientRect().top - box.min) / (box.max - box.min));
let held = false;
for (const el of [canvas, grip]) {
  el.addEventListener('pointerdown', (e) => {
    if (e.button || (el === canvas && e.pointerType === 'touch')) return;
    held = true;
    el.setPointerCapture(e.pointerId);
    e.preventDefault();
    grip.focus({ preventScroll: true, focusVisible: false });
    follow(e);
  });
  el.addEventListener('pointermove', (e) => held && follow(e));
  for (const type of ['pointerup', 'pointercancel']) el.addEventListener(type, () => { held = false; });
}
grip.addEventListener('keydown', (e) => {
  const to = { ArrowUp: bar - 0.05, ArrowLeft: bar - 0.05, ArrowDown: bar + 0.05, ArrowRight: bar + 0.05, PageUp: bar - 0.25, PageDown: bar + 0.25, Home: 0, End: 1 }[e.key];
  if (to === undefined) return;
  e.preventDefault();
  set(to);
});

// What happens in a session: the picture moves, stops, and 200 ms later it is sharp.
$('scroll').addEventListener('click', async () => {
  run++;
  const id = run;
  await moveBar(1, 180);
  const from = offset;
  const by = (Math.round(from / box.row) + 9) * box.row - from; // always stop on a whole line
  await animate(1500, (t) => { offset = Math.round(from + by * (t < 0.5 ? 2 * t * t : 1 - 2 * (1 - t) ** 2)); drawText(); drawBar(); });
  await wait(200);
  if (id === run) moveBar(0, 420);
});

// Between the third line and the fourth, where the bar hides no text.
const middle = () => (box.y + 3 * box.row * box.zoom - box.min) / (box.max - box.min);

await document.fonts.load('13px "JetBrains Mono"').catch(() => {});
layout();
if (still.matches) set(middle());
new ResizeObserver(layout).observe(screen);
matchMedia('(prefers-color-scheme: dark)').addEventListener('change', layout);
if (!still.matches) {
  const seen = new IntersectionObserver((entries) => {
    if (!entries[0].isIntersecting) return;
    seen.disconnect();
    if (!run) moveBar(middle(), 1100);
  }, { threshold: Math.min(1, innerHeight / screen.clientHeight) * 0.8 });
  seen.observe(screen);
}

const release = await fetch('/release.json').then((r) => (r.ok ? r.json() : {})).catch(() => ({}));
if (release.version) $('version').textContent = `See what’s new in ${release.version}`;
