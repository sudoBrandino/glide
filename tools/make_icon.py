#!/usr/bin/env python3
"""Generate windows/res/glide.ico (the viewer's app icon), mac/Resources/AppIcon.icns (the
host's) and the Microsoft Store (MSIX) logos in packaging/windows/msix/Assets, with no
third-party modules.

A rounded square with a blue→teal gradient and a white "G". ICO sizes 16–256; 256 is
PNG-compressed, the rest are 32-bit DIBs. The .icns is built with macOS `iconutil` from PNGs
(skipped elsewhere). The MSIX logos are RGBA PNGs at every scale (100–400) and, for the 44x44
app-list/taskbar icon, every target size with its unplated forms (full-bleed, like glide.ico).
Run: python3 tools/make_icon.py [--msix-only]
"""
import argparse, math, multiprocessing, os, shutil, struct, subprocess, sys, tempfile, zlib

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(HERE, "..", "windows", "res", "glide.ico")
ICNS = os.path.join(HERE, "..", "mac", "Resources", "AppIcon.icns")
MSIX_ASSETS = os.path.join(HERE, "..", "packaging", "windows", "msix", "Assets")
# iconset name -> pixel size
ICONSET = {"16x16": 16, "16x16@2x": 32, "32x32": 32, "32x32@2x": 64, "128x128": 128,
           "128x128@2x": 256, "256x256": 256, "256x256@2x": 512, "512x512": 512, "512x512@2x": 1024}
SIZES = [16, 20, 24, 32, 40, 48, 64, 256]
SS = 4  # supersampling per axis


def sample(u, v):
    """RGBA (premultiplied-ish floats 0..1) at normalized coords u,v in [0,1)."""
    # rounded square, corner radius 0.22, inset 0.03
    inset, rad = 0.03, 0.22
    x, y = u - 0.5, v - 0.5
    half = 0.5 - inset
    qx, qy = abs(x) - (half - rad), abs(y) - (half - rad)
    d = math.hypot(max(qx, 0), max(qy, 0)) + min(max(qx, qy), 0) - rad
    if d > 0:
        return None
    # gradient: top-left #3B82F6 (blue) → bottom-right #14B8A6 (teal)
    t = min(max((u + v) / 2, 0), 1)
    c0, c1 = (0x3B, 0x82, 0xF6), (0x14, 0xB8, 0xA6)
    col = [(a + (b - a) * t) / 255 for a, b in zip(c0, c1)]
    # "G": annulus r in [0.19, 0.31], open on the right between -15° and +50° (math angle, y up)
    r = math.hypot(x, y)
    ang = math.degrees(math.atan2(-y, x))
    ring = 0.19 <= r <= 0.31 and not (-15 < ang < 50)
    # crossbar: from x=0.02 to x=0.31, y in [-0.06, 0.0] (screen y down → just below center)
    bar = 0.02 <= x <= 0.31 and -0.0 <= y <= 0.06
    # vertical stub on the right going down from the bar to the ring's lower edge
    stub = 0.19 <= x <= 0.31 and 0.0 <= y <= 0.20 and r <= 0.31
    if ring or bar or stub:
        col = [1.0, 1.0, 1.0]
    return col


def render(n, ss=SS):
    SS = ss
    px = []
    for j in range(n):
        row = []
        for i in range(n):
            acc = [0.0, 0.0, 0.0, 0.0]
            for sj in range(SS):
                for si in range(SS):
                    c = sample((i + (si + 0.5) / SS) / n, (j + (sj + 0.5) / SS) / n)
                    if c:
                        acc[0] += c[0]; acc[1] += c[1]; acc[2] += c[2]; acc[3] += 1
            a = acc[3] / (SS * SS)
            if acc[3]:
                rgb = [acc[k] / acc[3] for k in range(3)]
            else:
                rgb = [0, 0, 0]
            row.append(tuple(int(round(c * 255)) for c in rgb) + (int(round(a * 255)),))
        px.append(row)
    return px


def dib(n, px):
    hdr = struct.pack("<IiiHHIIiiII", 40, n, n * 2, 1, 32, 0, 0, 0, 0, 0, 0)
    body = bytearray()
    for row in reversed(px):  # bottom-up
        for r, g, b, a in row:
            body += bytes((b, g, r, a))
    mask_stride = ((n + 31) // 32) * 4
    body += bytes(mask_stride * n)  # AND mask: all 0 (alpha channel decides)
    return hdr + bytes(body)


def png(n, px, h=None):
    """RGBA PNG, n wide and h (default n) tall."""
    raw = b"".join(b"\x00" + bytes(c for p in row for c in p) for row in px)
    def chunk(t, d):
        return struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d) & 0xFFFFFFFF)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", n, n if h is None else h, 8, 6, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b""))


def main():
    ap = argparse.ArgumentParser(description="Generate Glide's icons.")
    ap.add_argument("--msix-only", action="store_true",
                    help="only the MSIX logos (packaging/windows/msix/Assets), not glide.ico or the .icns")
    args = ap.parse_args()
    if not args.msix_only:
        write_ico()
        if sys.platform == "darwin" and shutil.which("iconutil"):
            write_icns()
    write_msix_assets()


def write_ico():
    images = []
    for n in SIZES:
        px = render(n)
        images.append((n, png(n, px) if n >= 256 else dib(n, px)))
    out = struct.pack("<HHH", 0, 1, len(images))
    offset = 6 + 16 * len(images)
    data = b""
    for n, img in images:
        out += struct.pack("<BBBBHHII", n % 256, n % 256, 0, 0, 1, 32, len(img), offset + len(data))
        data += img
    os.makedirs(os.path.dirname(OUT), exist_ok=True)
    with open(OUT, "wb") as f:
        f.write(out + data)
    print(f"wrote {OUT} ({len(out + data)} bytes)")


def write_icns():
    tmp = tempfile.mkdtemp()
    iconset = os.path.join(tmp, "AppIcon.iconset")
    os.makedirs(iconset)
    cache = {}
    for name, n in ICONSET.items():
        if n not in cache:
            cache[n] = png(n, render(n, 4 if n <= 256 else 2))
        with open(os.path.join(iconset, f"icon_{name}.png"), "wb") as f:
            f.write(cache[n])
    os.makedirs(os.path.dirname(ICNS), exist_ok=True)
    subprocess.run(["iconutil", "-c", "icns", "-o", ICNS, iconset], check=True)
    shutil.rmtree(tmp)
    print(f"wrote {ICNS} ({os.path.getsize(ICNS)} bytes)")


# MSIX logos. Each is the icon in a square box (side s, top-left ox,oy) on a transparent w x h
# canvas. Full-bleed (box = canvas) is what glide.ico is; tiles get padding so the shape doesn't
# touch the tile edge.
SCALES = (100, 125, 150, 200, 400)
TARGET_SIZES = (16, 20, 24, 30, 32, 36, 40, 48, 60, 64, 72, 80, 96, 256)
TILE_PAD = 0.09   # per side, of the tile's side: Square71/150/310 tiles
WIDE_ICON = 0.65  # icon height, of the wide tile's height


def scaled(base, scale):
    return int(base * scale / 100 + 0.5)


def msix_specs():
    """[(render spec (w, h, s, ox, oy, ss), [file names])]."""
    specs = {}

    def add(w, h, s, name):
        s = max(1, s)
        key = (w, h, s, (w - s) // 2, (h - s) // 2, 4 if max(w, h) <= 256 else 2)
        specs.setdefault(key, []).append(name)

    for scale in SCALES:
        for base, prefix, pad in ((50, "StoreLogo", 0), (44, "Square44x44Logo", 0),
                                  (71, "Square71x71Logo", TILE_PAD),
                                  (150, "Square150x150Logo", TILE_PAD),
                                  (310, "Square310x310Logo", TILE_PAD)):
            n = scaled(base, scale)
            add(n, n, n - 2 * int(n * pad + 0.5), f"{prefix}.scale-{scale}.png")
        w, h = scaled(310, scale), scaled(150, scale)
        add(w, h, int(h * WIDE_ICON + 0.5), f"Wide310x150Logo.scale-{scale}.png")
    for n in TARGET_SIZES:
        # Same pixels plated and unplated (the icon has its own backplate), light or dark.
        for suffix in ("", "_altform-unplated", "_altform-lightunplated"):
            add(n, n, n, f"Square44x44Logo.targetsize-{n}{suffix}.png")
    return list(specs.items())


def render_band(task):
    """Rows j0..j1 of one MSIX logo: ((spec, j0), rows of RGBA tuples)."""
    (w, h, s, ox, oy, ss), j0, j1 = task
    clear = (0, 0, 0, 0)
    rows = []
    for j in range(j0, j1):
        if not oy <= j < oy + s:
            rows.append([clear] * w)
            continue
        row = [clear] * ox
        for i in range(ox, ox + s):
            acc = [0.0, 0.0, 0.0, 0.0]
            for sj in range(ss):
                v = (j - oy + (sj + 0.5) / ss) / s
                for si in range(ss):
                    c = sample((i - ox + (si + 0.5) / ss) / s, v)
                    if c:
                        acc[0] += c[0]; acc[1] += c[1]; acc[2] += c[2]; acc[3] += 1
            if acc[3]:
                row.append(tuple(int(round(acc[k] / acc[3] * 255)) for k in range(3))
                           + (int(round(acc[3] / (ss * ss) * 255)),))
            else:
                row.append(clear)
        row += [clear] * (w - ox - s)
        rows.append(row)
    return (task[0], j0), rows


def write_msix_assets():
    specs = msix_specs()
    band = 16
    tasks = [(spec, j0, min(j0 + band, spec[1])) for spec, _ in specs for j0 in range(0, spec[1], band)]
    tasks.sort(key=lambda t: -(t[2] - t[1]) * t[0][2] * t[0][5] ** 2)  # biggest first
    try:
        with multiprocessing.Pool() as pool:
            done = pool.map(render_band, tasks, chunksize=1)
    except (OSError, ImportError):  # no worker processes here: one at a time
        done = [render_band(t) for t in tasks]
    bands = dict(done)
    os.makedirs(MSIX_ASSETS, exist_ok=True)
    count = 0
    for spec, names in specs:
        w, h = spec[0], spec[1]
        px = [row for j0 in range(0, h, band) for row in bands[(spec, j0)]]
        data = png(w, px, h)
        for name in names:
            with open(os.path.join(MSIX_ASSETS, name), "wb") as f:
                f.write(data)
            count += 1
    print(f"wrote {count} PNGs to {os.path.normpath(MSIX_ASSETS)}")


if __name__ == "__main__":
    main()
