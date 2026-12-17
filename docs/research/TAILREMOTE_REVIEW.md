# TailRemote Technical Review & Comparison with Glide

- **Date:** 2026-12-17
- **Reviewed target:** [`LewisOrton/tailremote`](https://github.com/LewisOrton/tailremote) (`main` at `1337acd`, v2.2.0, AGPL-3.0) and [`LewisOrton/remote-desktop-benchmark`](https://github.com/LewisOrton/remote-desktop-benchmark) (`rd-bench`, MIT)
- **Glide baseline:** `sudoBrandino/glide` `main` at `ed58e3d` (post-v0.8.6, MIT)
- **Methodology:** Static source, CI, and issue/release review only. No TailRemote code, build script, installer, test, or binary was built or executed on this host.
- **Licensing boundary:** TailRemote is licensed under **AGPL-3.0**; Glide is **MIT**. This document extracts architectural ideas, design trade-offs, and verification insights only. **Never copy TailRemote source code into Glide**; any Glide follow-up derived from this review should be implemented clean-room from Glide's own specs and OS documentation.

---

## Executive Summary

TailRemote is a fast-moving, zero-framework, browser-viewed remote desktop host (`0.52 MB` macOS DMG / `0.49 MB` Windows installer / `262 KB` Arch Linux package) that grew from v1.0 (Dec 6) to v2.2 (Dec 17) and >9,600 GitHub stars in two weeks. Its core engineering bets—a custom pure-C11 WebRTC host engine (`TailRTC`), custom HTTP/1.1 servers (`TailHTTP`), browser-as-viewer with touch/iPad support, one-click virtual displays, and an agent-first CLI + `SKILL.md`—make it genuinely strong on **WAN congestion control, zero-install browser/tablet access, and onboarding ergonomics**.

Glide remains materially stronger on **text clarity (hybrid HEVC 4:4:4), cryptographic identity (Noise XX + pinned keys + MITM-resistant pairing), per-stage and glass-to-glass latency measurement, reverse-connect firewall traversal, file-transfer safety, and peripheral/enterprise features** (SSH/YubiKey forwarding, USB redirection, MDM/MSIX, cross-language golden vectors).

Two governance and security realities shape how Glide should interact with TailRemote:

1. **TailRemote does not accept external PRs.** `.github/workflows/close-prs.yml` automatically comments, closes, and locks any pull request from a non-collaborator. Contributions must be **clean-room GitHub Issues** (repro steps, real measurements, file-level root cause, design direction, and test criteria—no patches), or—for actual MIT code—proposals on Lewis Orton's separate MIT-licensed [`remote-desktop-benchmark`](https://github.com/LewisOrton/remote-desktop-benchmark) repo.
2. **Static security check verdict: `CONDITIONAL` (non-malicious).** A static audit found no malware, obfuscation, hidden payloads, or analytics telemetry, making TailRemote safe to evaluate inside an isolated scratch VM/container. Several suspected local-trust and privilege-boundary hardening issues were identified during static review and are **withheld from this public document** for coordinated private reporting under TailRemote's `SECURITY.md`.

### Top 3 Upstream Contribution Candidates (Issues, Not PRs)

1. **Skip concealed / password-manager clipboard content on all hosts** (`70–80%` acceptance likelihood; ~10–15 LOC per host).
2. **macOS VideoToolbox sparse-frame encode latency penalty via wall-clock PTS** (`50–60%` once verified on M3 Pro with TailRemote's VT settings; ~20 LOC in one file).
3. **Tag received uploads with macOS Quarantine / Windows Mark-of-the-Web** (`50–60%` acceptance likelihood; ~10–15 LOC per host).

*(Runner-up: **Capture-anchored RTCP Sender Reports + capture-to-display latency in the HUD / `Copy for AI`**, plus proposing a glass-to-glass latency mode in MIT-licensed `rd-bench`.)*

### Top 5 Takeaways for Glide (Ranked by Value vs. Effort)

1. **Unified `status` command + `Copy diagnostics` + `SKILL.md`** — High value, Small effort.
2. **Run `rd-bench` against Glide & complete the live `docs/LATENCY.md` glass-to-glass runbook** — High value, Small effort.
3. **macOS Lock-Screen Remote Unlock helper (`SMAppService` LaunchDaemon with audit-token code-signature check)** — High value, Medium effort (gated on Developer ID signing).
4. **UDP motion channel with NACK + delay-gradient congestion control (keeping Noise XX & TCP for control/4:4:4)** — Medium value on LAN / High off-LAN, Large effort.
5. **Native iPad viewer (reusing Swift `GlideCore` + Mac viewer) rather than a browser viewer** — Medium value, Large effort (avoids losing 4:4:4 and pinned-key Noise).

---

## 0. Static Security Check (Pre-Execution Gate)

Before considering running any TailRemote code or benchmarks, a dedicated static security review (`claude-mythos-5-2`, high effort) audited `LewisOrton/tailremote` at `1337acd` without executing any code.

**Verdict: `CONDITIONAL` — No malicious code, obfuscation, hidden payloads, or analytics telemetry found.**

| Audit Area | Status | Static Evidence |
|---|---|---|
| Network callouts & telemetry | Pass (with caveats) | Zero analytics/telemetry and no STUN/TURN relays. Automatic outbound requests exist for update checks (`updates.tailremote.com/latest.json` on all platforms), binary/driver downloads (`dl.tailremote.com` and GitHub Releases), and viewer browser fetches of locale JSON packs from `dl.tailremote.com/i18n` (`web/i18n.js:16`). |
| Install & packaging scripts | Pass | No `curl \| sh` patterns. `macos/install.sh` copies to `~/Applications` and symlinks the CLI. `linux/packaging/arch/tailremote.install` only prints service-enable instructions. |
| CI/CD & release workflows | Concerns | `release.yml` pins actions by SHA and mints GitHub build provenance attestations, **but** Windows signing defaults to `external` (`release.yml:20-26`), which forces manual upload of signed Windows binaries outside the attestation step (`release.yml:514-520`). Other workflows (`build-windows.yml`, `ci-checks.yml`) use floating `@v4` tags. The release job also restores a cached prebuilt mbedTLS artifact (`release.yml:258-262`). |
| Auto-updater | Concerns | Host auto-checks and downloads release installers; update trust relies on HTTPS to `updates.tailremote.com` and signature checks whose publisher-pinning rigor differs between macOS and Windows. |
| Privileged helpers & IPC | Concerns | macOS `SMAppService` LaunchDaemon (`PrivilegedInputDaemon.swift:344-366`) cleanly verifies the local peer's `LOCAL_PEERTOKEN` audit token and code-signing designated requirement. By contrast, Windows Remote Unlock (`windows/host/Service.cpp:85-111`) relaunches the **entire network-facing host** with a duplicated `SYSTEM` token rather than isolating a minimal input broker. |
| Obfuscation & bundled blobs | Pass | Only 5 tracked binary assets (all icons/images). No base64/hex payloads, no lines >3,000 chars, no `eval`/`new Function`. |
| Supply-chain pins | Pass (with caveats) | mbedTLS 3.6.4 tarball is SHA-256 pinned in both `tailrtc/scripts/build_mbedtls_min.sh` and `build_mbedtls_min.ps1`. The Windows virtual display driver download verifies a SHA-256 hash, though remote manifest fields can override the compiled-in default (`VirtualDisplayPackage.cpp:87-110`). |
| Core security architecture | Mixed | DTLS 1.2 fails closed on SDP fingerprint verification (`tailrtc/src/dtls.c:445-446, 499-512`), macOS ships Hardened Runtime without broad entitlements, and Linux runs as a `NoNewPrivileges` user service. Direct/LAN mode uses plain HTTP signaling (documented in `SECURITY.md`), broad Windows firewall rules (`Firewall.cpp:173-188, 254`), and a token-as-cookie design. |

> **Coordinated disclosure note:** Static review also flagged several suspected local-trust and privilege-boundary hardening issues (involving loopback caller authentication, privileged temp staging/impersonation, settings file ACLs, and rate-limiter lockout behavior). Because this Glide repository is public, exact vulnerability details and reproduction paths are **intentionally omitted here** in accordance with TailRemote's `SECURITY.md` (which requests private reports via GitHub Private Vulnerability Reporting).
>
> **Isolation guidance if ever executed:** TailRemote contains nothing hostile to run, but any future runtime evaluation should stay inside a throwaway VM/container without real tailnet credentials or host networking—and on Windows, never enable Remote Unlock or virtual display installation outside a disposable VM.

---

## 1. Upstream Contribution Analysis

### Governance & Contribution Reality

Checking TailRemote's repository files and issue history immediately changes the plan from "open PRs" to "open high-signal clean-room Issues":

- **External PRs are auto-closed and locked:** `.github/workflows/close-prs.yml` runs on `pull_request_target` and automatically comments, closes, and locks any PR not opened by an `OWNER`, `MEMBER`, or `COLLABORATOR`. Zero external PRs have ever been merged.
- **Explicit clean-room policy:** `PULL_REQUEST_TEMPLATE.md`, `ISSUE_TEMPLATE/feature_request.yml`, `ISSUE_TEMPLATE/bug_report.yml`, `README.md`, and `SKILL.md` all instruct contributors **not** to submit PRs, patches, or diffs—and instead to open Issues with reproduction steps, minimal test cases, diagnostics, or design directions.
- **Receptive to disciplined Issues:** Lewis Orton triages quickly and ships fixes from strong issues within hours to days (e.g., #12 opt-in Windows HDR, #88 iPad keyboard shortcuts, #110 low-RTT pacing, #112 Windows capture/encode latency, #114 Windows Opus stereo/device switching, #115 input/cursor fixes, #116 TailHTTP `TCP_NODELAY` & multi-file clipboard, #139 Linux Chrome H.264 level 3.1, #143/#145 macOS fixes—many already fixed on his private `dev` branch for v2.3.0).
- **Operational rules before filing:**
  1. Re-verify every candidate against **v2.3.0** once released (since `dev` is not public).
  2. File one focused issue at a time; start with 1–2 high-confidence items rather than batch-filing.
  3. Disclose upfront that the author maintains Glide (MIT), offer zero patches, and include reproducible M3 Pro numbers where performance is claimed.
  4. Route any security hardening reports privately via GitHub Security Advisories, never public issues.
- **Best venue for actual code:** [`LewisOrton/remote-desktop-benchmark`](https://github.com/LewisOrton/remote-desktop-benchmark) (`rd-bench`) is **MIT-licensed** with no auto-close-PR workflow and explicitly notes it lacks latency measurement. Open an issue there first before proposing a latency-mode PR.

### Verification of Starting Hypotheses

#### A. Hybrid HEVC 4:4:4 Sharp Layer → **Not Viable for TailRemote (Do Not Pitch)**
- **Verified constraint:** TailRemote's browser viewer relies on standard WebRTC video decoding. Both `web/codec.js:65-77, 134-152` and `tailrtc/src/sdp.c:82` exclusively negotiate HEVC **Main (`profile-id=1`, 4:2:0)** (with opt-in Main 10 4:2:0 HDR shipping in v2.3.0 per #12). Chrome's WebRTC H.265 implementation only advertises `profile-id=1` (Main) and `profile-id=2` (Main 10), not Range Extensions (`profile-id=4`, 4:4:4); Firefox lacks WebRTC HEVC altogether. TailRemote's own README (line 96) explicitly lists 4:4:4 as a non-goal.
- **Alternatives evaluated and rejected:**
  - *WebCodecs `VideoDecoder` over DataChannel:* Technically possible for standalone 4:4:4 IDRs on Apple Silicon / select Intel GPUs, **but** `VideoDecoder` requires a **Secure Context** (breaking LAN `http://` mode) and hardware support varies widely across Windows GPUs, Firefox, and iOS.
  - *Lossless PNG/WebP dirty tiles over DataChannel composited on a `<canvas>` overlay:* Works over HTTP in all browsers, but introduces ~300–500 LOC per host plus a second render/color-matching/stale-overlay surface that clashes with TailRemote's minimalist architecture (10–15% acceptance odds).

#### B. LAN / Direct Mode Plain HTTP Auth & Signaling → **Narrow Scope Only (Low Acceptance for Full TLS)**
- **Verified implementation:** Across macOS (`DirectNetwork.swift:31-41`, `Server.swift:294-350, 503-514`), Windows (`HostAuth.cpp`), and Linux (`tr_host_http.c`), Direct mode uses a 6-character Crockford base32 passcode (30 bits), stores the passcode directly in `tr_direct=<token>; HttpOnly; SameSite=Lax` (no `Secure`, no expiry, no per-device session ID), enforces `Origin == "http://" + Host` on non-GET `/api/*`, and serves SDP signaling over plain HTTP.
- **Actual security consequence:** An active attacker on the LAN can rewrite SDP `a=fingerprint` lines in both directions and MITM DTLS-SRTP media—trust in DTLS depends entirely on signaling integrity (`SECURITY.md` only frames the risk as passive trust in the LAN). Plain HTTP also strips browser Secure Context APIs: Async Clipboard (forcing `execCommand` fallbacks in `web/transfer-clipboard.js:46-60, 245-276`), Keyboard Lock (#15/#66), Wake Lock, WebCodecs, and PWA Service Workers.
- **Why built-in LAN TLS and HTTP PAKE fail browser UX:**
  - *Built-in self-signed HTTPS:* Triggers scary interstitials on QR-code scan, breaks cleanly on iOS without manual profile trust, and provides no real TOFU because browsers expose no JS certificate-pinning API.
  - *PAKE / HMAC over plain HTTP:* `crypto.subtle` is disabled on non-secure origins, and over HTTP the viewer's JavaScript itself is unauthenticated—so application-layer crypto cannot defend against an active MITM anyway.
- **Only realistic upstream pitch:** An opt-in **bring-your-own HTTPS origin** setting (e.g., `tailremote direct origin https://desk.example`) for LAN/Headscale/NetBird users who already terminate TLS via a reverse proxy (Caddy/nginx/Traefik). Currently, `Server.swift` hardcodes `http://<Host>` as the only accepted `Origin` on Direct mode, rejecting `POST /api/*` behind a TLS proxy.

#### C. Per-Stage Latency Instrumentation & Glass-to-Glass Test → **Viable (Medium Acceptance)**
- **Verified state in TailRemote:** The viewer HUD (`web/overlay.js:323-396`) shows codec, fps, RTT, Mbps, and loss; the Advanced panel (`web/panels.js:680-741`) shows average encode/decode ms; `Copy for AI` (`web/session.js:36-87`) exports `rxBytes`, `decFrames`, and ICE candidate pair types. Host-side per-frame CSV tracing (`macos/Sources/TailRemote/Media/FrameTrace.swift:8`) is compiled out of release builds. Nothing measures capture-to-display latency in production.
- **Concrete root cause found in `TailRTC`:** Chrome's `HTMLVideoElement.requestVideoFrameCallback()` already exposes per-frame `captureTime`, `receiveTime`, `processingDuration`, and `expectedDisplayTime`—zero wire-protocol changes needed! **However**, `tailrtc/src/rtp_rtcp.c:675-678` computes the RTCP Sender Report NTP↔RTP mapping using `sender->last_rtp_mono_ms`, which `tailrtc/src/tailrtc_send.c:97, 131` sets to **packet enqueue time** rather than **frame capture time**. As a result, Chrome's `captureTime` systematically misses the entire capture→encode stage (the single largest latency component on desktop hosts). Anchoring RTCP SR on capture time (~10 LOC in `tailrtc`) unlocks true capture→receive→display telemetry in Chrome's HUD and `Copy for AI` (~60 LOC in `web/`).

#### D. High-Signal Glide Strengths Discovered in Source Review
Checking TailRemote's code against Glide's hardened features revealed **three crisp, small, high-acceptance candidates** with zero duplicate open issues:
1. **Password-manager / concealed clipboard filtering:** None of TailRemote's three hosts check clipboard privacy markers (`macos/Sources/TailRemote/Platform/PlatformTransfer.swift:535-584`, `windows/host/transfer/TransferClipboard.cpp:475-560`, `linux/src/tr_clipboard_wayland.c:121-160`). Copying a password from 1Password, Bitwarden, or Keychain pushes it straight to connected browser viewers (`web/transfer-clipboard.js:687-706`), where mobile clipboard history/cloud sync can retain it. Glide already filters all standard markers on macOS and Windows (`docs/clipboard-privacy-vectors.json`, `ClipboardPasteboard.swift:104-116`, `windows/src/clipboard.rs:386-397`).
2. **macOS VideoToolbox sparse-frame encode latency penalty:** `TailRTCBackend+Video.swift:195, 268, 427-440` configures HEVC with normal rate control (`useLowLatencyRateControl = !isHEVC`), `RealTime = true`, and passes ScreenCaptureKit's raw wall-clock `timestampNs` as `presentationTimeStamp` (clamping only `duration`). After TailRemote's ~635 ms settle ladder finishes (`MediaCapture.swift:73`), isolated keystrokes arrive with multi-second PTS gaps—the exact configuration where Glide measured **~19–21.5 ms vs. ~11 ms** encode latency on M3 Pro (`docs/LATENCY.md:206-239`). Feeding a nominal frame-counter PTS to VideoToolbox while passing the real capture timestamp via `sourceFrameRefcon` for `rtpTs90k` is ~20 LOC in one file. *(Verify first by re-running Glide's `--encode-bench` with TailRemote's `DataRateLimits`, `MaxFrameDelayCount`, and `duration` clamping so the issue cites exact M3 Pro numbers.)*
3. **Quarantine / Mark-of-the-Web on received file uploads:** TailRemote already sanitizes relative paths and blocks ADS tricks like `:Zone.Identifier` in filenames (`windows/tests/test_transfer_path.cpp:102`), showing clear security care, **but** never tags received files with `com.apple.quarantine` on macOS (`PlatformTransfer.swift:618-622`) or NTFS `:Zone.Identifier` (`ZoneId=3`) on Windows (`windows/host/transfer/Transfer.cpp:226-235`). Uploaded archives or Office docs bypass Gatekeeper and Protected View. Glide tags both (`FileTransfer.swift:10-13`, `windows/src/files.rs:303-313`).

### Candidate Matrix

| Rank | Candidate | Arch Fit | Rough Size | TailRemote Files Touched | Acceptance Odds |
|---|---|---|---|---|---|
| 1 | Concealed / password-manager clipboard filter | Excellent | ~10–15 LOC/host | `macos/.../PlatformTransfer.swift`, `windows/host/transfer/TransferClipboard.cpp`, `linux/src/tr_clipboard_wayland.c` | **70–80%** |
| 2 | macOS VideoToolbox sparse-frame PTS fix | Excellent | ~20 LOC | `macos/.../Media/TailRTCBackend+Video.swift` | **50–60%** *(with M3 Pro bench)* |
| 3 | Received-file Quarantine / Mark-of-the-Web | Strong | ~10–15 LOC/host | `macos/.../PlatformTransfer.swift`, `windows/host/transfer/Transfer.cpp` | **50–60%** |
| 4 | Capture-anchored RTCP SR + HUD latency line | Good | ~10 LOC C + ~60 LOC JS | `tailrtc/src/tailrtc_send.c`, `tailrtc/src/rtp_rtcp.c`, `tailrtc/include/tailrtc.h`, `web/overlay.js`, `web/session.js` | **40–50%** |
| 5 | Direct Network opt-in custom HTTPS `Origin` | Moderate | ~5–20 LOC/host | `macos/.../Server.swift`, `windows/host/HostAuth.cpp`, `linux/src/host/tr_host_http.c` + CLI/settings | **20–30%** |
| — | Built-in self-signed LAN HTTPS | Poor | Hundreds LOC + UX friction | All 3 hosts + web | **10–15%** *(skip)* |
| — | Idle lossless PNG tiles over DataChannel | Poor | ~300–500 LOC/host + web | All 3 hosts + `web/` canvas compositor | **10–15%** *(skip)* |
| — | HEVC 4:4:4 over WebRTC / HTTP PAKE | Incompatible | N/A | N/A | **~0%** *(skip)* |

*(Separate track: **Private Security Advisories** for Mythos 5.2's local-trust/updater findings via TailRemote's PVR channel; and a **MIT `rd-bench` latency-mode proposal** via an issue on `LewisOrton/remote-desktop-benchmark`.)*

---

### Draft Issue Texts (Clean-Room Format — Do Not Post Without Approval)

> Re-check each file/behavior against TailRemote **v2.3.0** before submitting.

#### Candidate 1 — Concealed / Password-Manager Clipboard Filter
**Title:** `[Feature]: Skip syncing clipboard items marked private by password managers`

```markdown
### Use case / problem
When a user copies a password or secret on the host from a password manager
(1Password, Bitwarden, KeePassXC, Apple Passwords), TailRemote syncs it to
connected browser viewers as `clipboard-text`, and the viewer writes it to the
client device's local clipboard—where OS clipboard history or phone/cloud sync
can persist it.

Currently none of the three hosts check standard clipboard privacy markers
before emitting clipboard updates:
- macOS: `macos/Sources/TailRemote/Platform/PlatformTransfer.swift` (`pollPasteboard`)
- Windows: `windows/host/transfer/TransferClipboard.cpp`
- Linux: `linux/src/tr_clipboard_wayland.c`

### Proposed solution
Skip syncing a clipboard update when the source marks it concealed/transient:
- **macOS (`NSPasteboard`):** skip when types include
  `org.nspasteboard.ConcealedType`, `org.nspasteboard.TransientType`, or
  `org.nspasteboard.AutoGeneratedType`.
- **Windows:** skip when `ExcludeClipboardContentFromMonitorProcessing` is
  present, or `CanIncludeInClipboardHistory` / `CanUploadToCloudClipboard` is `0`.
- **Linux (Wayland):** skip when MIME offers include
  `x-kde-passwordManagerHint` with value `secret`.

Optionally expose a host setting (default off) for users who explicitly want
private clipboard items synced.

**Verification criteria:**
1. Copy a password in 1Password/Bitwarden on the host -> no `clipboard-text`
   message sent to viewer; viewer clipboard unchanged.
2. Copy normal text -> syncs identically to today.

No patch offered (respecting the clean-room policy). Disclosure: I maintain
Glide (MIT), where we hit this same issue and added marker filtering by default.
```

#### Candidate 2 — macOS VideoToolbox Sparse-Frame Encode Latency (Frame-Counter PTS)
**Title:** `[Perf]: macOS HEVC first frame after idle encodes ~2x slower (wall-clock PTS + RealTime)`

*(Run Glide's `glide-host --encode-bench` on M3 Pro matching TailRemote's `DataRateLimits` + `MaxFrameDelayCount` + clamped `duration` first and fill in the bracketed table before filing.)*

```markdown
### What happened
On macOS, `TailRTCBackend+Video.swift` configures HEVC with normal rate control
(`useLowLatencyRateControl = !isHEVC`), `kVTCompressionPropertyKey_RealTime = true`,
and passes ScreenCaptureKit's wall-clock `timestampNs` as `presentationTimeStamp`
(clamping only `duration`).

Once the ~635 ms post-stop settle ladder finishes, nothing is encoded until the
next screen change. An interactive keystroke after a pause arrives as an isolated
frame with a multi-second PTS gap. Under `RealTime = true` normal rate control on
Apple Silicon, VideoToolbox paces itself by PTS gaps, roughly doubling encode
latency for sparse frames (~19–21 ms vs ~11 ms at 1440p on M3 Pro in our testing):

| Cadence (M3 Pro, 2560×1440 HEVC) | Wall-clock PTS (p50/p95) | Frame-counter PTS (p50/p95) |
| --- | ---: | ---: |
| 60 fps continuous | [X / X ms] | [X / X ms] |
| 5 fps sparse | [X / X ms] | [X / X ms] |
| 2 fps sparse | [X / X ms] | [X / X ms] |

### Proposed direction
Pass a monotonic frame-counter PTS spaced at `1 / targetFps` into
`VTCompressionSessionEncodeFrame`, and carry the true capture timestamp
separately for `rtpTs90k` (e.g., alongside the per-frame metadata already passed
through `sourceFrameRefcon`) so RTP timestamps and A/V sync remain unchanged.

**Verification criteria:**
Display a 2 Hz blinking cursor/rectangle on macOS (HEVC, idle between blinks);
average encode time in `tailremote status` / Advanced stats should match the
60 fps continuous encode time with comparable frame sizes.

No patch offered (clean-room policy). Disclosure: I maintain Glide (MIT), where
we observed this on M3 Pro and verified the fix with `--encode-bench`.
```

#### Candidate 3 — Received-File Quarantine / Mark-of-the-Web
**Title:** `[Feature]: Tag uploaded files with macOS Quarantine / Windows Mark-of-the-Web`

```markdown
### Use case / problem
TailRemote carefully sanitizes upload paths (including blocking `:Zone.Identifier`
tricks in filenames), but uploaded files written to Downloads/Desktop/folders on
macOS (`PlatformTransfer.swift`) and Windows (`windows/host/transfer/Transfer.cpp`)
are not marked as downloaded from a remote peer. A `.zip`, installer, or Office
document uploaded from a phone or another machine therefore opens on the host
without Gatekeeper verification (macOS) or Protected View (Windows).

### Proposed solution
After finishing an upload to Downloads/Desktop/a user folder (clipboard-staging
files can remain exempt):
- **macOS:** attach a `com.apple.quarantine` extended attribute (`0083;<hex-ts>;TailRemote;`).
- **Windows:** write a `:Zone.Identifier` alternate data stream containing
  `[ZoneTransfer]\r\nZoneId=3\r\n` (best-effort; ignore errors on non-NTFS volumes).

**Verification criteria:**
1. Upload a `.docx` to a Windows host -> opens in Office Protected View;
   `Get-Content <file> -Stream Zone.Identifier` shows `ZoneId=3`.
2. Upload a `.zip` to a macOS host -> `xattr -p com.apple.quarantine <file>` is set.

No patch offered (clean-room policy). Disclosure: I maintain Glide (MIT).
```

#### Candidate 4 — Capture-Anchored RTCP SR + HUD Latency Breakdown
**Title:** `[Feature]: Anchor RTCP Sender Reports to capture time and expose capture-to-display latency in HUD / Copy for AI`

```markdown
### Use case / problem
Latency reports (#110, #112, #130) include RTT, fps, and average encode/decode
time, but no end-to-end capture-to-display breakdown—making it hard to separate
host capture/encode queuing from network transit, jitter-buffer wait, and display
compositing.

Chromium's `requestVideoFrameCallback()` already provides per-frame `captureTime`,
`receiveTime`, `processingDuration`, and `expectedDisplayTime`. However,
`tailrtc/src/rtp_rtcp.c` (`tailrtc_rtcp_build_sr_clock`) builds the RTCP SR clock
mapping from `sender->last_rtp_mono_ms`, which `tailrtc/src/tailrtc_send.c` sets
at packet-enqueue time rather than frame capture time. As a result, the browser's
`captureTime` omits the capture->encode delay.

### Proposed solution
1. Pass each frame's capture timestamp into `TailRTC` and anchor the RTCP Sender
   Report NTP<->RTP correlation on capture time rather than enqueue time.
2. In the browser viewer (when `requestVideoFrameCallback` exposes `captureTime`
   and `receiveTime`), track rolling 2 s p50/p95 for `capture->receive`,
   `receive->display`, and `capture->display`, display one compact line in the
   overlay HUD, and include the summary in `Copy for AI`. Hide cleanly on
   browsers that omit those fields.

**Verification criteria:**
With an on-screen millisecond clock on the host, HUD `capture->display` p50
should increase by ~N ms when `N ms` of synthetic delay is added via `netem` /
Network Link Conditioner, and match a screen/camera reference within one viewer
frame interval.

No patch offered (clean-room policy). Disclosure: I maintain Glide (MIT) and
would also be glad to discuss adding a glass-to-glass latency mode to the
MIT-licensed `rd-bench` repo if useful.
```

#### Candidate 5 — Direct Network Opt-In Custom HTTPS Origin
**Title:** `[Feature]: Allow Direct Network mode to accept a configured HTTPS Origin behind a user TLS reverse proxy`

```markdown
### Use case / problem
In LAN / VPN (Direct Network) mode, the viewer runs on plain `http://`, which
causes browsers to withhold Secure Context APIs: Async Clipboard (triggering the
fallback copy toast), Keyboard Lock (#15, #66), and tablet Wake Lock. Users on
Headscale/NetBird/LAN setups (#140) often already run a local TLS reverse proxy
(Caddy/nginx/Traefik) with valid certificates, but all three hosts hardcode the
expected `Origin` to `"http://" + Host` and reject non-GET `/api/*` requests from
an `https://` origin.

### Proposed solution
Add an optional host setting (e.g., `tailremote direct origin https://desk.example`)
that:
1. Accepts that exact configured `Origin` alongside the existing same-origin check.
2. Marks the session cookie `Secure` when requests arrive via that configured origin.

Default behavior without the setting stays completely unchanged, and TailRemote
needs zero built-in TLS/certificate code.

**Verification criteria:**
Behind a local HTTPS reverse proxy with `direct origin` configured, `POST /api/*`
succeeds, `window.isSecureContext === true`, and clipboard sync works via the
Async Clipboard API without fallback prompts.

No patch offered (clean-room policy). Disclosure: I maintain Glide (MIT).
```

---

## 2. Takeaways for Glide

### Side-by-Side Architecture Comparison

| Dimension | TailRemote (v2.2.0, AGPL-3.0) | Glide (v0.8.6+, MIT) | Advantage |
|---|---|---|---|
| **Transport & CC** | Custom C11 WebRTC (`TailRTC`): UDP, ICE/STUN, DTLS 1.2, SRTP, SCTP, TWCC/GCC Trendline BWE, token-bucket pacer, NACK/RTX, sender playout-delay | TCP (`TCP_NODELAY`) + Noise XX + ChaCha20-Poly1305 records + delay-based `LinkBacklog` / `VideoSendQueue` (no network BWE yet) | **TailRemote** (especially on lossy WAN / Wi-Fi) |
| **Image Sharpness** | HEVC/H.264 4:2:0 SDR + post-stop settle re-encode ladder (opt-in Windows HDR10 Main 10 in v2.3) | **Hybrid HEVC 4:2:0 + 4:4:4 sharp layer** with `TileDiff` scissored patches + color-matched BT.709 canvas | **Glide** |
| **Auth & Security** | Tailscale Serve HTTPS (tailnet reachability) or plain-HTTP Direct LAN with 30-bit token-as-cookie | **Noise_XX_25519_ChaChaPoly_SHA256**, mutual pinned keys, 6-digit SAS pairing, key-change abort, DPAPI/0600 keys | **Glide** |
| **Viewer Reach** | Zero-install browser viewer (desktop/iPad/phone), QR code, touch controls, local cursor, PWA | Native Windows viewer + native Mac viewer (preview); raw input, Ctrl→Cmd remap, DXGI scanout | **TailRemote** (reach) / **Glide** (desktop fidelity) |
| **Remote Unlock / UAC** | macOS `SMAppService` LaunchDaemon (strong audit-token peer check); Windows `SYSTEM` service (broad attack surface: runs whole host as SYSTEM) | Neither yet (macOS shows capture unavailable while locked; Windows host refuses elevation by design) | **TailRemote** (macOS pattern only) |
| **Virtual Displays** | macOS fixed 60 Hz single-mode VD (`TVVirtualMonitor.m:52`); Windows 1-click signed VDD download; Hyprland `--headless`; viewer "Match my screen" | macOS `CGlideVirtualDisplay` matching viewer pixels **and** 120/144 Hz refresh rate, display-mode restore guarantees, lid close/open debounce | **Glide** (macOS) / **TailRemote** (Windows VDD & switcher UX) |
| **Latency Telemetry** | Overlay RTT/fps/Mbps/loss; avg encode/decode ms in Advanced; `Copy for AI` WebRTC stats; no capture-to-display | Per-stage `FrameTiming` (0x81), sliding-window drift-tracking `ClockSync`, DXGI scanout, `blockcode` glass-to-glass ground truth | **Glide** |
| **Linux Host** | Pure C11 Arch/Omarchy Hyprland host (`wlr-screencopy`, VA-API/NVENC, PipeWire, `TailOpus`, Wayland Hub UI) | Not supported | **TailRemote** |
| **Footprint** | `0.52 MB` macOS DMG / `0.49 MB` Win setup / `262 KB` Arch pkg (excludes browser viewer, OS frameworks, on-demand VDD) | `~3.2 MB` macOS DMG / `~3.1 MB` Win zip / `~8.4 MB` MSI (includes native viewer + Rust/Swift memory safety) | **TailRemote** (headline size) / **Glide** (safety-per-byte) |
| **Release Integrity** | Developer ID notarization, external/SignPath Windows signing, `SHA256SUMS.txt`, provenance attestations, R2 mirror, `latest` aliases | Developer ID notarization, SignPath/Azure Windows signing, `SHA256SUMS`, provenance attestations, protected release approval gates, MSIX | **Parity** (Glide's release gates are stricter) |
| **CLI, Agents & Support** | Unified `tailremote status` (`Key: Value`), `SKILL.md`, `Copy for AI` diagnostics, Wake-on-LAN | ~35 scattered flags, no unified status dump, no `SKILL.md` | **TailRemote** |
| **i18n** | 9 languages across README, web viewer, and all 3 native UIs | English only | **TailRemote** |
| **Enterprise & Peripherals** | None | Reverse-connect (either-side dial), SSH/YubiKey forwarding, USB redirection, MDM profiles, MSIX, Glide Cloud relay, cross-language golden vectors, quarantined/SHA-256 file transfers | **Glide** |

### Value vs. Effort Ranking (All Evaluated Takeaways)

| Rank | Area | Value for Glide | Effort | Decision |
|---|---|---|---|---|
| **1** | **Unified CLI `status` + `Copy diagnostics` + `SKILL.md`** | **High** | **S** | **Do first** |
| **2** | **Run `rd-bench` on Glide & finish live `docs/LATENCY.md` glass-to-glass run** | **High** | **S** | **Do immediately** |
| **3** | **macOS Lock-Screen Remote Unlock (`SMAppService` LaunchDaemon)** | **High** | **M** | **Do after Developer ID is live** |
| **4** | **UDP motion transport + NACK + delay-gradient BWE (under Noise)** | **Med (LAN) / High (WAN)** | **L** | **Spec + synthetic loss proxy first** |
| **5** | **iPad viewer (native Swift app, NOT browser WebRTC)** | **Medium** | **L** *(vs XL browser)* | **Explore native iPad; skip browser viewer** |
| 6 | Windows-host virtual display + in-viewer switcher polish | Low–Med | M–L | **Defer** until Glide's Windows host leaves preview |
| 7 | Release signing, SHA-256, provenance attestations | — | — | **Already at parity** (add optional `latest` aliases + CI size ledger) |
| 8 | Tiny binaries / zero-dependency rewrite | Low | L | **Skip** — keep Rust/Swift safety & dependency discipline |
| 9 | Linux host (Wayland/Hyprland/PipeWire/VA-API) | Low | XL | **Skip** — dilutes Mac↔Windows focus |
| 10 | Full i18n (9 languages across UI + docs) | Low | M + ongoing | **Skip** until user base demands it |

### Top 5 Takeaways — Concrete Follow-Up Designs for Glide

*(Listed as follow-up work items; no Glide source code is modified in this PR.)*

1. **Unified `status` CLI + `Copy diagnostics` + `SKILL.md`**
   - Add `glide-host status` and `Glide.exe --status` emitting stable, plain-text `Key: Value` lines: version, listen/reverse-connect addresses, Tailscale state, paired count, TCC/firewall status, active display/virtual display state, active session codec/mode, rolling latency p50s (`docs/LATENCY.md`), last error, and log path.
   - Add a **Copy diagnostics** action in the Mac menu bar and Windows tray/HUD that copies the same block with IPs, hostnames, and key fingerprints redacted.
   - Add a root `SKILL.md` written cleanly for Glide covering verified release download (`SHA256SUMS` + `gh attestation verify`), permission setup, `status` triage, and troubleshooting—with an explicit safety rule that **an agent must never confirm a pairing SAS code on the user's behalf** (and without TailRemote's "ask user to star the repo" prompt).

2. **Benchmark Evidence: Run `rd-bench` + Complete Live Glass-to-Glass Run**
   - Run MIT-licensed `rd-bench` against Glide (`fast`, `hybrid`, and `sharp` modes) by recording the Windows viewer. Its `01 · Code` (red-on-blue 4:4:4 chroma + 1 px micro-grid) and `02 · UI` (static code next to scrolling logs) stages directly highlight Glide's hybrid 4:4:4 advantage.
   - Execute the unchecked live LAN glass-to-glass runbook in `docs/LATENCY.md` and `docs/ROADMAP.md` so Glide publishes real end-to-end numbers rather than offline-only benches.

3. **macOS Lock-Screen Remote Unlock (`SMAppService` LaunchDaemon)**
   - Glide currently pauses capture at the macOS lock screen. Design an opt-in, minimal root LaunchDaemon registered via `SMAppService` that handles **input injection only** (no networking, no video, no file access).
   - Expose a local Unix domain socket and authenticate connecting peers strictly via `LOCAL_PEERTOKEN` audit token + `SecCodeCopyGuestWithAttributes` against Glide's own Developer ID designated requirement (implemented clean-room from Apple Security/libproc documentation).
   - Gate on two prerequisites: (a) production Developer ID signing for a stable designated requirement, and (b) hardware verification of ScreenCaptureKit frame delivery on the macOS lock screen.

4. **UDP Motion Channel + Congestion Control (Keep Noise XX, Skip WebRTC)**
   - Do **not** adopt WebRTC or QUIC for Glide's native-to-native path: WebRTC forces DTLS/SDP instead of Noise XX + pinned keys and caps video at 4:2:0, while QUIC adds complexity without solving 4:4:4 or Noise cleanly.
   - Keep Glide's existing TCP Noise channel as the reliable control/sharp-layer plane (handshake, pairing, 4:4:4 sharp IDRs, keyframes, clipboard, files, USB/SSH).
   - Add an optional UDP datagram channel keyed from the Noise transport secrets (ChaCha20-Poly1305 per packet) for **4:2:0 motion deltas and pointer moves**, with tight NACK retransmit (<1 frame interval, else keyframe) and a delay-gradient bitrate controller evolved from `LinkBacklog` (`mac/Sources/GlideCore/VideoSendQueue.swift`).
   - Build a seeded UDP/TCP loss-and-jitter loopback proxy first so every congestion-control change is validated reproducibly (TailRemote's changelog shows congestion tuning in almost every release—budget for that iteration).
   - Also worth testing independently on the existing pipeline: a cheap 4:2:0 post-motion settle frame right before firing the heavier 4:4:4 sharp IDR.

5. **Native iPad Viewer (Over a Browser Viewer)**
   - A browser viewer would discard Glide's defining advantages (hybrid 4:4:4, Noise XX key pinning, raw input) and inherit every plain-HTTP LAN Secure Context compromise documented above.
   - If mobile/tablet reach becomes a priority, reuse `mac/Sources/GlideCore/` + the existing Swift viewer (`mac/Sources/glide-host/Viewer/`) with VideoToolbox decode to build a native iPadOS client instead.

### Already at Parity & Anti-Patterns Not to Copy

- **Already at parity:**
  - *Release signing, checksums, and provenance:* Glide's `.github/workflows/release.yml` already ships Apple notarization, SignPath/Azure Windows signing, `SHA256SUMS`, `actions/attest-build-provenance`, SHA-pinned actions, zero release caches, and a protected `release` approval environment (stricter than TailRemote's `external` Windows signing flow). Cheap polish worth adopting: unversioned `latest` download aliases and a GitHub step-summary binary size ledger.
  - *macOS virtual display:* Glide's `CGlideVirtualDisplay` + `docs/DISPLAY_MANAGEMENT.md` already beats TailRemote's fixed-60 Hz single-mode macOS virtual display.
- **Explicitly do NOT copy:**
  - **Running the entire Windows host as `NT AUTHORITY\SYSTEM`** (`windows/host/Service.cpp:85-111`): if Glide later supports Windows UAC / secure desktop (`docs/WINDOWS_HOST.md:70`), isolate a tiny `SYSTEM` input broker rather than elevating the HTTP/media/file-transfer process.
  - **Hand-rolling C networking/crypto to chase sub-1 MB binaries:** Glide's ~3 MB native packages are already tiny; Swift/Rust memory safety is far more valuable than shaving 2.5 MB by maintaining ~12 KLOC of hand-written C packet parsers.
  - **Plain-HTTP LAN signaling / token-as-cookie / unpinned Windows updaters / invoking `tailscale` from `/opt/homebrew`** (Glide already hardens `tailscale` discovery in `docs/TAILSCALE.md`).

---

## 3. Benchmark Claims Sanity Check

Because TailRemote code was not executed, all benchmark claims were audited statically against the TailRemote source tree, git history (`depth 50`), and the public `LewisOrton/remote-desktop-benchmark` repository.

### 1. `TailRTC` vs. Google `libwebrtc M158` (`README.md:129-155`, `tailrtc/README.md:37-50`)

**Assessment: Cannot be reproduced from the repository, and the `libwebrtc` baseline was not stock.**

- **Baseline deleted & headline scenarios missing from source:** `MediaTransportBackendKind` now only contains `.tailrtc` (`MediaTransportBackend.swift:4-6`). The `libwebrtc` sender (`LegacyM158/M158WebRTCBackend.swift`) was removed in commit `d123717` (2026-12-13). The cited commit `55cca6c` is not present in the inspected history, and **none** of the headline scenarios (`1440p120` HEVC, `4K60` HEVC, `1440p60` 20→4→15 Mbps step, `1440p60` H.264 Clean LAN) exist in `MediaTransportTests.swift` (whose pre-deletion impairment tests at `d123717^` ran `1280×720@30` with a `20→2→10` Mbps step).
- **Non-stock `libwebrtc` configuration:** In `d123717^:macos/Tests/MediaTransportTests/LegacyM158/M158WebRTCBackend.swift:11-22`, the `libwebrtc` arm ran with custom WebRTC field trials (altered screenshare probing, forced playout delay `0–50 ms`, Trendline window 60) and used TailRemote's custom `VideoToolboxEncoder` wrapper (`LegacyM158/VideoToolboxEncoder.swift:62-100`) with a screencast source and `scalingSettings() = nil` (disabling quality scaling so the encoder maintains resolution and drops frames).
- **Asymmetric measurement & harness artifact:** On loopback, `TailRTC` signals `playout-delay 0/0` (`tailrtc_media.c:90-123`) while the `libwebrtc` arm used `0–50 ms`. The reported **0.5 fps** for `libwebrtc` on `1440p60` H.264 Clean LAN is almost certainly a harness/integration artifact (likely initial frame dropping + maintain-resolution starting from 300 kbps with no scaler), not inherent `libwebrtc` performance. Latency also stopped at the in-process `libwebrtc` decoded-frame callback, not physical display scanout.
- **Internal inconsistencies:** DataChannel ordered delivery is reported as `26.9 ms vs. 30.3 ms` in `README.md:152` but `24.9 ms vs. 27.0 ms` in `tailrtc/README.md:47`. The "`-96%` binary footprint" line (`README.md:153`) compares a **compressed signed `.dmg` (0.49 MB)** against an **uncompressed `WebRTC.framework` (12.1 MiB)**.

### 2. "Benchmarked #1 Against 8 Major Remote Desktop Apps" (`README.md:45-55`)

**Assessment: Transparent visual-smoothness test, but narrow headline framing (no latency or 4:4:4 sharpness in the chart).**

- `LewisOrton/remote-desktop-benchmark` (`rd-bench`, MIT) is genuinely well-built: it stamps a CRC-8 barcode on a 22 s 4-stage visual workload (`Code`, `UI`, `3D`, `Texture`), publishes raw 40 Mbps recordings + `SHA256SUMS.txt` on R2, and checks in verbatim JSON analysis outputs.
- **Caveats:**
  - The README hero chart (`docs/assets/bench-apps-dark.svg`) plots **one** high-RTT WAN scenario (`240 ms` Tokyo→Belgium, 60 fps target) showing only delivered FPS and freeze count (`>200 ms`).
  - `rd-bench`'s own README explicitly states: **"Does not measure: Physical input-to-photon latency"**. Calling TailRemote "the fastest remote desktop" based on a 240 ms WAN frame-cadence test conflates WAN smoothness/pacing with interactive glass-to-glass latency.
  - Because the headline chart omits 4:4:4 chroma fidelity, a hybrid 4:4:4 tool like Glide isn't distinguished from 4:2:0-only streamers on the top-line graphic (though `rd-bench`'s `01 · Code` probe visibly exposes 4:2:0 blur).

### 3. `TailHTTP` Loopback Benchmarks (`README.md:157-192`)

**Assessment: Unreproducible from the repo; loopback hides a confirmed off-loopback bug.**

- None of the `FlyingFox`, `cpp-httplib`, or `libmicrohttpd` comparison harnesses are committed in the repo.
- Peak RAM wins (e.g., `8.3 MiB` vs. `267.8 MiB` on a 256 MiB upload) primarily reflect streaming to disk vs. full-body buffering rather than raw HTTP parser speed.
- Static inspection confirmed open issue #116 on v2.2.0: both macOS (`TailHTTP.swift:178, 557-569`) and Windows (`TailHTTP.cpp:241-258`) omit `TCP_NODELAY` and issue separate writes for HTTP headers and body (Linux sets `TCP_NODELAY` at `tailhttp.c:60-61`). Loopback benchmarks hide Nagle + delayed-ACK stalls on small signaling/API responses (Lewis noted a fix is on `dev` for v2.3.0).

### 4. Sub-0.5 MB Binary Size Claims (`README.md:69-73`)

**Assessment: Real, impressive engineering, with standard exclusions and minor unit drift.**

- Achieved legitimately via zero-framework OS APIs, `-Osize` / `/O1 /GL /LTCG`, stripped OS-crypto-backed mbedTLS (~325 KB), ~176 KB `TailRTC`, CELT-only `TailOpus`, AST-minified web assets, and a custom CRT-free LZMA+BCJ self-extracting Windows stub.
- **Minor discrepancy & exclusions:** `README.md` cites `0.52 MB` macOS / `0.49 MB` Windows while `CHANGELOG.md` v2.2.0 reports `541 KB` DMG / `512 KB` setup.exe (decimal vs. MiB rounding). Package sizes naturally exclude the user's browser (which serves as the viewer), OS frameworks/hardware codecs, the Windows virtual display driver (downloaded on demand), and Linux shared libraries + `wl-clipboard`/`curl`.

### What We Could Not Verify

- **Runtime performance & latency:** No TailRemote binaries or tests were built or executed (static-only security gate + this runner is Linux without Apple Silicon macOS or Windows RTX hardware). In particular, TailRemote's exact macOS sparse-frame encode penalty with `DataRateLimits` + clamped `duration` must be verified on an Apple Silicon Mac before filing Candidate 2.
- **Unpublished `dev` branch (v2.3.0):** Lewis Orton tracks active fixes on a private `dev` branch, so fixes announced in issues (#12, #112, #114–#116, #139, #143, #145) could not be inspected in `main` (`1337acd`).
- **Live browser behavior:** WebCodecs 4:4:4 rendering quality across specific GPUs and Chrome `requestVideoFrameCallback` field availability across platforms were verified from Chromium/WebKit specs and issue trackers rather than live browser runs.
