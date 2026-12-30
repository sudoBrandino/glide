"""Exercise CI decisions offline using the workflow scripts and disposable Git history."""
import json
import os
import subprocess
import tempfile
from pathlib import Path

import yaml


def jobs(name):
    path = Path(".github/workflows") / f"{name}.yml"
    return yaml.load(path.read_text(encoding="utf-8"), Loader=yaml.BaseLoader)["jobs"]


def step(job, name):
    return next(s["run"] for s in job["steps"] if s.get("name") == name)


ci = jobs("ci")
scan = jobs("secrets")
summary = ci["ci-ok"]
assert "inputs.without_mac && 'CI without a Mac (not enough to merge)' || 'CI OK'" in summary["name"]
assert scan["gitleaks"]["steps"][0]["with"]["fetch-depth"] == "0"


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
    # No outputs means no explicit false: all eligible jobs run.
    assert not selection("push", BEFORE_SHA="0" * 40, GITHUB_SHA=merge)
    assert not selection("push", BEFORE_SHA=base, GITHUB_SHA=upper)
    assert not selection("pull_request", HEAD_SHA=lower, BASE_REF="main")
    assert not selection("workflow_dispatch") and not selection("schedule")
    (root / "tools/ci_jobs.py").write_text("raise SystemExit(1)")
    assert not selection("push", BEFORE_SHA=base, GITHUB_SHA=merge)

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
