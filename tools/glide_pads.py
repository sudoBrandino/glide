#!/usr/bin/env python3
"""Python reference for touch, pen and game controllers (docs/PROTOCOL.md §3.10, §11).

  python3 tools/glide_pads.py --vectors docs/pad-vectors.json   # write the shared vectors
  python3 tools/glide_pads.py --selftest

mock_host.py uses the codec to log what a viewer sends.
"""
import json, math, os, struct, sys

HERE = os.path.dirname(os.path.abspath(__file__))
VECTORS = os.path.join(HERE, "../docs/pad-vectors.json")

CAP_GAMEPADS, CAP_POINTER_INPUT = 1 << 26, 1 << 28
INPUT_CAPS_TOUCH, INPUT_CAPS_PEN = 1 << 5, 1 << 6
TOUCH_MAX, PADS_MAX = 10, 16
DOWN, MOVED, UP, CANCELLED = range(4)
PEN_IN_RANGE, PEN_TOUCHES, PEN_BARREL, PEN_BARREL_2, PEN_ERASER = 1, 2, 4, 8, 16
PEN_NO_ROTATION = 0xFFFF
PADS_OK, PADS_IMPOSSIBLE, PADS_MISSING, PADS_OFF = range(4)
PAD_RUMBLE = 1
PAD_XBOX, PAD_PLAYSTATION, PAD_NINTENDO = 1, 2, 3
BUTTONS = ("south", "east", "west", "north", "left_shoulder", "right_shoulder", "back", "start", "guide", "left_stick",
           "right_stick", "up", "down", "left", "right", "share", "paddle_1", "paddle_2", "paddle_3", "paddle_4", "touchpad")

TOUCH, PEN = 0x1B, 0x1C
PAD_CAPS, PAD_ATTACH, PAD_STATE, PAD_DETACH, PAD_RUMBLE_MSG, PAD_RESULT = range(0xD8, 0xDE)


def buttons(*names):
    return sum(1 << BUTTONS.index(n) for n in names)


def touch(*contacts):
    """`contacts`: (id, phase, x, y, pressure)."""
    return bytes([TOUCH, len(contacts)]) + b"".join(struct.pack("<BBffH", *c) for c in contacts)


def pen(flags, x, y, pressure, tilt_x=0, tilt_y=0, rotation=PEN_NO_ROTATION):
    return struct.pack("<BBffHbbH", PEN, flags, x, y, pressure, tilt_x, tilt_y, rotation)


def pad_caps(status, max_pads, features):
    return struct.pack("<BBBI", PAD_CAPS, status, max_pads, features)


def pad_attach(pad, kind, features):
    return struct.pack("<BBBI", PAD_ATTACH, pad, kind, features)


def pad_state(pad, held=0, lt=0, rt=0, lx=0, ly=0, rx=0, ry=0):
    return struct.pack("<BBIHHhhhh", PAD_STATE, pad, held, lt, rt, lx, ly, rx, ry)


def pad_detach(pad):
    return bytes([PAD_DETACH, pad])


def pad_rumble(pad, strong, weak):
    return struct.pack("<BBHH", PAD_RUMBLE_MSG, pad, strong, weak)


def pad_result(pad, result):
    return bytes([PAD_RESULT, pad, result])


# type -> (name, format, fields). Bytes after them are ignored.
PAD_MSGS = {
    PAD_CAPS: ("caps", "<BBI", ("status", "max_pads", "features")),
    PAD_ATTACH: ("attach", "<BBI", ("pad", "kind", "features")),
    PAD_STATE: ("state", "<BIHHhhhh", ("pad", "held", "lt", "rt", "lx", "ly", "rx", "ry")),
    PAD_DETACH: ("detach", "<B", ("pad",)),
    PAD_RUMBLE_MSG: ("rumble", "<BHH", ("pad", "strong", "weak")),
    PAD_RESULT: ("result", "<BB", ("pad", "result")),
}


def _coords(*v):
    if not all(math.isfinite(c) and abs(c) <= 1000 for c in v):
        raise ValueError("coordinate out of range")


def decode(m):
    """-> (kind, fields); raises ValueError for a message that a receiver drops."""
    if not m:
        raise ValueError("empty")
    t, body = m[0], m[1:]
    if t == TOUCH:
        if not body or not 1 <= body[0] <= TOUCH_MAX or len(body) != 1 + 12 * body[0]:
            raise ValueError("bad touch count or length")
        contacts = list(struct.iter_unpack("<BBffH", body[1:]))
        for c in contacts:
            _coords(c[2], c[3])
        if any(c[1] > CANCELLED for c in contacts) or len({c[0] for c in contacts}) != len(contacts):
            raise ValueError("unknown phase, or a finger twice")
        return "touch", {"contacts": contacts}
    if t == PEN:
        if len(body) != 15:
            raise ValueError("bad pen length")
        f = dict(zip(("flags", "x", "y", "pressure", "tilt_x", "tilt_y", "rotation"), struct.unpack("<BffHbbH", body)))
        _coords(f["x"], f["y"])
        return "pen", f
    if t in PAD_MSGS:
        name, fmt, fields = PAD_MSGS[t]
        if len(body) < struct.calcsize(fmt):
            raise ValueError("truncated")
        f = dict(zip(fields, struct.unpack_from(fmt, body)))
        if f.get("pad", 0) >= PADS_MAX:
            raise ValueError("no such pad")
        return name, f
    raise ValueError(f"not a touch, pen or controller message: {t:#x}")


def encode(kind, f):
    if kind == "touch":
        return touch(*f["contacts"])
    return {"pen": pen, "caps": pad_caps, "attach": pad_attach, "state": pad_state, "detach": pad_detach,
            "rumble": pad_rumble, "result": pad_result}[kind](**f)


def messages():
    return [
        ("InputCapsTouchPen", bytes([0x44]) + struct.pack("<I", INPUT_CAPS_TOUCH | INPUT_CAPS_PEN)),
        ("TouchDown", touch((1, DOWN, 0.5, 0.25, 0))),
        ("TouchTwoFingers", touch((1, MOVED, 0.5, 0.5, 0x8000), (7, UP, 1.0, 0.0, 0))),
        ("TouchCancelled", touch((255, CANCELLED, 0.0, 0.0, 0))),
        ("PenTouches", pen(PEN_IN_RANGE | PEN_TOUCHES, 0.5, 0.5, 0x8000, 30, -10)),
        ("PenHoversWithBarrel", pen(PEN_IN_RANGE | PEN_BARREL, 0.25, 0.75, 0, 0, 0, 90)),
        ("PenEraser", pen(PEN_IN_RANGE | PEN_TOUCHES | PEN_ERASER, 0.25, 0.75, 65535, -90, 90, 359)),
        ("PenGone", pen(0, 0.0, 0.0, 0)),
        ("PadCaps", pad_caps(PADS_OK, 4, PAD_RUMBLE)),
        ("PadCapsMissing", pad_caps(PADS_MISSING, 0, 0)),
        ("PadAttach", pad_attach(0, PAD_XBOX, PAD_RUMBLE)),
        ("PadState", pad_state(0, buttons("south", "up"), 0, 65535, -32768, 32767)),
        ("PadStateRightStick", pad_state(15, buttons("guide", "touchpad"), 1, 0, 0, 0, -1, 256)),
        ("PadDetach", pad_detach(0)),
        ("PadRumble", pad_rumble(0, 65535, 0x8000)),
        ("PadResult", pad_result(0, 0)),
    ]


def malformed():
    one = touch((1, DOWN, 0.5, 0.25, 0))
    return [
        ("touch without a finger", bytes([TOUCH, 0])),
        ("eleven fingers", touch(*[(i, DOWN, 0.5, 0.5, 0) for i in range(11)])),
        ("fewer fingers than announced", bytes([TOUCH, 2]) + one[2:]),
        ("more bytes than fingers", one + b"\0"),
        ("the same finger twice", touch((1, DOWN, 0.5, 0.5, 0), (1, UP, 0.5, 0.5, 0))),
        ("an unknown phase", touch((1, 4, 0.5, 0.5, 0))),
        ("touch at NaN", touch((1, DOWN, math.nan, 0.5, 0))),
        ("touch far outside", touch((1, DOWN, 0.5, 1001.0, 0))),
        ("pen at infinity", pen(PEN_IN_RANGE, math.inf, 0.5, 0)),
        ("a pen message cut short", pen(PEN_IN_RANGE, 0.5, 0.5, 0)[:-1]),
        ("a pen message too long", pen(PEN_IN_RANGE, 0.5, 0.5, 0) + b"\0"),
        ("PadState cut short", pad_state(0)[:-1]),
        ("PadState for pad 16", pad_state(16)),
        ("PadAttach for pad 255", pad_attach(255, 0, 0)),
        ("PadDetach without a pad", bytes([PAD_DETACH])),
    ]


def vectors_json():
    rows = lambda l: ",\n".join("  " + json.dumps({"name": n, "hex": b.hex()}) for n, b in l)
    return ('{\n "comment": ' + json.dumps("Generated by tools/glide_pads.py --vectors; checked by glide-selftest, cargo test and "
                                           "mock_host.py --selftest (docs/PROTOCOL.md \u00a73.10, \u00a711).")
            + ',\n "messages": [\n' + rows(messages()) + '\n ],\n "malformed": [\n' + rows(malformed()) + "\n ]\n}\n")


def selftest(check):
    try:
        with open(VECTORS, encoding="utf-8") as f:
            disk = f.read()
    except OSError:
        disk = ""
    check(disk == vectors_json(), "docs/pad-vectors.json is up to date (glide_pads.py --vectors)")

    def refused(b):
        try:
            decode(b)
        except ValueError:
            return True
        return False

    for name, b in messages()[1:]:
        check(encode(*decode(b)) == b, f"{name} decode/encode roundtrip")
        check(all(refused(b[:n]) for n in range(len(b))), f"{name} truncation refused")
    for name, b in malformed():
        check(refused(b), f"refused: {name}")
    check(decode(pad_detach(3) + b"later")[1] == {"pad": 3}, "bytes after a controller message are ignored")


def main():
    if len(sys.argv) == 3 and sys.argv[1] == "--vectors":
        with open(sys.argv[2], "w", encoding="utf-8", newline="\n") as f:
            f.write(vectors_json())
    elif sys.argv[1:] == ["--selftest"]:
        failed = []
        selftest(lambda ok, what: ok or failed.append(what))
        if failed:
            sys.exit("FAILED: " + "; ".join(failed))
        print("glide_pads: ok")
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()
