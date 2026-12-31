"""Glide session reference (docs/PROTOCOL.md §1–2). Noise XX and XXhfs, preambles, payloads,
pairing commitment and Short Authentication String.

Used by tools/gen_vectors.py (test vectors) and tools/mock_host.py (mock host). Written from the
Noise spec, independent of the Swift and Rust code; checked against the official vectors in
docs/noise-vectors.json (`python3 tools/glide_noise.py` runs that check).
"""
import hashlib, json, os, struct, time
from contextlib import contextmanager
from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey, X25519PublicKey
from cryptography.hazmat.primitives.ciphers.aead import ChaCha20Poly1305
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.kdf.hkdf import HKDF
if __package__:
    from . import glide_mlkem as kem
else:
    import glide_mlkem as kem

PROTOCOL_NAME = b"Noise_XX_25519_ChaChaPoly_SHA256"
HFS_PROTOCOL_NAME = b"Noise_XXhfs_25519+MLKEM768_ChaChaPoly_SHA256"
DHLEN, HASHLEN = 32, 32

MAGIC_V2 = b"GLD2"
MAGIC_V1 = b"GLD1"
VERSION = 2  # Application messages
LEGACY_VERSION = 2  # Minimum GLD2 session revision
HFS_VERSION = 3
CLIENT_PREAMBLE_LEN = 24
HOST_PREAMBLE_LEN = 8
MAX_HANDSHAKE_MSG = 1024
HFS_MSG1_LEN = DHLEN + kem.PUBLIC_KEY_LEN
HFS_MSG2_LEN = DHLEN + kem.CIPHERTEXT_LEN + 16 + 48 + 35 + 16
# HostPreamble status
ST_OK, ST_UNSUPPORTED_VERSION, ST_PAUSED, ST_RATE_LIMITED = 0, 1, 2, 3
# msg2 / msg3 flags
HOST_FLAG_PAIRING_OPEN = 1
VIEWER_FLAG_PAIR_REQUEST = 1
# AuthResult codes
AUTH_OK, AUTH_UNKNOWN_VIEWER, AUTH_PAIRING_CLOSED, AUTH_DECLINED, AUTH_TIMEOUT, AUTH_BUSY = 0, 1, 2, 3, 4, 5
# Record message types used by the auth phase
MSG_AUTH_RESULT, MSG_PAIR_REVEAL, MSG_PAIR_CONFIRM = 0x08, 0x09, 0x0A
PAIR_REVEAL_MAX_RECORD = 1 + 32 + 16
PAIR_CONFIRM_MAX_RECORD = AUTH_RESULT_MAX_RECORD = 2 + 16

COMMIT_LABEL = b"glide-v2 pair commit"
SAS_LABEL = b"glide-v2 sas"


def raw_pub(priv):
    return priv.public_key().public_bytes(serialization.Encoding.Raw, serialization.PublicFormat.Raw)


def priv_from(b):
    return X25519PrivateKey.from_private_bytes(bytes(b))


def dh(priv, pub_bytes):
    return priv.exchange(X25519PublicKey.from_public_bytes(pub_bytes))


def hkdf2(ck, ikm):
    """Noise HKDF with two outputs (== RFC 5869 HKDF-SHA256, salt=ck, info=empty, L=64)."""
    out = HKDF(algorithm=hashes.SHA256(), length=64, salt=ck, info=b"").derive(ikm)
    return out[:32], out[32:]


def nonce_bytes(n):
    if n >= (1 << 64) - 1:
        raise ValueError("record counter exhausted")
    return b"\0\0\0\0" + struct.pack("<Q", n)


class CipherState:
    def __init__(self, k=None):
        self.k, self.n = k, 0

    def has_key(self):
        return self.k is not None

    def encrypt_with_ad(self, ad, pt):
        if self.k is None:
            return pt
        ct = ChaCha20Poly1305(self.k).encrypt(nonce_bytes(self.n), pt, ad)
        self.n += 1
        return ct

    def decrypt_with_ad(self, ad, ct):
        if self.k is None:
            return ct
        pt = ChaCha20Poly1305(self.k).decrypt(nonce_bytes(self.n), ct, ad)  # raises InvalidTag
        self.n += 1
        return pt


class SymmetricState:
    def __init__(self, name):
        self.h = name.ljust(HASHLEN, b"\0") if len(name) <= HASHLEN else hashlib.sha256(name).digest()
        self.ck = self.h
        self.cs = CipherState()

    def mix_key(self, ikm):
        self.ck, k = hkdf2(self.ck, ikm)
        self.cs = CipherState(k)

    def mix_hash(self, data):
        self.h = hashlib.sha256(self.h + data).digest()

    def encrypt_and_hash(self, pt):
        ct = self.cs.encrypt_with_ad(self.h, pt)
        self.mix_hash(ct)
        return ct

    def decrypt_and_hash(self, ct):
        pt = self.cs.decrypt_with_ad(self.h, ct)
        self.mix_hash(ct)
        return pt

    def split(self):
        k1, k2 = hkdf2(self.ck, b"")
        return CipherState(k1), CipherState(k2)


class HandshakeXX:
    """Noise XX for both roles. XXhfs adds e1 after the first e, then ekem1 after ee.

    https://github.com/noiseprotocol/noise_hfs_spec/blob/025f0f60cb3b94ad75b68e3a4158b9aac234f8cb/noise_hfs.md
    """

    def __init__(self, initiator, s, prologue=b"", e=None, *, hfs=False):
        self.initiator = initiator
        self.s = s                      # X25519PrivateKey (static)
        self.e = e                      # optional fixed ephemeral (tests/vectors)
        self.rs = self.re = None
        self.hfs = hfs
        self.kem_private = self.kem_public = None
        self.ss = SymmetricState(HFS_PROTOCOL_NAME if hfs else PROTOCOL_NAME)
        self.ss.mix_hash(prologue)
        self.step = 0

    def _eph(self):
        if self.e is None:
            self.e = X25519PrivateKey.generate()
        return self.e

    def write_message(self, payload=b""):
        return self._advance(self._write, payload)

    def read_message(self, msg):
        return self._advance(self._read, msg)

    def _advance(self, operation, data):
        try:
            out = operation(data)
        except Exception:
            # Never resume a partially processed token or expose an unauthenticated peer.
            self.step = -1
            self.rs = self.re = self.e = self.kem_private = self.kem_public = self.ss = None
            raise
        self.step += 1
        return out

    def _write(self, payload):
        st = self.ss
        if self.initiator and self.step == 0:      # -> e
            e = self._eph(); out = raw_pub(e); st.mix_hash(out)
            if self.hfs:
                if payload:
                    raise ValueError("XXhfs msg1 payload must be empty")
                self.kem_private = kem.PrivateKey.generate()
                out += st.encrypt_and_hash(self.kem_private.public_key())
        elif not self.initiator and self.step == 1:  # <- e, ee, s, es
            e = self._eph(); out = raw_pub(e); st.mix_hash(out)
            st.mix_key(dh(e, self.re))
            if self.hfs:
                if len(payload) != 35:
                    raise ValueError("invalid XXhfs HostInfo length")
                ciphertext, secret = kem.encapsulate(self.kem_public)
                out += st.encrypt_and_hash(ciphertext)
                st.mix_key(secret)
            out += st.encrypt_and_hash(raw_pub(self.s))
            st.mix_key(dh(self.s, self.re))
        elif self.initiator and self.step == 2:    # -> s, se
            out = st.encrypt_and_hash(raw_pub(self.s))
            st.mix_key(dh(self.s, self.re))
        else:
            raise ValueError("write_message out of turn")
        return out + st.encrypt_and_hash(payload)

    def _read(self, msg):
        st = self.ss
        if not self.initiator and self.step == 0:  # -> e
            if len(msg) < DHLEN:
                raise ValueError("short message")
            self.re = msg[:DHLEN]; st.mix_hash(self.re); rest = msg[DHLEN:]
            if self.hfs:
                if len(msg) != HFS_MSG1_LEN:
                    raise ValueError("invalid XXhfs msg1 length")
                self.kem_public = st.decrypt_and_hash(rest)
                rest = b""  # The empty payload is still hashed, separately from e1.
        elif self.initiator and self.step == 1:    # <- e, ee, s, es
            if self.hfs and len(msg) != HFS_MSG2_LEN:
                raise ValueError("invalid XXhfs msg2 length")
            if len(msg) < DHLEN + DHLEN + 16 + 16:
                raise ValueError("short message")
            self.re = msg[:DHLEN]; st.mix_hash(self.re)
            st.mix_key(dh(self.e, self.re))
            rest = msg[DHLEN:]
            if self.hfs:
                end = kem.CIPHERTEXT_LEN + 16
                ciphertext = st.decrypt_and_hash(rest[:end])
                st.mix_key(self.kem_private.decapsulate(ciphertext))
                self.kem_private = None
                rest = rest[end:]
            # A full-size invalid ciphertext also produces a secret. Both tags must verify.
            self.rs = st.decrypt_and_hash(rest[:48])
            st.mix_key(dh(self.e, self.rs))
            rest = rest[48:]
        elif not self.initiator and self.step == 2:  # -> s, se
            if len(msg) < 48 + 16:
                raise ValueError("short message")
            self.rs = st.decrypt_and_hash(msg[:48])
            st.mix_key(dh(self.e, self.rs))
            rest = msg[48:]
        else:
            raise ValueError("read_message out of turn")
        return st.decrypt_and_hash(rest)

    def finished(self):
        return self.step == 3

    def handshake_hash(self):
        if not self.finished():
            raise ValueError("handshake incomplete")
        return self.ss.h

    def split(self):
        """Returns (send, recv) CipherStates for this side."""
        if not self.finished():
            raise ValueError("handshake incomplete")
        c1, c2 = self.ss.split()
        return (c1, c2) if self.initiator else (c2, c1)


# ---------------------------------------------------------------- Glide session framing + payloads

def client_preamble(max_version=LEGACY_VERSION, min_version=LEGACY_VERSION):
    return MAGIC_V2 + struct.pack("<HH", max_version, min_version) + bytes(16)


def host_preamble(version=LEGACY_VERSION, status=ST_OK):
    return MAGIC_V2 + struct.pack("<HH", version, status)


def frame(msg):
    if len(msg) > MAX_HANDSHAKE_MSG:
        raise ValueError("handshake message too large")
    return struct.pack("<H", len(msg)) + msg


def fixed_frame(msg, expected):
    if expected not in (DHLEN, HFS_MSG1_LEN, HFS_MSG2_LEN) or len(msg) != expected:
        raise ValueError("invalid fixed handshake frame length")
    return struct.pack("<H", expected) + msg


def read_frame(exact, expected=None):
    """Check the length before requesting any body bytes. Only two frames exceed 1024."""
    (n,) = struct.unpack("<H", exact(2))
    if expected is not None:
        if expected not in (DHLEN, HFS_MSG1_LEN, HFS_MSG2_LEN) or n != expected:
            raise ValueError(f"expected {expected} handshake bytes, got {n}")
    elif n > MAX_HANDSHAKE_MSG:
        raise ValueError(f"handshake message too large ({n})")
    body = exact(n)
    if len(body) != n:
        raise EOFError("truncated handshake frame")
    return body


def commitment(n_h):
    return hashlib.sha256(COMMIT_LABEL + n_h).digest()


def parse_pair_confirm(m):
    if len(m) != 2 or m[0] != MSG_PAIR_CONFIRM or m[1] not in (0, 1):
        raise ValueError("invalid PairConfirm")
    return m[1] == 1


def msg2_payload(flags, n_h, version=LEGACY_VERSION):
    return struct.pack("<HB", version, flags) + commitment(n_h)


def parse_msg2_payload(p):
    if len(p) < 35:
        raise ValueError("short msg2 payload")
    version, flags = struct.unpack("<HB", p[:3])
    if version == HFS_VERSION and len(p) != 35:
        raise ValueError("invalid XXhfs HostInfo length")
    return version, flags, p[3:35]


def pstr(s):
    b = s.encode()[:255].decode("utf-8", errors="ignore").encode()
    return struct.pack("<H", len(b)) + b


def msg3_payload(flags, n_v, name):
    return bytes([flags]) + n_v + pstr(name)


def parse_msg3_payload(p):
    if len(p) < 35:
        raise ValueError("short msg3 payload")
    flags, n_v = p[0], p[1:33]
    (ln,) = struct.unpack("<H", p[33:35])
    if len(p) < 35 + ln:
        raise ValueError("truncated viewer name")
    return flags, n_v, p[35:35 + ln].decode("utf-8", "replace")


def sas_code(h, n_v, n_h):
    """6-digit Short Authentication String, as an int (display: '%03d %03d')."""
    d = hashlib.sha256(SAS_LABEL + h + n_v + n_h).digest()
    return int.from_bytes(d[:4], "big") % 1_000_000


def sas_text(code):
    return f"{code // 1000:03d} {code % 1000:03d}"


def fingerprint(pub):
    d = hashlib.sha256(pub).hexdigest()[:16]
    return " ".join(d[i:i + 4] for i in range(0, 16, 4))


def record(cs, pt):
    """Seal one record with a transport CipherState: u32 length || ciphertext+tag (AAD empty)."""
    ct = cs.encrypt_with_ad(b"", pt)
    return struct.pack("<I", len(ct)) + ct


# ---------------------------------------------------------------- ordinary GLD2 sessions only

@contextmanager
def pre_auth(peer):
    """Share one five-second budget across all pre-auth reads, including the extra RTT."""
    old_timeout = peer.sock.gettimeout()
    peer.deadline = time.monotonic() + 5
    try:
        yield
    finally:
        peer.deadline = None
        peer.sock.settimeout(old_timeout)


def recv_exact(sock, size, deadline=None):
    buf = bytearray()
    while len(buf) < size:
        if deadline is not None:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError("authentication timed out")
            sock.settimeout(remaining)
        chunk = sock.recv(size - len(buf))
        if not chunk:
            raise EOFError("peer closed")
        buf += chunk
    return bytes(buf)


def viewer_offer(key, *, test_ephemeral=None):
    pre = client_preamble(HFS_VERSION, LEGACY_VERSION)
    trial = HandshakeXX(True, key, pre, test_ephemeral)
    return pre + fixed_frame(trial.write_message(), DHLEN), trial


def viewer_handshake(key, exact, send, viewer_flags, n_v, name, *, pinned_host=None):
    """One attempt on an ordered byte stream. No retry or new offer on any error."""
    offer, hs = viewer_offer(key)
    send(offer)
    selection = exact(HOST_PREAMBLE_LEN)
    magic, version, status = struct.unpack("<4sHH", selection)
    if magic != MAGIC_V2:
        raise ValueError("invalid host preamble")
    if status == ST_UNSUPPORTED_VERSION:
        raise ValueError(f"no common session version (host offers up to {version})")
    if status != ST_OK:
        raise ValueError(f"host refused session (status {status})")
    if version not in (LEGACY_VERSION, HFS_VERSION):
        raise ValueError(f"unknown session version {version}")
    if version == HFS_VERSION:
        # Replace the trial completely. In particular its X25519 ephemeral is never reused.
        hs = HandshakeXX(True, key, offer + selection, hfs=True)
        send(fixed_frame(hs.write_message(), HFS_MSG1_LEN))
        msg2 = read_frame(exact, HFS_MSG2_LEN)
    else:
        msg2 = read_frame(exact)
    negotiated, flags, commit = parse_msg2_payload(hs.read_message(msg2))
    if negotiated != version:
        raise ValueError("handshake version mismatch")
    if pinned_host is not None and hs.rs != pinned_host:
        raise ValueError("host key mismatch")
    if viewer_flags & VIEWER_FLAG_PAIR_REQUEST and not flags & HOST_FLAG_PAIRING_OPEN:
        raise ValueError("host pairing window closed")
    send(frame(hs.write_message(msg3_payload(viewer_flags, n_v, name))))
    return hs, flags, commit


def host_response(key, pre, exact, send, admission, n_h):
    """Consume the trial and send through msg2. admission() returns (status, host_flags).

    Refusal or a local stop returns None for an uncharged close. Peer errors and stalls
    propagate to the caller. Keep the exact preamble, including unknown reserved bytes.
    """
    if len(pre) != CLIENT_PREAMBLE_LEN or pre[:4] != MAGIC_V2:
        raise ValueError("invalid client preamble")
    hi, lo = struct.unpack_from("<HH", pre, 4)
    if not 0 < lo <= hi:
        raise ValueError("invalid session version range")
    trial = read_frame(exact, DHLEN)
    status, flags = admission()
    version = min(hi, HFS_VERSION)
    if status == ST_OK and version < max(lo, LEGACY_VERSION):
        status = ST_UNSUPPORTED_VERSION
    if status != ST_OK:
        send(host_preamble(HFS_VERSION, status))
        return None
    selection = host_preamble(version)
    if version == HFS_VERSION:
        send(selection)
        msg1 = read_frame(exact, HFS_MSG1_LEN)
        # Pairing and local availability can change during the extra round trip. We
        # already sent status 0, so simply close if the host is no longer accepting.
        status, flags = admission()
        if status != ST_OK:
            return None
        # The trial has one canonical length encoding, checked before the read above.
        hs = HandshakeXX(False, key, pre + fixed_frame(trial, DHLEN) + selection, hfs=True)
        hs.read_message(msg1)
        send(fixed_frame(hs.write_message(msg2_payload(flags, n_h, version)), HFS_MSG2_LEN))
    else:
        hs = HandshakeXX(False, key, pre)
        hs.read_message(trial)
        send(selection + frame(hs.write_message(msg2_payload(flags, n_h, version))))
    return hs


# ---------------------------------------------------------------- official vectors

def check_noise_vectors(path):
    """Run every Noise_XX_25519_ChaChaPoly_SHA256 vector in `path`; returns the count checked."""
    vs = json.load(open(path))["vectors"]
    n = 0
    for v in vs:
        if v.get("protocol_name", v.get("name")) != PROTOCOL_NAME.decode():
            continue
        ini = HandshakeXX(True, priv_from(bytes.fromhex(v["init_static"])), bytes.fromhex(v["init_prologue"]),
                          priv_from(bytes.fromhex(v["init_ephemeral"])))
        res = HandshakeXX(False, priv_from(bytes.fromhex(v["resp_static"])), bytes.fromhex(v["resp_prologue"]),
                          priv_from(bytes.fromhex(v["resp_ephemeral"])))
        send_i = recv_i = send_r = recv_r = None
        for i, m in enumerate(v["messages"]):
            pt, ct = bytes.fromhex(m["payload"]), bytes.fromhex(m["ciphertext"])
            init_sends = i % 2 == 0
            if i < 3:
                a, b = (ini, res) if init_sends else (res, ini)
                out = a.write_message(pt)
                assert out == ct, f"{v.get('source', '?')}: handshake message {i} mismatch"
                assert b.read_message(out) == pt
                if i == 2:
                    assert ini.handshake_hash() == res.handshake_hash()
                    if "handshake_hash" in v:
                        assert ini.handshake_hash().hex() == v["handshake_hash"], "handshake hash mismatch"
                    send_i, recv_i = ini.split()
                    send_r, recv_r = res.split()
            else:
                tx, rx = (send_i, recv_r) if init_sends else (send_r, recv_i)
                out = tx.encrypt_with_ad(b"", pt)
                assert out == ct, f"transport message {i} mismatch"
                assert rx.decrypt_with_ad(b"", out) == pt
        n += 1
    return n


if __name__ == "__main__":
    here = os.path.dirname(os.path.abspath(__file__))
    n = check_noise_vectors(os.path.join(here, "..", "docs", "noise-vectors.json"))
    print(f"ok: {n} Noise_XX_25519_ChaChaPoly_SHA256 vectors")
