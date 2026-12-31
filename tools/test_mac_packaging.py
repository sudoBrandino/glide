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
with (Path(__file__).parent / "calls").open("a") as log:
    print(cmd, *args, file=log)
if cmd == "xcrun":
    assert "APPLE_API_KEY_P8" not in os.environ
if cmd == "uname":
    print("arm64" if args == ["-m"] else "Darwin")
elif cmd == "swift":
    assert args[:5] == ["build", "-c", "release", "--build-system", "native"]
    assert args[5:7] == ["-Xswiftc", "-DGLIDE_SECURE_SCREENS"]
    out = Path(".build")
    if "--triple" in args:
        triple = args[args.index("--triple") + 1]
        assert triple.endswith("-apple-macosx15.0")
        out /= triple[:-4]
    out /= "release"
    out.mkdir(parents=True, exist_ok=True)
    product = args[args.index("--product") + 1] if "--product" in args else None
    def executable(name, body):
        path = out / name
        path.write_text("#!/bin/sh\n" + body + "\n")
        path.chmod(0o755)
    if product != "glide-host":
        executable("glide-selftest", """
echo selftest >> calls
case "$FAIL" in
    selftest) echo 'failed selftest fixture'; exit 1 ;;
    disabled) echo 'ALL TESTS PASSED' ;;
    *) echo '  ok   secure screens: offered on a direct Mac session' ;;
esac""")
    if product != "glide-selftest":
        executable("glide-host", "exit 1" if fail == "intel" and "x86_64" in str(out) else """
echo "${0##*/} $1" >> calls
case "$1" in
    --version) echo "${0##*/} $TEST_VERSION (test)" ;;
    --check-secure-screens)
        case "$FAIL" in
            direct) echo 'direct=0 managed=0 away=0' ;;
            managed) echo 'direct=1 managed=1 away=0' ;;
            away) echo 'direct=1 managed=0 away=1' ;;
            *) echo 'direct=1 managed=0 away=0' ;;
        esac ;;
    *) exit 1 ;;
esac""")
elif cmd == "xcodebuild":
    assert args == ["-version"]
    print("Xcode 27.3")
    print("Build version", "27C5021a" if fail == "beta" else "27C47")
elif cmd == "file":
    print("Mach-O" if Path(args[-1]).suffix == ".dylib" else "data")
elif cmd == "lipo":
    if args[0] == "-create":
        import shutil
        shutil.copy(args[3], args[2])
    elif args[0] == "-archs":
        print(os.environ.get("GLIDE_HOST_ARCHS", "arm64"))
    else:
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
    if args[1:2] == ["ITSAppUsesNonExemptEncryption"]:
        import plistlib
        assert args[:5] == ["-extract", "ITSAppUsesNonExemptEncryption", "raw", "-expect", "bool"]
        value = plistlib.loads(Path(args[5]).read_bytes()).get(args[1])
        sys.exit(type(value) is not bool)
    elif args[0] != "-lint":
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

    def test_cloud_archive_needs_a_boolean_export_declaration(self):
        import plistlib
        scripts = self.root / "ios/ci_scripts"
        scripts.mkdir(parents=True)
        (self.root / "tools").mkdir()
        check = scripts / "ci_pre_xcodebuild.sh"
        shutil.copy(TOOLS.parent / "ios/ci_scripts" / check.name, check)
        shutil.copy(TOOLS / "check-xcode.sh", self.root / "tools")
        self.env["CI_XCODE_CLOUD"] = "TRUE"
        for action, value, allowed in [("analyze", None, True), ("build", None, True),
                                       ("build-for-testing", None, True), ("test-without-building", None, True),
                                       ("", None, False), ("unknown", None, False),
                                       ("archive", None, False), ("archive", "false", False),
                                       ("archive", False, True), ("archive", True, True)]:
            self.env["CI_XCODEBUILD_ACTION"] = action
            flags = {} if value is None else {"ITSAppUsesNonExemptEncryption": value}
            (scripts.parent / "Info.plist").write_bytes(plistlib.dumps(flags))
            self.run_script(check, success=allowed, diagnostic=None if allowed else "distribution is on hold")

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

    def build_tree(self):
        # The real scripts build only in a private tree, with a stand-in Swift compiler.
        tools = self.root / "tools"
        tools.mkdir()
        for name in ("version.sh", "build-env.sh", "release.sh", "check-xcode.sh", "make-host-app.sh",
                     "mac-sign.sh", "glide_update.py", "check-mac-native.sh"):
            shutil.copy(TOOLS / name, tools)
        # mac-sign.sh calls PlistBuddy by absolute path on macOS.
        with (tools / "mac-sign.sh").open("a") as f:
            f.write("""
glide_plist_get() {
    python3 -c 'import plistlib,sys; print(plistlib.load(open(sys.argv[1], "rb"))[sys.argv[2][1:]])' "$@"
}
""")
        (self.root / "VERSION").write_text(VERSION)
        for name in ("install.sh", "packaging/macos/uninstall.sh", "mac/Resources/AppIcon.icns",
                     "THIRD_PARTY_NOTICES.txt", "packaging/update-keys.txt"):
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.touch()
        shutil.copy(self.root / "uname", self.root / "swift")
        (self.root / "dist").mkdir()
        self.env["TEST_VERSION"] = VERSION
        return tools

    def test_release_viewer_and_native_selftest(self):
        tools = self.build_tree()
        calls = self.run_script(tools / "release.sh", "host", success=True)
        self.assertIn("--triple arm64-apple-macosx15.0\n", calls)
        self.assertIn("--triple x86_64-apple-macosx15.0 --product glide-host", calls)
        self.assertEqual(calls.count("-Xswiftc -DGLIDE_SECURE_SCREENS"), 2)
        self.assertLess(calls.index("selftest\n"), calls.index("codesign --force"))
        self.assertLess(calls.index("codesign --verify"), calls.index("glide-viewer --check-secure-screens"))
        self.assertLess(calls.index("glide-viewer --check-secure-screens"), calls.index("ditto -c"))

    def test_native_and_cross_only_builds(self):
        make = self.build_tree() / "make-host-app.sh"
        self.run_script(make, fail="beta", diagnostic="27C47")
        calls = self.run_script(make, "--selftest", success=True)
        self.assertIn("glide-viewer --check-secure-screens", calls)
        self.assertEqual(calls.count("swift build"), 1)
        self.assertIn("selftest\n", calls)
        self.env["GLIDE_HOST_ARCHS"] = "x86_64"
        calls = self.run_script(make, "--selftest", success=True)
        self.assertIn("--triple x86_64-apple-macosx15.0 --product glide-host", calls)
        self.assertIn("--build-system native -Xswiftc -DGLIDE_SECURE_SCREENS --product glide-selftest", calls)
        self.assertNotIn("glide-viewer --check-secure-screens", calls)

    def test_failed_viewer_or_selftest_preserves_archive(self):
        tools = self.build_tree()
        original = self.zip.read_bytes()
        for fail, diagnostic in [("selftest", "failed selftest fixture"), ("disabled", "did not verify"),
                                 ("intel", "Missing Secure Screens viewer")]:
            with self.subTest(fail=fail):
                calls = self.run_script(tools / "release.sh", "host", fail=fail, diagnostic=diagnostic)
                self.assertNotIn("codesign", calls)
                self.assertEqual(self.zip.read_bytes(), original)
        self.env["GLIDE_SKIP_TESTS"] = "1"
        for fail in ("direct", "managed", "away"):
            with self.subTest(fail=fail):
                calls = self.run_script(tools / "release.sh", "host", fail=fail, diagnostic="Unexpected Secure Screens")
                self.assertNotIn("ditto", calls)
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
