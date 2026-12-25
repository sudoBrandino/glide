"""Reference implementation of Glide's UDP video transport (docs/PROTOCOL.md §9).

Codec for the TCP path messages (UdpOffer, UdpAnswer, VideoPath), the sealed datagram format, the
datagram payloads (VideoFragment, Probe, ProbeAck, Feedback), fragmentation, the replay window and
the viewer's NACK rule. Written from the spec, independent of the Swift and Rust code.

  python3 tools/glide_udp.py --vectors OUT   write docs/udp-vectors.json to OUT
  python3 tools/glide_udp.py --selftest      check the committed vectors and the codec
"""
import json, os, struct, sys
from cryptography.hazmat.primitives.ciphers.aead import ChaCha20Poly1305

HERE = os.path.dirname(os.path.abspath(__file__))

CAP_UDP_VIDEO = 1 << 19
MSG_UDP_OFFER, MSG_UDP_ANSWER, MSG_VIDEO_PATH, MSG_UDP_CLOSE = 0xB0, 0xB1, 0xB2, 0xB3
UDP_VERSION = 1
MARKER = 0xC1
HEADER_LEN = 13
TAG_LEN = 16
FRAG_HEADER_LEN = 20
DEFAULT_MAX_DATAGRAM = 1200
MIN_MAX_DATAGRAM, MAX_MAX_DATAGRAM = 576, 1452
MAX_MSG_LEN = 32 * 1024 * 1024
REPLAY_WINDOW = 4096
MAX_NACK_RANGES = 64
WHOLE_MESSAGE = 0xFFFF  # NACK count meaning "every fragment" (a message the viewer saw nothing of)

T_FRAGMENT, T_PROBE, T_PROBE_ACK, T_FEEDBACK = 0x01, 0x02, 0x03, 0x04
F_RESYNC, F_RETRANSMIT, F_INDEPENDENT = 2, 4, 8  # bit0 is reserved (0)
NO_RESYNC = 0xFFFFFFFF
CLOSE_SILENT, CLOSE_NO_RESYNC, CLOSE_PROTOCOL = 1, 2, 3
PATH_TCP, PATH_UDP = 0, 1
ANSWER_ACCEPT, ANSWER_DECLINE = 0, 1

# Timing constants (§9.3–9.8), in ms unless noted.
REORDER_MS = 2
TAIL_MIN_MS = 5
RENACK_MIN_MS = 5
DEADLINE_MIN_MS, DEADLINE_MAX_MS, DEADLINE_FAR_MAX_MS, DEADLINE_DEFAULT_SRTT_MS = 40, 250, 800, 40
FEEDBACK_ACTIVE_MS, FEEDBACK_IDLE_MS = 10, 250
PROBE_SETUP_MS, PROBE_SETUP_MAX, PROBE_KEEPALIVE_MS = 20, 150, 1000
SETUP_TIMEOUT_MS, DEAD_PATH_MS, RESYNC_TIMEOUT_MS = 3000, 3000, 2000
FEEDBACK_MIN_GAP_MS = 2
KEYFRAME_REQUEST_MS = 250


class DecodeError(Exception):
    pass


def frag_size(max_datagram):
    return max_datagram - HEADER_LEN - TAG_LEN - FRAG_HEADER_LEN


# ------------------------------------------------------------------ TCP messages (§9.1)

def enc_udp_offer(port, conn_id, max_datagram, key_h2c, key_c2h, version=UDP_VERSION):
    assert len(key_h2c) == 32 and len(key_c2h) == 32
    return struct.pack("<BBHIH", MSG_UDP_OFFER, version, port, conn_id, max_datagram) + key_h2c + key_c2h


def dec_udp_offer(b):
    if len(b) != 1 + 1 + 2 + 4 + 2 + 64 or b[0] != MSG_UDP_OFFER:
        raise DecodeError("UdpOffer length")
    _, version, port, conn_id, max_dg = struct.unpack_from("<BBHIH", b)
    k1, k2 = b[10:42], b[42:74]
    return {"version": version, "port": port, "conn_id": conn_id, "max_datagram": max_dg, "key_h2c": k1, "key_c2h": k2}


def offer_acceptable(o):
    """The viewer's checks on a decoded UdpOffer (§9.1): True = answer status 0 may follow."""
    return (o["version"] == UDP_VERSION and o["conn_id"] != 0 and o["port"] != 0
            and MIN_MAX_DATAGRAM <= o["max_datagram"] <= MAX_MAX_DATAGRAM
            and any(o["key_h2c"]) and any(o["key_c2h"]))


def enc_udp_answer(status, port):
    return struct.pack("<BBH", MSG_UDP_ANSWER, status, port)


def dec_udp_answer(b):
    if len(b) != 4 or b[0] != MSG_UDP_ANSWER:
        raise DecodeError("UdpAnswer length")
    _, status, port = struct.unpack("<BBH", b)
    if status not in (ANSWER_ACCEPT, ANSWER_DECLINE) or (status == ANSWER_ACCEPT) == (port == 0):
        raise DecodeError("UdpAnswer status/port")
    return {"status": status, "port": port}


def enc_video_path(path, epoch, first_seq):
    return struct.pack("<BBHI", MSG_VIDEO_PATH, path, epoch, first_seq)


def dec_video_path(b):
    if len(b) != 8 or b[0] != MSG_VIDEO_PATH:
        raise DecodeError("VideoPath length")
    _, path, epoch, first = struct.unpack("<BBHI", b)
    # Epoch 0 only ends a path that never carried an epoch: VideoPath(0, 0, 0) (§9.7).
    if path not in (PATH_TCP, PATH_UDP) or (path == PATH_UDP and epoch == 0):
        raise DecodeError("VideoPath path/epoch")
    return {"path": path, "epoch": epoch, "first_seq": first}


def enc_udp_close(epoch, reason):
    return struct.pack("<BHB", MSG_UDP_CLOSE, epoch, reason)


def dec_udp_close(b):
    if len(b) != 4 or b[0] != MSG_UDP_CLOSE:
        raise DecodeError("UdpClose length")
    _, epoch, reason = struct.unpack("<BHB", b)
    if reason not in (CLOSE_SILENT, CLOSE_NO_RESYNC, CLOSE_PROTOCOL):
        raise DecodeError("UdpClose reason")
    return {"epoch": epoch, "reason": reason}


# ------------------------------------------------------------------ datagrams (§9.2)

def nonce(seq):
    return b"\0\0\0\0" + struct.pack("<Q", seq)


def seal(key, conn_id, seq, payload):
    hdr = struct.pack("<BIQ", MARKER, conn_id, seq)
    return hdr + ChaCha20Poly1305(key).encrypt(nonce(seq), payload, hdr)


def open_header(dg):
    """(conn_id, seq) from a datagram's cleartext header, or DecodeError (no crypto)."""
    if len(dg) < HEADER_LEN + TAG_LEN + 1 or dg[0] != MARKER:
        raise DecodeError("datagram header")
    _, conn_id, seq = struct.unpack_from("<BIQ", dg)
    return conn_id, seq


def open_datagram(key, dg):
    conn_id, seq = open_header(dg)
    try:
        pt = ChaCha20Poly1305(key).decrypt(nonce(seq), dg[HEADER_LEN:], dg[:HEADER_LEN])
    except Exception:
        raise DecodeError("tag")
    return conn_id, seq, pt


class ReplayWindow:
    """Accepts each seq at most once; seqs more than REPLAY_WINDOW-1 below the highest are too old."""

    def __init__(self):
        self.highest = None
        self.seen = set()

    def check(self, seq):
        if self.highest is None:
            return True
        if seq > self.highest:
            return True
        if self.highest - seq >= REPLAY_WINDOW:
            return False
        return seq not in self.seen

    def update(self, seq):
        if self.highest is None or seq > self.highest:
            self.highest = seq
        self.seen.add(seq)
        # Prune only once the set has doubled, so an update costs O(1) amortised.
        if len(self.seen) > 2 * REPLAY_WINDOW:
            lo = self.highest - REPLAY_WINDOW + 1
            self.seen = {s for s in self.seen if s >= lo}


# ------------------------------------------------------------------ payloads

def enc_fragment(flags, epoch, msg_seq, msg_len, frag_index, frag_count, sent_us, data):
    return struct.pack("<BBHIIHHI", T_FRAGMENT, flags, epoch, msg_seq, msg_len, frag_index, frag_count, sent_us & 0xFFFFFFFF) + data


def dec_fragment(pt, fsize):
    if len(pt) < FRAG_HEADER_LEN + 1 or pt[0] != T_FRAGMENT:
        raise DecodeError("fragment length")
    _, flags, epoch, msg_seq, msg_len, idx, count, sent = struct.unpack_from("<BBHIIHHI", pt)
    data = pt[FRAG_HEADER_LEN:]
    if not 1 <= msg_len <= MAX_MSG_LEN or flags & ~0b1110:
        raise DecodeError("fragment fields")
    if count != (msg_len + fsize - 1) // fsize or idx >= count:
        raise DecodeError("fragment count")
    want = fsize if idx + 1 < count else msg_len - fsize * (count - 1)
    if len(data) != want:
        raise DecodeError("fragment size")
    return {"flags": flags, "epoch": epoch, "msg_seq": msg_seq, "msg_len": msg_len, "frag_index": idx,
            "frag_count": count, "sent_us": sent, "data": data}


def fragment(message, fsize, flags, epoch, msg_seq, sent_us):
    count = (len(message) + fsize - 1) // fsize
    return [enc_fragment(flags, epoch, msg_seq, len(message), i, count, sent_us, message[i * fsize:(i + 1) * fsize])
            for i in range(count)]


def enc_probe(probe_id, sent_us, ack=False):
    return struct.pack("<BQQ", T_PROBE_ACK if ack else T_PROBE, probe_id, sent_us)


def dec_probe(pt):
    if len(pt) != 17 or pt[0] not in (T_PROBE, T_PROBE_ACK):
        raise DecodeError("probe length")
    t, pid, sent = struct.unpack("<BQQ", pt)
    return {"ack": t == T_PROBE_ACK, "probe_id": pid, "sent_us": sent}


FEEDBACK_HEADER_LEN = 32


def enc_feedback(epoch, next_seq, highest_rx, rx_packets, rx_bytes, queue_delay_us, nacks, resync_after=NO_RESYNC):
    assert len(nacks) <= MAX_NACK_RANGES
    b = struct.pack("<BHIQIIIIB", T_FEEDBACK, epoch, next_seq, highest_rx, rx_packets & 0xFFFFFFFF,
                    rx_bytes & 0xFFFFFFFF, min(queue_delay_us, 0xFFFFFFFF), resync_after, len(nacks))
    for seq, first, count in nacks:
        b += struct.pack("<IHH", seq, first, count)
    return b


def dec_feedback(pt):
    if len(pt) < FEEDBACK_HEADER_LEN or pt[0] != T_FEEDBACK:
        raise DecodeError("feedback length")
    _, epoch, next_seq, highest, rxp, rxb, qd, resync, n = struct.unpack_from("<BHIQIIIIB", pt)
    if n > MAX_NACK_RANGES or len(pt) != FEEDBACK_HEADER_LEN + 8 * n:
        raise DecodeError("feedback ranges")
    nacks = []
    for i in range(n):
        seq, first, count = struct.unpack_from("<IHH", pt, FEEDBACK_HEADER_LEN + 8 * i)
        if count == 0:
            raise DecodeError("empty NACK range")
        nacks.append((seq, first, count))
    return {"epoch": epoch, "next_seq": next_seq, "highest_rx": highest, "rx_packets": rxp, "rx_bytes": rxb,
            "queue_delay_us": qd, "resync_after": resync, "nacks": nacks}


def dec_payload(pt, fsize, from_host):
    """Decode a datagram payload by type; DecodeError for unknown types and the wrong direction."""
    if not pt:
        raise DecodeError("empty payload")
    t = pt[0]
    if t == T_FRAGMENT and from_host:
        return "fragment", dec_fragment(pt, fsize)
    if t in (T_PROBE, T_PROBE_ACK):
        return "probe", dec_probe(pt)
    if t == T_FEEDBACK and not from_host:
        return "feedback", dec_feedback(pt)
    raise DecodeError("type/direction")


# ------------------------------------------------------------------ viewer NACK rule (§9.4)

def deadline_ms(srtt_ms):
    s = DEADLINE_DEFAULT_SRTT_MS if srtt_ms is None else srtt_ms
    # Far away, a repair takes a round trip and more.
    most = min(max(s * 3 // 2 + 40, DEADLINE_MAX_MS), DEADLINE_FAR_MAX_MS)
    return min(max(4 * s + 20, DEADLINE_MIN_MS), most)


def srtt_or_default(srtt_ms):
    return DEADLINE_DEFAULT_SRTT_MS if srtt_ms is None else srtt_ms


def abandoned(arrivals, now_ms, srtt_ms, next_seq=0):
    """The msg_seqs abandoned by `now_ms` (§9.3), for a viewer that delivered nothing yet.

    `arrivals`: (t_ms, msg_seq, frag_index, frag_count[, retransmit]) in arrival order, one epoch;
    `retransmit` (bit2) defaults to 0. A message's deadline clock starts at the earliest of: its
    last fragment (index count-1) arriving; any fragment of a later message arriving; or, once it
    has a fragment, the moment no fragment of any message has arrived for max(srtt, TAIL_MIN_MS).
    A clock started only by silence is withdrawn when a first-pass fragment (bit2 clear) of the
    message arrives above every index received for it before (its first pass is still under way);
    a later silence starts it again. A message is abandoned once it is still incomplete
    deadline_ms(srtt) after its clock started; that is final. Messages from `next_seq` up to the
    newest seen are considered, including ones the viewer saw nothing of.
    """
    srtt = srtt_or_default(srtt_ms)
    tail = max(srtt, TAIL_MIN_MS)
    dl = deadline_ms(srtt_ms)
    got, counts, hard, quiet, dead = {}, {}, {}, {}, set()

    def due(s):
        starts = [x for x in (hard.get(s), quiet.get(s)) if x is not None]
        return min(starts) + dl if starts else None

    def complete(s):
        return s in got and len(got[s]) == counts[s]

    def expire(t):
        for s in set(hard) | set(quiet):
            d = due(s)
            if s not in dead and not complete(s) and d is not None and d <= t:
                dead.add(s)

    last = None
    for a in arrivals:
        t, seq, idx, count = a[:4]
        retransmit = a[4] if len(a) > 4 else 0
        if last is not None and t - last > tail:        # silence after the previous arrival
            for s in got:
                if s not in quiet:
                    quiet[s] = last + tail
        expire(t)
        if seq in dead:
            last = t
            continue
        if not retransmit and seq in got and idx > max(got[seq]):
            quiet.pop(seq, None)                        # its first pass is still arriving
        counts[seq] = count
        got.setdefault(seq, set()).add(idx)
        if idx == count - 1:
            hard[seq] = min(hard.get(seq, t), t)
        for s in range(next_seq, seq):
            hard[s] = min(hard.get(s, t), t)
        last = t
    if last is not None and now_ms - last >= tail:
        for s in got:
            if s not in quiet:
                quiet[s] = last + tail
    expire(now_ms)
    newest = max((a[1] for a in arrivals), default=next_seq - 1)
    return [s for s in range(next_seq, newest + 1) if s in dead]


def missing_ranges(arrivals, now_ms, srtt_ms, next_seq=0):
    """The NACK ranges due at `now_ms` for a fresh viewer that never NACKed before.

    `arrivals`: list of (t_ms, msg_seq, frag_index, frag_count), in arrival order, all of one epoch
    and none yet delivered or abandoned. Implements: a fragment is missing once a later fragment of
    the same message or any fragment of a later message arrived and REORDER_MS passed since; a
    message still incomplete when nothing arrived for max(srtt, TAIL_MIN_MS) has all holes missing.
    A message at or after `next_seq` with no fragment seen, once a later message arrived and
    REORDER_MS passed, is missing whole: (msg_seq, 0, WHOLE_MESSAGE).
    Returns sorted (msg_seq, first, count) ranges.
    """
    got, counts, first_later = {}, {}, {}
    last_arrival = None
    for t, seq, idx, count in arrivals:
        # If the first fragment arrives out of order, the later message already
        # revealed every hole in this one, including its tail.
        if seq not in got and (seq, None) in first_later:
            for i in range(count):
                first_later[(seq, i)] = first_later[(seq, None)]
        counts[seq] = count
        got.setdefault(seq, set()).add(idx)
        last_arrival = t if last_arrival is None else max(last_arrival, t)
        # Everything "before" this fragment that hasn't arrived becomes a hole as of t.
        for s in list(got):
            hi = idx if s == seq else (counts[s] if s < seq else 0)
            for i in range(hi):
                if i not in got[s]:
                    first_later.setdefault((s, i), t)
        for s in range(next_seq, seq):
            if s not in got:
                first_later.setdefault((s, None), t)
    tail = max(srtt_or_default(srtt_ms), TAIL_MIN_MS)
    missing = set()
    whole = set()
    for (s, i), t in first_later.items():
        if i is None:
            if s not in got and now_ms - t >= REORDER_MS:
                whole.add(s)
        elif i not in got[s] and now_ms - t >= REORDER_MS:
            missing.add((s, i))
    if last_arrival is not None and now_ms - last_arrival >= tail:
        for s in got:
            for i in range(counts[s]):
                if i not in got[s]:
                    missing.add((s, i))
    ranges = []
    for s, i in sorted(missing):
        if ranges and ranges[-1][0] == s and ranges[-1][1] + ranges[-1][2] == i:
            ranges[-1] = (s, ranges[-1][1], ranges[-1][2] + 1)
        else:
            ranges.append((s, i, 1))
    ranges += [(s, 0, WHOLE_MESSAGE) for s in whole]
    return sorted(ranges)[:MAX_NACK_RANGES]


# ------------------------------------------------------------------ vectors

KEY_H2C = bytes(range(32))
KEY_C2H = bytes(range(32, 64))
CONN = 0x11223344


def vectors():
    h = lambda b: b.hex()
    out = {}
    out["constants"] = {
        "cap_bit": 19, "version": UDP_VERSION, "marker": MARKER, "header_len": HEADER_LEN, "tag_len": TAG_LEN,
        "frag_header_len": FRAG_HEADER_LEN, "max_datagram": DEFAULT_MAX_DATAGRAM,
        "frag_size": frag_size(DEFAULT_MAX_DATAGRAM), "min_max_datagram": MIN_MAX_DATAGRAM,
        "max_max_datagram": MAX_MAX_DATAGRAM, "max_msg_len": MAX_MSG_LEN, "replay_window": REPLAY_WINDOW,
        "max_nack_ranges": MAX_NACK_RANGES, "whole_message": WHOLE_MESSAGE, "reorder_ms": REORDER_MS, "tail_min_ms": TAIL_MIN_MS,
        "renack_min_ms": RENACK_MIN_MS, "deadline_min_ms": DEADLINE_MIN_MS, "deadline_max_ms": DEADLINE_MAX_MS,
        "deadline_far_max_ms": DEADLINE_FAR_MAX_MS,
        "deadline_default_srtt_ms": DEADLINE_DEFAULT_SRTT_MS, "feedback_active_ms": FEEDBACK_ACTIVE_MS,
        "feedback_idle_ms": FEEDBACK_IDLE_MS, "probe_setup_ms": PROBE_SETUP_MS, "probe_setup_max": PROBE_SETUP_MAX,
        "probe_keepalive_ms": PROBE_KEEPALIVE_MS, "setup_timeout_ms": SETUP_TIMEOUT_MS,
        "dead_path_ms": DEAD_PATH_MS, "resync_timeout_ms": RESYNC_TIMEOUT_MS,
        "feedback_min_gap_ms": FEEDBACK_MIN_GAP_MS, "no_resync": NO_RESYNC,
        "keyframe_request_ms": KEYFRAME_REQUEST_MS,
    }
    out["messages"] = [
        {"name": "UdpOffer", "fields": {"version": 1, "port": 7420, "conn_id": CONN, "max_datagram": 1200,
                                         "key_h2c": h(KEY_H2C), "key_c2h": h(KEY_C2H)},
         "bytes": h(enc_udp_offer(7420, CONN, 1200, KEY_H2C, KEY_C2H)), "acceptable": True},
        {"name": "UdpOffer", "fields": {"version": 2, "port": 7420, "conn_id": CONN, "max_datagram": 1200,
                                         "key_h2c": h(KEY_H2C), "key_c2h": h(KEY_C2H)},
         "bytes": h(enc_udp_offer(7420, CONN, 1200, KEY_H2C, KEY_C2H, version=2)), "acceptable": False},
        {"name": "UdpOffer", "fields": {"version": 1, "port": 7420, "conn_id": CONN, "max_datagram": 500,
                                         "key_h2c": h(KEY_H2C), "key_c2h": h(KEY_C2H)},
         "bytes": h(enc_udp_offer(7420, CONN, 500, KEY_H2C, KEY_C2H)), "acceptable": False},
        {"name": "UdpOffer", "fields": {"version": 1, "port": 7420, "conn_id": 0, "max_datagram": 1200,
                                         "key_h2c": h(KEY_H2C), "key_c2h": h(KEY_C2H)},
         "bytes": h(enc_udp_offer(7420, 0, 1200, KEY_H2C, KEY_C2H)), "acceptable": False},
        {"name": "UdpOffer", "fields": {"version": 1, "port": 7420, "conn_id": CONN, "max_datagram": 1200,
                                         "key_h2c": h(bytes(32)), "key_c2h": h(KEY_C2H)},
         "bytes": h(enc_udp_offer(7420, CONN, 1200, bytes(32), KEY_C2H)), "acceptable": False},
        {"name": "UdpAnswer", "fields": {"status": 0, "port": 50000}, "bytes": h(enc_udp_answer(0, 50000))},
        {"name": "UdpAnswer", "fields": {"status": 1, "port": 0}, "bytes": h(enc_udp_answer(1, 0))},
        {"name": "VideoPath", "fields": {"path": 1, "epoch": 1, "first_seq": 0}, "bytes": h(enc_video_path(1, 1, 0))},
        {"name": "VideoPath", "fields": {"path": 0, "epoch": 1, "first_seq": 0}, "bytes": h(enc_video_path(0, 1, 0))},
        {"name": "UdpOffer", "fields": {"version": 1, "port": 0, "conn_id": CONN, "max_datagram": 1200,
                                         "key_h2c": h(KEY_H2C), "key_c2h": h(KEY_C2H)},
         "bytes": h(enc_udp_offer(0, CONN, 1200, KEY_H2C, KEY_C2H)), "acceptable": False},
        {"name": "UdpClose", "fields": {"epoch": 1, "reason": CLOSE_NO_RESYNC}, "bytes": h(enc_udp_close(1, CLOSE_NO_RESYNC))},
        {"name": "UdpClose", "fields": {"epoch": 0, "reason": CLOSE_SILENT}, "bytes": h(enc_udp_close(0, CLOSE_SILENT))},
    ]
    out["bad_messages"] = [
        {"name": "UdpOffer", "bytes": h(enc_udp_offer(7420, CONN, 1200, KEY_H2C, KEY_C2H)[:-1]), "why": "short"},
        {"name": "UdpAnswer", "bytes": h(enc_udp_answer(0, 0)), "why": "accept with port 0"},
        {"name": "UdpAnswer", "bytes": h(enc_udp_answer(1, 5)), "why": "decline with a port"},
        {"name": "UdpAnswer", "bytes": h(enc_udp_answer(2, 5)), "why": "unknown status"},
        {"name": "VideoPath", "bytes": h(enc_video_path(2, 1, 0)), "why": "unknown path"},
        {"name": "VideoPath", "bytes": h(enc_video_path(1, 0, 0)), "why": "epoch 0"},
        {"name": "VideoPath", "bytes": h(enc_video_path(1, 1, 0) + b"\0"), "why": "trailing byte"},
        {"name": "UdpClose", "bytes": h(enc_udp_close(1, 0)), "why": "reason 0"},
        {"name": "UdpClose", "bytes": h(enc_udp_close(1, 4)), "why": "unknown reason"},
        {"name": "UdpClose", "bytes": h(enc_udp_close(1, 1)[:-1]), "why": "short"},
    ]
    # A tiny VideoFrame message (the §3 plaintext: type 0x40 + payload) fragmented at frag_size 16.
    frame = bytes([0x40]) + struct.pack("<IQB", 7, 1_000_000, 1) + bytes([0, 0, 0, 1, 0x40, 0x01]) + bytes(range(20))
    frags = fragment(frame, 16, F_RESYNC, 1, 0, 0x89ABCDEF)
    out["fragmentation"] = {
        "frag_size": 16, "message": h(frame), "flags": F_RESYNC, "epoch": 1, "msg_seq": 0, "sent_us": 0x89ABCDEF,
        "payloads": [h(f) for f in frags],
    }
    pay = {
        "fragment": frags[0],
        "probe": enc_probe(1, 123456789),
        "probe_ack": enc_probe(1, 123456789, ack=True),
        "feedback": enc_feedback(1, 3, 41, 40, 46000, 1500, [(3, 1, 2), (4, 0, 1)]),
        "feedback_empty": enc_feedback(1, 0, 0, 0, 0, 0, []),
        "feedback_resync": enc_feedback(2, 9, 700, 690, 790000, 0, [], resync_after=7),
        "fragment_independent": fragment(frame, 16, F_INDEPENDENT | F_RETRANSMIT, 2, 5, 1)[2],
    }
    out["payloads"] = {k: h(v) for k, v in pay.items()}
    out["datagrams"] = [
        {"dir": "h2c", "key": h(KEY_H2C), "conn_id": CONN, "seq": 0, "payload": h(pay["fragment"]),
         "bytes": h(seal(KEY_H2C, CONN, 0, pay["fragment"]))},
        {"dir": "h2c", "key": h(KEY_H2C), "conn_id": CONN, "seq": 0x0102030405, "payload": h(pay["probe"]),
         "bytes": h(seal(KEY_H2C, CONN, 0x0102030405, pay["probe"]))},
        {"dir": "c2h", "key": h(KEY_C2H), "conn_id": CONN, "seq": 1, "payload": h(pay["probe_ack"]),
         "bytes": h(seal(KEY_C2H, CONN, 1, pay["probe_ack"]))},
        {"dir": "c2h", "key": h(KEY_C2H), "conn_id": CONN, "seq": 2, "payload": h(pay["feedback"]),
         "bytes": h(seal(KEY_C2H, CONN, 2, pay["feedback"]))},
    ]
    good = seal(KEY_C2H, CONN, 2, pay["feedback"])
    flip = bytearray(good); flip[-1] ^= 1
    hdr = bytearray(good); hdr[5] ^= 1
    out["bad_datagrams"] = [
        {"key": h(KEY_C2H), "bytes": h(bytes(flip)), "why": "tag"},
        {"key": h(KEY_C2H), "bytes": h(bytes(hdr)), "why": "header is authenticated (seq changed)"},
        {"key": h(KEY_C2H), "bytes": h(bytes([0xC2]) + good[1:]), "why": "marker"},
        {"key": h(KEY_C2H), "bytes": h(good[:HEADER_LEN + TAG_LEN]), "why": "no payload"},
        {"key": h(KEY_H2C), "bytes": h(good), "why": "wrong direction's key"},
    ]
    out["bad_payloads"] = [
        {"from_host": True, "frag_size": 16, "bytes": h(frags[0][:-1]), "why": "fragment short of frag_size"},
        {"from_host": True, "frag_size": 16, "bytes": h(enc_fragment(0, 1, 0, 33, 0, 2, 0, bytes(16))), "why": "count disagrees with length"},
        {"from_host": True, "frag_size": 16, "bytes": h(enc_fragment(0, 1, 0, 33, 3, 3, 0, bytes(1))), "why": "index past count"},
        {"from_host": True, "frag_size": 16, "bytes": h(enc_fragment(1, 1, 0, 16, 0, 1, 0, bytes(16))), "why": "reserved bit0 set"},
        {"from_host": True, "frag_size": 16, "bytes": h(enc_fragment(16, 1, 0, 16, 0, 1, 0, bytes(16))), "why": "unknown flag"},
        {"from_host": True, "frag_size": 16, "bytes": h(enc_fragment(0, 1, 0, 0, 0, 0, 0, b"")), "why": "empty message"},
        {"from_host": False, "frag_size": 16, "bytes": h(frags[0]), "why": "fragment from the viewer"},
        {"from_host": True, "frag_size": 16, "bytes": h(pay["feedback"]), "why": "feedback from the host"},
        {"from_host": False, "frag_size": 16, "bytes": h(pay["feedback"] + b"\0"), "why": "trailing byte"},
        {"from_host": False, "frag_size": 16, "bytes": h(enc_feedback(1, 0, 0, 0, 0, 0, [(1, 0, 0)])), "why": "empty NACK range"},
        {"from_host": True, "frag_size": 16, "bytes": h(pay["probe"] + b"\0"), "why": "probe trailing byte"},
        {"from_host": True, "frag_size": 16, "bytes": "05", "why": "unknown type"},
    ]
    # Replay window: a sequence of authenticated seqs and whether each is accepted.
    seqs = [0, 1, 1, 5000, 904, 905, 903, 4999, 6000, 1904, 1905, 1905]
    rw, accepted = ReplayWindow(), []
    for s in seqs:
        ok = rw.check(s)
        accepted.append(ok)
        if ok:
            rw.update(s)
    out["replay"] = {"seqs": seqs, "accepted": accepted}
    # NACK rule cases (§9.4): arrivals (t_ms, msg_seq, frag_index, frag_count) -> ranges due at now.
    cases = [
        ("in order, nothing missing", [(0, 0, 0, 3), (0, 0, 1, 3), (0, 0, 2, 3)], 10, 4),
        ("hole inside a message, within the reorder delay", [(0, 0, 0, 4), (0, 0, 2, 4)], 1, 4),
        ("hole inside a message, past the reorder delay", [(0, 0, 0, 4), (0, 0, 2, 4), (1, 0, 3, 4)], 2, 40),
        ("a later message reveals the earlier one's tail", [(0, 0, 0, 3), (1, 1, 0, 2)], 3, 40),
        ("later message arrives before the earlier one", [(0, 1, 0, 1), (1, 0, 0, 3)], 2, 40),
        ("tail loss after max(srtt, 5 ms) of silence", [(0, 0, 0, 3), (0, 0, 1, 3)], 5, 4),
        ("tail loss waits for srtt", [(0, 0, 0, 3), (0, 0, 1, 3)], 5, 8),
        ("tail loss with srtt", [(0, 0, 0, 3), (0, 0, 1, 3)], 8, 8),
        ("ranges merge; an unseen message is NACKed whole", [(0, 0, 0, 6), (0, 0, 4, 6), (0, 2, 0, 1)], 3, 40),
    ]
    out["nack"] = [{"name": n, "arrivals": [list(a) for a in arr], "now_ms": now, "srtt_ms": srtt,
                    "ranges": [list(r) for r in missing_ranges(arr, now, srtt)]} for n, arr, now, srtt in cases]
    # Abandon rule cases (§9.3): arrivals (t_ms, msg_seq, frag_index, frag_count[, retransmit]) -> msg_seqs
    # abandoned at now (deadline 40 ms at srtt 4 and at srtt 1).
    paced = [(i, 0, i, 300) for i in range(300)]                # a 300-fragment keyframe over 300 ms
    holed = [(i, 0, i, 300) for i in range(300) if i != 150]    # the same, fragment 150 lost
    # srtt 1 ms: silence after 5 ms, deadline 40 ms. A 6 ms gap after fragment 39, then the rest.
    gapped = [(i if i < 40 else i + 6, 0, i, 120) for i in range(120)]
    ab = [
        ("a large paced message is never abandoned while it arrives", paced[:250], 249, 4),
        ("complete messages are never abandoned", paced, 1000, 4),
        ("the clock starts at the last fragment, not the first", holed, 338, 4),
        ("abandoned deadline_ms after the last fragment", holed, 339, 4),
        ("a later message starts the clock", [(0, 0, 0, 3), (3, 1, 0, 1)], 42, 4),
        ("a later message starts the clock (due)", [(0, 0, 0, 3), (3, 1, 0, 1)], 43, 4),
        ("silence starts the clock (tail)", [(0, 0, 0, 3)], 44, 4),
        ("silence starts the clock (tail, due)", [(0, 0, 0, 3)], 45, 4),
        ("an unseen message is abandoned too", [(0, 0, 0, 1), (5, 2, 0, 1)], 45, 4),
        ("no rtt sample: srtt 40 ms", [(0, 0, 0, 3)], 219, None),
        ("no rtt sample: srtt 40 ms (due)", [(0, 0, 0, 3)], 220, None),
        ("a gap while a keyframe arrives doesn't abandon it", gapped, 126, 1),
        ("a gap, then the tail is really lost", gapped[:40], 83, 1),
        ("a gap, then the tail is really lost (due)", gapped[:40], 84, 1),
        ("a retransmit doesn't withdraw the silence clock", gapped[:40] + [(60, 0, 119, 120, 1)], 84, 1),
        ("a first-pass fragment withdraws it", gapped[:40] + [(60, 0, 119, 120)], 84, 1),
    ]
    out["abandon"] = [{"name": n, "arrivals": [list(a) for a in arr], "now_ms": now, "srtt_ms": srtt,
                       "abandoned": abandoned(arr, now, srtt)} for n, arr, now, srtt in ab]
    out["deadline"] = [{"srtt_ms": s, "deadline_ms": deadline_ms(s)} for s in (None, 1, 5, 20, 100, 300, 1000)]
    return out


def vectors_json():
    d = {"comment": "Generated by tools/glide_udp.py --vectors (docs/PROTOCOL.md §9); checked by glide_udp.py "
                    "--selftest, glide-selftest and cargo test. Keys are fixed test values, never use them."}
    d.update(vectors())
    return json.dumps(d, indent=1) + "\n"


def selftest():
    fails = 0

    def check(ok, what):
        nonlocal fails
        print(("ok   " if ok else "FAIL ") + what)
        fails += 0 if ok else 1

    v = vectors()
    for m in v["messages"]:
        b = bytes.fromhex(m["bytes"])
        if m["name"] == "UdpOffer":
            o = dec_udp_offer(b)
            check(offer_acceptable(o) == m["acceptable"], f"UdpOffer acceptable={m['acceptable']}")
        elif m["name"] == "UdpAnswer":
            check(dec_udp_answer(b) == m["fields"], "UdpAnswer roundtrip")
        elif m["name"] == "UdpClose":
            check(dec_udp_close(b) == m["fields"], "UdpClose roundtrip")
        else:
            check(dec_video_path(b) == m["fields"], "VideoPath roundtrip")
    for m in v["bad_messages"]:
        dec = {"UdpOffer": dec_udp_offer, "UdpAnswer": dec_udp_answer, "VideoPath": dec_video_path,
               "UdpClose": dec_udp_close}[m["name"]]
        try:
            dec(bytes.fromhex(m["bytes"]))
            check(False, f"bad {m['name']} rejected: {m['why']}")
        except DecodeError:
            check(True, f"bad {m['name']} rejected: {m['why']}")
    fr = v["fragmentation"]
    msg = b"".join(dec_fragment(bytes.fromhex(p), fr["frag_size"])["data"] for p in fr["payloads"])
    check(msg.hex() == fr["message"], "fragments reassemble")
    for d in v["datagrams"]:
        conn, seq, pt = open_datagram(bytes.fromhex(d["key"]), bytes.fromhex(d["bytes"]))
        check((conn, seq, pt.hex()) == (d["conn_id"], d["seq"], d["payload"]), f"datagram {d['dir']} seq {d['seq']} opens")
        dec_payload(pt, DEFAULT_MAX_DATAGRAM, d["dir"] == "h2c") if pt[0] != T_FRAGMENT else dec_payload(pt, 16, True)
    for d in v["bad_datagrams"]:
        try:
            open_datagram(bytes.fromhex(d["key"]), bytes.fromhex(d["bytes"]))
            check(False, f"bad datagram dropped: {d['why']}")
        except DecodeError:
            check(True, f"bad datagram dropped: {d['why']}")
    for p in v["bad_payloads"]:
        try:
            dec_payload(bytes.fromhex(p["bytes"]), p["frag_size"], p["from_host"])
            check(False, f"bad payload dropped: {p['why']}")
        except DecodeError:
            check(True, f"bad payload dropped: {p['why']}")
    check(v["replay"]["accepted"] == [True, True, False, True, False, True, False, True, True, False, True, False],
          "replay window cases")
    fb = dec_feedback(bytes.fromhex(v["payloads"]["feedback"]))
    check(fb["nacks"] == [(3, 1, 2), (4, 0, 1)] and fb["next_seq"] == 3 and fb["resync_after"] == NO_RESYNC, "feedback roundtrip")
    check(dec_feedback(bytes.fromhex(v["payloads"]["feedback_resync"]))["resync_after"] == 7, "feedback resync_after")
    check(dec_fragment(bytes.fromhex(v["payloads"]["fragment_independent"]), 16)["flags"] == F_INDEPENDENT | F_RETRANSMIT, "independent flag")
    expect = {"a large paced message is never abandoned while it arrives": [], "complete messages are never abandoned": [],
              "the clock starts at the last fragment, not the first": [], "abandoned deadline_ms after the last fragment": [0],
              "a later message starts the clock": [], "a later message starts the clock (due)": [0],
              "silence starts the clock (tail)": [], "silence starts the clock (tail, due)": [0],
              "an unseen message is abandoned too": [1], "no rtt sample: srtt 40 ms": [], "no rtt sample: srtt 40 ms (due)": [0],
              "a gap while a keyframe arrives doesn't abandon it": [], "a gap, then the tail is really lost": [],
              "a gap, then the tail is really lost (due)": [0], "a retransmit doesn't withdraw the silence clock": [0],
              "a first-pass fragment withdraws it": []}
    for c in v["abandon"]:
        check(c["abandoned"] == expect[c["name"]], f"abandon: {c['name']}")
    try:
        disk = open(os.path.join(HERE, "../docs/udp-vectors.json")).read()
        check(disk == vectors_json(), "docs/udp-vectors.json is up to date (--vectors)")
    except FileNotFoundError:
        check(False, "docs/udp-vectors.json exists")
    print("PASS" if fails == 0 else f"{fails} FAILED")
    return fails == 0


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--vectors":
        open(sys.argv[2], "w").write(vectors_json())
    elif sys.argv[1:] == ["--selftest"]:
        sys.exit(0 if selftest() else 1)
    else:
        print(__doc__)
        sys.exit(2)
