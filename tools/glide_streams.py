"""Reference for Glide's "every display at once" (docs/PROTOCOL.md §13): the messages, the crossing
rule for the pointer and the arranging rule for full screen. Written from the spec, independent of
the Swift and Rust code. tools/mock_host.py uses it to send several displays.

  python3 tools/glide_streams.py --vectors OUT   write docs/stream-vectors.json to OUT
  python3 tools/glide_streams.py --selftest      check the committed vectors and the codec
"""
import json, os, struct, sys

import glide_pads

HERE = os.path.dirname(os.path.abspath(__file__))

CAP_STREAMS = 1 << 29
MSG_CAPS, MSG_OPEN, MSG_CLOSE, MSG_STATE, MSG_DATA, MSG_FOCUS = range(0xE8, 0xEE)
VERSION = 1
MAX_STREAM = 15
R_ASKED, R_NO_DISPLAY, R_TAKEN, R_FULL, R_FAILED = range(5)
# Inner message types a StreamData may carry.
FROM_HOST = {0x03: "VideoConfig", 0x04: "SharpLayerConfig", 0x40: "VideoFrame", 0x41: "CursorPos", 0xB0: "UdpOffer", 0xB2: "VideoPath"}
FROM_VIEWER = {0x10: "MouseMove", 0x15: "ViewSize", 0x1B: "Touch", 0x1C: "Pen", 0x20: "RequestKeyframe", 0xB1: "UdpAnswer", 0xB3: "UdpClose"}
MAX_ARRANGED = 8
TURNED = 300  # cost of a tall display on a wide monitor, or the other way round


class DecodeError(ValueError):
    pass


def caps(max_streams, version=VERSION):
    return bytes([MSG_CAPS, version, max_streams])


def open_(stream, display, w, h):
    return struct.pack("<BBIHH", MSG_OPEN, stream, display, w, h)


def close(stream):
    return bytes([MSG_CLOSE, stream])


def state(stream, is_open, display, reason=0):
    return struct.pack("<BBBIB", MSG_STATE, stream, int(is_open), display, reason)


def data(stream, inner):
    return bytes([MSG_DATA, stream]) + inner


def focus(stream):
    return bytes([MSG_FOCUS, stream])


def decode(m, from_host):
    """One §13 message -> (name, fields). DecodeError = the receiver drops it."""
    def need(n):
        if len(m) != n:
            raise DecodeError("length")

    def number(n, least):
        if not least <= n <= MAX_STREAM:
            raise DecodeError("stream number")
        return n

    if not m:
        raise DecodeError("empty")
    t = m[0]
    if t == MSG_CAPS and from_host:
        need(3)
        if m[1] != VERSION or not 1 <= m[2] <= MAX_STREAM:
            raise DecodeError("StreamCaps")
        return "StreamCaps", {"version": m[1], "max_streams": m[2]}
    if t == MSG_STATE and from_host:
        need(8)
        _, s, st, d, r = struct.unpack("<BBBIB", m)
        if st > 1:
            raise DecodeError("StreamState state")
        return "StreamState", {"stream": number(s, 0), "open": st, "display_id": d, "reason": r}
    if t == MSG_OPEN and not from_host:
        need(10)
        _, s, d, w, h = struct.unpack("<BBIHH", m)
        return "StreamOpen", {"stream": number(s, 0), "display_id": d, "view_w": w, "view_h": h}
    if t in (MSG_CLOSE, MSG_FOCUS) and not from_host:
        need(2)
        return ("StreamClose" if t == MSG_CLOSE else "StreamFocus"), {"stream": number(m[1], 0)}
    if t == MSG_DATA:
        if len(m) < 3:
            raise DecodeError("length")
        number(m[1], 1)
        if m[2] not in (FROM_HOST if from_host else FROM_VIEWER):
            raise DecodeError("inner type")
        return "StreamData", {"stream": m[1], "inner": m[2:].hex()}
    raise DecodeError("type/direction")


# ------------------------------------------------------------------ the two rules

def cross(displays, shown, from_, x, y):
    """The crossing rule. `displays`: (id, x, y, w, h) in list order; `shown`: ids with a stream."""
    if 0 <= x <= 1 and 0 <= y <= 1:
        return from_, x, y
    here = next((d for d in displays if d[0] == from_), None)
    if here:
        px, py = here[1] + x * here[3], here[2] + y * here[4]
        for i, dx, dy, w, h in displays:
            if i in shown and dx <= px < dx + w and dy <= py < dy + h:
                return i, (px - dx) / w, (py - dy) / h
    return from_, min(max(x, 0.0), 1.0), min(max(y, 0.0), 1.0)


def _places(rects):
    x0, y0 = min(r[0] for r in rects), min(r[1] for r in rects)
    w, h = max(r[0] + r[2] for r in rects) - x0, max(r[1] + r[3] for r in rects) - y0
    s = max(w, h, 1)
    return [((2 * (x - x0) + rw + s - w) * 500 // s, (2 * (y - y0) + rh + s - h) * 500 // s, rh > rw) for x, y, rw, rh in rects]


def arrange_cost(displays, monitors, got):
    pairs = [(d, monitors[k]) for d, k in zip(displays, got) if k is not None]
    a, b = _places([p[0] for p in pairs]), _places([p[1] for p in pairs])
    return sum(abs(p[0] - q[0]) + abs(p[1] - q[1]) + (TURNED if p[2] != q[2] else 0) for p, q in zip(a, b))


def arrange(displays, monitors):
    """The arranging rule: for each display the monitor's index, or None. Rectangles are (x, y, w, h)."""
    n, m = min(len(displays), MAX_ARRANGED), min(len(monitors), MAX_ARRANGED)
    rest = [None] * (len(displays) - n)
    if n == 0 or m == 0:
        return [None] * n + rest
    best = [None, None]

    def go(got, spare):
        if len(got) == n:
            c = arrange_cost(displays[:n], monitors, got)
            if best[0] is None or c < best[0]:  # among equals the first: the search goes in the tie rule's order
                best[:] = [c, got]
            return
        for k in range(m):
            if k not in got:
                go(got + [k], spare)
        if spare:
            go(got + [None], spare - 1)

    go([], n - min(n, m))
    return best[1] + rest


# ------------------------------------------------------------------ vectors

MOVE = bytes([0x10]) + struct.pack("<ff", 0.5, 0.25)
TOUCH = glide_pads.touch((7, glide_pads.DOWN, 0.5, 0.25, 0))
PEN = glide_pads.pen(glide_pads.PEN_IN_RANGE, 0.5, 0.25, 0, 30, -10)
CONFIG = bytes([0x03]) + struct.pack("<HHBBBf", 2560, 1440, 1, 0, 0, 1.0)

MESSAGES = [  # name, from_host, bytes
    ("StreamCaps", True, caps(7)),
    ("StreamOpen", False, open_(1, 5, 2560, 1440)),
    ("StreamOpen", False, open_(0, 0, 1920, 1080)),
    ("StreamClose", False, close(1)),
    ("StreamClose", False, close(0)),
    ("StreamState", True, state(1, True, 5)),
    ("StreamState", True, state(1, False, 5, R_TAKEN)),
    ("StreamState", True, state(0, False, 0)),
    ("StreamFocus", False, focus(1)),
    ("StreamData", False, data(1, MOVE)),
    ("StreamData", False, data(2, TOUCH)),
    ("StreamData", False, data(2, PEN)),
    ("StreamData", True, data(15, CONFIG)),
]

BAD = [  # why, from_host, bytes
    ("another version", True, caps(7, version=2)),
    ("no streams", True, caps(0)),
    ("too many streams", True, caps(16)),
    ("stream number over 15", False, open_(16, 5, 1, 1)),
    ("short", False, open_(1, 5, 1, 1)[:-1]),
    ("trailing byte", False, close(1) + b"\0"),
    ("unknown state", True, bytes([MSG_STATE, 1, 2, 0, 0, 0, 0, 0])),
    ("StreamData for the main stream", False, data(0, MOVE)),
    ("StreamData without a message", False, data(1, b"")),
    ("a StreamData in a StreamData", False, data(1, data(2, MOVE))),
    ("a key in a StreamData", False, data(1, bytes([0x13, 4, 0, 1]))),
    ("a clipboard in a StreamData", True, data(1, bytes([0x50, 0, 0, 0, 0, 0]))),
    ("the host's message from the viewer", False, data(1, CONFIG)),
    ("the viewer's message from the host", True, data(1, MOVE)),
    ("touch from the host", True, data(1, TOUCH)),
    ("everything let go in a StreamData", False, data(1, bytes([0x14]))),
    ("a game controller in a StreamData", False, data(1, bytes([0xDB, 0]))),
    ("a display mode in a StreamData", False, data(1, bytes([0x16, 4]))),
    ("a power message in a StreamData", False, data(1, bytes([0xD0, 0]))),
    ("a secure screen in a StreamData", True, data(1, bytes([0xC0, 1, 0]))),
    ("StreamOpen from the host", True, open_(1, 5, 1, 1)),
    ("reserved type", True, bytes([0xEE, 1])),
]

DESK = [(1, 0, 0, 1920, 1080), (2, 1920, -200, 2560, 1440), (3, -1080, 0, 1080, 1920)]
CROSS = [  # what, shown, from, x, y
    ("inside stays", [1, 2, 3], 1, 0.25, 0.75),
    ("the right edge itself stays", [1, 2, 3], 1, 1.0, 0.5),
    ("over the right edge", [1, 2, 3], 1, 1.5, 0.5),
    ("over the left edge", [1, 2, 3], 1, -0.25, 0.5),
    ("back again", [1, 2, 3], 2, -0.375, 0.5),
    ("a display without a stream", [1, 3], 1, 1.5, 0.5),
    ("nothing there", [1, 2, 3], 1, 0.5, 1.5),
    ("across a display to the next but one", [1, 2, 3], 3, 3.5, 0.25),
    ("a display that left the list", [1, 2, 3], 9, 1.5, -0.5),
]

ROW3 = [(0, 0, 1920, 1080), (1920, 0, 1920, 1080), (3840, 0, 1920, 1080)]
ARRANGE = [  # what, displays, monitors
    ("one on one", [(0, 0, 1512, 982)], [(0, 0, 3840, 2160)]),
    ("the same row", ROW3, ROW3),
    ("monitors listed in another order", ROW3, [ROW3[1], ROW3[2], ROW3[0]]),
    ("another size, main display in the middle", [(-1920, 0, 1920, 1080), (0, 0, 1512, 982), (1512, 0, 2560, 1440)], [(0, 0, 2560, 1440), (-2560, 0, 2560, 1440), (2560, 0, 2560, 1440)]),
    ("one above the other", [(0, 0, 1920, 1080), (0, 1080, 1512, 982)], [(0, 1440, 2560, 1440), (0, 0, 2560, 1440)]),
    ("the tall one goes to the tall one", [(0, 0, 1080, 1920), (1080, 0, 1920, 1080)], [(0, 0, 1920, 1080), (1920, 0, 1080, 1920)]),
    ("more displays than monitors", ROW3, ROW3[:2]),
    ("more monitors than displays", ROW3[:2], ROW3),
    ("two of three in a row", [(0, 0, 1920, 1080), (0, 1080, 1920, 1080)], [(0, 0, 1920, 1080), (1920, 0, 1920, 1080), (1920, 1080, 1920, 1080)]),
    ("equal costs", [(0, 0, 100, 100), (0, 0, 100, 100)], [(0, 0, 100, 100), (0, 0, 100, 100)]),
    ("no monitor", ROW3[:1], []),
    ("no display", [], ROW3),
    ("only eight count", [(i * 100, 0, 100, 100) for i in range(9)], [(i * 100, 0, 100, 100) for i in range(9)]),
]


def vectors_json():
    j = lambda v: json.dumps(v, ensure_ascii=True)
    rows = lambda items: "[\n" + ",\n".join("  " + j(x) for x in items) + "\n ]"
    crossed = []
    for what, shown, f, x, y in CROSS:
        i, nx, ny = cross(DESK, shown, f, x, y)
        crossed.append({"what": what, "shown": shown, "from": f, "x": x, "y": y, "to": i, "to_x": nx, "to_y": ny})
    parts = {
        "comment": j("Generated by tools/glide_streams.py --vectors (docs/PROTOCOL.md §13); checked by "
                     "glide_streams.py --selftest, glide-selftest and cargo test."),
        "constants": j({"cap_bit": 29, "version": VERSION, "max_stream": MAX_STREAM, "from_host": sorted(FROM_HOST), "from_viewer": sorted(FROM_VIEWER)}),
        "messages": rows({"name": n, "from_host": h, "fields": decode(b, h)[1], "hex": b.hex()} for n, h, b in MESSAGES),
        "bad_messages": rows({"why": w, "from_host": h, "hex": b.hex()} for w, h, b in BAD),
        "desk": rows(DESK),
        "cross": rows(crossed),
        "arrange": rows({"what": w, "displays": d, "monitors": m, "expect": arrange(d, m)} for w, d, m in ARRANGE),
    }
    return "{\n" + ",\n".join(f' "{k}": {v}' for k, v in parts.items()) + "\n}\n"


def selftest():
    fails = 0

    def check(ok, what):
        nonlocal fails
        fails += not ok
        print(("ok   " if ok else "FAIL ") + what)

    try:
        disk = open(os.path.join(HERE, "../docs/stream-vectors.json")).read()
    except OSError:
        disk = ""
    check(disk == vectors_json(), "docs/stream-vectors.json is up to date (--vectors)")
    for name, h, b in MESSAGES:
        check(decode(b, h)[0] == name, f"{name} {b.hex()} decodes")
    for why, h, b in BAD:
        try:
            decode(b, h)
            check(False, f"refused: {why}")
        except DecodeError:
            check(True, f"refused: {why}")
    for h, allowed in ((True, FROM_HOST), (False, FROM_VIEWER)):
        passed = set()
        for t in range(256):
            try:
                decode(data(1, bytes([t]) + bytes(20)), h)
                passed.add(t)
            except DecodeError:
                pass
        check(passed == set(allowed), f"only the listed types pass in a StreamData from the {'host' if h else 'viewer'}")
    # The search against every possible assignment, for small sets.
    import itertools, random
    rng, ok = random.Random(1), True
    for _ in range(300):
        rect = lambda: (rng.randrange(-4, 5) * 500, rng.randrange(-2, 3) * 500, rng.choice((800, 1080, 1920)), rng.choice((800, 1080, 1920)))
        ds, ms = [rect() for _ in range(rng.randrange(1, 5))], [rect() for _ in range(rng.randrange(1, 5))]
        slots = list(range(len(ms))) + [None] * len(ds)
        options = {p for p in itertools.permutations(slots, len(ds)) if sum(k is not None for k in p) == min(len(ds), len(ms))}
        want = min(options, key=lambda p: (arrange_cost(ds, ms, p), [99 if k is None else k for k in p]))
        ok &= arrange(ds, ms) == list(want)
    check(ok, "arrange finds the cheapest of all assignments, the first among equals")
    print("selftest:", "FAILED" if fails else "ok")
    return fails


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--vectors":
        open(sys.argv[2], "w").write(vectors_json())
    elif sys.argv[1:] == ["--selftest"]:
        sys.exit(1 if selftest() else 0)
    else:
        sys.exit(__doc__)
