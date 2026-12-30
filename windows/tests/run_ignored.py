"""Keep the library test executable from cargo test and run its ignored tests in CI."""
import json
import os
import shutil
import subprocess
import sys


def record_executable():
    tests = []
    for line in sys.stdin.buffer:
        msg = json.loads(line)
        if msg["reason"] == "build-finished":
            if not msg["success"]:
                sys.exit("Cargo build failed")
            break
        if msg["reason"] == "compiler-artifact" and msg["target"]["kind"] == ["lib"] and msg["executable"]:
            tests.append(msg["executable"])
    else:
        sys.exit("Missing Cargo build result")
    # The test programs write ordinary output after Cargo's JSON messages.
    shutil.copyfileobj(sys.stdin.buffer, sys.stdout.buffer)
    if len(tests) != 1:
        sys.exit(f"Expected one library test executable, got {tests}")
    with open(os.environ["GITHUB_ENV"], "a", encoding="utf-8") as env:
        print("GLIDE_TEST_EXE=" + tests[0], file=env)


def run_ignored(args):
    # A filter that matches nothing succeeds. List with the same filters, including --skip.
    cmd = [os.environ["GLIDE_TEST_EXE"], "--ignored", *args]
    listing = subprocess.check_output([*cmd, "--list"], text=True)
    if not any(line.endswith(": test") for line in listing.splitlines()):
        sys.exit(f"No ignored tests matched {args}")
    sys.exit(subprocess.call(cmd))


if __name__ == "__main__":
    if sys.argv[1:] == ["--record"]:
        record_executable()
    else:
        run_ignored(sys.argv[1:])
