"""Focused session checks. Run python3 tools/test_xxhfs.py -v with tools/requirements.txt."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager, redirect_stdout
import io
import json
import os
import socket
import struct
import sys
import threading
import time
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

from cryptography.exceptions import InvalidTag
from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import gen_vectors
import gen_xxhfs
import glide_away as away
import glide_mlkem as kem
import glide_noise as gn
import glide_udp as udp
import mock_host
import probe_viewer


def flip(data, index):
    b = bytearray(data)
    b[index] ^= 1
    return bytes(b)


def exchange():
    viewer, host = X25519PrivateKey.generate(), X25519PrivateKey.generate()
    offer, _ = gn.viewer_offer(viewer)
    prologue = offer + gn.host_preamble(3)
    ini = gn.HandshakeXX(True, viewer, prologue, hfs=True)
    res = gn.HandshakeXX(False, host, prologue, hfs=True)
    res.read_message(ini.write_message())
    return ini, res


class Transcript(unittest.TestCase):
    def test_replay(self):
        doc = json.loads(gen_xxhfs.VECTOR.read_text())
        gen_xxhfs.replay(doc)
        flights = [bytes.fromhex(f["bytes"]) for f in doc["flights"]]
        self.assertEqual([len(f) for f in flights[:4]], [58, 8, 1218, 1237])
        self.assertEqual(flights[0][:26], b"GLD2\x03\0\x02\0" + bytes(16) + b"\x20\0")
        self.assertEqual(flights[1], b"GLD2\x03\0\0\0")
        self.assertEqual(flights[0] + flights[1], bytes.fromhex(doc["prologue"]))
        self.assertNotEqual(flights[0][-32:], flights[2][2:34])
        legacy = json.loads((gen_xxhfs.DOCS / "test-vectors.json").read_text())["sessions"][0]
        old_size = sum(len(bytes.fromhex(f["bytes"])) for f in legacy["flights"])
        self.assertEqual(sum(map(len, flights)) - old_size, 2322)

    def test_corruption_invalidates_state(self):
        for i in (0, 32, 1135, 1136, 1183, 1184, -1):
            with self.subTest(offset=i):
                ini, res = exchange()
                msg2 = res.write_message(gn.msg2_payload(1, bytes(32), 3))
                with self.assertRaises(InvalidTag):
                    ini.read_message(flip(msg2, i))
                self.assertIsNone(ini.rs)
                self.assertIsNone(ini.kem_private)
                for operation in (ini.split, ini.handshake_hash, ini.write_message):
                    with self.assertRaises(ValueError):
                        operation()
                with self.assertRaises(ValueError):
                    ini.read_message(msg2)
        ini, res = exchange()
        ini.read_message(res.write_message(gn.msg2_payload(1, bytes(32), 3)))
        msg3 = ini.write_message(gn.msg3_payload(1, bytes(32), "test"))
        with self.assertRaises(InvalidTag):
            res.read_message(flip(msg3, -1))
        self.assertIsNone(res.rs)
        with self.assertRaises(ValueError):
            res.split()

    def test_implicit_rejection_requires_handshake_authentication(self):
        ini, res = exchange()
        ct, secret = kem.encapsulate(res.kem_public)
        # An intact Noise tag on a wrong full-size KEM ciphertext reaches decapsulation.
        with patch.object(kem, "encapsulate", return_value=(flip(ct, 0), secret)):
            msg2 = res.write_message(gn.msg2_payload(0, bytes(32), 3))
        with patch.object(ini.kem_private, "decapsulate", wraps=ini.kem_private.decapsulate) as decap:
            with self.assertRaises(InvalidTag):
                ini.read_message(msg2)
            decap.assert_called_once_with(flip(ct, 0))
        self.assertIsNone(ini.rs)
        with self.assertRaises(ValueError):
            ini.split()

    def test_invalid_public_keys(self):
        key = X25519PrivateKey.generate()
        offer, _ = gn.viewer_offer(key)
        pre = offer + gn.host_preamble(3)
        msg1 = gn.HandshakeXX(True, key, pre, hfs=True).write_message()
        for bad in (bytes(32) + msg1[32:], msg1[:32] + b"\xff" * 1184):
            res = gn.HandshakeXX(False, key, pre, hfs=True)
            res.read_message(bad)
            with self.assertRaises(ValueError):
                res.write_message(gn.msg2_payload(0, bytes(32), 3))
            with self.assertRaises(ValueError):
                res.split()
        ini, res = exchange()
        msg2 = res.write_message(gn.msg2_payload(0, bytes(32), 3))
        with self.assertRaises(ValueError):
            ini.read_message(bytes(32) + msg2[32:])

    def test_offer_and_selection_are_bound(self):
        key = X25519PrivateKey.generate()
        offer, _ = gn.viewer_offer(key)
        pre = offer + gn.host_preamble(3)
        for index in (0, 4, 6, 8, 23, 24, 26, 57, 58, 62, 64):
            ini = gn.HandshakeXX(True, key, pre, hfs=True)
            res = gn.HandshakeXX(False, key, flip(pre, index), hfs=True)
            res.read_message(ini.write_message())
            with self.assertRaises(InvalidTag):
                ini.read_message(res.write_message(gn.msg2_payload(0, bytes(32), 3)))


class Negotiation(unittest.TestCase):
    def setUp(self):
        self.viewer, self.host = X25519PrivateKey.generate(), X25519PrivateKey.generate()
        self.writes = []

    def view(self, exact, send=None, **kw):
        return gn.viewer_handshake(self.viewer, exact, send or self.writes.append, 0, bytes(32), "viewer", **kw)

    def respond(self, pre, data, admission=lambda: (gn.ST_OK, 0)):
        return gn.host_response(self.host, pre, io.BytesIO(data).read, self.writes.append, admission, bytes(32))

    def test_old_viewer_new_host(self):
        pre = gn.client_preamble()
        ini = gn.HandshakeXX(True, self.viewer, pre)
        res = self.respond(pre, gn.frame(ini.write_message()))
        reply, = self.writes
        self.assertEqual(reply[:8], gn.host_preamble(2))
        self.assertEqual(ini.read_message(reply[10:]), gn.msg2_payload(0, bytes(32), 2))
        p3 = gn.msg3_payload(0, bytes(32), "old viewer")
        self.assertEqual(res.read_message(ini.write_message(p3)), p3)
        self.assertEqual(ini.split()[0].k, res.split()[1].k)

    def test_new_viewer_old_host_and_stripped_offer(self):
        for strip in (False, True):
            self.writes.clear()
            res = None

            def send(data):
                nonlocal res
                self.writes.append(data)
                if len(self.writes) == 1:
                    self.assertEqual(data[:24], gn.client_preamble(3, 2))
                    pre = gn.client_preamble(2, 2) if strip else data[:24]
                    res = gn.HandshakeXX(False, self.host, pre)
                    res.read_message(data[26:])
                    self.reply = io.BytesIO(gn.host_preamble() + gn.frame(res.write_message(gn.msg2_payload(0, bytes(32)))))
                else:
                    res.read_message(data[2:])

            with patch.object(kem.PrivateKey, "generate", side_effect=AssertionError("legacy must not use ML-KEM")):
                if strip:
                    with self.assertRaises(InvalidTag):
                        self.view(lambda n: self.reply.read(n), send)
                    self.assertEqual(len(self.writes), 1)
                else:
                    ini, _, _ = self.view(lambda n: self.reply.read(n), send)
                    self.assertEqual(ini.handshake_hash(), res.handshake_hash())
                    self.assertEqual(ini.split()[1].k, res.split()[0].k)

    def test_refusals_and_unknown_selections_are_terminal(self):
        for sel in (gn.host_preamble(0), gn.host_preamble(1), gn.host_preamble(4),
                    flip(gn.host_preamble(3), 0), *(gn.host_preamble(3, i) for i in (1, 2, 3, 99))):
            self.writes.clear()
            with patch.object(kem.PrivateKey, "generate", side_effect=AssertionError("premature KEM")):
                with self.assertRaises(ValueError):
                    self.view(io.BytesIO(sel).read)
            self.assertEqual(list(map(len, self.writes)), [58])
        for status in (gn.ST_PAUSED, gn.ST_RATE_LIMITED):
            with self.assertRaisesRegex(ValueError, f"host refused session \\(status {status}\\)"):
                self.view(io.BytesIO(gn.host_preamble(65535, status)).read)

    def test_bad_ranges_and_unsupported(self):
        for pre in (gn.client_preamble(2, 3), gn.client_preamble(3, 0), flip(gn.client_preamble(3), 0)):
            with self.assertRaises(ValueError):
                self.respond(pre, gn.frame(bytes(32)))
        self.assertFalse(self.writes)
        for pre in (gn.client_preamble(1, 1), gn.client_preamble(5, 4)):
            self.assertIsNone(self.respond(pre, gn.frame(bytes(32))))
            self.assertEqual(self.writes.pop(), gn.host_preamble(3, gn.ST_UNSUPPORTED_VERSION))

    def test_nonzero_reserved_bytes_and_highest_common(self):
        for hi, lo, selected in ((2, 1, 2), (2, 2, 2), (3, 2, 3), (3, 3, 3), (4, 2, 3), (4, 3, 3)):
            self.writes.clear()
            pre = flip(gn.client_preamble(hi, lo), 9)
            ini = gn.HandshakeXX(True, self.viewer, pre)
            first = gn.frame(ini.write_message())
            if selected == 3:
                ini = gn.HandshakeXX(True, self.viewer, pre + first + gn.host_preamble(3), hfs=True)
                first += gn.fixed_frame(ini.write_message(), 1216)
            res = self.respond(pre, first)
            self.assertEqual(self.writes[0][:8], gn.host_preamble(selected))
            self.assertEqual(len(self.writes), 2 if selected == 3 else 1)
            self.assertEqual(ini.read_message(b"".join(self.writes)[10:]), gn.msg2_payload(0, bytes(32), selected))
            res.read_message(ini.write_message(gn.msg3_payload(0, bytes(32), "viewer")))
            self.assertEqual(ini.handshake_hash(), res.handshake_hash())

    def test_refuse_before_crypto_and_recheck_local_state(self):
        offer, _ = gn.viewer_offer(self.viewer)
        ini = gn.HandshakeXX(True, self.viewer, offer + gn.host_preamble(3), hfs=True)
        first = offer[24:] + gn.fixed_frame(ini.write_message(), 1216)
        with patch.object(gn, "dh", side_effect=AssertionError("premature DH")), \
                patch.object(kem, "encapsulate", side_effect=AssertionError("premature KEM")):
            for status in (gn.ST_PAUSED, gn.ST_RATE_LIMITED):
                self.assertIsNone(self.respond(offer[:24], offer[24:], lambda: (status, 0)))
                self.assertEqual(self.writes.pop(), gn.host_preamble(3, status))
            # A local pause or LAN-off transition closes silently after the selection.
            admission = Mock(side_effect=[(gn.ST_OK, 1), (gn.ST_PAUSED, 0)])
            self.assertIsNone(self.respond(offer[:24], first, admission))
            self.assertEqual(self.writes, [gn.host_preamble(3)])
        self.writes.clear()
        self.respond(offer[:24], first, Mock(side_effect=[(gn.ST_OK, 1), (gn.ST_OK, 0)]))
        self.assertEqual(ini.read_message(self.writes[1][2:]), gn.msg2_payload(0, bytes(32), 3))

    def test_stall_after_selection_is_a_peer_error(self):
        offer, _ = gn.viewer_offer(self.viewer)
        read = Mock(side_effect=[offer[24:26], offer[26:], TimeoutError()])
        with self.assertRaises(TimeoutError):
            gn.host_response(self.host, offer[:24], read, self.writes.append, lambda: (gn.ST_OK, 0), bytes(32))
        self.assertEqual(self.writes, [gn.host_preamble(3)])

    def test_legacy_low_order_trial_and_host_info_size(self):
        with self.assertRaises(ValueError):
            self.respond(gn.client_preamble(2, 2), gn.frame(bytes(32)))
        self.assertFalse(self.writes)
        p2 = gn.msg2_payload(1, bytes(32), 3)
        for bad in (p2[:-1], p2 + b"\0"):
            with self.assertRaises(ValueError):
                gn.parse_msg2_payload(bad)

    def test_lengths_checked_before_body_read(self):
        self.assertEqual(gn.MAX_HANDSHAKE_MSG, 1024)
        for expected, size in ((32, 31), (32, 33), (1216, 1215), (1216, 1217), (1235, 1234),
                               (1235, 1236), (1235, 0), (None, 1025), (None, 1216), (None, 65535)):
            exact = Mock(return_value=struct.pack("<H", size))
            with self.assertRaises(ValueError):
                gn.read_frame(exact, expected)
            exact.assert_called_once_with(2)
            if expected is not None:
                with self.assertRaises(ValueError):
                    gn.fixed_frame(bytes(size), expected)
        with self.assertRaises(ValueError):
            gn.frame(bytes(1025))
        self.assertEqual(len(gn.frame(bytes(1024))), 1026)
        with self.assertRaises(ValueError):
            self.respond(gn.client_preamble(3), gn.frame(bytes(33)))
        self.assertFalse(self.writes)
        with self.assertRaises(ValueError):
            self.respond(gn.client_preamble(3), gn.frame(bytes(32)) + b"\xff\xff")
        self.assertEqual(self.writes, [gn.host_preamble(3)])
        self.writes.clear()
        with self.assertRaises(ValueError):
            self.view(io.BytesIO(gn.host_preamble(3) + b"\0\0").read)
        self.assertEqual(list(map(len, self.writes)), [58, 1218])

    def test_wrong_encrypted_version_or_pin(self):
        for version, pin, reason in ((2, gn.raw_pub(self.host), "version mismatch"), (3, bytes(32), "key mismatch")):
            self.writes.clear()

            def response(data):
                self.writes.append(data)
                if len(self.writes) == 1:
                    self.reply = io.BytesIO(gn.host_preamble(3))
                elif len(self.writes) == 2:
                    res = gn.HandshakeXX(False, self.host, self.writes[0] + gn.host_preamble(3), hfs=True)
                    res.read_message(data[2:])
                    msg2 = res.write_message(gn.msg2_payload(0, bytes(32), version))
                    self.reply = io.BytesIO(gn.fixed_frame(msg2, 1235))

            with self.assertRaisesRegex(ValueError, reason):
                self.view(lambda n: self.reply.read(n), response, pinned_host=pin)
            self.assertEqual(list(map(len, self.writes)), [58, 1218])

    def test_deadline_does_not_restart_on_fragments(self):
        sock = Mock()
        sock.recv.return_value = b"x"
        with patch.object(gn.time, "monotonic", side_effect=[1, 4, 5]):
            with self.assertRaises(TimeoutError):
                gn.recv_exact(sock, 3, deadline=5)
        self.assertEqual(sock.recv.call_count, 2)
        self.assertEqual(sock.settimeout.call_args_list[-1].args, (1,))

    def test_interruption_or_provider_failure_never_retries(self):
        for error in (EOFError(), TimeoutError()):
            self.writes.clear()
            with self.assertRaises(type(error)):
                self.view(Mock(side_effect=[gn.host_preamble(3), struct.pack("<H", 1235), error]))
            self.assertEqual(list(map(len, self.writes)), [58, 1218])
        self.writes.clear()
        with patch.object(kem.PrivateKey, "generate", side_effect=RuntimeError("missing provider")):
            with self.assertRaises(RuntimeError):
                self.view(io.BytesIO(gn.host_preamble(3)).read)
        self.assertEqual(list(map(len, self.writes)), [58])


class FragmentedSocket:
    """Force short reads, optionally carrying each write through the Away v1 relay codec."""

    def __init__(self, sock, tunnel_key):
        self.sock, self.key = sock, tunnel_key
        self.sent = []
        self.seq = self.offset = 0

    def gettimeout(self):
        return self.sock.gettimeout()

    def settimeout(self, seconds):
        self.sock.settimeout(seconds)

    def shutdown(self, how):
        self.sock.shutdown(how)

    def recv(self, size):
        return self.sock.recv(min(size, 1))

    def close(self):
        self.sock.close()

    def sendall(self, data):
        self.sent.append(data)
        if self.key is None:
            self.sock.sendall(data)
            return
        # Packet and stream header limits force both new messages to span packets.
        capacity = away.MAX_PACKET - away.HEADER_LEN - away.TAG_LEN - 11
        for start in range(0, len(data), capacity):
            chunk = data[start:start + capacity]
            frame = {"type": "stream", "offset": self.offset, "data": chunk.hex()}
            packet = away.seal_packet(self.key, self.seq, away.enc_frame(frame))
            wire = away.enc_meet({"type": "data", "call": 1, "packets": [packet.hex()]})
            encoded, = away.dec_meet(wire)["packets"]
            seq, plain = away.open_packet(self.key, bytes.fromhex(encoded))
            decoded, = away.dec_frames(plain)
            if seq != self.seq or decoded != frame:
                raise ValueError("bad relay fragment")
            self.sock.sendall(bytes.fromhex(decoded["data"]))
            self.offset += len(chunk)
            self.seq += 1


class Endpoints(unittest.TestCase):
    def setUp(self):
        self.viewer, self.host = X25519PrivateKey.generate(), X25519PrivateKey.generate()
        self.pin = gn.raw_pub(self.host)
        self.trust = Mock(key=self.host, pairing_busy=False)
        self.trust.window_open.return_value = True
        self.trust.confirm.return_value = True
        self.trust.is_paired.return_value = False
        self.output = io.StringIO()

    @contextmanager
    def link(self, tunnel=False):
        vs, hs = socket.socketpair()
        vk = hk = None
        if tunnel:
            pair = away.Pair(gn.dh(self.viewer, self.pin), self.pin, gn.raw_pub(self.viewer))
            vk, hk = pair.tunnel(os.urandom(32), os.urandom(32))
        with ThreadPoolExecutor(max_workers=1) as pool, vs, hs, redirect_stdout(self.output):
            vs.settimeout(2)
            hs.settimeout(2)
            v = probe_viewer.Viewer.__new__(probe_viewer.Viewer)
            v.sock, v.key, v.lock = FragmentedSocket(vs, vk), self.viewer, threading.Lock()
            h = mock_host.Session(FragmentedSocket(hs, hk), "fixture", SimpleNamespace(paired_file="fixture"), {}, self.trust)
            future = pool.submit(h.handshake)
            yield v, h, future

    def test_pair_then_pinned_reconnect_through_away_frames(self):
        with self.link() as (v, h, future):
            v.handshake(True, True, "viewer")
            v.send(gen_vectors.client_hello("viewer"))
            self.assertEqual(future.result(2), gen_vectors.client_hello("viewer"))
            self.assertEqual(v.handshake_version, 3)
            self.assertIn("authenticated, session v3, msg2 RTT", self.output.getvalue())
            self.assertEqual(list(map(len, v.sock.sent[:2])), [58, 1218])
            self.assertEqual(list(map(len, h.sock.sent[:2])), [8, 1237])
            self.assertNotEqual(v.sock.sent[0][-32:], v.sock.sent[1][2:34])
            self.assertEqual(v.sock.gettimeout(), 2)
            self.assertEqual(h.sock.gettimeout(), 2)
            self.trust.add.assert_called_once_with("viewer", gn.raw_pub(self.viewer))
            code, name = self.trust.confirm.call_args.args
            self.assertEqual(name, "viewer")
            self.assertIn(f"\ncode {gn.sas_text(code)}\n", self.output.getvalue())
            first = v.sock.sent[1]

        self.trust.window_open.return_value = False
        self.trust.is_paired.side_effect = lambda key: key == gn.raw_pub(self.viewer)
        with self.link(tunnel=True) as (v, h, future):
            v.handshake(False, True, "viewer", pinned_host=self.pin)
            hello = gen_vectors.client_hello("viewer")
            v.send(hello)
            self.assertEqual(future.result(2), hello)
            self.assertEqual(hello[1:3], b"\x02\0")
            self.assertNotEqual(v.sock.sent[1][34:], first[34:])
            self.assertGreater(v.sock.seq, len(v.sock.sent))
            self.assertGreater(h.sock.seq, len(h.sock.sent))
            h.send_msg(gen_vectors.server_hello("host"))
            self.assertEqual(v.recv(), gen_vectors.server_hello("host"))
            chunk = mock_host.file_chunk(1, 0, 0, bytes(2000))
            v.send(chunk)
            self.assertEqual(h.recv_msg(), chunk)
            # UDP uses independent random keys sent within the encrypted control stream.
            tx, rx = os.urandom(32), os.urandom(32)
            h.send_msg(udp.enc_udp_offer(7420, 1, udp.DEFAULT_MAX_DATAGRAM, tx, rx))
            offer = udp.dec_udp_offer(v.recv())
            self.assertEqual((offer["key_h2c"], offer["key_c2h"]), (tx, rx))
            self.assertNotIn(tx, h.sock.sent[-1])
            packet = udp.seal(tx, 1, 0, b"video")
            self.assertEqual(udp.open_datagram(offer["key_h2c"], packet), (1, 0, b"video"))

    def test_mock_replays_fixture_with_single_budget_and_msg2_rtt(self):
        doc = json.loads(gen_xxhfs.VECTOR.read_text())
        flights = [bytes.fromhex(f["bytes"]) for f in doc["flights"]]
        self.trust.key = gn.priv_from(bytes.fromhex(doc["host_static"]))
        host_e = gn.priv_from(bytes.fromhex(doc["host_ephemeral"]))
        encapsulation = bytes.fromhex(doc["kem_ciphertext"]), bytes.fromhex(doc["kem_shared_secret"])
        stream = io.BytesIO(b"".join(flights[::2]))
        clock = Mock(wraps=time)
        clock.monotonic.return_value = 0
        sock = Mock()
        sock.gettimeout.return_value = None
        # A retransmitted offer starts at 2.25 s. Its length and body share the last
        # 250 ms. XXhfs msg1 uses the original five-second budget.
        timings = {0: (2.5, 2.25), 24: (.25, 0), 26: (.25, 0), 58: (2.75, 2), 58 + 1218: (.75, .1)}

        def receive(size):
            if stream.tell() in timings:
                budget, elapsed = timings[stream.tell()]
                self.assertEqual(sock.settimeout.call_args.args, (budget,))
                clock.monotonic.return_value += elapsed
            return stream.read(size)

        sock.recv.side_effect = receive
        host = mock_host.Session(sock, "fixture", SimpleNamespace(paired_file="fixture"), {}, self.trust)
        with (patch.object(gn, "time", clock), patch.object(mock_host, "time", clock),
              patch.object(mock_host, "os") as rand, patch.object(gn, "X25519PrivateKey") as keys,
              patch.object(kem, "encapsulate", return_value=encapsulation), redirect_stdout(self.output)):
            rand.urandom.return_value = bytes.fromhex(doc["host_nonce"])
            keys.generate.return_value = host_e
            self.assertEqual(host.handshake(), gen_vectors.client_hello(doc["viewer_name"]))
        self.assertEqual([c.args[0] for c in sock.sendall.call_args_list], flights[1:8:2])
        self.assertIn("session v3, msg2 RTT 100.0 ms", self.output.getvalue())

    def test_v1_still_replies_version_two(self):
        with self.link() as (v, h, future):
            v.sock.sendall(b"GLD1" + bytes(50))
            self.assertEqual(v.exact(70), b"GLD1\x02\0" + bytes(64))
            self.assertIsNone(future.result(2))

    def test_pair_window_closed(self):
        self.trust.window_open.return_value = False
        with self.link() as (v, h, future):
            with self.assertRaisesRegex(ValueError, "pairing window closed"):
                v.handshake(True, True, "viewer")
            with self.assertRaises(EOFError):
                future.result(2)
            self.assertEqual(list(map(len, v.sock.sent)), [58, 1218])
            self.trust.add.assert_not_called()
            self.trust.confirm.assert_not_called()

    def test_window_closes_after_msg2(self):
        self.trust.window_open.side_effect = [True, True, False]
        with self.link() as (v, h, future):
            with self.assertRaisesRegex(ValueError, "pairing refused: 0802"):
                v.handshake(True, True, "viewer")
            self.assertIsNone(future.result(2))
            self.assertIsNone(v.tx)
            self.trust.add.assert_not_called()
            self.trust.confirm.assert_not_called()

    def test_pinned_coalesced_msg3_and_hello(self):
        self.trust.is_paired.return_value = True
        with self.link() as (v, h, future):
            writes = []

            def send(data):
                writes.append(data)
                if len(writes) < 3:
                    v.sock.sendall(data)

            ini, _, _ = gn.viewer_handshake(v.key, v.exact, send, 0, bytes(32), "viewer", pinned_host=self.pin)
            hello = gen_vectors.client_hello("viewer")
            v.sock.sendall(writes[2] + gn.record(ini.split()[0], hello))
            self.assertEqual(future.result(2), hello)

    def test_unknown_viewer(self):
        with self.link() as (v, h, future):
            v.handshake(False, True, "viewer", pinned_host=self.pin)
            self.assertEqual(v.recv(), bytes([gn.MSG_AUTH_RESULT, gn.AUTH_UNKNOWN_VIEWER]))
            self.assertIsNone(future.result(2))
            self.trust.add.assert_not_called()

    def test_interrupted_selection(self):
        with self.link() as (v, h, future):
            v.sock.sendall(gn.viewer_offer(self.viewer)[0])
            self.assertEqual(v.exact(8), gn.host_preamble(3))
            v.sock.sendall(struct.pack("<H", 1216) + bytes(64))
            v.sock.sock.shutdown(socket.SHUT_WR)
            with self.assertRaises(EOFError):
                future.result(2)
            self.assertEqual(h.sock.sent, [gn.host_preamble(3)])
            self.trust.add.assert_not_called()


if __name__ == "__main__":
    unittest.main()
