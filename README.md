<p align="center">
  <picture>
    <source media="(max-width: 640px) and (prefers-color-scheme: dark)" srcset="brand/readme/hero-dark-small.svg">
    <source media="(max-width: 640px)" srcset="brand/readme/hero-light-small.svg">
    <source media="(prefers-color-scheme: dark)" srcset="brand/readme/hero-dark.svg">
    <img src="brand/readme/hero-light.svg" width="100%" alt="Glide. Control your Mac from Windows. Text stays sharp.">
  </picture>
</p>

# Glide — Pure Blood Rewrite (`rewrite/blood`)

> [!IMPORTANT]
> This branch (`rewrite/blood`) is a **clean-slate, 100% pure [Blood](https://github.com/anomalyco/blood) rewrite** of Glide (replacing the original Rust, Swift/ObjC, Python, JavaScript, and shell codebase with a zero-external-dependency Blood `v0.0.24` workspace). All original code remains preserved on `main`.
>
> **Experimental & security note:** Blood `v0.0.24` is a pre-alpha language/compiler and its built-in `std.crypto` has not undergone an independent cryptographic audit. Hardware GPU capture/encode/decode, OS input injection, and desktop windowing are modeled as typed Blood `service` interfaces backed by pure-Blood `.Synthetic`, `.Software`, `.Null`, and `.Headless` layers so the full protocol, transport, server, CLI, tools, and site build and run natively in pure Blood without C shims.

Glide is a free, open source remote desktop with Noise XX end-to-end encryption, six-digit SAS pairing, hybrid fast-video + sharp-still framing, UDP datagram streaming with selective NACK retransmission, file transfer, clipboard sync, Away NAT traversal, and a self-hosted meeting point server.

## Workspace Layout

Every component lives in a single Blood workspace ([`workspace.blood`](workspace.blood)) with zero third-party Blood packages (`std` only):

| Package | Path | Role |
|---|---|---|
| `glide.core` | [`pkg/core`](pkg/core) | Pure protocol core (`caps: []`): `Noise_XX_25519_ChaChaPoly_SHA256`, Glide v2 handshake/SAS/commitment, encrypted records, wire codec (`0x01`..`0xF6`), PC→HID scancode map, Annex-B parser, §3.5 display matcher & multi-display bitrate allocator, 64×32 hybrid tile diff & scheduler, audio jitter buffer, §6.3/§6.6 file path sanitizer & SHA-256 receive state, clipboard sync, pairing/pin store & auth backoff, Away v1 links/HKDF/AEAD/packets, Cloud policy & grants, SemVer & Ed25519 update verification |
| `glide.udp` | [`pkg/udp`](pkg/udp) | Pure UDP video engine (`caps: []`): `0xC1` AEAD datagrams, 4096-seq replay window, fragmentation/reassembly, selective NACK retransmission, RTT & congestion rate controller |
| `glide.ios` | [`pkg/ios`](pkg/ios) | Mobile/tablet session model, surface fitting, trackpad drag, soft keyboard `TypedText`, and `@export("glide_ios_*")` C ABI boundary |
| `glide.meet` | [`apps/meet`](apps/meet) | Self-hosted Away meeting-point server (`glide-meet`): TOML config, per-IPv4/IPv6 `/64`/`/48` token buckets, RFC 8489 STUN Binding UDP responder, RFC 6455 WebSocket upgrade & frame codec, in-memory `Hub` state machine, live TCP/UDP server |
| `glide.host` | [`apps/host`](apps/host) | Remote desktop host (`glide-host`): `DisplayCapture`, `VideoEncoder`, and `InputInjector` Blood `service` layers, JSON config + key persistence, TCP Noise XX server + pairing + session loop |
| `glide.viewer` | [`apps/viewer`](apps/viewer) | Remote desktop viewer (`glide`): `VideoDecoder` and `CanvasPresenter` Blood `service` layers, hybrid canvas + p50 RTT HUD, multi-target config + pin store, TCP Noise XX client + live loopback `demo` |
| `glide.tools` | [`apps/tools`](apps/tools) | Normative JSON test vector verifier (`docs/*.json`), protocol microbenchmarks, and end-to-end loopback `selftest` |
| `glide.site` | [`apps/site`](apps/site) | Pure Blood static site builder (`site/dist` from `site/public` + `brand`) and HTTP server with `/download/*`, `/release.json`, `www` 301 redirect, and Safari HTTP `Range` (206/416) serving |

## Quick Start

Install Blood (`v0.0.24`+) and LLVM (`clang`/`lld-link`), then from the repository root:

```sh
# Type-check, lint, and run the entire test suite (including live TCP loopback & normative JSON vectors)
blood check
blood lint
blood test

# Build all 5 native executables
blood build glide.viewer.main -o target/bin/glide
blood build glide.host.main   -o target/bin/glide-host
blood build glide.meet.main   -o target/bin/glide-meet
blood build glide.tools.main  -o target/bin/glide-tools
blood build glide.site.main   -o target/bin/glide-site
```

On Windows, append `.exe` to output paths (see [`docs/BUILDING.md`](docs/BUILDING.md)).

### Run the Built Binaries

```sh
# Run a live loopback Noise XX pairing + encrypted video + Ping/Pong session over real TCP
./target/bin/glide demo

# Verify every normative JSON test vector in docs/ + run loopback E2E
./target/bin/glide-tools selftest

# Run record encryption, 64x32 TileDiff, and UDP video microbenchmarks
./target/bin/glide-tools bench 500

# Generate a meeting-point server config and Away link
./target/bin/glide-meet init https://meet.example.org --behind-proxy

# Probe pure-Blood host capture/encode services
./target/bin/glide-host probe

# Build and serve getglide.dev in pure Blood
./target/bin/glide-site build
./target/bin/glide-site serve site/dist 8080
```

## Protocol & Vector Compatibility

All cryptographic and protocol state machines in `glide.core` and `glide.udp` are verified byte-for-byte against the repository's original normative JSON vectors in [`docs/`](docs/):

- [`docs/noise-vectors.json`](docs/noise-vectors.json) — upstream `cacophony`, `noise-c`, and `snow` `Noise_XX_25519_ChaChaPoly_SHA256` handshake + transport vectors
- [`docs/test-vectors.json`](docs/test-vectors.json) & [`docs/test-vectors-rust.json`](docs/test-vectors-rust.json) — full Glide v2 pairing and reconnect transcripts, SAS codes, and encrypted records
- [`docs/file-transfer-vectors.json`](docs/file-transfer-vectors.json) — §6.3/§6.6 path sanitization and collision-suffix vectors
- [`docs/display-vectors.json`](docs/display-vectors.json) — §3.5 display identity matching and `ViewSize` valid/malformed wire vectors
- [`docs/away-vectors.json`](docs/away-vectors.json) — Away v1 link parser and strict RFC host/port/base32 validation vectors
- RFC 5769 STUN Binding test vector in [`apps/meet/meet_tests.blood`](apps/meet/meet_tests.blood)

## Documentation

| Topic | Document |
|---|---|
| Building & testing with Blood | [`docs/BUILDING.md`](docs/BUILDING.md) |
| Protocol specification | [`docs/PROTOCOL.md`](docs/PROTOCOL.md) |
| Away / NAT traversal protocol | [`docs/AWAY_PROTOCOL.md`](docs/AWAY_PROTOCOL.md) |
| Architecture | [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) |
| Threat model & privacy | [`docs/THREAT_MODEL.md`](docs/THREAT_MODEL.md), [`docs/PRIVACY.md`](docs/PRIVACY.md) |
| Website (`getglide.dev`) | [`site/README.md`](site/README.md) |
| Brand assets | [`brand/BRAND_GUIDE.md`](brand/BRAND_GUIDE.md) |

## License

[MIT](LICENSE). Bundled brand fonts are under the SIL Open Font License.
