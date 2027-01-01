#!/usr/bin/env python3
"""Which jobs of ci.yml a pull request or push needs (its job `changes`).

  ci_jobs.py BASE              compares BASE with HEAD; prints `name=true|false` for each group of jobs
  ci_jobs.py --in GROUP        reads paths on stdin; fails when one of them wouldn't run GROUP
  ci_jobs.py --selftest

A job is skipped only when no changed file can reach what it builds or runs. Each group below names the
files that can't, and why; a file that nobody thought of runs everything. `secure` is the other way
round, a list of what it needs, because its programs contain little of Glide: the job `cross-secure`
compares the list with the source files that are really in them.

What a change to ci.yml runs: the jobs whose own text differs, and those that need them. A change of the
job `changes`, of what stands above the jobs, or of this file runs everything.

An error is for the caller to turn into "run everything".
"""
import json, subprocess, sys

CI = ".github/workflows/ci.yml"
THIS = "tools/ci_jobs.py"


def under(path, places):
    """`places`: files, folders with a / at the end, and `*.x` for an extension within a folder."""
    for p in places:
        head, star, tail = p.partition("*")
        if path == p or (p.endswith("/") and path.startswith(p)) or (star and path.startswith(head) and path.endswith(tail)):
            return True
    return False


CI_TESTS = ["tools/test_ci_retry.py", "tools/test_ci_workflows.py", "tools/test_glide_update.py"]
# No job of ci.yml that can be skipped reads these, but for what READS names. `vectors`, which always runs,
# checks the changelog, the licenses and the scripts, and runs the tests of the workflows and of releases; ios.yml checks ios/.
NOBODY = ["*.md", "brand/", "site/", "ios/", ".github/ISSUE_TEMPLATE/", ".github/DISCUSSION_TEMPLATE/", ".github/codeql/",
          ".github/dependabot.yml", ".github/release.yml", ".github/CODEOWNERS", ".gitleaks.toml",
          "tools/changelog.py", "tools/third_party.py", "tools/licenses/", *CI_TESTS]
# Mac tools and packaging. The unit tests also read install.sh.
MAC_TOOLS = ["packaging/macos/", "packaging/mdm/", "packaging/homebrew/", "tools/compare.swift", "tools/display-mode.swift",
             "tools/disk_image.py", "tools/fill-mdm-profiles.sh", "tools/install-host.sh", "tools/mac-sign.sh",
             "tools/make-host-app.sh", "tools/notarize.sh", "tools/test-install.sh", "tools/test-login-item.sh",
             "tools/test-mac-sign.sh", "tools/test_mac_packaging.py"]
MAC = ["mac/", "install.sh", *MAC_TOOLS]
# windows/build.rs compiles the same wrapper for every Rust app target.
MLDSA = "mac/Sources/GlideCore/CGlideMLDSA/"
# On Linux only: the modules are `cfg(target_os = "linux")`.
LINUX = ["windows/src/linux/", "windows/src/host/linux/", "windows/src/host/uinput.rs", "windows/src/viewer/joysticks.rs",
         "packaging/linux/", "tools/test_gnome.py"]
LINUX_SCRIPTS = ["tools/build-linux-packages.sh", "tools/linux-repos.sh", "tools/check-linux-ffmpeg.sh", "tools/linux-ffmpeg-libs.sh",
                 "tools/test-linux-package.sh", "tools/test-install-linux.sh", "tools/test-linux-firewall.sh"]
# On Windows only: the modules are `cfg(windows)`. The job `rust` checks them for that target.
WINDOWS = ["windows/src/win/", "windows/src/host/win/", "windows/src/cloud/winhttp.rs", "windows/res/", "packaging/windows/",
           "install.ps1", "windows/tests/*.ps1", "windows/tests/*.py"]
# Inputs to the Windows release, update and package jobs. Rust tests also inspect the WiX sources.
WINDOWS_PACKAGING = ["packaging/windows/", "install.ps1", "windows/tests/install-address.ps1", "windows/tests/install-upgrade.ps1",
                     "windows/tests/offered_caps.py",
                     "windows/tests/planted-dlls.ps1", "windows/tests/release-files.ps1", "windows/tests/started-hidden.ps1",
                     "windows/tests/update.ps1", "windows/tests/update-user.ps1", "windows/tests/update_files.py", "windows/tests/usb-setup-msi.ps1"]
WINDOWS_NATIVE = ["windows/tests/run_ignored.py", "windows/tests/any_pc.py", "windows/tests/pc_to_pc.py", "windows/tests/repair-unelevated.ps1"]
# Secure screens are in no program but their own (`cfg(any(test, feature = "secure-screens"))`).
SECURE_TESTS = ["windows/src/bin/glide-secure.rs", "windows/examples/secure-probe.rs", "windows/tests/secure-services.ps1"]
SECURE = ["windows/src/secure/", *SECURE_TESTS]
SERVER = ["meet/"]  # the job `rust` tests it
NON_MAC = [*NOBODY, *LINUX, *SERVER, "windows/", "packaging/windows/", "install.ps1", "THIRD_PARTY_NOTICES.txt", "tools/probe_viewer.py"]

SKIPS = {
    # Mac host. It parses all of tools/*.sh with the Mac's old bash.
    "mac": [*NON_MAC, "mac/Tests/"],
    "mac_tests": [*NON_MAC, *MAC_TOOLS, *LINUX_SCRIPTS],
    # Viewer (cargo test + clippy): all of the Rust code, for Linux and Windows
    "rust": [*NOBODY, *MAC, *LINUX_SCRIPTS, "tools/test_gnome.py", "tools/probe_viewer.py", *WINDOWS_PACKAGING, *WINDOWS_NATIVE,
             "windows/tests/secure-services.ps1"],
    # Linux host. It lints src/secure too, with Arch's Rust, which is newer than that of `rust`.
    "linux": [*NOBODY, *MAC, *WINDOWS, *SECURE_TESTS, "windows/src/secure/win/", *SERVER],
    # Viewer (native Windows tests)
    "windows": [*NOBODY, *MAC, *LINUX, *LINUX_SCRIPTS, *SERVER, *SECURE_TESTS, *WINDOWS_PACKAGING, "tools/probe_viewer.py"],
    # The Windows programs as they are released: both builds, updates, planted libraries, MSI
    "exes": [*NOBODY, *MAC, *LINUX, *LINUX_SCRIPTS, *SERVER, *SECURE, *WINDOWS_NATIVE, "windows/tests/host_encoder.rs"],
}
# Read after all, by a test in the job named.
READS = {
    "mac": ["mac/Tests/CGlideMLDSA/bench.c"],
    "mac_tests": ["ios/Kit/Tests/GlideKitTests/GlideMLDSA65Tests.swift"],
    "rust": [MLDSA, "brand/tokens.json", "mac/Package.swift", "packaging/windows/wix/"],  # ui/theme.rs, secure/mod.rs, secure/rights.rs
    "linux": [MLDSA, "brand/app-icons/glide-app-icon-windows.svg",  # packaging/linux/arch/PKGBUILD
              "windows/src/host/win/encoder_state.rs", "windows/src/win/usb_setup.rs"],  # clippy: tests/host_encoder.rs, firewall.rs
    "windows": [MLDSA, "mac/Tests/GlideHostTests/Streams/", "packaging/windows/wix/"],  # host/win/sharp_tests.rs, secure/rights.rs
    "exes": [MLDSA, "mac/Tests/CGlideMLDSA/bench.c"],
}
RUNS = {
    "secure": [*SECURE, MLDSA, "windows/Cargo.toml", "windows/Cargo.lock", "windows/build.rs", "windows/rust-toolchain.toml",
               "windows/.cargo/", "windows/res/", "windows/assets/fonts/", "windows/src/lib.rs", "windows/src/annexb.rs",
               "windows/src/crypto.rs", "windows/src/handshake.rs", "windows/src/hid.rs", "windows/src/host/input.rs",
               "windows/src/noise.rs", "windows/src/mlkem.rs", "windows/src/util.rs"],
    # Secure screens on the older Windows too, the only machine with a mouse pointer
    "secure_both": [*SECURE, "windows/assets/fonts/"],
    "msix": ["packaging/windows/msix/", "packaging/windows/package.ps1", "packaging/windows/build-msix.ps1", "tools/make_icon.py",
             ".github/workflows/release.yml", "windows/src/packaged.rs", "windows/src/win/packaged.rs",
             "windows/tests/release-files.ps1", "windows/tests/offered_caps.py"],
}
JOBS = {
    "mac": ["mac"], "mac_tests": ["mac-tests"], "rust": ["rust"], "linux": ["linux", "linux-package"], "windows": ["windows"],
    "exes": ["cross", "windows-release", "cross-update", "update", "packages"],
    "secure": ["cross-secure", "secure"], "secure_both": ["cross-secure", "secure"], "msix": ["packages"],
}
GROUPS = [*SKIPS, *RUNS]


def needs(group, path):
    if path == CI:
        return False  # `rewritten` decides
    if group in RUNS:
        return under(path, RUNS[group])
    if path.startswith(".github/workflows/"):
        return group == "rust" and path.endswith("/release.yml")  # secure/mod.rs reads it
    return under(path, READS.get(group, [])) or not under(path, SKIPS[group])


def rewritten(old, new):
    """The groups whose jobs differ between two ci.yml, read as YAML so that anchors count where they are used."""
    import yaml
    a, b = (yaml.load(t, Loader=yaml.BaseLoader) for t in (old, new))
    a_jobs, b_jobs = a.pop("jobs"), b.pop("jobs")
    if a != b or a_jobs.get("changes") != b_jobs.get("changes"):
        return set(GROUPS)

    def differs(job):
        n = b_jobs.get(job, {}).get("needs", [])
        return a_jobs.get(job) != b_jobs.get(job) or any(differs(j) for j in ([n] if isinstance(n, str) else n))

    known = {"changes", "vectors", "ci-ok", *(j for jobs in JOBS.values() for j in jobs)}
    if set(a_jobs) != known or set(b_jobs) != known:
        return set(GROUPS)
    return {g for g in GROUPS if any(differs(j) for j in JOBS[g])}


def decide(paths, old_ci=None, new_ci=None):
    if not paths or THIS in paths:
        return dict.fromkeys(GROUPS, True)
    run = {g: any(needs(g, p) for p in paths) for g in GROUPS}
    if CI in paths:
        for g in rewritten(old_ci, new_ci):
            run[g] = True
    run["exes"] |= run["msix"]  # it packs what `cross` built
    run["secure"] |= run["secure_both"]
    return run


def git(*args):
    return subprocess.run(["git", *args], check=True, stdout=subprocess.PIPE).stdout.decode("utf-8", "surrogateescape")


def selftest():
    def runs(*paths):
        return " ".join(g for g, on in decide(list(paths)).items() if on)

    everything = " ".join(GROUPS)
    host = "mac mac_tests rust linux windows exes"
    for want, *paths in [
        (everything,),
        (everything, "README.md", THIS),
        (host, "docs/test-vectors.json"),
        (host, "a new folder/x"),
        (host, "tools/mock_host.py"),
        (host, "VERSION"),
        ("", "CHANGELOG.md", "docs/PROTOCOL.md", "changelog.d/x.md", "windows/README.md", ".github/workflows/codeql.yml"),
        ("", "ios/Kit/Package.swift", "site/index.html"),
        ("", ".github/workflows/ci-retry.yml", *CI_TESTS),
        (host, *CI_TESTS, "tools/mock_host.py"),
        (host, "tools/test_ci_new.py"),
        ("mac mac_tests", *CI_TESTS, "mac/Sources/glide-host/App.swift"),
        ("rust windows exes", *CI_TESTS, "windows/src/win/app.rs"),
        ("mac mac_tests", "mac/Sources/glide-host/App.swift", "changelog.d/x.md"),
        ("mac mac_tests", "install.sh"),
        ("mac mac_tests rust", "mac/Package.swift"),
        (host + " secure", MLDSA + "mldsa/src/sign.c"),
        ("mac_tests", "mac/Tests/GlideHostTests/StartAtLoginTests.swift"),
        ("mac_tests windows", "mac/Tests/GlideHostTests/Streams/clip.h265"),
        ("mac", "tools/mac-sign.sh", "tools/compare.swift", "packaging/macos/uninstall.sh"),
        ("mac", "tools/test_mac_packaging.py"),
        ("mac mac_tests rust linux", "mac/Sources/GlideCore/File.swift", "windows/src/linux/decode.rs"),
        ("rust", "brand/tokens.json"),
        ("rust exes msix", ".github/workflows/release.yml"),
        ("rust linux", "windows/src/host/linux/kde.rs", "packaging/linux/glide-host.service"),
        ("rust linux windows exes", "windows/src/linux.rs"),
        ("rust windows exes", "windows/src/win/app.rs"),
        ("rust linux windows exes", "windows/src/host/win/encoder_state.rs"),
        ("rust linux windows exes", "windows/src/win/usb_setup.rs"),
        ("rust windows exes msix", "windows/src/win/packaged.rs"),
        ("linux", "brand/app-icons/glide-app-icon-windows.svg"),
        ("mac linux", "tools/linux-repos.sh"),
        ("linux", "tools/test_gnome.py"),
        ("linux exes", "tools/probe_viewer.py"),  # test_gnome.py and windows/tests/offered_caps.py
        ("rust windows secure secure_both", "windows/src/secure/win/hands.rs"),
        ("rust linux windows secure secure_both", "windows/src/secure/broker.rs"),
        ("exes msix", "windows/tests/release-files.ps1"),
        ("exes msix", "packaging/windows/package.ps1"),
        ("exes msix", "packaging/windows/msix/priconfig.xml"),
        ("rust windows exes", "packaging/windows/wix/Glide.wxs"),
        ("secure secure_both", "windows/tests/secure-services.ps1"),
        ("rust linux windows exes secure", "windows/src/noise.rs"),
        ("rust linux windows exes secure", "windows/src/mlkem.rs"),
        ("rust linux windows exes secure", "windows/Cargo.lock"),
        ("rust linux windows exes", "windows/src/viewer/session.rs"),
        ("windows", "windows/tests/any_pc.py"),
        ("windows", "windows/tests/run_ignored.py"),
        ("exes", "windows/tests/update_files.py"),
        ("exes", "windows/tests/install-upgrade.ps1"),
        ("exes", "install.ps1"),
        ("rust", "meet/src/main.rs"),
    ]:
        got = runs(*paths)
        assert got == want, f"{paths}: {got!r}, not {want!r}"
    with open(CI, encoding="utf-8") as f:
        ci = f.read()
    import yaml
    workflow = yaml.load(ci, Loader=yaml.BaseLoader)
    jobs = workflow["jobs"]
    for event in ("push", "pull_request"):
        assert not {"paths", "paths-ignore"}.intersection(workflow["on"][event] or {}), "CI OK must always report"
    assert "if" not in jobs["changes"] and "if" not in jobs["vectors"]
    assert jobs["ci-ok"]["if"] == "always()"
    for test in CI_TESTS:
        used = [(name, s) for name, job in jobs.items() for s in job["steps"] if test in json.dumps(s)]
        assert [name for name, _ in used] == ["vectors"], f"only `vectors` may run {test}: a change to it runs nothing else"
        assert not {"if", "continue-on-error"}.intersection(used[0][1]), f"`vectors` must always run {test}"
    for job in ("mac", "mac-tests"):
        assert "!inputs.without_mac" in jobs[job]["if"]
    assert rewritten(ci, ci) == set(), "ci.yml has a job that JOBS doesn't know"
    assert set(jobs["ci-ok"]["needs"]) == set(jobs) - {"ci-ok"}, "CI OK doesn't wait for every job"
    assert rewritten(ci, ci.replace("CARGO_TERM_COLOR: always", "CARGO_TERM_COLOR: never")) == set(GROUPS)
    assert rewritten(ci, ci.replace("name: Changed areas", "name: Other")) == set(GROUPS)
    assert rewritten(ci.replace("\n  changes:\n", "\n  old_changes:\n"), ci) == set(GROUPS)
    assert rewritten(ci, ci.replace("\n  mac:\n", "\n  mac2:\n")) == set(GROUPS)
    # Even a previously missing job must force a full run. A union hides that change.
    without_summary = ci.split("\n  ci-ok:\n")[0]
    assert rewritten(without_summary, ci) == rewritten(ci, without_summary) == set(GROUPS)
    for name, want in [("Mac host (Swift", "mac"), ("Mac host (unit tests)", "mac_tests"), ("Mac host", "mac mac_tests"),
                       ("Windows exes", "exes msix"), ("Windows packages", "exes msix"), ("Secure screens (services", "secure secure_both")]:
        assert name in ci
        assert rewritten(ci, ci.replace(f"name: {name}", "name: X")) == set(want.split()), name
    for g in GROUPS:
        assert jobs["changes"]["outputs"].get(g) == f"${{{{ steps.areas.outputs.{g} }}}}", f"the job `changes` doesn't pass {g} on"
    for job, d in jobs.items():
        for g, of in JOBS.items():
            if job in of and g != "secure_both":
                assert f"needs.changes.outputs.{g} != 'false'" in json.dumps(d), f"{job} doesn't ask for {g}"
    print("ci_jobs.py: all good")


def main(args):
    if args == ["--selftest"]:
        return selftest()
    if len(args) == 2 and args[0] == "--in":
        paths = sys.stdin.read().split("\n")
        missing = sorted({p for p in paths if p and not needs(args[1], p)})
        if missing or not any(paths):
            sys.exit(f"tools/ci_jobs.py: a change to these wouldn't run `{args[1]}`: {' '.join(missing) or '(no paths at all)'}")
        return None
    if len(args) != 1 or args[0].startswith("-"):
        sys.exit(__doc__)
    base = args[0]
    # --no-renames: a moved file counts at both places. -z: no quoting.
    paths = [p for p in git("diff", "--name-only", "--no-renames", "-z", base, "HEAD").split("\0") if p]
    ci = (git("show", f"{base}:{CI}"), git("show", f"HEAD:{CI}")) if CI in paths else (None, None)
    for g, on in decide(paths, *ci).items():
        print(f"{g}={str(on).lower()}")


if __name__ == "__main__":
    main(sys.argv[1:])
