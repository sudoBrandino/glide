# Away protocol — v1

How two paired computers reach each other through a meeting point. Normative, like
[PROTOCOL.md](PROTOCOL.md), whose conventions apply (little-endian, `str`, `‖`). Why it is built like
this, and the threat model: [design/AWAY.md](design/AWAY.md). Implementations: `meet/` (server),
`windows/src/away/` (Windows, Linux), `mac/Sources/GlideCore/Away/` (Mac), `tools/glide_away.py`
(reference; makes `docs/away-vectors.json`).

There are three layers. **Meeting messages** (§3) go between an app and the server. **Tunnel packets**
(§4) go between the two apps, through the server or directly. **Glide's session** (PROTOCOL.md §1 on) runs
inside the tunnel, unchanged, from `ClientPreamble` on.

**Unreleased session handshake v3.** [PROTOCOL.md §1.5](PROTOCOL.md#15-session-handshake-v3-unreleased)
applies only to that third layer. Each screen or files-only session negotiates independently
over the reliable byte stream, whether the tunnel is direct or relayed. Only an already paired
viewer may connect (§5). The viewer checks the pinned host key and the host requires the viewer
key that opened the ring. Neither side may pair through the tunnel.

Only a session that negotiates 3 uses the proposed hybrid key exchange. Away stays at v1.
Discovery, boxes, rings, answers, address exchange, tunnel encryption and meeting-point metadata
keep their existing protections and limitations. In particular, the tunnel keys below still
come from the paired X25519 identities and the nonces in the ring and answer. The session
contributes no key material to them.

## 1. The link

`https://HOST[:PORT]/#KEY`

- `HOST` is a DNS name in ASCII, an IPv4 address (four plain decimal numbers) or an IPv6 address in brackets.
  `PORT` defaults to 443 (80 with `http`). The path is empty or `/`.
- `KEY` is the access key: 16 random bytes in RFC 4648 base32 without padding (26 characters). Apps accept lower
  case, and ignore spaces and hyphens in it. The two spare bits of the last character are zero. It is behind `#` so that a browser never sends it.
- The scheme may be left out. `http://` is accepted only when `HOST` is a loopback IP address (`127.0.0.0/8`,
  `::1`). Anything else (user info, query, another scheme, a key of another length) is an error.
- The **origin** is `HOST:PORT`, the host as written but in lower case, always with the port. It goes into the key derivation (§2).

## 2. Keys

`HKDF(ikm, info)` is HKDF-SHA256 (RFC 5869) without a salt and with 32 bytes of output; `HKDF(ikm, info, salt)` has one.
Labels and the origin are ASCII. `H` and `V` are the public keys that the pairing pinned (host, viewer), 32 bytes each.

```
shared   = X25519(own private key, other public key)     all zero = error
pair     = HKDF(shared, "glide away pair v1" ‖ H ‖ V)
box      = HKDF(pair, "box" ‖ origin)
ring_key = HKDF(pair, "ring")                            viewer → host
ans_key  = HKDF(pair, "answer")                          host → viewer
key_v2h  = HKDF(pair, "tunnel v2h", salt = n_v ‖ n_h)
key_h2v  = HKDF(pair, "tunnel h2v", salt = n_v ‖ n_h)
```

No label is the start of another one, so no two of these can ever have the same `info`.

**Ring** (viewer → host), sealed: `[12] nonce ‖ ChaCha20-Poly1305(ring_key, nonce, aad = "ring" ‖ box, plaintext)`

| size | field |
|----|----|
| 1 | `u8 version` = 1 |
| 16 | `n_v`, random for each ring |

**Answer** (host → viewer), sealed the same way with `ans_key` and `aad = "answer" ‖ box ‖ n_v`:

| size | field |
|----|----|
| 1 | `u8 version` = 1 |
| 1 | `u8 status`: 0 yes, 1 busy, 2 not now (paused, or connections are turned off) |
| 16 | `n_h`, random (zero when status ≠ 0) |

The 12-byte nonce is random. A receiver ignores bytes after these fields, and drops a message with another version or a
failed tag. Neither message names an address: those are exchanged inside the tunnel, once the other side has proven that
it is there (§4.3).

**Limits on rings.** The server is untrusted, and could repeat or flood them. The host answers only a ring it could open, remembers
the last 256 `n_v` and drops a repeated one. For each paired viewer it opens at most 6 rings at once plus one every 5 s, and for all
together at most 60 a minute. A ring over its viewer's share doesn't count for all together, so one viewer can't use up the others'. The host has at most 4 tunnels at a time, 3 of them with the same viewer and 2 without a valid packet yet. A viewer that
rings again has given up its tunnel that still waits for a first packet: the host closes that one. After every answer other than yes, and
for a ring it doesn't answer, the host sends `End` (§3.2), so that the call keeps no place at the server. It never judges by the clock,
since home computers' clocks can be wrong.

## 3. Meeting messages

### 3.1 Connecting

`GET /v1/meet` with `Upgrade: websocket` and `Authorization: Bearer KEY` (canonical: 26 capitals). A wrong or
missing key gets `401`, whatever else the request says; an address with too many connections, or too many attempts in a
minute, gets `429`. The server may drop a connection that hasn't shown a key yet at any time. `GET /` answers with a short text for people. Everything else is `404`.

Messages are binary frames, one message each. A text frame `ping` is answered with the text frame `pong`; apps send
one every 25 s and give up on the connection when nothing arrived for 60 s. Any malformed message closes the
connection (1002). So does ringing on and on after the server has refused with reason 2 (1008).

### 3.2 Messages

| dir | type | name | payload |
|----|----|----|----|
| S→A | `0x10` | Welcome | `u8 version` (= 1), `u8 flags` (bit0: relays), `u32 relay_kbps` (0 = no limit named), `u8 n` (≤ 4), n × `str` STUN server as `host:port` |
| A→S | `0x01` | Wait | `u8 n` (≤ 64), n × `[32] box`: the boxes this connection waits in, replacing the earlier list. Calls in a box that isn't in the new list end |
| both | `0x02` | Ring | `u32 call`, `[32] box`, sealed ring (≤ 512 bytes) |
| both | `0x03` | Answer | `u32 call`, sealed answer (≤ 512 bytes) |
| both | `0x04` | Data | `u32 call`, then one or more (`u16 len`, tunnel packet); the message is at most 16 KiB |
| both | `0x05` | End | `u32 call`, `u8 reason` |

- `Welcome` is the first message. Clients ignore bytes after its fields, and message types they don't know.
- The viewer picks `call`, unused on its connection. The server picks another one for the host's connection and
  translates. Two connections that wait in the same box: the later one gets the rings.
- `Data` flows only after the host's `Answer` passed through. The server doesn't look into packets. It may drop a
  `Data` message at any time (speed limit, slow receiver); the tunnel copes.
- A server that doesn't relay (bit0 clear) still forwards the first 64 KiB of a call each way, so that the two
  can swap addresses. Apps then send no `Stream` frames through it.
- `End` reasons: 1 nobody waits there, 2 too many calls or rings, 3 the other side ended it or left, 4 time or data
  limit. A receiver treats others as 3. Reason 1 is the same for an unknown box and an absent host.

## 4. Tunnel

### 4.1 Packets

| off | size | field |
|----|----|----|
| 0 | 1 | `0xC5` |
| 1 | 8 | `u64 seq` |
| 9 | n+16 | ChaCha20-Poly1305 of the frames, then the tag |

Key: `key_v2h` or `key_h2v` by direction. Nonce: `00 00 00 00 ‖ u64 seq`. AAD: the 9 header bytes. `seq` starts at 0 and
counts every packet of a direction, whichever path it takes. At most **1200 bytes** in all. The receiver keeps a
replay window of 4096 and drops silently what doesn't open.

On the same UDP sockets there are also STUN messages (first two bits zero) and UDP video datagrams (`0xC1`, §4.5).

### 4.2 Frames

A packet holds one or more frames, back to back. An unknown or malformed frame drops the rest of the packet.

| type | name | body |
|----|----|----|
| `0x00` | Pad | everything after it is ignored |
| `0x01` | Ping | `u64 id`: random, from the system's generator, new for each `Ping` |
| `0x02` | Pong | `u64 id` of the `Ping` |
| `0x03` | Stream | `u64 offset`, `u16 len` (≥ 1), bytes |
| `0x04` | Finish | `u64 length`: the stream ends there |
| `0x05` | Ack | `u64 largest`, `u32 delay_us`, `u64 credit`, `u8 n` (1–32), n × (`u32 skip`, `u32 count`) |
| `0x06` | Addresses | `u8 n` (1–8), n × (`u8 family` 4 or 6, 4 or 16 address bytes, `u16 port`): where the sender may be reached |
| `0x07` | Close | `u8 reason`: 0 done, 1 error |

- **Reliable:** `Stream`, `Finish`, `Addresses`. A packet that holds one of them is acknowledged, and its frames are sent again
  in a new packet when it is lost. `Ping`, `Pong`, `Ack` and `Close` aren't.
- **Ack:** `largest` is the highest `seq` received. Going down from it, each pair skips `skip` numbers that didn't
  arrive and confirms the next `count` (≥ 1). The first `skip` is 0, later ones are at least 1. `credit` is the stream offset up to which the sender of
  the `Ack` takes data (4 MiB ahead of what it has passed on); it never goes down. An `Ack` goes out after two packets
  to acknowledge, at once when one is missing, and after 5 ms otherwise.
- Each direction is one stream of bytes, with offsets under 2^63. Data past the credit, or that contradicts `Finish`, closes the tunnel.

The proposed session v3 msg1 and msg2 are **1218** and **1237** bytes including their length
fields. Each spans multiple `Stream` frames. Reassemble by offset before parsing the session
bytes. The 1200-byte packet limit and the `Data` message limit stay in force. A change of path
within the tunnel continues the same stream and never restarts negotiation.

### 4.3 Paths

The **relay** path is `Data` through the server. It works from the start (unless the server doesn't relay, §3.2) until the
connection to the server ends. A **direct** path is a pair of one local UDP socket and one remote address.

1. The viewer sends a `Ping` through the server as soon as it has the answer. **The host sends no UDP packet at all until a valid
   tunnel packet has arrived.** Its keys depend on the fresh `n_h`, so only a viewer that is really there can make one; a server that
   replays a ring can't.
2. Then each side opens one UDP socket for IPv4 and one for IPv6, if it has them, sends its own addresses on them as `Addresses`,
   asks the STUN servers for its outside address (RFC 8489 Binding, up to 3 tries each) and sends what it learns in another `Addresses`. A
   question is padded with `SOFTWARE` to 48 bytes: `glide-meet` never answers with more bytes than it was asked with.
   For each socket, take the first usable mapping of its own address family from the queried server address and
   port with the matching transaction ID. Other replies don't stop retries.
3. Each side sends a small `Ping` (no padding, 34 bytes) to every address of the other: every 100 ms for 2 s, every 500 ms until 10 s
   have passed, then every 5 s. It also pings an address that a valid packet came from. It keeps at most 8 addresses that it was
   told and 4 that it found. When full, an unproven address can make room for a new one after 10 s without
   a new advertisement or a matching `Pong`. Restarting probes alone doesn't reset that time.
4. A `Ping` is answered with a `Pong` where it came from. When a `Pong` with the right `id` comes from the address its `Ping` went to, the
   side sends one more `Ping` there, padded to 1200 bytes (again every 250 ms, up to 4 times). Its `Pong` **proves** the path for that side:
   it works both ways and carries full packets. Nothing else does, however valid: the source of a packet can be forged, and only
   somebody who receives at that address knows the `id`. An unanswered probe expires after 2.5 s. If the entire
   burst was lost, a fresh small round trip can start another burst once the last full probe expires.
5. Each side chooses for itself where it sends: a proven direct path before the relay, the fastest of several. The two may
   differ for a while.
6. On the chosen direct path a side pings every 500 ms. When no `Pong` to one of them has arrived on it for 2.5 s, the path is no longer
   proven, the side goes back to the relay, and starts again at 2. When a path dies, including a relay whose
   connection closes, its outstanding reliable data is queued for retransmission on the next available path.
7. A tunnel on which nothing arrives for 10 s, or without any path for 10 s, is over.

**Addresses never sent to:** port below 1024, unspecified (`0.0.0.0/8`, `::`), loopback, multicast, broadcast, link-local
(`169.254.0.0/16`, `fe80::/10`, the old `fec0::/10`), documentation and reserved ranges (`192.0.2.0/24`, `198.51.100.0/24`, `203.0.113.0/24`, `240.0.0.0/4`,
`2001:db8::/32`), IPv4 inside IPv6 (`::/96`, `::ffff:0:0/96`, `64:ff9b::/96`, `64:ff9b:1::/48`, `2002::/16`, `2001::/32`). Private ranges are allowed, since both computers may be in the same network.
A STUN server is asked only under the same rules, and only on a public address. An app may ask one on a private address if its connection to the
meeting point itself goes to a private address, and one on loopback if that goes to loopback; it judges by the address it is really connected to, not by a lookup. If that
could be a web proxy's, it asks none of these.

So a paired computer gone bad can make another one send this to a stranger: 36 packets of 62 bytes in the first 10 s for each address, then
one every 5 s, to at most 8 told addresses at a time. A tunnel takes at most 64 told addresses over its life. When a direct path is lost, the addresses it has at that moment are
tried again from the start. For that the computer must first have proven a path and then let it go silent for 2.5 s, so this comes back
every few seconds at most, for as long as the tunnel lasts.

### 4.4 Sending (policy)

What Glide's apps do; the receiver doesn't depend on it. The reasons are in design/AWAY.md, "The tunnel".

- **Lost:** a packet counts as lost when three or more sent later on the same path were acknowledged and it is `srtt` plus some slack old, or
  when fewer were and it is older by twice the slack. The slack is `srtt / 8`, at least 1 ms, and grows when packets that were given up on
  still arrive: then this path reorders that much. When nothing is acknowledged for `srtt + 4 · rttvar + 10 ms`, the oldest
  unacknowledged data goes out again, then after twice as long, up to 1 s.
- **Window** per path, judged once per round trip: queueing is the smallest round trip of that round minus the lowest of the last 10 s. Under
  10 ms the window doubles at the start and later grows, slower the nearer it comes to 10 ms; above 20 ms it shrinks by 10 to 30%, by how much too
  long the queue is. While UDP video goes out on the same path the limits are 4 and 8 ms. When the lowest round trip hasn't been seen for 8 s, the window is
  halved for one round trip, so that the queue runs empty.
- **Somebody else's queue:** when four slowdowns in a row didn't make the queue shorter, it isn't the tunnel's. For 10 s the window then follows the curve that TCP uses (CUBIC,
  RFC 9438) and reacts to loss only.
- **Loss** shrinks the window by 30% when it is 0.3% (and more than chance) above the *background loss*. That starts at 0. If a round after such a cut
  loses at least half as much as the one before, the cut didn't help: that loss becomes the background (at most 10%), for 10 s. If it did help, the window grows back
  on TCP's curve.
- The window is never under 4 packets. Packets are spread over the round trip (at 1.25 times the rate), in bursts of 2 to 10.
- **No more than needed waits in front:** a side takes only as much from its app as it can send soon (a quarter of the window, at least 32 KiB), so
  that a key press doesn't queue behind a file.
- **Pings** on the relay path while nothing else goes there: every 3 s; the viewer every 250 ms until the host was heard. A direct path that isn't in use is
  dropped after 16 s without an answer.
- Through the server, at most `relay_kbps`.

### 4.5 UDP video on the direct path

The session in the tunnel offers UDP video (PROTOCOL.md §9) once its path is direct, and its datagrams (first byte `0xC1`)
travel on the direct path as they are, beside the tunnel's packets: they have their own keys and numbers. The addresses
and ports in `UdpOffer` and `UdpAnswer` mean nothing here and are ignored. Without a direct path the datagrams are dropped,
and §9.7's fallback puts the video back into the tunnel. With every display at once (§13 there) this is the main stream's
video; that of the other displays stays in the tunnel.

The host sends fresh random video keys in the session's encrypted `UdpOffer` record. If the
session selects the proposed v3 handshake, it protects that key delivery too. The `0xC1`
datagrams retain their own encryption. They use neither the `0xC5` tunnel keys nor keys
derived from the session handshake.

## 5. Rules for the apps

- **Off without a link.** Without one, an app sends nothing to any meeting point or STUN server.
- **Off means now.** When a person turns this off or changes the server, every tunnel that came about through the old one ends within a few
  seconds, also one that runs directly between the two.
- **Off in managed mode.** A device with a `CloudURL` policy, or with LAN mode turned off, doesn't use a meeting point,
  doesn't offer one and doesn't take one.
- **The host** connects while it accepts connections and has a paired viewer. It waits in one box per paired viewer, and
  updates the list when a viewer is paired or removed. It reconnects after 1 s, doubling to 60 s, ±20%.
- **Only paired.** A session that came through a tunnel is accepted only from the viewer whose pair secret opened the ring. It can't
  pair (the host's window counts as closed for it). It isn't charged to the rate limiter.
- **The viewer** needs a pinned host key. It dials the known address first and rings only if that hasn't connected within
  700 ms, or has failed. Whichever connects first is used. A failed key check at the known address is reported only
  if the other way fails too.
- **Files only.** A connection for files only (PROTOCOL.md §15.1) comes about in the same way, and its tunnel counts like any other. When a viewer
  connects both for the screen and for files, it rings for the files 0.8 s later: a second ring ends a tunnel of the same viewer that
  still waits for its first packet (§2).
- **Limited to some networks.** A host that listens only on Tailscale or on one named address says "off" and never takes a server
  from a viewer. It uses one only if a person set it there.
- **Handing over the link:** `AwayServer`, PROTOCOL.md §3.9. A link from another computer must be `https`, and a host uses it only while the
  computer that gave it is paired.
