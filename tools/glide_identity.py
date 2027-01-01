"""Identity proofs (§2.8). A learns, B is proposed.

§2.8 reference for already authenticated Noise transcripts. Entries are in memory.
"""
from dataclasses import dataclass
import hashlib
import io
import struct

from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives.asymmetric.mldsa import MLDSA65PrivateKey, MLDSA65PublicKey

import glide_noise as gn

SESSION, PAIR, R = 2, 4, 1
PROOF, REFUSED = 0x0B, 6
PUBLIC = 1952
SIZE = 2 + PUBLIC + 3309
CONTEXT = {"viewer": b"glide identity v1 viewer", "host": b"glide identity v1 host"}


class Refusal(ValueError):
    """Well-framed but unacceptable to this checker."""


def host_flags(level, revision, window_open):
    flags = gn.HOST_FLAG_PAIRING_OPEN if window_open else 0
    if revision == 3:
        flags |= {"A": SESSION, "B": SESSION | PAIR}[level]
    return flags


def negotiated(revision, host, viewer):
    if revision != 3 and (host & (SESSION | PAIR) or viewer & SESSION):
        raise ValueError("identity bit outside revision 3")
    if host & PAIR and not host & SESSION:
        raise ValueError("pair bit alone")
    offer = PAIR if viewer & gn.VIEWER_FLAG_PAIR_REQUEST else SESSION
    if viewer & SESSION and not host & offer:
        raise ValueError("proof without offer")
    return bool(viewer & SESSION)


def viewer_flags(level, revision, host, pairing=False, entry=None):
    """After checking the host X key, before sending msg3."""
    negotiated(revision, host, 0)
    if pairing:
        if not host & gn.HOST_FLAG_PAIRING_OPEN:
            raise Refusal("pairing closed")
        return 3 if level == "B" and host & PAIR else 1
    if host & SESSION:
        return SESSION
    judge(level, entry, None)
    return 0


def digest(key):
    return hashlib.sha256(key).digest()


@dataclass(frozen=True)
class Entry:
    key_hash: bytes
    required: bool


def judge(level, entry, shown, *, saved=True):
    """Apply the table to a paired X key. None means unknown or no valid proof.
    Return the resulting entry. On refusal the caller keeps the original entry.
    """
    if level == "A":
        if entry is None and shown and saved:
            return Entry(shown.key_hash, False)
        return entry
    if level != "B":
        raise ValueError("unknown checker")
    if entry and entry.required and not shown:
        raise Refusal("proof required")
    if entry and shown and entry.key_hash != shown.key_hash:
        raise Refusal("different key")
    if not saved or not shown or (entry and entry.required):
        return entry
    return shown


@dataclass(frozen=True)
class Transcript:
    h: bytes
    viewer_x: bytes
    host_x: bytes

    def content(self, role, public, flags, viewer_hash=None):
        own = digest(public)
        fields = (self.h, self.viewer_x, self.host_x,
                  own if role == "viewer" else viewer_hash,
                  own if role == "host" else bytes(32))
        if role not in CONTEXT or len(public) != PUBLIC or any(not f or len(f) != 32 for f in fields):
            raise ValueError("invalid proof inputs")
        return b"".join(fields) + bytes([flags])

    def make(self, role, key, flags=0, viewer_hash=None):
        public = key.public_key().public_bytes_raw()
        message = self.content(role, public, flags, viewer_hash)
        signature = key.sign(message, CONTEXT[role])
        key.public_key().verify(signature, message, CONTEXT[role])
        return bytes([PROOF, flags]) + public + signature

    def check(self, role, frame, level, entry=None, viewer_hash=None):
        if len(frame) != SIZE or frame[0] != PROOF:
            raise ValueError("expected IdentityProof")
        flags, public, signature = frame[1], frame[2:2 + PUBLIC], frame[2 + PUBLIC:]
        shown = Entry(digest(public), bool(flags & R))
        if level == "B" and entry and shown.key_hash != entry.key_hash:
            raise Refusal("different key")
        message = self.content(role, public, flags, viewer_hash)
        try:
            MLDSA65PublicKey.from_public_bytes(public).verify(signature, message, CONTEXT[role])
        except InvalidSignature:
            if level == "A":
                return None
            raise Refusal("bad signature") from None
        return shown


# The phase determines both the length allowed before reading and the type after decryption.
LENGTHS = {"reveal": (49, 18), "confirm": (18,), "verdict": (18,),
           "proof": (SIZE + 16,), "proof or refusal": (SIZE + 16, 18)}
TYPES = {"reveal": (9, 8), "confirm": (10,), "verdict": (8,),
         "proof": (PROOF,), "proof or refusal": (PROOF, 8),
         "hello": (1, 0xF6), "answer": (2, 8), "files answer": (2, 8, 0xF3)}


def read(exact, cipher, phase, *, announced=False):
    length, = struct.unpack("<I", exact(4))
    allowed = LENGTHS.get(phase, range(17, 65537))
    if length not in allowed:
        raise ValueError("wrong length for " + phase)
    msg = cipher.decrypt_with_ad(b"", exact(length))
    kind = msg[0]
    if kind not in TYPES[phase]:
        raise ValueError("wrong order at " + phase)
    if kind == gn.MSG_AUTH_RESULT:
        if len(msg) != 2 or msg[1] > (REFUSED if announced else gn.AUTH_BUSY):
            raise ValueError("invalid AuthResult")
        if msg[1]:
            raise Refusal(f"AuthResult {msg[1]}")
        if phase != "verdict":
            raise ValueError("unexpected success")
    elif kind == gn.MSG_PAIR_CONFIRM:
        if not gn.parse_pair_confirm(msg):
            raise Refusal("declined")
    elif kind == PROOF:
        if len(msg) != SIZE:
            raise ValueError("invalid IdentityProof")
    elif kind == gn.MSG_PAIR_REVEAL:
        if len(msg) != 33:
            raise ValueError("invalid PairReveal")
    else:
        # Offset of the length-prefixed name/detail and bytes following it.
        at, tail = {1: (13, 0), 0xF6: (7, 0), 2: (3, 11), 0xF3: (6, 4)}[kind]
        end = at + 2 + int.from_bytes(msg[at:at + 2], "little")
        if end + tail != len(msg):
            raise ValueError("invalid hello or reply")
        msg[at + 2:end].decode("utf-8", "replace" if kind == 0xF3 else "strict")
        if phase == "files answer" and kind == 2 and msg[end:end + 4] != bytes(4):
            raise ValueError("display in files answer")
        if kind == 0xF3:
            if msg[1:5] != bytes(4) or msg[-4:] != bytes(4):
                raise ValueError("invalid FilesResult")
            raise Refusal("files refused")
        if msg[1:3] != b"\x02\0" or (kind == 0xF6 and msg[3:7] != bytes(4)):
            raise ValueError("invalid hello fields")
    return msg


def read_exchange(transcript, revision, host_flags, flags, commitment, records, c2s, s2c, *,
                  host="B", viewer="B", at_host=None, at_viewer=None):
    """Read (sender, framed bytes) in order through the first answer.
    Entries describe the paired X keys before this exchange. Pairing replaces them.
    """
    both = negotiated(revision, host_flags, flags)
    pairing = flags & gn.VIEWER_FLAG_PAIR_REQUEST
    stream = iter(records)
    keys = {"viewer": gn.CipherState(c2s), "host": gn.CipherState(s2c)}

    def receive(sender, phase):
        item = next(stream, None)
        if item is None or item[0] != sender:
            raise ValueError("missing or out-of-turn record")
        body = io.BytesIO(item[1])

        def exact(n):
            data = body.read(n)
            if len(data) != n:
                raise ValueError("short record")
            return data

        msg = read(exact, keys[sender], phase, announced=both)
        if body.read(1):
            raise ValueError("trailing bytes")
        return msg

    if pairing:
        if both and (host != "B" or viewer != "B"):
            raise ValueError("pairing proofs need B")
        if not host_flags & gn.HOST_FLAG_PAIRING_OPEN:
            raise Refusal("pairing closed")
        reveal = receive("host", "reveal")
        if gn.commitment(reveal[1:]) != commitment:
            raise ValueError("wrong commitment")
        receive("viewer", "confirm")
        at_host = at_viewer = None
    if both:
        first = receive("viewer", "proof")
        shown = transcript.check("viewer", first, host, at_host)
        at_host = judge(host, at_host, shown)
        viewer_hash = digest(first[2:2 + PUBLIC])
    else:
        at_host = judge(host, at_host, None)
        judge(viewer, at_viewer, None)

    def host_proof(phase):
        shown = transcript.check("host", receive("host", phase), viewer, at_viewer, viewer_hash)
        return judge(viewer, at_viewer, shown)

    if pairing:
        receive("host", "verdict")
        if both:
            at_viewer = host_proof("proof")
    hello = receive("viewer", "hello")
    if both and not pairing:
        at_viewer = host_proof("proof or refusal")
    receive("host", "files answer" if hello[0] == 0xF6 else "answer")
    if next(stream, None) is not None:
        raise ValueError("extra record")
    return at_host, at_viewer
