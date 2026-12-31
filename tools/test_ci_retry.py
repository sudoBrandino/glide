"""Run the ci-retry.yml step offline with a stand-in for the GitHub CLI."""
import json
import os
import shutil
import subprocess
from pathlib import Path

import yaml


def workflow(name):
    return yaml.load(Path(f".github/workflows/{name}.yml").read_text(encoding="utf-8"), Loader=yaml.BaseLoader)


script = workflow("ci-retry")["jobs"]["retry"]["steps"][0]["run"]
shell = shutil.which("bash")
stub = r'''
# Native jq on Git Bash needs binary output to match the Linux runner's line endings.
if [[ "$OSTYPE" == msys* ]]; then jq() { command jq -b "$@"; }; fi
gh() {
  case "$*" in
    "api --paginate repos/example/glide/actions/runs/42/attempts/2/jobs?per_page=100")
      printf '%s\n' "$PAGES" ;;
    "api -X GET repos/example/glide/actions/workflows/7/runs -f branch=$BRANCH -f event=$EVENT -F per_page=1")
      printf '%s\n' "$NEWEST" ;;
    "run rerun 42 --failed --repo example/glide")
      echo RERUN
      return "$REFUSED" ;;
    *) echo "Unexpected gh command: $*" >&2; return 1 ;;
  esac
}
'''


def check(expected, *jobs, name="CI", conclusion="failure", newest=None, refused=False, missing=0):
    # One job per page, so overlooking a later page can hide a real failure.
    pages = [dict(total_count=len(jobs) + missing, jobs=[job]) for job in jobs]
    run = dict(id=42, run_attempt=2, status="completed", conclusion=conclusion)
    run.update(newest or {})
    env = dict(REPO="example/glide", RUN_ID="42", ATTEMPT="2", WORKFLOW_ID="7", WORKFLOW=name,
               CONCLUSION=conclusion, EVENT="workflow_dispatch" if name == ios else "pull_request",
               BRANCH="feature/$(false)&test",
               PAGES="\n".join(map(json.dumps, pages)), NEWEST=json.dumps(dict(workflow_runs=[run])),
               REFUSED=str(int(refused)))
    result = subprocess.run([shell, "-c", stub + script], env={**os.environ, **env}, capture_output=True, text=True)
    details = (env, result.returncode, result.stdout, result.stderr)
    assert (result.returncode != 0) == (refused or missing > 0), details
    assert result.stdout.splitlines().count("RERUN") == int(expected), details


queued = dict(conclusion="cancelled", runner_id=None, runner_name=None, steps=[])
failed = dict(status="completed", conclusion="failure")
report_step = workflow("ci")["jobs"]["ci-ok"]["steps"][0]["name"]
report = dict(name="CI OK", conclusion="failure", steps=[dict(failed, name=report_step)])
running = dict(status="in_progress", completed_at=None, conclusion=None)
lost = dict(runner_name="Mac", labels=["macos-26-intel"], conclusion="failure", steps=[running])

# A lost iPhone runner can be retried without repeating a successful iPad walk.
ios = workflow("ios")["name"]
assert ios in workflow("ci-retry")["on"]["workflow_run"]["workflows"]
check(True, lost, dict(conclusion="success"), name=ios)
check(False, lost, dict(failed, steps=[failed]), name=ios)
check(False, lost, name=ios, newest=dict(id=43))

# The iPhone runner in run 52911589267 disappeared during the walk. GitHub
# left later steps pending, including the artifact upload and cleanup.
pending = dict(status="pending", started_at=None, completed_at=None, conclusion=None)
iphone = dict(lost, labels=["xcode-27"], steps=[dict(status="completed", conclusion="success"),
                                              running, pending, pending])
check(True, iphone, dict(conclusion="success"), name=ios)
check(False, dict(iphone, steps=[pending]), name=ios)
check(False, dict(iphone, steps=[failed, running, pending]), name=ios)
check(False, dict(iphone, steps=[running, dict(pending, started_at="2026-01-01T00:00:00Z")]), name=ios)
check(False, dict(iphone, steps=[running, dict(pending, conclusion="failure")]), name=ios)

check(True, dict(lost, labels=["xcode-27"]), report)
check(True, queued, report)
check(True, queued, lost, report)
check(True, queued, dict(report, name="CI without a Mac (not enough to merge)"))
check(True, dict(queued, name="CI OK"))
check(True, lost, dict(conclusion="skipped"), dict(conclusion="success"), dict(conclusion="neutral"))
check(False, report)
for job in ("changes", "vectors"):
    for conclusion in ("skipped", "neutral"):
        check(False, queued, report, dict(name=workflow("ci")["jobs"][job]["name"], conclusion=conclusion))
check(False, queued, report, dict(name="Real failure", conclusion="failure", steps=[failed]))
check(False, queued, report, name="CodeQL")
check(False, queued, dict(report, steps=[dict(failed, name="Set up job")]))
check(False, queued, dict(lost, steps=[failed]))
check(False, dict(lost, steps=[failed, running]))
check(False, dict(lost, conclusion="timed_out"))
check(False, dict(lost, steps=[dict(running, completed_at="2026-01-01T01:00:00Z")]))
check(False, dict(lost, steps=[dict(status="queued")]))
check(False, dict(lost, labels=["windows-latest"]))
check(False, queued, dict(lost, steps=None))
check(False, dict(queued, runner_id=1))
check(False, queued, conclusion="cancelled")
check(False, queued, newest=dict(id=43))
check(False, queued, newest=dict(run_attempt=3))
check(False, queued, newest=dict(status="in_progress"))
check(False, queued, newest=dict(conclusion="success"))
check(False, queued, missing=1)
check(True, queued, refused=True)

# Check the cutoff against the actual timeout of every watched Mac job.
for file, job in [("ci", "mac"), ("ci", "mac-tests"), ("codeql", "analyze-swift"), ("release", "mac-dry-run")]:
    source = workflow(file)
    minutes = int(source["jobs"][job]["timeout-minutes"])
    for elapsed in (minutes - 1, minutes):
        end = f"2026-01-01T{elapsed // 60:02}:{elapsed % 60:02}:00Z"
        cancelled = dict(lost, conclusion="cancelled", started_at="2026-01-01T00:00:00Z", completed_at=end)
        check(elapsed == minutes, cancelled, name=source["name"], conclusion="cancelled")
    check(False, dict(cancelled, steps=[dict(status="completed", conclusion="cancelled")]),
          name=source["name"], conclusion="cancelled")

print("ci-retry.yml: all good")
