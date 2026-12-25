#!/usr/bin/env python3
"""Makes the test files for the Mac viewer's sharp (4:4:4) layer. Needs `pip install av numpy pillow`.

- mac/Tests/GlideHostTests/Streams/hybrid.glidestream: a short made-up hybrid session (PROTOCOL.md
  §3.1), as host messages, each with its length in front (u32, little-endian), like a TCP record.
- .../hybrid.json: what is on screen after each frame, worked out here with FFmpeg's decoder and
  the rules of §3.1: hashes of the luma and the interleaved chroma plane.
- With --clip: the clip a Mac proves its 4:4:4 decoder with, in base64 (PictureDecoder.swift).
"""
import base64
import hashlib
import json
import struct
import sys
from fractions import Fraction
from pathlib import Path

import av
import numpy as np
from PIL import Image, ImageDraw, ImageFont

W, H = 640, 384
OUT = Path(__file__).resolve().parent.parent / "mac/Tests/GlideHostTests/Streams"


def yuv444(rgb):
    """BT.709, limited range, 8 bits."""
    r, g, b = (rgb[..., i].astype(np.float64) / 255 for i in range(3))
    y = 0.2126 * r + 0.7152 * g + 0.0722 * b
    planes = 16 + 219 * y, 128 + 224 * (b - y) / 1.8556, 128 + 224 * (r - y) / 1.5748
    return [np.clip(np.floor(p + 0.5), 0, 255).astype(np.uint8) for p in planes]


def subsample(c):
    """4:2:0 chroma on the even columns, between two rows."""
    p = np.pad(c.astype(np.int32), ((0, 0), (1, 1)), mode="edge")
    h = p[:, 0:-2] + 2 * p[:, 1:-1] + p[:, 2:]
    return ((h[0::2, 0::2] + h[1::2, 0::2] + 4) >> 3).astype(np.uint8)


def upsample(c):
    """The viewer's way back to a pixel each: the same arithmetic as its shader."""
    h, w = c.shape
    c = c.astype(np.int32)
    y, x = np.arange(h * 2), np.arange(w * 2)
    near, far = y // 2, np.clip(np.where(y % 2 == 1, y // 2 + 1, y // 2 - 1), 0, h - 1)
    left, right = x // 2, np.clip((x + 1) // 2, 0, w - 1)
    rows = 3 * c[near] + c[far]
    return ((rows[:, left] + rows[:, right] + 4) >> 3).astype(np.uint8)


class Encoder:
    def __init__(self, fmt, crf, w=W, h=H):
        self.fmt = fmt
        self.c = av.CodecContext.create("libx265", "w")
        self.c.width, self.c.height, self.c.pix_fmt = w, h, fmt
        self.c.framerate, self.c.time_base = 60, Fraction(1, 60)
        self.c.options = {"preset": "fast", "tune": "zerolatency", "crf": str(crf),
                          "x265-params": "keyint=600:min-keyint=600:scenecut=0:bframes=0:repeat-headers=1:info=0:log-level=none:"
                                         "colorprim=bt709:transfer=bt709:colormatrix=bt709:range=limited:pools=1:frame-threads=1"}
        self.d = av.CodecContext.create("hevc", "r")
        self.d.thread_count = 1
        self.d.options = {"flags": "low_delay"}
        self.n = 0

    def encode(self, planes):
        """The access unit, and the picture any decoder makes of it."""
        f = av.VideoFrame(planes[0].shape[1], planes[0].shape[0], self.fmt)
        for p, a in zip(f.planes, planes):
            buf = np.zeros((p.height, p.line_size), np.uint8)
            buf[:, :p.width] = a
            p.update(buf.tobytes())
        f.pts = self.n
        self.n += 1
        data = b"".join(bytes(p) for p in self.c.encode(f))
        assert data, "the encoder held a frame back"
        out = self.d.decode(av.Packet(data))
        assert len(out) == 1, "the decoder held a frame back"
        return data, [np.frombuffer(bytes(p), np.uint8).reshape(p.height, p.line_size)[:, :p.width].copy() for p in out[0].planes]


def scene(lines, spot=None):
    img = Image.new("RGB", (W, H), (30, 30, 34))
    d = ImageDraw.Draw(img)
    font = ImageFont.load_default(13)
    colors = [(255, 80, 80), (90, 200, 255), (255, 255, 255), (120, 230, 120), (255, 190, 60), (200, 120, 255)]
    for i, text in enumerate(lines):
        d.text((12, 10 + 20 * i), text, fill=colors[i % len(colors)], font=font)
    for x in range(0, 128, 2):  # columns of one pixel: what 4:2:0 can't show
        d.line([(480 + x, 20), (480 + x, 120)], fill=(255, 0, 0))
        d.line([(481 + x, 20), (481 + x, 120)], fill=(0, 0, 255))
    for i in range(8):  # flat colors: any seam or shift shows here
        d.rectangle([480 + 16 * i, 140, 495 + 16 * i, 200], fill=(36 * i, 36 * i, 36 * i))
        d.rectangle([480 + 16 * i, 201, 495 + 16 * i, 260], fill=((i & 1) * 200 + 20, (i >> 1 & 1) * 200 + 20, (i >> 2) * 200 + 20))
    if spot:
        d.rectangle(spot, fill=(250, 220, 90))
    return np.asarray(img)


def main():
    if "--clip" in sys.argv:
        w, h = 320, 192
        rgb = np.zeros((h, w, 3), np.uint8)
        rgb[:, 0::2], rgb[:, 1::2] = (255, 0, 0), (0, 0, 255)
        data, planes = Encoder("yuv444p", 14, w, h).encode(yuv444(rgb))
        print([np.unique(p[:, i::2]).tolist() for p in planes for i in (0, 1)], len(data), file=sys.stderr)
        print(base64.b64encode(data).decode())
        return

    text = ["fn main() {", "    let sharp = canvas.patch(rects);", "    // colored text on a dark screen", "    println!(\"{sharp:?}\");", "}"] * 3
    base = Encoder("yuv420p", 24)
    messages, screens = [], []
    canvas, sharp_pixels, last_base = None, False, None

    def config(kind, chroma):
        messages.append(struct.pack("<BHHBBBf", kind, W, H, 1, chroma, 0, 1.0))
        screens.append(None)

    def frame(rgb, sharp=False, rects=None):
        nonlocal canvas, sharp_pixels, last_base
        y, u, v = yuv444(rgb)
        key = sharp or base.n == 0
        if sharp:
            data, dec = Encoder("yuv444p", 10).encode([y, u, v])
            canvas, sharp_pixels = [p.copy() for p in dec], True
        else:
            data, dec = base.encode([y, subsample(u), subsample(v)])
            up = [dec[0], upsample(dec[1]), upsample(dec[2])]
            if rects is None:
                sharp_pixels = False
            elif rects:
                if sharp_pixels:
                    for x0, y0, w, h in rects:
                        for c, p in zip(canvas, up):
                            c[y0:y0 + h, x0:x0 + w] = p[y0:y0 + h, x0:x0 + w]
            if rects is None or (rects and not sharp_pixels):
                last_base = dec
        flags = key | sharp << 2 | (rects is not None) << 3
        body = b"" if rects is None else struct.pack("<H", len(rects)) + b"".join(struct.pack("<4H", *r) for r in rects)
        n = len(messages)
        messages.append(struct.pack("<BIQB", 0x40, n, n * 16667, flags) + body + data)
        y, c = (canvas[0], np.stack(canvas[1:], -1)) if sharp_pixels else (last_base[0], np.stack(last_base[1:], -1))
        screens.append({"chroma": "4:4:4" if sharp_pixels else "4:2:0", "y": hashlib.sha256(y.tobytes()).hexdigest(), "c": hashlib.sha256(c.tobytes()).hexdigest()})

    config(0x03, 0)
    config(0x04, 1)
    a, b, c = scene(text), scene(text, (100, 150, 140, 170)), scene(["changed"] + text[1:], (300, 300, 330, 330))
    frame(a)                                                          # moving: a whole picture
    frame(b, rects=[(96, 144, 48, 32)])                               # a change, nothing sharp yet
    frame(b, sharp=True)                                              # settled
    frame(a, rects=[(96, 144, 48, 32)])                               # a patch on sharp text
    frame(a, rects=[])                                                # nothing to show
    frame(c, rects=[(0, 0, 160, 32), (288, 288, 48, 48)])             # two patches
    frame(c, sharp=True)                                              # sharp again
    frame(a, rects=[(0, 0, 160, 32), (288, 288, 400, 400)])           # a rectangle beyond the edge
    frame(b)                                                          # moving again
    frame(b, sharp=True)
    for i in range(24):                                               # something small keeps moving
        x, y = 64 + 16 * i, 208 + 16 * (i % 3)
        frame(scene(text, (x + 2, y + 2, x + 13, y + 13)), rects=[(max(x - 16, 0), 208, 32, 48)])
    OUT.mkdir(parents=True, exist_ok=True)
    (OUT / "hybrid.glidestream").write_bytes(b"".join(struct.pack("<I", len(m)) + m for m in messages))
    (OUT / "hybrid.json").write_text(json.dumps({"width": W, "height": H, "screens": screens}, indent=1) + "\n")
    print(f"{len(messages)} messages, {sum(map(len, messages))} bytes")


main()
