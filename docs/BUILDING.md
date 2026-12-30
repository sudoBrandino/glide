# Building Glide from source

Prebuilt downloads are on the [Releases page](https://github.com/sudoBrandino/glide/releases), with
instructions in [INSTALL.md](INSTALL.md). This page is for building both apps yourself. To send a
change, read [CONTRIBUTING.md](../CONTRIBUTING.md) as well.

## Requirements

- **Host:** macOS 15 or later. Only Apple silicon has hardware HEVC 4:4:4 encode; Intel Macs use `fast`
  mode. Plain Swift package builds need Swift 6 from Xcode or the Command Line Tools.
  Packaging Glide.app requires stable Xcode 27.3 (27C47). Set `DEVELOPER_DIR` to its
  `Contents/Developer` folder and run `tools/check-xcode.sh` to verify the selection.
- **Viewer:** Windows 10/11. Without a GPU that decodes HEVC, or without the "HEVC Video
  Extensions" from the Microsoft Store, it uses H.264. The HEVC 4:4:4 decode needed for hybrid and
  sharp mode requires those extensions and a recent NVIDIA or Intel GPU.
- **Building the viewer:** Rust stable. To cross-compile from the Mac, you also need MinGW-w64
  (`brew install mingw-w64`).

## Mac app

```sh
# Build, sign and install "Glide.app" + a per-user LaunchAgent (starts at login, restarts on exit)
tools/make-host-app.sh && tools/install-host.sh
```

- `make-host-app.sh` signs the app ad hoc by default. With an ad-hoc signature, macOS privacy
  grants may need to be renewed after each rebuild. To keep them, sign with a stable identity:
  set `GLIDE_SIGN_ID="<identity>"` (list yours with `security find-identity -v -p codesigning`).
- `GLIDE_BUNDLE_ID` sets the app's bundle identifier, which is also the LaunchAgent label
  (default `dev.brandino.glide.host`; releases up to 0.4.x used `io.github.sudobrandino.glide.host`). Put your values in `.dev/build.env`, which is
  gitignored; see [`tools/build-env.sh`](../tools/build-env.sh).
- `install-host.sh` runs the installer (`install.sh`) unattended on the app you built.
  `--no-start` installs without starting the app; `--uninstall` removes the app and the agent but
  keeps the config. For the guided setup (permissions, connection, pairing), run
  `./install.sh --app dist/Glide.app`. The installer turns on *Allow this computer to be
  controlled*.
- The host rotates `~/Library/Logs/glide-host.log` at 10 MiB and keeps one archive (`.log.1`).
  If you set a custom launchd `StandardErrorPath`, manage rotation for that file separately.

**For development**, without the app bundle:

```sh
cd mac && swift build -c release --build-system native   # native backend: needed with CLT-only setups
.build/release/glide-selftest ../docs/test-vectors.json  # protocol self-test
.build/release/glide-host                              # listen
.build/release/glide-host --connect 192.168.1.60       # listen, and also dial the PC
# Local end-to-end check on the same Mac (exact latency); opens a small test window.
# The probe pairs on first use (glide-host --pair, then confirm the printed code).
.build/release/glide-probe 127.0.0.1 --seconds 8 --animate --png /tmp/frame.png
# Protocol-only test instance (no capture/display changes/UI): GLIDE_HOST_TEST_MODE=1
# GLIDE_HOST_CONFIG_DIR=/tmp/x GLIDE_HOST_CONTROL_SOCKET=/tmp/x.sock glide-host --port 7522
```

Stop the LaunchAgent before you run a host from the shell (see [Troubleshooting](USER_GUIDE.md#troubleshooting)).

## Windows app

There are two ways to get `Glide.exe`.

- Download `glide-windows-x64` from a green
  [CI run](https://github.com/sudoBrandino/glide/actions/workflows/ci.yml) and extract `Glide.exe`.
  The same archive includes the two forwarders, `glide-client.exe` and `glide-host.exe`.
- Cross-build it on the Mac with the commands below.

```sh
cd windows
cargo test                                                 # platform-independent tests incl. vectors
cargo build --release --target x86_64-pc-windows-gnu       # → target/x86_64-pc-windows-gnu/release/Glide.exe
```

The exe is self-contained: it uses static CRT and needs only system DLLs. How to run it is in
[USER_GUIDE.md](USER_GUIDE.md#the-windows-viewer).

## Linux host

On Arch Linux or Omarchy, `makepkg -si` in `packaging/linux/arch` builds and installs the checkout as a
package ([LINUX_HOST.md](LINUX_HOST.md)). For development, without the package:

```sh
sudo pacman -S --needed ffmpeg fuse3 libpipewire libxkbcommon dbus clang pkgconf rust
cd windows
cargo test --features linux-desktop --lib -- host:: linux:: test_input::
cargo run --features linux-desktop --bin Glide -- --host-agent   # the host in this terminal
```

The microphone has two tests with a real PipeWire, which stay off by default. They need PipeWire, WirePlumber and a session bus of
their own (`dbus-run-session`), without a microphone and without a program that shows notifications:
`cargo test --features linux-desktop --lib -- --ignored --test-threads=1 linux::viewer::microphone`.

Without the feature `linux-desktop` the crate builds on any Linux, with no screen, input or sound.

## Tests and CI

- **Tests:**
  - `mac/`: `glide-selftest docs/test-vectors.json`.
  - `windows/`: `cargo test`, which covers the protocol codec, crypto against the vectors, HID
    table, Annex-B and networking helpers.
  - `tools/gen_vectors.py` is the independent Python reference and regenerates
    `docs/test-vectors.json`.
- **Sound:** `GLIDE_AUDIO_CODEC=pcm` or `opus` makes a viewer always ask for that codec, to try one. The jitter buffer's tests
  play ten minutes of made-up networks (`windows/src/audio/sim.rs`, `SoundNetworkTests.swift`).
- **Opus:** `opus-pure` decodes what comes from the network and has `unsafe` code, so its version is exact. Before an update, read all
  changes between the two versions as published on crates.io, above all those in the decoder and in `unsafe` code. Then run the tests, which compare it with packets from libopus (`docs/opus-vectors.json`),
  and `fuzz_opus` for longer: `GLIDE_FUZZ_ITERS=1000000 cargo test fuzz_opus`.
- **Testing the viewer without a Mac:** `tools/mock_host.py` streams files from
  `tools/make_streams.sh` (see `windows/README.md`).
- **CI** (`.github/workflows/ci.yml`) runs on every push and pull request:
  - the Mac release build with the selftest and the installer checks in one job, the unit tests in another;
  - `cargo test` and clippy on Linux, and next to them the MinGW cross-build, uploaded as an artifact;
  - on Arch Linux, the Linux host's checks and tests in one job, its package in another;
  - on Windows, the tests in one job and a native MSVC build with a `--probe` smoke test in another;
  - the vector regeneration check.
- **Security analysis** (CodeQL, `.github/workflows/codeql.yml`) runs on every push to `main` and once a week, for all languages.
  A pull request gets it for Python, the workflows and, when it changes Rust, for Rust. Swift is analyzed after the merge: it
  needs a Mac for about 20 minutes. Look at the repository's *Security* tab after merging a change in `mac/`.

See [`CONTRIBUTING.md`](../CONTRIBUTING.md) for the checks to run before you send a pull request.
