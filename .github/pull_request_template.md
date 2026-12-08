## What and why

<!-- What does this change, and what problem does it solve? Link the issue if there is one. -->

## Where to start reading

<!-- The commit or file that carries the idea, and the commits a reviewer can skim (mechanical:
renames, formatting, regenerated vectors, lockfile bumps, merges). `tools/pr-map.sh` prints a
diffstat by area and the sensitive paths touched; CI posts the same map on the run's summary page. -->

## Sensitive areas touched

<!-- Tick each that applies and say in a line what changed there. Changes here get a closer review. -->

- [ ] Crypto, Noise handshake, keys or identity
- [ ] Authentication, pairing or trust decisions
- [ ] File transfer (names, paths, sizes, where files land)
- [ ] Clipboard privacy
- [ ] Cloud policy, session grants, permissions or the relay
- [ ] `docs/PROTOCOL.md`, `docs/THREAT_MODEL.md` or the test vectors (`docs/*vectors*.json`)
- [ ] Signing, notarization or release scripts (`tools/release.sh`, `tools/*sign*`, `tools/notarize.sh`, `VERSION`)
- [ ] CI workflows or repository policy (`.github/`)
- [ ] Installers (`install.sh`, `install.ps1`) or packaging (`packaging/`)
- [ ] Dependencies (`Cargo.lock`, `Package.swift`, `tools/requirements.txt`)

## How it was tested

<!-- Which checks you ran, and any manual test on real hardware (Mac model, GPU, OS versions). -->

- [ ] `tools/check.sh` (the gates for what changed; `--full` adds release builds, `glide-selftest` and `swift test`)
- [ ] `swift build -c release --build-system native` and `glide-selftest ../docs/test-vectors.json` (host changes)
- [ ] `cargo test` and `cargo build --target x86_64-pc-windows-gnu` (viewer changes)
- [ ] Vector regeneration check (protocol or crypto changes; see CONTRIBUTING.md)

## Protocol

- [ ] No change to the wire protocol
- [ ] `docs/PROTOCOL.md` is updated, the vectors are regenerated, and the Swift, Rust and Python implementations all pass against them

## Notes for the reviewer

<!-- Anything risky, anything left out on purpose, performance measurements. -->
