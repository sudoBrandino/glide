#!/usr/bin/env python3
"""Draws every picture the film lays on a screen, in exactly the size it is shown in:
desktops.html (our made-up desktops) and Glide's real windows (screens/*.png) -> img/SHAPE/*.png
Needs FFmpeg (FFMPEG=...) and a headless Chromium (CHROME=...). LOGO=... is brand/logo of this repository."""
import glob, os, re, subprocess, sys
from concurrent.futures import ThreadPoolExecutor
os.chdir(os.path.dirname(os.path.abspath(__file__)))
HERE = os.getcwd()
FF = os.environ.get('FFMPEG', 'ffmpeg')
CH = os.environ.get('CHROME') or sorted(glob.glob(os.path.expanduser('~/.cache/ms-playwright/chromium_headless_shell-*/*/chrome-headless-shell')))[-1]
FONTS = os.environ.get('FONTS', HERE + '/../fonts'); LOGO = os.environ.get('LOGO', HERE + '/../logo')
pool = ThreadPoolExecutor(6)
def every(jobs): list(pool.map(lambda j: j[0](*j[1:]), jobs))
def ff(*a): subprocess.run([FF, '-loglevel', 'error', '-y', *a], check=True)
def shoot(scale, w, h, out, page):
    subprocess.run([CH, '--no-sandbox', '--hide-scrollbars', '--allow-file-access-from-files', f'--force-device-scale-factor={scale}', '--default-background-color=00000000',
                    f'--window-size={w},{h}', '--virtual-time-budget=2000', f'--screenshot={HERE}/{out}', f'file://{HERE}/{page}'], check=True, capture_output=True)
def scale(src, width, out, height=-1): ff('-i', src, '-vf', f'scale={width}:{height}:flags=area+accurate_rnd', out)

# 1. The desktops in 3 times 1280 x 720.
R = 'img/raw'; os.makedirs(R, exist_ok=True)
open('.page.html', 'w').write(open('desktops.html').read().replace('FONTS', 'file://' + os.path.abspath(FONTS)))
every([(shoot, 3, 1280, 720, f'{R}/{p}.png', f'.page.html?p={p}') for p in ('studio-bg', 'studio-plan', 'workshop-bg', 'workshop-plan', 'attic')] +
      [(shoot, 3, 450, 480, f'{R}/studio-note.png', '.page.html?p=studio-note'), (shoot, 3, 410, 452, f'{R}/workshop-parts.png', '.page.html?p=workshop-parts'),
       (shoot, 6, 44, 44, f'{R}/pointer.png', '.page.html?p=pointer')])
os.unlink('.page.html')
def lay(out, base, *tops):
    a = ['-i', f'{R}/{base}.png']; g = ''; last = '0'
    for n, (t, x, y) in enumerate(tops, 1): a += ['-i', f'{R}/{t}.png']; g += f'[{last}][{n}]overlay={x}:{y}[v{n}];'; last = f'v{n}'
    ff(*a, '-filter_complex', g.rstrip(';'), '-map', f'[{last}]', f'{R}/{out}.png')
lay('studio-base', 'studio-bg', ('studio-plan', 0, 0))
every([(lay, 'workshop', 'workshop-bg', ('workshop-plan', 0, 0), ('workshop-parts', 2640, 660)),
       (lay, 'studio', 'studio-base', ('studio-note', 2484, 420)),   # the note where it is put down
       (lay, 'start', 'studio-base', ('studio-note', 1680, 588))])   # and where it lies at first

# 2. Each picture in its size, for each shape. framing() and the sizes of the screens as in glide_layout.blood.
F = {int(k): float(h) for k, h in re.findall(r'^\s+(\d+) => \([-\d.]+, [-\d.]+, ([\d.]+)\)', open('glide_layout.blood').read(), re.M)}
F[32] = float(re.search(r'_ => \([-\d.]+, [-\d.]+, ([\d.]+)\)', open('glide_layout.blood').read().split('fn framing')[1]).group(1))
def window(src, w, out):
    """One of Glide's windows, w pixels wide, with the round corners and the shadow a window has."""
    pad = round(w * .0824); r = round(w * .011); shoot(1, w + 2 * pad, round(w * 540 / 820) + 2 * pad, out, f'window.html?src=screens/{src}.png&w={w}&pad={pad}&r={r}')
def make(shape, name, high):
    d = f'img/{name}'; os.makedirs(d, exist_ok=True)
    px = lambda shot, wide, z=0: round(2 * high / F[shape * 10 + shot] * 30 / (30 - z) * wide)
    jobs = []
    def desk(out, src, w): jobs.append((scale, f'{R}/{src}.png', w, f'{d}/{out}.png', round(w * 9 / 16)))
    def session(kind, w):   # Studio in parts: the desktop, the note on it, the pointer, Glide's bar
        desk(kind + '-base', 'studio-base', w)
        jobs.append((scale, f'{R}/studio-note.png', round(w * 450 / 1280), f'{d}/{kind}-note.png'))
    big = px(2, 6.0)
    session('duo', big); session('lap', px(2, 3.4, .6)); desk('duo-workshop', 'workshop', big)
    jobs.append((window, 'list-connecting', round(big * .6404), f'{d}/duo-list.png'))
    jobs.append((scale, 'screens/bar-studio.png', round(big * .224), f'{d}/duo-bar.png'))
    jobs.append((scale, f'{R}/pointer.png', round(big * .0264), f'{d}/duo-arrow.png'))
    if shape == 3:
        jobs.append((window, 'list-connect', round(big * .6404), f'{d}/duo-list-connect.png'))
    else:
        for out, src, wide, z in (('all-start', 'start', 3.4, .6), ('all-studio', 'studio', 3.4, .6), ('all-work', 'workshop', 6, 0), ('all-attic', 'attic', 4.2, 0),
                                  ('all-studio-work', 'workshop', 3.4, .6), ('all-work-attic', 'attic', 6, 0), ('all-attic-studio', 'studio', 4.2, 0)): desk(out, src, px(0, wide, z))
        one = px(1, 6.0); session('mon', one); desk('mon-workshop', 'workshop', one)
        jobs.append((window, 'list-pair', round(one * .6404), f'{d}/mon-list.png'))
        jobs.append((scale, f'{R}/pointer.png', round(one * .0264), f'{d}/mon-arrow.png'))
        session('near', px(1, 3.4, .6)); desk('near-attic', 'attic', px(1, 4.2)); desk('duo-attic', 'attic', px(2, 4.2))
        w, h = px(3, 1.455, .06), px(3, 3.115, .06)
        jobs.append((shoot, 1, w, h, f'{d}/phone.png', f'window.html?phone=1&w={w}&h={h}&src=screens/iphone.png'))
        jobs.append((scale, f'{R}/workshop-bg.png', 1920 if shape != 2 else 3414, f'{d}/wall.png'))
        jobs.append((shoot, 1, 940, 884, f'{d}/compare.png', 'window.html?src=screens/compare.png&w=760&pad=90&r=12'))
        jobs.append((shoot, 1, 920, 288, f'{d}/code.png', 'window.html?code=1&src=screens/compare.png'))
        jobs.append((scale, f'{R}/pointer.png', 72, f'{d}/arrow.png'))
        jobs.append((scale, LOGO + '/glide-lockup-light.png', 660, f'{d}/lockup.png'))
    every(jobs)
SHAPES = {'wide': (0, 540), 'square': (1, 540), 'tall': (2, 960), 'loop': (3, 540)}
for s in sys.argv[1:] or SHAPES: make(SHAPES[s][0], s, SHAPES[s][1])
