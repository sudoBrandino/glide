"""Run the C wrapper with address and undefined behaviour sanitizers."""
import hashlib
import json
import sys
import subprocess
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
LIB = HERE.parents[1] / "Sources/GlideCore/CGlideMLDSA"
VECTORS = HERE.parents[2] / "docs/mldsa65-wycheproof.json"


def check(name, valid, *buffers):
    try:
        subprocess.run([exe, str(int(valid)), *(str(len(b)) for b in buffers)], input=b"".join(buffers), check=True)
    except subprocess.CalledProcessError:
        raise SystemExit(f"ML-DSA-65 failed: {name}")


with tempfile.TemporaryDirectory() as tmp:
    exe = Path(tmp) / "verify"
    flags = ["clang", "-std=c11", "-O1", "-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=all",
                    "-I", LIB / "include", "-I", LIB / "mldsa"]
    if sys.platform == "darwin":
        flags.extend(["-framework", "Security"])
    subprocess.run([*flags, LIB / "GlideMLDSA.c", HERE / "verify.c", "-o", exe], check=True)
    vectors = json.loads(VECTORS.read_bytes())
    count = 0
    checked_lengths = False
    for group in vectors["testGroups"]:
        key = bytes.fromhex(group["publicKey"])
        for t in group["tests"]:
            msg, ctx, sig = bytes.fromhex(t["msg"]), bytes.fromhex(t.get("ctx", "")), bytes.fromhex(t["sig"])
            valid = {"valid": True, "invalid": False}[t["result"]]
            check(t["tcId"], valid, key, msg, ctx, sig)
            count += 1
            if valid and not checked_lengths:
                for n in (0, 1, 1951, 1953, 3904):
                    check(f"{n}-byte key", False, key[:n].ljust(n, b"\0"), msg, ctx, sig)
                for n in (0, 1, 3308, 3310, 6618):
                    check(f"{n}-byte signature", False, key, msg, ctx, sig[:n].ljust(n, b"\0"))
                checked_lengths = True
    assert checked_lengths and count == vectors["numberOfTests"] == 210
    print(f"ML-DSA-65 passed {count} Wycheproof cases, wrong lengths and missing buffers")

    sign = Path(tmp) / "sign"
    subprocess.run([*flags, HERE / "sign.c", "-o", sign], check=True)
    subprocess.run([sign], check=True)
    raw = VECTORS.with_name("mldsa65-sign-wycheproof.json").read_bytes()
    assert hashlib.sha256(raw).hexdigest() == "e26b2bb9ab8d45ed570ba6828c7e40b6fa3e1545bb8bc2c449c77531760133e0"
    vectors = json.loads(raw)
    count = 0
    for group in vectors["testGroups"]:
        seed = bytes.fromhex(group["privateSeed"])
        for t in group["tests"]:
            internal = "Internal" in t["flags"]
            msg = bytes.fromhex(t["mu" if internal else "msg"])
            ctx = bytes.fromhex(t.get("ctx", ""))
            rnd = bytes.fromhex(t.get("rnd", "00" * 32))
            valid = t["result"] == "valid"
            args = [int(valid), int(internal), len(seed), len(msg), len(ctx)]
            result = subprocess.run([sign, *map(str, args)], input=seed + msg + ctx + rnd, stdout=subprocess.PIPE)
            expected = bytes.fromhex(group["publicKey"] + t["sig"]) if valid else b""
            assert result.returncode == 0 and result.stdout == expected, t["tcId"]
            count += 1
    assert count == vectors["numberOfTests"] == 105
    print(f"ML-DSA-65 passed {count} Wycheproof signing cases, length, entropy and local check failures")

    sys.path.insert(0, str(HERE.parents[2] / "tools"))
    import glide_update as update

    try:
        program = update.paired_openssl()
    except SystemExit as e:
        print(f"Skipping OpenSSL cross-check: {e}")
    else:
        seed = bytes(range(32))
        msg, ctx = bytes(161), b"glide identity v1 viewer"
        key = update.ml_public(program, seed)
        sig = update._pkeyutl(program, update.ml_private(seed), msg, ctx).stdout
        check("OpenSSL", True, key, msg, ctx, sig)
        # Use the production RNG here. Only the public fixture seed goes to the test.
        result = subprocess.run([exe, "sign", str(len(seed)), str(len(msg)), str(len(ctx)), "0"],
                                input=seed + msg + ctx, stdout=subprocess.PIPE, check=True)
        assert update.paired_verify(program)(key, result.stdout, msg, ctx)
        print("ML-DSA-65 passed the OpenSSL cross-check in both directions")
