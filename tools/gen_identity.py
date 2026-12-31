"""Proposed. No version sends or expects this.

python3 tools/gen_identity.py OUTPUT
Replay the public XXhfs encapsulation with distinct test ephemerals and nonces.
Only the fixtures use deterministic signatures.
"""
import argparse
from itertools import product
import json
from pathlib import Path
from unittest.mock import patch

import gen_vectors
import gen_xxhfs
import glide_identity as gi
import glide_mlkem as kem
import glide_noise as gn
import glide_update as update


def seed(label):
    return gi.digest(("Glide identity fixture " + label).encode())


def handshake(name, revision, host_flags, viewer_flags, kem_seed, ciphertext):
    """Run both Noise roles. Even invalid flag combinations have authentic msg2 and msg3."""
    inputs = {k: seed(name + " " + k) for k in
              ("trial_ephemeral", "viewer_ephemeral", "host_ephemeral", "viewer_nonce", "host_nonce")}
    viewer, host = (gn.priv_from(seed(role)) for role in ("viewer", "host"))
    offer, ini = gn.viewer_offer(viewer, test_ephemeral=gn.priv_from(inputs["trial_ephemeral"]))
    selection = gn.host_preamble(revision)
    he = gn.priv_from(inputs["host_ephemeral"])
    if revision == 3:
        prologue = offer + selection
        ini = gn.HandshakeXX(True, viewer, prologue, gn.priv_from(inputs["viewer_ephemeral"]), hfs=True)
        res = gn.HandshakeXX(False, host, prologue, he, hfs=True)
        key = kem.PrivateKey.from_seed(kem_seed)
        with patch.object(kem.PrivateKey, "generate", return_value=key):
            msg1 = ini.write_message()
        if res.read_message(msg1) != b"" or res.kem_public != key.public_key():
            raise ValueError("invalid XXhfs msg1")
        secret = key.decapsulate(ciphertext)
    else:
        del inputs["viewer_ephemeral"]
        res = gn.HandshakeXX(False, host, offer[:gn.CLIENT_PREAMBLE_LEN], he)
        msg1 = offer[-32:]
        if res.read_message(msg1) != b"":
            raise ValueError("invalid XX msg1")
        secret = None
    p2 = gn.msg2_payload(host_flags, inputs["host_nonce"], revision)
    with patch.object(kem, "encapsulate", return_value=(ciphertext, secret)) as enc:
        msg2 = res.write_message(p2)
        if revision == 3:
            enc.assert_called_once_with(key.public_key())
    if ini.read_message(msg2) != p2 or ini.rs != gn.raw_pub(host):
        raise ValueError("invalid msg2")
    p3 = gn.msg3_payload(viewer_flags, inputs["viewer_nonce"], "viewer")
    msg3 = ini.write_message(p3)
    if res.read_message(msg3) != p3 or res.rs != gn.raw_pub(viewer):
        raise ValueError("invalid msg3")
    h = ini.handshake_hash()
    c2s, s2c = ini.split()
    send, recv = res.split()
    if h != res.handshake_hash() or (c2s.k, s2c.k) != (recv.k, send.k):
        raise ValueError("hash or split mismatch")
    sas = gn.sas_code(h, inputs["viewer_nonce"], inputs["host_nonce"])
    return dict(name=name, revision=revision, host_flags=host_flags, viewer_flags=viewer_flags,
                **{k: v.hex() for k, v in inputs.items()}, offer=offer.hex(), selection=selection.hex(),
                msg1=msg1.hex(), msg2_payload=p2.hex(), msg2=msg2.hex(), msg3_payload=p3.hex(), msg3=msg3.hex(),
                viewer_x=res.rs.hex(), host_x=ini.rs.hex(), handshake_hash=h.hex(), sas=gn.sas_text(sas),
                c2s_key=c2s.k.hex(), s2c_key=s2c.k.hex(), records=[])


def records(case, program, viewer_r, host_r, fault=None):
    tx = {role: gn.CipherState(bytes.fromhex(case[k])) for role, k in (("viewer", "c2s_key"), ("host", "s2c_key"))}
    transcript = gi.Transcript(*(bytes.fromhex(case[k]) for k in ("handshake_hash", "viewer_x", "host_x")))

    def emit(role, body, **fields):
        counter = tx[role].n
        wire = gn.record(tx[role], body)
        case["records"].append(dict(sender=role, counter=counter, **fields, plaintext=body.hex(), record=wire.hex()))

    def proof(role, flags, viewer_hash=None):
        key = seed(role + " M")
        public = gi.MLDSA65PrivateKey.from_seed_bytes(key).public_key().public_bytes_raw()
        message = transcript.content(role, public, flags, viewer_hash)
        context = gi.CONTEXT["host" if fault == "wrong role" else role]
        signature = update._pkeyutl(program, update.ml_private(key), message, context,
                                    "-pkeyopt", "deterministic:1").stdout
        body = bytes([gi.PROOF, flags]) + public + signature
        emit(role, body[:-1] if fault == "wrong length" else body, context=context.decode(), signed=message.hex())
        return gi.digest(public)

    pair, both = case["viewer_flags"] & 1, case["viewer_flags"] & 2
    if fault == "wrong order":
        emit("host", b"\x08\x00")
        return
    if pair:
        emit("host", b"\x09" + bytes.fromhex(case["host_nonce"]))
        emit("viewer", b"\x0a\x01")
    if both or fault == "unsolicited proof":
        viewer_hash = proof("viewer", viewer_r)
        if fault in ("wrong length", "wrong role", "unsolicited proof"):
            return
    hello = gen_vectors.client_hello("viewer")
    if pair:
        emit("host", b"\x08\x00")
    else:
        emit("viewer", hello)
    if fault and fault.startswith("AuthResult"):
        emit("host", bytes([8, int(fault[-1])]))
        return
    if both:
        proof("host", host_r, viewer_hash)
    if pair:
        emit("viewer", hello)
    emit("host", gen_vectors.server_hello("host"))


def vectors():
    control = json.loads(gen_xxhfs.VECTOR.read_text())
    program = update.paired_openssl()

    def exchange(name, host, viewer, revision=3):
        return handshake(name, revision, host, viewer, bytes.fromhex(control["kem_seed"]),
                         bytes.fromhex(control["kem_ciphertext"]))

    accepted, refused = [], []
    for host, viewer in [(2, 2), (3, 2), (6, 2), (7, 2), (7, 3), (3, 1), (7, 1)]:
        choices = product((0, 1), repeat=2) if (host, viewer) in ((6, 2), (7, 3)) else [(0, 0)]
        for vr, hr in choices:
            case = exchange(f"{host}/{viewer} viewer R={vr} host R={hr}", host, viewer)
            records(case, program, vr, hr)
            accepted.append(case)
    for name, rev, hf, vf, reason in [
        ("revision 2 host bit", 2, 2, 0, "identity bit outside revision 3"),
        ("revision 2 viewer bit", 2, 0, 2, "identity bit outside revision 3"),
        ("bit2 without bit1", 3, 4, 0, "pair bit alone"),
        ("session offer only 3/3", 3, 3, 3, "proof without offer"),
        ("no offer", 3, 0, 2, "proof without offer"),
        ("only host offers", 3, 6, 0, "proof required"),
    ]:
        case = exchange(name, hf, vf, rev)
        if name == "only host offers":
            case["at_host"] = "required"
        refused.append(dict(case, error=reason))
    for name, hf, vf, reason in [
        ("unsolicited proof", 0, 0, "wrong order at hello"),
        ("wrong role", 6, 2, "bad signature"),
        ("wrong length", 6, 2, "wrong length for proof"),
        ("wrong order", 7, 3, "unexpected success"),
        *((f"AuthResult {c}", 6, 2, f"AuthResult {c}") for c in (1, 5, 6)),
    ]:
        case = exchange(name, hf, vf)
        records(case, program, 0, 0, name)
        refused.append(dict(case, error=reason))

    return {
        "_comment": "Proposed. No version sends or expects this. Public test keys only. Hex bytes. "
                    "Noise messages omit lengths. Records include lengths. A refusal stops at the first error.",
        "viewer_static": seed("viewer").hex(), "host_static": seed("host").hex(),
        "viewer_m_seed": seed("viewer M").hex(), "host_m_seed": seed("host M").hex(),
        "kem_seed": control["kem_seed"], "kem_ciphertext": control["kem_ciphertext"],
        "accepted": accepted, "refused": refused,
        "table": {
            "columns": ["absent", "valid", "valid R", "other", "other R", "bad signature"],
            "A": {"unknown": ["unknown", "stored", "stored", "stored", "stored", "unknown"],
                  "stored": ["stored"] * 6, "required": ["required"] * 6},
            "B": {"unknown": ["unknown", "stored", "required", "stored", "required", "refuse"],
                  "stored": ["stored", "stored", "required", "refuse", "refuse", "refuse"],
                  "required": ["refuse", "required", "required", "refuse", "refuse", "refuse"]},
        },
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    args.output.write_text(json.dumps(vectors(), indent=2) + "\n", encoding="utf-8")
