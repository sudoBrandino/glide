#!/usr/bin/env python3
"""Glide v2 mock host (docs/PROTOCOL.md), for testing the Windows client without the Mac host.

- Session security (§1–2): Noise XXhfs or legacy XX (tools/glide_noise.py) with its own persistent key
  (--key-file), a paired-viewer list (--paired-file), pairing (--pair SECONDS opens the window;
  the 6-digit code is printed; --pair-confirm yes|no|ask decides the Mac side), and the
  ChaCha20-Poly1305 record layer. A v1 viewer gets the "unsupported version 2" reply;
  --v1-host instead behaves like an old v1 host (reads 54 bytes, closes) to test the viewer's
  error message.
- Replies to ClientHello with ServerHello, then streams an Annex-B file (looped)
  as VideoFrame records at --fps (default 60).
- Picks the stream from the client's caps/mode: sharp + HEVC 4:4:4 cap -> 4:4:4 file,
  else HEVC 4:2:0, else H.264. SetMode switches stream (sends VideoConfig + keyframe).
- Answers Ping with Pong, sends a synthetic cursor shape, logs input messages.
- RequestKeyframe restarts the file at its first keyframe.
- Clipboard (PROTOCOL.md §5): if the client sets caps bit 8, sends ClipboardCaps and logs every
  Clipboard it receives (--clip-save DIR keeps received PNGs). --clip-text/--clip-png push a
  clipboard to the client (--clip-every N repeats it); --clip-bounce sends each received
  clipboard straight back once, to check that the viewer does not echo it again (no ping-pong).
  Clipboard privacy (§5 step 4): with client caps bit 16 the ClipboardCaps carry format bit 2, received
  concealed items and clears are logged (malformed privacy metadata is rejected), --clip-concealed
  marks pushed content concealed and --clip-clear pushes a clear. --clip-on-copy TEXT and
  --clip-png-on-copy FILE answer the C key; --clip-formats 1 is a host without pictures, --clip-max-bytes N
  takes less. The selftest checks
  docs/clipboard-privacy-vectors.json.
- --selftest checks the clipboard codec against the PROTOCOL.md §5 reference bytes and the file-transfer
  codec/name sanitizer against docs/file-transfer-vectors.json (§6), and exits.
- File transfer (§6, client caps bit 11): sends FileCaps, saves files from the viewer into --file-recv
  (SHA-256 verified, never overwriting); --file-send PATH... offers files ~2 s after connect, --file-pull
  PATH... answers FilePull (Ctrl+Alt+Shift+V), --file-evil sends adversarial offers, --file-decline
  declines everything, --log-pings logs Ping queueing (input priority during uploads).
  --file-delay-ms MS slows both directions down, --file-drop-after BYTES closes the connection once in
  the middle of a transfer, and with --file-resume a transfer goes on after that (§6.9).
- The host's folders (§15): --folders DIR shows that folder and what is in it, sends what the viewer
  picks there, takes files into it and makes folders. Links and special files are left out.
- Pasting copied files (§6.7, client caps bits 8, 11 and 20): --file-copy PATH... announces a Finder copy
  --file-copy-after SECS (2) after connect; the viewer lists and fetches when something pastes.
  --file-copy-delay-ms MS slows it down, --file-copy-drop-after BYTES closes the connection midway,
  --file-copy-corrupt sends wrong SHA-256 values, --no-file-clip acts as an older host.
- --selftest checks the clipboard codec against the PROTOCOL.md §5 reference bytes (and the §3.4
  latency messages + the docs/LATENCY.md block code, and the §3.5 display messages + identity
  matching against docs/display-vectors.json) and exits.
- Multiple displays (§3.5, client caps bit 13): pretends the Mac has --displays N displays (default 2;
  a built-in panel plus external monitors), sends DisplayList after DisplayInfo and answers
  SelectDisplay with DisplayList + DisplayChanged (the video stream itself does not change).
  --display-unplug-after N drops the selected external display after N s (fallback), and plugs it back
  N s later (restored), to exercise the viewer's hot-plug handling.
- Latency (§3.4): after the client's LatencyEnable (0x80) every VideoFrame is followed by a
  FrameTiming (0x81) with the mock's send stamps; LatencyReports (0x82) are logged.
  --latency-pattern streams a live-encoded (ffmpeg, x265 zerolatency) test pattern instead of the
  files: each frame carries the mock's clock as a block code (docs/LATENCY.md), so a viewer in
  --latency-test mode can check its instrumentation against ground truth.
- Input extensions (§3.6, client caps bit 12): sends InputCaps (0x44) and logs Scroll (0x17),
  MouseDelta (0x18) and KeyExtra (0x19). --input-vectors writes docs/input-vectors.json.
- Touch, pen (§3.10) and game controllers (§11): announced to viewers that ask, logged (glide_pads.py).
- Security keys (§7, caps bit 17): codec and policy reference only (the mock never offers SkCaps);
  --sk-vectors writes docs/sk-vectors.json and --selftest checks it.
- USB redirection (§8, caps bit 18; the Windows viewer and the Mac host implement it): codec and USB/IP stream-check reference only
  (the mock never offers UsbCaps); --usb-vectors writes docs/usb-vectors.json and --selftest checks it.
- Hybrid (mode 2, needs HEVC 4:4:4 cap): ServerHello + SharpLayerConfig, base 4:2:0 stream, a
  sharp-layer 4:4:4 IDR (flags bit2) each --hybrid-period frames, and rect-only base frames (bit3).
- Audio (§3.2, client caps bit 9): AudioConfig + a continuous sine (default 440 Hz, -12 dBFS,
  48 kHz stereo) as ≤10 ms AudioFrames. Any glitch (drop, underrun, click) is easy to hear on a
  pure tone. --audio-burst 1024 mimics ScreenCaptureKit's buffer size, --audio-drift-ppm a host
  clock running fast/slow, --audio-jitter-ms random send delay, --audio-pattern 2000:1000 sends
  nothing for 1 s out of every 3 (like the Mac while silent). AudioEnable(0/1) stops/resumes.
- UDP video (§9, off by default): --udp offers direct, non-loopback viewers with caps bit 19
  a paced, encrypted UDP video stream. Control and audio stay on TCP. --udp-loss PCT drops
  outgoing datagrams (including retransmits), --udp-reorder PCT delays them 3–8 ms and
  --udp-dup PCT sends two copies. --seed INT seeds those choices (default 1). --udp-block
  suppresses all UDP output so setup times out on TCP. --udp-die-after SECS cuts UDP output
  after setup and logs PASS or WARN for whether the viewer sends UdpClose reason 1.
  --udp-abandon drops one fragment of the first delta frame in each epoch, including repairs,
  and logs PASS or WARN for whether the viewer abandons it and asks for a resync point.
  --udp-ignore-resync (implies --udp-abandon) then ignores that request and logs PASS or WARN
  for whether the viewer sends UdpClose reason 2. Failed paths retry with fresh offers after
  10, 30 and 90 s. --selftest includes an impaired UDP loopback.
- Every display at once (§13, caps bit 29): the same video for each display the viewer opens a stream
  for, with --displays N to choose from and up to --max-streams beside the first (0 = a host that can't).
  Over UDP each has a path of its own. --display-unplug-after also ends such a stream; with no display
  selected it unplugs the one of the first extra stream. CursorPos follows the pointer from stream to stream.

Usage:
  python3 tools/mock_host.py [--port 7421 | --connect HOST:PORT [--once]] [--fps 60]
      [--pair SECONDS] [--pair-confirm yes|no|ask] [--key-file F] [--paired-file F] [--v1-host]
      [--hevc streams/hevc420_1440p.h265] [--hevc444 streams/hevc444_1440p.h265]
      [--h264 streams/h264_1440p.h264] [--switch-every SECONDS] [--quiet-input]
      [--clip-text TEXT | --clip-png FILE | --clip-clear] [--clip-concealed] [--clip-every SECONDS] [--clip-bounce] [--clip-save DIR]
      [--clip-on-copy TEXT | --clip-png-on-copy FILE] [--clip-formats N] [--clip-max-bytes N]
      [--folders DIR] [--file-recv DIR] [--file-send PATH...] [--file-resume] [--file-drop-after BYTES] [--file-delay-ms MS]
      [--no-audio] [--audio-freq HZ] [--audio-right-freq HZ] [--audio-db DBFS] [--audio-burst FRAMES]
      [--audio-drift-ppm PPM] [--audio-jitter-ms MS] [--audio-pattern ON_MS:OFF_MS] [--opus [only]]
      [--latency-pattern [--pattern-size 1280x720] [--pattern-cell 8]]
      [--udp [--udp-loss PCT] [--udp-reorder PCT] [--udp-dup PCT] [--udp-block] [--udp-abandon] [--udp-ignore-resync] [--udp-die-after SECS] [--seed INT]]
  python3 tools/mock_host.py --selftest
Generate streams first with tools/make_streams.sh.
"""
import argparse, array, collections, datetime, hashlib, heapq, ipaddress, json, math, os, queue, random, select, socket, struct, subprocess, sys, threading, time
from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey
from cryptography.hazmat.primitives.ciphers.aead import ChaCha20Poly1305

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import glide_noise as gn  # noqa: E402
import glide_streams as gs  # noqa: E402
import glide_udp as gu  # noqa: E402
import glide_pads as gpads  # noqa: E402
import glide_power  # noqa: E402
import glide_update  # noqa: E402
import glide_away  # noqa: E402
T0 = time.monotonic_ns()


def mono_us():
    return (time.monotonic_ns() - T0) // 1000


def log(*a):
    print(f"[{time.strftime('%H:%M:%S')}]", *a, flush=True)


# ---------------------------------------------------------------- Annex-B

def split_nals(data):
    out, i, starts = [], 0, []
    n = len(data)
    while i + 3 <= n:
        if data[i] == 0 and data[i + 1] == 0 and data[i + 2] == 1:
            sc = i - 1 if i > 0 and data[i - 1] == 0 else i
            starts.append((sc, i + 3))
            i += 3
        else:
            i += 1
    for k, (_, p) in enumerate(starts):
        end = starts[k + 1][0] if k + 1 < len(starts) else n
        nal = data[p:end].rstrip(b"\0")
        if nal:
            out.append(nal)
    return out


def split_aus(data, codec):
    """codec 1 = HEVC, 2 = H.264. Returns [(annexb_bytes_4byte_startcodes, keyframe)]."""
    aus, cur, key, seen_vcl = [], [], False, False
    for nal in split_nals(data):
        if codec == 1:
            t = (nal[0] >> 1) & 0x3F
            vcl = t < 32
            starts = t in (32, 33, 34, 35, 39) or 41 <= t <= 44 or 48 <= t <= 55 or (vcl and len(nal) > 2 and nal[2] & 0x80)
            is_key = 16 <= t <= 23
        else:
            t = nal[0] & 0x1F
            vcl = 1 <= t <= 5
            starts = t in (6, 7, 8, 9) or 14 <= t <= 18 or (t in (1, 5) and len(nal) > 1 and nal[1] & 0x80)
            is_key = t == 5
        if seen_vcl and starts:
            aus.append((b"".join(cur), key))
            cur, key, seen_vcl = [], False, False
        seen_vcl |= vcl
        key |= is_key
        cur.append(b"\0\0\0\1" + nal)
    if cur:
        aus.append((b"".join(cur), key))
    return aus


def hevc_dims(aus):
    """Width/height via ffprobe-free heuristic: parse from SPS (minimal parser)."""
    for au, _ in aus:
        for nal in split_nals(au):
            if ((nal[0] >> 1) & 0x3F) == 33:
                return parse_hevc_sps(nal)
    return None


class Bits:
    def __init__(self, d):
        out, z = bytearray(), 0
        for b in d:
            if z >= 2 and b == 3:
                z = 0
                continue
            z = z + 1 if b == 0 else 0
            out.append(b)
        self.d, self.p = bytes(out), 0

    def u(self, n):
        v = 0
        for _ in range(n):
            v = (v << 1) | ((self.d[self.p // 8] >> (7 - self.p % 8)) & 1)
            self.p += 1
        return v

    def ue(self):
        lz = 0
        while self.u(1) == 0:
            lz += 1
        return (1 << lz) - 1 + self.u(lz)


def parse_hevc_sps(nal):
    b = Bits(nal[2:])
    b.u(4)
    msl = b.u(3)
    b.u(1)
    b.u(96)
    sp, sl = [], []
    for _ in range(msl):
        sp.append(b.u(1)); sl.append(b.u(1))
    if msl > 0:
        for _ in range(msl, 8):
            b.u(2)
    for i in range(msl):
        if sp[i]: b.u(88)
        if sl[i]: b.u(8)
    b.ue()
    chroma = b.ue()
    if chroma == 3:
        b.u(1)
    w, h = b.ue(), b.ue()
    if b.u(1):
        sub_w = 1 if chroma == 3 else 2
        sub_h = 2 if chroma == 1 else 1
        l, r, t, bt = b.ue(), b.ue(), b.ue(), b.ue()
        w -= sub_w * (l + r)
        h -= sub_h * (t + bt)
    return w, h, chroma


class Stream:
    def __init__(self, path, codec, chroma, w=2560, h=1440):
        self.path, self.codec, self.chroma = path, codec, chroma
        data = open(path, "rb").read()
        self.aus = split_aus(data, codec)
        self.w, self.h = w, h
        if codec == 1:
            d = hevc_dims(self.aus)
            if d:
                self.w, self.h, c = d
                self.chroma = 1 if c == 3 else 0
        nkey = sum(1 for _, k in self.aus if k)
        log(f"loaded {os.path.basename(path)}: {len(self.aus)} AUs, {nkey} keyframes, {self.w}x{self.h} "
            f"codec={'HEVC' if codec == 1 else 'H.264'} chroma={'4:4:4' if self.chroma else '4:2:0'} "
            f"avg {len(data) * 8 / max(1, len(self.aus)) / 1000:.0f} kbit/frame")


# ---------------------------------------------------------------- clipboard (§5)

CAP_CLIPBOARD = 1 << 8
CAP_CLIPBOARD_PRIVACY = 1 << 16
CAP_CLIPBOARD_SWITCH = 1 << 24
CLIP_TEXT, CLIP_PNG, CLIP_PRIVACY = 1, 2, 3
PRIVACY_CONCEALED, PRIVACY_CLEAR = 1, 2
CLIPBOARD_MAX = 16 << 20


def clip_encode(seq, text=None, png=None, privacy=None):
    """privacy: None, PRIVACY_CONCEALED (with content) or PRIVACY_CLEAR (alone), §5."""
    items = []
    if text is not None:
        items.append((CLIP_TEXT, text.encode()))
    if png is not None:
        items.append((CLIP_PNG, png))
    if privacy is not None:
        items.append((CLIP_PRIVACY, bytes([privacy])))
    out = bytes([0x50]) + struct.pack("<IB", seq, len(items))
    for fmt, b in items:
        out += struct.pack("<BI", fmt, len(b)) + b
    return out


def clip_decode_full(m, privacy_negotiated=True):
    """Clipboard message -> (seq, text|None, png|None, privacy|None). Raises on truncation and on
    malformed privacy metadata (§5: wrong length or value, a second format-3 item, a clear next to
    other items): such a message is never applied. Without negotiation format 3 is just unknown."""
    if m[0] != 0x50 or len(m) < 6:
        raise ValueError("not a Clipboard message")
    seq, n = struct.unpack("<IB", m[1:6])
    p, text, png, privacy, privacy_items = 6, None, None, None, 0
    for _ in range(n):
        if p + 5 > len(m):
            raise ValueError("truncated item header")
        fmt, ln = struct.unpack("<BI", m[p:p + 5])
        p += 5
        if p + ln > len(m):
            raise ValueError("truncated item")
        b = m[p:p + ln]
        p += ln
        if fmt == CLIP_TEXT and text is None:
            text = b.decode("utf-8", "replace")
        elif fmt == CLIP_PNG and png is None:
            png = b
        elif fmt == CLIP_PRIVACY and privacy_negotiated:
            privacy_items += 1
            if ln != 1 or b[0] not in (PRIVACY_CONCEALED, PRIVACY_CLEAR):
                raise ValueError("malformed privacy metadata")
            privacy = b[0]
    if privacy_items > 1:
        raise ValueError("more than one privacy item")
    if privacy == PRIVACY_CLEAR and n != 1:
        raise ValueError("a clear must be the only item")
    return seq, text, png, privacy


def clip_decode(m):
    """Clipboard message (type byte included) -> (seq, text|None, png|None). Raises on truncation."""
    return clip_decode_full(m, privacy_negotiated=False)[:3]


def clip_caps(formats=3, max_bytes=CLIPBOARD_MAX):
    return bytes([0x51]) + struct.pack("<II", formats, max_bytes)


# ---------------------------------------------------------------- latency (§3.4, docs/LATENCY.md)

TIMING_UNKNOWN = 0xFFFFFFFF
BLOCK_SYNC, BLOCK_CELLS, BLOCK_QUIET = 0b10110010, 56, 2
BLOCK_REF = "10110010000100100011010001010110011110000001010100111111"  # value 0x12345678, kind 1, counter 5


def crc8(data):
    c = 0
    for b in data:
        c ^= b
        for _ in range(8):
            c = ((c << 1) ^ 0x07) & 0xFF if c & 0x80 else (c << 1) & 0xFF
    return c


def block_bits(value, kind, counter):
    p = struct.pack(">I", value & 0xFFFFFFFF) + bytes([(kind & 15) << 4 | (counter & 15)])
    b = bytes([BLOCK_SYNC]) + p + bytes([crc8(p)])
    return [(b[i // 8] >> (7 - i % 8)) & 1 for i in range(BLOCK_CELLS)]


def frame_timing(frame_id, cap_us, flags, callback, submit, encoded, enqueued, sent):
    def d(t):
        return TIMING_UNKNOWN if t is None else max(0, min(TIMING_UNKNOWN - 1, t - cap_us))
    return bytes([0x81]) + struct.pack("<IQBIIIII", frame_id, cap_us, flags, d(callback), d(submit), d(encoded), d(enqueued), d(sent))


def latency_report_str(m):
    names = ("host", "net", "queue", "decode", "render", "scanout", "total", "ground_truth")
    n, flags = struct.unpack("<HB", m[1:4])
    vals = struct.unpack("<8I", m[4:36])
    parts = [f"{k} {'–' if v == TIMING_UNKNOWN else f'{v / 1000:.1f}'}" for k, v in zip(names, vals)]
    return f"n={n} flags={flags:#x} p50 ms: " + "  ".join(parts)


class PatternEncoder:
    """Live test-pattern stream: draws the mock clock as a block code into raw YUV frames and
    encodes them with ffmpeg/x265 (zerolatency, AUD-delimited). Yields (au, keyframe, gen_us,
    submit_us, encoded_us) per frame."""

    def __init__(self, w, h, fps, cell):
        self.w, self.h, self.fps, self.cell = w, h, fps, cell
        self.out = collections.deque()
        self.cv = threading.Condition()
        self.pending = collections.deque()  # (gen_us, submit_us) in encode order
        self.alive = True
        x265 = "keyint=60:min-keyint=60:bframes=0:repeat-headers=1:aud=1:frame-threads=1:log-level=error"
        self.proc = subprocess.Popen(
            [os.environ.get("FFMPEG", "ffmpeg"), "-v", "error", "-f", "rawvideo", "-pix_fmt", "yuv420p", "-s", f"{w}x{h}",
             "-r", str(fps), "-i", "-", "-c:v", "libx265", "-preset", "ultrafast", "-tune", "zerolatency",
             "-b:v", "20M", "-x265-params", x265, "-f", "hevc", "-"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0)
        y = bytearray([40]) * (w * h)
        for row in range(0, h, 32):  # faint grid so the background is not flat
            y[row * w:(row + 1) * w] = bytes([56]) * w
        self.bg_y = bytes(y)
        self.chroma = bytes([128]) * (w // 2 * h // 2 * 2)
        threading.Thread(target=self._gen, daemon=True).start()
        threading.Thread(target=self._read, daemon=True).start()

    def frame(self, value, counter, t):
        w, cell = self.w, self.cell
        y = bytearray(self.bg_y)
        ox, oy = 64, 64
        pw, ph = (BLOCK_CELLS + 2 * BLOCK_QUIET) * cell, 4 * cell
        for r in range(ph):
            y[(oy + r) * w + ox:(oy + r) * w + ox + pw] = bytes(pw)
        row = bytearray(pw)
        for i, bit in enumerate(block_bits(value, 2, counter)):  # kind 2 = KIND_FRAME
            if bit:
                x = (BLOCK_QUIET + i) * cell
                row[x:x + cell] = b"\xeb" * cell
        for r in range(cell, 3 * cell):
            y[(oy + r) * w + ox:(oy + r) * w + ox + pw] = row
        # A moving box, so there is motion elsewhere too.
        bx = int((t * 400) % (w - 200)) + 100
        for r in range(oy + ph + 40, min(self.h, oy + ph + 140)):
            y[r * w + bx:r * w + bx + 96] = b"\xc0" * 96
        return bytes(y) + self.chroma

    def _gen(self):
        period, nxt, counter = 1.0 / self.fps, time.monotonic(), 0
        try:
            while self.alive:
                gen = mono_us()
                data = self.frame(gen & 0xFFFFFFFF, counter, time.monotonic())
                counter += 1
                with self.cv:
                    self.pending.append((gen, mono_us()))
                self.proc.stdin.write(data)
                nxt += period
                d = nxt - time.monotonic()
                if d > 0:
                    time.sleep(d)
                else:
                    nxt = time.monotonic()
        except (BrokenPipeError, OSError, ValueError):
            pass

    def _read(self):
        fd, buf, aud = self.proc.stdout.fileno(), b"", b"\x00\x00\x00\x01\x46\x01"
        while self.alive:
            r, _, _ = select.select([fd], [], [], 0.003)
            if r:
                chunk = os.read(fd, 1 << 20)
                if not chunk:
                    return
                buf += chunk
                # Complete AUs: everything before the last AUD that is not at offset 0.
                while True:
                    i = buf.find(aud, 1)
                    if i < 0:
                        break
                    self._emit(buf[:i])
                    buf = buf[i:]
            elif buf:
                # No more bytes for 3 ms: the encoder finished this AU.
                self._emit(buf)
                buf = b""

    def _emit(self, au):
        done = mono_us()
        key = any(16 <= ((n[0] >> 1) & 0x3F) <= 23 for n in split_nals(au) if n)
        with self.cv:
            if not self.pending:
                return
            gen, sub = self.pending.popleft()
            self.out.append((au, key, gen, sub, done))
            self.cv.notify()

    def next(self, timeout=1.0):
        with self.cv:
            if not self.out:
                self.cv.wait(timeout)
            return self.out.popleft() if self.out else None

    def close(self):
        self.alive = False
        try:
            self.proc.stdin.close()
        except OSError:
            pass
        self.proc.kill()


def selftest():
    ok = True

    def check(c, what):
        nonlocal ok
        print(("  ok   " if c else "  FAIL ") + what)
        ok &= c

    check(gn.parse_pair_confirm(b"\x0a\x01") and not gn.parse_pair_confirm(b"\x0a\x00"), "PairConfirm accepts yes and no")
    bad = [b"\x0a", b"\x0a\x02", b"\x0a\xff", b"\x0a\x01\x00", b"\x08\x01"]
    check(all(_raises(lambda m=m: gn.parse_pair_confirm(m)) for m in bad), "malformed PairConfirm rejected")
    tx, rx = gn.CipherState(bytes(32)), gn.CipherState(bytes(32))
    tx.n = rx.n = (1 << 64) - 2
    last = gn.record(tx, b"last")[4:]
    check(rx.decrypt_with_ad(b"", last) == b"last", "last transport counter")
    check(_raises(lambda: gn.record(tx, b"next")) and _raises(lambda: rx.decrypt_with_ad(b"", last))
          and tx.n == rx.n == (1 << 64) - 1, "transport counters stop before wraparound")
    ref = clip_encode(1, text="hi\n")
    check(ref.hex() == "500100000001010300000068690a", "Clipboard reference bytes")
    check(clip_caps().hex() == "510300000000000001", "ClipboardCaps reference bytes")
    check(clip_decode(ref) == (1, "hi\n", None), "Clipboard decode")
    both = clip_encode(9, text="é\nx", png=b"\x89PNG")
    check(clip_decode(both) == (9, "é\nx", b"\x89PNG"), "text + png roundtrip")
    raw = bytes([0x50, 2, 0, 0, 0, 3]) + bytes([9, 1, 0, 0, 0, 7]) + bytes([1, 2, 0, 0, 0]) + b"ok" + bytes([1, 1, 0, 0, 0]) + b"x"
    check(clip_decode(raw) == (2, "ok", None), "unknown format skipped, duplicate ignored")
    trunc = all(_raises(lambda n=n: clip_decode(both[:n])) for n in range(1, len(both)))
    check(trunc, "truncation rejected")
    pv = json.load(open(os.path.join(HERE, "../docs/clipboard-privacy-vectors.json")))
    check(clip_caps(7).hex() == pv["caps"], "ClipboardCaps with the privacy bit (clipboard-privacy-vectors.json)")
    check(clip_encode(1, text="hi", privacy=PRIVACY_CONCEALED).hex() == pv["concealed"], "concealed text item (vectors)")
    check(clip_encode(2, privacy=PRIVACY_CLEAR).hex() == pv["clear"], "clear (vectors)")
    check(clip_decode_full(bytes.fromhex(pv["concealed"])) == (1, "hi", None, PRIVACY_CONCEALED)
          and clip_decode_full(bytes.fromhex(pv["clear"])) == (2, None, None, PRIVACY_CLEAR), "privacy decode")
    hello_caps = struct.unpack("<I", bytes.fromhex(pv["helloISO"])[3:7])[0]
    check(bool(hello_caps & CAP_CLIPBOARD and hello_caps & CAP_CLIPBOARD_PRIVACY), "vector ClientHello sets bits 8 and 16")
    bad = [bytes([0x50, 3, 0, 0, 0, 1, 3, 2, 0, 0, 0, 1, 1]),                                   # length 2
           bytes([0x50, 3, 0, 0, 0, 1, 3, 1, 0, 0, 0, 9]),                                      # value 9
           clip_encode(3, text="x", privacy=PRIVACY_CLEAR),                                    # clear + content
           bytes.fromhex(pv["concealed"])[:1] + bytes([1, 0, 0, 0, 3]) + bytes.fromhex(pv["concealed"])[6:] + bytes([3, 1, 0, 0, 0, 1])]  # two privacy items
    check(all(_raises(lambda b=b: clip_decode_full(b)) for b in bad), "malformed privacy metadata rejected")
    check(clip_decode(bytes.fromhex(pv["concealed"])) == (1, "hi", None), "without negotiation format 3 is skipped")
    file_selftest(check)
    folder_selftest(check)
    display_selftest(check)
    input_selftest(check)
    gpads.selftest(check)
    sk_selftest(check)
    usb_selftest(check)
    udp_selftest(check)
    stream_selftest(check)
    check(crc8(b"123456789") == 0xF4, "CRC-8/SMBUS check value")
    check("".join(map(str, block_bits(0x12345678, 1, 5))) == BLOCK_REF, "block code reference bits (docs/LATENCY.md)")
    ft = frame_timing(7, 1_000_000, 1, 1_001_500, 1_001_600, 1_009_800, 1_009_900, 1_010_100)
    check(ft.hex() == "810700000040420f000000000001dc0500004006000048260000ac26000074270000", "FrameTiming reference bytes")
    lr = bytes.fromhex("82780001f82a0000b00400002c0100000807000090010000f41a000060540000ffffffff")
    check(latency_report_str(lr).endswith("total 21.6  ground_truth –"), "LatencyReport decode")
    print("ALL TESTS PASSED" if ok else "FAILURES")
    return ok


def _raises(f):
    try:
        f()
    except (ValueError, struct.error):
        return True
    return False


# ---------------------------------------------------------------- input extensions (§3.6)

CAP_INPUT_EXT = 1 << 12
MSG_TEXT_MISSING = 0x45  # host -> viewer: not all of a typed text was seen
INPUT_CAPS_SCROLL, INPUT_CAPS_RELATIVE, INPUT_CAPS_LOCKS, INPUT_CAPS_CONSUMER, INPUT_CAPS_TEXT = 1, 2, 4, 8, 16
TEXT_MAX = 256
SCROLL_PRECISE = 1
LOCK_CAPS, LOCK_NUM, LOCK_SCROLL = 1, 2, 4


def input_caps(flags):
    return bytes([0x44]) + struct.pack("<I", flags)


def scroll(flags, dx, dy):
    return bytes([0x17, flags]) + struct.pack("<ff", dx, dy)


def mouse_delta(dx, dy):
    return bytes([0x18]) + struct.pack("<hh", dx, dy)


def lock_state(locks):
    return bytes([0x19, 0, locks])


def consumer_key(usage, down):
    return bytes([0x19, 1]) + struct.pack("<HB", usage, 1 if down else 0)


def typed_text(s):
    b = s.encode()
    return bytes([0x19, 2]) + struct.pack("<H", len(b)) + b


def is_text(s):
    """Only what may be typed (§3.6): 1-256 bytes, no control characters or macOS function-key codes."""
    return 0 < len(s.encode()) <= TEXT_MAX and not any(
        c < 0x20 or 0x7F <= c < 0xA0 or c in (0x2028, 0x2029) or 0xF700 <= c <= 0xF8FF for c in map(ord, s))


def input_decode(m):
    """-> (kind, fields) for one §3.6 message; raises ValueError/struct.error if malformed."""
    t = m[0]
    if t == 0x44 and len(m) == 5:
        return "caps", {"flags": struct.unpack("<I", m[1:5])[0]}
    if t == MSG_TEXT_MISSING:
        return "text_missing", {}
    if t == 0x17 and len(m) == 10:
        dx, dy = struct.unpack("<ff", m[2:10])
        return "scroll", {"flags": m[1], "dx": dx, "dy": dy}
    if t == 0x18 and len(m) == 5:
        dx, dy = struct.unpack("<hh", m[1:5])
        return "delta", {"dx": dx, "dy": dy}
    if t == 0x19 and len(m) >= 2:
        if m[1] == 0 and len(m) == 3:
            return "locks", {"locks": m[2]}
        if m[1] == 1 and len(m) == 5:
            u, d = struct.unpack("<HB", m[2:5])
            return "consumer", {"usage": u, "down": d != 0}
        if m[1] == 2 and len(m) >= 4 and len(m) == 4 + struct.unpack("<H", m[2:4])[0]:
            s = m[4:].decode()  # UnicodeDecodeError is a ValueError
            if is_text(s):
                return "text", {"text": s}
            raise ValueError("not text")
        if m[1] > 2:
            return "key_extra_unknown", {"kind": m[1]}
    raise ValueError(f"not a valid input-extension message: {m.hex()}")


def input_vectors():
    """The shared reference encodings (docs/input-vectors.json, PROTOCOL.md §3.6)."""
    return [
        ("InputCaps", input_caps(INPUT_CAPS_SCROLL | INPUT_CAPS_RELATIVE | INPUT_CAPS_LOCKS | INPUT_CAPS_CONSUMER | INPUT_CAPS_TEXT)),
        ("ScrollPrecise", scroll(SCROLL_PRECISE, 0.0, 0.25)),
        ("ScrollDiscrete", scroll(0, -1.0, 0.0)),
        ("MouseDelta", mouse_delta(5, -3)),
        ("LockState", lock_state(LOCK_CAPS)),
        ("ConsumerKey", consumer_key(0xCD, True)),
        ("Text", typed_text("\u00df\u00e9\u5b57\U0001f469\u200d\U0001f4bb")),
        ("TextMissing", bytes([MSG_TEXT_MISSING])),
    ]


def input_vectors_json():
    import json
    j = lambda v: json.dumps(v, ensure_ascii=True)
    rows = ",\n".join("  " + j({"name": n, "hex": b.hex()}) for n, b in input_vectors())
    return ("{\n" + ' "comment": ' + j("Generated by tools/mock_host.py --input-vectors; checked by glide-selftest, "
                                          "cargo test and mock_host.py --selftest (docs/PROTOCOL.md \u00a73.6).") + ",\n"
            ' "messages": [\n' + rows + "\n ]\n}\n")


def input_selftest(check):
    try:
        disk = open(os.path.join(HERE, "../docs/input-vectors.json")).read()
    except OSError:
        disk = ""
    check(disk == input_vectors_json(), "docs/input-vectors.json is up to date (--input-vectors)")
    for name, b in input_vectors():
        kind, f = input_decode(b)
        re = {
            "caps": lambda: input_caps(f["flags"]),
            "scroll": lambda: scroll(f["flags"], f["dx"], f["dy"]),
            "delta": lambda: mouse_delta(f["dx"], f["dy"]),
            "locks": lambda: lock_state(f["locks"]),
            "consumer": lambda: consumer_key(f["usage"], f["down"]),
            "text": lambda: typed_text(f["text"]),
            "text_missing": lambda: bytes([MSG_TEXT_MISSING]),
        }[kind]()
        check(re == b, f"{name} decode/encode roundtrip")
    check(input_decode(bytes([0x19, 7, 1, 2]))[0] == "key_extra_unknown", "KeyExtra unknown kind is skippable")
    check(all(_raises(lambda b=b, n=n: input_decode(b[:n])) for _, b in input_vectors() for n in range(1, len(b))),
          "input extension truncation rejected")
    check(input_decode(typed_text("a" * 256))[0] == "text"
          and all(_raises(lambda b=b: input_decode(b)) for b in [typed_text(""), typed_text("a" * 257), typed_text("a\n"), typed_text("\x1b"), typed_text("\x85"),
                                                                 typed_text("\u2028"), typed_text("\uf700"), bytes([0x19, 2, 1, 0, 0xFF])]),
          "typed text: empty, long, control characters and bad UTF-8 rejected")


# ---------------------------------------------------------------- file transfer (§6)

CAP_FILES = 1 << 11
CAP_FILE_CLIP = 1 << 20  # pasting copied files (§6.7)
FILE_CAPS_CLIP = 4  # FileCaps bit 2
FILE_CAPS_RESUME = 1 << 4  # §6.9
FILE_CAPS_FOLDERS = 1 << 5  # §15
FILE_FETCH_ID_BITS = 0xC0000000
FILE_FETCH_MAX = 4
FILE_CLIPS_KEPT = 4
FILE_CHUNK_MAX = 256 << 10
FILE_WINDOW = 1 << 20  # protocol maximum
FILE_SEND_WINDOW = 512 << 10  # what Glide senders use
FILE_PATH_MAX = 4096
FILE_MAX_DEPTH = 32
FILE_COMPONENT_MAX = 200
HOST_ID_BIT = 0x80000000
# status / reason codes (FileAnswer, FileCancel, FilePullResult)
ST_OK, ST_DECLINED, ST_TOO_LARGE, ST_BAD_NAME, ST_BUSY, ST_NO_SPACE, ST_IO, ST_CANCELLED, ST_VERIFY, \
    ST_PROTOCOL, ST_SOURCE_CHANGED, ST_NOTHING, ST_LATER, ST_NO_ACCESS = range(14)
FORMAT_CHARS = set([0x061C, 0xFEFF] + list(range(0x200B, 0x2010)) + list(range(0x202A, 0x202F)) +
                   list(range(0x2060, 0x2065)) + list(range(0x2066, 0x206A)))
RESERVED = {"CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"} | {f"{p}{d}" for p in ("COM", "LPT")
                                                               for d in list("0123456789") + ["\u00b9", "\u00b2", "\u00b3"]}


class PathError(ValueError):
    pass


def _ascii_upper(s):
    return "".join(c.upper() if "a" <= c <= "z" else c for c in s)


def _trunc_utf8(s, n):
    b = s.encode()
    if len(b) <= n:
        return s
    return b[:n].decode("utf-8", "ignore")


def sanitize_component(c):
    """One received path component -> a name safe on Windows and macOS (PROTOCOL.md §6.3)."""
    c = "".join("_" if (ord(ch) < 0x20 or ord(ch) == 0x7F or ch in '\\:*?"<>|' or ord(ch) in FORMAT_CHARS) else ch
                for ch in c)
    c = c.rstrip(". ") or "_"
    if _ascii_upper(c.split(".", 1)[0].rstrip(" ")) in RESERVED:
        c = "_" + c
    if len(c.encode()) > FILE_COMPONENT_MAX:
        i = c.rfind(".")
        ext = c[i:] if i > 0 and len(c[i:].encode()) <= 32 else ""
        stem = c[:len(c) - len(ext)]
        c = _trunc_utf8(stem, FILE_COMPONENT_MAX - len(ext.encode())) + ext
        c = c.rstrip(". ") or "_"
        # Step 5: the cut can expose a device name ("CON" + spaces + "x" -> "CON"): check again.
        if _ascii_upper(c.split(".", 1)[0].rstrip(" ")) in RESERVED:
            c = "_" + c
    return c


def sanitize_path(p):
    """Wire path -> list of safe components; raises PathError for paths that must be refused."""
    if not p:
        raise PathError("empty path")
    if len(p.encode()) > FILE_PATH_MAX:
        raise PathError("path too long")
    if p[0] in "/\\" or (len(p) >= 2 and p[1] == ":" and p[0].isascii() and p[0].isalpha()):
        raise PathError("absolute path")
    comps = p.split("/")
    if len(comps) > FILE_MAX_DEPTH:
        raise PathError("too deep")
    for c in comps:
        if c == "":
            raise PathError("empty component")
        if c in (".", ".."):
            raise PathError("dot component")
    return [sanitize_component(c) for c in comps]


def with_suffix(name, n, is_dir=False):
    """'a.txt', 2 -> 'a (2).txt' (collision rename; folders and dotfiles get the suffix at the end)."""
    if n <= 1:
        return name
    i = -1 if is_dir else name.rfind(".")
    return f"{name[:i]} ({n}){name[i:]}" if i > 0 else f"{name} ({n})"


def _fstr(s):
    b = s.encode()[:0xFFFF]
    return struct.pack("<H", len(b)) + b


def file_caps(flags, max_total, max_files):
    return bytes([0x70]) + struct.pack("<IQI", flags, max_total, max_files)


def file_offer(tid, entries):
    """entries: [(path, size, mtime_ms)]"""
    out = bytes([0x71]) + struct.pack("<IQI", tid, sum(e[1] for e in entries), len(entries))
    for path, size, mtime in entries:
        out += _fstr(path) + struct.pack("<Qq", size, mtime)
    return out


def file_answer(tid, status, detail=""):
    return bytes([0x72]) + struct.pack("<IB", tid, status) + _fstr(detail)


def file_chunk(tid, index, offset, data):
    return bytes([0x73]) + struct.pack("<IIQ", tid, index, offset) + data


def file_end(tid, index, sha):
    return bytes([0x74]) + struct.pack("<II", tid, index) + sha


def file_ack(tid, nbytes):
    return bytes([0x75]) + struct.pack("<IQ", tid, nbytes)


def file_cancel(tid, reason, detail=""):
    return bytes([0x76]) + struct.pack("<IB", tid, reason) + _fstr(detail)


def file_done(tid, nfiles):
    return bytes([0x77]) + struct.pack("<II", tid, nfiles)


def file_pull():
    return bytes([0x78])


def file_pull_result(status, detail=""):
    return bytes([0x79]) + struct.pack("<B", status) + _fstr(detail)


def file_clip(clip, items):
    return bytes([0x7A]) + struct.pack("<II", clip, items)


def file_clip_list(clip):
    return bytes([0x7B]) + struct.pack("<I", clip)


def file_clip_listing(clip, status, detail="", entries=()):
    """entries: [(path, size, mtime_ms)], empty unless status is 0"""
    out = bytes([0x7C]) + struct.pack("<IB", clip, status) + _fstr(detail)
    out += struct.pack("<QI", sum(e[1] for e in entries), len(entries))
    for path, size, mtime in entries:
        out += _fstr(path) + struct.pack("<Qq", size, mtime)
    return out


def file_clip_fetch(fetch, clip, first, offset=0):
    """offset: only when a paste goes on after a lost connection (§6.9); 0 is left out"""
    return bytes([0x7D]) + struct.pack("<III", fetch, clip, first) + (struct.pack("<Q", offset) if offset else b"")


def file_resume(tid, offer_sha, index, offset):
    return bytes([0x7E]) + struct.pack("<I", tid) + offer_sha + struct.pack("<IQ", index, offset)


def file_resume_at(tid, status, detail="", index=0, offset=0):
    return bytes([0x7F]) + struct.pack("<IB", tid, status) + _fstr(detail) + struct.pack("<IQ", index, offset)


def folder_open(request, folder, flags=0):
    return bytes([0xF0]) + struct.pack("<IIB", request, folder, flags)


def folder_listing(request, status, detail, more, entries):
    """entries: (id, kind, size, mtime_ms, name)."""
    out = bytes([0xF1]) + struct.pack("<IB", request, status) + _fstr(detail) + struct.pack("<BH", more, len(entries))
    return out + b"".join(struct.pack("<IBQq", i, k, s, t) + _fstr(n) for i, k, s, t, n in entries)


def files_get(request, ids):
    return bytes([0xF2]) + struct.pack("<IH", request, len(ids)) + b"".join(struct.pack("<I", i) for i in ids)


def files_result(request, status, detail="", ident=0):
    return bytes([0xF3]) + struct.pack("<IB", request, status) + _fstr(detail) + struct.pack("<I", ident)


def files_put(request, folder, transfer):
    return bytes([0xF4]) + struct.pack("<III", request, folder, transfer)


def folder_new(request, folder, name):
    return bytes([0xF5]) + struct.pack("<II", request, folder) + _fstr(name)


def files_hello(version, flags, name):
    return bytes([0xF6]) + struct.pack("<HI", version, flags) + _fstr(name)


def folder_decode(m):
    """What a viewer asks about folders (type byte included) -> (name, dict). Raises on bad input."""
    t, b = m[0], m[1:]
    if t == 0xF0:
        req, folder, flags = struct.unpack("<IIB", b)
        return "open", dict(request=req, folder=folder, flags=flags)
    if t == 0xF2:
        req, n = struct.unpack_from("<IH", b)
        return "get", dict(request=req, ids=list(struct.unpack(f"<{n}I", b[6:])))
    if t == 0xF4:
        req, folder, tid = struct.unpack("<III", b)
        return "put", dict(request=req, folder=folder, id=tid)
    if t == 0xF5:
        req, folder, n = struct.unpack_from("<IIH", b)
        if len(b) != 10 + n:
            raise ValueError("bad name")
        return "new", dict(request=req, folder=folder, name=b[10:].decode("utf-8", "replace"))
    raise ValueError(f"not a question about folders: {t:#x}")


def folder_selftest(check):
    want = {"FolderOpenStart": ("open", dict(request=1, folder=0, flags=0)), "FolderOpenHidden": ("open", dict(request=2, folder=17, flags=1)),
            "FilesGet": ("get", dict(request=4, ids=[18, 19])), "FilesPut": ("put", dict(request=5, folder=18, id=3)),
            "FolderNew": ("new", dict(request=6, folder=18, name="New folder"))}
    got = {n: folder_decode(m) for n, m in folder_vectors() if n in want}
    check(got == want, "questions about folders decode (§15)")
    check(all(_raises(lambda m=m, n=n: folder_decode(m[:n])) for k, m in folder_vectors() if k in want for n in range(1, len(m))),
          "cut-off questions about folders rejected")


def folder_vectors():
    """Looking through files (§15), in the same file as the transfers."""
    return [
        ("FolderOpenStart", folder_open(1, 0)),
        ("FolderOpenHidden", folder_open(2, 17, 1)),
        ("FolderListing", folder_listing(2, ST_OK, "", 1, [
            (18, 0, 0, 1700000000123, "Photos"), (19, 1, 5, -1, "a \u00fc.txt"), (20, 2, 0, 0, "l"), (21, 3, 9, 0, "m"),
            (22, 4, 0, 0, "pipe"), (23, 5, 0, 0, "Documents")])),
        ("FolderListingRefused", folder_listing(3, ST_NO_ACCESS, "no access", 0, [])),
        ("FilesGet", files_get(4, [18, 19])),
        ("FilesResult", files_result(4, ST_OK, "", 0x80000002)),
        ("FilesResultRefused", files_result(0, 1, "off")),
        ("FilesPut", files_put(5, 18, 3)),
        ("FolderNew", folder_new(6, 18, "New folder")),
        ("FilesHello", files_hello(2, 0, "PC")),
    ]


def file_decode(m):
    """File message (type byte included) -> (name, dict). Raises ValueError/struct.error on bad input."""
    t, b = m[0], m[1:]

    def rstr(p):
        (n,) = struct.unpack_from("<H", b, p)
        if p + 2 + n > len(b):
            raise ValueError("truncated str")
        return b[p + 2:p + 2 + n].decode("utf-8", "replace"), p + 2 + n

    if t == 0x70:
        f, mt, mf = struct.unpack("<IQI", b)
        return "caps", dict(flags=f, max_total=mt, max_files=mf)
    def rentries(n, p):
        files = []
        if n > (len(b) - p) // 18:
            raise ValueError("bad file count")
        for _ in range(n):
            path, p = rstr(p)
            size, mtime = struct.unpack_from("<Qq", b, p)
            p += 16
            files.append((path, size, mtime))
        if p != len(b):
            raise ValueError("trailing bytes")
        return files

    if t == 0x71:
        tid, total, n = struct.unpack_from("<IQI", b)
        return "offer", dict(id=tid, total=total, files=rentries(n, 16))
    if t in (0x72, 0x76):
        tid, st = struct.unpack_from("<IB", b)
        detail, p = rstr(5)
        return ("answer" if t == 0x72 else "cancel"), dict(id=tid, status=st, detail=detail)
    if t == 0x73:
        tid, idx, off = struct.unpack_from("<IIQ", b)
        return "chunk", dict(id=tid, index=idx, offset=off, data=b[16:])
    if t == 0x74:
        tid, idx = struct.unpack_from("<II", b)
        if len(b) != 40:
            raise ValueError("bad FileEnd length")
        return "end", dict(id=tid, index=idx, sha=b[8:40])
    if t == 0x75:
        tid, nb = struct.unpack("<IQ", b)
        return "ack", dict(id=tid, bytes=nb)
    if t == 0x77:
        tid, nf = struct.unpack("<II", b)
        return "done", dict(id=tid, files=nf)
    if t == 0x78:
        return "pull", {}
    if t == 0x79:
        (st,) = struct.unpack_from("<B", b)
        detail, _ = rstr(1)
        return "pull_result", dict(status=st, detail=detail)
    if t == 0x7A:
        clip, items = struct.unpack("<II", b)
        return "clip", dict(clip=clip, items=items)
    if t == 0x7B:
        return "clip_list", dict(clip=struct.unpack("<I", b)[0])
    if t == 0x7C:
        clip, st = struct.unpack_from("<IB", b)
        detail, p = rstr(5)
        total, n = struct.unpack_from("<QI", b, p)
        return "clip_listing", dict(clip=clip, status=st, detail=detail, total=total, files=rentries(n, p + 12))
    if t == 0x7D:
        fetch, clip, first, offset = struct.unpack("<IIIQ", b if len(b) != 12 else b + bytes(8))
        return "clip_fetch", dict(id=fetch, clip=clip, first=first, offset=offset)
    if t == 0x7E:
        if len(b) != 48:
            raise ValueError("bad FileResume length")
        index, offset = struct.unpack_from("<IQ", b, 36)
        return "resume", dict(id=struct.unpack_from("<I", b)[0], offer=b[4:36], index=index, offset=offset)
    if t == 0x7F:
        tid, st = struct.unpack_from("<IB", b)
        detail, p = rstr(5)
        index, offset = struct.unpack_from("<IQ", b, p)
        return "resume_at", dict(id=tid, status=st, detail=detail, index=index, offset=offset)
    raise ValueError(f"not a file message: {t:#x}")


def file_vectors():
    """The shared reference encodings (docs/file-transfer-vectors.json "messages")."""
    sha_hello = hashlib.sha256(b"hello").digest()
    return [
        ("FileCaps", file_caps(3, 8 << 30, 10000)),
        ("FileOffer", file_offer(1, [("Photos/a.jpg", 5, 1700000000123), ("b.txt", 0, -1)])),
        ("FileAnswer", file_answer(1, ST_OK)),
        ("FileAnswerDecline", file_answer(0x80000002, ST_TOO_LARGE, "max 1 GiB")),
        ("FileChunk", file_chunk(1, 0, 0, b"hello")),
        ("FileEnd", file_end(1, 0, sha_hello)),
        ("FileAck", file_ack(1, 5)),
        ("FileCancel", file_cancel(0x80000001, ST_CANCELLED, "user")),
        ("FileDone", file_done(1, 2)),
        ("FilePull", file_pull()),
        ("FilePullResult", file_pull_result(ST_NOTHING, "no files")),
        ("FileCapsClip", file_caps(7, 8 << 30, 10000)),
        ("FileClip", file_clip(7, 2)),
        ("FileClipGone", file_clip(8, 0)),
        ("FileClipList", file_clip_list(7)),
        ("FileClipListing", file_clip_listing(7, ST_OK, "skipped 1 link", [("Photos/a.jpg", 5, 1700000000123), ("b.txt", 0, -1)])),
        ("FileClipListingFailed", file_clip_listing(7, ST_NOTHING, "gone")),
        ("FileClipFetch", file_clip_fetch(0xC0000001, 7, 1)),
        ("FileClipFetchFrom", file_clip_fetch(0xC0000002, 7, 1, 262144)),
        ("FileCapsPasteResume", file_caps(0x5F, 8 << 30, 10000)),
        ("FileResumePaste", file_resume(0xC0000007, sha_hello, 0, 0)),
        ("FileResumeAtPaste", file_resume_at(0xC0000007, ST_NOTHING)),
        ("FileResume", file_resume(0x80000001, sha_hello, 1, 262144)),
        ("FileResumeAt", file_resume_at(0x80000001, ST_OK, "", 1, 262144)),
        ("FileResumeAtLater", file_resume_at(1, ST_LATER, "locked")),
    ]


# Adversarial / edge-case names: (wire path, expected components or None = refused).
PATH_VECTORS = [
    ("a.txt", ["a.txt"]),
    ("Photos/2024/IMG 1.jpg", ["Photos", "2024", "IMG 1.jpg"]),
    ("../evil.txt", None),
    ("a/../../evil.txt", None),
    ("./a.txt", None),
    ("a/./b", None),
    ("..", None),
    ("/etc/passwd", None),
    ("\\\\server\\share\\x", None),
    ("\\x", None),
    ("C:\\Windows\\x.dll", None),
    ("c:x.txt", None),
    ("C:/x", None),
    ("a//b", None),
    ("a/", None),
    ("", None),
    ("..\\..\\evil.txt", [".._.._evil.txt"]),
    ("a\\b.txt", ["a_b.txt"]),
    ("x:y.txt", None),
    ("ab:c.txt", ["ab_c.txt"]),
    ("file.txt:Zone.Identifier", ["file.txt_Zone.Identifier"]),
    ("file.txt::$DATA", ["file.txt__$DATA"]),
    ("what?.txt", ["what_.txt"]),
    ("a*b<c>d|e\"f.txt", ["a_b_c_d_e_f.txt"]),
    ("CON", ["_CON"]),
    ("con.txt", ["_con.txt"]),
    ("Con .txt", ["_Con .txt"]),
    ("nul.tar.gz", ["_nul.tar.gz"]),
    ("COM1", ["_COM1"]),
    ("lpt9.log", ["_lpt9.log"]),
    ("COM\u00b9.txt", ["_COM\u00b9.txt"]),
    ("CONIN$", ["_CONIN$"]),
    ("console.txt", ["console.txt"]),
    ("COM10", ["COM10"]),
    ("dir/AUX/x", ["dir", "_AUX", "x"]),
    ("trailing.", ["trailing"]),
    ("trailing ", ["trailing"]),
    ("dots...", ["dots"]),
    ("...", ["_"]),
    (". .", ["_"]),
    ("a/ ../b", ["a", "_", "b"]),
    ("tab\there.txt", ["tab_here.txt"]),
    ("nul\x00byte", ["nul_byte"]),
    ("del\x7f.txt", ["del_.txt"]),
    ("invoice\u202etxt.exe", ["invoice_txt.exe"]),
    ("zero\u200bwidth\ufeff.txt", ["zero_width_.txt"]),
    (".hidden", [".hidden"]),
    ("caf\u00e9/\u65e5\u672c.txt", ["caf\u00e9", "\u65e5\u672c.txt"]),
    ("x" * 250 + ".txt", ["x" * 196 + ".txt"]),
    ("\u65e5" * 100 + ".png", ["\u65e5" * 65 + ".png"]),
    ("y" * 300, ["y" * 200]),
    ("z" * 190 + "." + "e" * 40, ["z" * 190 + "." + "e" * 9]),
    ("CON" + " " * 197 + "xyz", ["_CON"]),
    ("NUL" + " " * 193 + "abcdefgh.txt", ["_NUL" + " " * 193 + ".txt"]),
    ("com1" + "." * 250 + "y", ["_com1" + "." * 194 + "y"]),
    ("/".join(["d"] * 32), ["d"] * 32),
    ("/".join(["d"] * 33), None),
    ("p" * 4097, None),
]

SUFFIX_VECTORS = [
    ("a.txt", 2, False, "a (2).txt"),
    ("archive.tar.gz", 3, False, "archive.tar (3).gz"),
    ("README", 2, False, "README (2)"),
    (".bashrc", 2, False, ".bashrc (2)"),
    ("My.Folder", 2, True, "My.Folder (2)"),
    ("a.txt", 1, False, "a.txt"),
]


def file_vectors_json():
    import json
    j = lambda v: json.dumps(v, ensure_ascii=True)
    rows = lambda items: ",\n".join("  " + j(x) for x in items)
    return ("{\n" + ' "comment": ' + j("Generated by tools/mock_host.py --file-vectors; checked by glide-selftest, "
                                          "cargo test and mock_host.py --selftest (docs/PROTOCOL.md §6). "
                                          "paths: out = sanitized components, null = refused.") + ",\n"
            ' "messages": [\n' + rows({"name": n, "hex": b.hex()} for n, b in file_vectors() + folder_vectors()) + "\n ],\n"
            ' "paths": [\n' + rows({"in": i, "out": o} for i, o in PATH_VECTORS) + "\n ],\n"
            ' "suffix": [\n' + rows({"name": n, "n": k, "dir": d, "out": o} for n, k, d, o in SUFFIX_VECTORS) + "\n ]\n}\n")


# ---------------------------------------------------------------- §3.5 multiple displays

CAP_DISPLAYS = 1 << 13
CAP_DISPLAY_MATCH = 1 << 30
DISP_VIRTUAL, DISP_MATCH = 16, 32
DISP_MAIN, DISP_BUILTIN, DISP_HIDPI, DISP_DEFAULT = 1, 2, 4, 8
REASON_SELECTED, REASON_UNAVAILABLE, REASON_FALLBACK, REASON_RESTORED, REASON_HOST, REASON_DEFAULT = range(6)
DISPLAY_LIST_MAX = 32


def display(id, name, flags=0, x=0, y=0, w=1920, h=1080, pw=None, ph=None, refresh=6000, vendor=0, model=0, serial=0):
    """One DisplayList entry as a dict (field names as in PROTOCOL.md §3.5)."""
    return {"id": id, "flags": flags, "x": x, "y": y, "width": w, "height": h,
            "pixel_width": w if pw is None else pw, "pixel_height": h if ph is None else ph,
            "refresh": refresh, "vendor": vendor, "model": model, "serial": serial, "name": name}


def display_list(streamed, selected, displays):
    out = bytes([0x06]) + struct.pack("<IIB", streamed, selected, len(displays))
    for d in displays:
        out += struct.pack("<IBiiHHHHHIII", d["id"], d["flags"], d["x"], d["y"], d["width"], d["height"],
                           d["pixel_width"], d["pixel_height"], d["refresh"], d["vendor"], d["model"], d["serial"])
        out += _fstr(d["name"])
    return out


def match_window(token, did, kind, w, h):
    return struct.pack("<BBIIBHH", 0x16, 5, token, did, kind, w, h)


def decode_match_window(data):
    tag, mode, token, did, kind, w, h = struct.unpack("<BBIIBHH", data)
    if (tag, mode) != (0x16, 5) or not did or kind > 2 or not (
            (w, h) == (0, 0) if kind == 0 else 640 <= w <= 1920 and 480 <= h <= 1728):
        raise ValueError("bad window match")
    return token, did, kind, w, h


def match_result(token, result):
    return struct.pack("<BIB", 0x4B, token, result)


WINDOW_MATCH = {"physical": match_window(1, 5, 1, 1024, 768), "virtual": match_window(2, 9, 2, 820, 1180),
                "restore": match_window(3, 9, 0, 0, 0), "matched": match_result(2, 1)}


def display_changed(display_id, reason, requested):
    return bytes([0x07]) + struct.pack("<IBI", display_id, reason, requested)


def select_display(display_id):
    return bytes([0x1A]) + struct.pack("<I", display_id)


# Host screen state (§3.7)
CAP_HOST_STATE = 1 << 21
SCREEN_DESKTOP, SCREEN_ADMIN_PROMPT, SCREEN_LOCK, SCREEN_PROTECTED, SCREEN_OTHER_SESSION = range(5)
ACCESS_SHOWN, ACCESS_INPUT, ACCESS_UNSURE = 1, 2, 4


def host_state(screen, access):
    return bytes([0x46, screen, access])


# Host type (§3.8)
HOST_TYPES = {"mac": 1, "windows": 2, "linux": 3}


def host_type(t):
    return bytes([0x47, t])


def display_decode(m):
    """DisplayList / DisplayChanged / SelectDisplay / HostState / HostType -> (kind, dict). Raises ValueError/struct.error."""
    t = m[0]
    if t == 0x46:
        if len(m) < 3:
            raise ValueError("truncated HostState")
        return "state", {"screen": m[1], "access": m[2]}
    if t == 0x47:
        if len(m) < 2:
            raise ValueError("truncated HostType")
        return "type", {"type": m[1]}
    if t == 0x1A:
        if len(m) < 5:
            raise ValueError("truncated SelectDisplay")
        return "select", {"id": struct.unpack_from("<I", m, 1)[0]}
    if t == 0x07:
        if len(m) < 10:
            raise ValueError("truncated DisplayChanged")
        i, r, q = struct.unpack_from("<IBI", m, 1)
        return "changed", {"id": i, "reason": r, "requested": q}
    if t != 0x06:
        raise ValueError(f"not a display message: {t:#x}")
    streamed, selected, n = struct.unpack_from("<IIB", m, 1)
    p, ds = 10, []
    keys = ("id", "flags", "x", "y", "width", "height", "pixel_width", "pixel_height", "refresh", "vendor", "model", "serial")
    for _ in range(n):
        d = dict(zip(keys, struct.unpack_from("<IBiiHHHHHIII", m, p)))
        p += 35
        (nl,) = struct.unpack_from("<H", m, p)
        if p + 2 + nl > len(m):
            raise ValueError("truncated display name")
        d["name"] = m[p + 2:p + 2 + nl].decode("utf-8", "replace")
        p += 2 + nl
        ds.append(d)
    return "list", {"streamed": streamed, "selected": selected, "displays": ds}


def display_match(want, displays):
    """PROTOCOL.md §3.5 identity matching: remembered {id, vendor, model, serial, name} -> id or None."""
    same = lambda d: (d["vendor"], d["model"], d["serial"]) == (want["vendor"], want["model"], want["serial"])
    for d in displays:
        if d["id"] == want["id"] and same(d):
            return d["id"]
    if want["serial"] != 0:
        return next((d["id"] for d in displays if same(d)), None)
    cands = [d for d in displays if same(d)]
    if want["vendor"] == 0 and want["model"] == 0:
        cands = [d for d in cands if d["name"] == want["name"]]
    named = [d for d in cands if d["name"] == want["name"]]
    return (named or cands or [{"id": None}])[0]["id"]


APPLE, DELL = 0x0610, 0x10AC
BUILTIN = display(1, "Built-in Retina Display", DISP_MAIN | DISP_BUILTIN | DISP_HIDPI | DISP_DEFAULT,
                  0, 0, 1512, 982, 3024, 1964, 12000, APPLE, 0xA04E, 0)
DELL_A = display(5, "DELL U2723QE", DISP_HIDPI, 1512, -300, 1920, 1080, 3840, 2160, 6000, DELL, 0x4268, 0x31324C4A)
DELL_B = display(6, "DELL U2723QE", 0, 3432, -300, 2560, 1440, 2560, 1440, 5994, DELL, 0x4268, 0x31324C4B)
TWIN_1 = display(7, "LG HDR 4K", 0, -1920, 0, 1920, 1080, refresh=6000, vendor=0x1E6D, model=0x7750)
TWIN_2 = display(8, "LG HDR 4K", 0, -3840, 0, 1920, 1080, refresh=6000, vendor=0x1E6D, model=0x7750)
VIRTUAL = display(9, "Glide Virtual Display", DISP_HIDPI, 0, 982, 1920, 1080, 3840, 2160, 6000)
SIDECAR = display(10, "Sidecar Display", 0, 0, 2062, 1366, 1024)


def display_vectors():
    """The shared reference encodings (docs/display-vectors.json "messages")."""
    return [
        ("SelectDisplay", select_display(2)),
        ("SelectDisplayAutomatic", select_display(0)),
        ("DisplayChanged", display_changed(2, REASON_FALLBACK, 5)),
        ("DisplayChangedUnavailable", display_changed(1, REASON_UNAVAILABLE, 0xDEADBEEF)),
        ("DisplayListBuiltin", display_list(1, 0, [BUILTIN])),
        ("DisplayList", display_list(5, 5, [BUILTIN, VIRTUAL, DELL_A, DELL_B])),
        ("DisplayListEmpty", display_list(3, 0, [])),
        ("DisplayListUnicode", display_list(11, 11, [display(11, "Écran 日本", DISP_MAIN | DISP_DEFAULT, -1, -2, 1, 2, 3, 4, 0, 1, 2, 3)])),
        ("HostStateAdminPrompt", host_state(SCREEN_ADMIN_PROMPT, 0)),
        ("HostStateLockUsable", host_state(SCREEN_LOCK, ACCESS_SHOWN | ACCESS_INPUT)),
        ("HostStateDesktop", host_state(SCREEN_DESKTOP, ACCESS_SHOWN | ACCESS_INPUT)),
        ("HostStateUnsure", host_state(SCREEN_DESKTOP, ACCESS_SHOWN | ACCESS_INPUT | ACCESS_UNSURE)),
        ("HostTypeMac", host_type(HOST_TYPES["mac"])),
        ("HostTypeWindows", host_type(HOST_TYPES["windows"])),
        ("HostTypeLinux", host_type(HOST_TYPES["linux"])),
    ]


def view_size(w, h, screen=None):
    b = struct.pack("<BHH", 0x15, w, h)
    return b if screen is None else b + struct.pack("<HHH", *screen)


def view_size_decode(b):
    """(view_w, view_h, screen) of a ViewSize; screen = (w, h, scale) with 0 for unknown, or None."""
    if len(b) < 5 or 5 < len(b) < 11:
        raise ValueError("ViewSize has 4 or 10 bytes")
    w, h = struct.unpack_from("<HH", b, 1)
    if len(b) == 5:
        return w, h, None
    sw, sh, scale = struct.unpack_from("<HHH", b, 5)
    if not (320 <= sw <= 16384 and 200 <= sh <= 16384):
        sw = sh = 0
    return w, h, (sw, sh, scale if 50 <= scale <= 500 else 0)


# (name, message) of ViewSize, §3.3.
VIEW_SIZES = [
    ("old", view_size(1600, 900)),
    ("retina", view_size(1600, 900, (3024, 1964, 200))),
    ("scale unknown", view_size(2560, 1440, (2560, 1440, 0))),
    ("screen unknown", view_size(1280, 720, (0, 0, 125))),
    ("out of limits", view_size(1280, 720, (319, 1080, 501))),
    ("at the limits", view_size(1280, 720, (320, 16384, 500))),
    ("bytes after it", view_size(1600, 900, (1920, 1080, 100)) + b"\x01\x02"),
]
VIEW_SIZES_BAD = [view_size(1600, 900, (1920, 1080, 100))[:n] for n in (1, 4, 6, 7, 10)]


def ident(d, **kw):
    w = {k: d[k] for k in ("id", "vendor", "model", "serial", "name")}
    w.update(kw)
    return w


MATCH_LIST = [BUILTIN, DELL_A, DELL_B, TWIN_1, TWIN_2, VIRTUAL, SIDECAR]
# (description, remembered identity, expected id or None) against MATCH_LIST.
MATCH_VECTORS = [
    ("same id and identity", ident(DELL_B), 6),
    ("new id, same serial", ident(DELL_A, id=99), 5),
    ("id reused by another display", ident(DELL_A, id=1), 5),
    ("serial gone: other unit of the model is not a match", ident(DELL_A, id=5, serial=0x31324C4C), None),
    ("built-in panel, new id", ident(BUILTIN, id=42), 1),
    ("built-in panel, renamed (other language)", ident(BUILTIN, id=42, name="Integriertes Retina-Display"), 1),
    ("twins without serial: same id wins", ident(TWIN_2), 8),
    ("twins without serial, new id: first in list order", ident(TWIN_2, id=77), 7),
    ("no EDID: matched by name", ident(VIRTUAL, id=31), 9),
    ("no EDID: second unknown display by name", ident(SIDECAR, id=32), 10),
    ("no EDID, name differs: none", ident(VIRTUAL, id=31, name="Other Virtual"), None),
    ("unknown vendor/model: none", ident(DELL_A, id=12, vendor=0x4C2D, model=1, serial=0), None),
    ("same id, different identity, no other match: none", ident(DELL_A, id=7, model=0x1111, serial=0), None),
]


def display_vectors_json():
    import json
    j = lambda v: json.dumps(v, ensure_ascii=True)
    rows = lambda items: ",\n".join("  " + j(x) for x in items)
    return ("{\n" + ' "comment": ' + j("Generated by tools/mock_host.py --display-vectors; checked by glide-selftest, "
                                          "cargo test and mock_host.py --selftest (docs/PROTOCOL.md §3.3, §3.5, §3.7, §3.8). "
                                          "match: remembered identity -> expected id (null = no match) in match_list.") + ",\n"
            ' "messages": [\n' + rows({"name": n, "hex": b.hex()} for n, b in display_vectors()) + "\n ],\n"
            ' "view_sizes": [\n' + rows({"name": n, "hex": b.hex(), "view": view_size_decode(b)[:2], "screen": view_size_decode(b)[2]} for n, b in VIEW_SIZES) + "\n ],\n"
            ' "view_sizes_malformed": ' + j([b.hex() for b in VIEW_SIZES_BAD]) + ",\n"
            ' "window_match": ' + j({k: b.hex() for k, b in WINDOW_MATCH.items()}) + ",\n"
            ' "match_list": [\n' + rows(MATCH_LIST) + "\n ],\n"
            ' "match": [\n' + rows({"what": w, "want": i, "expect": e} for w, i, e in MATCH_VECTORS) + "\n ]\n}\n")


def display_selftest(check):
    vec_path = os.path.join(HERE, "../docs/display-vectors.json")
    try:
        disk = open(vec_path).read()
    except OSError:
        disk = ""
    check(disk == display_vectors_json(), "docs/display-vectors.json is up to date (--display-vectors)")
    for name in ("physical", "virtual", "restore"):
        b = WINDOW_MATCH[name]
        check(match_window(*decode_match_window(b)) == b, f"match window {name} roundtrip")
        check(all(_raises(lambda n=n: decode_match_window(b[:n])) for n in range(len(b))), f"match window {name} truncation")
    for name, b in display_vectors():
        kind, f = display_decode(b)
        re = {"select": lambda: select_display(f["id"]),
              "changed": lambda: display_changed(f["id"], f["reason"], f["requested"]),
              "list": lambda: display_list(f["streamed"], f["selected"], f["displays"]),
              "state": lambda: host_state(f["screen"], f["access"]),
              "type": lambda: host_type(f["type"])}[kind]()
        check(re == b, f"{name} decode/encode roundtrip")
        check(all(_raises(lambda n=n: display_decode(b[:n])) for n in range(1, len(b))), f"{name} truncation rejected")
    for name, b in VIEW_SIZES:
        w, h, screen = view_size_decode(b)
        check(view_size_decode(view_size(w, h, screen)) == (w, h, screen), f"ViewSize {name} roundtrip")
    check(all(_raises(lambda b=b: view_size_decode(b)) for b in VIEW_SIZES_BAD), "ViewSize of another length rejected")
    bad = [(w, display_match(i, MATCH_LIST), e) for w, i, e in MATCH_VECTORS if display_match(i, MATCH_LIST) != e]
    for w, got, e in bad:
        print(f"    match {w!r}: got {got}, want {e}")
    check(not bad, f"{len(MATCH_VECTORS)} display identity matching vectors")


def collect_files(paths):
    """Paths (files or folders) -> [(abs, rel, size, mtime_ms)], skipping symlinks and special files."""
    out = []
    for top in paths:
        top = os.path.abspath(top)
        name = os.path.basename(top.rstrip("/"))
        if os.path.islink(top):
            log(f"files: skipping symlink {top}")
            continue
        if os.path.isdir(top):
            for root, dirs, files in os.walk(top, followlinks=False):
                dirs.sort()
                for f in sorted(files):
                    a = os.path.join(root, f)
                    if os.path.islink(a) or not os.path.isfile(a) or f == ".DS_Store":
                        continue
                    rel = name + "/" + os.path.relpath(a, top).replace(os.sep, "/")
                    st = os.stat(a)
                    out.append((a, rel, st.st_size, int(st.st_mtime * 1000)))
        elif os.path.isfile(top):
            st = os.stat(top)
            out.append((top, name, st.st_size, int(st.st_mtime * 1000)))
    return out


def file_selftest(check):
    import json
    vec_path = os.path.join(HERE, "../docs/file-transfer-vectors.json")
    try:
        disk = open(vec_path).read()
    except OSError:
        disk = ""
    check(disk == file_vectors_json(), "docs/file-transfer-vectors.json is up to date (--file-vectors)")
    for name, b in file_vectors():
        kind, f = file_decode(b)
        re = {
            "caps": lambda: file_caps(f["flags"], f["max_total"], f["max_files"]),
            "offer": lambda: file_offer(f["id"], f["files"]),
            "answer": lambda: file_answer(f["id"], f["status"], f["detail"]),
            "cancel": lambda: file_cancel(f["id"], f["status"], f["detail"]),
            "chunk": lambda: file_chunk(f["id"], f["index"], f["offset"], f["data"]),
            "end": lambda: file_end(f["id"], f["index"], f["sha"]),
            "ack": lambda: file_ack(f["id"], f["bytes"]),
            "done": lambda: file_done(f["id"], f["files"]),
            "pull": lambda: file_pull(),
            "pull_result": lambda: file_pull_result(f["status"], f["detail"]),
            "clip": lambda: file_clip(f["clip"], f["items"]),
            "clip_list": lambda: file_clip_list(f["clip"]),
            "clip_listing": lambda: file_clip_listing(f["clip"], f["status"], f["detail"], f["files"]),
            "clip_fetch": lambda: file_clip_fetch(f["id"], f["clip"], f["first"], f["offset"]),
            "resume": lambda: file_resume(f["id"], f["offer"], f["index"], f["offset"]),
            "resume_at": lambda: file_resume_at(f["id"], f["status"], f["detail"], f["index"], f["offset"]),
        }[kind]()
        check(re == b, f"{name} decode/encode roundtrip")
    bad = 0
    for i, want in PATH_VECTORS:
        try:
            got = sanitize_path(i)
        except PathError:
            got = None
        if got != want:
            bad += 1
            print(f"    path {i[:40]!r}: got {got!r}, want {want!r}")
    check(bad == 0, f"{len(PATH_VECTORS)} path sanitizer vectors")
    check(all(with_suffix(n, k, d) == o for n, k, d, o in SUFFIX_VECTORS), "collision suffix vectors")
    offer = file_vectors()[1][1]
    check(all(_raises(lambda n=n: file_decode(offer[:n])) for n in range(1, len(offer))), "FileOffer truncation rejected")
    listing = dict(file_vectors())["FileClipListing"]
    check(all(_raises(lambda n=n: file_decode(listing[:n])) for n in range(1, len(listing))),
          "FileClipListing truncation rejected")


# ---------------------------------------------------------------- security keys (§7)

CAP_SECURITY_KEYS = 1 << 17
SK_CAPS, SK_ENABLE, SK_OPEN, SK_DATA, SK_ACK, SK_CLOSE = 0x90, 0x91, 0x92, 0x93, 0x94, 0x95
SK_KIND_SSH_AGENT, SK_KIND_WEBAUTHN_PROXY, SK_KIND_CTAP = 1, 2, 3
SK_KINDS_DEFINED = (1 << SK_KIND_SSH_AGENT) | (1 << SK_KIND_WEBAUTHN_PROXY) | (1 << SK_KIND_CTAP)
SK_DATA_MAX = 16 << 10
SK_WINDOW = 256 << 10
SK_MAX_CHANNELS = 8
SK_TEXT_MAX = 255
SK_CLOSED, SK_NOT_ENABLED, SK_POLICY, SK_UNAVAILABLE, SK_DENIED, SK_TOO_MANY, SK_PROTOCOL, SK_IO, SK_RATE_LIMITED = range(9)


def _skstr(s):
    """A label/detail as senders write it: at most SK_TEXT_MAX bytes, cut at a character boundary."""
    b = s.encode()
    if len(b) > SK_TEXT_MAX:
        b = b[:SK_TEXT_MAX].decode("utf-8", "ignore").encode()
    return struct.pack("<H", len(b)) + b


def sk_caps(kinds):
    return bytes([SK_CAPS]) + struct.pack("<I", kinds)


def sk_enable(kinds):
    return bytes([SK_ENABLE]) + struct.pack("<I", kinds)


def sk_open(channel, kind, label=""):
    return bytes([SK_OPEN]) + struct.pack("<IB", channel, kind) + _skstr(label)


def sk_data(channel, data):
    return bytes([SK_DATA]) + struct.pack("<I", channel) + data


def sk_ack(channel, nbytes):
    return bytes([SK_ACK]) + struct.pack("<IQ", channel, nbytes)


def sk_close(channel, reason, detail=""):
    return bytes([SK_CLOSE]) + struct.pack("<IB", channel, reason) + _skstr(detail)


def sk_decode(m):
    """§7 message (type byte included) -> dict. Structural only (truncation raises ValueError/struct.error);
    bytes after the defined fields are ignored, SkData's payload is the rest of the message."""
    t, b = m[0], m[1:]

    def rstr(p):
        (n,) = struct.unpack_from("<H", b, p)
        if p + 2 + n > len(b):
            raise ValueError("truncated str")
        return b[p + 2:p + 2 + n].decode("utf-8", "replace")

    if t == SK_CAPS:
        return {"type": "caps", "kinds": struct.unpack_from("<I", b)[0]}
    if t == SK_ENABLE:
        return {"type": "enable", "kinds": struct.unpack_from("<I", b)[0]}
    if t == SK_OPEN:
        ch, kind = struct.unpack_from("<IB", b)
        return {"type": "open", "channel": ch, "kind": kind, "label": rstr(5)}
    if t == SK_DATA:
        (ch,) = struct.unpack_from("<I", b)
        return {"type": "data", "channel": ch, "data": b[4:].hex()}
    if t == SK_ACK:
        ch, n = struct.unpack_from("<IQ", b)
        return {"type": "ack", "channel": ch, "bytes": n}
    if t == SK_CLOSE:
        ch, reason = struct.unpack_from("<IB", b)
        return {"type": "close", "channel": ch, "reason": reason, "detail": rstr(5)}
    raise ValueError(f"not a security-key message: {m[:1].hex()}")


def sk_encode(f):
    """Inverse of sk_decode."""
    return {
        "caps": lambda: sk_caps(f["kinds"]),
        "enable": lambda: sk_enable(f["kinds"]),
        "open": lambda: sk_open(f["channel"], f["kind"], f["label"]),
        "data": lambda: sk_data(f["channel"], bytes.fromhex(f["data"])),
        "ack": lambda: sk_ack(f["channel"], f["bytes"]),
        "close": lambda: sk_close(f["channel"], f["reason"], f["detail"]),
    }[f["type"]]()


def sk_policy(setting, perms):
    """Kinds a side may offer (host: SkCaps) or enable (viewer: SkEnable) before it applies what it
    implements: its own switch (host.json securityKeys.enabled / viewer security_keys), and in a
    managed session the grant's `security_keys` (ENTERPRISE.md §6.3). perms None = LAN session.
    Default deny: a missing or malformed grant, view only, or any non-true value allows nothing."""
    if setting is not True:
        return 0
    if perms is None:
        return SK_KINDS_DEFINED
    if not isinstance(perms, dict) or perms.get("control") is not True:
        return 0
    g = perms.get("security_keys")
    if not isinstance(g, dict):
        return 0
    k = 0
    if g.get("agents") is True:
        k |= 1 << SK_KIND_SSH_AGENT
    if g.get("webauthn") is True:
        k |= 1 << SK_KIND_WEBAUTHN_PROXY
    if g.get("ctap") is True:
        k |= 1 << SK_KIND_CTAP
    return k


# An ssh-agent exchange: SSH_AGENTC_REQUEST_IDENTITIES (11) and SSH_AGENT_FAILURE (5), each a
# u32 big-endian length + body (the agent protocol, carried opaquely).
SK_AGENT_REQUEST = bytes.fromhex("000000010b")
SK_AGENT_FAILURE = bytes.fromhex("0000000105")


def sk_vectors():
    """The shared reference encodings (docs/sk-vectors.json "messages")."""
    return [
        ("SkCaps", sk_caps(1 << SK_KIND_SSH_AGENT)),
        ("SkCapsAllKinds", sk_caps(SK_KINDS_DEFINED)),
        ("SkEnable", sk_enable(1 << SK_KIND_SSH_AGENT)),
        ("SkEnableOff", sk_enable(0)),
        ("SkOpen", sk_open(1, SK_KIND_SSH_AGENT, "ssh")),
        ("SkOpenNoLabel", sk_open(0xFFFFFFFE, SK_KIND_CTAP)),
        ("SkDataRequest", sk_data(1, SK_AGENT_REQUEST)),
        ("SkDataAnswer", sk_data(1, SK_AGENT_FAILURE)),
        ("SkAck", sk_ack(1, len(SK_AGENT_REQUEST))),
        ("SkAckLarge", sk_ack(7, (1 << 32) + 5)),
        ("SkClose", sk_close(1, SK_CLOSED)),
        ("SkCloseRefused", sk_close(2, SK_UNAVAILABLE, "no agent")),
        ("SkCloseUtf8", sk_close(3, SK_DENIED, "décliné")),
    ]


SK_POLICY_VECTORS = [
    ("LAN, switch off", False, None, 0),
    ("LAN, switch on", True, None, SK_KINDS_DEFINED),
    ("managed, no security_keys", True, {"control": True, "clipboard": "both", "files": "both", "audio": True}, 0),
    ("managed, agents only", True, {"control": True, "security_keys": {"agents": True}}, 1 << SK_KIND_SSH_AGENT),
    ("managed, all four", True, {"control": True, "security_keys": {"webauthn": True, "ctap": True, "agents": True, "smartcard": True}},
     SK_KINDS_DEFINED),
    ("managed, smartcard has no kind yet", True, {"control": True, "security_keys": {"smartcard": True}}, 0),
    ("managed, switch off wins", False, {"control": True, "security_keys": {"agents": True}}, 0),
    ("managed, view only forces off", True, {"control": False, "security_keys": {"agents": True, "webauthn": True}}, 0),
    ("managed, control missing", True, {"security_keys": {"agents": True}}, 0),
    ("managed, not an object", True, {"control": True, "security_keys": True}, 0),
    ("managed, non-bool values", True, {"control": True, "security_keys": {"agents": "yes", "webauthn": 1, "ctap": None}}, 0),
    ("managed, unknown keys ignored", True, {"control": True, "security_keys": {"ctap": True, "gpg": True}}, 1 << SK_KIND_CTAP),
]


def sk_vectors_json():
    import json
    j = lambda v: json.dumps(v, ensure_ascii=True)
    rows = lambda items: ",\n".join("  " + j(x) for x in items)
    consts = {"cap_bit": 17, "kinds_defined": SK_KINDS_DEFINED, "data_max": SK_DATA_MAX, "window": SK_WINDOW,
              "max_channels": SK_MAX_CHANNELS, "text_max": SK_TEXT_MAX}
    return ("{\n" + ' "comment": ' + j("Generated by tools/mock_host.py --sk-vectors; checked by glide-selftest, cargo test "
                                          "and mock_host.py --selftest (docs/PROTOCOL.md §7). messages: hex and decoded fields "
                                          "(data as hex). policy: kinds a side may offer or enable for its switch and the session's "
                                          "permissions (null = LAN session).") + ",\n"
            ' "constants": ' + j(consts) + ",\n"
            ' "messages": [\n' + rows({"name": n, "hex": b.hex(), "msg": sk_decode(b)} for n, b in sk_vectors()) + "\n ],\n"
            ' "policy": [\n' + rows({"what": w, "setting": s, "permissions": p, "kinds": k} for w, s, p, k in SK_POLICY_VECTORS)
            + "\n ]\n}\n")


def sk_selftest(check):
    try:
        disk = open(os.path.join(HERE, "../docs/sk-vectors.json")).read()
    except OSError:
        disk = ""
    check(disk == sk_vectors_json(), "docs/sk-vectors.json is up to date (--sk-vectors)")
    for name, b in sk_vectors():
        check(sk_encode(sk_decode(b)) == b, f"{name} decode/encode roundtrip")
    check(all(_raises(lambda b=b, n=n: sk_decode(b[:n]))
              for _, b in sk_vectors() for n in range(1, len(b)) if not (b[0] == SK_DATA and n >= 5)),
          "security-key truncation rejected")
    check(sk_decode(sk_caps(2) + b"\x01\x02")["kinds"] == 2, "trailing bytes after the fields are ignored")
    cut = sk_decode(sk_close(1, SK_DENIED, "\u00e9" * 200))["detail"]
    check(cut == "\u00e9" * 127, "SkClose detail cut to 255 bytes at a character boundary")
    check(_raises(lambda: sk_decode(bytes([0x96, 0, 0, 0, 0]))), "0x96 is not a security-key message")
    bad = [w for w, s, p, k in SK_POLICY_VECTORS if sk_policy(s, p) != k]
    check(not bad, f"{len(SK_POLICY_VECTORS)} security-key policy vectors" + (f" (failed: {bad})" if bad else ""))


# ---------------------------------------------------------------- USB redirection (§8)
#
# Specified, not built (docs/USB_REDIRECTION.md): this is the reference for the codec, the two USB/IP
# stream checks and the host's descriptor checks, which the implementations must agree on. Glide's own
# fields are little-endian; the USB/IP bytes carried inside UsbData are USB/IP's own, big-endian (Linux
# Documentation/usb/usbip_protocol.rst), and USB descriptors are little-endian (USB 2.0 ch. 9).

CAP_USB = 1 << 18
USB_CAPS, USB_ATTACH, USB_DATA, USB_ACK, USB_DETACH = 0xA0, 0xA1, 0xA2, 0xA3, 0xA4
USB_DATA_MAX = 16 << 10
USB_WINDOW = 256 << 10
USB_MAX_DEVICES = 8
USB_TEXT_MAX = 255
USB_URB_MAX = 1 << 20
USB_MAX_PENDING = 64            # requests (submits + unlinks) pending per device, on the viewer's gate
USB_MAX_PENDING_BYTES = 4 << 20  # sum of the pending submits' transfer_buffer_length per device
USB_ATTACH_TIMEOUT = 10        # s: the viewer detaches (reason 3) a device the host hasn't answered
USB_HOLD_TIMEOUT = 10          # s: ... and (reason 6) one whose gate held a submit this long with no usbipd reply
USB_RECENT = 64                 # completed request numbers remembered, for an unlink that crossed its reply
# Descriptor caps (§8.5): the host refuses (reason 2) a device over any of them before reading further.
USB_MAX_CONFIGS = 8             # bNumConfigurations
USB_CONFIG_MAX = 4096           # wTotalLength of a configuration or other-speed configuration
USB_MAX_INTERFACES = 32         # interface descriptors (alternate settings included) in one configuration
USB_REPORT_MAX = 4096           # a HID report descriptor's length, declared or read
USB_UNCONFIRMED_BYTES = 16 << 20  # what inferred endpoint aborts may release per device before a RET_SUBMIT
USB_UNCONFIRMED = 1024            # ... in requests (§8.5 rule 7)
# USB/IP speed values (Linux enum usb_device_speed); UsbCaps.speeds bit n = speed n.
USB_SPEED_LOW, USB_SPEED_FULL, USB_SPEED_HIGH, USB_SPEED_SUPER = 1, 2, 3, 5
USB_SPEEDS_V1 = (1 << USB_SPEED_LOW) | (1 << USB_SPEED_FULL) | (1 << USB_SPEED_HIGH)
# Interface categories (§8.6); UsbCaps.categories and the grant use them.
USB_CATEGORIES = ("hid", "hid_input", "smart_card", "other")
USB_CAT = {name: 1 << i for i, name in enumerate(USB_CATEGORIES)}
USB_CAT_DEFAULT = USB_CAT["hid"] | USB_CAT["smart_card"]
(USB_DETACHED, USB_NOT_ENABLED, USB_NOT_ALLOWED, USB_UNAVAILABLE, USB_UNPLUGGED, USB_TOO_MANY, USB_PROTOCOL,
 USB_IO, USB_UNSUPPORTED, USB_BAD_USBIP) = range(10)
# USB/IP URB phase.
USBIP_CMD_SUBMIT, USBIP_CMD_UNLINK, USBIP_RET_SUBMIT, USBIP_RET_UNLINK = 1, 2, 3, 4
USBIP_HEADER = 48
USBIP_NOT_ISO = (0, 0xFFFFFFFF)   # non-isochronous: 0xffffffff per the spec, 0 as Linux often sends
USBIP_ECONNRESET = -104


def _usbstr(s):
    b = s.encode()
    if len(b) > USB_TEXT_MAX:
        b = b[:USB_TEXT_MAX].decode("utf-8", "ignore").encode()
    return struct.pack("<H", len(b)) + b


def usb_caps(speeds, max_devices, categories=USB_CAT_DEFAULT):
    return bytes([USB_CAPS]) + struct.pack("<IBI", speeds, max_devices, categories)


def usb_attach(device, devid, speed, vendor, product, bcd_device, cls, subclass, protocol, configuration,
               num_configurations, num_interfaces, name=""):
    return (bytes([USB_ATTACH]) + struct.pack("<IIBHHHBBBBBB", device, devid, speed, vendor, product, bcd_device, cls,
                                              subclass, protocol, configuration, num_configurations, num_interfaces)
            + _usbstr(name))


def usb_data(device, data):
    return bytes([USB_DATA]) + struct.pack("<I", device) + data


def usb_ack(device, nbytes):
    return bytes([USB_ACK]) + struct.pack("<IQ", device, nbytes)


def usb_detach(device, reason, detail=""):
    return bytes([USB_DETACH]) + struct.pack("<IB", device, reason) + _usbstr(detail)


USB_ATTACH_FIELDS = ("device", "devid", "speed", "vendor", "product", "bcd_device", "class", "subclass", "protocol",
                     "configuration", "num_configurations", "num_interfaces")


def usb_decode(m):
    """§8 message (type byte included) -> dict. Structural only (truncation raises ValueError/struct.error);
    bytes after the defined fields are ignored, UsbData's payload is the rest of the message."""
    t, b = m[0], m[1:]

    def rstr(p):
        (n,) = struct.unpack_from("<H", b, p)
        if p + 2 + n > len(b):
            raise ValueError("truncated str")
        return b[p + 2:p + 2 + n].decode("utf-8", "replace")

    if t == USB_CAPS:
        speeds, maxd, cats = struct.unpack_from("<IBI", b)
        return {"type": "caps", "speeds": speeds, "max_devices": maxd, "categories": cats}
    if t == USB_ATTACH:
        d = dict(zip(USB_ATTACH_FIELDS, struct.unpack_from("<IIBHHHBBBBBB", b)))
        return {"type": "attach", **d, "name": rstr(struct.calcsize("<IIBHHHBBBBBB"))}
    if t == USB_DATA:
        (dev,) = struct.unpack_from("<I", b)
        return {"type": "data", "device": dev, "data": b[4:].hex()}
    if t == USB_ACK:
        dev, n = struct.unpack_from("<IQ", b)
        return {"type": "ack", "device": dev, "bytes": n}
    if t == USB_DETACH:
        dev, reason = struct.unpack_from("<IB", b)
        return {"type": "detach", "device": dev, "reason": reason, "detail": rstr(5)}
    raise ValueError(f"not a USB message: {m[:1].hex()}")


def usb_encode(f):
    """Inverse of usb_decode."""
    return {
        "caps": lambda: usb_caps(f["speeds"], f["max_devices"], f["categories"]),
        "attach": lambda: usb_attach(*(f[k] for k in USB_ATTACH_FIELDS), f["name"]),
        "data": lambda: usb_data(f["device"], bytes.fromhex(f["data"])),
        "ack": lambda: usb_ack(f["device"], f["bytes"]),
        "detach": lambda: usb_detach(f["device"], f["reason"], f["detail"]),
    }[f["type"]]()


def usb_caps_effect(old, new, attached):
    """What a repeated UsbCaps does (§8.1 step 3). old/new: (speeds, max_devices, categories); attached: list of
    (device id, speed, category mask) in attach order. -> {device id: detach reason} for the devices the host
    detaches. Either field 0 withdraws everything (reason 1); a device whose speed left `speeds` goes with
    reason 1, one with a category no longer offered with reason 2, and past a smaller `max_devices` the most
    recently attached go with reason 5."""
    speeds, maxd, cats = new
    if speeds == 0 or maxd == 0:
        return {d: USB_NOT_ENABLED for d, _, _ in attached}
    out, kept = {}, []
    for d, speed, mask in attached:
        if not speeds >> speed & 1:
            out[d] = USB_NOT_ENABLED
        elif mask & ~cats:
            out[d] = USB_NOT_ALLOWED
        else:
            kept.append(d)
    for d in kept[min(maxd, USB_MAX_DEVICES):]:
        out[d] = USB_TOO_MANY
    return out


# USB/IP URB-phase builders (big-endian, 48-byte headers).
def usbip_submit(seqnum, devid, direction, ep, length, setup=b"\0" * 8, data=b"", flags=0, npackets=0xFFFFFFFF,
                 interval=0, start=0):
    return struct.pack(">IIIIIIIIII", USBIP_CMD_SUBMIT, seqnum, devid, direction, ep, flags, length, start, npackets,
                       interval) + setup + data


def usbip_unlink(seqnum, devid, unlink_seqnum, direction=0, ep=0):
    return struct.pack(">IIIIII", USBIP_CMD_UNLINK, seqnum, devid, direction, ep, unlink_seqnum) + b"\0" * 24


def usbip_ret_submit(seqnum, status, actual, data=b"", npackets=0xFFFFFFFF, start=0):
    return struct.pack(">IIIIIiIIIi", USBIP_RET_SUBMIT, seqnum, 0, 0, 0, status, actual, start, npackets, 0) + b"\0" * 8 + data


def usbip_ret_unlink(seqnum, status):
    return struct.pack(">IIIIIi", USBIP_RET_UNLINK, seqnum, 0, 0, 0, status) + b"\0" * 24


class UsbPending:
    """One device's pending requests, as a side that tracks them sees them: submits {seqnum: (dir, length)},
    unlinks {seqnum: target seqnum}, and the last USB_RECENT completed submits.

    Cancelled submits (§8.5 rule 7) still count against both limits: an unlink reply ends a submit for the
    stream, but usbipd-win can't cancel one transfer, so it keeps the buffer until the endpoint is aborted
    (its AttachedEndpoint.HandleUnlinkAsync: once it has had an unlink for every submit pending there) or the
    transfer completes. cancelled {seqnum: (endpoint, length, order)}. A submit's endpoint is its ep with
    0x80 for IN (usbipd's RawEndpoint); `order` is the order the submits went through.

    An abort is inferred, not seen: usbipd can lose a race (its reader queues the unlink, its writer answers
    -ECONNRESET before the reader looks the target up, and the unlink then never counts toward an abort). So
    what inferred aborts released stays in `unconfirmed` [(endpoint, length, order)] until a later RET_SUBMIT
    on that endpoint proves it gone, and past USB_UNCONFIRMED_BYTES or USB_UNCONFIRMED no abort is inferred."""

    def __init__(self, submits=None, unlinks=None, recent=()):
        self.submits = dict(submits or {})
        self.unlinks = dict(unlinks or {})
        self.recent = collections.deque(recent, maxlen=USB_RECENT)
        self.cancelled = {}
        self.where = {}        # pending submit -> (endpoint, order); absent for a known state given whole
        self.unlinked = set()  # pending submits an unlink has named
        self.aborts = {}       # unlink seqnum -> what its endpoint holds, if that unlink aborts the endpoint
        self.aborted = set()   # pending submits whose endpoint was aborted (their buffers are free)
        self.unconfirmed = []  # what inferred aborts released: (endpoint, length, order), until a RET_SUBMIT
        self.order = 0

    def submit(self, seq, d, length, endpoint):
        self.submits[seq] = (d, length)
        self.where[seq] = (endpoint, self.order)
        self.order += 1

    def unlink(self, seq, target):
        """An unlink goes to usbipd. If it names a pending submit and every submit its endpoint holds (pending or
        cancelled) has now been named by an unlink, usbipd aborts the endpoint, provided the unlink wins (its
        reply is -ECONNRESET: usbipd still had the submit pending when it read the unlink)."""
        self.unlinks[seq] = target
        if target not in self.submits:
            return
        self.unlinked.add(target)
        e = self.where.get(target, (None, 0))[0]
        if e is not None and e & 0x7F == 0:
            return  # endpoint 0: whether aborting 0x00 or 0x80 frees the control pipe's transfers isn't known
        held = {s for s in self.submits if self.where.get(s, (None, 0))[0] == e} | \
            {s for s, (ce, _, _) in self.cancelled.items() if ce == e}
        if held <= self.unlinked | set(self.cancelled):
            self.aborts[seq] = held

    def unlink_reply(self, seq, status):
        target = self.unlinks.pop(seq)
        held = self.aborts.pop(seq, None)
        freed = self._held(held) if held is not None and status == USBIP_ECONNRESET else []
        if freed and len(self.unconfirmed) + len(freed) <= USB_UNCONFIRMED and \
                sum(u[1] for u in self.unconfirmed + freed) <= USB_UNCONFIRMED_BYTES:
            self.unconfirmed += freed
            for s in held:
                self.cancelled.pop(s, None)
                if s in self.submits:
                    self.aborted.add(s)
        if target in self.submits:
            d, length = self.submits[target]
            e, order = self.where.get(target, (None, 0))
            if target not in self.aborted:
                self.cancelled[target] = (e, length, order)
            self.retire(target)

    def _held(self, held):
        """What of `held` the gate still counts, as (endpoint, length, order): an inferred abort releases it."""
        out = []
        for s in held:
            if s in self.cancelled:
                out.append(self.cancelled[s])
            elif s in self.submits and s in self.where:
                out.append((self.where[s][0], self.submits[s][1], self.where[s][1]))
        return out

    def submit_reply(self, seq):
        """A RET_SUBMIT: transfers complete in order on an endpoint, so every cancelled submit before it there is
        done too, and so is what an inferred abort there released before it."""
        e, order = self.where.get(seq, (None, 0))
        for s, (ce, _, co) in list(self.cancelled.items()):
            if ce == e and co < order:
                del self.cancelled[s]
        self.unconfirmed = [u for u in self.unconfirmed if not (u[0] == e and u[2] < order)]
        self.retire(seq)

    def retire(self, seq):
        if self.submits.pop(seq, None) is not None:
            self.recent.append(seq)
        self.where.pop(seq, None)
        self.unlinked.discard(seq)
        self.aborted.discard(seq)

    def requests(self):
        return len(self.submits) + len(self.unlinks) + len(self.cancelled)

    def bytes(self):
        return sum(n for _, n in self.submits.values()) + sum(n for _, n, _ in self.cancelled.values())


class UsbReplyParser:
    """The replies of one device's stream (§8.5): the host checks them, and the viewer's gate reads usbipd's
    with the same rules to know which requests are done. A failed check is reason 9 on the host (the viewer
    turns it into 7: its own usbipd misbehaved). An unlink reply ends the request it named if that is still
    pending, whatever its status (Linux's vhci does; its stub may answer status 0 and send no RET_SUBMIT)."""

    def __init__(self, pending):
        self.p, self.buf, self.at, self.body = pending, b"", 0, 0
        self.replies, self.close = [], None

    def feed(self, b):
        self.buf += b
        while self.close is None:
            if self.body:
                n = min(self.body, len(self.buf))
                self.buf, self.at, self.body = self.buf[n:], self.at + n, self.body - n
                if self.body:
                    return
                continue
            if len(self.buf) < USBIP_HEADER:
                return
            h = self.buf[:USBIP_HEADER]
            cmd, seq = struct.unpack_from(">II", h)
            (status,) = struct.unpack_from(">i", h, 20)
            if cmd == USBIP_RET_UNLINK:
                if seq not in self.p.unlinks:
                    self.close = {"close": USB_BAD_USBIP, "at": self.at}
                    return
                self.p.unlink_reply(seq, status)
                self.replies.append({"ret": "unlink", "seqnum": seq, "status": status})
                self.buf, self.at = self.buf[USBIP_HEADER:], self.at + USBIP_HEADER
                continue
            if cmd != USBIP_RET_SUBMIT or seq not in self.p.submits:
                self.close = {"close": USB_BAD_USBIP, "at": self.at}
                return
            direction, length = self.p.submits[seq]
            actual, _start, npackets = struct.unpack_from(">III", h, 24)
            if npackets not in USBIP_NOT_ISO or actual > length:
                self.close = {"close": USB_BAD_USBIP, "at": self.at}
                return
            self.p.submit_reply(seq)
            self.replies.append({"ret": "submit", "seqnum": seq, "status": status, "actual": actual})
            self.buf, self.at = self.buf[USBIP_HEADER:], self.at + USBIP_HEADER
            self.body = actual if direction == "in" else 0

    def result(self):
        if self.close:
            return self.close
        return {"replies": self.replies, "consumed": self.at, "held": len(self.buf)}


def usb_replies(stream, submits, unlinks, recent=()):
    """The host's check of the viewer's reply stream, from a known pending state. -> {"replies", "consumed",
    "held"} (IN data that has arrived after a checked header is consumed into the request's own buffer; only an
    incomplete header is held) or {"close": reason, "at": offset}."""
    r = UsbReplyParser(UsbPending(submits, unlinks, recent))
    r.feed(stream)
    return r.result()


class UsbGate:
    """The viewer's check of the host's command stream (§8.5), before any byte reaches usbipd. It also reads the
    replies it relays from usbipd, to know what is pending: at USB_MAX_PENDING requests or USB_MAX_PENDING_BYTES
    of submit buffers it holds the next submit's header back (the window then pushes back on the host) instead
    of detaching. The host is meant to stay within the limits itself; whatever it sent after a held header waits
    too, unlinks included, and the viewer detaches (reason 6) after USB_HOLD_TIMEOUT with no reply from usbipd
    (a timer, not part of this pure check). feed_commands / feed_replies; result() -> {"commands", "forward", "held", "blocked"} or
    {"close": reason, "at": offset in the command stream}."""

    def __init__(self, devid):
        self.devid, self.p = devid, UsbPending()
        self.replies = UsbReplyParser(self.p)
        self.buf, self.at, self.body = b"", 0, 0
        self.commands, self.close, self.blocked = [], None, False

    def feed_replies(self, b):
        self.replies.feed(b)
        if self.replies.close and not self.close:
            self.close = {"close": USB_IO, "at": self.at}  # usbipd's own stream didn't parse
        self._run()

    def feed_commands(self, b):
        self.buf += b
        self._run()

    def _fail(self, reason):
        self.close = {"close": reason, "at": self.at}

    def _run(self):
        self.blocked = False
        while self.close is None:
            if self.body:
                n = min(self.body, len(self.buf))
                self.buf, self.at, self.body = self.buf[n:], self.at + n, self.body - n
                if self.body:
                    return
                continue
            if len(self.buf) < USBIP_HEADER:
                return
            cmd, seq, dev, direction, ep = struct.unpack_from(">IIIII", self.buf)
            if cmd not in (USBIP_CMD_SUBMIT, USBIP_CMD_UNLINK) or dev != self.devid:
                return self._fail(USB_BAD_USBIP)
            if seq in self.p.submits or seq in self.p.unlinks or seq in self.p.recent or seq in self.p.cancelled:
                return self._fail(USB_BAD_USBIP)          # a request number already in use
            if cmd == USBIP_CMD_UNLINK:
                (target,) = struct.unpack_from(">I", self.buf, 20)
                if target not in self.p.submits and target not in self.p.recent:
                    return self._fail(USB_BAD_USBIP)      # never submitted
                if target in self.p.unlinks.values():
                    return self._fail(USB_BAD_USBIP)      # already being unlinked
                self.p.unlink(seq, target)
                self.commands.append({"cmd": "unlink", "seqnum": seq, "unlink_seqnum": target})
                self.buf, self.at = self.buf[USBIP_HEADER:], self.at + USBIP_HEADER
                continue
            if direction not in (0, 1) or ep > 15:
                return self._fail(USB_BAD_USBIP)
            flags, length, _start, npackets, _interval = struct.unpack_from(">IIIII", self.buf, 20)
            if npackets not in USBIP_NOT_ISO:
                return self._fail(USB_UNSUPPORTED)
            if length > USB_URB_MAX:
                return self._fail(USB_BAD_USBIP)
            if self.p.requests() >= USB_MAX_PENDING or \
                    self.p.bytes() + length > USB_MAX_PENDING_BYTES:
                self.blocked = True
                return
            d = "out" if direction == 0 else "in"
            self.p.submit(seq, d, length, ep | (0x80 if direction == 1 else 0))
            self.commands.append({"cmd": "submit", "seqnum": seq, "dir": d, "ep": ep, "length": length,
                                  "setup": self.buf[40:48].hex()})
            self.buf, self.at = self.buf[USBIP_HEADER:], self.at + USBIP_HEADER
            self.body = length if direction == 0 else 0

    def result(self):
        if self.close:
            return self.close
        return {"commands": len(self.commands), "forward": self.at, "held": len(self.buf), "blocked": self.blocked}


def usb_gate(events, devid):
    """Run the gate over events [("c", host command bytes) | ("r", usbipd reply bytes)]."""
    g = UsbGate(devid)
    for kind, b in events:
        (g.feed_commands if kind == "c" else g.feed_replies)(b)
    return g.result()


# ---- descriptors (§8.5, the host's descriptor checks)

USB_NEVER_CLASSES = (0x01, 0x09, 0x0E, 0x10)   # audio, hub, video, audio/video: not carried in v1
def usb_hid_page(page):
    """The only usage pages a "hid" report descriptor may use: FIDO Alliance and vendor-defined."""
    return page == 0xF1D0 or 0xFF00 <= page <= 0xFFFF


def usb_hid_report_category(rd):
    """A HID report descriptor -> "hid" or "hid_input". Raises ValueError if it doesn't parse (truncated item,
    reserved item type, unbalanced Pop): the host refuses such an interface. An allowlist (§8.6): "hid" only if
    every Usage Page item names a FIDO or vendor-defined page (usb_hid_page; a value above 0xFFFF doesn't),
    every 4-byte usage's own page is one (and, when that page is 0, the page in effect too), and every short
    usage (Usage, Usage Minimum, Usage Maximum) has one in effect where it is declared and at the next Main
    item. A usage before any Usage Page is on page 0: "hid_input"."""
    i, page, stack, inp, pending = 0, 0, [], False, False
    while i < len(rd):
        p = rd[i]
        if p == 0xFE:                                   # long item: bDataSize, bLongItemTag, data
            if i + 3 > len(rd) or i + 3 + rd[i + 1] > len(rd):
                raise ValueError("truncated long item")
            i += 3 + rd[i + 1]
            continue
        size = (0, 1, 2, 4)[p & 3]
        typ, tag = (p >> 2) & 3, p >> 4
        if typ == 3 or i + 1 + size > len(rd):
            raise ValueError("reserved or truncated item")
        data = int.from_bytes(rd[i + 1:i + 1 + size], "little")
        i += 1 + size
        if typ == 0 and tag in (0x8, 0x9, 0xA, 0xB, 0xC):  # Main: Input, Output, Collection, Feature, End Collection
            inp |= pending and not usb_hid_page(page)
            pending = False
        elif typ == 1 and tag == 0:                     # Usage Page
            page = data
            inp |= not usb_hid_page(page)
        elif typ == 1 and tag == 0xA:                   # Push
            stack.append(page)
        elif typ == 1 and tag == 0xB:                   # Pop
            if not stack:
                raise ValueError("Pop without Push")
            page = stack.pop()
        elif typ == 2 and tag in (0, 1, 2):             # Usage, Usage Minimum, Usage Maximum
            if size == 4:
                own = data >> 16
                inp |= not usb_hid_page(own) or (own == 0 and not usb_hid_page(page))
            else:
                inp |= not usb_hid_page(page)
                pending = True
    return "hid_input" if inp else "hid"


def usb_config_walk(cfg):
    """A full configuration (or other-speed configuration) descriptor -> every interface descriptor, alternate
    settings included, as dicts (num, alt, cls, sub, proto, report: the wDescriptorLength of the report
    descriptor a HID interface's HID descriptor names, or None; iso: an endpoint descriptor after it has bmAttributes
    transfer type 1, refused since the Mac's controller doesn't carry them). Raises ValueError if it is malformed: shorter
    or longer than its wTotalLength, a descriptor with bLength < 2 or running past wTotalLength, an interface
    descriptor shorter than 9 bytes; or over the caps: wTotalLength over USB_CONFIG_MAX, more than
    USB_MAX_INTERFACES interface descriptors."""
    if len(cfg) < 9 or cfg[0] < 9 or cfg[1] not in (2, 7):
        raise ValueError("not a configuration descriptor")
    (total,) = struct.unpack_from("<H", cfg, 2)
    if total > USB_CONFIG_MAX:
        raise ValueError(f"wTotalLength over {USB_CONFIG_MAX}")
    if total < 9 or total != len(cfg):
        raise ValueError("wTotalLength")
    out, p = [], 0
    while p < total:
        if total - p < 2 or cfg[p] < 2 or p + cfg[p] > total:
            raise ValueError("descriptor length")
        n = cfg[p]
        if cfg[p + 1] == 4:
            if n < 9:
                raise ValueError("short interface descriptor")
            if len(out) == USB_MAX_INTERFACES:
                raise ValueError(f"more than {USB_MAX_INTERFACES} interfaces")
            out.append({"num": cfg[p + 2], "alt": cfg[p + 3], "cls": cfg[p + 5], "sub": cfg[p + 6], "proto": cfg[p + 7],
                        "report": None, "iso": False})
        elif cfg[p + 1] == 0x21 and n >= 9 and out and out[-1]["cls"] == 0x03 and out[-1]["report"] is None:
            k = p + 6                                   # bNumDescriptors, then (bDescriptorType, wDescriptorLength) pairs
            while k + 3 <= p + n:
                if cfg[k] == 0x22:
                    out[-1]["report"] = cfg[k + 1] | cfg[k + 2] << 8
                    break
                k += 3
        elif cfg[p + 1] == 5 and n >= 7 and out and cfg[p + 3] & 3 == 1:
            out[-1]["iso"] = True
        p += n
    return out


def usb_config_interfaces(cfg):
    """usb_config_walk as (number, alt, class, subclass, protocol, isochronous) tuples."""
    return [(i["num"], i["alt"], i["cls"], i["sub"], i["proto"], i["iso"]) for i in usb_config_walk(cfg)]


def usb_hid_interfaces(configs):
    """Every HID interface of configs (all alternate settings), by interface number -> the report descriptor
    length its HID descriptor declares (None if none). Raises ValueError when one number declares two different
    lengths (a report descriptor is read by interface number, so both can't be checked) or one over
    USB_REPORT_MAX. Configurations that don't parse are skipped (the device check refuses them)."""
    out = {}
    for cfg in configs:
        try:
            ifaces = usb_config_walk(cfg)
        except ValueError:
            continue
        for i in ifaces:
            if i["cls"] != 0x03:
                continue
            n, length = i["num"], i["report"]
            if n in out and out[n] != length:
                raise ValueError(f"interface {n} declares two report descriptors")
            if length is not None and length > USB_REPORT_MAX:
                raise ValueError(f"interface {n} declares a report descriptor over {USB_REPORT_MAX} bytes")
            out[n] = length
    return out


def usb_interface_category(cls, sub, proto, report=None):
    """-> a category name, or None for a class v1 never carries. A HID interface is hid_input if it is a boot
    keyboard or mouse, or if its report descriptor (once read) isn't on FIDO and vendor pages only."""
    if cls in USB_NEVER_CLASSES:
        return None
    if cls == 0x03:
        if sub == 1 and proto in (1, 2):
            return "hid_input"
        return usb_hid_report_category(report) if report is not None else "hid"
    return "smart_card" if cls == 0x0B else "other"


def usb_check_device(vidpid, dev, configs, reports, allow):
    """The host's check of a device's descriptors against its UsbAttach (vendor, product) and the categories it
    allows. dev: device descriptor; configs: every configuration and other-speed configuration read; reports:
    {interface number: HID report descriptor} read so far. -> {"ok": [categories]} or {"refuse": reason, "why"}."""
    if len(dev) < 18 or dev[0] != 18 or dev[1] != 1:
        return {"refuse": USB_NOT_ALLOWED, "why": "malformed device descriptor"}
    if struct.unpack_from("<HH", dev, 8) != tuple(vidpid):
        return {"refuse": USB_NOT_ALLOWED, "why": "vendor or product differs from UsbAttach"}
    if dev[4] == 0x09:
        return {"refuse": USB_UNSUPPORTED, "why": "hub"}
    if dev[17] == 0:
        return {"refuse": USB_NOT_ALLOWED, "why": "no configuration"}
    if dev[17] > USB_MAX_CONFIGS:
        return {"refuse": USB_NOT_ALLOWED, "why": f"more than {USB_MAX_CONFIGS} configurations"}
    cats = set()
    # bDeviceClass: 0 (per interface) and 0xEF (miscellaneous, interface associations) defer to the
    # interfaces; any other class must itself be a category the host allows.
    if dev[4] not in (0x00, 0xEF):
        c = usb_interface_category(dev[4], 0, 0)
        if c is None:
            return {"refuse": USB_UNSUPPORTED, "why": f"device class {dev[4]:#04x}"}
        if c not in allow:
            return {"refuse": USB_NOT_ALLOWED, "why": f"device class {dev[4]:#04x}: {c} not allowed"}
        cats.add(c)
    for n, rd in sorted(reports.items()):
        if len(rd) > USB_REPORT_MAX:
            return {"refuse": USB_NOT_ALLOWED, "why": f"report descriptor of interface {n} over {USB_REPORT_MAX} bytes"}
    classified = {}                                     # each report descriptor once, by interface number
    for cfg in configs:
        try:
            ifaces = usb_config_interfaces(cfg)
        except ValueError as e:
            return {"refuse": USB_NOT_ALLOWED, "why": f"malformed configuration: {e}"}
        if not ifaces:
            return {"refuse": USB_NOT_ALLOWED, "why": "a configuration with no interface"}
        for num, _alt, cls, sub, proto, iso in ifaces:
            try:
                if cls == 0x03 and not (sub == 1 and proto in (1, 2)) and num in reports:
                    if num not in classified:
                        classified[num] = usb_hid_report_category(reports[num])
                    c = classified[num]
                else:
                    c = usb_interface_category(cls, sub, proto)
            except ValueError as e:
                return {"refuse": USB_NOT_ALLOWED, "why": f"malformed report descriptor: {e}"}
            if c is None:
                return {"refuse": USB_UNSUPPORTED, "why": f"class {cls:#04x}"}
            if iso:
                return {"refuse": USB_UNSUPPORTED, "why": "isochronous endpoint"}
            if c not in allow:
                return {"refuse": USB_NOT_ALLOWED, "why": f"{c} not allowed"}
            cats.add(c)
    return {"ok": sorted(cats, key=USB_CATEGORIES.index)}


class UsbDescriptorStore:
    """Every read of a descriptor while the device is attached must agree with the earlier reads of the same one
    (key: "device", "config:N", "other:N", "report:N") on their common length; the first read of full length is
    kept, and nothing longer is accepted after it. A read that disagrees is reason 2."""

    def __init__(self):
        self.kept = {}

    def read(self, key, data, full):
        old, old_full = self.kept.get(key, (b"", False))
        m = min(len(old), len(data))
        if data[:m] != old[:m] or (old_full and len(data) > len(old)):
            return USB_NOT_ALLOWED
        if len(data) > len(old) or (full and not old_full):
            self.kept[key] = (data, full)
        return None


def usb_descriptor_key(setup):
    """The descriptor a control setup packet reads, if it is a GET_DESCRIPTOR the host checks: "device",
    "config:N", "other:N" or "report:N" (N: the interface)."""
    if len(setup) != 8 or not setup[0] & 0x80 or setup[0] & 0x60 or setup[1] != 6:
        return None
    return {1: "device", 2: f"config:{setup[2]}", 7: f"other:{setup[2]}", 0x22: f"report:{setup[4]}"}.get(setup[3])


class UsbDescriptorReads:
    """The host's check of each GET_DESCRIPTOR reply while a device is attached (§8.5), before the controller sees
    it, with the descriptors kept (UsbDescriptorStore). read() -> (None or (reason, why), whether the read was
    full). A read that isn't a checked GET_DESCRIPTOR, or is empty, is (None, False)."""

    def __init__(self):
        self.store = UsbDescriptorStore()

    def full(self, key):
        data, full = self.store.kept.get(key, (b"", False))
        return data if full else None

    def full_configs(self):
        keys = sorted((0 if k.startswith("config:") else 256) + int(k.split(":")[1])
                      for k, (_, f) in self.store.kept.items() if f and k.startswith(("config:", "other:")))
        return [self.full(("config:" if n < 256 else "other:") + str(n % 256)) for n in keys]

    def full_reports(self):
        return {int(k.split(":")[1]): d for k, (d, f) in self.store.kept.items() if f and k.startswith("report:")}

    def read(self, setup, data):
        key = usb_descriptor_key(setup)
        if key is None or not data:
            return None, False
        (wlength,) = struct.unpack_from("<H", setup, 6)
        if key == "device":
            full = len(data) >= 18
        elif key.startswith(("config:", "other:")):
            full = False
            if len(data) >= 4:
                (total,) = struct.unpack_from("<H", data, 2)
                if total > USB_CONFIG_MAX:
                    return (USB_NOT_ALLOWED, f"{key}: wTotalLength over {USB_CONFIG_MAX}"), False
                if len(data) > total:
                    return (USB_NOT_ALLOWED, f"{key} longer than its wTotalLength"), False
                full = len(data) == total
        else:
            n = int(key.split(":")[1])
            try:
                hids = usb_hid_interfaces(self.full_configs())
            except ValueError as e:
                return (USB_NOT_ALLOWED, str(e)), False
            if n not in hids:
                return (USB_NOT_ALLOWED, f"{key}: not a HID interface in any configuration"), False
            if len(data) > USB_REPORT_MAX:
                return (USB_NOT_ALLOWED, f"{key}: over {USB_REPORT_MAX} bytes"), False
            full = len(data) < wlength or hids[n] == len(data)
            if not full and self.full(key) is None:
                return (USB_NOT_ALLOWED, f"{key}: partial read before a full one"), False
        if self.store.read(key, bytes(data), full) is not None:
            return (USB_NOT_ALLOWED, f"{key} differs from an earlier read"), False
        return None, full


# The kernel's own example (Documentation/usb/usbip_protocol.rst, "EXAMPLE"): an interrupt IN and an
# interrupt OUT on endpoint 1 of devid 0x0001000f, the OUT carrying a CTAPHID INIT (channel ffffffff,
# command 0x86, 8-byte nonce) to a FIDO key, and the server's replies. Like Linux, the example sets
# start_frame 0xffffffff and number_of_packets 0 on non-isochronous transfers.
USB_EX_DEVID = 0x0001000F
USB_EX_NONCE = bytes.fromhex("a784ce5ae2123763")
USB_EX_INIT = (bytes.fromhex("ffffffff860008") + USB_EX_NONCE).ljust(64, b"\0")
USB_EX_INIT_REPLY = (bytes.fromhex("ffffffff860011") + USB_EX_NONCE + bytes.fromhex("612891b10201000004")).ljust(64, b"\0")
USB_EX_CMD_IN = usbip_submit(0xD05, USB_EX_DEVID, 1, 1, 64, flags=0x200, interval=4, start=0xFFFFFFFF, npackets=0)
USB_EX_CMD_OUT = usbip_submit(0xD06, USB_EX_DEVID, 0, 1, 64, interval=4, start=0xFFFFFFFF, npackets=0, data=USB_EX_INIT)
USB_EX_RET_OUT = usbip_ret_submit(0xD06, 0, 64, start=0xFFFFFFFF, npackets=0)
USB_EX_RET_IN = usbip_ret_submit(0xD05, 0, 64, start=0xFFFFFFFF, npackets=0, data=USB_EX_INIT_REPLY)
# The same four, as printed in the kernel document (header words, then the 64-byte report).
USB_EX_KERNEL = {
    "CmdIntrIN": "00000001 00000d05 0001000f 00000001 00000001 00000200 00000040 ffffffff 00000000 00000004 00000000 00000000",
    "CmdIntrOUT": "00000001 00000d06 0001000f 00000000 00000001 00000000 00000040 ffffffff 00000000 00000004 00000000 00000000"
                  " ffffffff860008a784ce5ae2123763" + "00" * 49,
    "RetIntrOut": "00000003 00000d06 00000000 00000000 00000000 00000000 00000040 ffffffff 00000000 00000000 00000000 00000000",
    "RetIntrIn": "00000003 00000d05 00000000 00000000 00000000 00000000 00000040 ffffffff 00000000 00000000 00000000 00000000"
                 " ffffffff860011a784ce5ae2123763612891b1020100000400" + "00" * 39,
}
# GET_DESCRIPTOR(DEVICE), 18 bytes, on endpoint 0, and a device descriptor in the shape a YubiKey 5
# (1050:0407) returns (USB 2.0, 64-byte endpoint 0, one configuration; bcdDevice illustrative).
USB_GET_DEV_DESC = bytes.fromhex("8006000100001200")
USB_YK_DEV_DESC = bytes.fromhex("120100020000004050100704260501020001")

# Descriptors for the check vectors (illustrative values, in the shape of a YubiKey 5's).
USB_RD_FIDO = bytes.fromhex("06d0f10901a1010920150026ff007508954081020921150026ff00750895409102c0")  # CTAP 2.2 §11.2.8.1
USB_RD_KEYBOARD = bytes.fromhex("05010906a101050719e029e71500250175019508810295017508810195057501050819012905"
                                "910295017503910195067508150025650507190029658100c0")         # HID 1.11 appendix B.1
USB_RD_MOUSE = bytes.fromhex("05010902a1010901a100050919012903150025019503750181029501750581010501093009311581257f750895028106c0c0")
USB_RD_CONSUMER = bytes.fromhex("050c0901a10109e909ea15002501750195028102c0")
USB_RD_VENDOR = bytes.fromhex("0600ff0901a101150026ff0075089540b102c0")


def _usb_dev_desc(vid, pid, cls=0, configs=1):
    return struct.pack("<BBHBBBBHHHBBBB", 18, 1, 0x0200, cls, 0, 0, 64, vid, pid, 0x0526, 1, 2, 0, configs)


def _usb_iface(num, cls, sub=0, proto=0, alt=0, extra=b""):
    return struct.pack("<BBBBBBBBB", 9, 4, num, alt, 1, cls, sub, proto, 0) + extra + bytes.fromhex("0705810340000a")


def _usb_hid(report_len):
    return struct.pack("<BBHBBBH", 9, 0x21, 0x0111, 0, 1, 0x22, report_len)


def _usb_config(*ifaces, kind=2, value=1):
    body = b"".join(ifaces)
    n = len({i[2] for i in ifaces})
    return struct.pack("<BBHBBBBB", 9, kind, 9 + len(body), n, value, 0, 0x80, 0x0F) + body


USB_IF_OTP = _usb_iface(0, 0x03, 1, 1, extra=_usb_hid(len(USB_RD_KEYBOARD)))
# A CCID interface followed by class-specific descriptors (type 0x24) up to wTotalLength 4097.
USB_CFG_BIG = _usb_config(_usb_iface(0, 0x0B, extra=b"".join(bytes([255, 0x24]) + bytes(253) for _ in range(15))
                                     + bytes([4097 - 9 - 16 - 15 * 255, 0x24]) + bytes(4097 - 9 - 16 - 15 * 255 - 2)))
USB_IF_FIDO = _usb_iface(1, 0x03, extra=_usb_hid(len(USB_RD_FIDO)))
USB_IF_CCID = _usb_iface(2, 0x0B, extra=bytes([0x36, 0x21]) + bytes(52))


def usb_get_descriptor(dtype, index, length, interface=None):
    """A GET_DESCRIPTOR setup packet (to the interface for a report descriptor)."""
    return bytes([0x80 if interface is None else 0x81, 6, index, dtype]) + struct.pack("<HH", interface or 0, length)


def usb_probe(vidpid, allow, reads):
    """GET_DESCRIPTOR replies [(setup, data)] as the host checks them while a device is attached: each read, then,
    after a full read once the device descriptor is kept, the device check. -> one result per read, 0 or
    [reason, why], up to the first refusal."""
    r, out = UsbDescriptorReads(), []
    for setup, data in reads:
        bad, full = r.read(setup, data)
        if bad is None and full and r.full("device") is not None:
            c = usb_check_device(vidpid, r.full("device"), r.full_configs(), r.full_reports(), allow)
            bad = (c["refuse"], c["why"]) if "refuse" in c else None
        out.append(list(bad) if bad else 0)
        if bad:
            break
    return out


def usb_vectors():
    """The shared reference encodings (docs/usb-vectors.json "messages")."""
    yk = usb_attach(1, USB_EX_DEVID, USB_SPEED_FULL, 0x1050, 0x0407, 0x0526, 0, 0, 0, 1, 1, 3, "YubiKey OTP+FIDO+CCID")
    return [
        ("UsbCaps", usb_caps(USB_SPEEDS_V1, USB_MAX_DEVICES)),
        ("UsbCapsAllCategories", usb_caps(USB_SPEEDS_V1, 2, 0xF)),
        ("UsbCapsWithdraw", usb_caps(0, 0, 0)),
        ("UsbAttach", yk),
        ("UsbAttachNoName", usb_attach(0xFFFFFFFE, 0x00020003, USB_SPEED_HIGH, 0x076B, 0x3031, 0x0100, 0, 0, 0, 1, 1, 1)),
        ("UsbDataCommands", usb_data(1, USB_EX_CMD_IN + USB_EX_CMD_OUT)),
        ("UsbDataReplies", usb_data(1, USB_EX_RET_OUT + USB_EX_RET_IN)),
        ("UsbAck", usb_ack(1, len(USB_EX_CMD_IN + USB_EX_CMD_OUT))),
        ("UsbAckLarge", usb_ack(7, (1 << 32) + 5)),
        ("UsbDetach", usb_detach(1, USB_DETACHED)),
        ("UsbDetachUnplugged", usb_detach(2, USB_UNPLUGGED, "unplugged")),
        ("UsbDetachUtf8", usb_detach(3, USB_NOT_ALLOWED, "refusé")),
    ]


def usb_gate_vectors():
    d = USB_EX_DEVID
    get_desc = usbip_submit(1, d, 1, 0, 18, setup=USB_GET_DEV_DESC)
    ins = lambda first, n, length=8: b"".join(usbip_submit(first + k, d, 1, 1, length, interval=4) for k in range(n))
    c = lambda b: ("c", b)
    r = lambda b: ("r", b)
    # Submit 1 MiB on endpoint 1 IN and unlink it, n times from seqnum `first`; usbipd's unlink wins each time.
    cancel = lambda first, n: [e for k in range(n) for e in (
        c(usbip_submit(first + 2 * k, d, 1, 1, USB_URB_MAX) + usbip_unlink(first + 2 * k + 1, d, first + 2 * k)),
        r(usbip_ret_unlink(first + 2 * k + 1, USBIP_ECONNRESET)))]
    return [
        ("kernel example: interrupt IN, interrupt OUT with a CTAPHID INIT", [c(USB_EX_CMD_IN + USB_EX_CMD_OUT)]),
        ("control GET_DESCRIPTOR(device) on endpoint 0", [c(get_desc)]),
        ("bulk OUT with its payload, then an unlink of it", [c(usbip_submit(2, d, 0, 2, 10, data=bytes(range(10)))
                                                             + usbip_unlink(3, d, 2))]),
        ("non-isochronous as Linux often sends it (number_of_packets 0)", [c(usbip_submit(4, d, 1, 1, 64, npackets=0))]),
        ("IN of exactly USB_URB_MAX", [c(usbip_submit(5, d, 1, 2, USB_URB_MAX))]),
        ("unlink: its direction and ep are not checked", [c(usbip_submit(5, d, 1, 1, 8) + usbip_unlink(6, d, 5, 7, 99))]),
        ("incomplete header held back", [c(get_desc + get_desc[:30])]),
        ("OUT payload passed on as it arrives", [c(usbip_submit(7, d, 0, 2, 10, data=bytes(4)))]),
        ("the payload arrives in a later UsbData", [c(usbip_submit(7, d, 0, 2, 10, data=bytes(4))), c(bytes(6))]),
        ("unlink after its reply went by (the race in the kernel document)",
         [c(usbip_submit(2, d, 1, 1, 8)), r(usbip_ret_submit(2, 0, 4, data=b"abcd")), c(usbip_unlink(3, d, 2))]),
        ("64 pending requests: the 65th waits", [c(ins(1, 65))]),
        ("a reply makes room for it", [c(ins(1, 65)), r(usbip_ret_submit(1, 0, 0))]),
        ("4 MiB of pending buffers: the next request waits", [c(ins(1, 4, USB_URB_MAX) + ins(5, 1, 1))]),
        ("an unlink is never held back", [c(ins(1, 64) + usbip_unlink(65, d, 1))]),
        ("unlink behind a held submit stays held", [c(ins(1, 64) + usbip_submit(65, d, 1, 0, 18, setup=USB_GET_DEV_DESC)
                                                      + usbip_unlink(66, d, 1))]),
        ("return code from the host", [c(USB_EX_RET_OUT)]),
        ("another device's devid", [c(usbip_submit(1, d + 1, 1, 0, 18, setup=USB_GET_DEV_DESC))]),
        ("isochronous (number_of_packets 1)", [c(usbip_submit(8, d, 1, 3, 192, npackets=1))]),
        ("endpoint 16", [c(usbip_submit(9, d, 1, 16, 8))]),
        ("direction 2", [c(usbip_submit(10, d, 2, 1, 8))]),
        ("over USB_URB_MAX", [c(get_desc + usbip_submit(11, d, 1, 2, USB_URB_MAX + 1))]),
        ("a request number already pending", [c(get_desc + usbip_submit(1, d, 1, 1, 8))]),
        ("a request number just completed", [c(get_desc), r(usbip_ret_submit(1, 0, 0)), c(usbip_submit(1, d, 1, 1, 8))]),
        ("an unlink's own number already pending", [c(get_desc + usbip_unlink(1, d, 1))]),
        ("an unlink for a request never submitted", [c(usbip_unlink(3, d, 2))]),
        ("a second unlink for the same request", [c(usbip_submit(2, d, 1, 1, 8) + usbip_unlink(3, d, 2) + usbip_unlink(4, d, 2))]),
        ("usbipd answers a request that isn't pending", [c(get_desc), r(usbip_ret_submit(9, 0, 0))]),
        ("an unlink that wins doesn't free usbipd's buffer: cancelled submits still count",
         [c(usbip_submit(1, d, 1, 1, 8))] + cancel(10, 3) + [c(usbip_submit(20, d, 1, 1, USB_URB_MAX))]),
        ("unlinks for everything an endpoint holds abort it: its cancelled buffers count no more",
         [c(usbip_submit(1, d, 1, 1, USB_URB_MAX))] + cancel(10, 3) + [c(usbip_unlink(2, d, 1)), r(usbip_ret_unlink(2, USBIP_ECONNRESET)),
                                                              c(ins(20, 4, USB_URB_MAX))]),
        ("a later transfer on the endpoint completes: the cancelled ones before it are done",
         [c(usbip_submit(1, d, 1, 1, 8))] + cancel(10, 3) + [c(usbip_submit(2, d, 1, 1, 8)), r(usbip_ret_submit(1, 0, 0)),
                                                         r(usbip_ret_submit(2, 0, 0)), c(ins(20, 4, USB_URB_MAX))]),
        ("endpoint 0: unlinks for everything it holds don't release the cancelled ones",
         [c(usbip_submit(1, d, 1, 0, 8, setup=USB_GET_DEV_DESC))]
         + [e for k in range(3) for e in (c(usbip_submit(10 + 2 * k, d, 1, 0, USB_URB_MAX, setup=USB_GET_DEV_DESC)
                                            + usbip_unlink(11 + 2 * k, d, 10 + 2 * k)),
                                          r(usbip_ret_unlink(11 + 2 * k, USBIP_ECONNRESET)))]
         + [c(usbip_unlink(2, d, 1)), r(usbip_ret_unlink(2, USBIP_ECONNRESET)), c(ins(20, 2, USB_URB_MAX))]),
        ("a transfer on another endpoint completes: the cancelled ones still count",
         [c(usbip_submit(1, d, 1, 1, 8))] + cancel(10, 3) + [c(usbip_submit(2, d, 1, 2, 8)), r(usbip_ret_submit(2, 0, 0)),
                                                         c(ins(20, 1, USB_URB_MAX))]),
        ("an abort usbipd may have missed (it lost a race): inferred ones release 16 MiB at most, then cancelled "
         "buffers count again",
         cancel(10, 20) + [c(usbip_submit(100, d, 1, 1, USB_URB_MAX))]),
        ("a later transfer on the endpoint completes: what the inferred aborts released is gone, and they resume",
         cancel(10, 17) + [c(usbip_submit(100, d, 1, 1, 8)), r(usbip_ret_submit(100, 0, 0))] + cancel(200, 16)
         + [c(ins(300, 4, USB_URB_MAX))]),
    ]


def usb_reply_vectors():
    ex = {0xD05: ("in", 64), 0xD06: ("out", 64)}
    return [
        ("kernel example: both replies", ex, {}, USB_EX_RET_OUT + USB_EX_RET_IN),
        ("short IN (actual_length 18 of 64)", {1: ("in", 64)}, {}, usbip_ret_submit(1, 0, 18, data=USB_YK_DEV_DESC)),
        ("error status passes through (-EPIPE, a stall)", {1: ("in", 64)}, {}, usbip_ret_submit(1, -32, 0)),
        ("unlink won: the request is ended", {2: ("in", 64)}, {3: 2}, usbip_ret_unlink(3, USBIP_ECONNRESET)),
        ("unlink lost: the request completed first", {2: ("in", 64)}, {3: 2},
         usbip_ret_submit(2, 0, 4, data=b"abcd") + usbip_ret_unlink(3, 0)),
        ("unlink reply with status 0 while the request is pending: it is ended too", {2: ("in", 64)}, {3: 2},
         usbip_ret_unlink(3, 0)),
        ("IN payload taken as it arrives", {1: ("in", 64)}, {}, usbip_ret_submit(1, 0, 18, data=USB_YK_DEV_DESC[:5])),
        ("unknown seqnum", {1: ("in", 64)}, {}, usbip_ret_submit(9, 0, 0)),
        ("actual_length above the request", {1: ("in", 8)}, {}, usbip_ret_submit(1, 0, 18, data=USB_YK_DEV_DESC)),
        ("a reply after its unlink won", {2: ("in", 64)}, {3: 2},
         usbip_ret_unlink(3, USBIP_ECONNRESET) + usbip_ret_submit(2, 0, 0)),
        ("a reply after a status-0 unlink reply ended it", {2: ("in", 64)}, {3: 2},
         usbip_ret_unlink(3, 0) + usbip_ret_submit(2, 0, 0)),
        ("isochronous reply", {1: ("in", 64)}, {}, usbip_ret_submit(1, 0, 0, npackets=1)),
        ("a command from the viewer", {}, {}, usbip_submit(1, USB_EX_DEVID, 1, 0, 18, setup=USB_GET_DEV_DESC)),
    ]


USB_ALLOW_DEFAULT = ("hid", "smart_card")


def usb_descriptor_vectors():
    yk = (0x1050, 0x0407)
    rd_yk = {0: USB_RD_KEYBOARD, 1: USB_RD_FIDO}
    cfg_yk = _usb_config(USB_IF_OTP, USB_IF_FIDO, USB_IF_CCID)
    cfg_fido_ccid = _usb_config(_usb_iface(0, 0x03, extra=_usb_hid(len(USB_RD_FIDO))), _usb_iface(1, 0x0B))
    bad_len = bytearray(cfg_fido_ccid)
    bad_len[9 + 9] = 1                                   # the HID descriptor's bLength
    overrun = bytearray(cfg_fido_ccid)
    overrun[-7] = 30                                     # the last endpoint runs past wTotalLength
    return [
        ("YubiKey with OTP: the OTP interface is a boot keyboard", yk, _usb_dev_desc(*yk), [cfg_yk], rd_yk, USB_ALLOW_DEFAULT),
        ("YubiKey with OTP, keyboards and pointers allowed", yk, _usb_dev_desc(*yk), [cfg_yk], rd_yk,
         ("hid", "hid_input", "smart_card")),
        ("YubiKey with OTP turned off (FIDO + CCID)", (0x1050, 0x0406), _usb_dev_desc(0x1050, 0x0406), [cfg_fido_ccid],
         {0: USB_RD_FIDO}, USB_ALLOW_DEFAULT),
        ("non-boot HID before its report descriptor is read: provisionally hid", (0x1050, 0x0406),
         _usb_dev_desc(0x1050, 0x0406), [cfg_fido_ccid], {}, USB_ALLOW_DEFAULT),
        ("non-boot HID whose report descriptor is a keyboard", (0x1050, 0x0406), _usb_dev_desc(0x1050, 0x0406),
         [cfg_fido_ccid], {0: USB_RD_KEYBOARD}, USB_ALLOW_DEFAULT),
        ("an audio alternate setting", (0x1050, 0x0406), _usb_dev_desc(0x1050, 0x0406),
         [_usb_config(_usb_iface(0, 0x03, extra=_usb_hid(len(USB_RD_FIDO))), _usb_iface(0, 0x01, 2, alt=1))],
         {0: USB_RD_FIDO}, USB_ALLOW_DEFAULT),
        ("mass storage in a second configuration", (0x1050, 0x0406), _usb_dev_desc(0x1050, 0x0406),
         [cfg_fido_ccid, _usb_config(_usb_iface(0, 0x08, 6, 0x50), value=2)], {0: USB_RD_FIDO}, USB_ALLOW_DEFAULT),
        ("mass storage in the other-speed configuration", (0x1050, 0x0406), _usb_dev_desc(0x1050, 0x0406),
         [cfg_fido_ccid, _usb_config(_usb_iface(0, 0x08, 6, 0x50), kind=7)], {0: USB_RD_FIDO}, USB_ALLOW_DEFAULT),
        ("a hub", (0x05E3, 0x0610), _usb_dev_desc(0x05E3, 0x0610, cls=0x09), [], {}, USB_ALLOW_DEFAULT),
        ("vendor and product differ from UsbAttach", yk, _usb_dev_desc(0x1050, 0x0406), [cfg_fido_ccid],
         {0: USB_RD_FIDO}, USB_ALLOW_DEFAULT),
        ("a descriptor with bLength 1", (0x1050, 0x0406), _usb_dev_desc(0x1050, 0x0406), [bytes(bad_len)], {},
         USB_ALLOW_DEFAULT),
        ("a descriptor running past wTotalLength", (0x1050, 0x0406), _usb_dev_desc(0x1050, 0x0406), [bytes(overrun)], {},
         USB_ALLOW_DEFAULT),
        ("a device descriptor with the wrong bLength", yk, b"\x11" + _usb_dev_desc(*yk)[1:], [], {}, USB_ALLOW_DEFAULT),
        ("a malformed report descriptor", (0x1050, 0x0406), _usb_dev_desc(0x1050, 0x0406), [cfg_fido_ccid],
         {0: USB_RD_FIDO[:-2]}, USB_ALLOW_DEFAULT),
        # Every configuration is checked, not just the one UsbAttach names (the Mac's stack may select any):
        # the active one (value 1) is CCID only, the second has a non-boot HID keyboard on interface 0.
        ("a HID keyboard in a configuration that isn't the active one", (0x1050, 0x0406),
         _usb_dev_desc(0x1050, 0x0406, configs=2),
         [_usb_config(_usb_iface(0, 0x0B)), _usb_config(_usb_iface(0, 0x03, extra=_usb_hid(len(USB_RD_KEYBOARD))), value=2)],
         {0: USB_RD_KEYBOARD}, USB_ALLOW_DEFAULT),
        ("no configuration", (0x1050, 0x0406), _usb_dev_desc(0x1050, 0x0406, configs=0), [], {}, USB_ALLOW_DEFAULT),
        ("more than 8 configurations", (0x1050, 0x0406), _usb_dev_desc(0x1050, 0x0406, configs=9), [], {}, USB_ALLOW_DEFAULT),
        ("a configuration over 4 KiB", (0x1050, 0x0406), _usb_dev_desc(0x1050, 0x0406),
         [USB_CFG_BIG], {}, USB_ALLOW_DEFAULT),
        ("33 interface descriptors in one configuration", (0x1050, 0x0406), _usb_dev_desc(0x1050, 0x0406),
         [_usb_config(*[_usb_iface(0, 0x0B, alt=a) for a in range(USB_MAX_INTERFACES + 1)])], {}, USB_ALLOW_DEFAULT),
        ("32 interface descriptors in one configuration", (0x1050, 0x0406), _usb_dev_desc(0x1050, 0x0406),
         [_usb_config(*[_usb_iface(0, 0x0B, alt=a) for a in range(USB_MAX_INTERFACES)])], {}, USB_ALLOW_DEFAULT),
        ("a report descriptor over 4 KiB", (0x1050, 0x0406), _usb_dev_desc(0x1050, 0x0406), [cfg_fido_ccid],
         {0: USB_RD_VENDOR + bytes(USB_REPORT_MAX + 1 - len(USB_RD_VENDOR))}, USB_ALLOW_DEFAULT),
        ("a configuration with no interface", (0x1050, 0x0406), _usb_dev_desc(0x1050, 0x0406), [_usb_config()], {},
         USB_ALLOW_DEFAULT),
        ("a vendor-class (0xFF) device with no interface", (0x05AC, 0x1402), _usb_dev_desc(0x05AC, 0x1402, cls=0xFF),
         [_usb_config()], {}, USB_ALLOW_DEFAULT),
        ("a vendor-class (0xFF) device with a CCID interface", (0x1050, 0x0406), _usb_dev_desc(0x1050, 0x0406, cls=0xFF),
         [_usb_config(_usb_iface(0, 0x0B))], {}, USB_ALLOW_DEFAULT),
        ("device class 0xEF (interface associations) with FIDO + CCID", (0x1050, 0x0406),
         _usb_dev_desc(0x1050, 0x0406, cls=0xEF), [cfg_fido_ccid], {0: USB_RD_FIDO}, USB_ALLOW_DEFAULT),
        ("device class 0x0B (smart card) with a CCID interface", (0x1050, 0x0406), _usb_dev_desc(0x1050, 0x0406, cls=0x0B),
         [_usb_config(_usb_iface(0, 0x0B))], {}, USB_ALLOW_DEFAULT),
        ("device class 0x02 (communications) with a CCID interface", (0x1050, 0x0406),
         _usb_dev_desc(0x1050, 0x0406, cls=0x02), [_usb_config(_usb_iface(0, 0x0B))], {}, USB_ALLOW_DEFAULT),
        ("a vendor interface with an isochronous endpoint in an alternate setting", (0x1050, 0x0406),
         _usb_dev_desc(0x1050, 0x0406),
         [_usb_config(_usb_iface(0, 0x0B), _usb_iface(1, 0xFF), _usb_iface(1, 0xFF, alt=1)[:9] + bytes.fromhex("0705830140000a"))],
         {}, ("hid", "smart_card", "other")),
    ]


def usb_report_vectors():
    return [
        ("FIDO (usage page 0xF1D0)", USB_RD_FIDO),
        ("boot keyboard (HID 1.11 B.1)", USB_RD_KEYBOARD),
        ("mouse", USB_RD_MOUSE),
        ("consumer control", USB_RD_CONSUMER),
        ("vendor-defined", USB_RD_VENDOR),
        ("keyboard usage as a 4-byte usage under a vendor page", bytes.fromhex("0600ff0b06000100a101c0")),
        ("Generic Desktop usage range covering mouse", bytes.fromhex("0501190129080600ffa101c0")),
        ("Generic Desktop X and Y only: the page alone makes it hid_input", bytes.fromhex("0501093009310600ffa101c0")),
        ("Generic Desktop restored by Pop, then Mouse", bytes.fromhex("0501a40600ffb40902a101c0")),
        ("a Generic Desktop Usage Page, even if every usage is on a vendor page", bytes.fromhex("0501a40600ff0902a101c0")),
        ("a long item is skipped", bytes.fromhex("fe0201abcd") + USB_RD_VENDOR),
        ("Usage (Mouse) declared before its Usage Page", bytes.fromhex("09020501a10109300931158125" "7f750895028106c0")),
        ("a 32-bit Usage Page 0x00010007 (Keyboard)", bytes.fromhex("0707000100190029651500256575089506" "8100")),
        ("a 32-bit Usage Page 0x0001F1D0 (above 0xFFFF)", bytes.fromhex("07d0f101000920a101c0")),
        ("Usage Maximum without Usage Minimum (0 to Mouse)", bytes.fromhex("05012902a101c0")),
        ("Usage Minimum and Maximum on Generic Desktop, no pointer usage", bytes.fromhex("050119302931a101c0")),
        ("a usage before any Usage Page (page 0)", bytes.fromhex("0901a101c0")),
        ("4-byte FIDO usage under a vendor page", bytes.fromhex("0600ff0b0100d0f1a101c0")),
        ("relative X/Y and wheel under a vendor collection (moves the pointer, scrolls)",
         bytes.fromhex("0600ff0901a1010501093009311581257f750895028106" "09381581257f750895018106c0")),
        ("Generic Desktop System Power Down, Sleep, Wake (0x81-0x83) under a vendor collection",
         bytes.fromhex("0600ff0901a10105011981298315002501750195038102750595018101c0")),
        ("Generic Desktop D-pad and System Menu keys (0x89-0x93)",
         bytes.fromhex("0600ff0901a101050119892993150025017501950b8102c0")),
        ("Telephony page (0x0B)", bytes.fromhex("050b0901a101092015002501750195018102c0")),
        ("4-byte Usage with page 0 (0x00000006) under a global Generic Desktop page",
         bytes.fromhex("05010b06000000a101c0")),
        ("4-byte Usage with page 0 under a vendor page", bytes.fromhex("0600ff0b01000000a101c0")),
        ("truncated", USB_RD_FIDO[:2]),
        ("reserved item type", bytes.fromhex("0d00") + USB_RD_VENDOR),
        ("Pop without Push", bytes.fromhex("b4")),
    ]


def usb_probe_vectors():
    """GET_DESCRIPTOR replies in the order the host reads them (usb_probe)."""
    gd = usb_get_descriptor
    fido = (0x1050, 0x0406)
    dev = _usb_dev_desc(*fido)
    cfg = _usb_config(_usb_iface(0, 0x03, extra=_usb_hid(len(USB_RD_FIDO))), _usb_iface(1, 0x0B))
    two = _usb_config(_usb_iface(0, 0x03, extra=_usb_hid(len(USB_RD_FIDO))),
                      _usb_iface(0, 0x03, alt=1, extra=_usb_hid(len(USB_RD_FIDO) + 1)))
    ccid = _usb_config(_usb_iface(0, 0x0B))
    no_len = _usb_config(_usb_iface(0, 0x03, extra=struct.pack("<BBHBB", 6, 0x21, 0x0111, 0, 0)))
    big_rd = _usb_config(_usb_iface(0, 0x03, extra=_usb_hid(USB_REPORT_MAX + 1)))
    start = [(gd(1, 0, 18), dev), (gd(2, 0, 9), cfg[:9]), (gd(2, 0, len(cfg)), cfg)]
    rep = lambda n, length, data: (gd(0x22, 0, length, interface=n), data)
    return [
        ("FIDO + CCID read as the host probes it", fido, USB_ALLOW_DEFAULT,
         start + [rep(0, len(USB_RD_FIDO), USB_RD_FIDO)]),
        ("one interface number declaring two report lengths (alternate settings)", fido, USB_ALLOW_DEFAULT,
         [(gd(1, 0, 18), dev), (gd(2, 0, len(two)), two), rep(0, len(USB_RD_FIDO), USB_RD_FIDO)]),
        ("a report read for an interface that is HID in no configuration", fido, USB_ALLOW_DEFAULT,
         [(gd(1, 0, 18), dev), (gd(2, 0, len(ccid)), ccid), rep(0, 64, USB_RD_VENDOR)]),
        ("a partial report read before a full one", fido, USB_ALLOW_DEFAULT,
         start + [rep(0, 8, USB_RD_FIDO[:8])]),
        ("a partial report read after the full one", fido, USB_ALLOW_DEFAULT,
         start + [rep(0, len(USB_RD_FIDO), USB_RD_FIDO), rep(0, 8, USB_RD_FIDO[:8])]),
        ("a short report read (less than asked) counts as full", fido, USB_ALLOW_DEFAULT,
         [(gd(1, 0, 18), dev), (gd(2, 0, len(no_len)), no_len), rep(0, 4096, USB_RD_FIDO)]),
        ("a configuration longer than its wTotalLength", fido, USB_ALLOW_DEFAULT,
         [(gd(1, 0, 18), dev), (gd(2, 0, 255), cfg + b"\0\0")]),
        ("a configuration's first 9 bytes declaring wTotalLength over 4 KiB", fido, USB_ALLOW_DEFAULT,
         [(gd(1, 0, 18), dev), (gd(2, 0, 9), USB_CFG_BIG[:9])]),
        ("a report read over 4 KiB for an interface that declares no length", fido, USB_ALLOW_DEFAULT,
         [(gd(1, 0, 18), dev), (gd(2, 0, len(no_len)), no_len), rep(0, 8192, USB_RD_VENDOR + bytes(4097 - len(USB_RD_VENDOR)))]),
        ("a HID descriptor declaring a report descriptor over 4 KiB: refused at a report read, whatever its length", fido,
         USB_ALLOW_DEFAULT, [(gd(1, 0, 18), dev), (gd(2, 0, len(big_rd)), big_rd), rep(0, 64, USB_RD_FIDO)]),
        ("a keyboard report read after presenting: the device check refuses it", fido, USB_ALLOW_DEFAULT,
         [(gd(1, 0, 18), dev), (gd(2, 0, len(no_len)), no_len), rep(0, 4096, USB_RD_KEYBOARD)]),
        ("the device descriptor read again, different", fido, USB_ALLOW_DEFAULT,
         [(gd(1, 0, 18), dev), (gd(1, 0, 18), dev[:16] + b"\x02\x01")]),
        ("a request the host doesn't check (a string descriptor)", fido, USB_ALLOW_DEFAULT,
         [(gd(3, 1, 255), b"\x04\x03Y\x00")]),
    ]


def usb_reread_vectors():
    dev = USB_YK_DEV_DESC
    cfg = _usb_config(USB_IF_FIDO, USB_IF_CCID)
    other = bytearray(cfg)
    other[9 + 5] = 0x08                                  # the first interface turns into mass storage
    return [
        ("device: the first 8 bytes, then all 18", [("device", dev[:8], False), ("device", dev, True)]),
        ("device: a different second full read", [("device", dev, True), ("device", dev[:8] + b"\x00\x00" + dev[10:], True)]),
        ("device: the full read disagrees with the earlier 8 bytes",
         [("device", dev[:7] + b"\x08", False), ("device", dev, True)]),
        ("configuration: 9 bytes, the full read, then a full read with another class",
         [("config:0", cfg[:9], False), ("config:0", cfg, True), ("config:0", bytes(other), True)]),
        ("configuration: a read longer than the kept full one", [("config:0", cfg, True), ("config:0", cfg + b"\0\0", True)]),
        ("report descriptor read twice, the same", [("report:1", USB_RD_FIDO, True), ("report:1", USB_RD_FIDO, True)]),
    ]


def usb_vectors_json():
    import json
    j = lambda v: json.dumps(v, ensure_ascii=True)
    rows = lambda items: ",\n".join("  " + j(x) for x in items)
    consts = {"cap_bit": 18, "data_max": USB_DATA_MAX, "window": USB_WINDOW, "max_devices": USB_MAX_DEVICES,
              "text_max": USB_TEXT_MAX, "urb_max": USB_URB_MAX, "max_pending": USB_MAX_PENDING,
              "max_pending_bytes": USB_MAX_PENDING_BYTES, "recent": USB_RECENT,
              "unconfirmed_bytes": USB_UNCONFIRMED_BYTES, "unconfirmed": USB_UNCONFIRMED, "attach_timeout_s": USB_ATTACH_TIMEOUT, "hold_timeout_s": USB_HOLD_TIMEOUT, "speeds_v1": USB_SPEEDS_V1,
              "max_configs": USB_MAX_CONFIGS, "config_max": USB_CONFIG_MAX, "max_interfaces": USB_MAX_INTERFACES,
              "report_max": USB_REPORT_MAX,
              "categories": {k: v for k, v in USB_CAT.items()}, "categories_default": USB_CAT_DEFAULT}
    gate = ({"what": w, "devid": USB_EX_DEVID, "events": [[k, b.hex()] for k, b in ev], "result": usb_gate(ev, USB_EX_DEVID)}
            for w, ev in usb_gate_vectors())
    replies = ({"what": w, "submits": [[k, v[0], v[1]] for k, v in sorted(sub.items())],
                "unlinks": [[k, v] for k, v in sorted(unl.items())], "stream": s.hex(), "result": usb_replies(s, sub, unl)}
               for w, sub, unl, s in usb_reply_vectors())
    descs = ({"what": w, "attach": [f"{a[0]:04x}", f"{a[1]:04x}"], "device": dev.hex(), "configs": [c.hex() for c in cfgs],
              "reports": {str(k): v.hex() for k, v in sorted(rds.items())}, "allow": list(allow),
              "result": usb_check_device(a, dev, cfgs, rds, allow)} for w, a, dev, cfgs, rds, allow in usb_descriptor_vectors())

    def report_result(rd):
        try:
            return usb_hid_report_category(rd)
        except ValueError:
            return "malformed"

    def reread_result(reads):
        s = UsbDescriptorStore()
        return [s.read(k, b, full) or 0 for k, b, full in reads]

    reports = ({"what": w, "report": rd.hex(), "result": report_result(rd)} for w, rd in usb_report_vectors())
    rereads = ({"what": w, "reads": [[k, b.hex(), full] for k, b, full in reads], "result": reread_result(reads)}
               for w, reads in usb_reread_vectors())
    probes = ({"what": w, "attach": [f"{a[0]:04x}", f"{a[1]:04x}"], "allow": list(allow),
               "reads": [[st.hex(), d.hex()] for st, d in reads], "result": usb_probe(a, allow, reads)}
              for w, a, allow, reads in usb_probe_vectors())
    caps = ({"what": w, "old": list(o), "new": list(n), "attached": [list(a) for a in att],
             "detach": {str(k): v for k, v in sorted(usb_caps_effect(o, n, att).items())}}
            for w, o, n, att in USB_CAPS_VECTORS)
    return ("{\n" + ' "comment": ' + j("Generated by tools/mock_host.py --usb-vectors; checked by mock_host.py --selftest, and by "
                                          "glide-selftest and cargo test once phase U1 lands (docs/PROTOCOL.md §8). messages: hex "
                                          "and decoded fields (data as hex). gate: the viewer's check of the host's USB/IP commands "
                                          "(c) with usbipd's replies (r) it relays, §8.5. replies: the host's check of the reply "
                                          "stream, given the pending submits [seqnum, dir, length] and unlinks [seqnum, target]. "
                                          "descriptors, reports, rereads: the host's descriptor checks (§8.5; reread result 0 = "
                                          "ok). probes: GET_DESCRIPTOR replies [setup, data] in order, each 0 or "
                                          "[reason, why], the device check run after every full read, up to the first "
                                          "refusal. caps: which attached devices [id, speed, category mask] a repeated UsbCaps "
                                          "[speeds, max_devices, categories] detaches, with the reason.") + ",\n"
            ' "constants": ' + j(consts) + ",\n"
            ' "messages": [\n' + rows({"name": n, "hex": b.hex(), "msg": usb_decode(b)} for n, b in usb_vectors()) + "\n ],\n"
            ' "gate": [\n' + rows(gate) + "\n ],\n"
            ' "replies": [\n' + rows(replies) + "\n ],\n"
            ' "descriptors": [\n' + rows(descs) + "\n ],\n"
            ' "reports": [\n' + rows(reports) + "\n ],\n"
            ' "rereads": [\n' + rows(rereads) + "\n ],\n"
            ' "probes": [\n' + rows(probes) + "\n ],\n"
            ' "caps": [\n' + rows(caps) + "\n ]\n}\n")


_H, _HI, _SC = USB_CAT["hid"], USB_CAT["hid_input"], USB_CAT["smart_card"]
USB_CAPS_VECTORS = [
    ("same offer again: nothing changes", (USB_SPEEDS_V1, 8, USB_CAT_DEFAULT), (USB_SPEEDS_V1, 8, USB_CAT_DEFAULT),
     [(1, USB_SPEED_FULL, _H | _SC)]),
    ("speeds 0 withdraws everything", (USB_SPEEDS_V1, 8, USB_CAT_DEFAULT), (0, 0, 0),
     [(1, USB_SPEED_FULL, _H), (2, USB_SPEED_HIGH, _SC)]),
    ("max_devices 0 with speeds left withdraws everything too", (USB_SPEEDS_V1, 8, USB_CAT_DEFAULT),
     (USB_SPEEDS_V1, 0, USB_CAT_DEFAULT), [(1, USB_SPEED_FULL, _H)]),
    ("high speed dropped", (USB_SPEEDS_V1, 8, USB_CAT_DEFAULT), ((1 << 1) | (1 << 2), 8, USB_CAT_DEFAULT),
     [(1, USB_SPEED_FULL, _H), (2, USB_SPEED_HIGH, _SC)]),
    ("keyboards and pointers no longer allowed", (USB_SPEEDS_V1, 8, 0xF), (USB_SPEEDS_V1, 8, USB_CAT_DEFAULT),
     [(1, USB_SPEED_FULL, _H | _HI | _SC), (2, USB_SPEED_FULL, _SC)]),
    ("max_devices 3 to 1: the latest attached go", (USB_SPEEDS_V1, 3, USB_CAT_DEFAULT), (USB_SPEEDS_V1, 1, USB_CAT_DEFAULT),
     [(4, USB_SPEED_FULL, _H), (7, USB_SPEED_FULL, _SC), (9, USB_SPEED_FULL, _H)]),
]


def usb_selftest(check):
    try:
        disk = open(os.path.join(HERE, "../docs/usb-vectors.json")).read()
    except OSError:
        disk = ""
    check(disk == usb_vectors_json(), "docs/usb-vectors.json is up to date (--usb-vectors)")
    for name, b in usb_vectors():
        check(usb_encode(usb_decode(b)) == b, f"{name} decode/encode roundtrip")
    check(all(_raises(lambda b=b, n=n: usb_decode(b[:n]))
              for _, b in usb_vectors() for n in range(1, len(b)) if not (b[0] == USB_DATA and n >= 5)),
          "USB message truncation rejected")
    check(usb_decode(usb_caps(USB_SPEEDS_V1, 8) + b"\x01")["speeds"] == USB_SPEEDS_V1, "trailing bytes after the fields are ignored")
    cut = usb_decode(usb_detach(1, USB_IO, "é" * 200))["detail"]
    check(cut == "é" * 127, "UsbDetach detail cut to 255 bytes at a character boundary")
    check(_raises(lambda: usb_decode(bytes([0xA5, 0, 0, 0, 0]))), "0xA5 is not a USB message")
    kernel = [USB_EX_CMD_IN, USB_EX_CMD_OUT, USB_EX_RET_OUT, USB_EX_RET_IN]
    check([bytes.fromhex(h.replace(" ", "")) for h in USB_EX_KERNEL.values()] == kernel,
          "URB builders reproduce the kernel document's example bytes")
    # The checks are stream checks: fed in any pieces they reach the same result as fed whole.
    def split(events, step):
        out = []
        for k, b in events:
            out += [(k, b[i:i + step]) for i in range(0, len(b), step)] or [(k, b)]
        return out
    gate_ok = all(usb_gate(split(ev, step), USB_EX_DEVID) == usb_gate(ev, USB_EX_DEVID)
                  for _, ev in usb_gate_vectors() for step in (1, 7, 48, 49))
    check(gate_ok, f"{len(usb_gate_vectors())} gate vectors give the same result fed in pieces of 1, 7, 48 and 49 bytes")

    def replies_split(s, sub, unl, step):
        r = UsbReplyParser(UsbPending(sub, unl))
        for i in range(0, len(s), step):
            r.feed(s[i:i + step])
        return r.result()
    rep_ok = all(replies_split(s, sub, unl, step) == usb_replies(s, sub, unl)
                 for _, sub, unl, s in usb_reply_vectors() for step in (1, 7, 48, 49))
    check(rep_ok, f"{len(usb_reply_vectors())} reply vectors give the same result fed in pieces")
    check(usb_gate([("c", USB_EX_CMD_IN + USB_EX_CMD_OUT)], USB_EX_DEVID)["commands"] == 2,
          "kernel example passes the gate")
    check(usb_replies(USB_EX_RET_OUT + USB_EX_RET_IN, {0xD05: ("in", 64), 0xD06: ("out", 64)}, {})["held"] == 0,
          "kernel example replies match their submits")
    check(usb_hid_report_category(USB_RD_FIDO) == "hid" and usb_hid_report_category(USB_RD_KEYBOARD) == "hid_input",
          "FIDO report descriptor is hid, the boot keyboard's is hid_input")


# ---------------------------------------------------------------- session

class Trust:
    """Mock host identity + paired viewers + pairing window (docs/PROTOCOL.md §2.3)."""

    def __init__(self, args):
        self.args = args
        self.lock = threading.Lock()
        # Identity proofs (§2.8). A learns, B is proposed. The opt-in mock keeps all keys in memory.
        self.identity = getattr(args, "identity", None)
        if self.identity:
            import glide_identity as gi
            self.signer = gi.MLDSA65PrivateKey.generate()
            self.entries = {}
            self.key = X25519PrivateKey.generate()
        elif os.path.exists(args.key_file):
            self.key = gn.priv_from(bytes.fromhex(open(args.key_file).read().strip()))
        else:
            self.key = X25519PrivateKey.generate()
            fd = os.open(args.key_file, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
            from cryptography.hazmat.primitives import serialization as ser
            raw = self.key.private_bytes(ser.Encoding.Raw, ser.PrivateFormat.Raw, ser.NoEncryption())
            os.write(fd, (raw.hex() + "\n").encode()); os.close(fd)
        self.pub = gn.raw_pub(self.key)
        self.paired = json.load(open(args.paired_file)) if not self.identity and os.path.exists(args.paired_file) else []
        self.pair_until = time.monotonic() + args.pair if args.pair > 0 else 0
        self.pairing_busy = False
        log(f"mock host key {gn.fingerprint(self.pub)}; {len(self.paired)} paired viewer(s); "
            f"pairing window {'open for %d s' % args.pair if args.pair > 0 else 'closed (--pair SECONDS opens it)'}")

    def window_open(self):
        return time.monotonic() < self.pair_until

    def is_paired(self, key):
        with self.lock:
            return any(v["key"] == key.hex() for v in self.paired)

    def add(self, name, key, entry=None):
        with self.lock:
            self.paired = [v for v in self.paired if v["key"] != key.hex()]
            self.paired.append({"name": name, "key": key.hex(),
                                "paired": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")})
            if self.identity:
                self.entries[key] = entry
            else:
                json.dump(self.paired, open(self.args.paired_file, "w"), indent=2)
            self.pair_until = 0  # one viewer per window, like the real host

    def confirm(self, code, name):
        mode = self.args.pair_confirm
        if mode == "ask" and sys.stdin.isatty():
            typed = input(f"Viewer {name!r} wants to pair. Type the code shown on the PC: ")
            return typed.replace(" ", "") == f"{code:06d}"
        return mode != "no"


# ---------------------------------------------------------------- UDP video (§9)

UDP_MTU = gu.DEFAULT_MAX_DATAGRAM
UDP_CHUNK = gu.frag_size(UDP_MTU)


class UdpListener:
    """One socket for all viewers. Only the video thread touches its session's sender state."""

    def __init__(self, family, address):
        self.sock = socket.socket(family, socket.SOCK_DGRAM)
        try:
            self.sock.bind(address)
        except OSError:
            try:
                self.sock.bind((address[0], 0))
            except OSError:
                self.sock.close()
                raise
        self.port = self.sock.getsockname()[1]
        self.wildcard = address[0] == "0.0.0.0"
        self.lock = threading.Lock()
        self.clients = {}
        self.sock.settimeout(0.2)
        threading.Thread(target=self.receive, daemon=True).start()

    def register(self, inbox):
        with self.lock:
            while True:
                cid = int.from_bytes(os.urandom(4), "little")
                if cid and cid not in self.clients:
                    self.clients[cid] = inbox
                    return cid

    def remove(self, cid):
        with self.lock:
            self.clients.pop(cid, None)

    def receive(self):
        while self.sock.fileno() >= 0:
            try:
                dg, src = self.sock.recvfrom(UDP_MTU + 1)
                if len(dg) > UDP_MTU:
                    continue
                cid, _ = gu.open_header(dg)
                with self.lock:
                    inbox = self.clients.get(cid)
                if inbox is not None:
                    inbox.put_nowait((dg, src))
            except (OSError, gu.DecodeError, queue.Full):
                continue


def udp_listener(args, tcp):
    if args.udp:
        try:
            return UdpListener(tcp.family, tcp.getsockname())
        except OSError as e:
            log(f"UDP bind failed ({e}), staying on TCP")
    return None


UDP_ANSWER_TIMEOUT = 5.0  # s to wait for UdpAnswer before dropping the offer
UDP_CUT_GRACE = 5.0  # s after the --udp-die-after cut with the host's own failure detection paused
UDP_CUT_EARLY = 2.8  # s: a reason 1 close sooner than this after the cut came before 3 s of silence
UDP_ABANDON_VERDICT = 0.5  # s for the viewer to move past the --udp-abandon message
UDP_RESYNC_EARLY = 1.8  # s: a reason 2 close sooner than this came before 2 s without a resync point
UDP_RESYNC_CLOSE = (gu.RESYNC_TIMEOUT_MS + 2000) / 1000  # s to wait for UdpClose(epoch, 2)
CLOSE_REASONS = {gu.CLOSE_SILENT: "nothing received for 3 s", gu.CLOSE_NO_RESYNC: "no resync point for 2 s",
                 gu.CLOSE_PROTOCOL: "protocol error"}


def udp_name(addr):
    host, port = addr[:2]
    return f"[{host}]:{port}" if ":" in host else f"{host}:{port}"


class UdpFrame:
    """Keep the plaintext once. Fragment headers and timestamps are fresh on every send."""

    def __init__(self, msg, flags, on_sent):
        self.msg, self.flags, self.on_sent = msg, flags, on_sent
        self.created = time.monotonic()
        self.count = (len(msg) + UDP_CHUNK - 1) // UDP_CHUNK
        self.sent = 0
        self.done = None  # when the last fragment was first sent; retention counts from here
        self.last_repair = {}


class UdpVideo:
    """One offer and key pair. Only the video thread changes epochs or runs the pacer."""

    def __init__(self, listener, peer, args, local=None):
        self.listener, self.peer, self.args = listener, peer, args
        self.name = udp_name(peer)
        self.source = []
        if listener.wildcard:
            # Linux in_pktinfo.ipi_spec_dst selects the session's local TCP address.
            self.source = [(socket.IPPROTO_IP, socket.IP_PKTINFO, struct.pack("=I4s4x", 0, socket.inet_aton(local)))]
        self.inbox = queue.Queue(256)
        self.cid = listener.register(self.inbox)
        self.tx, self.rx = os.urandom(32), os.urandom(32)
        self.rng = random.Random(args.seed)
        self.replay = gu.ReplayWindow()
        self.drops = self.packet = self.probe_id = 0
        self.setup_probes = self.challenges = 0  # separate budgets before the path is up (§9.5)
        self.last_feedback = -1
        self.candidate = None
        self.challenge_at = self.candidate_until = 0
        self.first_challenge_id = 0
        self.close_reason = None
        self.delayed = []
        self.probes = {}
        self.answer = self.dest = self.up = self.failure = None
        self.offered = time.monotonic()
        self.srtt = None
        self.next_probe = 0
        self.die_at = math.inf
        self.cut = False
        self.verdicts = []  # PASS and WARN lines, for the selftest
        self.counts = collections.Counter()  # repair activity, logged once a second
        self.summary_at = 0
        self.first_epoch = 0
        self.abandon_state = self.ignore_from = None
        self.start_epoch(0)
        self.tokens = 65536
        self.refill = time.monotonic()
        self.enqueued = collections.deque()  # (time, bytes) of the last second's frames
        self.enqueued_bytes = 0
        self.set_rate(0)
        # (time, last packet number sent by then), one checkpoint per 10 ms: packet numbers are
        # contiguous, so ~5 s of history costs 512 entries at any rate.
        self.sent = collections.deque(maxlen=512)
        self.highest = -1
        self.samples = collections.deque()
        self.last_log = 0

    def start_epoch(self, epoch):
        # Packet numbering, authentication, RTT and rate samples belong to the path.
        self.end_verdicts("the epoch ended")
        self.epoch = epoch
        self.first_epoch = self.first_epoch or epoch
        self.msg_seq = self.frame_bytes = 0
        self.last_resync = -1
        self.need_resync = bool(epoch)
        self.abandon = self.abandon_done = None  # --udp-abandon: msg_seq, and when its first pass ended
        self.abandon_state = None  # "pending", then "late" (warned) or "done"
        self.abandon_requested = False
        self.ignore_from = None  # --udp-ignore-resync: when the first ignored request arrived
        self.ignore_over = False
        self.buffer = {}  # msg_seq -> UdpFrame
        self.pending = collections.deque()
        self.repairs = collections.OrderedDict()
        self.tail = None

    def warn(self, text):
        self.verdicts.append("WARN " + text)
        log(f"{self.name}: WARN {text}")

    def passed(self, text):
        self.verdicts.append("PASS " + text)
        log(f"{self.name}: PASS {text}")

    def end_verdicts(self, why):
        if self.abandon_state == "pending":
            log(f"{self.name}: --udp-abandon: no verdict on epoch {self.epoch} message {self.abandon}, {why}")
        if self.ignore_from is not None:
            log(f"{self.name}: --udp-ignore-resync: no UdpClose verdict for epoch {self.epoch}, {why}")
        self.abandon_state = self.ignore_from = None

    def stream_kbps(self, now):
        while self.enqueued and self.enqueued[0][0] <= now - 1:
            self.enqueued_bytes -= self.enqueued.popleft()[1]
        return self.enqueued_bytes * 8 / 1000

    @property
    def rate(self):
        # The fixed stream files can't follow the simulated target, so pace for the larger of the two.
        kbps = max(self.target, self.stream_kbps(time.monotonic()))
        return min(1_000_000_000, max(8_000_000, 4 * kbps * 1000)) / 8

    def set_rate(self, kbps):
        # make_streams.sh targets up to 25 Mbps. Model §9.8 without changing the encoded files.
        self.ceiling = max(2000, kbps or 25000)
        self.target = min(getattr(self, "target", self.ceiling), self.ceiling)
        self.high_loss = self.clean = None
        self.decreased = -math.inf

    def offer(self):
        return gu.enc_udp_offer(self.listener.port, self.cid, UDP_MTU, self.tx, self.rx)

    def close(self):
        self.end_verdicts("the path ended")
        self.listener.remove(self.cid)
        if self.drops:
            log(f"{self.name}: UDP dropped {self.drops} invalid or replayed datagrams")

    def sendto(self, dg, dest):
        try:
            if self.source:
                self.listener.sock.sendmsg([dg], self.source, 0, dest)
            else:
                self.listener.sock.sendto(dg, dest)
        except OSError:
            pass  # treat socket errors like packet loss

    def emit(self, payload, now, dest=None, drop=False):
        if self.packet >= 1 << 64:
            self.failure = "packet number exhausted"
            return
        dg = gu.seal(self.tx, self.cid, self.packet, payload)
        self.packet += 1
        if not self.sent or now - self.sent[-1][0] >= .01:
            self.sent.append((now, self.packet - 1))
        if drop or self.args.udp_block or (self.up and now >= self.die_at):
            return
        if self.rng.random() * 100 < self.args.udp_loss:
            return
        copies = 2 if self.rng.random() * 100 < self.args.udp_dup else 1
        dest = dest or self.dest
        if self.rng.random() * 100 < self.args.udp_reorder:
            heapq.heappush(self.delayed, (now + self.rng.uniform(.003, .008), dg, dest, copies))
        else:
            for _ in range(copies):
                self.sendto(dg, dest)

    def probe(self, now, dest):
        sent = mono_us()
        # Setup probes and roaming challenges may both be outstanding.
        self.probes.pop(self.probe_id - 2 * gu.PROBE_SETUP_MAX, None)
        self.probes[self.probe_id] = sent, dest
        self.emit(gu.enc_probe(self.probe_id, sent), now, dest)
        self.probe_id += 1

    def challenge(self, now):
        if self.candidate is not None and self.challenge_at <= now < self.candidate_until:
            self.probe(now, self.candidate)
            self.challenges += 1
            self.challenge_at = now + (gu.PROBE_SETUP_MS if self.challenges < 50 else 250) / 1000

    def receive(self, dg, src, now):
        try:
            _, seq = gu.open_header(dg)  # listener already checked conn_id
            if not self.replay.check(seq):
                raise gu.DecodeError("replay")
            _, _, pt = gu.open_datagram(self.rx, dg)
            self.replay.update(seq)
            kind, f = gu.dec_payload(pt, UDP_CHUNK, from_host=False)
        except gu.DecodeError:
            self.drops += 1
            return
        self.last_rx = now
        ack = kind == "probe" and f["ack"]
        valid = ack and self.probes.get(f["probe_id"]) == (f["sent_us"], src)
        if src != self.dest:
            # A valid tag alone cannot authorize a move (a packet may have been forwarded).
            if self.candidate is None or now >= self.candidate_until:
                self.candidate = None
                self.challenges = self.challenge_at = 0
            if src != self.candidate:
                # Only proof of reachability is address-specific. Keep the shared clock and count.
                self.candidate = src
                self.first_challenge_id = self.probe_id
            self.candidate_until = now + gu.DEAD_PATH_MS / 1000
            if valid and f["probe_id"] >= self.first_challenge_id:
                log(f"{self.name}: UDP validated new destination {udp_name(src)}")
                self.dest, self.candidate = src, None
                self.delayed.clear()
            else:
                self.challenge(now)
                return
        if kind == "feedback":
            if (self.epoch and f["epoch"] == self.epoch and seq > self.last_feedback
                    and f["next_seq"] <= self.msg_seq and f["highest_rx"] < self.packet):
                self.last_feedback = seq
                self.feedback(f, now)
        elif not ack:
            self.emit(gu.enc_probe(f["probe_id"], f["sent_us"], ack=True), now, src)
        elif valid:
            sent, _ = self.probes.pop(f["probe_id"])
            rtt = (mono_us() - sent) / 1e6
            self.srtt = rtt if self.srtt is None else (7 * self.srtt + rtt) / 8
            if self.up is None:
                # This authenticated echo proves both directions (§9.1 step 5).
                self.up = self.progress = now
                self.die_at = now + self.args.udp_die_after
                self.next_probe = now + gu.PROBE_KEEPALIVE_MS / 1000
                log(f"{self.name}: UDP probe acknowledged, RTT {rtt * 1000:.2f} ms")

    def on_close(self, epoch, reason, now):
        """UdpClose from the TCP thread. False if it names an epoch this path never carried.

        Epoch 0 is accepted: a viewer that failed before the first VideoPath(1) reached it sends 0,
        and §9.7 only lets a host ignore a close when it has no path."""
        if epoch != self.epoch and epoch != 0 and not (self.first_epoch and self.first_epoch <= epoch < self.epoch):
            log(f"{self.name}: UdpClose for epoch {epoch} ignored, this path is on epoch {self.epoch}")
            return False
        crossed = "" if epoch == self.epoch else f" (it crossed VideoPath(1) for epoch {self.epoch})"
        log(f"{self.name}: UdpClose epoch {epoch}, reason {reason}: {CLOSE_REASONS.get(reason, 'unknown')}{crossed}")
        if self.up and now >= self.die_at:
            after = now - self.die_at
            if reason == gu.CLOSE_SILENT and after >= UDP_CUT_EARLY:
                self.passed(f"--udp-die-after: viewer sent UdpClose(epoch {epoch}, reason 1) "
                            f"{after:.1f} s after UDP stopped")
            elif reason == gu.CLOSE_NO_RESYNC and after >= UDP_RESYNC_EARLY and self.buffer:
                # The cut left a frame incomplete: abandoning it and closing after 2 s without a
                # resync point is what §9.3 asks for, so this is no verdict either way.
                log(f"{self.name}: --udp-die-after: no verdict; the cut left {len(self.buffer)} message(s) "
                    f"unacknowledged and the viewer closed with reason 2 after {after:.1f} s, as §9.3 allows")
            else:
                self.warn(f"--udp-die-after: viewer sent UdpClose reason {reason} {after:.1f} s after UDP "
                          f"stopped; expected reason 1 after 3 s without UDP")
        ignored = self.ignore_from
        if ignored is not None:
            self.ignore_from = None
            after = now - ignored
            if reason == gu.CLOSE_NO_RESYNC and epoch == self.epoch and after >= UDP_RESYNC_EARLY:
                self.passed(f"--udp-ignore-resync: viewer sent UdpClose(epoch {epoch}, reason 2) "
                            f"{after:.1f} s after its first unanswered resync request")
            else:
                self.warn(f"--udp-ignore-resync: viewer sent UdpClose(epoch {epoch}, reason {reason}) "
                          f"{after:.1f} s after its first unanswered resync request; expected "
                          f"UdpClose(epoch {self.epoch}, reason 2) after 2 s")
        self.close_reason = reason
        return True

    def enqueue(self, msg, flags, on_sent=None):
        seq = self.msg_seq
        if flags & gu.F_RESYNC and self.ignore_from is not None:
            flags &= ~gu.F_RESYNC
            log(f"{self.name}: --udp-ignore-resync: keyframe {seq} sent without the resync point flag")
        self.msg_seq += 1
        frame = self.buffer[seq] = UdpFrame(msg, flags, on_sent)
        self.frame_bytes += len(msg)
        self.enqueued.append((frame.created, len(msg)))
        self.enqueued_bytes += len(msg)
        if flags & gu.F_RESYNC:
            self.last_resync = seq
            self.need_resync = False
        elif not flags and self.args.udp_abandon and self.abandon is None:
            self.abandon = seq
            self.abandon_state = "pending"
            log(f"{self.name}: --udp-abandon withholding fragment 0 of epoch {self.epoch} message {seq} "
                f"and every repair of it; the viewer should abandon it and ask for a resync point")
        self.pending.extend((seq, i) for i in range(frame.count))
        self.tail = None

    def expire(self, now, ack=0):
        while self.buffer:
            seq = next(iter(self.buffer))
            frame = self.buffer[seq]
            if seq >= ack:
                # §9.3: 1 s from the last fragment's first send; a message still being paced is young.
                age = 0 if frame.done is None else now - frame.done
                if age < 1 and self.frame_bytes <= 32 << 20:
                    break
                self.counts["expired"] += 1
                # §9.3: only without a later resync point, so a viewer that never acknowledges
                # gets about one per second instead of a run of keyframes.
                if (not frame.flags & gu.F_INDEPENDENT and self.last_resync <= seq
                        and not self.need_resync and self.ignore_from is None):
                    self.need_resync = True
                    why = f"after {age:.1f} s" if age >= 1 else "with 32 MiB buffered"
                    log(f"{self.name}: UDP dropped unacknowledged message {seq} {why}, requesting a resync point")
            self.frame_bytes -= len(frame.msg)
            del self.buffer[seq]

    def repair(self, seq, i, now):
        last = self.buffer[seq].last_repair.get(i, -math.inf)
        if now - last >= max(self.srtt, .002):
            self.repairs[seq, i] = None

    def judge_abandon(self, f, now):
        seq = self.abandon
        if self.abandon_state not in ("pending", "late"):
            return
        after = f["resync_after"]
        if after != gu.NO_RESYNC and after >= seq:
            self.abandon_requested = True
        if f["next_seq"] <= seq:
            return
        late = self.abandon_state == "late"
        self.abandon_state = "done"
        if self.abandon_requested:
            if late:
                log(f"{self.name}: --udp-abandon: viewer abandoned message {seq} and asked for a resync "
                    f"point, {now - self.abandon_done:.2f} s after its last fragment")
            else:
                self.passed(f"--udp-abandon: viewer abandoned epoch {self.epoch} message {seq} and asked for "
                            f"a resync point")
        elif self.last_resync > seq:
            log(f"{self.name}: --udp-abandon: viewer passed message {seq} without asking for a resync point, "
                f"but resync point {self.last_resync} followed it; no verdict")
        else:
            self.warn(f"--udp-abandon: viewer skipped dependent message {seq} without asking for a resync "
                      f"point (resync_after unset, and no newer resync point was sent)")

    def judge(self, now):
        if (self.abandon_state == "pending" and self.abandon_done is not None
                and now - self.abandon_done >= UDP_ABANDON_VERDICT):
            self.abandon_state = "late"
            self.warn(f"--udp-abandon: nothing acknowledged epoch {self.epoch} message {self.abandon} within "
                      f"{UDP_ABANDON_VERDICT * 1000:.0f} ms of its last fragment; the viewer never abandoned it")
        ignored = self.ignore_from  # on_close may clear it from the TCP thread
        if ignored is not None and now - ignored >= UDP_RESYNC_CLOSE:
            self.warn(f"--udp-ignore-resync: no UdpClose(epoch {self.epoch}, reason 2) {UDP_RESYNC_CLOSE:.0f} s "
                      f"after the first ignored resync request; sending a resync point")
            self.ignore_from = None
            self.ignore_over = self.need_resync = True

    def summarize(self, now):
        if now < self.summary_at:
            return
        self.summary_at = now + 1
        c, self.counts = self.counts, collections.Counter()
        parts = []
        if c["nacked"]:
            parts.append(f"NACKs for {c['nacked']} fragments")
        if c["retransmitted"]:
            parts.append(f"{c['retransmitted']} retransmitted")
        if c["withheld"]:
            parts.append(f"{c['withheld']} repairs withheld by --udp-abandon")
        if c["tail probes"]:
            parts.append(f"{c['tail probes']} tail probes")
        if c["expired"]:
            parts.append(f"{c['expired']} unacknowledged messages expired")
        if parts:
            log(f"{self.name}: UDP last second: " + ", ".join(parts))

    def feedback(self, f, now):
        self.expire(now, f["next_seq"])
        after = f["resync_after"]
        if after != gu.NO_RESYNC and self.last_resync <= after < self.msg_seq:
            if self.args.udp_ignore_resync and not self.ignore_over:
                if self.ignore_from is None:
                    self.ignore_from = now
                    log(f"{self.name}: --udp-ignore-resync ignoring the request for a resync point after {after}; "
                        f"expecting UdpClose(epoch {self.epoch}, reason 2) in about 2 s")
            else:
                if not self.need_resync:
                    log(f"{self.name}: UDP resync requested after {after}")
                self.need_resync = True
        self.judge_abandon(f, now)
        for seq, first, count in f["nacks"]:
            if seq in self.buffer:
                last = min(first + count, self.buffer[seq].sent)
                self.counts["nacked"] += max(0, last - first)
                for i in range(first, last):
                    self.repair(seq, i, now)

        # Cumulative counters tolerate missed feedback. --udp-die-after pauses the host's own
        # failure detection, so the viewer's UdpClose gets a chance.
        detect = now < self.die_at
        high = f["highest_rx"]
        if high < self.highest:
            return
        if high > self.highest:
            self.progress, self.highest = now, high
        # §9.7: 50 datagrams sent long enough ago for Feedback to report them, none of them seen.
        cutoff = now - max(2 * self.srtt, .3)
        settled = next((n for t, n in reversed(self.sent) if t <= cutoff), None)
        if detect and settled is not None and settled >= 49 and settled - 49 > high:
            self.failure = "50 datagrams sent and the viewer's Feedback shows none arrived"
        # §9.8: judge loss over at least 200 ms and 100 datagrams, widening up to 2 s for low rates.
        self.samples.append((now, high, f["rx_packets"]))
        while len(self.samples) > 1 and (self.samples[1][0] <= now - 2
                                         or (self.samples[1][0] <= now - .2 and high - self.samples[1][1] >= 100)):
            self.samples.popleft()
        start, prev, packets = self.samples[0]
        if high > prev and now - start >= .2 and (high - prev >= 100 or now - start >= 2):
            sent = high - prev
            lost = max(0, sent - ((f["rx_packets"] - packets) & 0xffffffff))
            loss = lost / sent
            delay = f["queue_delay_us"]
            # Loss is congestion only when it is over 5% by more than two standard deviations
            # (10 of 100, 64 of 1000): random loss that NACKs repair isn't.
            congested = lost > .05 * sent + 2 * math.sqrt(.0475 * sent) or delay > 25000
            # A sparse window (an idle screen's keepalives) never lowers the rate: one lost
            # datagram in four isn't congestion.
            sparse = high - prev < 20
            if not sparse and congested and now - self.decreased >= max(2 * self.srtt, .1):
                self.target = max(2000, self.target * .8)
                self.decreased = now
                # §9.8: the loss that caused a decrease is judged once; the next window starts here.
                self.samples = collections.deque([(now, high, f["rx_packets"])])
            # As the Swift host: a sparse window over 5% loss isn't clean either.
            clean = not congested and delay < 8000 and not (sparse and loss > .05)
            self.clean = (self.clean or now) if clean else None
            if self.clean and now - self.clean >= 1:
                self.target = min(self.ceiling, self.target + .05 * self.ceiling)
                self.clean = now
            self.high_loss = (self.high_loss or now) if loss > .2 and self.target == 2000 and not sparse else None
            if detect and self.high_loss and now - self.high_loss >= 2:
                self.failure = "loss above 20% for 2 s at the bitrate floor"
            if now - self.last_log >= 1:
                self.last_log = now
                log(f"{self.name}: UDP loss {loss:.1%}, queue {delay/1000:.1f} ms, simulated target "
                    f"{self.target:.0f} kbps; pacing {self.rate * 8 / 1e6:.0f} Mbps for the stream's "
                    f"{self.stream_kbps(now):.0f} kbps")

    def pace(self, now):
        # The prerecorded encoder can't change its bitrate, so the target only sets the pace.
        self.tokens = min(65536, self.tokens + (now - self.refill) * self.rate)
        self.refill = now
        if self.tail and now >= self.tail[0]:
            _, seq, i, interval = self.tail
            self.tail = None
            if seq in self.buffer:
                self.counts["tail probes"] += 1
                self.repair(seq, i, now)
                interval = min(2 * interval, .250)
                self.tail = (now + interval, seq, i, interval)
        while self.tokens >= UDP_MTU and (self.repairs or self.pending):
            retry = bool(self.repairs)
            seq, i = self.repairs.popitem(last=False)[0] if retry else self.pending.popleft()
            if seq not in self.buffer:
                continue
            frame = self.buffer[seq]
            msg, flags, count = frame.msg, frame.flags, frame.count
            data = msg[i * UDP_CHUNK:(i + 1) * UDP_CHUNK]
            self.tokens -= UDP_MTU - UDP_CHUNK + len(data)
            now = time.monotonic()
            withheld = seq == self.abandon and i == 0
            if retry:
                flags |= gu.F_RETRANSMIT
                frame.last_repair[i] = now
                self.counts["withheld" if withheld else "retransmitted"] += 1
            else:
                frame.sent = i + 1
                if seq == self.msg_seq - 1 and i == count - 1:
                    interval = max(2 * self.srtt, .020)
                    self.tail = (now + interval, seq, i, interval)
                if seq == self.abandon and i == count - 1:
                    self.abandon_done = now
                if i == count - 1:
                    frame.done = now
            pt = gu.enc_fragment(flags, self.epoch, seq, len(msg), i, count, mono_us(), data)
            self.emit(pt, now, drop=withheld)
            if not retry and i == count - 1 and frame.on_sent:
                frame.on_sent(mono_us())
                frame.on_sent = None

    def poll(self):
        if self.failure:
            return
        now = time.monotonic()
        if self.close_reason:
            self.failure = f"UdpClose reason {self.close_reason}"
            return
        if self.dest is None:
            if self.answer is None:
                if now - self.offered >= UDP_ANSWER_TIMEOUT:
                    self.failure = f"no UdpAnswer within {UDP_ANSWER_TIMEOUT:.0f} s"
                return
            started, port = self.answer
            if not port:
                self.failure = "viewer declined"
                return
            self.dest = (self.peer[0], port, *self.peer[2:])
            self.deadline = started + gu.SETUP_TIMEOUT_MS / 1000
        if not self.up and now >= self.deadline:
            self.failure = "probe timed out after 3 s"
            return
        for _ in range(64):
            try:
                dg, src = self.inbox.get_nowait()
            except queue.Empty:
                break
            self.receive(dg, src, time.monotonic())
        now = time.monotonic()
        if self.up:
            if now >= self.die_at:
                if not self.cut:
                    self.cut = True
                    log(f"{self.name}: --udp-die-after stopping UDP output, host failure detection paused "
                        f"for {UDP_CUT_GRACE:.0f} s; expecting UdpClose(epoch {self.epoch}, reason 1) after 3 s")
                self.delayed.clear()
                if now >= self.die_at + UDP_CUT_GRACE:
                    self.warn(f"--udp-die-after: no UdpClose {UDP_CUT_GRACE:.0f} s after UDP stopped; expected "
                              f"reason 1 after 3 s without UDP")
                    self.failure = "simulated UDP outage"
            elif now - self.last_rx >= gu.DEAD_PATH_MS / 1000:
                self.failure = "no authenticated UDP for 3 s"
            self.expire(now)
            self.judge(now)
            self.summarize(now)
        if self.failure:
            return
        while self.delayed and self.delayed[0][0] <= now:
            _, dg, dest, copies = heapq.heappop(self.delayed)
            for _ in range(copies):
                self.sendto(dg, dest)
        self.challenge(now)
        if now >= self.next_probe and (self.up or self.setup_probes < gu.PROBE_SETUP_MAX):
            self.setup_probes += not self.up
            self.probe(now, self.dest)
            self.next_probe = now + (gu.PROBE_KEEPALIVE_MS if self.up else gu.PROBE_SETUP_MS) / 1000
        if self.up:
            self.pace(now)


def udp_selftest(check):
    """Loop a real UDP socket pair through the sender and a small, ordered viewer."""
    local = ("127.0.0.1", 0)
    args = argparse.Namespace(seed=1, udp_loss=5, udp_reorder=20, udp_dup=10, udp_block=False,
                              udp_abandon=False, udp_ignore_resync=False, udp_die_after=math.inf)
    listener = UdpListener(socket.AF_INET, local)
    with listener.sock, socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as viewer:
        viewer.bind(local)
        viewer.setblocking(False)
        udp = UdpVideo(listener, viewer.getsockname(), args)
        offer = gu.dec_udp_offer(udp.offer())
        check(gu.offer_acceptable(offer) and offer["max_datagram"] == 1200, "UDP offer")
        viewer.connect((local[0], offer["port"]))
        udp.answer = time.monotonic(), viewer.getsockname()[1]
        replay = gu.ReplayWindow()
        tx = packets = nbytes = 0
        arrivals, partial, delivered = [], {}, []
        whole = reordered = duplicate = repaired = False

        def send(pt):
            nonlocal tx
            viewer.send(gu.seal(offer["key_c2h"], offer["conn_id"], tx, pt))
            tx += 1

        def receive():
            nonlocal packets, nbytes, reordered, duplicate, repaired
            while True:
                try:
                    dg = viewer.recv(UDP_MTU + 1)
                except BlockingIOError:
                    return
                cid, seq, pt = gu.open_datagram(offer["key_h2c"], dg)
                assert cid == offer["conn_id"] and len(dg) <= UDP_MTU
                if not replay.check(seq):
                    duplicate = True
                    continue
                reordered |= replay.highest is not None and seq < replay.highest
                replay.update(seq)
                packets += 1
                nbytes += len(dg)
                kind, f = gu.dec_payload(pt, UDP_CHUNK, from_host=True)
                if kind == "probe":
                    if not f["ack"]:
                        send(gu.enc_probe(f["probe_id"], f["sent_us"], ack=True))
                    continue
                s, i, count = f["msg_seq"], f["frag_index"], f["frag_count"]
                assert f["epoch"] == 1
                assert f["flags"] & 10 == (gu.F_RESYNC if s == 0 else gu.F_INDEPENDENT if s == 6 else 0)
                repaired |= bool(f["flags"] & gu.F_RETRANSMIT)
                if s < len(delivered):
                    continue
                parts = partial.setdefault(s, [None] * count)
                parts[i] = f["data"]
                arrivals.append((mono_us() / 1000, s, i, count))
                while len(delivered) in partial and all(partial[len(delivered)]):
                    delivered.append(b"".join(partial.pop(len(delivered))))
                arrivals[:] = [a for a in arrivals if a[1] >= len(delivered)]

        def pump(done):
            nonlocal whole
            end = time.monotonic() + 1.5
            feedback_at = time.monotonic() + .010
            while not done() and not udp.failure and time.monotonic() < end:
                udp.poll()
                receive()
                if udp.up and time.monotonic() >= feedback_at:
                    nacks = gu.missing_ranges(arrivals, mono_us() / 1000, 2, len(delivered))
                    whole |= any(n == gu.WHOLE_MESSAGE for _, _, n in nacks)
                    send(gu.enc_feedback(1, len(delivered), replay.highest, packets, nbytes, 0, nacks))
                    feedback_at = time.monotonic() + .010
                time.sleep(.001)

        pump(lambda: udp.up)
        check(bool(udp.up), "UDP authenticated probe round trip")
        if not udp.up:
            return
        udp.next_probe = math.inf  # no keepalive Probe among the datagrams read below
        base = argparse.Namespace(w=640, h=360, codec=1, chroma=0)
        sharp = argparse.Namespace(w=640, h=360, codec=1, chroma=1)
        session = Session(viewer, "loopback", args, {"hevc444": sharp}, None, listener)
        tcp = []
        session.udp, session.hybrid, session.send_msg = udp, True, tcp.append
        session.video_path(base)
        configs = [b"\x03" + session.config_body(base), b"\x04" + session.config_body(sharp)]
        expected = []
        # However many setup Probes went out, seed 31 drops the first single-fragment frame entirely.
        # The sharp IDR must not be a resync point.
        udp.rng.seed(31)
        for i in range(12):
            flags = 1 if i == 0 else 5 if i == 6 else 0
            data = bytes([i]) * (100 if i == 0 else UDP_CHUNK * 9 + 100)
            expected.append(b"\x40" + struct.pack("<IQB", i, i, flags) + data)
            session.send_frame(i, i, flags, data, i, i, i)
        pump(lambda: not udp.buffer)
        check(tcp == configs + [gu.enc_video_path(1, 1, 0)] and delivered == expected and not udp.buffer,
              "UDP ordered hybrid stream intact after 5% loss and reordering, all messages acknowledged")
        check(whole and repaired and reordered and duplicate, "UDP whole NACK, retransmission, reordering and replay")

        # Lose the newest message completely. No later packet can reveal this hole.
        args.udp_loss = 100
        before = udp.packet
        udp.enqueue(b"\x40" + bytes(13), 0)
        pump(lambda: udp.packet >= before + 2)  # also lose the first tail probe
        args.udp_loss = args.udp_reorder = args.udp_dup = 0
        pump(lambda: not udp.buffer)
        check(delivered == expected + [b"\x40" + bytes(13)] and not udp.buffer and udp.packet >= before + 3,
              "UDP repeated tail probe recovers last message")

        # A new epoch keeps the path keys and datagram counters. Only frames use UDP.
        before = udp.packet
        args.udp_abandon = True
        check(session.video_path(base, switched=True) and tcp[-3:] == configs + [gu.enc_video_path(1, 2, 0)]
              and udp.packet == before and udp.msg_seq == 0, "TCP configs precede new epoch, packet numbers continue")
        session.timing = True
        session.send_frame(13, 13, 1, b"idr", 13, 13, 13)
        session.timing = False
        session.send_frame(14, 14, 0, bytes(UDP_CHUNK), 14, 14, 14)
        nack = [(1, 0, gu.WHOLE_MESSAGE)]

        def feedback(seq, epoch, next_seq=0, ranges=(), after=gu.NO_RESYNC):
            pt = gu.enc_feedback(epoch, next_seq, udp.packet - 1, packets, nbytes, 0, ranges, after)
            udp.receive(gu.seal(udp.rx, udp.cid, seq, pt), udp.dest, time.monotonic())

        feedback(tx + 1, 2, ranges=nack)
        check(not udp.repairs and tcp[-1][0] == gu.MSG_VIDEO_PATH, "no NACK for unsent data or premature FrameTiming")
        udp.poll()
        feedback(tx, 2, next_seq=2)
        feedback(tx + 2, 1, next_seq=2)
        check(len(udp.buffer) == 2 and tcp[-1][0] == 0x81, "ignore stale and old-epoch feedback, time last fragment")
        feedback(tx + 3, 2, ranges=nack)
        udp.poll()
        viewer.settimeout(.2)
        fragments = [gu.dec_fragment(gu.open_datagram(udp.tx, viewer.recv(UDP_MTU))[2], UDP_CHUNK)
                     for _ in range(3)]
        check([(f["msg_seq"], f["frag_index"], f["flags"]) for f in fragments] ==
              [(0, 0, gu.F_RESYNC), (1, 1, 0), (1, 1, gu.F_RETRANSMIT)] and
              gu.abandoned([(0, 1, 1, 2)], 50, 2, 1) == [1], "forced abandonment suppresses first fragment and repair")
        feedback(tx + 4, 2, 2, after=1)
        check(session.video_path(base), "resync_after requests the next base IDR")
        check(udp.verdicts[-1].startswith("PASS --udp-abandon"), "--udp-abandon passes a viewer that asks for resync")
        session.send_frame(15, 15, 1, b"idr", 15, 15, 15)
        feedback(tx + 5, 2, 2, after=1)
        check(not session.video_path(base), "coalesce resync requests")
        udp.poll()  # send it: retention counts from the last fragment's first send
        viewer.recv(UDP_MTU)
        udp.expire(time.monotonic() + 2)
        check(udp.need_resync, "evicting an unacknowledged base frame requests resync")
        udp.need_resync = False
        udp.enqueue(b"\x40" + bytes(13), gu.F_INDEPENDENT)
        udp.expire(time.monotonic() + 2)
        check(not udp.need_resync, "losing an independent frame does not force resync")

        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as other:
            other.bind(local)
            other.settimeout(.2)
            old = udp.dest
            def roam(seq, pt):
                udp.receive(gu.seal(udp.rx, udp.cid, seq, pt), other.getsockname(), time.monotonic())
            roam(tx + 6, gu.enc_probe(100, 123))
            challenge = gu.dec_probe(gu.open_datagram(udp.tx, other.recv(UDP_MTU))[2])
            check(not challenge["ack"] and udp.dest == old, "roaming candidate receives only a challenge")
            roam(tx + 7, gu.enc_probe(challenge["probe_id"], challenge["sent_us"], ack=True))
            check(udp.dest == other.getsockname(), "matching ProbeAck validates rebinding")

        check(not udp.on_close(3, gu.CLOSE_SILENT, time.monotonic()) and udp.close_reason is None,
              "ignore UdpClose for an epoch the path never carried")
        udp.die_at = time.monotonic() - 3
        udp.poll()
        check(not udp.failure, "--udp-die-after pauses the host's own failure detection")
        check(udp.on_close(1, gu.CLOSE_SILENT, time.monotonic()) and udp.verdicts[-1].startswith("PASS --udp-die-after"),
              "UdpClose reason 1 after the cut passes, even crossing a later epoch")
        udp.poll()
        session.video_path(base)
        session.send_frame(13, 13, 1, b"idr", 13, 13, 13)
        check(tcp[-4:] == [gu.enc_video_path(0, 2, 0)] + configs + [b"\x40" + struct.pack("<IQB", 13, 13, 1) + b"idr"],
              "UdpClose switches back to TCP with both configs and keyframe")
        args.udp_block = True
        for delay in (10, 30, 90):
            check(delay - 1 < session.retry_at - time.monotonic() <= delay, f"UDP retry scheduled in {delay} s")
            session.retry_at = time.monotonic()
            session.video_path(base)
            retry = session.udp
            check(retry.cid != udp.cid and retry.tx != udp.tx and retry.rx != udp.rx and retry.packet == 0,
                  "fresh offer and keys on retry")
            retry.up = time.monotonic()
            session.video_path(base)
            check(retry.epoch == session.epoch == session.retries + 2, "epochs continue across retries")
            retry.on_close(retry.epoch, gu.CLOSE_SILENT, time.monotonic())
            retry.poll()
            session.video_path(base)
            check(tcp[-3:] == [gu.enc_video_path(0, session.epoch, 0)] + configs, "UdpClose ends path")
            udp = retry
        check(session.retry_at == math.inf and not listener.clients, "no fourth retry")
        session.retry_at = time.monotonic()
        session.video_path(base)
        session.udp.offered -= UDP_ANSWER_TIMEOUT
        session.udp.poll()
        session.video_path(base)
        check(session.udp is None and tcp[-1] == gu.enc_video_path(0, 0, 0) and session.retry_at == math.inf,
              "no UdpAnswer within 5 s: drop the offer and end the path with VideoPath(0, 0, 0)")
        sent = len(tcp)
        session.on_udp_close(gu.enc_udp_close(0, gu.CLOSE_SILENT))
        check(len(tcp) == sent and session.udp is None, "ignore UdpClose without a path")

        def fresh():
            v = UdpVideo(listener, viewer.getsockname(), args)
            v.up = v.last_rx = v.progress = time.monotonic()
            v.srtt = .001
            v.start_epoch(1)
            return v

        v = fresh()
        v.dest = viewer.getsockname()
        probes = []
        v.probe = lambda now, dest: probes.append(now)
        for i in range(281):
            src = ("127.0.0.1", 30000 + i % 2)
            v.receive(gu.seal(v.rx, v.cid, i, gu.enc_probe(i, 0)), src, i * .005)
        check(len(probes) == 51 and probes[0] == 0 and probes[-1] >= 1.23,
              "alternating UDP candidates share the fast probes and backoff")
        v.close()

        def acknowledge(v, next_seq, after=gu.NO_RESYNC):
            pt = gu.enc_feedback(v.epoch, next_seq, 0, 0, 0, 0, [], after)
            v.feedback(gu.dec_payload(pt, UDP_CHUNK, from_host=False)[1], time.monotonic())

        key, delta = (b"\x40" + bytes(13), gu.F_RESYNC), (b"\x40" + bytes(13), 0)
        args.udp_block, args.udp_abandon = False, False
        v = fresh()
        start, resyncs = time.monotonic(), 0
        for k in range(180):  # 3 s at 60 fps from a viewer that never acknowledges
            now = start + k / 60
            resyncs += v.need_resync
            v.enqueue(*(key if v.need_resync else delta))
            v.buffer[v.msg_seq - 1].done = now
            v.expire(now)
        check(resyncs == 3, "expiring unacknowledged messages requests one resync point a second, not a storm")
        v.close()

        def fb(v, high, rx, now):
            pt = gu.enc_feedback(v.epoch, v.msg_seq, high, rx, 0, 0, [])
            v.feedback(gu.dec_payload(pt, UDP_CHUNK, from_host=False)[1], now)

        args.udp_block = True  # emit numbers and records datagrams without sending them
        for lossless in (False, True):
            v = fresh()
            t0 = time.monotonic()
            for k in range(2000):  # 1 s at 2,000 datagrams/s (about 20 Mbps)
                v.emit(b"x", t0 + k / 2000)
            fb(v, 1900 if lossless else 100, 1901 if lossless else 101, t0 + 1)
            check(bool(v.failure) != lossless, "a lossless path at 2,000 datagrams/s with Feedback 50 ms behind doesn't fall back" if lossless else "a blackhole at 2,000 datagrams/s falls back within 1 s")
            v.close()
        v = fresh()
        t0, before = time.monotonic(), v.target
        v.emit(b"x", t0)
        fb(v, 0, 1, t0 + .01)
        for k in range(1, 4):  # an idle screen's keepalives, one of four lost
            v.emit(b"x", t0 + .5 * k)
        fb(v, 3, 3, t0 + 2.1)
        check(v.target == before and not v.failure, "one lost keepalive in a sparse window doesn't lower the bitrate")
        v.close()
        for lost, want in (((20, 25), 1), (tuple(range(20, 26)), .8)):
            v = fresh()
            t0, before, sent, rx = time.monotonic(), v.target, 0, 0
            for k in range(17 * 4):  # 4 s of a light stream, 17 datagrams/s
                now = t0 + k / 17
                v.emit(b"x", now)
                rx += k not in lost
                if k % 4 == 3:  # Feedback about every 235 ms
                    fb(v, k, rx, now + .001)
            check(abs(v.target - want * before) < 1,
                  "two lost datagrams on a light stream are no evidence of congestion: no decrease" if want == 1 else
                  f"six lost in a row on a light stream cost one decrease, not a run of them ({before:.0f} -> {v.target:.0f} kbps)")
            v.close()
        # §9.8: steady 2% random loss on an 8 Mbps stream (100-datagram windows) isn't congestion.
        v = fresh()
        v.set_rate(8000)
        rng, t0, high, rx, total, steps = random.Random(157), time.monotonic(), 0, 0, 0, 0
        carry = 0.0
        for step in range(3000):  # 30 s, Feedback every 10 ms, datagrams at the target's rate
            carry += v.target * 1000 / 9600 / 100
            n = int(carry)
            carry -= n
            high += n
            rx += sum(rng.random() >= .02 for _ in range(n))
            fb(v, high, rx, t0 + step / 100)
            total += v.target
            steps += 1
        check(total / steps >= .9 * v.ceiling, f"steady 2% random loss keeps the bitrate near the ceiling "
              f"({total / steps / v.ceiling:.0%} of it on average)")
        v.close()
        args.udp_block = False
        v = fresh()
        v.target = 2000
        slow = v.rate
        v.enqueue(bytes(25_000_000 // 8), 0)
        check(slow == 1e6 and abs(v.rate - 12.5e6) < 1e3, "pace for the stream's real bitrate above the simulated target")
        v.close()

        args.udp_abandon = True
        v = fresh()
        v.enqueue(*key)
        v.enqueue(*delta)
        acknowledge(v, 2)
        check(v.verdicts[-1].startswith("WARN --udp-abandon: viewer skipped"), "--udp-abandon warns of a skip without resync")
        v.start_epoch(2)
        v.enqueue(*key)
        v.enqueue(*delta)
        v.abandon_done = time.monotonic() - UDP_ABANDON_VERDICT
        v.judge(time.monotonic())
        check(v.verdicts[-1].startswith("WARN --udp-abandon: nothing acknowledged"), "--udp-abandon warns if never abandoned")
        v.close()

        args.udp_ignore_resync = True
        v, w = fresh(), fresh()
        for x in (v, w):
            x.enqueue(*key)
            x.enqueue(*delta)
            acknowledge(x, 2, after=1)
        v.enqueue(*key)
        check(v.ignore_from and not v.need_resync and v.buffer[2].flags == 0, "--udp-ignore-resync sends no resync point")
        v.ignore_from -= 2
        check(v.on_close(1, gu.CLOSE_NO_RESYNC, time.monotonic()) and v.verdicts[-1].startswith("PASS --udp-ignore"),
              "--udp-ignore-resync passes UdpClose reason 2")
        w.ignore_from -= UDP_RESYNC_CLOSE
        w.judge(time.monotonic())
        check(w.verdicts[-1].startswith("WARN --udp-ignore") and w.need_resync and not w.ignore_from,
              "--udp-ignore-resync warns without UdpClose, then sends a resync point")
        args.udp_ignore_resync = args.udp_abandon = False
        v.close()
        w.close()

        cut = fresh()
        cut.answer = time.monotonic(), viewer.getsockname()[1]
        cut.die_at = time.monotonic() - UDP_CUT_GRACE
        cut.poll()
        check(cut.failure == "simulated UDP outage" and cut.verdicts[-1].startswith("WARN --udp-die-after"),
              "--udp-die-after warns when the viewer never sends UdpClose")
        cut.close()
        args.udp_block = True
        blocked = UdpVideo(listener, viewer.getsockname(), args)
        blocked.answer = time.monotonic(), viewer.getsockname()[1]
        blocked.poll()
        blocked.deadline = time.monotonic()
        blocked.poll()
        check(blocked.failure and not blocked.up and not select.select([viewer], [], [], .01)[0],
              "blocked UDP probe times out on TCP")
        blocked.close()


# Transfers that a lost connection cut short (§6.9): "out", "in", "finished", and "next", the next id. The mock has one
# viewer at a time. "dropped": --file-drop-after was used.
KEPT = {}


class Session:
    deadline = None

    def __init__(self, sock, addr, args, streams, trust, listener=None):
        self.listener = listener
        self.udp = None
        self.epoch = self.retries = self.kbps = 0
        self.retry_at = math.inf
        self.sock, self.addr, self.args, self.streams = sock, addr, args, streams
        self.trust = trust
        self.lock = threading.Lock()
        self.send_ctr = 0
        self.recv_ctr = 0
        self.alive = True
        self.restart = threading.Event()
        self.switch_to = None
        self.stats = {"frames": 0, "bytes": 0, "audio_frames": 0}
        self.clip_seq = 0
        self.clip_privacy = False
        self.clipboard = False
        self.clip_on = False  # §5 ClipboardSwitch
        self.audio_enabled = True
        self.audio_need_config = True
        self.audio_opus = False
        self.files = False
        self.fcond = threading.Condition()
        self.fout = None  # outgoing transfer state (dict)
        self.finc = None  # incoming transfer state (dict)
        self.next_tid = KEPT.get("next", HOST_ID_BIT | 1)
        self.things = {}  # §15: id -> path
        self.puts = {}  # transfer id -> folder
        self.file_clip_ok = False  # §6.7 negotiated
        self.clip_id = 0
        self.file_clips = collections.OrderedDict()  # clip id -> dict(paths, items: None until listed)
        self.fetches = {}  # fetch id -> dict(acked, over)
        self.timing = False
        self.max_streams = 0  # §13: extra streams this session may have; 0 = not negotiated
        self.extras = {}  # §13: number -> ExtraStream
        self.hybrid = self.paused = False
        self.pointer_on = 0  # §13: the stream whose display the pointer is on

    def recv_exact(self, n):
        return gn.recv_exact(self.sock, n, self.deadline)

    def send_msg(self, pt):
        with self.lock:
            nonce = gn.nonce_bytes(self.send_ctr)
            self.send_ctr += 1
            ct = self.s2c.encrypt(nonce, pt, b"")
            self.sock.sendall(struct.pack("<I", len(ct)) + ct)

    def recv_msg(self, max_record=32 << 20):
        (n,) = struct.unpack("<I", self.recv_exact(4))
        if not (17 <= n <= max_record):
            raise ValueError(f"bad record length {n}")
        ct = self.recv_exact(n)
        nonce = gn.nonce_bytes(self.recv_ctr)
        pt = self.c2s.decrypt(nonce, ct, b"")  # raises InvalidTag on failure
        self.recv_ctr += 1
        return pt

    def drain(self):
        """Half-close and read briefly, as the real hosts do: closing with the viewer's hello unread
        resets the connection, and macOS then drops the AuthResult before the viewer reads it."""
        try:
            self.sock.shutdown(socket.SHUT_WR)
            until = time.monotonic() + 0.5
            while (left := until - time.monotonic()) > 0:
                self.sock.settimeout(left)
                if not self.sock.recv(4096):
                    break
        except OSError:
            pass

    def handshake(self):
        """Session handshake + auth phase (docs/PROTOCOL.md §1–2). Returns the ClientHello plaintext,
        or None if the viewer was rejected / the pairing failed."""
        hello = None
        try:
            with gn.pre_auth(self):
                hello = self._handshake()
                return hello
        finally:
            if hello is None:
                self.s2c = self.c2s = None

    def _handshake(self):
        auth_deadline = self.deadline
        self.deadline = min(auth_deadline, time.monotonic() + 2.5)
        magic = self.recv_exact(4)
        if magic == gn.MAGIC_V1:
            self.recv_exact(50)
            self.sock.sendall(gn.MAGIC_V1 + struct.pack("<H", 2) + bytes(64))
            log(f"{self.addr}: Glide v1 viewer (password protocol) -> told 'unsupported version 2'")
            return None
        if magic != gn.MAGIC_V2:
            raise ValueError(f"bad magic {magic!r}")
        preamble = magic + self.recv_exact(gn.CLIENT_PREAMBLE_LEN - 4)
        n_h = os.urandom(32)

        # Identity proofs (§2.8). A learns, B is proposed.
        identity = getattr(self.args, "identity", None)
        if identity:
            import glide_identity as gi
        offered = 0

        def admission():
            nonlocal offered
            # The first-flight limit ends after the trial, even on revision 3.
            self.deadline = auth_deadline
            if identity:
                revision = min(int.from_bytes(preamble[4:6], "little"), gn.HFS_VERSION)
                offered = gi.host_flags(identity, revision, self.trust.window_open())
                return gn.ST_OK, offered
            return gn.ST_OK, gn.HOST_FLAG_PAIRING_OPEN if self.trust.window_open() else 0

        hs = gn.host_response(self.trust.key, preamble, self.recv_exact, self.sock.sendall, admission, n_h)
        if hs is None:
            log(f"{self.addr}: handshake offer refused")
            return None
        sent = time.monotonic()
        try:
            msg3 = gn.read_frame(self.recv_exact)
        except EOFError:
            log(f"{self.addr}: viewer hung up after msg2 (it has a different host key pinned?)")
            raise
        rtt_ms = (time.monotonic() - sent) * 1000
        vflags, n_v, name = gn.parse_msg3_payload(hs.read_message(msg3))
        vkey = hs.rs
        send, recv = hs.split()
        self.s2c, self.c2s = ChaCha20Poly1305(send.k), ChaCha20Poly1305(recv.k)
        fp = gn.fingerprint(vkey)

        def reject(code, why):
            log(f"{self.addr}: {why} -> AuthResult {code}")
            self.send_msg(bytes([gn.MSG_AUTH_RESULT, code]))
            self.drain()
            return None

        version = gn.HFS_VERSION if hs.hfs else gn.LEGACY_VERSION
        both = identity and gi.negotiated(version, offered, vflags)

        def read_phase(phase):
            recv.n = self.recv_ctr
            msg = gi.read(self.recv_exact, recv, phase, announced=both)
            self.recv_ctr = recv.n
            return msg

        def viewer_proof(entry):
            transcript = gi.Transcript(hs.handshake_hash(), vkey, self.trust.pub)
            first = read_phase("proof")
            shown = transcript.check("viewer", first, identity, entry)
            viewer_hash = gi.digest(first[2:2 + gi.PUBLIC])
            return shown, transcript, viewer_hash

        if vflags & gn.VIEWER_FLAG_PAIR_REQUEST:
            if not self.trust.window_open():
                return reject(gn.AUTH_PAIRING_CLOSED, f"viewer {name!r} ({fp}) asked to pair; window closed")
            if self.trust.pairing_busy:
                return reject(gn.AUTH_BUSY, "another pairing is in progress")
            self.trust.pairing_busy = True
            try:
                code = gn.sas_code(hs.handshake_hash(), n_v, n_h)
                log(f"{self.addr}: PAIRING with {name!r} ({fp}) — code {gn.sas_text(code)}")
                self.send_msg(bytes([gn.MSG_PAIR_REVEAL]) + n_h)
                self.deadline = time.monotonic() + 60
                if not gn.parse_pair_confirm(self.recv_msg(gn.PAIR_CONFIRM_MAX_RECORD)):
                    log(f"{self.addr}: the viewer declined the code")
                    return None
                if not self.trust.confirm(code, name):
                    return reject(gn.AUTH_DECLINED, "declined on the (mock) Mac")
                if both:
                    try:
                        shown, transcript, viewer_hash = viewer_proof(None)
                        reply = transcript.make("host", self.trust.signer, gi.R, viewer_hash)
                    except gi.Refusal:
                        return reject(gn.AUTH_DECLINED, "invalid pairing proof")
                if time.monotonic() >= self.deadline:
                    return reject(gn.AUTH_TIMEOUT, "pairing timed out")
                if identity:
                    self.trust.add(name, vkey, shown if both else None)
                else:
                    self.trust.add(name, vkey)
                    log(f"{self.addr}: paired {name!r} ({fp}); saved to {self.args.paired_file}")
                self.send_msg(bytes([gn.MSG_AUTH_RESULT, gn.AUTH_OK]))
                if both:
                    self.send_msg(reply)
            finally:
                self.trust.pairing_busy = False
            self.deadline = time.monotonic() + 5
        elif not self.trust.is_paired(vkey):
            return reject(gn.AUTH_UNKNOWN_VIEWER, f"unknown viewer {name!r} ({fp})")
        elif identity:
            try:
                shown = None
                if both:
                    shown, transcript, viewer_hash = viewer_proof(self.trust.entries.get(vkey))
                with self.trust.lock:
                    if time.monotonic() >= self.deadline:
                        raise TimeoutError("authentication timed out")
                    self.trust.entries[vkey] = gi.judge(identity, self.trust.entries.get(vkey), shown)
            except gi.Refusal:
                return reject(gi.REFUSED if both else gn.AUTH_UNKNOWN_VIEWER, "identity refused")
            if both:
                self.send_msg(transcript.make("host", self.trust.signer, gi.R if identity == "B" else 0, viewer_hash))
        hello = read_phase("hello") if identity else self.recv_msg(64 * 1024)
        log(f"{self.addr}: viewer {name!r} ({fp}) authenticated, session v{version}, msg2 RTT {rtt_ms:.1f} ms")
        return hello

    def pick_stream(self, caps, mode):
        if mode == 1 and caps & 2 and "hevc444" in self.streams:
            return self.streams["hevc444"]
        if caps & 1 and "hevc" in self.streams:
            return self.streams["hevc"]
        if caps & 4 and "h264" in self.streams:
            return self.streams["h264"]
        raise ValueError(f"no stream for caps={caps:#x}")

    def config_body(self, st):
        return struct.pack("<HHBBBf", st.w, st.h, st.codec, st.chroma, 0, 2.0)

    def send_cursor(self):
        # A white arrow with a black border in 24x24, hotspot at its tip.
        w = h = 24
        rows = ("X", "XX", "X.X", "X..X", "X...X", "X....X", "X.....X", "X......X", "X.......X", "X........X",
                "X.........X", "X......XXXXX", "X...X..X", "X..XX..X", "X.X  X..X", "XX   X..X", "X     X..X",
                "      X..X", "       XX")
        colors = {"X": bytes([0, 0, 0, 255]), ".": bytes([255, 255, 255, 255]), " ": bytes(4)}
        px = b"".join(colors[c] for y in range(h) for c in (rows[y] if y < len(rows) else "").ljust(w))
        self.send_msg(bytes([0x42]) + struct.pack("<IHHHH", 1, w, h, 0, 0) + px)
        self.send_msg(bytes([0x41]) + struct.pack("<ffB", 0.5, 0.5, 1))

    def run(self):
        try:
            self.sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            if self.args.v1_host:
                self.recv_exact(54)  # an old v1 host: wrong magic -> close without a word
                log(f"{self.addr}: --v1-host: closing like a v1 host would")
                return
            hello = self.handshake()
            if hello is None:
                return
            if hello[0] == 0xF6 and getattr(self.args, "identity", None):
                self.send_msg(files_result(0, 1, "off"))
                return
            if hello[0] != 0x01:
                raise ValueError("first message is not ClientHello")
            ver, caps, vw, vh, mode, maxfps = struct.unpack("<HIHHBB", hello[1:13])
            (nl,) = struct.unpack("<H", hello[13:15])
            name = hello[15:15 + nl].decode()
            log(f"{self.addr}: ClientHello v{ver} caps={caps:#05b} view={vw}x{vh} mode={mode} max_fps={maxfps} name={name!r}")
            self.hybrid = mode == 2 and bool(caps & 2) and "hevc444" in self.streams and "hevc" in self.streams
            if self.args.latency_pattern:
                self.hybrid = False
                pw, ph = (int(v) for v in self.args.pattern_size.split("x"))
                st = argparse.Namespace(w=pw, h=ph, codec=1, chroma=0, path="latency-pattern (live)")
            else:
                st = self.streams["hevc"] if self.hybrid else self.pick_stream(caps, mode)
            self.caps, self.current = caps, st
            host = self.args.name.encode()
            self.send_msg(bytes([0x02]) + struct.pack("<H", 2) + struct.pack("<H", len(host)) + host + self.config_body(st))
            if self.args.host_type != "none":  # none = a host before 0.9.6
                self.send_msg(host_type(HOST_TYPES[self.args.host_type]))
            if self.args.away:
                self.send_msg(glide_away.enc_handover({"none": 0, "off": 2}.get(self.args.away, 1), self.args.away))
            if self.args.lock_on_key:
                self.send_msg(host_state(SCREEN_DESKTOP, ACCESS_SHOWN | ACCESS_INPUT))
            if self.args.glide_version:
                self.send_msg(glide_update.host_app(glide_update.HOW[self.args.updated_by], self.args.glide_version))
            if self.hybrid:
                sharp = self.streams["hevc444"]
                self.sharp_idrs = [au for au, k in sharp.aus if k]
                self.send_msg(bytes([0x04]) + self.config_body(sharp))  # SharpLayerConfig
                log(f"{self.addr}: hybrid mode: base {os.path.basename(st.path)} + sharp IDRs from "
                    f"{os.path.basename(sharp.path)} ({len(self.sharp_idrs)} IDRs), period {self.args.hybrid_period} frames")
            if caps & (CAP_CLIPBOARD | CAP_CLIPBOARD_SWITCH):
                self.clipboard = True
                self.clip_on = bool(caps & CAP_CLIPBOARD)
                self.clip_privacy = bool(caps & CAP_CLIPBOARD_PRIVACY)
                self.send_msg(clip_caps(self.args.clip_formats | (4 if self.clip_privacy else 0) | (8 if caps & CAP_CLIPBOARD_SWITCH else 0), self.args.clip_max_bytes))
                log(f"{self.addr}: clipboard sync negotiated (sent ClipboardCaps{', privacy' if self.clip_privacy else ''})")
                if self.args.clip_text is not None or self.args.clip_png or self.args.clip_clear:
                    threading.Thread(target=self.clip_push_loop, daemon=True).start()
            if caps & CAP_FILES and not self.args.no_files:
                self.files = True
                self.file_clip_ok = bool(caps & CAP_FILE_CLIP and caps & CAP_CLIPBOARD) and not self.args.no_file_clip
                self.send_msg(file_caps(3 | (FILE_CAPS_CLIP if self.file_clip_ok else 0) | (FILE_CAPS_RESUME if self.args.file_resume else 0)
                                        | (FILE_CAPS_FOLDERS if self.args.folders else 0),
                                        self.args.file_max_total, self.args.file_max_files))
                log(f"{self.addr}: file transfer negotiated (sent FileCaps); receiving into {self.args.file_recv}")
                if self.args.file_copy and self.file_clip_ok:
                    log(f"{self.addr}: pasting copied files negotiated (FileCaps bit 2)")
                    threading.Thread(target=self.file_copy_later, daemon=True).start()
                if self.args.file_send:
                    threading.Thread(target=self.file_send_later, args=(self.args.file_send,), daemon=True).start()
                if self.args.file_evil:
                    threading.Thread(target=self.file_evil, daemon=True).start()
            if caps & CAP_INPUT_EXT:
                pointers = 0 if self.args.no_pen or not caps & gpads.CAP_POINTER_INPUT else gpads.INPUT_CAPS_TOUCH | gpads.INPUT_CAPS_PEN
                self.send_msg(input_caps(INPUT_CAPS_SCROLL | INPUT_CAPS_RELATIVE | INPUT_CAPS_LOCKS | INPUT_CAPS_CONSUMER | (0 if self.args.no_text else INPUT_CAPS_TEXT) | pointers))
                log(f"{self.addr}: input extensions negotiated (sent InputCaps)")
            if caps & glide_power.CAP_POWER and (self.args.card or self.args.power or self.args.privacy):
                cards = [glide_power.card(f"02:00:5e:10:20:{i:02x}", ip) for i, ip in enumerate(self.args.card or [])]
                self.send_msg(glide_power.power_caps(self.args.power, self.args.power_flags, self.args.privacy, cards))
                log(f"{self.addr}: network cards sent (PowerCaps)")
            if caps & gpads.CAP_GAMEPADS:
                self.send_msg(gpads.pad_caps(self.args.pad_status, *((0, 0) if self.args.pad_status else (4, gpads.PAD_RUMBLE))))
                log(f"{self.addr}: game controllers negotiated (sent PadCaps)")
            # DisplayInfo (§3.3): pretend the Mac runs 1920x1080 Retina under "automatic".
            self.display_pref = 0
            self.window_mode = None
            self.window_token = None
            self.window_failure = self.args.display_match_failure
            self.late_replies = []
            self.send_display_info()
            self.matches_window = (caps & CAP_DISPLAY_MATCH and caps & CAP_DISPLAYS and self.args.host_type == "mac"
                                   and not self.args.no_display_match)
            if caps & CAP_DISPLAYS:
                self.mock_displays = [BUILTIN, DELL_A, DELL_B, VIRTUAL][:max(1, min(self.args.displays, 4))]
                self.streamed, self.selected = BUILTIN["id"], 0
                if caps & gs.CAP_STREAMS and self.args.max_streams and not self.args.latency_pattern:
                    self.max_streams = self.args.max_streams
                    self.send_msg(gs.caps(self.max_streams))
                    log(f"{self.addr}: every display at once negotiated (caps bit 29): up to {self.max_streams} extra streams")
                self.send_display_list()
                log(f"{self.addr}: display selection negotiated (caps bit 13): {len(self.mock_displays)} displays")
                if self.args.display_unplug_after > 0:
                    threading.Thread(target=self.display_hotplug_loop, daemon=True).start()
            if self.listener and caps & gu.CAP_UDP_VIDEO and not ipaddress.ip_address(self.sock.getpeername()[0]).is_loopback:
                self.offer_udp()
            self.send_cursor()
            if self.args.latency_pattern:
                t = threading.Thread(target=self.pattern_loop, args=(st,), daemon=True)
            else:
                t = threading.Thread(target=self.video_loop, args=(st,), daemon=True)
            t.start()
            if caps & (1 << 27):
                log(f"{self.addr}: the viewer has a microphone (caps bit 27); this host takes none")
            if self.args.opus and caps & (1 << 10):
                self.send_msg(bytes([0xE0]) + struct.pack("<I", 1))  # SoundCaps: Opus, no microphone
                self.audio_opus = self.args.opus == "only"
                log(f"{self.addr}: sound as Opus negotiated (sent SoundCaps)")
            if caps & (1 << 9) and not self.args.no_audio:
                threading.Thread(target=self.audio_loop, daemon=True).start()
            self.input_loop()
        except (EOFError, ConnectionError, OSError) as e:
            log(f"{self.addr}: disconnected ({e})")
        except Exception as e:
            log(f"{self.addr}: error: {type(e).__name__}: {e}")
        finally:
            self.alive = False
            for x in list(self.extras.values()):
                x.alive = False
            if self.udp:
                self.udp.close()
            try:
                self.sock.close()
            except OSError:
                pass
            extra = ""
            if "sharp" in self.stats or "rect_frames" in self.stats:
                extra = f" (sharp {self.stats.get('sharp', 0)}, rect frames {self.stats.get('rect_frames', 0)})"
            if self.stats["audio_frames"]:
                extra += f", {self.stats['audio_frames']} audio frames"
            log(f"{self.addr}: session ended; sent {self.stats['frames']} frames{extra}, {self.stats['bytes'] / 1e6:.1f} MB")

    def on_udp_close(self, m):
        try:
            close = gu.dec_udp_close(m)
        except gu.DecodeError:
            # §9.7: any reason is a close; a newer viewer's new reason must not end the session.
            if len(m) != 4:
                raise
            _, epoch, reason = struct.unpack("<BHB", m)
            close = {"epoch": epoch, "reason": reason}
        udp = self.udp
        if udp:
            udp.on_close(close["epoch"], close["reason"], time.monotonic())
        else:
            # §9.7: a close that crossed the end of a path must not start an exchange of errors.
            log(f"{self.addr}: UdpClose epoch {close['epoch']}, reason {close['reason']} ignored, no UDP path")

    def offer_udp(self):
        self.retry_at = math.inf
        self.udp = UdpVideo(self.listener, self.sock.getpeername(), self.args, self.sock.getsockname()[0])
        self.udp.set_rate(self.kbps)
        self.send_msg(self.udp.offer())
        log(f"{self.addr}: UdpOffer port {self.listener.port}, attempt {self.retries + 1}")

    def video_path(self, st, switched=False):
        """Serialize TCP configs and path changes with the frames at a frame boundary."""
        if time.monotonic() >= self.retry_at:
            self.offer_udp()
        udp = self.udp
        # Allow room for both the sharp and base frame in a hybrid iteration.
        if udp and udp.up and not udp.failure:
            switched |= not udp.epoch or udp.msg_seq >= 0xfffffffe
            if switched and self.epoch == 0xffff:
                udp.failure = "epoch space exhausted"
        if udp and udp.failure:
            log(f"{self.addr}: {udp.failure}, {'falling back to' if udp.epoch else 'staying on'} TCP")
            udp.close()
            self.udp = None
            if self.retries < 3 and self.epoch < 0xffff:
                delay = (10, 30, 90)[self.retries]
                self.retry_at = time.monotonic() + delay
                self.retries += 1
                log(f"{self.addr}: retry UDP in {delay} s")
            if udp.epoch:
                self.send_msg(gu.enc_video_path(gu.PATH_TCP, self.epoch, 0))
                log(f"{self.addr}: VideoPath(0) epoch {self.epoch}")
                switched = True
            elif not udp.answer or udp.answer[1]:
                # §9.7: the viewer may hold state for a path that never carried an epoch.
                self.send_msg(gu.enc_video_path(gu.PATH_TCP, 0, 0))
                log(f"{self.addr}: VideoPath(0) epoch 0 (the path carried no epoch)")
            udp = None
        if switched:
            self.send_msg(b"\x03" + self.config_body(st))
            if self.hybrid:
                self.send_msg(b"\x04" + self.config_body(self.streams["hevc444"]))
            if udp and udp.up:
                self.epoch += 1
                udp.start_epoch(self.epoch)
                self.send_msg(gu.enc_video_path(gu.PATH_UDP, self.epoch, 0))
                log(f"{self.addr}: VideoPath(1) epoch {self.epoch}")
        return switched or bool(udp and udp.need_resync)

    def wait_frame(self, due):
        # Service the UDP path during the frame interval and pause playback under backpressure.
        while self.alive:
            udp = self.udp
            if udp:
                udp.poll()
            delay = due - time.monotonic()
            if not udp or udp.failure:
                if delay > 0 and not udp:
                    time.sleep(delay)
                return
            queued = (len(udp.pending) + len(udp.repairs)) * UDP_MTU
            if delay <= 0 and queued <= min(.05 * udp.rate, 2 << 20):
                return
            time.sleep(min(.001, delay) if delay > 0 else .001)

    def video_loop(self, st):
        period = 1.0 / self.args.fps
        idx, frame_id = 0, 0
        nxt = time.monotonic()
        self.first_picture_at = nxt + getattr(self.args, "first_picture_after", 0)
        last_switch = time.monotonic()
        try:
            while self.alive:
                if self.paused or time.monotonic() < self.first_picture_at:  # §13 StreamClose(0)
                    nxt = time.monotonic() + .02
                    self.wait_frame(nxt)
                    continue
                if self.args.switch_every and time.monotonic() - last_switch > self.args.switch_every:
                    last_switch = time.monotonic()
                    opts = [s for k, s in self.streams.items() if s is not st and (
                        (s.codec == 1 and s.chroma == 0 and self.caps & 1) or
                        (s.codec == 1 and s.chroma == 1 and self.caps & 2) or
                        (s.codec == 2 and self.caps & 4))]
                    if opts:
                        self.switch_to = opts[0]
                switched = self.switch_to is not None
                if switched:
                    st, self.switch_to = self.switch_to, None
                    self.current = st
                reset = self.video_path(st, switched) or self.restart.is_set()
                if reset:
                    self.restart.clear()
                    idx = next((i for i, (_, key) in enumerate(st.aus) if key), 0)
                data, key = st.aus[idx]
                flags, rects = (1 if key else 0), b""
                if getattr(self, "hybrid", False):
                    # Cycle: 2/3 full base frames ("moving"), then one sharp 4:4:4 IDR ("settled"),
                    # then base frames limited to small rects (blinking caret / clock).
                    P = self.args.hybrid_period
                    c = frame_id % P
                    if not reset and c == (2 * P) // 3:
                        sd = self.sharp_idrs[(frame_id // P) % len(self.sharp_idrs)]
                        cap = mono_us()
                        self.send_frame(frame_id, cap, 1 | 4, sd, cap, cap, cap)
                        self.stats["frames"] += 1
                        self.stats["sharp"] = self.stats.get("sharp", 0) + 1
                        self.stats["bytes"] += len(sd)
                        frame_id += 1
                        c += 1
                    if c > (2 * P) // 3 and not key:
                        w, h = st.w, st.h
                        rs = [(64, 64, 256, 64), (w - 320, h - 96, 256, 64)]
                        if c % 2:
                            rs.append((w // 2 - 16, h // 2 - 32, 32, 64))
                        flags |= 8
                        rects = struct.pack("<H", len(rs)) + b"".join(struct.pack("<HHHH", *r) for r in rs)
                        self.stats["rect_frames"] = self.stats.get("rect_frames", 0) + 1
                cap = mono_us()
                self.send_frame(frame_id, cap, flags, rects + data, cap, cap, cap)
                self.stats["frames"] += 1
                self.stats["bytes"] += len(data)
                frame_id += 1
                idx = (idx + 1) % len(st.aus)
                nxt = max(nxt + period, time.monotonic())
                self.wait_frame(nxt)
        except (OSError, EOFError):
            self.alive = False

    def send_frame(self, frame_id, cap, flags, payload, callback, submit, encoded):
        enq = mono_us()
        msg = b"\x40" + struct.pack("<IQB", frame_id, cap, flags) + payload

        def timing(sent):
            self.send_msg(frame_timing(frame_id, cap, flags, callback, submit, encoded, enq, sent))

        if self.udp and self.udp.epoch:
            kind = gu.F_INDEPENDENT if flags & 4 else gu.F_RESYNC if flags & 1 else 0
            self.udp.enqueue(msg, kind, timing if self.timing else None)
        else:
            self.send_msg(msg)
            if self.timing:
                timing(mono_us())

    def pattern_loop(self, st):
        a = self.args
        pw, ph = (int(v) for v in a.pattern_size.split("x"))
        enc = PatternEncoder(pw, ph, a.fps, a.pattern_cell)
        log(f"{self.addr}: latency pattern: live x265 {pw}x{ph} @ {a.fps:g} fps, cell {a.pattern_cell}px at (64,64)")
        frame_id = 0
        try:
            while self.alive:
                if self.udp:
                    self.wait_frame(time.monotonic())
                f = enc.next(timeout=.001 if self.udp else 1)
                if f is None:
                    continue
                au, key, gen, sub, done = f
                if self.video_path(st):
                    self.restart.set()
                if self.restart.is_set():
                    if not key:
                        continue
                    self.restart.clear()
                self.send_frame(frame_id, gen, 1 if key else 0, au, gen, sub, done)
                self.stats["frames"] += 1
                self.stats["bytes"] += len(au)
                frame_id += 1
        except (OSError, EOFError):
            self.alive = False
        finally:
            enc.close()

    def send_clip(self, text=None, png=None, privacy=None):
        if not self.clip_on:
            return
        if privacy is not None and not self.clip_privacy:
            # §5: a private item is skipped for a peer without the privacy bit; no clear either.
            log(f"{self.addr}: not sending a {'clear' if privacy == PRIVACY_CLEAR else 'concealed item'}: the client didn't negotiate clipboard privacy (bit 16)")
            return
        self.clip_seq += 1
        self.send_msg(clip_encode(self.clip_seq, text=text, png=png, privacy=privacy))
        what = (f"text {len(text.encode())} bytes {text[:60]!r}" if text is not None else "") + \
               (f" png {len(png)} bytes" if png is not None else "") + \
               {None: "", PRIVACY_CONCEALED: " (concealed)", PRIVACY_CLEAR: "clear"}[privacy]
        log(f"{self.addr}: Clipboard -> client seq {self.clip_seq}: {what.strip()}")

    def clip_push_loop(self):
        png = open(self.args.clip_png, "rb").read() if self.args.clip_png else None
        time.sleep(2)
        n = 0
        while self.alive:
            n += 1
            text = self.args.clip_text
            if text is not None and self.args.clip_every:
                text = f"{text} #{n}"  # distinct content each time (identical content is not re-sent)
            try:
                if self.args.clip_clear:
                    self.send_clip(privacy=PRIVACY_CLEAR)
                else:
                    self.send_clip(text=text, png=png, privacy=PRIVACY_CONCEALED if self.args.clip_concealed else None)
            except OSError:
                return
            if not self.args.clip_every:
                return
            time.sleep(self.args.clip_every)

    def on_clipboard(self, m):
        try:
            seq, text, png, privacy = clip_decode_full(m, privacy_negotiated=self.clip_privacy)
        except ValueError as e:
            log(f"{self.addr}: bad Clipboard message: {e}")
            return
        if not self.clipboard:
            log(f"{self.addr}: WARNING client sent Clipboard without negotiating caps bit 8")
        elif not self.clip_on:
            log(f"{self.addr}: WARNING Clipboard ignored: the client switched it off")
            return
        parts = []
        if text is not None:
            parts.append(f"text {len(text.encode())} bytes {text[:60]!r}" + (" (CR present!)" if "\r" in text else ""))
        if png is not None:
            parts.append(f"png {len(png)} bytes" + ("" if png.startswith(b"\x89PNG\r\n\x1a\n") else " (NOT a PNG!)"))
            if self.args.clip_save:
                os.makedirs(self.args.clip_save, exist_ok=True)
                path = os.path.join(self.args.clip_save, f"clip-{seq}.png")
                open(path, "wb").write(png)
                parts.append(f"saved {path}")
        if privacy == PRIVACY_CONCEALED:
            parts.append("concealed")
        elif privacy == PRIVACY_CLEAR:
            parts.append("clear")
        log(f"{self.addr}: Clipboard <- client seq {seq}: {', '.join(parts) or 'empty'}")
        if self.args.clip_bounce:
            self.send_clip(text=text, png=png, privacy=privacy)

    # ------------------------------------------------------------ file transfer (§6)

    def on_file(self, m):
        try:
            kind, f = file_decode(m)
        except (ValueError, struct.error) as e:
            log(f"{self.addr}: files: bad message {m[:1].hex()}: {e}")
            return
        if not self.files:
            log(f"{self.addr}: WARNING client sent a file message without caps bit 11 / FileCaps")
        if kind == "offer":
            self.file_on_offer(f)
        elif kind == "chunk":
            self.file_on_chunk(f)
        elif kind == "end":
            self.file_on_end(f)
        elif kind == "pull":
            if self.args.file_pull:
                log(f"{self.addr}: files: FilePull -> offering {self.args.file_pull}")
                self.send_msg(file_pull_result(ST_OK))
                threading.Thread(target=self.file_send, args=(self.args.file_pull,), daemon=True).start()
            else:
                log(f"{self.addr}: files: FilePull -> nothing to send")
                self.send_msg(file_pull_result(ST_NOTHING, "No files on the Mac clipboard"))
        elif kind in ("clip_list", "clip_fetch"):
            if not self.file_clip_ok:
                log(f"{self.addr}: WARNING client sent {kind} without FileCaps bit 2")
            elif kind == "clip_list":
                self.file_clip_on_list(f)
            else:
                self.file_clip_on_fetch(f)
        elif kind == "resume":
            self.file_on_resume(f)
        elif f.get("id", 0) >= FILE_FETCH_ID_BITS:
            with self.fcond:
                fetch = self.fetches.get(f["id"])
                if fetch and kind == "ack":
                    fetch["acked"] = f["bytes"]
                elif fetch and kind in ("done", "cancel"):
                    fetch["over"] = kind
                    log(f"{self.addr}: files: <- {kind} for fetch {f['id']:#x}: {f}")
                self.fcond.notify_all()
        else:
            if kind == "cancel" and self.finc and self.finc["id"] == f["id"]:
                log(f"{self.addr}: files: <- FileCancel for incoming {f['id']:#x}: reason {f['status']} {f['detail']!r}")
                self.file_abort_incoming()
            with self.fcond:
                if self.fout and self.fout["id"] == f["id"]:
                    self.fout.setdefault("events", []).append((kind, f))
                    if kind == "ack":
                        self.fout["acked"] = f["bytes"]
                    self.fcond.notify_all()
                else:
                    log(f"{self.addr}: files: <- {kind} for unknown transfer {f.get('id', 0):#x} {f}")

    def file_on_offer(self, f):
        tid, files = f["id"], f["files"]
        log(f"{self.addr}: files: <- FileOffer {tid:#x}: {len(files)} files, {f['total']} bytes: "
            + ", ".join(repr(p) for p, _, _ in files[:8]) + (" …" if len(files) > 8 else ""))

        def decline(st, why):
            log(f"{self.addr}: files: -> decline {tid:#x}: status {st} ({why})")
            self.send_msg(file_answer(tid, st, why))

        if tid == 0 or tid & HOST_ID_BIT:
            return decline(ST_PROTOCOL, "transfer id not in the viewer's range")
        if self.finc:
            return decline(ST_BUSY, "another transfer is in progress")
        if self.args.file_decline:
            return decline(ST_DECLINED, "declined (--file-decline)")
        if not files or sum(e[1] for e in files) != f["total"]:
            return decline(ST_PROTOCOL, "bad file list")
        if len(files) > self.args.file_max_files or f["total"] > self.args.file_max_total:
            return decline(ST_TOO_LARGE, "over the mock host's limits")
        rel = []
        for i, (p, _, _) in enumerate(files):
            try:
                rel.append(sanitize_path(p))
            except PathError as e:
                return decline(ST_BAD_NAME, f"file {i + 1}: {e}")
        root = self.puts.pop(tid, None) or self.args.file_recv
        os.makedirs(root, exist_ok=True)
        self.finc = dict(id=tid, files=files, rel=rel, root=root, next=0, cur=None, got=0, tops={}, saved=[])
        KEPT.pop("finished", None)
        KEPT["in"] = self.finc
        log(f"{self.addr}: files: -> accept {tid:#x}")
        self.send_msg(file_answer(tid, ST_OK))

    def _inc_fail(self, st, why):
        inc = self.finc
        log(f"{self.addr}: files: incoming {inc['id']:#x} failed: status {st} ({why}) -> FileCancel")
        self.send_msg(file_cancel(inc["id"], st, why))
        self.file_abort_incoming()

    def file_abort_incoming(self):
        inc, self.finc = self.finc, None
        KEPT.pop("in", None)
        if inc and inc["cur"]:
            inc["cur"]["fh"].close()
            try:
                os.unlink(inc["cur"]["tmp"])
            except OSError:
                pass

    def _inc_dir(self, inc, comps):
        """Directory for a file: a fresh top-level folder per transfer (never merged into an existing one)."""
        if len(comps) == 1:
            return inc["root"]
        top = comps[0]
        if top not in inc["tops"]:
            n = 1
            while True:
                cand = with_suffix(top, n, True)
                try:
                    os.mkdir(os.path.join(inc["root"], cand))
                    inc["tops"][top] = cand
                    inc["saved"].append(os.path.join(inc["root"], cand))
                    break
                except FileExistsError:
                    n += 1
        d = os.path.join(inc["root"], inc["tops"][top], *comps[1:-1])
        os.makedirs(d, exist_ok=True)
        return d

    def _inc_open(self, inc, index):
        d = self._inc_dir(inc, inc["rel"][index])
        tmp = os.path.join(d, f".glide-{inc['id']:08x}-{index}.part")
        inc["cur"] = dict(index=index, tmp=tmp, dir=d, fh=open(tmp, "xb"), n=0, h=hashlib.sha256())

    def file_on_chunk(self, f):
        inc = self.finc
        if not inc or inc["id"] != f["id"]:
            return  # late chunk of a cancelled transfer: ignore
        idx = f["index"]
        if idx != inc["next"] or idx >= len(inc["files"]):
            return self._inc_fail(ST_PROTOCOL, f"chunk for file {idx}, expected {inc['next']}")
        if inc["cur"] is None:
            self._inc_open(inc, idx)
        cur = inc["cur"]
        size = inc["files"][idx][1]
        if f["offset"] != cur["n"] or cur["n"] + len(f["data"]) > size or not f["data"] or len(f["data"]) > FILE_CHUNK_MAX:
            return self._inc_fail(ST_PROTOCOL, f"bad chunk offset {f['offset']} / length {len(f['data'])}")
        cur["fh"].write(f["data"])
        cur["h"].update(f["data"])
        cur["n"] += len(f["data"])
        inc["got"] += len(f["data"])
        if self.file_slows(inc["got"]):
            return
        self.send_msg(file_ack(inc["id"], inc["got"]))

    def file_on_end(self, f):
        inc = self.finc
        if not inc or inc["id"] != f["id"]:
            return
        idx = f["index"]
        if idx != inc["next"]:
            return self._inc_fail(ST_PROTOCOL, f"FileEnd for file {idx}, expected {inc['next']}")
        if inc["cur"] is None:
            self._inc_open(inc, idx)  # empty file
        cur = inc["cur"]
        path, size, mtime = inc["files"][idx]
        cur["fh"].close()
        if cur["n"] != size or cur["h"].digest() != f["sha"]:
            return self._inc_fail(ST_VERIFY, f"file {idx} ({path}): size/SHA-256 mismatch")
        if 1 <= mtime <= 253402300799999:  # PROTOCOL.md §6.2: other values are ignored
            os.utime(cur["tmp"], (mtime / 1000, mtime / 1000))
        name, n = inc["rel"][idx][-1], 1
        while True:  # never overwrite: reserve the name, then move the verified file over it
            final = os.path.join(cur["dir"], with_suffix(name, n))
            try:
                os.close(os.open(final, os.O_CREAT | os.O_EXCL | os.O_WRONLY))
                break
            except FileExistsError:
                n += 1
        os.replace(cur["tmp"], final)
        if len(inc["rel"][idx]) == 1:
            inc["saved"].append(final)
        log(f"{self.addr}: files: saved {final} ({size} bytes, sha256 {cur['h'].hexdigest()} verified)")
        inc["cur"] = None
        inc["next"] += 1
        self.send_msg(file_ack(inc["id"], inc["got"]))
        if inc["next"] == len(inc["files"]):
            log(f"{self.addr}: files: incoming {inc['id']:#x} complete: {len(inc['files'])} files -> FileDone")
            self.send_msg(file_done(inc["id"], len(inc["files"])))
            self.finc = None
            KEPT.pop("in", None)
            KEPT["finished"] = inc

    def file_slows(self, moved):
        """--file-delay-ms and --file-drop-after, after `moved` bytes of a transfer. True: the connection is closed."""
        if self.args.file_delay_ms:
            time.sleep(self.args.file_delay_ms / 1000)
        if not self.args.file_drop_after or moved < self.args.file_drop_after or KEPT.get("dropped"):
            return False
        KEPT["dropped"] = True
        log(f"{self.addr}: files: --file-drop-after: closing the connection")
        self.sock.shutdown(socket.SHUT_RDWR)
        return True

    # Going on after a lost connection (§6.9)

    def file_on_resume(self, f):
        tid, out = f["id"], bool(f["id"] & HOST_ID_BIT)

        def same(k):
            files = k and ([(r, s, m) for r, s, m, _ in k["entries"]] if out else k["files"])
            return bool(k) and k["id"] == tid and hashlib.sha256(file_offer(tid, files)).digest() == f["offer"]

        if self.args.file_resume and out and same(KEPT.get("out")):
            log(f"{self.addr}: files: {tid:#x} goes on at file {f['index']}, byte {f['offset']}")
            self.send_msg(file_resume_at(tid, ST_OK, "", f["index"], f["offset"]))
            threading.Thread(target=self.file_transfer, args=(KEPT["out"]["entries"],), kwargs=dict(resume=(tid, f["index"], f["offset"])), daemon=True).start()
        elif self.args.file_resume and not out and same(KEPT.get("in")):
            self.finc = inc = KEPT["in"]
            at = inc["cur"]["n"] if inc["cur"] else 0
            log(f"{self.addr}: files: {tid:#x} goes on at file {inc['next']}, byte {at}")
            self.send_msg(file_resume_at(tid, ST_OK, "", inc["next"], at))
        elif self.args.file_resume and not out and same(KEPT.get("finished")):
            n = len(KEPT["finished"]["files"])
            self.send_msg(file_resume_at(tid, ST_OK, "", n, 0))
            self.send_msg(file_done(tid, n))
        else:
            log(f"{self.addr}: files: nothing kept for {tid:#x}")
            self.send_msg(file_resume_at(tid, ST_NOTHING))

    # The host's folders (§15)

    def on_folder(self, m):
        if not self.args.folders:
            log(f"{self.addr}: WARNING client asked about folders without FileCaps bit 5")
            return
        try:
            kind, f = folder_decode(m)
        except (ValueError, struct.error) as e:
            log(f"{self.addr}: folders: bad message {m[:1].hex()}: {e}")
            return
        log(f"{self.addr}: folders: <- {kind} {f}")
        req = f["request"]

        def number(path):
            ident = len(self.things) + 17
            self.things[ident] = path
            return ident

        if kind == "open" and f["folder"] == 0:
            top = os.path.realpath(self.args.folders)
            return self.send_msg(folder_listing(req, ST_OK, "", 0, [(number(top), 5, 0, 0, os.path.basename(top))]))
        if kind == "get":
            paths = [self.things.get(i) for i in f["ids"]]
            if not paths or not all(p and os.path.exists(p) for p in paths):
                return self.send_msg(files_result(req, ST_NOTHING))
            threading.Thread(target=self.file_send, args=(paths,), kwargs=dict(request=req), daemon=True).start()
            return
        folder = self.things.get(f["folder"])
        if not folder or not os.path.isdir(folder):
            self.send_msg(folder_listing(req, ST_NOTHING, "", 0, []) if kind == "open" else files_result(req, ST_NOTHING))
        elif kind == "open":
            entries = []
            for e in sorted(os.scandir(folder), key=lambda e: e.name):
                if e.is_symlink() or not (e.is_dir() or e.is_file()) or (e.name.startswith(".") and not f["flags"] & 1):
                    continue
                st = e.stat()
                entries.append((number(e.path), 0 if e.is_dir() else 1, 0 if e.is_dir() else st.st_size, int(st.st_mtime * 1000), e.name))
            parts = [entries[i:i + 500] for i in range(0, len(entries), 500)] or [[]]
            for i, part in enumerate(parts):
                self.send_msg(folder_listing(req, ST_OK, "", int(i + 1 < len(parts)), part))
        elif kind == "put":
            self.puts[f["id"]] = folder
        else:
            try:
                path = os.path.join(folder, sanitize_component(f["name"]))
                os.mkdir(path)
                self.send_msg(files_result(req, ST_OK, "", number(path)))
            except OSError as e:
                self.send_msg(files_result(req, ST_IO, e.strerror))

    # Pasting copied files (§6.7)

    def file_copy_later(self):
        time.sleep(self.args.file_copy_after)
        self.file_copy(self.args.file_copy)

    def file_copy(self, paths):
        """What a Finder copy of `paths` does (no paths: something else was copied)."""
        with self.fcond:
            self.clip_id += 1
            clip = self.clip_id
            self.file_clips[clip] = dict(paths=paths, items=None)
            while len(self.file_clips) > FILE_CLIPS_KEPT:
                self.file_clips.popitem(last=False)
        log(f"{self.addr}: files: -> FileClip {clip}: {len(paths)} items")
        self.send_msg(file_clip(clip, len(paths)))

    def file_clip_on_list(self, f):
        clip = self.file_clips.get(f["clip"])
        if not clip or not clip["paths"]:
            log(f"{self.addr}: files: <- FileClipList {f['clip']}: unknown clip")
            return self.send_msg(file_clip_listing(f["clip"], ST_NOTHING, "Those files are no longer on the Mac clipboard"))
        if clip["items"] is None:
            clip["items"] = collect_files(clip["paths"])
        items = clip["items"]
        log(f"{self.addr}: files: <- FileClipList {f['clip']} -> {len(items)} files")
        if not items or not all(os.path.lexists(p) for p in clip["paths"]):
            return self.send_msg(file_clip_listing(f["clip"], ST_NOTHING, "The copied files are gone"))
        self.send_msg(file_clip_listing(f["clip"], ST_OK, "", [(rel, size, mtime) for _, rel, size, mtime in items]))

    def file_clip_on_fetch(self, f):
        clip, st = self.file_clips.get(f["clip"]), None
        with self.fcond:
            # This host doesn't go on with pastes (FileCaps bit 6), so nobody asks for the rest of a file.
            if f["id"] <= FILE_FETCH_ID_BITS or f["id"] in self.fetches or f["offset"]:
                st = ST_PROTOCOL
            elif not clip or not clip["items"] or f["first"] >= len(clip["items"]):
                st = ST_NOTHING
            elif len(self.fetches) >= FILE_FETCH_MAX:
                st = ST_BUSY
            else:
                self.fetches[f["id"]] = dict(acked=0, over=None)
        log(f"{self.addr}: files: <- FileClipFetch {f['id']:#x}: clip {f['clip']} from file {f['first']}"
            + (f" -> refused ({st})" if st else ""))
        if st:
            return self.send_msg(file_cancel(f["id"], st))
        threading.Thread(target=self.file_fetch, args=(f["id"], clip["items"], f["first"]), daemon=True).start()

    def file_fetch(self, fid, items, first):
        fetch, sent = self.fetches[fid], 0

        def changed(st, size, mtime):
            return st.st_size != size or int(st.st_mtime * 1000) != mtime

        def fail(status, why):
            log(f"{self.addr}: files: fetch {fid:#x}: {why} -> FileCancel {status}")
            self.send_msg(file_cancel(fid, status, why))

        try:
            for idx in range(first, len(items)):
                path, rel, size, mtime = items[idx]
                h, off = hashlib.sha256(), 0
                try:
                    fh = open(path, "rb")
                except OSError:
                    return fail(ST_SOURCE_CHANGED, rel)
                with fh:
                    if changed(os.fstat(fh.fileno()), size, mtime):
                        return fail(ST_SOURCE_CHANGED, rel)
                    while off < size:
                        data = fh.read(min(FILE_CHUNK_MAX, size - off))
                        if not data:
                            return fail(ST_SOURCE_CHANGED, rel)
                        with self.fcond:
                            while self.alive and not fetch["over"] and sent - fetch["acked"] > FILE_SEND_WINDOW - len(data):
                                self.fcond.wait(1)  # no timeout: the paste may be paused
                            if not self.alive or fetch["over"]:
                                return
                        if self.args.file_copy_drop_after and sent >= self.args.file_copy_drop_after:
                            log(f"{self.addr}: files: --file-copy-drop-after: closing the connection")
                            self.sock.shutdown(socket.SHUT_RDWR)
                            return
                        if self.args.file_copy_delay_ms:
                            time.sleep(self.args.file_copy_delay_ms / 1000)
                        self.send_msg(file_chunk(fid, idx, off, data))
                        h.update(data)
                        off += len(data)
                        sent += len(data)
                    if changed(os.fstat(fh.fileno()), size, mtime):
                        return fail(ST_SOURCE_CHANGED, rel)
                sha = h.digest()
                if self.args.file_copy_corrupt:
                    sha = bytes([sha[0] ^ 0xFF]) + sha[1:]
                self.send_msg(file_end(fid, idx, sha))
            with self.fcond:
                while self.alive and not fetch["over"]:
                    self.fcond.wait(1)
        except OSError as e:
            log(f"{self.addr}: files: fetch {fid:#x} stopped: {e}")
        finally:
            with self.fcond:
                self.fetches.pop(fid, None)
            log(f"{self.addr}: files: fetch {fid:#x} over ({fetch['over'] or 'stopped here'}), {sent} bytes sent")

    def file_send_later(self, paths):
        time.sleep(2)
        self.file_send(paths)

    def file_send(self, paths, request=None):
        """request: the FilesGet (§15.4) that this answers."""
        items = collect_files(paths)
        if not items:
            log(f"{self.addr}: files: nothing to send in {paths}")
            if request is not None:
                self.send_msg(files_result(request, ST_NOTHING))
            return
        entries = [(rel, size, mtime, (lambda a=a: open(a, "rb"))) for a, rel, size, mtime in items]
        self.file_transfer(entries, request=request)

    def file_transfer(self, entries, corrupt=False, chunk=FILE_CHUNK_MAX, expect=None, resume=None, request=None):
        """entries: [(rel, size, mtime_ms, opener)]. Returns the final event kind ('done', 'answer', 'cancel', ...).
        resume: (id, file index, offset) where a kept transfer goes on (§6.9)."""
        first, start = resume[1:] if resume else (0, 0)
        before = sum(e[1] for e in entries[:first]) + start
        with self.fcond:
            tid = resume[0] if resume else self.next_tid
            if not resume:
                self.next_tid = KEPT["next"] = tid + 1
            self.fout = dict(id=tid, acked=before, events=[])
            KEPT["out"] = dict(id=tid, entries=entries)
        total = sum(e[1] for e in entries)
        if request is not None:
            self.send_msg(files_result(request, ST_OK, "", tid))
        if not resume:
            log(f"{self.addr}: files: -> FileOffer {tid:#x}: {len(entries)} files, {total} bytes")
            self.send_msg(file_offer(tid, [(r, s, m) for r, s, m, _ in entries]))

        def wait_event(kinds, timeout=30):
            end = time.monotonic() + timeout
            with self.fcond:
                while self.alive:
                    ev = self.fout["events"]
                    for i, (k, f) in enumerate(ev):
                        if k in kinds or k == "cancel":
                            del ev[i]
                            return k, f
                    left = end - time.monotonic()
                    if left <= 0:
                        return "timeout", {}
                    self.fcond.wait(left)
            return "closed", {}

        k, f = ("answer", dict(status=ST_OK)) if resume else wait_event(("answer",))
        if k != "answer" or f["status"] != ST_OK:
            log(f"{self.addr}: files: offer {tid:#x} not accepted: {k} {f}")
            self.fout = None
            KEPT.pop("out", None)
            return k if k != "answer" else f"declined:{f['status']}"
        t0, sent = time.monotonic(), before
        for idx, (rel, size, mtime, opener) in enumerate(entries):
            if idx < first:
                continue
            h, off = hashlib.sha256(), 0
            with opener() as fh:
                if idx == first and start:
                    h.update(fh.read(start))  # FileEnd has the hash of the whole file
                    off = start
                while off < size:
                    data = fh.read(min(chunk, size - off))
                    if not data:
                        log(f"{self.addr}: files: {rel} shrank while reading -> cancel")
                        self.send_msg(file_cancel(tid, ST_SOURCE_CHANGED, rel))
                        return "source-changed"
                    with self.fcond:  # flow control: ≤ FILE_SEND_WINDOW unacknowledged
                        while self.alive and sent - self.fout["acked"] > FILE_SEND_WINDOW - len(data):
                            if any(k == "cancel" for k, _ in self.fout["events"]):
                                break
                            self.fcond.wait(1)
                        if any(k == "cancel" for k, _ in self.fout["events"]):
                            k, f = wait_event(())
                            log(f"{self.addr}: files: receiver cancelled {tid:#x}: {f}")
                            self.fout = None
                            KEPT.pop("out", None)
                            return "cancel"
                    if not self.alive or self.file_slows(sent):
                        return "closed"
                    self.send_msg(file_chunk(tid, idx, off, data))
                    h.update(data)
                    off += len(data)
                    sent += len(data)
            sha = h.digest()
            if corrupt:
                sha = bytes([sha[0] ^ 0xFF]) + sha[1:]
            self.send_msg(file_end(tid, idx, sha))
        k, f = wait_event(("done",), timeout=60)
        dt = time.monotonic() - t0
        log(f"{self.addr}: files: outgoing {tid:#x} finished: {k} {f} ({sent / 1e6:.1f} MB in {dt:.2f} s, "
            f"{sent * 8 / 1e6 / max(dt, 1e-6):.0f} Mbit/s)")
        self.fout = None
        if k != "closed":
            KEPT.pop("out", None)
        return k

    def file_evil(self):
        """Adversarial offers to the viewer; logs what it did with each (check the viewer's folder)."""
        time.sleep(2)
        now = int(time.time() * 1000)
        mem = lambda b: (lambda: __import__("io").BytesIO(b))
        res = self.file_transfer([("../escape.txt", 4, now, mem(b"evil"))])
        log(f"{self.addr}: files: EVIL traversal offer -> {res} (want declined:{ST_BAD_NAME})")
        res = self.file_transfer([("C:\\Windows\\evil.dll", 4, now, mem(b"evil"))])
        log(f"{self.addr}: files: EVIL absolute offer -> {res} (want declined:{ST_BAD_NAME})")
        names = ["CON.txt", "ab:cd.txt", "invoice\u202etxt.exe", "trailing. ", "evil/x.txt", "evil/X.txt",
                 "evil/sub/file.txt:Zone.Identifier", "nul"]
        res = self.file_transfer([(n, len(n), now, mem(n.encode())) for n in names])
        log(f"{self.addr}: files: EVIL names offer -> {res} (want done; names sanitized)")
        res = self.file_transfer([("corrupt.bin", 300000, now, mem(os.urandom(300000)))], corrupt=True)
        log(f"{self.addr}: files: EVIL bad SHA-256 -> {res} (want cancel {ST_VERIFY}, no corrupt.bin left)")
        res = self.file_transfer([("huge.bin", 1 << 50, now, mem(b""))])
        log(f"{self.addr}: files: EVIL 1 PiB offer -> {res} (want declined:{ST_TOO_LARGE})")
        res = self.file_transfer([("dup", 1, now, mem(b"1")), ("dup/inner.txt", 1, now, mem(b"2"))])
        log(f"{self.addr}: files: EVIL file/folder clash -> {res} (want declined:{ST_BAD_NAME})")
        log(f"{self.addr}: files: EVIL sequence finished")

    def audio_loop(self):
        """48 kHz stereo s16le sine, sent as ≤10 ms AudioFrames (docs/PROTOCOL.md §3.2). As Opus: the half second of
        a tone in docs/opus-vectors.json over and over, with a click where it starts again."""
        a = self.args
        rate, ch, max_frames = 48000, 2, 480
        amp = 32767 * 10 ** (a.audio_db / 20)

        def table(freq):  # one second of the tone (repeats exactly for integer Hz)
            return array.array("h", (int(round(amp * math.sin(2 * math.pi * freq * i / rate))) for i in range(rate)))

        left = table(a.audio_freq)
        right = left if a.audio_right_freq in (None, a.audio_freq) else table(a.audio_right_freq)
        pcm_block = block = a.audio_burst or max_frames  # frames produced per "capture callback"
        packets = []
        if a.opus:
            with open(os.path.join(HERE, "..", "docs", "opus-vectors.json")) as f:
                packets = [bytes.fromhex(p) for p in next(s for s in json.load(f)["streams"] if s["channels"] == 2)["packets"]]
        host_rate = rate * (1 + a.audio_drift_ppm / 1e6)  # frames per real second (host clock skew)
        log(f"{self.addr}: audio: {a.audio_freq:g} Hz sine at {a.audio_db:g} dBFS, {block}-frame blocks"
            f"{f', drift {a.audio_drift_ppm:+g} ppm' if a.audio_drift_ppm else ''}"
            f"{f', send jitter 0..{a.audio_jitter_ms:g} ms' if a.audio_jitter_ms else ''}")
        on_ms, off_ms = (float(x) for x in a.audio_pattern.split(":")) if a.audio_pattern else (1, 0)
        n, seq, was = 0, 0, None
        t0 = time.monotonic()
        try:
            while self.alive:
                opus = self.audio_opus
                block = 960 if opus else pcm_block
                # Wait until this block has been "captured" (its last sample is in the past).
                d = t0 + (n + block) / host_rate - time.monotonic()
                if d > 0:
                    time.sleep(d)
                if a.audio_jitter_ms:
                    time.sleep(random.random() * a.audio_jitter_ms / 1000)
                first_us = mono_us() - int((time.monotonic() - (t0 + n / host_rate)) * 1e6)
                quiet = off_ms > 0 and (n * 1000 / rate) % (on_ms + off_ms) >= on_ms
                if self.audio_enabled and not quiet:
                    if self.audio_need_config or opus != was:
                        self.audio_need_config, was = False, opus
                        self.send_msg(bytes([0x60]) + struct.pack("<BIBH", 2 if opus else 1, rate, ch, 960 if opus else max_frames))
                    if opus:
                        self.send_msg(bytes([0x61]) + struct.pack("<IQ", seq, first_us) + packets[seq % len(packets)])
                        self.stats["audio_frames"] += 1
                        seq = (seq + 1) & 0xFFFFFFFF
                        n += block
                        continue
                    k = (block + max_frames - 1) // max_frames  # near-equal split, like the Mac host
                    off = 0
                    for i in range(k):
                        m = block // k + (1 if i < block % k else 0)
                        pcm = array.array("h", bytes(4 * m))
                        for j in range(m):
                            idx = (n + off + j) % rate
                            pcm[2 * j] = left[idx]
                            pcm[2 * j + 1] = right[idx]
                        if sys.byteorder != "little":
                            pcm.byteswap()
                        ts = first_us + off * 1_000_000 // rate
                        self.send_msg(bytes([0x61]) + struct.pack("<IQ", seq, ts) + pcm.tobytes())
                        self.stats["audio_frames"] += 1
                        seq = (seq + 1) & 0xFFFFFFFF
                        off += m
                n += block
        except (OSError, EOFError):
            self.alive = False

    DISPLAY_MODES = {0: (1920, 1080, 1), 1: (3840, 2160, 0), 2: (2560, 1440, 1), 3: (1920, 1080, 1), 4: (1920, 1080, 1)}

    def send_display_info(self):
        w, h, hi = self.DISPLAY_MODES.get(self.display_pref, (1920, 1080, 1))
        if self.window_mode:
            _, w, h = self.window_mode
            hi = 1
        self.send_msg(bytes([0x05, self.display_pref]) + struct.pack("<HHB", w, h, hi))

    def send_display_list(self):
        with self.lock:
            ds = list(self.mock_displays)
        if getattr(self, "matches_window", False):
            ds = [dict(d, flags=d["flags"] | DISP_MATCH | (DISP_VIRTUAL if d["id"] == VIRTUAL["id"] else 0)) for d in ds]
            if self.window_mode:
                did, w, h = self.window_mode
                ds = [dict(d, width=w, height=h, pixel_width=w * 2, pixel_height=h * 2) if d["id"] == did else d for d in ds]
        self.send_msg(display_list(0 if self.paused else self.streamed, self.selected, ds))

    def on_match_window(self, m):
        if not self.matches_window:
            return
        token, did, kind, w, h = decode_match_window(m)
        log(f"{self.addr}: MatchWindow {did} kind={kind} {w}x{h}")
        if did != self.streamed or (kind and (kind == 2) != (did == VIRTUAL["id"])):
            result = 3
        elif not kind and self.window_token is not None and self.window_failure in ("restore", "late-restore"):
            # Like the Mac, reply to both the active match and the release. The
            # delayed case delivers both after a newer successful match.
            replies = [match_result(t, 3) for t in (self.window_token, token)]
            if self.window_failure == "late-restore":
                self.late_replies = replies
            else:
                for reply in replies:
                    self.send_msg(reply)
            self.window_failure = self.window_token = None
            return
        else:
            # Mock physical modes are 4:3, even for an iPad with a safe inset.
            # Like SelectDisplay, this changes metadata only. The video is prerecorded.
            result = 0 if not kind else 1
            if kind == 1:
                if abs(4 * h / (3 * w) - 1) > 0.03:
                    result = 2
                h = round(w * 3 / 4)
            elif kind == 2 and self.window_failure == "virtual":
                self.window_failure = None
                result = 3
            self.window_mode = (did, w, h) if result == 1 else None
            self.window_token = token if result == 1 else None
            self.send_display_list()
            self.send_display_info()
        self.send_msg(match_result(token, result))
        if result == 1 and self.late_replies:
            for reply in self.late_replies:
                self.send_msg(reply)
            self.late_replies = []

    def on_select_display(self, did):
        ids = [d["id"] for d in self.mock_displays]
        if did != 0 and did not in ids:
            log(f"{self.addr}: SelectDisplay {did}: no such display")
            self.send_msg(display_changed(self.streamed, REASON_UNAVAILABLE, did))
            return
        self.selected = did
        self.streamed = did or BUILTIN["id"]
        if self.paused:  # §13: answered when the main stream goes on
            log(f"{self.addr}: SelectDisplay {did or 'automatic'} noted for the paused main stream")
            return
        self.end_extras(lambda x: x.display == self.streamed, gs.R_TAKEN)
        name = next(d["name"] for d in self.mock_displays if d["id"] == self.streamed)
        log(f"{self.addr}: SelectDisplay {did or 'automatic'} -> streaming {self.streamed} {name!r} (video unchanged)")
        self.send_display_list()
        self.send_msg(display_changed(self.streamed, REASON_SELECTED, did))

    # Every display at once (§13).

    def pointer(self, stream, x, y):
        """CursorPos for the stream whose display the pointer is on. Nothing while there is only one."""
        if stream == self.pointer_on == 0:
            return
        self.pointer_on = stream
        m = bytes([0x41]) + struct.pack("<ffB", x, y, 1)
        if stream == 0:
            self.send_msg(m)
        elif stream in self.extras:
            self.extras[stream].send_msg(m)

    def end_extras(self, which, reason):
        for n, x in list(self.extras.items()):
            if which(x):
                self.extras.pop(n).end(reason)

    def open_refused(self, display):
        """Why an extra stream of a display can't start, or None."""
        if display not in [d["id"] for d in self.mock_displays]:
            return gs.R_NO_DISPLAY
        if any(x.display == display for x in self.extras.values()) or display == self.streamed and not self.paused:
            return gs.R_TAKEN
        return gs.R_FULL if len(self.extras) >= self.max_streams else None

    def on_stream(self, m):
        if not self.max_streams:
            log(f"{self.addr}: {m[0]:#x} dropped: every display at once isn't negotiated")
            return
        try:
            kind, f = gs.decode(m, False)
        except gs.DecodeError as e:
            log(f"{self.addr}: {m[0]:#x} dropped: {e}")
            return
        n, x = f["stream"], self.extras.get(f["stream"])
        if kind == "StreamData":
            if x:
                x.on_inner(bytes.fromhex(f["inner"]))
            return
        log(f"{self.addr}: {kind} {f}")
        if kind == "StreamOpen" and n == 0:
            if self.paused:
                self.end_extras(lambda x: x.display == self.streamed, gs.R_TAKEN)
                self.paused = False
                self.send_msg(gs.state(0, True, self.streamed))
                self.send_display_list()
                self.send_msg(b"\x03" + self.config_body(self.current))
                self.restart.set()
        elif kind == "StreamOpen" and not x:
            why = self.open_refused(f["display_id"])
            if why is None:
                self.extras[n] = ExtraStream(self, n, f["display_id"])
            else:
                self.send_msg(gs.state(n, False, f["display_id"], why))
        elif kind == "StreamClose" and n == 0 and not self.paused:
            self.paused = True
            self.send_msg(gs.state(0, False, 0))
            self.send_display_list()
        elif kind == "StreamClose" and x:
            self.extras.pop(n).end(gs.R_ASKED)

    def display_hotplug_loop(self):
        n = self.args.display_unplug_after
        while self.alive:
            time.sleep(n)
            sel = next((d for d in self.mock_displays if d["id"] == self.selected and not d["flags"] & DISP_BUILTIN), None)
            if sel is None:
                x = next(iter(self.extras.values()), None)
                if x:  # only an extra stream loses its display
                    log(f"{self.addr}: hot-plug: unplugging display {x.display}")
                    with self.lock:
                        self.mock_displays = [d for d in self.mock_displays if d["id"] != x.display]
                    self.end_extras(lambda y: y is x, gs.R_NO_DISPLAY)
                    self.send_display_list()
                continue
            log(f"{self.addr}: hot-plug: unplugging {sel['name']!r} ({sel['id']})")
            with self.lock:
                self.mock_displays = [d for d in self.mock_displays if d is not sel]
            self.end_extras(lambda x: x.display == sel["id"], gs.R_NO_DISPLAY)
            self.end_extras(lambda x: x.display == BUILTIN["id"], gs.R_TAKEN)
            self.streamed = BUILTIN["id"]
            self.send_display_list()
            self.send_msg(display_changed(self.streamed, REASON_FALLBACK, sel["id"]))
            time.sleep(n)
            back = dict(sel, id=sel["id"] + 100)  # comes back under a new id
            log(f"{self.addr}: hot-plug: {sel['name']!r} is back as {back['id']}")
            with self.lock:
                self.mock_displays = sorted(self.mock_displays + [back], key=lambda d: (d["x"], d["y"], d["id"]))
            self.selected = self.streamed = back["id"]
            self.send_display_list()
            self.send_msg(display_changed(self.streamed, REASON_RESTORED, back["id"]))

    def on_update_host(self):
        """§3.11: plays an update to --update-to; the next connection has the new version."""
        a, tell = self.args, lambda *s: self.send_msg(glide_update.update_state(*s))
        if a.updated_by != "itself":
            log(f"{self.addr}: UpdateHost -> refused")
            return tell(19, 0, "")
        log(f"{self.addr}: UpdateHost -> {a.update_to or 'nothing newer'}")
        tell(1, 0, "")
        if not a.update_to:
            return tell(4, 100, a.glide_version)
        for percent in range(0, 101, 20):
            tell(2, percent, a.update_to)
            time.sleep(0.5)
        tell(3, 100, a.update_to)
        time.sleep(0.5)
        a.glide_version, a.update_to = a.update_to, None
        self.sock.shutdown(socket.SHUT_RDWR)

    def on_power(self, m):
        """§12: plays a power command or the privacy screen. The computer "goes away" with everything but a lock."""
        name, f = glide_power.decode(m)
        log(f"{self.addr}: {name} {f.get('action', f.get('on'))}")
        if name == "PrivacySwitch":
            self.send_msg(glide_power.privacy_state(f["on"], 0))
            return
        status = self.args.power_answers.pop(0) if self.args.power_answers else 0
        self.send_msg(glide_power.power_result(f["action"], status))
        if status == 0 and f["action"] == glide_power.LOCK:
            self.send_msg(host_state(SCREEN_LOCK, ACCESS_SHOWN | ACCESS_INPUT))
        elif status == 0:
            time.sleep(.2)
            raise EOFError("played a power command")

    def end_privacy(self, reason):
        # The simulator can take longer to open a sheet than any fixed delay.
        # Keep servicing input and pings while the UI test gets there.
        gate = self.args.privacy_ends_when
        if gate:
            deadline = time.monotonic() + 90
            while not os.path.isfile(gate):
                if not self.alive or time.monotonic() >= deadline:
                    return
                time.sleep(0.1)
        if self.alive:
            self.send_msg(glide_power.privacy_state(0, reason))
            if gate:
                open(f"{gate}.sent-{reason}", "x").close()

    def input_loop(self):
        def input_ok(vals, limit):
            # PROTOCOL.md §3: NaN/inf, |coordinate| > 1000 or |wheel| > 10000 notches is malformed.
            return all(math.isfinite(v) and abs(v) <= limit for v in vals)

        names = {0x10: "MouseMove", 0x11: "MouseButton", 0x12: "MouseWheel", 0x13: "Key", 0x14: "ReleaseAll",
                 0x20: "RequestKeyframe", 0x21: "SetMode", 0x50: "Clipboard"}
        moves = 0
        while self.alive:
            m = self.recv_msg()
            t = m[0]
            if t == 0x0B and getattr(self.args, "identity", None):
                raise ValueError("late IdentityProof")
            if t == 0x30:
                (ct,) = struct.unpack("<Q", m[1:9])
                self.send_msg(bytes([0x31]) + struct.pack("<QQ", ct, mono_us()))
                if self.args.log_pings:
                    # One-way delay up to a constant clock offset: the excess over the minimum is
                    # queueing (e.g. behind file chunks on the viewer's uplink).
                    owd = mono_us() - ct
                    self.min_owd = min(getattr(self, "min_owd", owd), owd)
                    busy = "during file transfer" if self.finc else "idle"
                    log(f"{self.addr}: ping queueing +{(owd - self.min_owd) / 1000:.2f} ms ({busy})")
                continue
            if t == 0x10:
                moves += 1
                x, y = struct.unpack("<ff", m[1:9])
                if input_ok((x, y), 1000):
                    self.pointer(0, x, y)
                if self.args.quiet_input or moves % 30 != 1:
                    continue
                if not input_ok((x, y), 1000):
                    log(f"{self.addr}: malformed MouseMove {m.hex()} dropped (§3)")
                    continue
                log(f"{self.addr}: MouseMove x={x:.4f} y={y:.4f} (logging 1 in 30)")
            elif t == 0x11:
                b, d = m[1], m[2]
                log(f"{self.addr}: MouseButton {['L', 'R', 'M', 'back', 'fwd'][b] if b < 5 else b} {'down' if d else 'up'}")
            elif t == 0x12:
                dx, dy = struct.unpack("<ff", m[1:9])
                if not input_ok((dx, dy), 10000):
                    log(f"{self.addr}: malformed MouseWheel {m.hex()} dropped (§3)")
                    continue
                log(f"{self.addr}: MouseWheel dx={dx:+.3f} dy={dy:+.3f}")
            elif t == 0x13:
                (u,) = struct.unpack("<H", m[1:3])
                log(f"{self.addr}: Key usage=0x{u:02X} {'down' if m[3] else 'up'}")
                if u == 0x06 and m[3] and (self.args.clip_on_copy or self.args.clip_png_on_copy):  # C, as in Cmd+C or Ctrl+C
                    png = open(self.args.clip_png_on_copy, "rb").read() if self.args.clip_png_on_copy else None
                    self.send_clip(text=self.args.clip_on_copy, png=png, privacy=PRIVACY_CONCEALED if self.args.clip_concealed else None)
                if self.args.lock_on_key and m[3] and u in (0x14, 0x28):  # Q locks, Enter unlocks
                    self.send_msg(host_state(SCREEN_LOCK if u == 0x14 else SCREEN_DESKTOP, ACCESS_SHOWN | ACCESS_INPUT))
                if self.args.privacy and m[3] and 0x1E <= u <= 0x25:  # 1 to 8: the privacy screen ends for that reason
                    timer = threading.Timer(self.args.privacy_ends_after, self.end_privacy, [u - 0x1D])
                    timer.daemon = True
                    timer.start()
            elif t in (0x17, 0x18, 0x19):
                try:
                    kind, f = input_decode(m)
                except (ValueError, struct.error) as e:
                    log(f"{self.addr}: bad input message: {e}")
                    continue
                if kind == "delta":
                    moves += 1
                    if self.args.quiet_input or moves % 30 != 1:
                        continue
                    log(f"{self.addr}: MouseDelta dx={f['dx']} dy={f['dy']} (logging 1 in 30)")
                elif kind == "scroll":
                    src = "precise" if f["flags"] & SCROLL_PRECISE else "discrete"
                    log(f"{self.addr}: Scroll {src} dx={f['dx']:+.3f} dy={f['dy']:+.3f}")
                elif kind == "locks":
                    locks = [n for b, n in ((LOCK_CAPS, "caps"), (LOCK_NUM, "num"), (LOCK_SCROLL, "scroll")) if f["locks"] & b]
                    log(f"{self.addr}: LockState {'+'.join(locks) or 'none'}")
                elif kind == "consumer":
                    log(f"{self.addr}: ConsumerKey usage=0x{f['usage']:02X} {'down' if f['down'] else 'up'}")
                elif kind == "text":
                    log(f"{self.addr}: Text {f['text']!r}")
                else:
                    log(f"{self.addr}: KeyExtra kind {f['kind']} (unknown, ignored)")
            elif t in (gpads.TOUCH, gpads.PEN) or 0xD8 <= t <= 0xDF:
                self.on_pad(m)
            elif t in (0xD1, 0xD3):
                self.on_power(m)
            elif t == 0x48:
                state, link = glide_away.dec_handover(m) or (None, None)
                # The link holds the server's key: only its name.
                log(f"{self.addr}: AwayServer {state} {link.split('#')[0] if link else ''}".rstrip())
            elif t == 0x15:
                try:
                    vw, vh, screen = view_size_decode(m)
                except (ValueError, struct.error) as e:
                    log(f"{self.addr}: bad ViewSize: {e}")
                    continue
                log(f"{self.addr}: ViewSize {vw}x{vh}" + (f", screen {screen[0]}x{screen[1]} at {screen[2]} %" if screen else ""))
            elif m[:2] == bytes([0x16, 5]):
                self.on_match_window(m)
            elif t == 0x16:
                names16 = ["automatic", "crisp", "smooth", "retina", "manual"]
                log(f"{self.addr}: SetDisplayPreference {names16[m[1]] if m[1] < 5 else m[1]}")
                if m[1] < 5:
                    self.display_pref = m[1]
                    self.send_display_info()
            elif t == 0x1A:
                if len(m) >= 5 and getattr(self, "mock_displays", None):
                    self.on_select_display(struct.unpack_from("<I", m, 1)[0])
                else:
                    log(f"{self.addr}: SelectDisplay ignored (no DisplayList sent)")
            elif t == gu.MSG_UDP_ANSWER:
                udp = self.udp
                if udp and udp.answer is None:
                    answer = gu.dec_udp_answer(m)
                    udp.answer = time.monotonic(), answer["port"]
                    log(f"{self.addr}: UdpAnswer port {answer['port']}")
            elif t == gu.MSG_UDP_CLOSE:
                self.on_udp_close(m)
            elif 0xE8 <= t <= 0xEF:
                self.on_stream(m)
            elif m == glide_update.UPDATE_HOST:
                self.on_update_host()
            elif t == 0x20:
                log(f"{self.addr}: RequestKeyframe -> restarting stream at first keyframe")
                self.restart.set()
            elif t == 0x50:
                self.on_clipboard(m)
            elif t == 0x52 and m[1] <= 1:
                self.clip_on = bool(m[1])
                log(f"{self.addr}: ClipboardSwitch {'on' if self.clip_on else 'off'}")
            elif 0x70 <= t <= 0x7F:
                self.on_file(m)
            elif 0xF0 <= t <= 0xF5:
                self.on_folder(m)
            elif t == 0x80:
                self.timing = bool(m[1] & 1)
                log(f"{self.addr}: LatencyEnable {m[1]:#x} -> FrameTiming {'on' if self.timing else 'off'}")
            elif t == 0x82:
                log(f"{self.addr}: LatencyReport {latency_report_str(m)}")
            elif t == 0x62:
                on = bool(m[1])
                log(f"{self.addr}: AudioEnable {'on' if on else 'off (muted)'}")
                if on and not self.audio_enabled:
                    self.audio_need_config = True
                self.audio_enabled = on
            elif t == 0xE1:
                log(f"{self.addr}: AudioCodec {m[1]}")
                if self.args.opus and m[1] in (1, 2) and self.audio_opus != (m[1] == 2):
                    self.audio_opus = m[1] == 2
            elif t == 0x21:
                mode, kbps, fps = struct.unpack("<BIB", m[1:7])
                log(f"{self.addr}: SetMode mode={mode} bitrate={kbps} max_fps={fps}")
                self.kbps = kbps
                udp = self.udp
                if udp:
                    udp.set_rate(kbps)
                try:
                    self.switch_to = self.pick_stream(self.caps, mode)
                    for x in list(self.extras.values()):
                        x.switch_to = self.switch_to
                except ValueError as e:
                    log(f"{self.addr}: {e}")
            else:
                log(f"{self.addr}: {names.get(t, hex(t))} {m[1:].hex()}")

    def on_pad(self, m):
        """Touch, Pen (§3.10) and game controllers (§11): logged; south shakes the controller."""
        try:
            kind, f = gpads.decode(m)
        except ValueError as e:
            log(f"{self.addr}: malformed message {m[0]:#x} dropped: {e}")
            return
        if kind == "attach":
            self.send_msg(gpads.pad_result(f["pad"], 0 if f["pad"] < 4 else 1))
        elif kind == "state":
            on = f["held"] & gpads.buttons("south")
            self.send_msg(gpads.pad_rumble(f["pad"], 65535 if on else 0, 0))
        if not self.args.quiet_input:
            log(f"{self.addr}: {kind} {f}")


class ExtraStream(Session):
    """An extra stream (§13): the video part of a session once more, for another display. What it says
    travels in StreamData, but for its UDP path."""

    def __init__(self, session, number, display):
        super().__init__(session.sock, f"{session.addr} stream {number}", session.args, session.streams, session.trust, session.listener)
        self.session, self.number, self.display = session, number, display
        self.caps, self.hybrid, self.kbps = session.caps, session.hybrid, session.kbps
        self.sharp_idrs = getattr(session, "sharp_idrs", [])
        self.send_lock = threading.Lock()
        st = session.current
        session.send_msg(gs.state(number, True, display))
        self.send_msg(b"\x03" + self.config_body(st))
        if self.hybrid:
            self.send_msg(b"\x04" + self.config_body(self.streams["hevc444"]))
        if session.udp:
            self.offer_udp()
        threading.Thread(target=self.video_loop, args=(st,), daemon=True).start()

    def send_msg(self, pt):
        with self.send_lock:
            if self.alive:  # nothing about it after its StreamState closed
                self.session.send_msg(gs.data(self.number, pt))

    def end(self, reason):
        with self.send_lock:
            self.alive = False
            self.session.send_msg(gs.state(self.number, False, self.display, reason))
        if self.udp:
            self.udp.close()
        log(f"{self.addr}: ended, reason {reason}; sent {self.stats['frames']} frames of display {self.display}")

    def on_inner(self, m):
        t = m[0]
        if t == 0x10 and len(m) == 9:
            x, y = struct.unpack("<ff", m[1:9])
            self.session.pointer(self.number, x, y)
            if not self.args.quiet_input:
                log(f"{self.addr}: MouseMove x={x:.4f} y={y:.4f} on display {self.display}")
        elif t == gpads.PEN:
            self.on_pad(m)
        elif t == 0x15 and len(m) == 5:
            log(f"{self.addr}: ViewSize {'%dx%d' % struct.unpack('<HH', m[1:5])}")
        elif t == 0x20:
            log(f"{self.addr}: RequestKeyframe")
            self.restart.set()
        elif t == gu.MSG_UDP_ANSWER:
            if self.udp and self.udp.answer is None:
                self.udp.answer = time.monotonic(), gu.dec_udp_answer(m)["port"]
        elif t == gu.MSG_UDP_CLOSE:
            self.on_udp_close(m)


def stream_selftest(check):
    """§13 as a viewer sees it: what a session answers, without a connection."""
    args = argparse.Namespace(fps=200.0, switch_every=0, hybrid_period=60, quiet_input=True, max_streams=2)
    clip = argparse.Namespace(w=640, h=480, codec=2, chroma=0, path="-", aus=[(b"key", True), (b"delta", False)])
    sent = []
    s = Session(None, "selftest", args, {"h264": clip}, None)
    s.send_msg = sent.append
    s.caps, s.current, s.max_streams = 4 | CAP_DISPLAYS | gs.CAP_STREAMS, clip, 2
    s.mock_displays, s.streamed, s.selected = [BUILTIN, DELL_A, DELL_B, VIRTUAL], BUILTIN["id"], 0
    a, b, c = (d["id"] for d in (DELL_A, DELL_B, VIRTUAL))

    def states():
        got = [gs.decode(m, True)[1] for m in sent if m[0] == gs.MSG_STATE]
        return [(g["stream"], g["open"], g["display_id"], g["reason"]) for g in got]

    def inner(n):
        return [m[2] for m in list(sent) if m[0] == gs.MSG_DATA and m[1] == n]

    s.on_stream(gs.open_(1, a, 640, 480))
    deadline = time.monotonic() + 5
    while inner(1).count(0x40) < 3 and time.monotonic() < deadline:
        time.sleep(.005)
    check(states() == [(1, 1, a, 0)] and inner(1)[0] == 0x03 and 0x40 in inner(1), "a stream opens: StreamState, VideoConfig, frames")
    s.pointer(0, .5, .5)
    alone = not [m for m in sent if m[0] == 0x41]
    s.on_stream(gs.data(1, bytes([0x10]) + struct.pack("<ff", .25, .75)))
    there = inner(1).count(0x41) == 1
    s.pointer(0, .5, .5)
    check(alone and there and bytes([0x41]) + struct.pack("<ffB", .5, .5, 1) in sent,
          "CursorPos comes for the stream that the pointer is on")
    s.on_stream(gs.open_(1, b, 640, 480))
    check(len(states()) == 1, "StreamOpen for a number in use is dropped")
    s.on_stream(gs.open_(2, 999, 640, 480))
    s.on_stream(gs.open_(2, a, 640, 480))
    s.on_stream(gs.open_(2, BUILTIN["id"], 640, 480))
    s.on_stream(gs.open_(2, b, 640, 480))
    s.on_stream(gs.open_(3, c, 640, 480))
    check([x[3] for x in states()[1:4]] == [gs.R_NO_DISPLAY, gs.R_TAKEN, gs.R_TAKEN]
          and states()[4:] == [(2, 1, b, 0), (3, 0, c, gs.R_FULL)], "refusals: no such display, taken, too many")
    s.on_select_display(b)
    check(states()[-1] == (2, 0, b, gs.R_TAKEN) and sent[-1][0] == 0x07, "the main stream takes a display from another")
    s.on_stream(gs.close(0))
    check(states()[-1] == (0, 0, 0, 0) and s.paused and display_decode(sent[-1])[1]["streamed"] == 0, "StreamClose(0) pauses the main stream")
    s.on_stream(gs.open_(0, 0, 640, 480))
    check(states()[-1] == (0, 1, b, 0) and not s.paused and sent[-1][0] == 0x03, "StreamOpen(0) lets it go on")
    s.on_stream(gs.close(1))
    at = len(sent)
    time.sleep(.05)
    check(states()[-1] == (1, 0, a, gs.R_ASKED) and len(sent) == at and not s.extras, "nothing comes after StreamState closed")
    s.max_streams = 0
    s.on_stream(gs.open_(1, a, 640, 480))
    check(len(sent) == at, "without the capability it is dropped")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--identity", choices=("A", "B"),
                    help="Identity proofs (§2.8). A learns, B is proposed. In-memory keys only. B signs with R.")
    ap.add_argument("--bind", default="0.0.0.0")
    ap.add_argument("--port", type=int, default=7421)
    ap.add_argument("--udp", action="store_true", help="offer UDP video to direct viewers with caps bit 19")
    ap.add_argument("--udp-loss", type=float, default=0, metavar="PCT", help="drop outgoing UDP datagrams")
    ap.add_argument("--udp-reorder", type=float, default=0, metavar="PCT", help="delay outgoing datagrams by 3–8 ms")
    ap.add_argument("--udp-dup", type=float, default=0, metavar="PCT", help="duplicate outgoing datagrams")
    ap.add_argument("--udp-abandon", action="store_true", help="force abandonment of the first delta frame per epoch")
    ap.add_argument("--udp-block", action="store_true", help="never transmit UDP, including probe replies")
    ap.add_argument("--udp-die-after", type=float, default=math.inf, metavar="SECS",
                    help="stop UDP this long after setup and check that the viewer sends UdpClose reason 1")
    ap.add_argument("--udp-ignore-resync", action="store_true",
                    help="with --udp-abandon, ignore resync requests and check that the viewer sends UdpClose reason 2")
    ap.add_argument("--seed", type=int, default=1, help="seed for UDP impairments (default 1)")
    ap.add_argument("--fps", type=float, default=60.0)
    ap.add_argument("--name", default="mock-host")
    ap.add_argument("--host-type", choices=[*HOST_TYPES, "none"], default="mac",
                    help="the computer to say this is (§3.8); none = say nothing, like a host before 0.9.6")
    ap.add_argument("--card", action="append", metavar="IPV4", help="a network card in PowerCaps (§12.1); can be given several times")
    ap.add_argument("--power", type=int, default=0, metavar="BITS", help="the power commands in PowerCaps (§12.1), 31 = all; they are only played: all but a lock end the session")
    ap.add_argument("--power-flags", type=int, default=glide_power.UNLOCKS, metavar="BITS", help="PowerCaps flags (§12.1)")
    ap.add_argument("--power-answers", type=lambda s: [int(v) for v in s.split(",")], default=[], metavar="STATUS,…",
                    help="what the first power commands are answered with (§12.2), one after the other; then 0")
    ap.add_argument("--privacy", type=int, default=0, metavar="BITS", help="the privacy screen in PowerCaps (§12.1), 19 = as a Mac; the keys 1 to 8 end it for that reason (§12.4)")
    ap.add_argument("--privacy-ends-after", type=float, default=0, metavar="SECS", help="so long after such a key")
    ap.add_argument("--privacy-ends-when", metavar="FILE", help="also wait for FILE after the key, then create FILE.sent-REASON")
    ap.add_argument("--away", metavar="LINK|none|off", help="where this host says it can be reached from anywhere (AwayServer, §3.9); without it, nothing, like an older host")
    ap.add_argument("--glide-version", metavar="X.Y.Z", help="say this is the host's Glide (§3.11); without it, nothing, like an older host")
    ap.add_argument("--updated-by", choices=[*glide_update.HOW], default="itself", help="who updates it there")
    ap.add_argument("--update-to", metavar="X.Y.Z", help="what UpdateHost installs, played; without it, nothing newer is found")
    ap.add_argument("--hevc", default=os.path.join(HERE, "streams/hevc420_1440p.h265"))
    ap.add_argument("--hevc444", default=os.path.join(HERE, "streams/hevc444_1440p.h265"))
    ap.add_argument("--h264", default=os.path.join(HERE, "streams/h264_1440p.h264"))
    ap.add_argument("--switch-every", type=float, default=0, help="send a VideoConfig switching streams every N s")
    ap.add_argument("--hybrid-period", type=int, default=60,
                    help="hybrid mode (ClientHello mode 2): frames per cycle; a sharp 4:4:4 IDR at 2/3, rect-only base frames after")
    ap.add_argument("--first-picture-after", type=float, default=0, metavar="SECS",
                    help="no picture that long, like a desktop that asks somebody there first")
    ap.add_argument("--quiet-input", action="store_true")
    ap.add_argument("--no-audio", action="store_true", help="don't stream audio even if the client supports it")
    ap.add_argument("--opus", nargs="?", const="asked", choices=("asked", "only"),
                    help="offer sound as Opus (caps bit 10): when the viewer asks for it, or with 'only' from the start")
    ap.add_argument("--audio-freq", type=float, default=440.0, help="test tone frequency (Hz), left channel")
    ap.add_argument("--audio-right-freq", type=float, default=None, help="right channel frequency (default: same as left)")
    ap.add_argument("--audio-db", type=float, default=-12.0, help="tone level in dBFS (default -12)")
    ap.add_argument("--audio-burst", type=int, default=0,
                    help="frames per capture block (e.g. 1024 like ScreenCaptureKit); default 480 = 10 ms")
    ap.add_argument("--audio-drift-ppm", type=float, default=0.0, help="host audio clock error vs real time (ppm)")
    ap.add_argument("--audio-jitter-ms", type=float, default=0.0, help="random 0..N ms delay before each block is sent")
    ap.add_argument("--audio-pattern", metavar="ON_MS:OFF_MS", help="send audio ON_MS, then nothing for OFF_MS (silence gaps)")
    ap.add_argument("--connect", metavar="HOST:PORT",
                    help="reverse mode: dial out to a client running `glide-client --listen` (retries; re-dials after each session)")
    ap.add_argument("--once", action="store_true", help="with --connect: exit after one session")
    ap.add_argument("--key-file", default=os.path.join(HERE, ".mock-host-key"), help="mock host private key (created if missing)")
    ap.add_argument("--paired-file", default=os.path.join(HERE, ".mock-paired.json"), help="paired viewers (JSON list)")
    ap.add_argument("--pair", type=float, default=0, metavar="SECONDS", help="open the pairing window for N seconds at start")
    ap.add_argument("--pair-confirm", choices=["yes", "no", "ask"], default="ask",
                    help="the (mock) Mac user's answer to a pairing code; ask = type the code on this terminal (yes if not a tty)")
    ap.add_argument("--no-text", action="store_true", help="don't offer typed text (InputCaps bit 4), like a host before 0.10")
    ap.add_argument("--no-pen", action="store_true", help="take no touch and no pen (InputCaps bits 5 and 6)")
    ap.add_argument("--pad-status", type=int, default=0, metavar="N", help="PadCaps status (§11.2): 0 takes controllers, 3 is set not to")
    ap.add_argument("--v1-host", action="store_true", help="behave like an old v1 host (read 54 bytes, close)")
    ap.add_argument("--clip-text", help="clipboard text to push to the client ~2 s after connect")
    ap.add_argument("--clip-png", help="PNG file to push to the client ~2 s after connect")
    ap.add_argument("--clip-every", type=float, default=0, help="repeat the clipboard push every N s (text gets a counter)")
    ap.add_argument("--clip-bounce", action="store_true", help="send every received clipboard back once (echo test)")
    ap.add_argument("--clip-concealed", action="store_true", help="mark pushed clipboard content concealed (needs client caps bit 16)")
    ap.add_argument("--clip-clear", action="store_true", help="push a clipboard clear instead of content (needs client caps bit 16)")
    ap.add_argument("--clip-on-copy", metavar="TEXT", help="send this text when the C key is pressed while clipboard sync is on")
    ap.add_argument("--lock-on-key", action="store_true", help="say what the screen shows (§3.7): the desktop at the start, a usable lock screen after the Q key, the desktop again after Enter")
    ap.add_argument("--clip-png-on-copy", metavar="FILE", help="send this PNG then (with --clip-on-copy: next to the text)")
    ap.add_argument("--clip-formats", type=int, default=3, metavar="N", help="ClipboardCaps formats: 1 text, 2 PNG, 3 both (default)")
    ap.add_argument("--clip-max-bytes", type=int, default=CLIPBOARD_MAX, metavar="N", help="ClipboardCaps max_bytes")
    ap.add_argument("--clip-save", metavar="DIR", help="save received clipboard PNGs here")
    ap.add_argument("--selftest", action="store_true",
                    help="check codecs and vectors, run the impaired UDP loopback and exit")
    ap.add_argument("--file-vectors", metavar="OUT", help="write docs/file-transfer-vectors.json to OUT and exit")
    ap.add_argument("--display-vectors", metavar="OUT", help="write docs/display-vectors.json to OUT and exit")
    ap.add_argument("--no-display-match", action="store_true", help="Mac without window matching (§3.3)")
    ap.add_argument("--display-match-failure", choices=["restore", "late-restore", "virtual"],
                    help="fail one display restore (possibly after a new match) or virtual resize")
    ap.add_argument("--displays", type=int, default=2, help="number of Mac displays to pretend (§3.5, caps bit 13; 1-4)")
    ap.add_argument("--max-streams", type=int, default=3, metavar="N",
                    help="displays to stream beside the first at the same time (§13, caps bit 29); 0 = a host that can't")
    ap.add_argument("--display-unplug-after", type=float, default=0, metavar="SECONDS",
                    help="unplug the selected external display after N s, plug it back N s later (§3.5 hot-plug)")
    ap.add_argument("--input-vectors", metavar="OUT", help="write docs/input-vectors.json to OUT and exit")
    ap.add_argument("--sk-vectors", metavar="OUT", help="write docs/sk-vectors.json (security keys, §7) to OUT and exit")
    ap.add_argument("--usb-vectors", metavar="OUT", help="write docs/usb-vectors.json (USB redirection, §8) to OUT and exit")
    ap.add_argument("--no-files", action="store_true", help="don't negotiate file transfer (caps bit 11)")
    ap.add_argument("--file-recv", default=os.path.join(HERE, "../.dev/mock-recv"), help="save files from the viewer here")
    ap.add_argument("--file-send", nargs="+", metavar="PATH", help="offer these files/folders to the viewer ~2 s after connect")
    ap.add_argument("--file-pull", nargs="+", metavar="PATH", help="answer the viewer's FilePull (Ctrl+Alt+Shift+V) with these")
    ap.add_argument("--file-copy", nargs="+", metavar="PATH",
                    help="like a Finder copy of these: announce them for a paste on the viewer's PC (§6.7)")
    ap.add_argument("--file-copy-after", type=float, default=2, metavar="SECS", help="announce --file-copy this long after connect")
    ap.add_argument("--file-copy-delay-ms", type=int, default=0, metavar="MS", help="--file-copy: slow down by this much per 256 KiB")
    ap.add_argument("--file-copy-drop-after", type=int, default=0, metavar="BYTES",
                    help="--file-copy: drop the connection after this much of a fetch")
    ap.add_argument("--file-copy-corrupt", action="store_true", help="--file-copy: send wrong SHA-256 values")
    ap.add_argument("--no-file-clip", action="store_true", help="behave like a host without §6.7 (no FileCaps bit 2)")
    ap.add_argument("--file-decline", action="store_true", help="decline every offer from the viewer")
    ap.add_argument("--file-delay-ms", type=int, default=0, metavar="MS", help="slow transfers down by this much per 256 KiB")
    ap.add_argument("--file-drop-after", type=int, default=0, metavar="BYTES", help="close the connection once, after this much of a transfer")
    ap.add_argument("--file-resume", action="store_true", help="transfers go on after a lost connection (§6.9, FileCaps bit 4)")
    ap.add_argument("--folders", metavar="DIR", help="show this folder to the viewer (§15, FileCaps bit 5)")
    ap.add_argument("--file-evil", action="store_true", help="send adversarial offers (traversal, reserved names, bad SHA-256)")
    ap.add_argument("--file-max-total", type=int, default=8 << 30)
    ap.add_argument("--log-pings", action="store_true", help="log each Ping's queueing delay (input-priority check during transfers)")
    ap.add_argument("--file-max-files", type=int, default=10000)
    ap.add_argument("--latency-pattern", action="store_true",
                    help="stream a live-encoded block-code clock pattern (docs/LATENCY.md) instead of the files")
    ap.add_argument("--pattern-size", default="1280x720", help="--latency-pattern frame size (default 1280x720)")
    ap.add_argument("--pattern-cell", type=int, default=8, help="--latency-pattern cell size in px (default 8)")
    args = ap.parse_args()
    if not all(0 <= v <= 100 for v in (args.udp_loss, args.udp_reorder, args.udp_dup)):
        ap.error("UDP impairment percentages must be between 0 and 100")
    if not args.udp_die_after >= 0:
        ap.error("--udp-die-after must be nonnegative")
    args.udp_abandon |= args.udp_ignore_resync
    if args.selftest:
        sys.exit(0 if selftest() else 1)
    if args.file_vectors:
        open(args.file_vectors, "w").write(file_vectors_json())
        sys.exit(0)
    if args.display_vectors:
        open(args.display_vectors, "w").write(display_vectors_json())
        sys.exit(0)
    if args.input_vectors:
        open(args.input_vectors, "w").write(input_vectors_json())
        sys.exit(0)
    if args.sk_vectors:
        open(args.sk_vectors, "w").write(sk_vectors_json())
        sys.exit(0)
    if args.usb_vectors:
        open(args.usb_vectors, "w").write(usb_vectors_json())
        sys.exit(0)

    trust = Trust(args)

    streams = {}
    for key, path, codec, chroma in (("hevc", args.hevc, 1, 0), ("hevc444", args.hevc444, 1, 1), ("h264", args.h264, 2, 0)):
        if path and os.path.exists(path):
            streams[key] = Stream(path, codec, chroma)
    if not streams and not args.latency_pattern:
        sys.exit("no streams found; run tools/make_streams.sh")

    if args.connect:
        h, _, p = args.connect.rpartition(":")
        log(f"reverse mode: dialing {h}:{p}")
        while True:
            try:
                s = socket.create_connection((h, int(p)), timeout=3)
                s.settimeout(None)
            except OSError:
                time.sleep(1)
                continue
            a = f"{h}:{p}"
            log(f"{a}: connected (outbound)")
            listener = udp_listener(args, s)
            try:
                Session(s, a, args, streams, trust, listener).run()
            finally:
                if listener:
                    listener.sock.close()
            if args.once:
                return
            time.sleep(1)

    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind((args.bind, args.port))
    srv.listen(4)
    # If the platform has no IPv4 source-address control, share one bound socket per
    # local address instead. This also pins the source on multihomed hosts.
    pktinfo = sys.platform.startswith("linux") and hasattr(socket, "IP_PKTINFO")
    bind_local = args.udp and srv.getsockname()[0] == "0.0.0.0" and not pktinfo
    listeners = {}
    listener = None if bind_local else udp_listener(args, srv)
    log(f"mock host listening on {args.bind}:{args.port} ({args.fps:g} fps)")
    while True:
        s, addr = srv.accept()
        if bind_local:
            local = s.getsockname()[0]
            if local not in listeners:
                listeners[local] = udp_listener(args, s)
            listener = listeners[local]
        a = f"{addr[0]}:{addr[1]}"
        log(f"{a}: connected to {s.getsockname()[0]}")
        threading.Thread(target=Session(s, a, args, streams, trust, listener).run, daemon=True).start()


if __name__ == "__main__":
    main()
