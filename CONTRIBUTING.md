# Contributing to Glide

Thanks for your interest in Glide. Bug reports, fixes and well-scoped features are welcome.

Glide is maintained by one person in their spare time, so reviews can take a while. For anything
larger than a small fix, open an issue or a discussion first, so nobody builds something that
doesn't fit the [roadmap](docs/ROADMAP.md).

By taking part you agree to follow the [code of conduct](CODE_OF_CONDUCT.md). Report security
problems privately, as described in [SECURITY.md](SECURITY.md), not in a public issue.

## Layout

| Path | What |
|---|---|
| `mac/` | Glide for the Mac (host and viewer in one process): a Swift package with `GlideCore` (protocol, crypto, logic), `glide-host` (the app's executable; viewer code in `Viewer/`), `glide-probe` and `glide-selftest` |
| `windows/` | Glide for Windows and Linux (host and viewer): a Rust crate. Everything outside `src/win/` and `src/linux/` is platform-independent and unit-tested |
| `docs/PROTOCOL.md` | The wire protocol. It is **normative**: the code follows the document |
| `docs/*.json` | Test vectors that both implementations are checked against |
| `tools/` | The Python reference implementation and vector generator, a mock host, and packaging scripts |

## Setup

- **Mac app:** macOS 15 or later, with Swift 6 from Xcode or the Command Line Tools.
- **Windows and Linux app:** Rust. With rustup, `windows/rust-toolchain.toml` picks the version CI uses and its
  Windows target; without it, use the current stable. To cross-compile from macOS or Linux you also need MinGW-w64
  (`brew install mingw-w64`, or `apt install gcc-mingw-w64-x86-64`) and the Rust target
  `x86_64-pc-windows-gnu`.
- **Vector checks:** Python 3 with the pinned dependencies:
  `pip install --require-hashes -r tools/requirements.txt`.

You can work on the Windows and Linux app without a Mac: `tools/mock_host.py` plays the host's side of the
protocol (see [`windows/README.md`](windows/README.md)).

## Checks to run before a pull request

On pull requests and pushes to `main`, CI always runs the vector checks and reports `CI OK`.
It selects platform jobs with [`tools/ci_jobs.py`](tools/ci_jobs.py) using all the files changed
in the pull request or push. Weekly runs and runs without a reliable comparison cover every platform.
Locally, run the checks that cover what you changed.

Without a pull request, `gh workflow run ci.yml --ref <branch> -f without_mac=true` runs everything but the Mac jobs
on a pushed branch; it doesn't count as `CI OK`. Use it for a branch that is finished, not for every push: the
machines are shared, so start one run at a time, and none while a pull request waits for them.

`tools/check.sh` does that for you: it works out what changed against `origin/main` (commits and
uncommitted files) and runs the matching gates (version check, shellcheck, the vector checks,
`cargo clippy` for both targets and `cargo test`), then prints a PASS / FAIL line per gate.
`--all` runs every gate, `--full` adds the release builds, `glide-selftest` and `swift test`. It
never runs the installer, `launchctl` or `--selftest-ui`. `tools/pr-map.sh` prints a review map of
your branch (diffstat by area, sensitive paths touched) to paste into the pull request.

```sh
# 1. Mac app: release build. With only the Command Line Tools installed, the native build system
#    is required; with Xcode, plain `swift build -c release` also works.
cd mac && swift build -c release --build-system native

# 2. Mac app: protocol self-test against the vectors (run from mac/)
.build/release/glide-selftest ../docs/test-vectors.json

# 3. Windows and Linux app: unit tests (they run on macOS, Linux and Windows)
cd ../windows && cargo test

# 4. Windows app: build
cargo build --target x86_64-pc-windows-gnu

# 5. Test vectors: the Python reference must reproduce the committed files (run from the repo root)
cd .. && python3 tools/glide_noise.py
python3 tools/gen_vectors.py /tmp/glide-vectors.json && cmp /tmp/glide-vectors.json docs/test-vectors.json
python3 tools/gen_vectors.py --check docs/test-vectors-rust.json
```

The Mac app has no XCTest target, because XCTest is not available with the Command Line Tools alone.
Its tests live in the `glide-selftest` executable; add yours there.

## Protocol changes

`docs/PROTOCOL.md` is the specification, and three implementations follow it: Swift (`mac/`),
Rust (`windows/`) and the Python reference (`tools/`). A change to the wire format must keep all
of them in step, in the same pull request:

1. Update `docs/PROTOCOL.md` first.
2. Update the Python reference and regenerate the vectors:
   `python3 tools/gen_vectors.py docs/test-vectors.json`.
3. Update the Swift host and the Rust viewer until checks 2, 3 and 5 pass against the new vectors.
4. If the change is not backward compatible, say so in the pull request and handle the version
   mismatch as described in PROTOCOL.md.

Never edit a vectors file by hand to make a test pass.

## Pull requests

- Keep each pull request to one topic, and describe what changed and why.
- Add or update tests for behavior you change.
- Match the style of the code around your change. Run `cargo fmt` only on code you touched.
- Don't commit build output, credentials, or details of your own machine or network. Use
  placeholder addresses such as `192.168.1.50` in examples and tests.
- Changes to capture, encode, decode or present paths should say how you measured them
  (see [`docs/LATENCY.md`](docs/LATENCY.md)).
- Describe user-visible changes in a file of your own, `changelog.d/<short-name>.md`
  ([`changelog.d/README.md`](changelog.d/README.md)). Don't edit `CHANGELOG.md`: two pull requests that do
  always collide.
- Pull requests are squash-merged.

## Versions and releases

The version lives in the `VERSION` file. `windows/Cargo.toml` and
`mac/Sources/GlideCore/Version.swift` carry copies that `tools/version.sh check` keeps in step
(CI runs it, and `cargo test` fails on a mismatch). Never edit the copies by hand:

```sh
tools/version.sh               # print the version
tools/version.sh set 0.3.0     # update VERSION and every copy
```

To cut a release (maintainers):

1. On `main`, set the version (`tools/version.sh set X.Y.Z`), run `tools/release.sh fold`, which puts
   the entries of `changelog.d/` under `[Unreleased]` in `CHANGELOG.md`, move them under a new
   `## [X.Y.Z] - YYYY-MM-DD` heading, update the links at the bottom, and merge that through a
   pull request.
2. Optionally build locally first: `tools/release.sh` writes both zips, `RELEASE_NOTES.md` and
   `SHA256SUMS` to `dist/release/X.Y.Z/`. It runs the host selftest and `cargo test` first, and
   reads `.dev/build.env` like the other packaging scripts. Leave `GLIDE_BUNDLE_ID` at its default
   for a public build.
3. Check signing. A tag release needs every Developer ID, notarization and Azure signing secret
   in the protected `release` environment; the workflow's preflight fails first and names any
   missing group. Until they exist, a release can ship self-signed (Mac) or unsigned (Windows)
   only by setting the repository variable `GLIDE_ALLOW_UNSIGNED` (`mac`, `windows` or
   `mac,windows`) before tagging; read the risks in
   [`docs/RELEASING.md`](docs/RELEASING.md#releasing-without-production-signing) first, and
   delete the variable once the draft is built.
4. Tag the merge commit and push the tag (only repository admins can push `v*` tags):
   `git tag -a vX.Y.Z -m "Glide X.Y.Z" && git push origin vX.Y.Z`. The
   [release workflow](.github/workflows/release.yml) checks that the tag matches `VERSION` and
   is on `main` and runs the tests, then **waits for your approval** of the `release`
   environment (Actions → the run → *Review deployments*). After that it checks signing, builds,
   signs and tests both artifacts, and creates a **draft** GitHub Release with the notes from
   `CHANGELOG.md` (opening with an "Unsigned/self-signed build" notice under the override).
5. Download the draft's files, check them (see [`docs/INSTALL.md`](docs/INSTALL.md) and
   [`docs/RELEASING.md`](docs/RELEASING.md#checking-a-release)), and publish the draft on the
   Releases page. Publishing updates the Homebrew tap (stable versions only).

Running the workflow by hand (Actions → Release → Run workflow) is a dry run: it builds everything
and attaches the files to the run, but creates no release.

Signing (Developer ID, notarization, Azure Artifact Signing), the secrets it needs and how to get
them, and the Windows MSI build are described in [`docs/RELEASING.md`](docs/RELEASING.md).

## License

Glide is released under the [MIT License](LICENSE). By contributing, you agree that your
contributions are licensed under the same terms.

[`THIRD_PARTY_NOTICES.txt`](THIRD_PARTY_NOTICES.txt) lists what others made that ships with Glide, with the
license texts. After adding or updating a crate, run `python3 tools/third_party.py` and commit the
result; CI fails otherwise. Anything else from others (a font, code, a tool's files in a package)
gets a line in that script. It stops at a license that isn't on its list: read the license first.
