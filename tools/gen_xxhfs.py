"""Replay the public XXhfs pairing fixture with both roles of the Python reference.

    python3 tools/gen_xxhfs.py
    python3 tools/gen_xxhfs.py --capture NEW_FILE

Capture uses one randomized encapsulation. Replay derives the secret from the stored
ciphertext and fixture seed. Only this test harness substitutes the host's KEM output.
"""
import argparse
import json
from pathlib import Path
from unittest.mock import patch

import gen_vectors
import glide_mlkem as kem
import glide_noise as gn

DOCS = Path(__file__).resolve().parents[1] / "docs"
VECTOR = DOCS / "xxhfs-vectors.json"


def transcript(seed, ciphertext):
    # Reuse the v2 pairing test identities, payloads and nonces, with a distinct trial key.
    legacy = gen_vectors.default_inputs()
    inp = legacy["sessions"][0]
    viewer = gn.priv_from(bytes.fromhex(legacy["viewer_static"]))
    host = gn.priv_from(bytes.fromhex(legacy["host_static"]))
    trial = bytes(range(0xE0, 0x100))
    ve = gn.priv_from(bytes.fromhex(inp["viewer_ephemeral"]))
    he = gn.priv_from(bytes.fromhex(inp["host_ephemeral"]))
    n_v, n_h = bytes.fromhex(inp["viewer_nonce"]), bytes.fromhex(inp["host_nonce"])
    key = kem.PrivateKey.from_seed(seed)
    public_key = key.public_key()
    secret = key.decapsulate(ciphertext)

    offer, _ = gn.viewer_offer(viewer, test_ephemeral=gn.priv_from(trial))
    selection = gn.host_preamble(gn.HFS_VERSION)
    prologue = offer + selection
    ini = gn.HandshakeXX(True, viewer, prologue, ve, hfs=True)
    res = gn.HandshakeXX(False, host, prologue, he, hfs=True)
    with patch.object(kem.PrivateKey, "generate", return_value=kem.PrivateKey.from_seed(seed)):
        msg1 = ini.write_message()
    if res.read_message(msg1) != b"" or res.kem_public != public_key:
        raise ValueError("invalid msg1")
    p2 = gn.msg2_payload(inp["host_flags"], n_h, gn.HFS_VERSION)
    with patch.object(kem, "encapsulate", return_value=(ciphertext, secret)) as encapsulate:
        msg2 = res.write_message(p2)
        encapsulate.assert_called_once_with(public_key)
    if ini.read_message(msg2) != p2 or ini.rs != gn.raw_pub(host):
        raise ValueError("invalid msg2")
    p3 = gn.msg3_payload(inp["viewer_flags"], n_v, inp["viewer_name"])
    msg3 = ini.write_message(p3)
    if res.read_message(msg3) != p3 or res.rs != gn.raw_pub(viewer):
        raise ValueError("invalid msg3")
    h = ini.handshake_hash()
    c2s, s2c = ini.split()
    hs2c, hc2s = res.split()
    if h != res.handshake_hash() or (c2s.k, s2c.k) != (hc2s.k, hs2c.k):
        raise ValueError("hash or split mismatch")

    flights = [("viewer", offer), ("host", selection), ("viewer", gn.fixed_frame(msg1, gn.HFS_MSG1_LEN)),
               ("host", gn.fixed_frame(msg2, gn.HFS_MSG2_LEN)), ("viewer", gn.frame(msg3))]
    records = []

    def record(direction, pt):
        tx, rx = (c2s, hc2s) if direction == "c2s" else (hs2c, s2c)
        wire = gn.record(tx, pt)
        if rx.decrypt_with_ad(b"", wire[4:]) != pt:
            raise ValueError("record mismatch")
        records.append({"dir": direction, "plaintext": pt.hex(), "record": wire.hex()})
        flights.append(("viewer" if direction == "c2s" else "host", wire))

    record("s2c", bytes([gn.MSG_PAIR_REVEAL]) + n_h)
    record("c2s", bytes([gn.MSG_PAIR_CONFIRM, 1]))
    record("s2c", bytes([gn.MSG_AUTH_RESULT, gn.AUTH_OK]))
    record("c2s", gen_vectors.client_hello(inp["viewer_name"]))
    record("s2c", gen_vectors.server_hello(inp["host_name"]))

    return {
        "_comment": "Public test keys only. tools/gen_xxhfs.py replays a single captured random "
                    "encapsulation against the key from mlkem768-vectors.json. Only key generation "
                    "uses NIST test data. Messages exclude framing. Flights include framing.",
        "protocol": gn.HFS_PROTOCOL_NAME.decode(),
        "viewer_static": legacy["viewer_static"], "viewer_static_pub": gn.raw_pub(viewer).hex(),
        "host_static": legacy["host_static"], "host_static_pub": gn.raw_pub(host).hex(),
        "trial_ephemeral": trial.hex(), **inp,
        "kem_seed": seed.hex(), "kem_public_key": public_key.hex(),
        "kem_ciphertext": ciphertext.hex(), "kem_shared_secret": secret.hex(),
        "client_preamble": offer[:gn.CLIENT_PREAMBLE_LEN].hex(), "trial_msg1": offer[-gn.DHLEN:].hex(),
        "offer": offer.hex(), "host_preamble": selection.hex(), "prologue": prologue.hex(),
        "msg1": msg1.hex(), "msg2_payload": p2.hex(), "msg2": msg2.hex(),
        "msg3_payload": p3.hex(), "msg3": msg3.hex(),
        "handshake_hash": h.hex(), "c2s_key": c2s.k.hex(), "s2c_key": s2c.k.hex(),
        "commitment": gn.commitment(n_h).hex(), "sas": gn.sas_text(gn.sas_code(h, n_v, n_h)),
        "records": records, "flights": [{"from": who, "bytes": b.hex()} for who, b in flights],
    }


def capture(keygen):
    seed = bytes.fromhex(keygen["d"] + keygen["z"])
    ciphertext, secret = kem.encapsulate(bytes.fromhex(keygen["ek"]))
    doc = transcript(seed, ciphertext)
    if doc["kem_public_key"] != keygen["ek"] or doc["kem_shared_secret"] != secret.hex():
        raise ValueError("fixture key or encapsulation mismatch")
    return doc


def replay(doc):
    again = transcript(bytes.fromhex(doc["kem_seed"]), bytes.fromhex(doc["kem_ciphertext"]))
    if again != doc:
        bad = [k for k in again.keys() | doc.keys() if again.get(k) != doc.get(k)]
        raise ValueError(f"XXhfs transcript mismatch in {sorted(bad)}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--capture", type=Path, metavar="NEW_FILE")
    args = parser.parse_args()
    if args.capture:
        fixture = capture(json.loads((DOCS / "mlkem768-vectors.json").read_text()))
        with args.capture.open("x") as f:
            json.dump(fixture, f, indent=2)
            f.write("\n")
    else:
        replay(json.loads(VECTOR.read_text()))
        print("ok: XXhfs pairing transcript and transport records")
