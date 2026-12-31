# Building Glide from source

Prebuilt downloads are on the [Releases page](https://github.com/sudoBrandino/glide/releases), with
instructions in [INSTALL.md](INSTALL.md). This page is for building Glide yourself. To send a
change, read [CONTRIBUTING.md](../CONTRIBUTING.md) as well.

## Requirements

- **Mac:** Glide runs on macOS 15 or later. Only Apple silicon has hardware HEVC 4:4:4 encode.
  Intel Mac hosts use `fast` mode. The Swift package needs Swift 6 from Xcode or the Command Line Tools.
- **Apple app builds:** For Glide.app and the [iPhone and iPad viewer](../ios/README.md#build)
  (iOS/iPadOS 17 or later), use stable Xcode 27.3 (27C47) on macOS 26.6 or newer.
  Set `DEVELOPER_DIR` to its `Contents/Developer` directory and run `tools/check-xcode.sh`.
- **Windows:** Windows 10 or 11 (x64). The viewer falls back to H.264 without HEVC decoding.
  Hybrid and sharp modes require HEVC 4:4:4 decoding, Microsoft's HEVC Video Extensions
  and a recent NVIDIA or Intel GPU.
- **Rust:** For the Windows builds, run Cargo from `windows/` so rustup picks the
  [pinned toolchain and GNU target](../windows/rust-toolchain.toml). Cross-compiling also needs
  MinGW-w64 (`brew install mingw-w64` or `sudo apt install gcc-mingw-w64-x86-64`).
  All Rust app builds need a C11 compiler for the target. Keep the shared
  [ML-DSA-65 sources](../mac/Sources/GlideCore/CGlideMLDSA/) in partial checkouts, including on Windows and Linux.

## Mac app

```sh
tools/make-host-app.sh --selftest   # build, test and sign dist/Glide.app
```

The packaging script passes `-Xswiftc -DGLIDE_SECURE_SCREENS` so the Mac viewer offers
[Secure Screens](WINDOWS_HOST.md#secure-screens) on direct, unmanaged connections.
A plain Swift package build leaves it off.

- `make-host-app.sh` signs the app ad hoc by default. With an ad-hoc signature, macOS privacy
  grants may need to be renewed after each rebuild. To keep them, sign with a stable identity:
  set `GLIDE_SIGN_ID="<identity>"` (list yours with `security find-identity -v -p codesigning`).
- `GLIDE_BUNDLE_ID` sets the app's bundle identifier, which is also the LaunchAgent label
  (default `dev.brandino.glide.host`; releases up to 0.4.x used `io.github.sudobrandino.glide.host`). Put your values in `.dev/build.env`, which is
  gitignored; see [`tools/build-env.sh`](../tools/build-env.sh).
- Optional: `tools/install-host.sh` installs the app and a per-user LaunchAgent unattended.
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
# Start the app. Turn on "Allow this computer to be controlled" to listen.
.build/release/glide-host                              # add --connect 192.168.1.60 to also dial the PC
# Local end-to-end check on the same Mac (exact latency). Opens a small test window.
# On first use, run .build/release/glide-host --pair and confirm the probe's code.
.build/release/glide-probe 127.0.0.1 --seconds 8 --animate --png /tmp/frame.png
```

Stop the LaunchAgent before you run a host from the shell (see [Troubleshooting](USER_GUIDE.md#troubleshooting)).
For a protocol-only instance without capture, display changes or UI, set `GLIDE_HOST_TEST_MODE=1`
and use a separate `GLIDE_HOST_CONFIG_DIR`, `GLIDE_HOST_CONTROL_SOCKET` and port (`--port 7522`).

## Windows app

For the portable app, download `glide-windows-x64` from a [CI run](https://github.com/sudoBrandino/glide/actions/workflows/ci.yml)
that ran the MinGW cross-build. It contains `Glide.exe` and the two forwarders,
`glide-client.exe` and `glide-host.exe`. To cross-build them on macOS or Linux with MinGW-w64,
start at the repository root:

```sh
cd windows
cargo test --locked
cargo build --locked --release --target x86_64-pc-windows-gnu
```

The result is `target/x86_64-pc-windows-gnu/release/Glide.exe`. On Windows with the x64 MSVC
toolchain and Windows SDK, run `cargo build --locked --release` from `windows/` instead.
That produces `target/release/Glide.exe`. See [how to run it](USER_GUIDE.md#the-windows-viewer).

[Secure Screens](WINDOWS_HOST.md#secure-screens) requires the all-users MSI. The release workflow
builds its four programs separately with `tools/release.sh msi-build` (including `glide-secure.exe`).
See [the MSI build instructions](RELEASING.md#the-windows-msi). The portable ZIP and Store
edition omit the services.

## Linux host

On Arch Linux or Omarchy, `makepkg -si` in `packaging/linux/arch` builds and installs the checkout as a
package ([LINUX_HOST.md](LINUX_HOST.md)). For development, without the package:

```sh
sudo pacman -S --needed ffmpeg fuse3 libpipewire libxkbcommon dbus clang pkgconf rust
cd windows
cargo test --locked --features linux-desktop --lib -- host:: linux:: test_input::
cargo run --locked --features linux-desktop --bin Glide -- --host-agent   # the host in this terminal
```

The microphone has two tests with a real PipeWire, which stay off by default. They need PipeWire, WirePlumber and a session bus of
their own (`dbus-run-session`), without a microphone and without a program that shows notifications:
`cargo test --locked --features linux-desktop --lib -- --ignored --test-threads=1 linux::viewer::microphone`.

Without `linux-desktop`, the Linux build is headless, with no screen, input or sound.

## Tests and CI

- **Tests:**
  - `mac/`: `.build/release/glide-selftest ../docs/test-vectors.json` after the release build,
    and `swift test` for `GlideHostTests` with Xcode.
  - `windows/`: `cargo test --locked`, which covers the protocol codec, crypto against the vectors, HID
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
- [**CI**](../.github/workflows/ci.yml) checks vectors on pull requests and pushes to `main`.
  It selects platform jobs by changed files and runs them all weekly.
  - Mac jobs check the packaged app, self-test, installer and unit tests.
  - Linux jobs run Rust tests and Clippy and upload the MinGW cross-build.
  - Arch Linux jobs test the Linux host and build the package.
  - Windows jobs run tests and check a native MSVC build with `--probe`.
  - Separate jobs build and test the Secure Screens services.
- [**CodeQL**](../.github/workflows/codeql.yml) checks Actions and Python on pull requests to
  `main`, plus Rust for Rust changes. Pushes to `main` include Rust and add Swift for `mac/`
  or `ios/` changes. Weekly runs and CodeQL configuration changes cover all four languages.

See [`CONTRIBUTING.md`](../CONTRIBUTING.md) for the checks to run before you send a pull request.
