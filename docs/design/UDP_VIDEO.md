# Design: UDP video transport

Status: **accepted, in progress** (Glide 0.9). The wire format is normative in
[PROTOCOL.md §9](../PROTOCOL.md#9-udp-video-transport-v110). This file covers why, what is in
scope, and who builds which part.

## Why

Video travels on the session's TCP connection today. TCP delivers bytes strictly in order, so
when one segment is lost, everything behind it waits about one RTT for the retransmission: the
current frame, the frames after it, and the cursor and input echoes queued with them. On a clean
wired LAN that is rare. On Wi-Fi, through Tailscale or across a busy router, it happens often
enough to feel like stutter. The direct gaming PC to Mac session on 2026-12-18 showed 0.8% of its
bytes retransmitted and 6,438 out-of-order segments in 279 MB. Every one of those losses held up
all the bytes behind it.

Over UDP, a lost fragment delays only its own frame. The viewer asks for that one fragment again
(NACK) while later fragments keep arriving. A frame that can't be completed in time is dropped,
and the stream resyncs from a keyframe instead of freezing. Owning the transport also gives the
host the signals TCP hides, loss and queueing delay, so it can turn the bitrate down before a
buffer fills instead of after.

## Scope

In 0.9:

- **Mac host → Windows viewer** (the main use): the Mac host sends and the Windows viewer
  receives. Negotiated with caps bit 19, so every other pairing keeps working on TCP.
- Only `VideoFrame` moves to UDP. Video configs, input, cursor, audio,
  clipboard, files, security keys, USB and timing stay on TCP.
- Per-session random keys sent over TCP; ChaCha20-Poly1305 per datagram, with a replay window.
- Fragmentation into 1200-byte datagrams (safe through Tailscale without MTU discovery), NACK
  retransmission, tail probes, frame deadlines with keyframe resync, pacing, and loss- and
  delay-driven rate control.
- Bidirectional probing, so a firewall that blocks new flows in one direction is still crossed.
- Automatic fallback to TCP and timed retries. Kill switches on both sides (§9.9).

In 0.9.6: **Windows host → Mac viewer**, the same transport the other way round.

Later:

- FEC (parity fragments) for long-RTT paths, where a NACK round trip is too slow.
- Audio on UDP.
- Path MTU discovery (bigger datagrams on plain Ethernet).
- Opus audio, and LTR/intra-refresh so a lost frame doesn't need a full keyframe.

## Components

| Side | Where | What |
|---|---|---|
| Reference | `tools/glide_udp.py`, `docs/udp-vectors.json` | Codec, sealing, replay window, NACK rule, vectors. CI regenerates them. |
| Viewer (Rust) | `windows/src/udp/` (new) | Platform-independent: codec (`wire.rs`), sealing and replay window (`crypto.rs`), reassembly, ordering, deadlines and NACKs (`receiver.rs`), feedback, RTT and queue-delay estimate. Unit-tested on Linux against the vectors. |
| Viewer (Windows) | `windows/src/net.rs`, `windows/src/win/app.rs`, `config.rs` | Caps bit 19, `UdpOffer` → bind and answer, the UDP receive thread, delivering reassembled messages into the same path as TCP video messages, `VideoPath` handling, `RequestKeyframe` on resync, the HUD's path indicator, `udp_video` / `--no-udp`. A big `SO_RCVBUF` (8 MiB). |
| Host (Swift) | `mac/Sources/GlideCore/Udp*.swift` (new) | The same codec, sealing and replay window, checked by `glide-selftest` against the vectors. Sender: fragmenter, retransmission buffer, pacer, rate controller, tail probe. |
| Host (Mac) | `mac/Sources/glide-host/{Session,Server}.swift` | One UDP socket next to the listener (port 7420, `conn_id` demux), `UdpOffer` for direct sessions, probing, `VideoPath` moves (to UDP and back), video messages through the UDP sender, `canSend` backpressure from the pacer, live encoder bitrate from the rate controller, `udp` in host.json and `GLIDE_UDP=0`, "Video: UDP / TCP" in the menu and log. |
| Host (Rust) | `windows/src/udp/{sender,rate,host}.rs`, `windows/src/host/udp.rs` | The Mac host's sender for the Windows and Linux hosts: a state machine without I/O, a socket on the session's own address and TCP port, live encoder bitrate, `udp` in host.json and `GLIDE_UDP=0`. |
| Viewer (Mac) | `mac/Sources/GlideCore/{UdpVideoReceiver,UdpViewer}.swift` | The Rust viewer's receiver in Swift, and its socket on the connection's network queue. `udpVideo` in viewer.json and `GLIDE_UDP=0`. |
| Mock host | `tools/mock_host.py` | `--udp`: serves the viewer's UDP path with test streams, including induced loss, reordering and a blocked path, so the viewer can be tested without a Mac. |

## Testing

- Vectors: Python, Rust and Swift all decode, seal and open the same bytes and agree on the
  replay window and NACK cases.
- Rust: a loopback test of the receiver against a scripted sender with loss, duplication and
  reordering. Every frame is either delivered in order or abandoned, followed by a resync.
- Swift: a loopback of the sender against a scripted receiver: retransmissions, tail probe,
  pacing rate, rate-control decisions.
- End to end: the mock host with `--udp --loss 2%` against the real viewer, then the real Mac and
  gaming PC. Compare the HUD's network p50/p95 and stalls with UDP on and off.

## Rollout

On by default in 0.9 for Mac host → Windows viewer, because fallback is automatic: a path that
doesn't come up within 3 s, or that dies later, puts the video back on TCP within a few seconds.
`GLIDE_UDP=0` on the Mac and `udp_video: false` on the PC turn it off.
