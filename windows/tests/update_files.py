#!/usr/bin/env python3
"""CI: the releases that tests/update.ps1 installs, made of one Glide.exe built with `test-hooks`, and
signed with keys that are made here and forgotten. Two optional executables add the three-build rehearsal.

  python update_files.py Glide.exe OUTDIR  (build glide-client.exe and glide-host.exe alongside Glide.exe)

Every release is a folder of OUTDIR with what GitHub would serve: the zip and both list formats. `old` has
the installed files, and keys.txt and pairs.txt have the public keys.
"""
import base64, hashlib, json, os, sys, time, zipfile

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "tools"))
import glide_update as gu  # noqa: E402
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey  # noqa: E402
from cryptography.hazmat.primitives.asymmetric.mldsa import MLDSA65PrivateKey  # noqa: E402

PAIRED = "glide-update-2.txt"
DATE = "2027-01-15"


def main(exe, out, previous=None, following=None):
    with open(exe, "rb") as f:
        glide = f.read()
    # What tests/release-files.ps1 looks for in a release: it must find it here.
    if b"GLIDE-TEST-VERSION" not in glide:
        raise SystemExit("error: this Glide.exe has no test hooks, or they lost the text that shows it")
    keys = {n: Ed25519PrivateKey.generate() for n in ("current", "spare", "stranger")}
    ml = {n: MLDSA65PrivateKey.generate() for n in keys}
    os.makedirs(out)
    with open(os.path.join(out, "pairs.txt"), "w", newline="\n") as f:
        for n in ("current", "spare"):
            f.write(f"{n} {gu.b64(keys[n].public_key().public_bytes_raw())} {gu.b64(ml[n].public_key().public_bytes_raw())}\n")

    def paired(folder, by, inner):
        with open(os.path.join(out, folder, PAIRED), "wb") as f:
            f.write(gu.wrap_paired(inner, ml[by].sign(inner, gu.LIST_CONTEXT)))

    with open(os.path.join(out, "keys.txt"), "w", newline="\n") as f:
        for n in ("current", "spare"):
            f.write(f"{n} {base64.b64encode(keys[n].public_key().public_bytes_raw()).decode()}\n")

    def files(version):
        """What is in a release: two programs that change every time, and a text that doesn't."""
        return {"Glide.exe": glide + f"\nGLIDE-TEST-VERSION {version};".encode(), "glide-client.exe": f"forwarder {version}".encode(), "README.txt": b"the same in all"}

    signer = {"key": "current"}

    def release(folder, version, number, content, key=None, zip_changed=False, list_changed=False):
        d = os.path.join(out, folder)
        os.makedirs(d)
        path = os.path.join(d, f"Glide-{version}-windows-x64.zip")
        with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED, compresslevel=1) as z:
            for n, b in content.items():
                z.writestr(n, b)
        inside = [{"name": n, "size": len(b), "sha256": hashlib.sha256(b).hexdigest()} for n, b in content.items()]
        payload = json.dumps({"type": "glide-update", "version": version, "date": DATE, "number": number,
                              "files": [{"for": "windows-x64", "name": os.path.basename(path), "size": os.path.getsize(path),
                                         "sha256": gu.sha256_file(path), "contents": inside}],
                              "notes": [{"kind": "new", "text": f"What is new in {version}."}]}).encode()
        gu.parse(payload)
        by = key or signer["key"]
        if folder == "largest":
            payload = payload.ljust(gu.MAX_LIST - len(gu.wrap(b"", bytes(64))), b" ")
        signed = gu.wrap(payload, keys[by].sign(gu.message(payload)))
        if list_changed:
            signed = signed.replace(b"What is new", b"What is nwe")
        with open(os.path.join(d, gu.FILE_NAME), "wb") as f:
            f.write(signed)
        paired(folder, by, signed)
        if folder == "spare":
            os.makedirs(os.path.join(out, "mismatch"))
            paired("mismatch", "current", signed)
        if folder == "tampered":
            other = json.loads(payload)
            other["files"] = [{"for": "other"}]
            body = json.dumps(other).encode()
            os.makedirs(os.path.join(out, "no-windows"))
            paired("no-windows", by, gu.wrap(body, keys[by].sign(gu.message(body))))
        if zip_changed:
            with open(path, "r+b") as f:
                f.seek(os.path.getsize(path) // 2)
                b = f.read(1)
                f.seek(-1, 1)
                f.write(bytes([b[0] ^ 1]))

    old = os.path.join(out, "old")
    os.makedirs(old)
    for n, b in files("90.0.0").items():
        with open(os.path.join(old, n), "wb") as f:
            f.write(b)
    now = int(time.time()) - 1000
    if previous:
        # No version markers here. The old program comes from v1.1.1, the other
        # two are separate builds after tools/version.sh set 90.1.0 and 90.1.1.
        hashes = set()
        for i, (version, path) in enumerate((("1.1.1", previous), ("90.1.0", exe), ("90.1.1", following))):
            with open(path, "rb") as f:
                program = f.read()
            digest = hashlib.sha256(program).digest()
            if b"GLIDE-TEST-VERSION" not in program or digest in hashes:
                raise SystemExit("error: expected three different test-hooks builds")
            hashes.add(digest)
            d = os.path.join(out, "transition", version)
            os.makedirs(d)
            content = {"Glide.exe": program, "README.txt": version.encode()}
            for name, data in content.items():
                with open(os.path.join(d, name), "wb") as f:
                    f.write(data)
            if i:
                release("transition-" + version, version, now + i, content)
        os.makedirs(os.path.join(out, "transition-wrong"))
        with open(os.path.join(out, "transition-90.1.1", gu.FILE_NAME), "rb") as f:
            paired("transition-wrong", "spare", f.read())
    release("good", "90.1.0", now + 1, files("90.1.0"))
    release("largest", "90.1.1", now + 1, files("90.1.1"))
    os.makedirs(os.path.join(out, "legacy"))
    with open(os.path.join(out, "largest", gu.FILE_NAME), "rb") as src, open(os.path.join(out, "legacy", gu.FILE_NAME), "wb") as dst:
        dst.write(src.read())
    release("changed-zip", "90.2.0", now + 2, files("90.2.0"), zip_changed=True)
    release("changed-list", "90.2.0", now + 2, files("90.2.0"), list_changed=True)
    release("stranger", "90.2.0", now + 2, files("90.2.0"), key="stranger")
    # Dated for a time that hasn't come.
    release("future", "90.2.0", now + 30 * 86400, files("90.2.0"))
    # Signed by mistake: it can't be installed, but once seen it keeps every honest list of that key out.
    release("mistake", "999999.0.0", now + 86400, files("999999.0.0"), zip_changed=True)
    release("honest", "90.2.0", now + 2, files("90.2.0"))
    # The spare key puts it right, and from then on the first key counts for nothing.
    release("spare", "90.2.0", now + 2, files("90.2.0"), key="spare")
    signer["key"] = "spare"
    release("older", "90.1.5", now + 1, files("90.1.5"))
    # It starts and ends at once, and it brings a file that the version before didn't have.
    with open(os.path.join(os.environ["SystemRoot"], "System32", "hostname.exe") if os.name == "nt" else "/bin/true", "rb") as f:
        ends = f.read()
    release("ends-at-once", "90.3.0", now + 3, {**files("90.3.0"), "Glide.exe": ends, "glide-extra.txt": b"new"})
    release("not-a-program", "90.3.1", now + 4, {**files("90.3.1"), "Glide.exe": b"no program at all"})
    # The list is right, but the program says that it is another version: it runs, and is still not it.
    release("other-version", "90.3.2", now + 5, {**files("90.3.2"), "Glide.exe": files("90.2.0")["Glide.exe"]})
    release("killed", "90.4.0", now + 6, files("90.4.0"))
    release("restarted", "90.5.0", now + 7, files("90.5.0"))
    release("half", "90.6.0", now + 8, files("90.6.0"))
    release("spoiled", "90.6.1", now + 9, files("90.6.1"))
    release("tampered", "90.7.0", now + 11, files("90.7.0"))
    release("in-use", "90.8.0", now + 12, files("90.8.0"))
    release("silent-helper", "90.9.0", now + 13, files("90.9.0"))
    release("held", "90.9.1", now + 14, {**files("90.9.1"), "Glide.exe": ends})
    release("cut-off", "90.9.2", now + 15, files("90.9.2"))
    release("same", "90.9.3", now + 16, files("90.9.3"))
    release("left", "90.9.4", now + 16, files("90.9.4"))
    # What somebody copies there by hand meanwhile, and installs with install.ps1.
    release("by-hand", "91.0.0", now + 17, files("91.0.0"))
    release("left-too", "91.0.1", now + 18, files("91.0.1"))
    # install.ps1 checks all three PE resources and probes the real --version banner.
    # Only the updater sees the simulated version appended to Glide.exe.
    installer = files("91.1.0")
    for name in ("glide-client.exe", "glide-host.exe"):
        with open(os.path.join(os.path.dirname(exe), name), "rb") as f:
            installer[name] = f.read()
    release("by-installer", "91.1.0", now + 19, installer)
    release("no-room", "91.2.0", now + 20, files("91.2.0"))


if __name__ == "__main__":
    main(*sys.argv[1:])
