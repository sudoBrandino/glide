"""Offline checks for the Mac release scripts. No Apple tools, credentials or network needed."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
import zipfile


TOOLS = Path(__file__).resolve().parent
VERSION = (TOOLS.parent / "VERSION").read_text().strip()

# Run the scripts with stand-ins on PATH. Use real zip bytes for the updater's archive checks.
STUB = r'''#!/usr/bin/env python3
import json, os, sys, zipfile
from pathlib import Path

cmd, args = Path(sys.argv[0]).name, sys.argv[1:]
fail = os.environ.get("FAIL")
with open("calls", "a") as log:
    print(cmd, *args, file=log)
if cmd == "xcrun":
    assert "APPLE_API_KEY_P8" not in os.environ
if cmd == "uname":
    print("Darwin")
elif cmd == "xcodebuild":
    assert args == ["-version"]
    print("Xcode 27.3")
    print("Build version", "27C5021a" if fail == "beta" else "27C47")
elif cmd == "file":
    print("Mach-O" if Path(args[-1]).suffix == ".dylib" else "data")
elif cmd == "lipo":
    assert args[1:] == ["-verify_arch", "arm64"]
    sys.exit(fail == Path(args[0]).name)
elif cmd == "security":
    if args[0] == "unlock-keychain":
        sys.exit(fail == "unlock")
    print('1) AAAA "Test Identity"')
    print('2)', 'BBBB' if fail == "ambiguous" else 'AAAA', '"Test Identity"')
elif cmd == "codesign":
    if args[0] == "-dr":
        print("designated")
    sys.exit(fail == args[0])
elif cmd == "plutil":
    print(json.loads(Path(args[-1]).read_text())[args[1]])
elif cmd == "ditto":
    src, dest = map(Path, args[-2:])
    if args[0] == "-x":
        with zipfile.ZipFile(src) as z:
            z.extractall(dest)
        bin = dest / "Glide.app/Contents/MacOS"
        (bin / "Glide").chmod(0o755)
        for name in ("glide-host", "glide-viewer"):
            if fail != name:
                (bin / name).symlink_to("Glide")
    else:
        assert args[:-2] == ["-c", "-k", "--norsrc", "--noextattr", "--keepParent"]
        with zipfile.ZipFile(dest, "w") as z:
            for path in [src, *sorted(src.rglob("*"))]:
                if not path.is_symlink() and not (fail == "lost-ticket" and path.name == "ticket"):
                    z.write(path, path.relative_to(src.parent))
        sys.exit(fail == "repack")
elif cmd == "xcrun":
    action = args[1]
    if action == "submit":
        assert Path(args[args.index("--key") + 1]).is_file()
        reply = {"status": "Invalid" if fail == "rejected" else "Accepted"}
        if fail != "missing-id":
            reply["id"] = "submission-id"
        print(json.dumps(reply))
        sys.exit(fail == "submit")
    elif action == "log":
        print("Apple log")
    else:
        target = Path(args[2])
        if target.is_dir():
            target = target / "Contents/ticket"
        if action == "staple":
            with target.open("ab") as out:
                out.write(b"ticket")
        elif action == "validate":
            assert target.read_bytes().endswith(b"ticket")
        sys.exit(fail == action)
elif cmd == "spctl":
    sys.exit(fail == "assessment")
elif cmd == "pkgutil":
    sys.exit(fail == "signature")
else:
    raise AssertionError(cmd)
'''


class Packaging(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        for tool in "uname xcodebuild file lipo security codesign plutil ditto xcrun spctl pkgutil".split():
            path = self.root / tool
            path.write_text(STUB)
            path.chmod(0o755)
        self.env = dict(PATH=f"{self.root}:{os.environ['PATH']}", TMPDIR=str(self.root),
                        GLIDE_BUILD_ENV="/dev/null", GLIDE_BUILD_COMMIT="test", GLIDE_RELEASE_OUT=".",
                        APPLE_API_KEY_ID="EXAMPLE123", APPLE_API_ISSUER="example",
                        APPLE_API_KEY_P8="-----BEGIN PRIVATE KEY-----\nfake")
        self.zip = self.root / f"Glide-{VERSION}-macos-universal.zip"
        with zipfile.ZipFile(self.zip, "w") as z:
            for name in ("Glide.app/", "Glide.app/Contents/", "Glide.app/Contents/MacOS/"):
                z.writestr(name, b"")
            exe = zipfile.ZipInfo("Glide.app/Contents/MacOS/Glide")
            exe.external_attr = 0o100755 << 16
            z.writestr(exe, b"program")
        self.dmg = self.root / "a disk.dmg"
        self.pkg = self.root / "a package.pkg"
        for file in (self.dmg, self.pkg):
            file.write_bytes(b"signed")

    def run_script(self, *args, fail="", success=False, diagnostic=None):
        calls = self.root / "calls"
        calls.write_text("")
        before = set(self.root.iterdir())
        result = subprocess.run(["bash", *args], cwd=self.root, env=dict(self.env, FAIL=fail),
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        self.assertEqual(result.returncode == 0, success, result.stdout)
        if diagnostic:
            self.assertIn(diagnostic, result.stdout)
        self.assertEqual(set(self.root.iterdir()), before, result.stdout)
        return calls.read_text()

    def test_xcode_build_number(self):
        for check in [TOOLS / "check-xcode.sh", TOOLS.parent / "ios/ci_scripts/ci_pre_xcodebuild.sh"]:
            self.run_script(check, success=True)
            self.run_script(check, fail="beta", diagnostic="27C47")

    def test_apple_silicon_in_nested_code(self):
        app = self.root / "Test Glide.app"
        exe = app / "Contents/MacOS/Glide"
        lib = app / "Contents/Frameworks/An old plug-in.dylib"
        for f in [exe, lib]:
            f.parent.mkdir(parents=True)
            f.touch()
        (app / "Contents/data").touch()
        check = TOOLS / "check-mac-native.sh"
        calls = self.run_script(check, app, success=True)
        self.assertEqual(calls.count("lipo "), 2)
        for f in [exe, lib]:
            self.run_script(check, app, fail=f.name, diagnostic="Missing native Apple silicon code")

    def test_failed_native_selftest_stops_before_signing(self):
        # Use a private build tree so this test never invokes Swift or modifies a real build.
        tools = self.root / "tools"
        tools.mkdir()
        for name in ("version.sh", "build-env.sh", "release.sh", "check-xcode.sh", "make-host-app.sh", "mac-sign.sh"):
            shutil.copy(TOOLS / name, tools)
        (self.root / "VERSION").write_text(VERSION)
        binary = self.root / "mac/.build/arm64-apple-macosx/release/glide-selftest"
        binary.parent.mkdir(parents=True)
        for path, body in [(self.root / "swift", "exit 0"),
                           (self.root / "uname", 'if [ "$1" = -m ]; then echo arm64; else echo Darwin; fi'),
                           (binary, "echo 'failed selftest fixture'; exit 1")]:
            path.write_text("#!/bin/sh\n" + body + "\n")
            path.chmod(0o755)
        original = self.zip.read_bytes()
        calls = self.run_script(tools / "release.sh", "host", diagnostic="failed selftest fixture")
        self.assertNotIn("codesign", calls)
        self.assertEqual(self.zip.read_bytes(), original)

    def test_stapled_downloads(self):
        calls = self.run_script(TOOLS / "notarize.sh", self.zip, self.dmg.name, self.pkg, success=True)
        self.assertEqual(calls.count("notarytool submit"), 3)
        for kind in ("execute", "open", "install"):
            self.assertIn(f"spctl --assess --type {kind}", calls)
        with zipfile.ZipFile(self.zip) as z:
            self.assertEqual(z.read("Glide.app/Contents/ticket"), b"ticket")
        for path in (self.dmg, self.pkg):
            self.assertEqual(path.read_bytes(), b"signedticket")

    def test_bad_archive_never_unpacked_or_submitted(self):
        with zipfile.ZipFile(self.zip, "a") as z:
            z.writestr("another.app/", b"")
        for args in [(TOOLS / "notarize.sh", self.zip), (TOOLS / "release.sh", "pkg"), (TOOLS / "release.sh", "dmg")]:
            calls = self.run_script(*args, diagnostic="a name outside Glide.app")
            self.assertNotIn("ditto", calls)
            self.assertNotIn("submit", calls)

    def test_failure_keeps_original(self):
        for file, failures in [(self.zip, ["repack", "lost-ticket", "--verify", "glide-viewer"]),
                               (self.dmg, ["staple", "validate", "assessment"]),
                               (self.pkg, ["signature", "submit", "rejected", "missing-id", "assessment"])]:
            original = file.read_bytes()
            for fail in failures:
                with self.subTest(fail=fail, file=file.name):
                    calls = self.run_script(TOOLS / "notarize.sh", file, fail=fail)
                    self.assertEqual(file.read_bytes(), original)
                    if fail in ("signature", "--verify", "glide-viewer"):
                        self.assertNotIn("submit", calls)
                    if fail == "lost-ticket":
                        self.assertIn("stapler validate", calls)
                    if fail in ("submit", "rejected", "missing-id"):
                        self.assertNotIn("stapler", calls)
                        if fail != "missing-id":
                            self.assertIn("notarytool log submission-id", calls)

    def test_keychain_and_signing_errors(self):
        del self.env["APPLE_API_KEY_P8"]
        self.env.update(GLIDE_SIGN_ID="Test Identity", GLIDE_SIGN_KEYCHAIN="test keychain",
                        GLIDE_SIGN_KEYCHAIN_PASSWORD_FILE="password", GLIDE_HARDENED_RUNTIME="1")
        (self.root / "test keychain").touch()
        (self.root / "password").write_text("test")
        args = ("-c", 'set -uo pipefail; source "$1"; glide_sign_app Glide.app test', "test", TOOLS / "mac-sign.sh")
        calls = self.run_script(*args, success=True)
        self.assertIn("--options runtime --timestamp --keychain test keychain --sign AAAA", calls)
        for fail in ("unlock", "ambiguous", "--force", "--verify"):
            calls = self.run_script(*args, fail=fail)
            if fail in ("unlock", "ambiguous"):
                self.assertNotIn("codesign --force", calls)


if __name__ == "__main__":
    unittest.main()
