"""Identity proofs (§2.8). A learns, B is proposed.

Run python3 tools/test_identity.py with tools/requirements.txt.
"""
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager, redirect_stdout
from dataclasses import replace
import hashlib
import io
from itertools import product
import json
import os
import socket
import struct
import threading
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

from cryptography.exceptions import InvalidSignature, InvalidTag
from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey

import gen_vectors
import gen_xxhfs
import glide_identity as gi
import glide_noise as gn
import mock_host
import probe_viewer

VECTORS = json.loads((gen_xxhfs.DOCS / "identity-vectors.json").read_text())
raw = bytes.fromhex
HELLO = gen_vectors.client_hello("viewer")
ANSWER = gen_vectors.server_hello("host")
FILES = b"\xf6\x02" + bytes(7)
REQUIRED = gi.Entry(bytes(32), True)


def flip(data, index=0):
    return data[:index] + bytes([data[index] ^ 1]) + data[index + 1:]


def replay(case, records=None, **options):
    t = gi.Transcript(*(raw(case[k]) for k in ("handshake_hash", "viewer_x", "host_x")))
    if records is None:
        records = [(r["sender"], raw(r["record"])) for r in case["records"]]
    for checker in ("at_host", "at_viewer"):
        if checker in case:
            options[checker] = gi.Entry(bytes(32), case[checker] == "required")
    return gi.read_exchange(t, case["revision"], case["host_flags"], case["viewer_flags"],
                            raw(case["msg2_payload"])[3:], records,
                            raw(case["c2s_key"]), raw(case["s2c_key"]), **options)


def seal(case, bodies):
    keys = {role: gn.CipherState(raw(case[k])) for role, k in (("viewer", "c2s_key"), ("host", "s2c_key"))}
    return [(role, gn.record(keys[role], body)) for role, body in bodies]


class Vectors(unittest.TestCase):
    def test_transcripts(self):
        seen = set()
        for case in VECTORS["accepted"]:
            with self.subTest(case["name"]):
                hf, vf = case["host_flags"], case["viewer_flags"]
                self.assertEqual(raw(case["msg2_payload"]), gn.msg2_payload(hf, raw(case["host_nonce"]), 3))
                self.assertEqual(raw(case["msg3_payload"]), gn.msg3_payload(vf, raw(case["viewer_nonce"]), "viewer"))
                h = raw(case["handshake_hash"])
                self.assertEqual(case["sas"], gn.sas_text(gn.sas_code(h, raw(case["viewer_nonce"]), raw(case["host_nonce"]))))
                entries = replay(case)
                sid = {}
                flags = []
                counters = {"viewer": 0, "host": 0}
                for rec in case["records"]:
                    role = rec["sender"]
                    self.assertEqual(counters[role], rec["counter"])
                    counters[role] += 1
                    msg = raw(rec["plaintext"])
                    if msg[0] != 11:
                        continue
                    self.assertEqual(len(msg), 5263)
                    self.assertEqual(len(raw(rec["record"])), 5283)
                    flags.append(msg[1])
                    sid[role] = gi.Entry(hashlib.sha256(msg[2:1954]).digest(), bool(msg[1] & 1))
                    y = sid[role].key_hash if role == "host" else bytes(32)
                    expected = h + raw(case["viewer_x"]) + raw(case["host_x"]) + sid["viewer"].key_hash + y + msg[1:2]
                    self.assertEqual(rec["context"], "glide identity v1 " + role)
                    self.assertEqual(raw(rec["signed"]), expected)
                    self.assertEqual(len(expected), 161)
                    gi.MLDSA65PublicKey.from_public_bytes(msg[2:1954]).verify(msg[1954:], expected, rec["context"].encode())
                self.assertEqual(entries, (sid.get("viewer"), sid.get("host")))
                seen.add((hf, vf, *flags))
                bodies = [(r["sender"], raw(r["plaintext"])) for r in case["records"]]
                self.assertEqual(seal(case, bodies), [(r["sender"], raw(r["record"])) for r in case["records"]])
        expected = {(2, 2, 0, 0), (3, 2, 0, 0), (7, 2, 0, 0), (3, 1), (7, 1)}
        expected.update((hf, vf, v, h) for hf, vf in [(6, 2), (7, 3)] for v, h in product(range(2), repeat=2))
        expected.add((6, 2, 0x80, 0x81))
        self.assertEqual(seen, expected)
        all_cases = VECTORS["accepted"] + VECTORS["refused"]
        self.assertEqual(len({c["handshake_hash"] for c in all_cases}), len(all_cases))

    def test_refusals(self):
        for case in VECTORS["refused"]:
            with self.subTest(case["name"]):
                if case.get("stop_before") == "msg3":
                    with self.assertRaisesRegex(gi.Refusal, "proof required"):
                        gi.viewer_flags("B", case["revision"], case["host_flags"], entry=REQUIRED)
                with self.assertRaises(ValueError) as caught:
                    replay(case)
                self.assertEqual(str(caught.exception), case["error"])

    def test_copied_proofs(self):
        cases = {c["name"]: c for c in VECTORS["refused"]}
        original = VECTORS["accepted"][0]
        for role, index in (("viewer", 0), ("host", 2)):
            replayed = cases[f"{role} other handshake"]
            self.assertNotEqual(original["handshake_hash"], replayed["handshake_hash"])
            self.assertEqual(original["records"][index]["plaintext"], replayed["records"][-1]["plaintext"])
        reflected = cases["host reflects viewer proof"]["records"]
        self.assertEqual(reflected[0]["plaintext"], reflected[-1]["plaintext"])

    def test_bad_host_signature(self):
        for prefix in ("6/2", "7/3"):
            case = next(c for c in VECTORS["accepted"] if c["name"].startswith(prefix))
            bodies = [(r["sender"], raw(r["plaintext"])) for r in case["records"]]
            changed = [(role, flip(msg, 1954) if role == "host" and msg[0] == 11 else msg)
                       for role, msg in bodies]
            with self.assertRaisesRegex(gi.Refusal, "bad signature"):
                replay(case, seal(case, changed))

    def test_pair_replaces_both_entries(self):
        for case in VECTORS["accepted"]:
            if case["viewer_flags"] & 1:
                self.assertEqual(replay(case, at_host=REQUIRED, at_viewer=REQUIRED), replay(case))

    def test_every_position(self):
        kinds = [HELLO, ANSWER, b"\x08\0", b"\x09" + bytes(32), b"\x0a\x01", b"\x0b" + bytes(5262)]
        for prefix in ("6/2", "7/3", "7/1"):
            case = next(c for c in VECTORS["accepted"] if c["name"].startswith(prefix))
            bodies = [(r["sender"], raw(r["plaintext"])) for r in case["records"]]
            for i, (sender, msg) in enumerate(bodies):
                with self.subTest(prefix, position=i):
                    for wrong in kinds:
                        if wrong[0] != msg[0]:
                            changed = bodies[:i] + [(sender, wrong)] + bodies[i + 1:]
                            with self.assertRaises(ValueError):
                                replay(case, seal(case, changed))
                    for changed in (bodies[:i], bodies[:i] + [bodies[i]] + bodies[i:]):
                        with self.assertRaises(ValueError):
                            replay(case, seal(case, changed))
            wires = seal(case, bodies)
            with self.assertRaises(InvalidTag):
                replay(case, [(wires[0][0], flip(wires[0][1], 4))] + wires[1:])

    def test_files_and_late_busy(self):
        case = VECTORS["accepted"][0]
        bodies = [(r["sender"], raw(r["plaintext"])) for r in case["records"]]
        bodies[1] = ("viewer", FILES)
        with self.assertRaisesRegex(ValueError, "display in files answer"):
            replay(case, seal(case, bodies))
        bodies[-1] = ("host", gen_vectors.server_hello("").replace(struct.pack("<HH", 2560, 1440), bytes(4)))
        replay(case, seal(case, bodies))
        for answer in (mock_host.files_result(0, 1, "off"), b"\x08\x05"):
            bodies[-1] = ("host", answer)
            with self.assertRaises(gi.Refusal):
                replay(case, seal(case, bodies))
        with self.assertRaises(ValueError) as error:
            replay(case, seal(case, bodies[:2] + [("host", mock_host.files_result(0, 1, "off"))]))
        self.assertNotIsInstance(error.exception, gi.Refusal)

    def test_commitment(self):
        case = next(c for c in VECTORS["accepted"] if c["name"].startswith("7/3"))
        bodies = [(r["sender"], raw(r["plaintext"])) for r in case["records"]]
        bodies[0] = ("host", flip(bodies[0][1], 1))
        with self.assertRaisesRegex(ValueError, "wrong commitment"):
            replay(case, seal(case, bodies))

    def test_sizes_before_body(self):
        for phase, allowed in [("proof", {5279}), ("proof or refusal", {5279, 18}),
                               ("reveal", {49, 18}), ("confirm", {18}), ("verdict", {18})]:
            for n in {0, 17, 18, 19, 49, 5278, 5279, 5280, 0xffffffff} - allowed:
                read = Mock(side_effect=[struct.pack("<I", n)])
                with self.assertRaises(ValueError):
                    gi.read(read, None, phase)
                read.assert_called_once_with(4)

    def test_auth_and_files(self):
        def read(body, phase, announced=False):
            buf = io.BytesIO(gn.record(gn.CipherState(bytes(32)), body))
            return gi.read(buf.read, gn.CipherState(bytes(32)), phase, announced=announced)

        for msg in (b"\x08\0", b"\x08\x06", b"\x08\x07", b"\x08\x01\0", ANSWER[:-1], b"\x02"):
            with self.assertRaises(ValueError) as error:
                read(msg, "answer")
            self.assertNotIsInstance(error.exception, gi.Refusal)
        self.assertEqual(read(FILES, "hello"), FILES)
        with self.assertRaisesRegex(gi.Refusal, "files refused"):
            read(b"\xf3" + bytes(4) + b"\x07" + bytes(6), "files answer")
        with self.assertRaisesRegex(gi.Refusal, "AuthResult 5"):
            read(b"\x08\x05", "answer", True)


class Rules(unittest.TestCase):
    def setUp(self):
        self.t = gi.Transcript(os.urandom(32), os.urandom(32), os.urandom(32))
        self.k = gi.MLDSA65PrivateKey.generate()
        self.key_hash = gi.digest(self.k.public_key().public_bytes_raw())

    def test_negotiation(self):
        for revision, hf, vf in product((2, 3), range(8), range(4)):
            valid = hf in (0, 1, 2, 3, 6, 7) and (revision == 3 or (hf < 2 and vf < 2))
            valid &= vf < 2 or (hf >= 6 if vf == 3 else hf >= 2)
            if valid:
                self.assertEqual(gi.negotiated(revision, hf, vf), vf >= 2)
            else:
                with self.assertRaises(ValueError):
                    gi.negotiated(revision, hf, vf)
        for rev in (2, 3):
            with self.assertRaises(gi.Refusal):
                gi.viewer_flags("B", rev, 0, entry=REQUIRED)
        self.assertEqual(gi.viewer_flags("A", 3, 0, entry=REQUIRED), 0)
        self.assertEqual(gi.viewer_flags("A", 3, 7, True), 1)
        self.assertEqual(gi.viewer_flags("B", 3, 3, True), 1)
        self.assertEqual(gi.viewer_flags("B", 3, 7, True), 3)

    def test_versions(self):
        # 1.1.1 speaks revision 2. A revision 3 peer without identities ignores the offers.
        versions = ("1.1.1", "3", "A", "B")
        for host, viewer, window, pair in product(versions, versions, (False, True), (False, True)):
            rev = 2 if "1.1.1" in (host, viewer) else 3
            hf = gi.host_flags(host, rev, window) if host in ("A", "B") else int(window)
            if pair and not window:
                if viewer in ("A", "B"):
                    with self.assertRaises(gi.Refusal):
                        gi.viewer_flags(viewer, rev, hf, True)
                continue
            vf = gi.viewer_flags(viewer, rev, hf, pair) if viewer in ("A", "B") else int(pair)
            eligible = ("B",) if pair else ("A", "B")
            self.assertEqual(gi.negotiated(rev, hf, vf), host in eligible and viewer in eligible)
        for window in (False, True):
            entry = None
            for host in ("1.1.1", "A", "B", "A", "B", "1.1.1", "B"):
                if host == "1.1.1":
                    if entry:
                        with self.assertRaises(gi.Refusal):
                            gi.viewer_flags("B", 2, int(window), entry=entry)
                    else:
                        self.assertEqual(gi.viewer_flags("B", 2, int(window)), 0)
                    continue
                self.assertEqual(gi.viewer_flags("B", 3, gi.host_flags(host, 3, window), entry=entry), 2)
                entry = gi.judge("B", entry, gi.Entry(self.key_hash, host == "B"))
            self.assertTrue(entry.required)

    def test_table(self):
        table = VECTORS["table"]
        other = gi.MLDSA65PrivateKey.generate()
        for level, state, column in product(("A", "B"), ("unknown", "stored", "required"), range(6)):
            entry = None if state == "unknown" else gi.Entry(self.key_hash, state == "required")
            with self.subTest(level=level, state=state, column=table["columns"][column]):
                try:
                    shown = None
                    if column:
                        key = other if column in (3, 4) else self.k
                        frame = self.t.make("viewer", key, int(column in (2, 4)))
                        if column == 5:
                            frame = flip(frame, 1954)
                        shown = self.t.check("viewer", frame, level, entry)
                    result = gi.judge(level, entry, shown)
                    actual = "unknown" if not result else "required" if result.required else "stored"
                    if result:
                        self.assertEqual(result.key_hash, (entry or shown).key_hash)
                except gi.Refusal:
                    actual = "refuse"
                self.assertEqual(actual, table[level][state][column])

    def test_entry_changed_after_verification(self):
        shown = self.t.check("viewer", self.t.make("viewer", self.k), "B")
        with self.assertRaisesRegex(gi.Refusal, "different key"):
            gi.judge("B", REQUIRED, shown)

    def test_failed_save(self):
        for entry in (None, gi.Entry(self.key_hash, False)):
            request = gi.Entry(self.key_hash, True)
            self.assertEqual(gi.judge("B", entry, request, saved=False), entry)
            stored = gi.judge("B", entry, gi.Entry(self.key_hash, False))
            self.assertFalse(stored.required)
            self.assertEqual(gi.judge("B", stored, request), request)

    def test_binding_and_freshness(self):
        for role in ("viewer", "host"):
            frame = self.t.make(role, self.k, 0x80, self.key_hash)
            self.assertNotEqual(frame, self.t.make(role, self.k, 0x80, self.key_hash))
            self.assertFalse(self.t.check(role, frame, "B", viewer_hash=self.key_hash).required)
            for field in ("h", "viewer_x", "host_x"):
                with self.assertRaises(gi.Refusal):
                    replace(self.t, **{field: flip(getattr(self.t, field))}).check(role, frame, "B", viewer_hash=self.key_hash)
            for i in (1, 2, 1954):
                with self.assertRaises(gi.Refusal):
                    self.t.check(role, flip(frame, i), "B", viewer_hash=self.key_hash)
            with self.assertRaises(gi.Refusal):
                self.t.check("viewer" if role == "host" else "host", frame, "B", viewer_hash=self.key_hash)
        with self.assertRaises(gi.Refusal):
            self.t.check("host", frame, "B", viewer_hash=flip(self.key_hash))
        with patch.object(gi, "MLDSA65PublicKey") as verifier:
            with self.assertRaisesRegex(gi.Refusal, "different key"):
                self.t.check("host", frame, "B", REQUIRED, self.key_hash)
            verifier.from_public_bytes.assert_not_called()
        faulty = Mock()
        faulty.public_key.return_value = self.k.public_key()
        faulty.sign.return_value = bytes(3309)
        with self.assertRaises(InvalidSignature):
            self.t.make("viewer", faulty)


class MockSessions(unittest.TestCase):
    def setUp(self):
        self.x = X25519PrivateKey.generate()
        self.m = gi.MLDSA65PrivateKey.generate()
        self.pub = gn.raw_pub(self.x)
        self.viewer_hash = gi.digest(self.m.public_key().public_bytes_raw())

    def host(self, level, paired=True):
        if not level:
            trust = Mock(key=X25519PrivateKey.generate())
            trust.pub = gn.raw_pub(trust.key)
            trust.is_paired.return_value = paired
            trust.window_open.return_value = False
            trust.args = SimpleNamespace()
            return trust
        with redirect_stdout(io.StringIO()):
            trust = mock_host.Trust(SimpleNamespace(identity=level, pair=60, pair_confirm="yes"))
        if paired:
            trust.paired.append({"key": self.pub.hex()})
        return trust

    @contextmanager
    def link(self, trust):
        v, h = socket.socketpair()
        with redirect_stdout(io.StringIO()), ThreadPoolExecutor(max_workers=1) as pool, v, h:
            v.settimeout(3)
            h.settimeout(3)
            host = mock_host.Session(h, "test", trust.args, {}, trust)
            yield v, host, pool.submit(host.handshake)

    def test_old_viewer(self):
        for level in ("A", "B"):
            trust = self.host(level, paired=False)
            with self.link(trust) as (sock, host, done):
                old = probe_viewer.Viewer.__new__(probe_viewer.Viewer)
                old.sock, old.key, old.lock = sock, self.x, threading.Lock()
                old.handshake(True, True, "viewer")
                old.send(HELLO)
                self.assertEqual(done.result(), HELLO)
                host.send_msg(ANSWER)
                self.assertEqual(old.recv(), ANSWER)
                self.assertIsNone(trust.entries[self.pub])

    def start(self, sock, trust, *, pairing=False, entry=None):
        def exact(n):
            return gn.recv_exact(sock, n)

        offer, _ = gn.viewer_offer(self.x)
        self.assertEqual(offer[:24], gn.client_preamble(3, 2))
        sock.sendall(offer)
        selection = exact(8)
        self.assertEqual(selection, gn.host_preamble(3))
        hs = gn.HandshakeXX(True, self.x, offer + selection, hfs=True)
        sock.sendall(gn.fixed_frame(hs.write_message(), gn.HFS_MSG1_LEN))
        version, hf, commit = gn.parse_msg2_payload(hs.read_message(gn.read_frame(exact, gn.HFS_MSG2_LEN)))
        self.assertEqual(hs.rs, trust.pub)
        vf = gi.viewer_flags("B", version, hf, pairing, entry)
        sock.sendall(gn.frame(hs.write_message(gn.msg3_payload(vf, os.urandom(32), "viewer"))))
        t = gi.Transcript(hs.handshake_hash(), self.pub, trust.pub)
        tx, rx = hs.split()

        def read(phase):
            return gi.read(exact, rx, phase, announced=bool(vf & 2))

        if pairing:
            self.assertEqual(gn.commitment(read("reveal")[1:]), commit)
        return t, tx, read, (hf, vf)

    def test_new_viewer_old_host(self):
        trust = self.host(None)
        with self.link(trust) as (sock, host, done):
            _, tx, read, flags = self.start(sock, trust)
            self.assertEqual(flags, (0, 0))
            sock.sendall(gn.record(tx, HELLO))
            self.assertEqual(done.result(), HELLO)
            host.send_msg(ANSWER)
            self.assertEqual(read("answer"), ANSWER)
        with self.link(trust) as (sock, host, done):
            with self.assertRaises(gi.Refusal):
                self.start(sock, trust, entry=REQUIRED)
            sock.shutdown(socket.SHUT_WR)
            with self.assertRaises(EOFError):
                done.result()

    def test_required_viewer_open_window(self):
        trust = self.host("A")
        required = gi.Entry(gi.digest(trust.signer.public_key().public_bytes_raw()), True)
        with self.link(trust) as (sock, host, done):
            t, tx, read, flags = self.start(sock, trust, entry=required)
            self.assertEqual(flags, (3, 2))
            sock.sendall(gn.record(tx, t.make("viewer", self.m, gi.R)) + gn.record(tx, HELLO))
            shown = t.check("host", read("proof or refusal"), "B", required, self.viewer_hash)
            self.assertFalse(shown.required)
            self.assertEqual(gi.judge("B", required, shown), required)
            self.assertEqual(done.result(), HELLO)
            self.assertEqual(trust.entries[self.pub], gi.Entry(self.viewer_hash, False))
            host.send_msg(ANSWER)
            self.assertEqual(read("answer"), ANSWER)

    def test_pair_and_require(self):
        trust = self.host("B", paired=False)
        with self.link(trust) as (sock, host, done):
            t, tx, read, flags = self.start(sock, trust, pairing=True)
            self.assertEqual(flags, (7, 3))
            sock.sendall(gn.record(tx, b"\x0a\x01") + gn.record(tx, t.make("viewer", self.m, gi.R)))
            self.assertEqual(read("verdict"), b"\x08\0")
            shown = t.check("host", read("proof"), "B", viewer_hash=self.viewer_hash)
            self.assertTrue(shown.required)
            self.assertEqual(trust.entries[self.pub], gi.Entry(self.viewer_hash, True))
            sock.sendall(gn.record(tx, HELLO))
            self.assertEqual(done.result(), HELLO)
            host.send_msg(ANSWER)
            self.assertEqual(read("answer"), ANSWER)
        with self.link(trust) as (sock, host, done):
            hs, hf, _ = gn.viewer_handshake(self.x, lambda n: gn.recv_exact(sock, n), sock.sendall,
                                            0, os.urandom(32), "viewer", pinned_host=trust.pub)
            self.assertEqual(hf, 6)
            with self.assertRaisesRegex(gi.Refusal, "AuthResult 1"):
                gi.read(lambda n: gn.recv_exact(sock, n), hs.split()[1], "answer")
            self.assertIsNone(done.result())

    def test_window_expires_after_reveal(self):
        trust = self.host("B", paired=False)
        with self.link(trust) as (sock, host, done):
            t, tx, read, _ = self.start(sock, trust, pairing=True)
            trust.pair_until = 0
            sock.sendall(gn.record(tx, b"\x0a\x01") + gn.record(tx, t.make("viewer", self.m)))
            self.assertEqual(read("verdict"), b"\x08\0")
            t.check("host", read("proof"), "B", viewer_hash=self.viewer_hash)
            sock.sendall(gn.record(tx, HELLO))
            self.assertEqual(done.result(), HELLO)
            self.assertTrue(trust.is_paired(self.pub))

    def test_unpaired_viewer(self):
        for level in ("A", "B"):
            trust = self.host(level, paired=False)
            with self.link(trust) as (sock, host, done):
                t, tx, read, _ = self.start(sock, trust)
                sock.sendall(gn.record(tx, t.make("viewer", self.m)) + gn.record(tx, HELLO))
                with self.assertRaisesRegex(gi.Refusal, "AuthResult 1"):
                    read("proof or refusal")
                self.assertIsNone(done.result())
                self.assertEqual(host.recv_ctr, 0)
                self.assertNotIn(self.pub, trust.entries)

    def test_refusal_survives_an_unread_hello(self):
        trust = self.host(None, paired=False)
        with self.link(trust) as (sock, host, done):
            _, tx, read, _ = self.start(sock, trust)
            sock.sendall(gn.record(tx, HELLO))
            with self.assertRaisesRegex(gi.Refusal, "AuthResult 1"):
                read("answer")
            self.assertIsNone(done.result())
            host.sock.close()
            self.assertEqual(sock.recv(1), b"")  # the end, not a reset

    def test_bad_pairing_proof(self):
        trust = self.host("B", paired=False)
        with self.link(trust) as (sock, host, done):
            t, tx, read, _ = self.start(sock, trust, pairing=True)
            sock.sendall(gn.record(tx, b"\x0a\x01") + gn.record(tx, flip(t.make("viewer", self.m), 1954)))
            with self.assertRaisesRegex(gi.Refusal, "AuthResult 3"):
                read("verdict")
            self.assertIsNone(done.result())
            self.assertFalse(trust.is_paired(self.pub))
            self.assertNotIn(self.pub, trust.entries)

    def test_session_offer_cannot_enable_pairing_proof(self):
        trust = self.host("A", paired=False)
        with self.link(trust) as (sock, host, done):
            _, hf, _ = gn.viewer_handshake(self.x, lambda n: gn.recv_exact(sock, n), sock.sendall,
                                           3, os.urandom(32), "viewer", pinned_host=trust.pub)
            self.assertEqual(hf, 3)
            sock.shutdown(socket.SHUT_WR)
            with self.assertRaisesRegex(ValueError, "proof without offer"):
                done.result()
            self.assertEqual(host.send_ctr, 0)

    def test_bad_signature(self):
        for level in ("A", "B"):
            trust = self.host(level)
            with self.link(trust) as (sock, host, done):
                t, tx, read, _ = self.start(sock, trust)
                sock.sendall(gn.record(tx, flip(t.make("viewer", self.m), 1954)) + gn.record(tx, HELLO))
                if level == "A":
                    t.check("host", read("proof or refusal"), "B", viewer_hash=self.viewer_hash)
                    self.assertEqual(done.result(), HELLO)
                else:
                    with self.assertRaisesRegex(gi.Refusal, "AuthResult 6"):
                        read("proof or refusal")
                    self.assertIsNone(done.result())
                self.assertIsNone(trust.entries.get(self.pub))


if __name__ == "__main__":
    unittest.main()
