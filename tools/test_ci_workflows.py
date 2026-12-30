"""Exercise CI decisions offline using the workflow scripts and disposable Git history."""
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

import yaml


def jobs(name):
    path = Path(".github/workflows") / f"{name}.yml"
    return yaml.load(path.read_text(encoding="utf-8"), Loader=yaml.BaseLoader)["jobs"]


def step(job, name):
    return next(s["run"] for s in job["steps"] if s.get("name") == name)


# A lost simulator must not cancel its sibling or require the other job's files.
app = jobs("ios")["app"]
assert app["strategy"] == {"fail-fast": "false", "matrix": {"device": ["iPhone", "iPad"]}}
for name, device in [("iPhone", "iPhone"), ("iPhone (power & privacy)", "iPhone"),
                     ("iPad", "iPad"), ("Small iPhone, largest text", "iPad")]:
    item = next(s for s in app["steps"] if s.get("name") == name)
    assert f"matrix.device == '{device}'" in item["if"]
with tempfile.TemporaryDirectory() as tmp:
    logs = Path(tmp)
    common = ["folders: <- get 2", "MouseButton L down", "MouseButton R down", "Key usage=0x29 down",
              "Text 'g'", "Key usage=0x2B down", "Key usage=0x14 down"]
    for device, port in [("iPad", "7420"), ("iPhone", "7520")]:
        host = logs / f"host-{port}.log"
        events = common + (["sound as Opus negotiated"] if device == "iPhone" else
                           [f"Key usage={k} down" for k in ("0x11", "0x1A", "0x36")])
        if device == "iPhone":
            (logs / "app-iphone.log").write_text("sound: playing at 48000 Hz")
            (logs / "host-7524.log").write_text("PrivacySwitch 1 PrivacySwitch 0 Key usage=0x21 down PowerCommand 0 PowerCommand 4")
            (logs / "gestures-open.sent-4").touch()

        def verify(lines, ok):
            host.write_text("\n".join(lines))
            result = subprocess.run(["bash", "ios/check-walk.sh", device, tmp], capture_output=True)
            assert result.returncode == (0 if ok else 1), (device, lines, result)

        verify(events, True)
        verify(events[:-1], False)
        verify(events + [common[0]], False)
        verify(events + ["has a microphone"], False)
        if device == "iPhone":
            (logs / "gestures-open.sent-4").unlink()
            verify(events, False)
        host.unlink()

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
    upload, = [s["with"] for s in ci[producer]["steps"] if s.get("uses", "").startswith("actions/upload-artifact@")]
    download, = [s["with"] for s in ci[consumer]["steps"] if s.get("uses", "").startswith("actions/download-artifact@")]
    assert upload["name"] == download["name"] == artifact and "pattern" not in download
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
for job in (ci["packages"], release["windows"]):
    assert "-StrictIce" in step(job, "Build the MSI")
for job in (ci["packages"], release["windows-msix"]):
    assert any("build-msix.ps1" in s.get("run", "") and "-SideloadTest" in s["run"] for s in job["steps"])
package_steps = ci["packages"]["steps"]
check, = [s for s in package_steps if "release-files.ps1 -Msix" in s.get("run", "")]
upload, = [s for s in package_steps if s.get("with", {}).get("name") == "glide-msix-x64"]
assert f"steps.{check['id']}.outcome == 'success'" in upload["if"]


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

    check = step(scan["personal-paths"], "Check")
    for user in ("me", "you", "runner", "a.b-c"):
        (root / "README.md").write_text(f"/Users/me/demo /home/{user}/demo")
        run(check, ok=False)
    (root / "README.md").write_text("/Users/me/demo")
    run(check)

print("CI workflow fixtures: all good")
