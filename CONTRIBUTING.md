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
| `ios/` | [iPhone and iPad viewer](ios/README.md), sharing `GlideCore` with the Mac |
| `windows/` | Glide for Windows and Linux (host and viewer): a Rust crate. Everything outside `src/win/` and `src/linux/` is platform-independent and unit-tested. The default Linux build is headless. Use the feature `linux-desktop` for the desktop app |
| `docs/PROTOCOL.md` | The wire protocol. It is **normative**: the code follows the document |
| `docs/*.json` | Test vectors that both implementations are checked against |
| `tools/` | The Python reference implementation and vector generator, a mock host, and packaging scripts |

## Setup

- **Mac:** The app runs on macOS 15 or later. Swift 6 from Xcode or the Command Line Tools
  builds the package. To package Glide.app or build the iPhone and iPad app (iOS/iPadOS 17+),
  use stable Xcode 27.3 (27C47) on macOS 26.6 or later. Set `DEVELOPER_DIR` to Xcode's
  `Contents/Developer` directory and run `tools/check-xcode.sh`.
- **Windows 10/11 x64 and Linux:** Run Cargo from `windows/` so rustup uses the
  [pinned Rust version and Windows GNU target](windows/rust-toolchain.toml).
  For cross-compilation, install MinGW-w64 (`brew install mingw-w64` or
  `sudo apt install gcc-mingw-w64-x86-64`). See [Building Glide](docs/BUILDING.md)
  for native Windows builds, Linux desktop dependencies and Secure Screens packaging.
- **Vector checks:** In a Python virtual environment (CI uses Python 3.12), run
  `python3 -m pip install --only-binary=:all: --require-hashes -r tools/requirements.txt`.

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

Run `tools/check.sh` locally. It works out what changed against `origin/main` (commits and
uncommitted files) and runs the matching gates (version check, shellcheck, the vector checks,
`cargo clippy` for both targets and `cargo test`), then prints a PASS / FAIL line per gate.
`--all` selects all areas. `--full` adds release builds and, on macOS, `glide-selftest` and `swift test`. It
never runs the installer, `launchctl` or `--selftest-ui`. `tools/pr-map.sh` prints a review map of
your branch (diffstat by area, sensitive paths touched) to paste into the pull request.

```sh
# Run each check from the repository root.
# 1. Mac Swift package (native backend for Command Line Tools)
(cd mac && swift build -c release --build-system native)

# 2. Mac protocol self-test after step 1, then host unit tests with Xcode
(cd mac && .build/release/glide-selftest ../docs/test-vectors.json)
(cd mac && swift test)

# 3. Rust unit tests on macOS, Linux or Windows
(cd windows && cargo test --locked)

# 4. Windows cross-build on macOS or Linux
(cd windows && cargo build --locked --release --target x86_64-pc-windows-gnu)

# 5. Core protocol vectors
python3 tools/glide_noise.py
python3 tools/gen_vectors.py /tmp/glide-vectors.json && cmp /tmp/glide-vectors.json docs/test-vectors.json
python3 tools/gen_vectors.py --check docs/test-vectors-rust.json
```

Add protocol checks to `mac/Sources/glide-selftest/` and host unit tests to
[`mac/Tests/GlideHostTests/`](mac/Tests/GlideHostTests) (Swift Testing).
For the packaged Mac viewer with Secure Screens, run `tools/make-host-app.sh --selftest`.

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

The version lives in `VERSION`. CI runs `tools/version.sh check` to compare it with
`windows/Cargo.toml`, `windows/Cargo.lock`, `mac/Sources/GlideCore/Version.swift` and
`packaging/linux/arch/PKGBUILD`. Use the script to update all copies together.

```sh
tools/version.sh               # print the version
tools/version.sh set 0.3.0     # update VERSION and every copy
```

To cut a release (maintainers):

1. On `main`, set the version (`tools/version.sh set X.Y.Z`), run `tools/release.sh fold`, which puts
   the entries of `changelog.d/` under `[Unreleased]` in `CHANGELOG.md`, move them under a new
   `## [X.Y.Z] - YYYY-MM-DD` heading, update the links at the bottom, and merge that through a
   pull request.
2. For a local rehearsal on a Mac with MinGW-w64, `tools/release.sh` **clears and rebuilds**
   `dist/release/X.Y.Z/` by default. It builds the Mac packages and portable Windows ZIP.
   It reads `.dev/build.env`. Keep the default `GLIDE_BUNDLE_ID` for public builds.
   See [Releasing Glide](docs/RELEASING.md) for the separate Windows MSI and Linux builds.
3. Check signing in the protected `release` environment. Mac releases require Developer ID
   signing and Apple notarization. Check the Windows signer for the portable and MSI executables
   and the MSI itself.
   Only with explicit approval for one unsigned Windows release, follow the
   [signing exception procedure](docs/RELEASING.md#releasing-without-production-signing)
   to bind `GLIDE_UNSIGNED_WINDOWS_FOR` to the exact tag and full commit SHA before tagging.
   Remove the variable after both preflights pass.
4. Tag the merge commit and push the tag (only repository admins can push `v*` tags):
   `git tag -a vX.Y.Z -m "Glide X.Y.Z" && git push origin vX.Y.Z`. The
   [release workflow](.github/workflows/release.yml) checks that the tag matches `VERSION` and
   is on `main` and runs the tests, then **waits for your approval** of the `release`
   environment (Actions → the run → *Review deployments*). The workflow checks signing,
   verifies the desktop packages and creates a **draft** GitHub Release with the notes from
   `CHANGELOG.md` and a warning if Windows signing was waived.
5. Download the draft's files, check them (see [`docs/INSTALL.md`](docs/INSTALL.md) and
   [`docs/RELEASING.md`](docs/RELEASING.md#checking-a-release)), and sign it and
   publish it with `tools/glide_update.py` ([how](docs/RELEASING.md#with-every-release)). Publishing updates the Homebrew tap (stable versions only).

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
