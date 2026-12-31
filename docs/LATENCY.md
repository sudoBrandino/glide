# Latency: instrumentation, ground truth, tuning

If a session feels slow, start here. The rest of this page describes how Glide measures latency, what was
measured so far and how to run the live test.

## When scrolling stutters or typing feels slow

1. Open **Picture → Stats overlay** on Windows or Linux (**Ctrl+Alt+Shift+H**), or
   **Controls → Stats Overlay** on Mac. Note your current settings so you can restore them.
2. Use one display. Scroll the same page for 10 seconds, stop, then type a few letters.
   Compare `fps`, `Mbps`, `rtt` and `decode` during motion and at rest. Low fps on a still
   desktop is normal. Note the video dimensions beside **UDP** or **TCP**.
3. Try one change below and repeat the test. Leave the window size alone unless you're
   testing fullscreen. Restore your settings if the delay persists or text looks worse.
   Glide remembers your bitrate choice.

`rtt` is the latest ping round trip. `Mbps` measures incoming traffic, so it can't tell you
how much bandwidth is free. Windows and Linux count video payload in that window. Mac counts
stream traffic, which can include sound and files.

On Windows and Linux, look for `enc`, `net` and `scan` on the main window's
[optional timing line](#where-the-numbers-show-up). If it's absent, use the basic stats.

| What you see | What to try |
|---|---|
| `rtt` climbs during scrolling, or `net` rises as more video arrives | Under **Picture → Video bitrate per display** (Mac **Controls → Video Bitrate**), try **Low latency** (6 Mbps per display). Motion may look softer. If that helps, try **Balanced** (20 Mbps) for more detail. |
| `rtt` stays high even at rest | Compare Wi-Fi with Ethernet if available. Check idle `rtt` on each before changing picture quality. |
| `fps` falls during motion while `decode` or `enc` rises | [Compare `decode` with the frame time](#is-decoding-too-slow). For a large picture, try **Stream resolution → Up to 1920 wide** under **Picture** or **Controls**. Check that the video dimensions actually shrink. Fewer pixels can ease work at both ends but soften small text. Linux offers this with hardware decoding. |
| `scan` rises while the other timings stay steady | On Windows, compare windowed and fullscreen (**F11**). Check whether the video size changed too. |

A dash means a measurement is unavailable. Medians can hide brief stalls. Neither ping nor
video timing measures the full delay from a keystroke to the visible result. See the
[picture quality guide](USER_GUIDE.md#choosing-between-responsiveness-and-detail) for other settings.

### Is decoding too slow?

Compare `decode` with the time each frame has, 1000 ÷ fps: 16.7 ms at 60 fps, 33.3 ms at 30.
Do this only while the picture keeps moving, at about 20 fps or more. On a still desktop few
frames arrive, and their decode times say nothing about motion. It matters which rate you use:

- **Measured rate:** `fps` in the stats overlay, **Actual** on iPhone and iPad. If `decode` stays close to
  or above this time, decoding takes about as long as the frames are apart.
- **Requested limit:** "up to … fps" on a Mac, **Requested** on iPhone and iPad. This tells you whether the
  device could keep up if the host sent that many frames. The host may send fewer, which leaves
  more time for each. Windows and Linux don't show the limit.

On Windows and Linux, the overlay adds `decoder 93% busy` after `rtt` while the picture keeps moving and
decoding takes more than 90% of the time. They decode one frame after the other, so `decode` stays
at or below the time each frame has, even when the decoder can't keep up.

If decoding is slow, try a smaller stream resolution. On a Mac you can also lower **Controls → Frame Rate**.
iPhone and iPad have both under **Settings → Quality and sound**, for new sessions. A high number doesn't prove
that frames were dropped: decoding one frame can overlap the next.

## Summary of results

The Mac encoder tests used an M3 Pro. The offscreen Windows viewer tests used an RTX 5070 Ti.

**Encode time on the host:** base layer, HEVC 4:2:0, **normal rate control (the default)**.
The host's low-latency rate control (`GLIDE_LL=1`) is separate from the viewer's **Low latency**
bitrate preset. Offline at 2560×1440 this encoder option was about 3.5 ms
slower and produced a softer picture (see the [offline encoder tests](#encoder-hypothesis-c-and-a-new-finding)).

| Output | Continuous motion (≥ 20 fps) | Isolated frame after idle (≤ 5 fps), e.g. one keystroke |
|---|---|---|
| 2560×1440 | ~10.5 ms | ~11 ms with frame-counter PTS (default); ~20 ms with the old wall-clock PTS |
| 3840×2160 | ~22 ms | ~24 ms (one change every 100 ms) |

With two frames in flight (the default), capture → encoded at 3840×2160 and
60 fps is about 24 ms p50 and keeps up with 60 fps of full-screen motion. At a target of
120 fps, the [offline capture-size test](#capture-size-frames-in-flight-and-frame-rate)
reached about 120 fps at 1080p, 112 at 1440p and 90 at 4K.

The encoder PTS is now a frame counter at the nominal rate. With wall-clock timestamps,
VideoToolbox's real-time mode paced itself by the gap since the previous frame, so the first
frame after an idle period took about 9 ms longer at the same size. `GLIDE_PTS=wallclock`
restores the old behavior for A/B tests. The 2560×1440 figures were measured offline with
synthetic text; the live LAN run is still pending.

The 4:4:4 sharp IDR costs about 25–40 ms of encoder time at 4K. It is only sent once the screen
settles, and at most once per interval while small areas such as a clock or spinner keep changing.
The pixel diff runs in parallel with the hardware encode.

**Capture → decoded, same-Mac loopback (`glide-probe`), 2560×1440 @ 60 Hz** (earlier
measurements, before the PTS change):

| Config | p50 / p95 |
|---|---|
| HEVC 4:2:0, normal RC, 1 frame in flight (default) | 12.4 / 37.5 ms |
| HEVC 4:2:0, low-latency RC (`GLIDE_LL=1`) | 14.8 / 21.9 ms |
| H.264 low-latency | 14.5 / 22.0 ms |
| HEVC 4:4:4 every frame ("sharp" mode) | 27.7 / 42.5 ms |
| any config, 2 frames in flight, low-latency RC | +10–20 ms (queueing); with normal RC two in flight is faster (see above) |

The live LAN glass-to-glass run is still pending. The [offline results](#offline-evidence)
cover individual stages and a mock stream without screen scan-out.

## What is measured

When the viewer requests timing, the Mac host sends its timestamps for the main stream in
[`FrameTiming` messages](PROTOCOL.md#34-latency-instrumentation-v14) (0x81).
The viewer adds its own stamps and joins the two sets by `frame_id`. Host times are
converted to viewer time with the Ping/Pong clock estimate (see [Clock sync](#clock-sync)).

| Stage | From → to | Clock | Where it is stamped |
|---|---|---|---|
| `cap_to_callback` | SCK frame PTS → our capture callback runs | host | `VideoPipeline.stream(_:didOutputSampleBuffer:)` |
| `callback_to_submit` | callback → frame handed to the encoder (encoder busy, backpressure) | host | `VideoPipeline.pump()` |
| `encode` | encoder submit → VideoToolbox output callback | host | `VideoPipeline.pump()` callback |
| `host` | capture → encoded (sum of the three above) | host | — |
| `encoded_to_sent` | encoded → network stack accepted the whole record | host | `Session` (`send` completion) |
| `network` | host enqueued → viewer received and decrypted the record | synced | viewer receive thread |
| `queue` | received → decode start (render thread busy, batching) | viewer | render thread |
| `decode` | decode start → decoded (CPU side, GPU work may still be queued) | viewer | render thread |
| `render` | decoded → `Present()` call (canvas update, frame-latency wait) | viewer | render thread |
| `scanout` | `Present()` → the vblank at which that present reached the screen | viewer | DXGI frame statistics |
| `total` | capture → scan-out (capture → `Present()` when scan-out is unknown) | synced | — |

Notes:
- **Capture time.** The capture time is ScreenCaptureKit's presentation timestamp, which is the
  host clock (`CLOCK_UPTIME_RAW`, the same clock as `mach_absolute_time` and
  `CACurrentMediaTime`). It is the time the WindowServer composited the frame. The time between an
  app drawing something and that composite isn't in `total`. The test pattern measures it (see
  [Glass-to-glass ground truth](#glass-to-glass-ground-truth)).
- **Scan-out time.** `scanout` comes from `IDXGISwapChain::GetFrameStatistics`. The vblank time
  of present *P* is `SyncQPCTime + (PresentRefreshCount − SyncRefreshCount) × period`, taken when
  the statistics report `PresentCount == P` (the same counter as `GetLastPresentCount`). The
  refresh period is measured from successive statistics samples, with the monitor's nominal rate
  as a fallback. A present that DXGI never reports, because a newer present replaced it within
  the same refresh, is finalized after 300 ms without a scan-out time and counted in
  `presents_not_shown`. The vblank time is the top of the screen. A pixel at row *y* is scanned
  out `y / height × period` later; the test pattern sits at the top.
- **Excluded frames.** Refresh frames (flag bit1) are excluded, as before. Sharp-layer frames
  are kept in the full report but left out of the HUD window.
- **No offscreen scan-out.** In session 0 or offscreen there is no swap chain, so there is no
  scan-out time. `total` then ends at `Present()`.

### Clock sync

`net::ClockSync` changed from "the all-time lowest-RTT sample" to a **sliding-window minimum-RTT
estimate with drift tracking**:

- The viewer pings at 2 Hz (it sent 1 Hz before), plus 8 pings 50 ms apart right after connecting.
- The window is 30 s, split into 5 s buckets, and only each bucket's fastest exchange is used.
  Queueing only ever adds delay, so the fastest exchanges carry the least asymmetry. The error
  bound is ± min RTT / 2.
- Once at least four bucket minima span 20 s or more, a least-squares line through them tracks
  the drift between the two crystals. A bucket whose best exchange was still slow is dropped from
  the fit, and a slope beyond ±100 ppm counts as noise. When no fit is possible, the estimate
  anchors on the best recent exchange and keeps the last fitted drift.
- The old estimator never updated its best sample, so it drifted without bound. At 40 ppm, it
  was 2.4 ms off after one minute and 144 ms off after an hour.
- The unit test `clock_sync_tracks_drift_with_sliding_window` simulates a host clock 7 s ahead
  that runs 40 ppm fast or 25 ppm slow, with 0–2 ms random queueing on each leg, over four random
  seeds. The estimate stays within 100 µs, and the drift estimate is within 5 ppm.
- Measured Mac ↔ PC through an SSH tunnel: min RTT 3.2–3.4 ms and drift 4.7 ppm over a 30 s
  fit, and 37 ppm on another run while the fit still used a 10 s span. That noise led to the
  stricter fit rules above. The tunnel adds RTT and jitter. The real LAN RTT is lower, so the
  error bound there is tighter.

## Where the numbers show up

**Windows and Linux viewers.** When the host sends frame timings, the main window's
stats overlay shows the median (p50) for each stage over the last two seconds.

```
lat p50  enc 10.2  net 1.3  dec 0.2  scan 6.9  glass 21.6 ms
```

- `enc` is capture → encoded (host).
- `net` estimates the time from enqueue to receipt of the whole frame, including transfer time.
- `dec` is median decode time. The separate `decode` beside fps is an average. On Windows
  the GPU may still be working when this timer stops.
- `scan` is the time from submitting the picture to reported display (DXGI on Windows,
  Wayland presentation feedback on Linux).
- `glass` estimates capture → scan-out when most samples have display timestamps. Otherwise
  `→present` ends at submission. Glide calculates the total per frame. The stage medians
  needn't add up to that total.

In Windows latency test mode, a second line shows the test pattern measurement.

**Viewer → host.** The Windows and Linux viewers ask for per-frame timing (`LatencyEnable`) only while
the stats overlay or the Windows latency test is on, and turns it off again when both are off, so the host doesn't
send a second record per video frame for nobody. While timing is on, every 2 s it sends a
`LatencyReport` (0x82) with its p50s; when timing stops it sends one report with every field
`0xFFFFFFFF` (not measured):

- The host log has a line every 60 s:
  `latency: capture->callback p50 … p95 …, callback->encode …, encode p50 … p95 …; viewer n=… p50 ms: host … net … queue … decode … render … scanout … total(glass) …`.
- In the menu bar, **Connection Details** shows `Latency: capture→callback 4.2 · encode 10.4 · glass ~27 ms`. The
  `glass` part is there only while the viewer's HUD or latency test is on.

**`glide-client --bench N`.** The JSON gains a `latency` object:

- `host_timing`
- `breakdown`, with a distribution (`n`, `p5`, `p50`, `p95`, `max`, `mean`) for every stage
- `clock`: `min_rtt_ms`, `drift_ppm`, `window_samples`

Bench frames finish at "decoded" (the bench decoder waits for GPU completion).

**`glide-probe`.** On the Mac, over loopback, the probe sends `LatencyEnable` and prints the
host's per-stage p50/p95, including the network stage, which is exact because both ends share a
clock. With `--pattern`, it also reads the test pattern back from its own decoded frames:
pattern clock → decoded on the same Mac.

## Glass-to-glass ground truth

The breakdown is only as good as its instrumentation. The latency test checks it against a
measurement that doesn't depend on it.

1. **Draw the clock on the host.** A test pattern draws the host clock into the picture as a
   machine-readable block code: `glide-probe --pattern-only` on the Mac, or
   `mock_host.py --latency-pattern` offline.
2. **Read it back on the viewer.** In latency test mode (`--latency-test`,
   `GLIDE_LATENCY_TEST=1`, or **Ctrl+Alt+Shift+L**), the viewer copies the pattern's region of the
   decoded canvas into a staging texture after each present that showed new frames:
   - It first does a full-canvas search, at most twice a second until the pattern is found.
     After that it reads a 60×3-cell strip.
   - It maps the strip a few milliseconds later without stalling the render thread.
   - It decodes the clock value and records the **first present that showed each value**:
     pattern clock → `Present()` call, and pattern clock → vblank.
3. **Report.** When the test is switched off, or the viewer exits, the viewer writes a JSON
   report with distributions of every stage plus `ground_truth`:
   - `to_present`
   - `to_scanout`
   - `minus_instrumented_to_present`: the ground truth minus the instrumentation's
     capture → present for the same present

   The report goes to `%TEMP%\glide-latency-<unix time>.json`, or to `GLIDE_LATENCY_OUT`.

**Block code.** The layout is shared by `windows/src/blockcode.rs`,
`mac/Sources/GlideCore/BlockCode.swift` and `tools/mock_host.py`:

- **Cells.** One row of 56 square cells, white = 1 and black = 0, on a black quiet zone at
  least 2 cells wide:
  - 8-bit sync `10110010`
  - 32-bit `value` (MSB first)
  - 4-bit `kind`
  - 4-bit `counter`
  - CRC-8/SMBUS (poly 0x07, init 0) over `[value big-endian, kind << 4 | counter]`
- **Size.** The pattern is 60 × 4 cells: a black row, a code strip 2 cells tall, and another
  black row. Glide-probe uses 8-pt cells (480 × 32 pt).
- **Value.** `value` holds the low 32 bits of a host time in µs. The viewer restores the high
  bits from its own clock estimate.
- **Finding it.** The decoder finds the sync by run lengths, so the pattern can be anywhere on
  screen. It handles cell sizes from 2.5 to 64 px and survives blur and noise.
- **Reference vector.** Value `0x12345678`, kind 1, counter 5 encodes as
  `10110010000100100011010001010110011110000001010100111111`. All three implementations test
  this vector.

**Kinds and what they measure:**

| `kind` | value = | ground truth measures | expected vs. instrumented `total` |
|---|---|---|---|
| 1 `target` (default) | `CADisplayLink.targetTimestamp`: when the frame is due on the host display | display → viewer screen | ≈ 0 if the SCK PTS is the composite time (checks the capture timestamp itself) |
| 0 `draw` (`--pattern-kind draw`) | the time the app drew | app draw → viewer screen | + compositor wait, 0–16.7 ms at 60 Hz (hypothesis b) |
| 2 `frame` | the mock host's frame generation time, the same instant as `capture_time_us` | mock "capture" → viewer | exactly 0: checks the frame-id join and the clock conversion |

## Offline evidence

These runs used only the mock host and offline tools, without a live capture session.

### Viewer pipeline and ground-truth reader

The setup:

- `tools/mock_host.py --latency-pattern` ran on the Mac. It live-encodes the block-code pattern
  with x265 in `ultrafast`/`zerolatency` mode, in software, at 60 fps.
- `glide-client.exe` ran on a Windows PC from a scratch folder in session 0, through `ssh -R`.
- The PC decodes on an NVIDIA RTX 50-series GPU through the Media Foundation HEVC hardware decoder.
- The SSH tunnel adds about 3 ms of RTT, so `network` here is tunnel time, not LAN time.
- Session 0 has no swap chain, so these runs are offscreen and there is no scan-out time.

| Run | capture → encoded (x265 sw) | network | queue | decode (CPU side) | render | capture → present p50 / p95 | ground truth → present p50 / p95 (n) | ground truth − instrumented |
|---|---|---|---|---|---|---|---|---|
| GUI `--latency-test`, 1280×720, 25 s | 10.2 | 1.46 | 0.01 | 0.18 | 0.01 | 11.9 / 13.2 | 11.9 / 13.0 (1458 of 1466 frames) | p5/p50/p95 = 0.0 / 0.0 / 0.0 |
| GUI `--latency-test`, 2560×1440, 30 s | 15.7 | 1.38 | 0.01 | 0.18 | 0.01 | 17.5 / 28.8 | 17.5 / 28.2 (1751 of 1762 frames) | 0.0 / 0.0 / 0.0 |
| `--bench 10`, 1280×720 (decoder waits for the GPU) | 9.3 | 1.38 | 0.01 | 1.38 | — | capture → decoded 12.2 / 15.2 | — | — |

All values are p50 in ms unless noted.

- **The pipeline is verified.** Ground truth equals the instrumentation for every frame. This
  confirms the frame-id join, the `FrameTiming` transport, the clock conversion, the
  readback → decode path on a real GPU canvas, and "first present showing the value"
  de-duplication.
- **The reader is reliable.** The pattern is found within about 0.5 s of the first frame, and
  more than 99% of the presents yield a code.
- **CPU decode time is not GPU decode time.** The viewer's `decode` stage is about 0.2 ms
  because Media Foundation returns before the GPU finishes. The bench decoder waits for GPU
  completion, which takes about 1.4 ms at 720p. With a swap chain, the GPU time ends up inside
  `scanout`.

### Encoder (hypothesis c), and a new finding

`glide-host --encode-bench 3` measures encode time offline:

- It feeds synthetic 2560×1440 text frames (NV12, like the SCK base stream) through the host's
  own `VideoEncoder`.
- Settings: HEVC 4:2:0, 44 Mbps auto bitrate, one frame in flight, M3 Pro.
- It never touches ScreenCaptureKit or the network.
- Values are from three runs.

| Scenario | Normal RC: encode p50 / p95 (ms) | Low-latency RC: encode p50 / p95 (ms) |
|---|---|---|
| Full-screen text scroll @ 60 fps | 10.4–10.6 / 11.5 (20 KB/frame) | 13.7–14.1 / 14.6 (3.7 KB/frame) |
| Typing (one cell changes) @ 60 fps | 10.4–10.5 / 11.7 (17 KB/frame) | 14.0–14.3 / 14.6 (0.7 KB/frame) |
| Isolated frames @ 20 fps | 10.3–11.2 / 11.2–13.1 | 13.3–14.5 / 13.5–16.4 |
| Isolated frames @ 5 fps | **19.4–21.5** / 19.8–22.2 | 15.0–17.8 / 16.4–22.7 |
| Isolated frames @ 2 fps | **18.8–21.3** / 19.3–22.9 | 15.2–19.0 / 16.5–21.1 |
| @ 2 fps, **PTS spaced 1/60 s** (frame counter) | **11.2–11.6** / 13.7–14.2 (45.0 KB, vs 44.5 KB with wall-clock PTS) | — |
| @ 2 fps, `RealTime = false` | 12.3–13.1 / 13.5–14.2 | — |
| @ 2 fps + a tiny 256×256 session encoding at 30 or 60 Hz ("keep warm") | 18.8–21.6 (no effect) | — |

**Low-latency rate control loses.** At 2560×1440 it is about 3.5 ms *slower* than normal RC at
60 fps and spends 5–25× fewer bits, so the picture is softer. When frames are sparse it beats
wall-clock normal RC, but it never beats normal RC with counter PTS. Keep normal RC as the
default.

- `Encoder.swift` already defaults to normal RC (`GLIDE_LL=1` opts in). The README table
  said "low-latency RC … (default)"; that row predated the switch and has been corrected.

**New finding: sparse frames encode about 9 ms slower.**

- Interactive use is bursty: one keystroke produces one frame after an idle period. With the
  wall-clock PTS the host used, such an isolated frame takes about 20 ms to encode instead of
  about 10.5 ms.
- This matches the live host log, which reported encode p50 17.0–17.9 ms while sending
  0.4–14 fps.
- It is not media-engine clocking: a parallel keep-warm session doesn't help. VideoToolbox's
  real-time mode paces itself by PTS gaps.
- Spacing the PTS as if the frames were consecutive brings the frame back to about 11 ms, with
  the same bits per frame.
- **Change made:** `VideoPipeline` now uses a frame-counter PTS at the nominal rate for both
  encoders. The PTS isn't used for anything else. `GLIDE_PTS=wallclock` restores the old
  behavior for an A/B test. Expected effect on the first frame after idle: about −8 to −9 ms.
  Confirm it in the live run (runbook step 4).

### Capture size, frames in flight and frame rate

`glide-host --encode-bench 4 --matrix` (LatencyBench.swift) measures what the viewer waits for on
the host, per capture size:

- A timer stands in for ScreenCaptureKit and delivers a new frame every 1/fps: a full-screen text
  scroll, the worst case for a desktop. Frames are rendered at 3840×2160 (a 1920×1080@2x
  desktop, 26 px text) and scaled to each size, as SCK's `scalesToFit` does for a width cap.
- The pump schedules them like `VideoPipeline.pump()`: latest frame wins, at most *in-flight*
  frames inside VideoToolbox. Same `VideoEncoder`, same auto bitrate, frame-counter PTS.
- *encode* is submit → output; *capture → encoded* adds the wait behind a busy encoder;
  *skipped* counts captures replaced before the encoder took them. *order* checks that outputs
  come back in submit order.
- Options: `--sizes`, `--fps`, `--inflight`, `--ll off,on`, `--chroma 444`, `--sparse-hz`,
  `--json PATH`. It never captures or touches the network. The hardware encoder is shared with a
  running host, so run it while no viewer is connected.

M3 Pro, HEVC 4:2:0 (fast mode), normal rate control unless noted, 4 s per run:

| Capture | fps | in flight | LL RC | encode p50 / p95 ms | capture → encoded p50 / p95 ms | achieved fps | skipped |
|---|---|---|---|---|---|---|---|
| 3840×2160 | 60 | 1 | off | 22.0 / 28.7 | 30.8 / 39.1 | 44.0 | 64 of 241 |
| 3840×2160 | 60 | 1 | on | 31.0 / 32.0 | 39.9 / 47.7 | 32.0 | 111 of 241 |
| 3840×2160 | 60 | **2** | off | 23.5 / 28.6 | **23.6 / 28.8** | **60.0** | 0 of 241 |
| 3840×2160 | 60 | 2 | on | 57.7 / 58.9 | 64.6 / 73.2 | 35.2 | 99 of 241 |
| 3840×2160 | 120 | 1 | off | 19.2 / 25.5 | 22.8 / 29.8 | 51.5 | 273 of 480 |
| 3840×2160 | 120 | 2 | off | 20.5 / 28.1 | 25.4 / 33.1 | 90.2 | 117 of 480 |
| 3840×2160 | 120 | 2 | on | 56.6 / 58.9 | 59.7 / 66.2 | 35.5 | 336 of 481 |
| 2560×1440 | 60 | 1 | off | 12.7 / 21.3 | 12.8 / 35.2 | 55.2 | 17 of 240 |
| 2560×1440 | 60 | 2 | off | 13.1 / 22.9 | 13.2 / 23.1 | 60.0 | 0 of 241 |
| 2560×1440 | 60 | 2 | on | 15.9 / 17.8 | 16.0 / 17.9 | 60.0 | 0 of 240 |
| 2560×1440 | 120 | 1 | off | 12.0 / 14.4 | 16.3 / 21.3 | 81.2 | 154 of 481 |
| 2560×1440 | 120 | **2** | off | 12.2 / 23.5 | **12.4 / 27.1** | **112.0** | 31 of 481 |
| 2560×1440 | 120 | 2 | on | 31.2 / 32.4 | 35.3 / 39.7 | 63.8 | 224 of 481 |
| 1920×1080 | 60 | 1 | off | 9.6 / 15.5 | 9.7 / 15.7 | 60.2 | 0 of 241 |
| 1920×1080 | 60 | 2 | off | 8.9 / 15.4 | 9.0 / 15.5 | 60.0 | 0 of 240 |
| 1920×1080 | 120 | 1 | off | 8.9 / 15.4 | 13.8 / 21.0 | 98.5 | 85 of 480 |
| 1920×1080 | 120 | **2** | off | 9.2 / 15.3 | **9.3 / 15.3** | **119.8** | 0 of 480 |
| 1920×1080 | 120 | 2 | on | 20.1 / 21.6 | 24.0 / 28.4 | 100.0 | 79 of 481 |

Sharp mode (HEVC 4:4:4, `--chroma 444`) behaves the same: at 3840×2160 and 60 fps, two in flight
take capture → encoded from 33.1 / 41.5 to 24.3 / 29.7 ms and 40 to 60 fps. Isolated frames
(typing, one change every 100 ms) encode in 23.9 ms at 3840×2160, 13.7 ms at 2560×1440 and 9.4 ms
at 1920×1080 with normal RC, and 30.5 / 18.5 / 13.0 ms with low-latency RC. Every run kept the
output order. Three frames in flight measured no better than two at 60 fps and worse at 4K120
(encode p50 30.5 ms).

What changed because of it:

- **Two frames in flight** (`GLIDE_INFLIGHT`, 1–4). VideoToolbox pipelines them: at 4K the next
  frame no longer waits for the previous one, which takes 7 ms off capture → encoded and lets
  60 fps through. The older "+10–20 ms with two in flight" was measured with low-latency RC,
  which still does that (57 ms).
- **Normal rate control stays the default.** Low-latency RC was slower at every size, sparse or
  continuous, and two to three times slower when pipelined. `GLIDE_LL=1` still opts in.
- **120 fps cap** (`--fps` / `GLIDE_FPS`; the viewer's refresh rate caps it further). With two
  in flight, the test reached about 120 fps at 1080p, 112 at 1440p and 90 at native 4K.
- **Fast and hybrid modes lower the frame rate, then the capture width, while the encoder can't
  keep up** (`CaptureSizeGovernor`): more than 15% of captures skipped during sustained motion,
  two 1 s windows in a row, takes one step. Above 60 fps the first step is 60 fps at the same
  width; only when that still falls behind does the width step to 2560 (then 1920). At 4K120 that
  is 24% skipped; 4K60 keeps up (0 skipped), so a 4K screen stays sharp at 60 fps instead of
  dropping to 2560 at 120 fps (the 0.9.0 behavior, which a live session on 2026-12-20 hit 9 s in).
  A live hybrid session at 4K (2026-12-18) skipped 32% of 102 captured fps at a 28 ms encode p50
  while hybrid was exempt. After 5 s without a captured frame, try the higher rate once more.
  If it falls behind twice, hold 60 fps for this session at this display, uncapped size and
  requested rate. A long pause says little about sustained throughput. Stillness always restores
  the width, waiting 20 s and then 60 s after repeated overloads within a minute of recovery.
  Rate changes update the running ScreenCaptureKit stream and base encoder. Audio, the sharp
  layer and the UDP epoch continue. A failed update or a size change restarts capture.
  Sharp mode keeps the native size and rate.
  `GLIDE_ADAPTIVE_WIDTH=0` turns it off.

### H.264 on the processor

A Mac without a video encoder in its graphics hardware, such as a virtual one, encodes H.264 on the
processor. That encoder keeps pictures back: the first one came out after 10 went in on GitHub's virtual
Intel Mac, and after 14 on an M3 Pro, whatever VideoToolbox setting we tried (`glide-host --encode-bench
--held`). It refuses `MaxFrameDelayCount`, and low-latency rate control doesn't exist there. Only the
Baseline profile keeps none. So Glide asks for each picture right away (`VTCompressionSessionCompleteFrames`),
on a queue of its own and one at a time; then the first one comes out after 1.

Time per picture, p50, on an M3 Pro's processor, full-screen text scrolling at 60 fps:

| Size | High (used) | Baseline | Pictures a second with High |
|---|---|---|---|
| 1280×720 | 5.2 ms | 4.6 ms | 60 |
| 1920×1080 | 15.5 ms | 10.8 ms | 60 |
| 2560×1440 | 17.7 ms | | 50 |
| 3840×2160 | 47.2 ms | | 19 |

Baseline's pictures were about 23% larger at 1920×1080. There the capture is at most 1920 px wide; if that is
still too much, it goes to 30 fps, then to 1280 px. An Intel Mac's processor is slower, and none was measured:
`glide-host --encode-bench 2 --matrix --h264 --processor --sizes 1920x1080,1280x720 --inflight 1 --ll off` does it.

### A Windows PC with an NVIDIA card

Made-up pictures of colored text, scrolling, on an RTX 5070 Ti (driver 621.47) with nothing else running.
Milliseconds from the captured picture to its encoded data, median / 95th percentile
(`cargo test --release --lib measure_hybrid -- --ignored --nocapture`):

| | Fast mode | Hybrid mode, while it moves | One sharp picture | Sharp mode |
|---|---|---|---|---|
| 2560×1440, 60 Hz | 3.8 / 4.1 | 3.8 / 3.9 | 11.8 / 12.2 | 7.0 / 7.2 |
| 2560×1440, 120 Hz | 3.7 / 3.9 | 3.8 / 3.9 | 11.5 / 11.8 | 4.1 / 5.3 |
| 3840×2160, 60 Hz | 4.1 / 4.3 | 4.1 / 4.3 | 16.4 / 17.6 | 6.6 / 9.1 |
| 3840×2160, 120 Hz | 4.1 / 4.3 | 4.1 / 4.4 | 16.6 / 17.8 | 5.6 / 7.4 |

At 60 Hz the card runs at a lower clock, so single pictures can take longer than at 120 Hz. The time of a sharp
picture includes 3 to 5 ms to open its encoder, which is closed again right after: graphics cards for consumers have
a limited number of encoder sessions, and other displays and programs need them too. A change that comes in that
moment waits until the sharp picture is done.

What a game loses next to it (`measure_game`: a program that keeps the card at 100 %, compared with itself right
before and after each run): 1 to 4 % in fast mode and in hybrid mode, with no difference between the two beyond the
noise of about 2 %. Sharp mode costs the same, except 7 % at 3840×2160 and 120 Hz. Capturing the screen isn't part of
these numbers.

#### Windows Fast mode after scrolling

On Windows with an NVIDIA card, run `cargo test --release --lib measure_fast_refresh -- --ignored --nocapture`
from `windows/`. The test scrolls colored text for 43 pictures at 1920×1080 with the encoder set to
60 fps and 8 Mbps. It compares decoded brightness with the last NV12 input. Higher PSNR means less
error. In this example from an RTX 5070 Ti, the byte counts cover only the extra encoded data.

| Codec | At rest, before refresh | After 2 refreshes | After 10 refreshes | Extra bytes for all 10 |
|---|---:|---:|---:|---:|
| H.264 | 24.13 dB | 24.20 dB | 27.10 dB | 60,695 |
| HEVC | 24.76 dB | 24.79 dB | 28.43 dB | 64,917 |

The first two repeats barely changed the picture here. Fast mode allows up to ten after
120 ms of quiet following motion. New captures take priority, and the host skips refreshes
while the sender is backed up. The rate controller and the desktop content affect the gain.

### Backlog after a display change

A live session (4K fast mode, link around 20 Mbps) logged `net 3920 ms` after a monitor left the
mirror: three re-captures, four full 4K keyframes, and `skipped busy 16 / net 11`. The host
stopped encoding only once 6 MiB sat in the channel, and the kernel's socket buffer held more
behind that. Four changes:

1. **Backlog by delay, not bytes.** Encoded frames wait unsealed in the session's
   `VideoSendQueue` and go to the channel while it keeps up. New frames aren't encoded while a
   video record the network stack hasn't taken is older than 50 ms, or while the bytes on their
   way (queue, channel and the socket's unacknowledged bytes, `availableSendBuffer`) exceed
   100 ms at the link's measured drain rate (`LinkBacklog`, at least 128 KiB). The 6 MiB limit
   remains for the channel as a whole (files, clipboard).
2. **Stale frames dropped.** A base keyframe drops the frames still queued before it, and a
   capture restart drops all of them before the new `VideoConfig` goes out.
3. **One keyframe per request.** A viewer's `RequestKeyframe` is ignored while a keyframe is
   pending in the encoder, being encoded, queued, or not yet taken by the network stack. The
   viewer can't have received it yet, so it answers the request.
4. **No re-capture when nothing changed.** On a display reconfiguration the host compares what
   it captures (display, mode in points and pixels, capture size) with what a new capture would
   get, and only re-captures on a difference. In the logged session all three were the same.
   `GLIDE_RECAPTURE_ALWAYS=1` restores the old behavior.

`glide-host --encode-bench 6 --send-sim [--link-mbps N]` replays the send path over loopback TCP
to a reader held to N Mbps with a small receive buffer, so the backlog builds on the sending side
as it does behind a slow link. It sends 60 fps of 60 KB deltas, which is more than 20 Mbps
carries, with three re-captures (1 MB keyframes) at 2.0, 2.4 and 2.8 s and a viewer keyframe
request at 2.5 s. Enqueue → received, measured on one clock:

| Link | Send path | frames sent | keyframes | p50 / p95 / max ms | t 2–5 s p50 / max ms |
|---|---|---|---|---|---|
| 20 Mbps | old (< 6 MiB in the channel) | 296 | 4 | 1318 / 2636 / 2755 | 1296 / 2328 |
| 20 Mbps | age gate only | 209 | 3 | 168 / 516 / 548 | 173 / 548 |
| 20 Mbps | **new** (age gate + socket backlog) | 209 | 3 | **164 / 196 / 515** | **168 / 515** |
| 50 Mbps | old | 360 | 4 | 9 / 221 / 292 | 9 / 292 |
| 50 Mbps | **new** | 343 | 3 | **9 / 31 / 169** | **9 / 169** |

The loopback reader can't reproduce a link that buffers a lot (bufferbloat), which is where the
socket-backlog part matters. The remaining ~0.5 s maximum at 20 Mbps is a 1 MB keyframe, which
takes 0.4 s on that link, behind the frames already on their way. Skipping needless re-captures
(change 4) avoids most of those keyframes; the sim re-captures every time, so it doesn't show
that part.

## Tuning hypotheses

| # | Hypothesis | Offline status | How to settle it live |
|---|---|---|---|
| a | SCK `queueDepth` (5) and `minimumFrameInterval` (1/fps) inflate capture → callback | **Needs a live run**: only one SCK capture can run at a time. New knobs: `GLIDE_SCK_QUEUE_DEPTH=N` (1–8) and `GLIDE_SCK_INTERVAL=native` (no cap). | Compare `latency: capture->callback p50/p95` in the host log, and the HUD `enc`, at queue depth 3, 5 and 8, and with the native interval. Expectation: the callback runs right away (latest-frame-wins never blocks the queue), so depth should barely matter. The interval matters only if the display runs faster than `fps`. |
| b | The 60 Hz virtual display adds an average of about 8.3 ms of compositor wait | Measured offline: the BetterDisplay virtual screen on the test Mac offered **only 60 Hz** modes (`CGDisplayCopyAllDisplayModes`). The refresh-rate list is configurable in BetterDisplay's virtual screen settings, so 120 Hz is likely possible. **Needs a live run.** | A change at a random time waits uniformly 0–16.7 ms (mean 8.3) for the next composite at 60 Hz, and 0–8.3 ms (mean 4.2) at 120 Hz. Measure ground truth with `--pattern-kind draw --pattern-hz 5` at 60 and at 120 Hz, with the host at 120 fps (the default since the host fps cap went to 120; `GLIDE_FPS=60` for the 60 Hz run). Expect about −4 ms on average. At 120 fps of continuous motion, one frame in flight capped 2560×1440 at about 82 fps; two in flight reach about 110 (see [Capture size, frames in flight and frame rate](#capture-size-frames-in-flight-and-frame-rate)). |
| c | Encoder settings at 2560×1440 | **Measured offline** (table above): normal RC is about 10.5 ms and low-latency RC about 14 ms. Isolated frames cost about 20 ms with wall-clock PTS and about 11 ms with counter PTS, which is now the default. | Live A/B of `GLIDE_PTS=wallclock` against the default, using `--pattern-hz 2` (isolated frames). The host log's `encode p50` and the viewer `enc` should drop by about 8 ms. Optionally try `GLIDE_LL=1`. |
| d | Viewer present path: waitable swap chain with max frame latency 1, and `ALLOW_TEARING` (`GLIDE_TEARING=1`) in fullscreen | Instrumented, but **needs a live run**: present statistics need a real swap chain on the interactive desktop. The session-0 test viewer has none. | The HUD `scan` and the report's `present_to_scanout`, in three configurations: windowed, fullscreen (F11), and fullscreen with `GLIDE_TEARING=1`. Expectations at 144 Hz (6.94 ms period): **windowed, DWM-composed**: wait for the next composition (0–6.9 ms, mean 3.5) plus one frame, so about 10 ms. **Fullscreen with independent flip**: about 3.5 ms (half a period). **With tearing**: about 0–1 ms. With G-SYNC/VRR in independent flip, expect about 0 ms. Check `refresh_hz_measured` in the report. |

## Live glass-to-glass runbook

Every host restart drops the viewer for about 2 s; the viewer reconnects on its own.

### 0. Build and install

1. Build and install the host:

   ```sh
   cd mac && swift build -c release --build-system native && .build/release/glide-selftest ../docs/test-vectors.json
   cd .. && tools/make-host-app.sh && tools/install-host.sh
   ```

   `install-host.sh` restarts the LaunchAgent.
2. Build the viewer (`cargo build --release --locked --target x86_64-pc-windows-gnu`).
3. Copy the viewer to the PC. Keep the same path as before (for example
   `%USERPROFILE%\glide\glide-client.exe`; `tools/deploy-viewer.sh` does this) so an existing
   firewall rule keeps applying, then restart the viewer.

### 1. Instrumentation sanity check (no pattern)

1. Press **Ctrl+Alt+Shift+H** and move a window around for about 10 s. The HUD shows
   `lat p50  enc …  net …  dec …  scan …  glass … ms`.
2. On the Mac, the host log should show the viewer's report:

   ```sh
   grep 'latency:' ~/Library/Logs/glide-host.log | tail -3
   ```

   The lines include `viewer n=… total(glass) …`. In the menu bar, **Connection Details** shows a `Latency:` row.
3. If `scan` shows `–` and the label says `→present`, frame statistics aren't arriving. Note it,
   and the `present_info` in the report says whether the viewer is offscreen.

### 2. Ground-truth pattern

Run this on the Mac from a shell in the logged-in GUI session:

```sh
mac/.build/release/glide-probe --pattern-only --seconds 600 &   # 480×32-pt strip, top-left
```

The pattern is a borderless, click-through window at status-bar level, below the menu bar.
`kill %1` removes it.

### 3. Measure

Each run is 60 s. Press **Ctrl+Alt+Shift+L** to start and again to stop. The toast
shows the report path: `%TEMP%\glide-latency-<t>.json`. Fetch it:

```sh
ssh <pc> 'cmd /c type %TEMP%\glide-latency-<t>.json'
```

| Run | Condition | Look at |
|---|---|---|
| A | Windowed viewer, default host, continuous pattern | `ground_truth.to_scanout`, `total_scanout_only`, `minus_instrumented_to_present` (expect ≈ 0 ± 1 ms for kind 1) |
| B | Fullscreen (F11) | `present_to_scanout`: windowed vs. independent flip |
| C | Fullscreen with tearing. Restart the viewer with `GLIDE_TEARING=1` set. | `present_to_scanout` → ~0 |
| D | Pattern updating at 2 Hz: restart the probe with `--pattern-hz 2`. These are isolated frames, like typing. | `host_capture_to_encoded`, `ground_truth` |
| E | Same as D, with `GLIDE_PTS=wallclock` on the host (see step 4) | Expect `encode` about 8 ms higher than D |
| F | `--pattern-kind draw` (continuous, then `--pattern-hz 5`) | `ground_truth − instrumented` = compositor wait (hypothesis b) |

### 4. Host knobs

Host knobs are environment variables for the LaunchAgent:

```sh
launchctl setenv GLIDE_PTS wallclock            # or GLIDE_SCK_QUEUE_DEPTH 3 / GLIDE_SCK_INTERVAL native / GLIDE_LL 1 / GLIDE_FPS 120
launchctl kickstart -k gui/$(id -u)/<bundle id>
grep 'capture:' ~/Library/Logs/glide-host.log | tail -2   # confirms the knob ("encoder PTS = wall clock", "SCK queueDepth …")
# … measure …
launchctl unsetenv GLIDE_PTS && launchctl kickstart -k gui/$(id -u)/<bundle id>
```

For hypothesis (a), compare `latency: capture->callback p50/p95` in the host log at the default,
at `GLIDE_SCK_QUEUE_DEPTH` 3 and 8, and with `GLIDE_SCK_INTERVAL=native`.

### 5. Optional: 120 Hz virtual display (hypothesis b)

This changes the Mac's display configuration:

1. In BetterDisplay, open the virtual screen's settings and add 120 Hz to its
   refresh rates.
2. Switch to 2560×1440 @ 120 Hz.
3. Run `launchctl setenv GLIDE_FPS 120` and kickstart the host.
4. Repeat runs A and F.
5. Revert afterwards.

### 6. Clean up

```sh
kill %1                                          # pattern window
launchctl unsetenv GLIDE_PTS GLIDE_LL GLIDE_FPS GLIDE_SCK_QUEUE_DEPTH GLIDE_SCK_INTERVAL
launchctl kickstart -k gui/$(id -u)/<bundle id>
```

Turn the HUD off with Ctrl+Alt+Shift+H. Latency test mode is off unless
Ctrl+Alt+Shift+L is pressed.

### Mac-only cross-check (optional)

This needs the installed host stopped, because only one capture session can run. Instead of the PC viewer,
run on the Mac:

```sh
glide-probe 127.0.0.1 --seconds 20 --pattern
```

It prints:
- the host stage p50/p95 from `FrameTiming`
- `ground truth (pattern clock -> decoded)`, exact because both ends share one clock

This disconnects any connected viewer.

## Limitations

- **CPU-side decode stage.** `decode` covers the CPU side only. GPU decode and conversion time
  lands in `render`/`scanout` with a swap chain, and in nothing at all offscreen. The bench
  decoder waits for the GPU, so the bench `decode` includes it.
- **`network` measures the whole message.** It is measured to "the whole record received and
  decrypted", so for large keyframes it includes transfer time. `encoded_to_sent` is the TCP
  stack accepting the data, not wire time.
- **Present-path dependencies.** Scan-out times need a flip-model swap chain on the interactive
  desktop. With VRR, the "period" is not a fixed refresh, but `PresentRefreshCount −
  SyncRefreshCount` is normally 0, so the vblank time stays valid.
- **Repeated pattern values aren't counted.** The ground truth only counts a pattern value the
  first time a present shows it. If the pattern's region isn't updated in a frame, for example
  because a rect-limited base frame skipped it, the old value is ignored rather than producing
  an inflated latency.
- **Test mode costs a little.** It copies a strip from the canvas after each present, and does a
  full-canvas search at most twice a second until the pattern is found. That is cheap, but it is
  not free, so it is off by default.
