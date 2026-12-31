"""Run the exported C verifier with address and undefined behaviour sanitizers."""
import json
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
    subprocess.run(["clang", "-std=c11", "-O1", "-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=all",
                    "-I", LIB / "include", "-I", LIB / "mldsa", LIB / "GlideMLDSA.c", HERE / "verify.c", "-o", exe], check=True)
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
