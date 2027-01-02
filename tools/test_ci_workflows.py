"""Exercise CI decisions offline using the workflow scripts and disposable Git history."""
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

import yaml


def jobs(name):
    path = Path(".github/workflows") / f"{name}.yml"
    return yaml.load(path.read_text(encoding="utf-8"), Loader=yaml.BaseLoader)["jobs"]


def step(job, name):
    return next(s["run"] for s in job["steps"] if s.get("name") == name)


# Keep simulator fixtures under ios/ so edits to them do not trigger desktop packaging.
subprocess.run([sys.executable, "ios/test_walk.py"], check=True)
app = jobs("ios")["app"]

ci = jobs("ci")
scan = jobs("secrets")
summary = ci["ci-ok"]
assert "inputs.without_mac && 'CI without a Mac (not enough to merge)' || 'CI OK'" in summary["name"]
assert scan["gitleaks"]["steps"][0]["with"]["fetch-depth"] == "0"

# A background check is mandatory too. Each job must wait for its own steps.
for name, job in ci.items():
    pending = set()
    for s in job["steps"]:
        if "background" in s:
            assert s["id"] not in pending and s["background"] == "true"
            pending.add(s["id"])
        if "wait" in s:
            pending.remove(s["wait"])
    assert not pending, (name, pending)

# The public packages and the updater rehearsal use separate builds of the same three programs.
for producer, consumer, artifact in [("cross", "packages", "glide-windows-x64"), ("cross-update", "update", "update-test")]:
    uploads = [s["with"] for s in ci[producer]["steps"] if s.get("uses", "").startswith("actions/upload-artifact@")]
    downloads = [s["with"] for s in ci[consumer]["steps"] if s.get("uses", "").startswith("actions/download-artifact@")]
    expected = [artifact] if producer == "cross" else ["mingw-library-tests", "mingw-mldsa", artifact]
    assert sorted(s["name"] for s in uploads) == sorted(s["name"] for s in downloads) == expected
    assert all("pattern" not in s for s in downloads)
    assert len({s["path"] for s in downloads}) == len(downloads)
    upload, = [s for s in uploads if s["name"] == artifact]
    assert sorted(Path(p).name for p in upload["path"].splitlines()) == ["Glide.exe", "glide-client.exe", "glide-host.exe"]

release = jobs("release")
# Retries and dry runs must use the same release compiler as the first attempt.
for job in (ci["mac"], ci["mac-tests"], app, release["mac"], release["mac-dry-run"]):
    assert job["runs-on"] == "xcode-27"
    steps = "\n".join(s.get("run", "") for s in job["steps"])
    path = "/Applications/Xcode_27.3.app/Contents/Developer"
    assert job.get("env", {}).get("DEVELOPER_DIR") == path or f"DEVELOPER_DIR={path}" in steps
    assert "tools/check-xcode.sh" in steps

# Only Swift analysis needs the older tracer-compatible toolchain.
scan_swift = jobs("codeql")["analyze-swift"]
assert scan_swift["runs-on"] == "macos-26"
assert scan_swift["env"]["DEVELOPER_DIR"] == "/Applications/Xcode_26.6.app/Contents/Developer"
build = step(scan_swift, "Build Swift targets")
assert "swift build" in build and "xcodebuild -project ios/Glide.xcodeproj" in build
assert "check-xcode.sh" not in build

for platform in ("mac", "windows"):
    signed, dry = release[platform], release[f"{platform}-dry-run"]
    assert signed["environment"] == "release" and "environment" not in dry
    assert signed["if"] == "github.event_name == 'push' && startsWith(github.ref, 'refs/tags/v')"
    assert {"check", "rust-test", "windows-build"} <= set(signed["needs"])
    assert "rust-test" in dry["needs"] and dry["steps"] == signed["steps"]
for job in ("publish", "publish-dry-run", "windows-msix", "update-list"):
    assert "rust-test" in release[job]["needs"]

# The check of a draft before it is published. Only one job sees the draft, and it starts nothing out of it. The jobs
# that start the finished programs have no rights, no secret, no checkout and nothing of the caller's.
check_file = yaml.load(Path(".github/workflows/update-check.yml").read_text(encoding="utf-8"), Loader=yaml.BaseLoader)
assert check_file["permissions"] == {} and set(check_file["on"]) == {"workflow_dispatch"} and set(check_file["jobs"]) == {"draft", "programs"}
assert check_file["run-name"] == "Update check ${{ github.ref_name }} ${{ inputs.files }}"  # `publish` looks for exactly this
draft, programs = check_file["jobs"]["draft"], check_file["jobs"]["programs"]
assert draft["permissions"] == {"contents": "write", "attestations": "read"} and programs["permissions"] == {} and "if" not in draft and "if" not in programs
assert not {"environment", "env", "continue-on-error"} & (set(draft) | set(programs)) and programs["needs"] == "draft"
assert "secrets." not in json.dumps(check_file) and "github.token" not in json.dumps(programs) and "checkout" not in json.dumps(programs)
assert [s["run"] for s in draft["steps"] if "run" in s] == ['python3 -I tools/glide_update.py hand-over "$TAG" --commit "$GITHUB_SHA" --sum "$FILES" --dir "$RUNNER_TEMP/check"']
assert [s["run"] for s in programs["steps"] if "run" in s] == ["${{ matrix.python }} -I check/glide_update.py programs --dir check"]
assert {m["os"].split("-")[0] for m in programs["strategy"]["matrix"]["include"]} == {"ubuntu", "macos", "windows"}
assert not any("continue-on-error" in s or "if" in s for s in draft["steps"] + programs["steps"])
for name in ("update-check", "update-list"):  # nothing but GitHub's own actions, each at a fixed commit
    for job in jobs(name).values():
        assert all(re.fullmatch("actions/[a-z-]+@[0-9a-f]{40}", s["uses"]) for s in job["steps"] if "uses" in s)
        assert all(s["with"]["persist-credentials"] == "false" for s in job["steps"] if "actions/checkout@" in s.get("uses", ""))

for job in (ci["packages"], release["windows"]):
    assert "-StrictIce" in step(job, "Build the MSI")
for job in (ci["packages"], release["windows-msix"]):
    assert any("build-msix.ps1" in s.get("run", "") and "-SideloadTest" in s["run"] for s in job["steps"])
package_steps = ci["packages"]["steps"]
check, = [s for s in package_steps if "release-files.ps1 -Msix" in s.get("run", "")]
upload, = [s for s in package_steps if s.get("with", {}).get("name") == "glide-msix-x64"]
assert f"steps.{check['id']}.outcome == 'success'" in upload["if"]


# Exercise the real release commands with tiny stand-ins. A build produces only the requested
# binaries, each carrying the exact Cargo flags, so a stale or swapped program is visible.
build = release["windows-build"]
pack = release["windows"]
ordinary = {"Glide.exe", "glide-client.exe", "glide-host.exe"}
service = ordinary | {"glide-secure.exe"}
with tempfile.TemporaryDirectory() as directory:
    root = Path(directory)
    (root / "tools").mkdir()
    (root / "windows").mkdir()
    for file in ("tools/release.sh", "tools/version.sh", "tools/build-env.sh", "tools/mac-sign.sh",
                 "VERSION", "LICENSE", "THIRD_PARTY_NOTICES.txt"):
        shutil.copy(file, root / file)
    (root / "cargo").write_text("""#!/bin/bash
set -eu
args="$*"
while (( $# )); do
  case "$1" in
    --target-dir) dir="$2" ;;
    --target) target="$2" ;;
    --bin) mkdir -p "$dir/$target/release"; echo "$args" > "$dir/$target/release/$2.exe" ;;
  esac
  shift
done
""")
    objdump = root / "x86_64-w64-mingw32-objdump"
    objdump.write_text("#!/bin/bash\necho 'DLL Name: KERNEL32.dll'\n")
    for tool in (objdump, root / "cargo"):
        tool.chmod(0o755)
    cross, = [s for s in build["steps"] if "viewer-build" in s.get("run", "")]
    env = {**os.environ, **cross["env"], "GLIDE_RELEASE_OUT": str(root / "out"), "GLIDE_BUILD_COMMIT": "fixture",
           "GLIDE_BUILD_ENV": os.devnull, "PATH": directory + os.pathsep + os.environ["PATH"]}
    subprocess.run(["bash", "-e", "-c", cross["run"] + "\n" + step(pack, "Zip")], cwd=root, env=env, check=True)
    uploads = {s["with"]["name"]: s for s in build["steps"] if "id" in s and "path" in s.get("with", {})}
    for artifact, names in [("windows-exes", ordinary), ("windows-msi-exes", service)]:
        files = list(root.glob(uploads[artifact]["with"]["path"]))
        assert {f.name for f in files} == names
        for file in files:
            flags = file.read_text().split()
            assert {"--locked", "--release", "--no-default-features"} <= set(flags)
            assert "--all-features" not in flags and "test-hooks" not in flags
            assert ("secure-screens" in flags) == (names == service)
            target = root / "windows/target"
            assert Path(flags[flags.index("--target-dir") + 1]) == (target / "msi" if names == service else target)
    archive, = (root / "out").glob("*-windows-x64.zip")
    with zipfile.ZipFile(archive) as z:
        assert {f for f in z.namelist() if f.endswith(".exe")} == ordinary
        for name in ordinary:
            assert z.read(name) == (root / "out/windows" / name).read_bytes()
    # A previous build's service must never reach the ZIP signer.
    (root / "out/windows/glide-secure.exe").touch()
    assert subprocess.run(["bash", "-e", "-c", cross["run"]], cwd=root, env=env, capture_output=True).returncode


# A partial SignPath migration must stop both signers before the Mac can notarize.
for job in (release["mac"], pack):
    assert step(job, "Signing preflight") == "tools/signing-preflight.sh"
    assert "SIGNPATH_MSI_EXES_ARTIFACT_CONFIGURATION_SLUG" in job["env"]["HAS_SIGNPATH_MSI_EXES"]
for migrated in ("false", "true"):
    env = dict(PATH=os.environ["PATH"], GITHUB_EVENT_NAME="push", GITHUB_REF="refs/tags/v1.1.1",
               HAS_DEVELOPER_ID="true", HAS_INSTALLER_ID="true", HAS_NOTARY_KEY="true",
               HAS_SIGNPATH_SIGNING="true", HAS_SIGNPATH_MSI_EXES=migrated, HAS_AZURE_SIGNING="true")
    result = subprocess.run(["tools/signing-preflight.sh"], env=env, capture_output=True, text=True)
    if migrated == "true":
        assert result.returncode == 0 and "windows=production" in result.stdout
    else:
        assert result.returncode != 0 and "SIGNPATH_MSI_EXES_ARTIFACT_CONFIGURATION_SLUG" in result.stdout


# The old repository-wide opt-out must not apply to a privileged MSI.
sha = "a" * 40
approved = dict(PATH=os.environ["PATH"], GITHUB_EVENT_NAME="push", GITHUB_REF="refs/tags/v1.1.1",
                GITHUB_SHA=sha, GLIDE_UNSIGNED_WINDOWS_FOR="v1.1.1@" + sha,
                HAS_DEVELOPER_ID="true", HAS_INSTALLER_ID="true", HAS_NOTARY_KEY="true")
for override, legacy, allowed in [("", "", False), ("", "windows", False),
                                  ("v1.1.0@" + sha, "", False), ("v1.1.1@" + "b" * 40, "", False),
                                  ("v1.1.1@" + sha, "", True)]:
    env = dict(approved, GLIDE_UNSIGNED_WINDOWS_FOR=override, GLIDE_ALLOW_UNSIGNED=legacy)
    result = subprocess.run(["tools/signing-preflight.sh"], env=env, capture_output=True, text=True)
    assert (result.returncode == 0) == allowed, result.stdout
    if allowed:
        assert "mac=production" in result.stdout and "windows=override" in result.stdout
        assert "UNSIGNED RELEASE" in result.stdout


# Even a valid Windows exception cannot authorize an incomplete Mac release.
for missing in ("HAS_DEVELOPER_ID", "HAS_INSTALLER_ID", "HAS_NOTARY_KEY", "GLIDE_ALLOW_UNSIGNED"):
    flags = dict(approved, HAS_SELF_SIGN="true")
    flags[missing] = "mac" if missing == "GLIDE_ALLOW_UNSIGNED" else "false"
    assert subprocess.run(["tools/signing-preflight.sh"], env=flags, capture_output=True).returncode != 0
mac_guard = step(release["publish"], "Require production Mac signing and notarization")
signed_mac = dict(GLIDE_MAC_SIGNATURE="developer-id", GLIDE_MAC_NOTARIZED="1", GLIDE_MAC_PKGS_NOTARIZED="1")
for missing in (None, *signed_mac):
    evidence = signed_mac.copy()
    if missing:
        del evidence[missing]
    result = subprocess.run(["bash", "-ec", mac_guard], env=evidence, capture_output=True)
    assert (result.returncode == 0) == (missing is None)


def downloads(job):
    return {s["with"]["name"]: s["with"]["path"] for s in job["steps"]
            if s.get("uses", "").startswith("actions/download-artifact@")}


assert downloads(release["windows-msix"]) == {"windows-exes": "out/windows"}
assert downloads(pack) == {"windows-exes": "out/windows", "windows-msi-exes": "out/windows-msi"}
assert "-SecureScreens -StrictIce -ExeDir out/windows-msi" in step(pack, "Build the MSI")
signpath = [s["with"] for s in pack["steps"] if s.get("uses", "").startswith("SignPath/")]
assert len(signpath) == 3
for request, (artifact, path) in zip(signpath, downloads(pack).items()):
    key = uploads[artifact]["id"] + "-artifact-id"
    assert request["github-artifact-id"] == "${{ needs.windows-build.outputs." + key + " }}"
    assert request["output-artifact-directory"] == path
assert len({s["artifact-configuration-slug"] for s in signpath}) == 3
assert signpath[1]["artifact-configuration-slug"] == "${{ vars.SIGNPATH_MSI_EXES_ARTIFACT_CONFIGURATION_SLUG }}"
assert signpath[2]["github-artifact-id"] == "${{ steps.msi-unsigned.outputs.artifact-id }}"
azure, = [s["with"]["files"] for s in pack["steps"] if "files" in s.get("with", {})]
assert {p.split("\\out\\")[-1] for p in azure.splitlines()} == (
    {"windows\\" + name for name in ordinary} | {"windows-msi\\" + name for name in service})
assert release["windows-files"]["steps"] == release["windows-files-dry-run"]["steps"]
for suffix in ("", "-dry-run"):
    verify = release["windows-files" + suffix]
    assert verify["needs"] == "windows" + suffix
    assert verify["env"]["WINDOWS_SIGNING_MODE"] == "${{ needs.windows" + suffix + ".outputs.signing-mode }}"
    assert "windows-files" + suffix in release["publish" + suffix]["needs"]
    assert verify["env"]["EXPECTED_PAYLOAD"] == "${{ needs.windows" + suffix + ".outputs.payload }}"
    assert verify["env"]["EXPECTED_MSI_HASH"] == "${{ needs.windows" + suffix + ".outputs.msi-hash }}"
    assert "release-files.ps1 -Exe $exes.FullName -Msi $msi -SecureScreens -ExpectedPayload $env:EXPECTED_PAYLOAD" in verify["steps"][-1]["run"]


def run(script, ok=True, **env):
    result = subprocess.run(["bash", "-eo", "pipefail", "-c", script], cwd=root,
                            env={**environment, **env}, capture_output=True, text=True)
    assert (result.returncode == 0) == ok, (script, result.stdout, result.stderr)
    return result.stdout


def git(*args):
    return subprocess.check_output(["git", *args], cwd=root, env=environment, text=True).strip()


def commit(path, *parents, remove=False):
    if remove:
        git("rm", "-q", path)
    else:
        file = root / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text("fixture " + path, encoding="utf-8")
        git("add", "-f", path)
    args = [arg for parent in parents for arg in ("-p", parent)]
    sha = git("commit-tree", git("write-tree"), "-m", "fixture", *args)
    git("update-ref", "HEAD", sha)
    return sha


def selection(event, **env):
    output = root / "output"
    output.write_text("")
    scripts = {s["id"]: s["run"] for s in ci["changes"]["steps"] if "id" in s}
    if event == "pull_request":
        run(scripts["pr-base"], GITHUB_OUTPUT=str(output), **env)
        env["PR_BASE"] = output.read_text().strip().removeprefix("base=")
        output.write_text("")
    run(scripts["areas"], EVENT=event, GITHUB_OUTPUT=str(output), **env)
    return dict(line.split("=") for line in output.read_text().splitlines())


def languages(event, **env):
    output = root / "languages"
    output.write_text("")
    run(step(jobs("codeql")["changes"], "Check which languages changed"), EVENT=event, GITHUB_OUTPUT=str(output), **env)
    selected = dict(line.split("=") for line in output.read_text().splitlines())
    return set(json.loads(selected["others"])) | ({"swift"} if selected["swift"] == "true" else set())


with tempfile.TemporaryDirectory() as directory:
    root = Path(directory)
    environment = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    environment.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
                       GIT_AUTHOR_NAME="Fixture", GIT_AUTHOR_EMAIL="test@example.invalid",
                       GIT_COMMITTER_NAME="Fixture", GIT_COMMITTER_EMAIL="test@example.invalid")
    git("init", "-q")
    (root / "tools").mkdir()
    for tool in ("ci_jobs.py", "check-local-state.sh"):
        (root / "tools" / tool).write_text((Path("tools") / tool).read_text(encoding="utf-8"), encoding="utf-8")

    results = {job: {"result": "success"} for job in summary["needs"]}
    report = summary["steps"][0]["run"]
    run(report, NEEDS=json.dumps(results))
    for job in ("changes", "vectors", "mac"):
        for result in ("skipped", "failure", "cancelled"):
            run(report, ok=job == "mac" and result == "skipped",
                NEEDS=json.dumps({**results, job: {"result": result}}))
    run(report, ok=False, NEEDS="{}")

    base = commit("README.md")
    git("update-ref", "refs/remotes/origin/main", base)
    lower = commit("windows/src/secure/broker.rs", base)
    upper = commit("mac/Tests/Case.swift", lower)
    merge = commit("notes.md", lower, upper)
    changes = selection("pull_request", HEAD_SHA=upper, BASE_REF="main")
    assert {k for k, v in changes.items() if v == "true"} == {"mac_tests"}
    stack = selection("pull_request", HEAD_SHA=upper, BASE_REF="topic")
    assert stack["secure"] == stack["secure_both"] == stack["mac_tests"] == "true"
    assert selection("push", BEFORE_SHA=base, GITHUB_SHA=merge) == stack
    unrelated = git("commit-tree", git("write-tree"), "-m", "unrelated")
    assert not selection("push", BEFORE_SHA=unrelated, GITHUB_SHA=merge)
    # No outputs means no explicit false: all eligible jobs run.
    assert not selection("push", BEFORE_SHA="0" * 40, GITHUB_SHA=merge)
    assert not selection("push", BEFORE_SHA=base, GITHUB_SHA=upper)
    assert not selection("pull_request", HEAD_SHA=lower, BASE_REF="main")
    assert not selection("workflow_dispatch") and not selection("schedule")
    (root / "tools/ci_jobs.py").write_text("raise SystemExit(1)")
    assert not selection("push", BEFORE_SHA=base, GITHUB_SHA=merge)

    all_languages = {"actions", "python", "rust", "swift"}
    assert languages("pull_request", HEAD_SHA=upper) == {"actions", "python"}
    assert languages("pull_request", HEAD_SHA=lower) == all_languages
    assert languages("push", BEFORE_SHA=base, GITHUB_SHA=merge) == all_languages
    assert languages("push", BEFORE_SHA=upper, GITHUB_SHA=merge) == all_languages - {"swift"}
    assert languages("push", BEFORE_SHA=upper, GITHUB_SHA=base) == all_languages
    assert languages("push", BEFORE_SHA=unrelated, GITHUB_SHA=merge) == all_languages

    # Feed Cargo's output to the recorder without building or executing a test binary.
    recorder = Path("windows/tests/run_ignored.py").resolve()
    artifact = dict(reason="compiler-artifact", target={"kind": ["lib"]}, executable="path with spaces/test.exe")
    done = dict(reason="build-finished", success=True)
    for messages, ok in [([artifact, done], True), ([artifact], False), ([done], False),
                         ([artifact, artifact, done], False), ([artifact, dict(done, success=False)], False)]:
        env_file = root / "cargo-env"
        env_file.write_text("")
        stream = "".join(json.dumps(m) + "\n" for m in messages) + ("test output\n" if ok else "")
        result = subprocess.run([sys.executable, recorder, "--record"], input=stream, cwd=root,
                                env=dict(environment, GITHUB_ENV=str(env_file)), capture_output=True, text=True)
        assert (result.returncode == 0) == ok, result
        assert env_file.read_text() == ("GLIDE_TEST_EXE=path with spaces/test.exe\n" if ok else "")
        if ok:
            assert result.stdout == "test output\n"

    # A removed file on a side branch and a file introduced by the merge itself.
    added = commit(".env", merge)
    deleted = commit(".env", added, remove=True)
    other = commit("other.md", merge)
    joined = commit("merge-only", other, deleted)
    tip = commit("merge-only", joined, remove=True)
    # Stand in for the pinned scanner. Inspect the added lines its git log sees.
    stub = root / "gitleaks"
    stub.write_text("""#!/bin/bash
for arg; do
  case "$arg" in
    --log-opts=*) read -ra opts <<< "${arg#*=}"; exec git log -p "${opts[@]}" -- ;;
  esac
done
exit 1
""")
    stub.chmod(0o755)
    for span in (f"{merge}..{tip}", "HEAD"):
        patch = run(step(scan["gitleaks"], "Scan"), RUNNER_TEMP=directory, SCAN_RANGE=span)
        assert "+fixture .env" in patch and "+fixture merge-only" in patch
        run('bash tools/check-local-state.sh "$SCAN_RANGE"', ok=False, SCAN_RANGE=span)
    run('bash tools/check-local-state.sh HEAD^..HEAD')

    # A draft that is built again loses the lists that were signed for its old files, before anything else changes.
    gh = root / "gh"
    gh.write_text("""#!/bin/bash
echo "$*" >> gh.log
case "$*" in
  *"--json isDraft"*) echo "$DRAFT"; [ -n "$DRAFT" ] ;;
  *"--json assets"*) [ -z "$BROKEN" ] && jq -r "${@: -1}" assets.json ;;
esac
""")
    gh.chmod(0o755)
    (root / "out").mkdir()
    (root / "out/SHA256SUMS").write_text("")
    names = ["Glide-1.2.0-windows-x64.zip", "glide-update.txt", "glide-update-2.txt", "glide-update-13.txt", "glide-update.txt.sig", "my-glide-update.txt", "SHA256SUMS"]
    (root / "assets.json").write_text(json.dumps({"assets": [{"name": n} for n in names]}))
    for state, broken, ok in (("true", "", True), ("true", "1", False), ("false", "", False), ("", "", True)):
        (root / "gh.log").write_text("")
        run(step(release["publish"], "Create or update the draft release"), ok=ok, DRAFT=state, BROKEN=broken, TAG="v1.2.0", VERSION="1.2.0",
            PATH=f"{root}{os.pathsep}{os.environ['PATH']}", GITHUB_STEP_SUMMARY=str(root / "summary"))
        log = [line.split() for line in (root / "gh.log").read_text().splitlines()]
        gone = [line[3] for line in log if line[1] == "delete-asset"]
        assert gone == (names[1:4] if state == "true" and ok else []), (state, gone)
        assert [line[1] for line in log if line[1] not in ("view", "delete-asset")] == (["edit", "upload"] if state else ["create"]) * ok, log

    # On GitHub the two private keys go to the tool through a pipe, and into no program's environment or arguments.
    (root / "python3").write_text("""#!/bin/bash
{ echo "$*"; cat; env; } > python.log
""")
    (root / "python3").chmod(0o755)
    sign = step(jobs("update-list")["sign"], "Sign it and upload it to the release")
    for first, second in (("", ""), ("the first one", ""), ("", "the second one"), ("the first one", "the second one")):
        complete = bool(first and second)
        run(sign, ok=complete, KEY=first, KEY_MLDSA65=second, TAG="v1.2.0", GITHUB_SHA="0" * 40, RUNNER_TEMP="temp", PATH=f"{root}{os.pathsep}{os.environ['PATH']}")
        assert (root / "python.log").exists() == complete
    said = (root / "python.log").read_text().splitlines()
    assert said[:3] == [f"-I tools/glide_update.py release v1.2.0 --commit {'0' * 40} --key - --folder temp/lists", "the first one", "the second one"]
    assert not any("the first one" in line or "the second one" in line for line in said[3:])
    for name in ("gh", "gh.log", "python3", "python.log", "assets.json"):
        (root / name).unlink()

    check = step(scan["personal-paths"], "Check")
    for user in ("me", "you", "runner", "a.b-c"):
        (root / "README.md").write_text(f"/Users/me/demo /home/{user}/demo")
        run(check, ok=False)
    (root / "README.md").write_text("/Users/me/demo")
    run(check)

print("CI workflow fixtures: all good")
