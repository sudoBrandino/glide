#!/usr/bin/env python3
"""Reference for the inner connection of secure screens (docs/PROTOCOL.md §10): two handshakes,
every message, messages that must be refused, and which phase accepts which message.

  python3 tools/glide_secure.py --vectors OUT     write docs/secure-vectors.json

Written from the text of the protocol, independently of the Rust and Swift code.
"""
import hashlib, json, os, struct, sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import glide_noise as gn  # noqa: E402

MAGIC = b"GLS1"
VERSION = 1
PROLOGUE = b"glide secure screens v1"
COMMIT_LABEL = b"glide-secure-v1 pair commit"
SAS_LABEL = b"glide-secure-v1 sas"
assert len(PROLOGUE) == 23

# §10.4, "only these are allowed"
KEYS = [(0x04, 0x27), (0x28, 0x2C), (0x2D, 0x38), (0x3A, 0x45), (0x4A, 0x52), (0x54, 0x63),
        (0x64, 0x64), (0x87, 0x87), (0x89, 0x89)]


def client_preamble():
    return MAGIC + struct.pack("<HH", VERSION, VERSION) + bytes(16)


def host_preamble(status=gn.ST_OK):
    return MAGIC + struct.pack("<HH", VERSION, status)


def session(inp, viewer_s, broker_s):
    """One inner connection from fixed inputs, up to the first messages of the phase `running`."""
    fixed = lambda k: bytes.fromhex(inp[k])  # noqa: E731
    n_v, n_h = fixed("viewer_nonce"), fixed("broker_nonce")
    pre = client_preamble()
    ini = gn.HandshakeXX(True, viewer_s, PROLOGUE + pre, gn.priv_from(fixed("viewer_ephemeral")))
    res = gn.HandshakeXX(False, broker_s, PROLOGUE + pre, gn.priv_from(fixed("broker_ephemeral")))
    commitment = hashlib.sha256(COMMIT_LABEL + n_h).digest()
    msg1 = ini.write_message()
    res.read_message(msg1)
    msg2 = res.write_message(struct.pack("<HB", VERSION, inp["broker_flags"]) + commitment)
    ini.read_message(msg2)
    msg3 = ini.write_message(gn.msg3_payload(inp["viewer_flags"], n_v, inp["viewer_name"]))
    res.read_message(msg3)
    h = ini.handshake_hash()
    assert h == res.handshake_hash() and ini.rs == gn.raw_pub(broker_s) and res.rs == gn.raw_pub(viewer_s)
    c2s, s2c = ini.split()
    sas = int.from_bytes(hashlib.sha256(SAS_LABEL + h + n_v + n_h).digest()[:4], "big") % 1_000_000

    flights = [("viewer", pre + gn.frame(msg1)), ("broker", host_preamble() + gn.frame(msg2)), ("viewer", gn.frame(msg3))]
    out = dict(inp)
    out.update({"msg1": msg1.hex(), "msg2": msg2.hex(), "msg3": msg3.hex(), "handshake_hash": h.hex(),
                "c2s_key": c2s.k.hex(), "s2c_key": s2c.k.hex(), "commitment": commitment.hex(),
                "sas": gn.sas_text(sas)})
    records = []

    def say(who, plaintext):
        r = gn.record(c2s if who == "viewer" else s2c, plaintext)
        records.append({"from": who, "plaintext": plaintext.hex(), "record": r.hex()})
        flights.append((who, r))

    if inp["kind"] == "pairing":
        say("broker", b"\x09" + n_h)
        say("broker", b"\x08\x00")
        say("viewer", b"\x0a\x01")
    challenge = bytes(range(0x50, 0x60))
    say("broker", screen(0, 0, 3, 0))
    say("broker", b"\x20" + challenge)
    say("viewer", b"\x30" + challenge)
    out["records"] = records
    out["flights"] = [{"from": f, "bytes": b.hex()} for f, b in flights]
    return out


def screen(prompt, kind, access, reason):
    return b"\x21" + struct.pack("<QBBB", prompt, kind, access, reason)


def inp(kind, body=b"", prompt=0x0102030405060708, challenge=bytes(range(16)), pad=8):
    return b"\x32" + challenge + struct.pack("<Q", prompt) + bytes([kind]) + body.ljust(pad, b"\0")


def key(usage, modifiers=0):
    return inp(0, struct.pack("<HB", usage, modifiers))


def frame(prompt, frame_id, flags, data):
    return b"\x23" + struct.pack("<QIB", prompt, frame_id, flags) + data


def messages():
    c = bytes(range(16))
    p = 0x0102030405060708
    to_broker = [
        ("PairConfirm", {"yes": True}, b"\x0a\x01"),
        ("PairConfirm", {"yes": False}, b"\x0a\x00"),
        ("Alive", {"challenge": c.hex()}, b"\x30" + c),
        ("Shown", {"prompt": str(p), "frame_id": 7}, b"\x31" + struct.pack("<QI", p, 7)),
        ("KeyPress", {"usage": 0x1C, "modifiers": 4}, key(0x1C, 4)),
        ("KeyPress", {"usage": 0x89, "modifiers": 15}, key(0x89, 15)),
        ("Pointer", {"x": 0, "y": 65535}, inp(1, struct.pack("<HH", 0, 65535))),
        ("Click", {"x": 1, "y": 258, "button": 1}, inp(2, struct.pack("<HHB", 1, 258, 1))),
        ("Wheel", {"x": 3, "y": 4, "dy": -120}, inp(3, struct.pack("<HHh", 3, 4, -120))),
        ("SecureAttention", {}, inp(4)),
        ("DropSeen", {"drop": 9}, b"\x33" + struct.pack("<I", 9)),
        ("NeedKeyframe", {"prompt": str(p)}, b"\x34" + struct.pack("<Q", p)),
        ("ShowSignIn", {}, b"\x35"),
    ]
    to_viewer = [
        ("AuthResult", {"code": 0}, b"\x08\x00"),
        ("AuthResult", {"code": 3}, b"\x08\x03"),
        ("PairReveal", {"nonce": bytes(range(32)).hex()}, b"\x09" + bytes(range(32))),
        ("Challenge", {"challenge": c.hex()}, b"\x20" + c),
        ("Screen", {"prompt": "0", "screen": 0, "access": 3, "reason": 0}, screen(0, 0, 3, 0)),
        ("Screen", {"prompt": str(p), "screen": 1, "access": 3, "reason": 0}, screen(p, 1, 3, 0)),
        ("Screen", {"prompt": str(2**64 - 1), "screen": 2, "access": 1, "reason": 0}, screen(2**64 - 1, 2, 1, 0)),
        ("Screen", {"prompt": "0", "screen": 1, "access": 0, "reason": 1}, screen(0, 1, 0, 1)),
        ("Screen", {"prompt": "0", "screen": 3, "access": 0, "reason": 4}, screen(0, 3, 0, 4)),
        ("Screen", {"prompt": "0", "screen": 4, "access": 0, "reason": 0}, screen(0, 4, 0, 0)),
        ("Screen", {"prompt": "0", "screen": 2, "access": 0, "reason": 5}, screen(0, 2, 0, 5)),
        ("Screen", {"prompt": "0", "screen": 2, "access": 0, "reason": 6}, screen(0, 2, 0, 6)),
        ("ScreenVideo", {"width": 3840, "height": 2160}, b"\x22" + struct.pack("<HH", 3840, 2160)),
        ("Frame", {"prompt": str(p), "frame_id": 1, "keyframe": True, "data": "0000000167"},
         frame(p, 1, 1, bytes.fromhex("0000000167"))),
        ("Frame", {"prompt": str(p), "frame_id": 2, "keyframe": False, "data": "0000000141"},
         frame(p, 2, 0, bytes.fromhex("0000000141"))),
        ("InputDropped", {"drop": 9, "reason": 2}, b"\x24" + struct.pack("<IB", 9, 2)),
        ("InputDropped", {"drop": 10, "reason": 3, "seconds": 900}, b"\x24" + struct.pack("<IBH", 10, 3, 900)),
        # One that nobody knows yet: a viewer takes it, and ignores what follows.
        ("InputDropped", {"drop": 11, "reason": 4}, b"\x24" + struct.pack("<IB", 11, 4)),
        ("KeyHeld", {"usage": 0xE2}, b"\x25" + struct.pack("<H", 0xE2)),
        ("LockResult", {"state": 0}, b"\x26\x00"),
        ("LockResult", {"state": 1}, b"\x26\x01"),
    ]
    bad_to_broker = [("empty", b""), ("a message for the other side", b"\x20" + c), ("an outer message", b"\x02" + c),
                     ("PairConfirm 2", b"\x0a\x02"), ("unknown input", inp(5)), ("unknown input", inp(255)),
                     ("unknown modifier", key(4, 16)), ("unknown button", inp(2, struct.pack("<HHB", 1, 1, 2)))]
    bad_to_broker += [("a key that isn't allowed", key(u)) for u in
                      (0, 3, 0x39, 0x46, 0x47, 0x48, 0x49, 0x53, 0x65, 0x86, 0x88, 0x8A, 0xE0, 0xE1, 0xE3, 0xE7, 0x0104, 0xFFFF)]
    # The used bytes of each body; the others must be 0.
    for kind, used, body in ((0, 3, struct.pack("<HB", 4, 0)), (1, 4, b""), (2, 5, b""), (3, 6, b""), (4, 0, b"")):
        for at in range(used, 8):
            b = bytearray(body.ljust(8, b"\0"))
            b[at] = 1
            bad_to_broker.append((f"unused byte {at} of input {kind}", inp(kind, bytes(b))))
    bad_to_viewer = [("empty", b""), ("a message for the other side", b"\x30" + c), ("an outer message", b"\x02" + c),
                     ("too many tries, without the seconds", b"\x24" + struct.pack("<IB", 1, 3)), ("LockResult 2", b"\x26\x02"),
                     ("a frame without a prompt", frame(0, 1, 1, b"\0\0\0\1")), ("a frame without data", frame(p, 1, 1, b"")),
                     ("unknown frame flag", frame(p, 1, 2, b"\0\0\0\1")), ("unknown frame flag", frame(p, 1, 3, b"\0\0\0\1"))]
    bad_to_viewer += [(f"picture of {w} x {h}", b"\x22" + struct.pack("<HH", w, h)) for w, h in
                      ((0, 0), (0, 2), (2, 0), (1921, 1080), (1920, 1079), (3842, 2160), (3840, 2162), (65534, 2))]
    good = {(k, a): pr for k in range(5) for a in (0, 1, 3) for pr in (0, 1)
            if (a == 3 if k == 0 else a == 0 if k == 4 else True) and pr == (0 if k == 0 or a == 0 else 1)}
    for k in range(6):
        for a in range(5):
            for pr in (0, 1):
                if good.get((k, a)) != pr:
                    bad_to_viewer.append((f"Screen {k} with access {a} and prompt {pr}", screen(pr, k, a, 0)))
    bad_to_viewer.append(("Screen with an unknown reason", screen(0, 2, 0, 7)))
    # The clock belongs to the lock screen without access.
    bad_to_viewer += [(f"Screen {k} with access {a} and reason {r}", screen(pr, k, a, r)) for r in (5, 6)
                      for k, a, pr in ((0, 3, 0), (1, 0, 0), (2, 1, 1), (2, 3, 1), (3, 0, 0), (4, 0, 0))]
    # Every message with a fixed size: one byte less and one more.
    for ok, bad in ((to_broker, bad_to_broker), (to_viewer, bad_to_viewer)):
        for name, fields, b in ok:
            if name != "Frame":
                bad.append((name + ", a byte short", b[:-1]))
                if name != "InputDropped" or fields["reason"] < 4:
                    bad.append((name + ", a byte too long", b + b"\0"))
    good_list = lambda l: [{"name": n, "fields": f, "bytes": b.hex()} for n, f, b in l]  # noqa: E731
    bad_list = lambda l: [{"why": n, "bytes": b.hex()} for n, b in l]  # noqa: E731
    return {"to_broker": good_list(to_broker), "to_viewer": good_list(to_viewer),
            "bad_to_broker": bad_list(bad_to_broker), "bad_to_viewer": bad_list(bad_to_viewer)}


def phases():
    running = ["Challenge", "Screen", "ScreenVideo", "Frame", "InputDropped", "KeyHeld", "LockResult"]
    return {
        "broker": [
            {"phase": "pairing, code not typed yet", "accepts": []},
            {"phase": "pairing, after AuthResult 0", "accepts": ["PairConfirm"]},
            {"phase": "running", "accepts": ["Alive", "Shown", "KeyPress", "Pointer", "Click", "Wheel", "SecureAttention",
                                             "DropSeen", "NeedKeyframe", "ShowSignIn"]},
        ],
        "viewer": [
            {"phase": "pairing, after msg3", "accepts": ["PairReveal", "AuthResult other than 0"]},
            {"phase": "pairing, after PairReveal", "accepts": ["AuthResult 0", "AuthResult other than 0"]},
            {"phase": "pairing, before PairConfirm 1", "accepts": []},
            {"phase": "start", "accepts": ["Screen", "AuthResult other than 0"]},
            {"phase": "running", "accepts": running},
        ],
    }


def vectors():
    seq = lambda start: bytes((start + i) & 0xFF for i in range(32)).hex()  # noqa: E731
    viewer, broker = seq(1), seq(151)
    vs, bs = gn.priv_from(bytes.fromhex(viewer)), gn.priv_from(bytes.fromhex(broker))
    sessions = [
        {"kind": "pairing", "viewer_name": "test-viewer", "viewer_flags": 1, "broker_flags": 1,
         "viewer_ephemeral": seq(0x22), "broker_ephemeral": seq(0x42), "viewer_nonce": seq(0xA1), "broker_nonce": seq(0xC1)},
        {"kind": "stored key", "viewer_name": "test-viewer", "viewer_flags": 0, "broker_flags": 0,
         "viewer_ephemeral": seq(0x62), "broker_ephemeral": seq(0x82), "viewer_nonce": seq(0xE1), "broker_nonce": seq(0x11)},
    ]
    return {
        "_comment": "Inner connection of secure screens (docs/PROTOCOL.md §10). The private keys, ephemeral keys, nonces, "
                    "names and flags are inputs, everything else is derived. 'flights' are the exact bytes of each side, "
                    "in order. u64 numbers are strings. 'phases' names the messages that a phase accepts; every other one "
                    "ends the connection. Generated by tools/glide_secure.py.",
        "client_preamble": client_preamble().hex(), "broker_preamble": host_preamble().hex(),
        "prologue": PROLOGUE.decode(),
        "viewer_static": viewer, "viewer_static_pub": gn.raw_pub(vs).hex(),
        "broker_static": broker, "broker_static_pub": gn.raw_pub(bs).hex(),
        "sessions": [session(s, vs, bs) for s in sessions],
        "keys": [u for a, b in KEYS for u in range(a, b + 1)],
        "messages": messages(),
        "phases": phases(),
    }


if __name__ == "__main__":
    if len(sys.argv) != 3 or sys.argv[1] != "--vectors":
        sys.exit(__doc__)
    with open(sys.argv[2], "w") as f:
        json.dump(vectors(), f, indent=1, ensure_ascii=False)
        f.write("\n")
    print("ok")
