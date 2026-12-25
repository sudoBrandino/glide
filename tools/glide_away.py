"""Reference implementation of Glide's away protocol (docs/AWAY_PROTOCOL.md).

The link, the keys of a pair, rings and answers, the messages of the meeting point, tunnel packets and
frames, and which addresses are never sent to. Written from the spec, independent of the Swift and Rust
code; the tunnel's timing and speed are not here.

  python3 tools/glide_away.py --vectors OUT   write docs/away-vectors.json to OUT
  python3 tools/glide_away.py --selftest      check the committed vectors and the codec
"""
import base64, hashlib, hmac, ipaddress, json, os, re, struct, sys
from cryptography.exceptions import InvalidTag
from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey, X25519PublicKey
from cryptography.hazmat.primitives.ciphers.aead import ChaCha20Poly1305

HERE = os.path.dirname(os.path.abspath(__file__))
VERSION = 1
MARKER = 0xC5
MAX_PACKET, HEADER_LEN, TAG_LEN = 1200, 9, 16
MAX_SEALED, MAX_BOXES, MAX_STUN, MAX_DATA = 512, 64, 4, 16 * 1024
YES, BUSY, NOT_NOW = 0, 1, 2


class Bad(Exception):
    pass


# ------------------------------------------------------------------ the link (§1)

def parse_link(text):
    t = text.strip()
    if any(ord(c) > 126 or ord(c) < 32 for c in t):
        raise Bad("characters")
    if "#" not in t:
        raise Bad("no key")
    where, key = t.split("#", 1)
    tls = True
    m = re.match(r"([A-Za-z][A-Za-z0-9+.-]*)://", where)
    if m:
        if m[1].lower() not in ("https", "http"):
            raise Bad("scheme")
        tls = m[1].lower() == "https"
        where = where[m.end():]
    if where.endswith("/"):
        where = where[:-1]
    m = re.fullmatch(r"(\[[0-9A-Fa-f:.]+\]|[A-Za-z0-9.-]+)(?::([0-9]{1,5}))?", where)
    if not m:
        raise Bad("host")
    host, port = m[1].lower(), int(m[2]) if m[2] else (443 if tls else 80)
    if not 1 <= port <= 65535:
        raise Bad("port")
    if host.startswith("["):
        try:
            ip = ipaddress.IPv6Address(host[1:-1])
        except ValueError:
            raise Bad("address")
    elif host.split(".")[-1].isdigit():
        if not re.fullmatch(r"(0|[1-9][0-9]{0,2})(\.(0|[1-9][0-9]{0,2})){3}", host):
            raise Bad("address")
        try:
            ip = ipaddress.IPv4Address(host)
        except ValueError:
            raise Bad("address")
    else:
        ip = None
        labels = host.split(".")
        if len(host) > 253 or any(not 1 <= len(l) <= 63 or l[0] == "-" or l[-1] == "-" for l in labels):
            raise Bad("name")
    if not tls and not (ip and ip.is_loopback):
        raise Bad("http is for this computer only")
    key = re.sub(r"[ -]", "", key).upper()
    if not re.fullmatch(r"[A-Z2-7]{26}", key):
        raise Bad("key")
    raw = base64.b32decode(key + "======")
    if base64.b32encode(raw).decode().rstrip("=") != key:
        raise Bad("key's spare bits")
    return {"tls": tls, "origin": f"{host}:{port}", "key": key}


def link_text(l):
    scheme, default = ("https", ":443") if l["tls"] else ("http", ":80")
    return f"{scheme}://{l['origin'].removesuffix(default)}/#{l['key']}"


# ------------------------------------------------------------------ keys, ring, answer (§2)

def hkdf(ikm, info, salt=b"\0" * 32):  # RFC 5869: no salt is as many zeros
    prk = hmac.new(salt, ikm, hashlib.sha256).digest()
    return hmac.new(prk, info + b"\1", hashlib.sha256).digest()


def x25519(priv, pub):
    try:
        return X25519PrivateKey.from_private_bytes(priv).exchange(X25519PublicKey.from_public_bytes(pub))
    except ValueError:  # what the library says about an all-zero result
        raise Bad("low-order key")


def public(priv):
    return X25519PrivateKey.from_private_bytes(priv).public_key().public_bytes_raw()


class Pair:
    def __init__(self, shared, host_pub, viewer_pub):
        if not any(shared):
            raise Bad("low-order key")
        self.secret = hkdf(shared, b"glide away pair v1" + host_pub + viewer_pub)
        self.ring_key = hkdf(self.secret, b"ring")
        self.ans_key = hkdf(self.secret, b"answer")

    def box(self, origin):
        return hkdf(self.secret, b"box" + origin.encode())

    def tunnel(self, n_v, n_h):
        return hkdf(self.secret, b"tunnel v2h", salt=n_v + n_h), hkdf(self.secret, b"tunnel h2v", salt=n_v + n_h)

    def seal_ring(self, box, nonce, n_v, version=VERSION, extra=b""):
        return nonce + ChaCha20Poly1305(self.ring_key).encrypt(nonce, bytes([version]) + n_v + extra, b"ring" + box)

    def open_ring(self, box, sealed):
        p = _open(self.ring_key, sealed, b"ring" + box)
        if len(p) < 17 or p[0] != VERSION:
            raise Bad("ring")
        return p[1:17]

    def seal_answer(self, box, n_v, nonce, status, n_h, extra=b""):
        return nonce + ChaCha20Poly1305(self.ans_key).encrypt(
            nonce, bytes([VERSION, status]) + n_h + extra, b"answer" + box + n_v)

    def open_answer(self, box, n_v, sealed):
        p = _open(self.ans_key, sealed, b"answer" + box + n_v)
        if len(p) < 18 or p[0] != VERSION:
            raise Bad("answer")
        return p[1], p[2:18]


def _open(key, sealed, aad):
    if not 12 + TAG_LEN <= len(sealed) <= MAX_SEALED:
        raise Bad("length")
    try:
        return ChaCha20Poly1305(key).decrypt(sealed[:12], sealed[12:], aad)
    except InvalidTag:
        raise Bad("tag")


# ------------------------------------------------------------------ reading

class Reader:
    def __init__(self, b):
        self.b, self.i = b, 0

    def take(self, n):
        if self.i + n > len(self.b):
            raise Bad("too short")
        self.i += n
        return self.b[self.i - n:self.i]

    def num(self, fmt):
        return struct.unpack("<" + fmt, self.take(struct.calcsize("<" + fmt)))[0]

    def left(self):
        return len(self.b) - self.i


# ------------------------------------------------------------------ meeting messages (§3)

def enc_meet(m):
    t = m["type"]
    if t == "welcome":
        out = struct.pack("<BBBIB", 0x10, VERSION, m["flags"], m["relay_kbps"], len(m["stun"]))
        return out + b"".join(struct.pack("<H", len(s)) + s.encode() for s in m["stun"])
    if t == "wait":
        return bytes([0x01, len(m["boxes"])]) + b"".join(bytes.fromhex(b) for b in m["boxes"])
    if t == "ring":
        return struct.pack("<BI", 0x02, m["call"]) + bytes.fromhex(m["box"]) + bytes.fromhex(m["sealed"])
    if t == "answer":
        return struct.pack("<BI", 0x03, m["call"]) + bytes.fromhex(m["sealed"])
    if t == "data":
        return struct.pack("<BI", 0x04, m["call"]) + b"".join(
            struct.pack("<H", len(p) // 2) + bytes.fromhex(p) for p in m["packets"])
    if t == "end":
        return struct.pack("<BIB", 0x05, m["call"], m["reason"])
    raise ValueError(t)


def dec_meet(b):
    r = Reader(b)
    t = r.num("B")
    if t == 0x10:
        version, flags, kbps, n = r.num("B"), r.num("B"), r.num("I"), r.num("B")
        if version != VERSION or n > MAX_STUN:
            raise Bad("welcome")
        stun = [r.take(r.num("H")) for _ in range(n)]
        try:
            return {"type": "welcome", "flags": flags, "relay_kbps": kbps, "stun": [s.decode() for s in stun]}
        except UnicodeDecodeError:
            raise Bad("utf-8")
    if t == 0x01:
        n = r.num("B")
        if n > MAX_BOXES or r.left() != 32 * n:
            raise Bad("wait")
        return {"type": "wait", "boxes": [r.take(32).hex() for _ in range(n)]}
    if t in (0x02, 0x03):
        m = {"type": "ring" if t == 2 else "answer", "call": r.num("I")}
        if t == 0x02:
            m["box"] = r.take(32).hex()
        if not 1 <= r.left() <= MAX_SEALED:
            raise Bad("sealed")
        m["sealed"] = r.take(r.left()).hex()
        return m
    if t == 0x04:
        if len(b) > MAX_DATA:
            raise Bad("data length")
        m = {"type": "data", "call": r.num("I"), "packets": []}
        while r.left() or not m["packets"]:
            n = r.num("H")
            if not 1 <= n <= MAX_PACKET:
                raise Bad("packet length")
            m["packets"].append(r.take(n).hex())
        return m
    if t == 0x05:
        m = {"type": "end", "call": r.num("I"), "reason": r.num("B")}
        if r.left():
            raise Bad("end")
        return m
    raise Bad("type")


# ------------------------------------------------------------------ tunnel packets (§4.1, §4.2)

def enc_frame(f):
    t = f["type"]
    if t == "pad":
        return bytes(1 + f["len"])
    if t in ("ping", "pong"):
        return struct.pack("<BQ", 1 if t == "ping" else 2, f["id"])
    if t == "stream":
        d = bytes.fromhex(f["data"])
        return struct.pack("<BQH", 3, f["offset"], len(d)) + d
    if t == "finish":
        return struct.pack("<BQ", 4, f["length"])
    if t == "ack":
        return struct.pack("<BQIQB", 5, f["largest"], f["delay_us"], f["credit"], len(f["ranges"])) + b"".join(
            struct.pack("<II", *x) for x in f["ranges"])
    if t == "addresses":
        out = bytes([6, len(f["list"])])
        for a in f["list"]:
            host, port = a.rsplit(":", 1)
            ip = ipaddress.ip_address(host.strip("[]"))
            out += bytes([ip.version]) + ip.packed + struct.pack("<H", int(port))
        return out
    if t == "close":
        return bytes([7, f["reason"]])
    raise ValueError(t)


def addr_text(ip, port):
    return f"[{ip}]:{port}" if ip.version == 6 else f"{ip}:{port}"


def dec_frames(b):
    """The frames up to the end, the padding, or the first one that is unknown or malformed."""
    r, out = Reader(b), []
    try:
        while r.left():
            t = r.num("B")
            if t == 0:
                out.append({"type": "pad", "len": r.left()})
                break
            if t in (1, 2):
                f = {"type": "ping" if t == 1 else "pong", "id": r.num("Q")}
            elif t == 3:
                f = {"type": "stream", "offset": r.num("Q")}
                n = r.num("H")
                if n == 0 or f["offset"] + n >= 1 << 63:
                    raise Bad("stream")
                f["data"] = r.take(n).hex()
            elif t == 4:
                f = {"type": "finish", "length": r.num("Q")}
                if f["length"] >= 1 << 63:
                    raise Bad("finish")
            elif t == 5:
                f = {"type": "ack", "largest": r.num("Q"), "delay_us": r.num("I"), "credit": r.num("Q"), "ranges": []}
                n = r.num("B")
                if not 1 <= n <= 32:
                    raise Bad("ranges")
                need = 0
                for i in range(n):
                    skip, count = r.num("I"), r.num("I")
                    need += skip + count
                    if count == 0 or (i == 0) != (skip == 0) or need > f["largest"] + 1:
                        raise Bad("range")
                    f["ranges"].append([skip, count])
            elif t == 6:
                n = r.num("B")
                if not 1 <= n <= 8:
                    raise Bad("addresses")
                f = {"type": "addresses", "list": []}
                for _ in range(n):
                    v = r.num("B")
                    if v not in (4, 6):
                        raise Bad("family")
                    ip = ipaddress.ip_address(r.take(4 if v == 4 else 16))
                    f["list"].append(addr_text(ip, r.num("H")))
            elif t == 7:
                f = {"type": "close", "reason": r.num("B")}
            else:
                raise Bad("frame type")
            out.append(f)
    except Bad:
        pass
    return out


def seal_packet(key, seq, plain):
    head = struct.pack("<BQ", MARKER, seq)
    out = head + ChaCha20Poly1305(key).encrypt(bytes(4) + struct.pack("<Q", seq), plain, head)
    assert len(out) <= MAX_PACKET
    return out


def open_packet(key, b):
    if not HEADER_LEN + TAG_LEN < len(b) <= MAX_PACKET or b[0] != MARKER:
        raise Bad("packet")
    try:
        return struct.unpack_from("<Q", b, 1)[0], ChaCha20Poly1305(key).decrypt(bytes(4) + b[1:9], b[9:], b[:9])
    except InvalidTag:
        raise Bad("tag")


# ------------------------------------------------------------------ addresses never sent to (§4.3)

NEVER = [ipaddress.ip_network(n) for n in (
    "0.0.0.0/8", "127.0.0.0/8", "169.254.0.0/16", "192.0.2.0/24", "198.51.100.0/24", "203.0.113.0/24", "224.0.0.0/4",
    "240.0.0.0/4", "::/96", "::ffff:0:0/96", "64:ff9b::/96", "64:ff9b:1::/48", "2001::/32", "2002::/16", "fe80::/10", "fec0::/10",
    "ff00::/8", "2001:db8::/32")]


def may_send(ip, port):
    ip = ipaddress.ip_address(ip)
    return port >= 1024 and not any(ip.version == n.version and ip in n for n in NEVER)


# ------------------------------------------------------------------ vectors

KEY = "AEBAGBAFAYDQQCIKBMGA2DQPCA"
LINKS = [
    f"https://meet.example.org/#{KEY}", f"https://meet.example.org#{KEY}", f"meet.example.org/#{KEY}",
    f"HTTPS://Meet.Example.ORG:443/#{KEY.lower()}", f"  https://meet.example.org:8443/#{KEY}\n",
    "https://meet.example.org/#aeba-gbaf aydq-qcik-bmga-2dqp-ca", f"https://192.168.1.20:8443/#{KEY}",
    f"https://[2001:DB8::5]:8443/#{KEY}", f"[::1]/#{KEY}", f"http://127.0.0.1:8080/#{KEY}", f"http://[::1]/#{KEY}",
    f"http://127.8.9.10/#{KEY}",
    # errors
    "", f"#{KEY}", f"/#{KEY}", "https://meet.example.org/", "https://meet.example.org/#", f"https://meet.example.org/x#{KEY}",
    f"https://meet.example.org/?a=b#{KEY}", f"https://user@meet.example.org/#{KEY}", f"https://meet.example.org//#{KEY}",
    f"ftp://meet.example.org/#{KEY}", f"wss://meet.example.org/#{KEY}", f"http://meet.example.org/#{KEY}",
    f"http://localhost/#{KEY}", f"http://192.168.1.20/#{KEY}", f"https://meet.example.org:0/#{KEY}",
    f"https://meet.example.org:65536/#{KEY}", f"https://meet.example.org:/#{KEY}", f"https://meet.example.org:+1/#{KEY}",
    f"https://[::1/#{KEY}", f"https://::1/#{KEY}", f"https://[fe80::1%25eth0]/#{KEY}", f"https://[12345::]/#{KEY}",
    f"https://1.2.3/#{KEY}", f"https://1.2.3.256/#{KEY}", f"https://01.2.3.4/#{KEY}", f"https://meet..example/#{KEY}",
    f"https://-meet.example/#{KEY}", f"https://{'a' * 64}.example/#{KEY}", f"https://m\u00e4et.example/#{KEY}",
    f"https://meet.example.org/#{KEY[:-1]}", f"https://meet.example.org/#{KEY}A", f"https://meet.example.org/#{KEY[:-1]}B",
    f"https://meet.example.org/#{KEY[:-1]}1", f"https://meet.example.org/#{KEY}#",
]
# RFC 7748's curve has these points of low order (and their non-canonical forms).
LOW_ORDER = [
    "00" * 32, "01" + "00" * 31, "e0eb7a7c3b41b8ae1656e3faf19fc46ada098deb9c32b1fd866205165f49b800",
    "5f9c95bca3508c24b1d0b1559c83ef5b04445cc4581c8e86d8224eddd09f1157", "ec" + "ff" * 30 + "7f",
    "ed" + "ff" * 30 + "7f", "ee" + "ff" * 30 + "7f",
]


def attempt(f, *a):
    try:
        return f(*a)
    except Bad:
        return None


def enc_handover(state, link=None):
    """AwayServer (PROTOCOL.md §3.9), the same in both directions."""
    out = bytes([0x48, state])
    return out + struct.pack("<H", len(link.encode())) + link.encode() if state == 1 else out


def dec_handover(m):
    """(state, link), or None for one to ignore. Bytes behind the message are for later versions."""
    if len(m) < 2 or m[0] != 0x48 or m[1] > 2:
        return None
    if m[1] != 1:
        return m[1], None
    if len(m) < 4 or len(m) < 4 + (n := struct.unpack_from("<H", m, 2)[0]) or n > 512:
        return None
    try:
        return 1, m[4:4 + n].decode()
    except UnicodeDecodeError:
        return None


def vectors():
    h_priv, v_priv = bytes(range(1, 33)), bytes(range(101, 133))
    h_pub, v_pub = public(h_priv), public(v_priv)
    shared = x25519(h_priv, v_pub)
    assert shared == x25519(v_priv, h_pub)
    pair, origin = Pair(shared, h_pub, v_pub), "meet.example.org:443"
    box = pair.box(origin)
    n_v, n_h, nonce, nonce2 = bytes(range(16)), bytes(range(0x40, 0x50)), bytes(range(0x20, 0x2C)), bytes(range(0x30, 0x3C))
    v2h, h2v = pair.tunnel(n_v, n_h)
    ring = pair.seal_ring(box, nonce, n_v)
    answer = pair.seal_answer(box, n_v, nonce2, YES, n_h)
    other = pair.box("other.example.org:443")
    rings = [("ring", ring), ("with more fields", pair.seal_ring(box, nonce, n_v, extra=b"later")),
             ("version 2", pair.seal_ring(box, nonce, n_v, version=2)), ("another box", pair.seal_ring(other, nonce, n_v)),
             ("an answer", answer), ("cut short", ring[:-1]), ("nothing", b""), ("one bit", ring[:20] + bytes([ring[20] ^ 1]) + ring[21:]),
             ("short text", nonce + ChaCha20Poly1305(pair.ring_key).encrypt(nonce, b"\1" + n_v[:15], b"ring" + box))]
    answers = [("yes", answer), ("busy", pair.seal_answer(box, n_v, nonce2, BUSY, bytes(16))),
               ("not now, more fields", pair.seal_answer(box, n_v, nonce2, NOT_NOW, bytes(16), b"later")),
               ("to another ring", pair.seal_answer(box, bytes(16), nonce2, YES, n_h)), ("a ring", ring)]
    meet = [
        {"type": "welcome", "flags": 1, "relay_kbps": 20000, "stun": ["meet.example.org:3478", "stun.example.net:3478"]},
        {"type": "welcome", "flags": 0, "relay_kbps": 0, "stun": []},
        {"type": "wait", "boxes": [box.hex(), other.hex()]}, {"type": "wait", "boxes": []},
        {"type": "ring", "call": 7, "box": box.hex(), "sealed": ring.hex()},
        {"type": "answer", "call": 0x01020304, "sealed": answer.hex()},
        {"type": "data", "call": 7, "packets": ["c5" + "11" * 40, "c5"]},
        {"type": "end", "call": 7, "reason": 3},
    ]
    full = bytes(range(256)) * 5
    frames = [
        [{"type": "ping", "id": 1}], [{"type": "pong", "id": 0xFFFFFFFFFFFFFFFF}, {"type": "pad", "len": 10}],
        [{"type": "stream", "offset": 1 << 40, "data": "68656c6c6f"}, {"type": "finish", "length": (1 << 40) + 5}],
        [{"type": "ack", "largest": 100, "delay_us": 250, "credit": 4 << 20, "ranges": [[0, 3], [2, 5], [1, 1]]},
         {"type": "stream", "offset": 0, "data": full[:1100].hex()}],
        [{"type": "ack", "largest": 0, "delay_us": 0, "credit": 0, "ranges": [[0, 1]]}],
        [{"type": "addresses", "list": ["192.168.1.20:50000", "[2606:4700::1111]:50001"]}, {"type": "close", "reason": 1}],
    ]
    bad_frames = [
        ("unknown type after a good one", "01" + "01" + "00" * 7 + "08"), ("cut ping", "01" + "01" + "00" * 6), ("empty stream", "03" + "00" * 10),
        ("stream longer than the packet", "03" + "00" * 8 + "0500" + "00" * 4), ("stream end too large", "03" + "ff" * 7 + "7f" + "0100" + "00"),
        ("ack without ranges", "05" + "00" * 21), ("ack of nothing", "05" + "00" * 20 + "01" + "00" * 8),
        ("ack first skip", "05" + "0a" + "00" * 19 + "01" + "01000000" + "01000000"),
        ("ack second skip 0", "05" + "0a" + "00" * 19 + "02" + "00000000" + "01000000" + "00000000" + "01000000"),
        ("ack below 0", "05" + "00" * 20 + "01" + "00000000" + "02000000"),
        ("33 ranges", "05" + "ff" + "00" * 19 + "21" + "0000000001000000" + "0100000001000000" * 32),
        ("no addresses", "0600"), ("9 addresses", "0609" + "040102030400c8" * 9), ("family 5", "0601" + "050102030400c8"),
        ("pad hides the rest", "0001010000000101000000"),
    ]
    keys = {"v2h": v2h, "h2v": h2v}
    return {
        "comment": "Made by tools/glide_away.py from docs/AWAY_PROTOCOL.md. bytes are hex; null = refused.",
        "links": [{"text": l, "is": (lambda p: p and {**p, "text": link_text(p)})(attempt(parse_link, l))} for l in LINKS],
        "keys": {
            "host_private": h_priv.hex(), "host_public": h_pub.hex(), "viewer_private": v_priv.hex(), "viewer_public": v_pub.hex(),
            "shared": shared.hex(), "pair": pair.secret.hex(), "ring_key": pair.ring_key.hex(), "ans_key": pair.ans_key.hex(),
            "boxes": [{"origin": o, "box": pair.box(o).hex()} for o in (origin, "other.example.org:443", "[::1]:8443")],
            "n_v": n_v.hex(), "n_h": n_h.hex(), "key_v2h": v2h.hex(), "key_h2v": h2v.hex(),
        },
        "low_order_public_keys": LOW_ORDER,
        "ring": {"box": box.hex(), "nonce": nonce.hex(), "n_v": n_v.hex(), "sealed": ring.hex()},
        "answer": {"box": box.hex(), "nonce": nonce2.hex(), "n_v": n_v.hex(), "status": YES, "n_h": n_h.hex(), "sealed": answer.hex()},
        "open_ring": [{"name": n, "sealed": s.hex(), "n_v": (lambda x: x and x.hex())(attempt(pair.open_ring, box, s))} for n, s in rings],
        "open_answer": [{"name": n, "sealed": s.hex(), "is": (lambda x: x and {"status": x[0], "n_h": x[1].hex()})(attempt(pair.open_answer, box, n_v, s))}
                        for n, s in answers],
        "meet": [{"message": m, "bytes": enc_meet(m).hex()} for m in meet],
        "meet_bad": ["", "10", "1002000000000000", "10010100000000050000", "1001010000000001ff00", "10010100000000010100ff", "0141", "0101" + "00" * 31,
                     "0100" + "00", "02" + "00" * 36, "02" + "00" * 36 + "11" * 513, "0300000000", "0400000000", "04000000000000", "0400000000b104" + "00" * 1201,
                     "0400000000050000", "050000000003" + "00", "0500000000", "0600000000"],
        "handover": [{"message": m.hex(), "is": (lambda x: x and {"state": x[0], "link": x[1]})(dec_handover(m))} for m in [
            enc_handover(0), enc_handover(1, LINKS[0]), enc_handover(2), enc_handover(2) + b"\x07", enc_handover(1, "x" * 512),
            enc_handover(1, "x" * 513), enc_handover(1, LINKS[0])[:-1], b"\x48\x01\x01", b"\x48\x01\x01\x00\xff", b"\x48", b"\x48\x03"]],
        "packets": [{"dir": d, "seq": s, "frames": f, "plain": (p := b"".join(map(enc_frame, f))).hex(), "packet": seal_packet(keys[d], s, p).hex()}
                    for d, s, f in zip(("v2h", "h2v") * 3, (0, 0, 1, 255, 1 << 33, (1 << 64) - 1), frames)],
        "frames_bad": [{"name": n, "plain": h, "frames": dec_frames(bytes.fromhex(h))} for n, h in bad_frames],
        "may_send": [{"ip": i, "port": p, "ok": may_send(i, p)} for i, p in [
            ("8.8.8.8", 50000), ("8.8.8.8", 1024), ("8.8.8.8", 1023), ("8.8.8.8", 53), ("192.168.1.20", 50000), ("10.0.0.1", 50000), ("100.64.0.1", 50000),
            ("0.0.0.0", 50000), ("0.1.2.3", 50000), ("127.0.0.1", 50000), ("169.254.1.1", 50000), ("224.0.0.251", 5353), ("239.1.1.1", 50000),
            ("255.255.255.255", 50000), ("240.0.0.1", 50000), ("192.0.2.1", 50000), ("198.51.100.1", 50000), ("203.0.113.1", 50000),
            ("2606:4700::1111", 50000), ("fd00::1", 50000), ("::", 50000), ("::1", 50000), ("fe80::1", 50000), ("febf::1", 50000), ("fec0::1", 50000), ("ff02::1", 50000),
            ("2001:db8::1", 50000), ("::ffff:8.8.8.8", 50000), ("64:ff9b::808:808", 50000),
            ("64:ff9b:1:808:8:800::", 50000), ("64:ff9b:2::1", 50000), ("2002:808:808::1", 50000), ("2003::1", 50000), ("2001:0:808:808::1", 50000),
            ("2001:1::1", 50000), ("::8.8.8.8", 50000), ("::1:0:0:1", 50000), ("feff::1", 50000)]],
    }


def vectors_json():
    return json.dumps(vectors(), indent=1) + "\n"


def selftest():
    v = json.load(open(os.path.join(HERE, "..", "docs", "away-vectors.json")))
    ok = v == json.loads(vectors_json())
    print("vectors:", "ok" if ok else "DIFFERENT")
    k = v["keys"]
    for low in v["low_order_public_keys"]:
        ok &= attempt(x25519, bytes.fromhex(k["host_private"]), bytes.fromhex(low)) is None
    for m in v["meet"]:
        ok &= dec_meet(bytes.fromhex(m["bytes"])) == m["message"]
        ok &= all(attempt(dec_meet, bytes.fromhex(m["bytes"])[:n]) != m["message"] for n in range(len(m["bytes"]) // 2))
    ok &= all(attempt(dec_meet, bytes.fromhex(b)) is None for b in v["meet_bad"])
    for p in v["packets"]:
        key = bytes.fromhex(k["key_" + p["dir"]])
        seq, plain = open_packet(key, bytes.fromhex(p["packet"]))
        ok &= seq == p["seq"] and dec_frames(plain) == p["frames"]
        b = bytearray.fromhex(p["packet"])
        for i in range(len(b)):
            b[i] ^= 1
            ok &= attempt(open_packet, key, bytes(b)) is None
            b[i] ^= 1
    ok &= sum(l["is"] is not None for l in v["links"]) == 12
    print("away self-test:", "ok" if ok else "FAILED")
    return ok


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--vectors":
        open(sys.argv[2], "w").write(vectors_json())
    elif sys.argv[1:] == ["--selftest"]:
        sys.exit(0 if selftest() else 1)
    else:
        print(__doc__)
        sys.exit(2)
