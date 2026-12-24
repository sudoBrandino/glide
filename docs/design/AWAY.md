# Design: reaching your own computer from anywhere

Status: **proposal, being built for v1.** Needs its own security review before it merges.
The wire format is in [AWAY_PROTOCOL.md](../AWAY_PROTOCOL.md), how to run a server in
[meet/README.md](../../meet/README.md).

## What it is for

At home, a viewer finds its computer by address. Away from home it can't: the router lets nobody in.
Today that takes Tailscale. With this, two computers that are already paired find each other through a
small **meeting point**, a server that anyone can run. It introduces them, and if they can't reach each
other directly, it passes their encrypted bytes on.

What the user does: paste one link in Settings on one computer. The other paired computers get it the
next time they are connected. From then on *Connect* works at home and away, without a question.
Without a link nothing changes: Glide contacts no server.

## Decisions

| Question | Decision | Why |
|---|---|---|
| Who is trusted | Only the pinned keys, as today. The server is a stranger that carries sealed letters | A server someone else runs must not matter for safety |
| What goes direct | **The whole session**, not only video | Below |
| Before a direct path exists | The session starts through the server at once and moves over when the direct path works | No waiting for a hole punch that may fail; most sessions move within a second |
| Server's transport | WebSocket over HTTPS, port 443 | Gets through hotel and office networks; works behind any web proxy and on Cloudflare |
| Address discovery | Standard STUN over UDP, from the same server or any other | On Cloudflare the free public STUN service can do it |
| Accounts | None. One access key in the link | Whoever has the link may use the server; nobody else can |
| First pairing over the internet | **Not in v1** | Below |
| Router features (UPnP, NAT-PMP) | Not used | They open a port on the router. That was ruled out |
| Managed devices (Glide Cloud) | Away is off on them | The organization decides who gets in, not a link |

### Why the whole session goes direct

Moving only the video would be less work: UDP video (PROTOCOL.md §9) exists. But then every key press,
sound, clipboard and file would always travel through the server. That has three costs: keys feel as slow
as the detour to the server, the server sees when keys are pressed for the whole session, and one large
file costs whoever runs the server more than hours of video. So there is a small reliable stream over UDP
(the *tunnel*), and Glide's normal session runs inside it unchanged. UDP video uses the same opened path
beside the tunnel.

QUIC would do this too. The Rust side has good libraries for it, but Apple's QUIC can't run on a socket that
has just punched a hole, and a C library inside the Mac app is more code to trust than the tunnel. The tunnel
is a state machine without I/O, written the same way as the UDP video sender, and tested in a simulated
network. It carries bytes that are already encrypted and authenticated: a mistake in it can cost speed or a
connection, not secrecy.

### Why no first pairing over the internet

The six-digit comparison is just as strong over the internet. The people aren't. At home, one person sees
both screens. Over the internet the comparison happens on the phone, and "read me the code and click Pair" is
exactly how support scams work. A Glide that can't be paired from afar is of no use to them. The feature is
for *your own* computers, and those are in one room at least once (or reach each other over a VPN, which
works as today). The host refuses pairing on every connection that came through a meeting point, and the
viewer never asks for it there.

If it is wanted later: a one-time link with 128 random bits instead of the pair secret, valid for a few
minutes, then the normal comparison. Nothing here stands in its way.

## How it works

```
 viewer (away)                 meeting point                    host (at home)
      |                             |  <-- waits: "box 7f3a…"         |
      |  1. TCP to the known address: no answer within 0.7 s          |
      |  2. ring box 7f3a… [sealed] |                                 |
      |                             |  ring [sealed] ---------------> |
      |                             |  <--------------- answer [sealed]
      |  <------- answer [sealed]   |                                 |
      |  3. tunnel through the server, Glide's normal handshake in it |
      |  4. both ask STUN for their outside address, swap it inside the tunnel, and send UDP to each other
      |  <=================== direct UDP path =====================>  |
      |  5. the tunnel moves over; the server carries nothing more    |
```

**The pair secret.** Two paired computers know each other's public key, so both can compute the same secret
from their own private key and the other's public one (X25519), without sending anything. Everything below comes
from it, each with its own label. No new secret has to be stored or handed over, and unpairing ends it.

**Boxes.** The host waits at the server under one number per paired viewer (the *box*): 32 bytes derived from
the pair secret and the server's name. Only the two computers can compute it. To anyone else it is noise, and
guessing one is hopeless. A different server sees different numbers.

**Ring and answer** are sealed with the pair secret. They carry random numbers for this call's keys and the
sender's network addresses. The server sees neither.

**The tunnel** numbers, encrypts and authenticates every packet with keys of this call. The same packets go
through the server or directly, so moving between the two loses nothing. If the direct path goes silent for
2.5 s (another Wi-Fi, a closed lid), the tunnel goes back to the server and looks for a new direct path.

**In the apps**, a viewer first dials the known address. If that hasn't connected after 0.7 s, it also rings.
The first one that works wins. At home the server is normally never contacted by the viewer. A different computer
that happens to have the same address in a café network fails the key check, as today, and the other way goes on.

**Handing over the link.** After `ServerHello` the host says in the encrypted session where it can be reached
(`AwayServer`, PROTOCOL.md §3.9), and the viewer keeps that **for this computer only**. If the host has no server
and hasn't turned this off, a viewer that has one offers its own. Never in managed sessions. A link that
somebody typed is never replaced by one from the other side.

## The server

`glide-meet`: one program, one small config file, a container file. No database; it writes nothing to disk.
Everything it knows is in memory and gone when a connection ends.

Limits, all in the config, with these defaults:

| Limit | Default |
|---|---|
| Connections in all / per address | 2000 / 32 |
| Wrong keys per address before it is refused for 10 minutes | 10 |
| Boxes per connection | 64 |
| Rings per connection / per address, each minute | 12 / 30 |
| Calls at once per connection | 4 |
| Relay speed per call | 20 Mbit/s |
| Relay speed for the whole server | 200 Mbit/s |
| Relayed per access key and day | 100 GB |
| Longest relayed call | 24 h |
| Relaying at all | on (`relay = false`: introductions only) |

A slow receiver never makes the server collect data: each connection has a queue of 512 KiB, and what doesn't
fit is dropped, as a router would. The tunnel repairs it.

**Not an open relay.** The server connects to nobody. It passes bytes only between two connections that both
showed the access key, after one of them rang a box the other one waits in.

**Not a directory.** There is no request that lists anything. A box that nobody waits in and a number somebody
made up get the same answer. Without the access key there is no answer at all, only `401`, whatever was asked.

## Threat model

### What the server learns

- The internet address of both computers, and when each of them is connected. A computer that can be reached is
  connected all the time, so this is also when it is on and online.
- How many paired viewers a host waits for, as numbers that mean nothing elsewhere and stay the same from day
  to day on this server.
- Which connection rang which box, when, and how long the call lasted.
- While it relays: how many bytes go which way and when, so also **when keys are pressed**, not which.
- What HTTPS and STUN show anyone: roughly which system the computer runs, and the UDP port of its opened path.

It doesn't learn names, public keys, addresses inside the home network, what kind of computer it is beyond the
above, or anything from the session. The log holds counts, no addresses and no boxes. Whoever runs the server
could change that, so this list is what to assume about a server run by someone else.

### Who could try what

| Who | Can | Can't, and why |
|---|---|---|
| Stranger on the internet | Open connections, guess keys, send UDP to the STUN port | Use the relay, list or find computers: 128-bit key first, refused after 10 wrong ones. STUN answers are never larger than the question, so they are no use for flooding others |
| Someone who has the link but isn't paired | Use the server's capacity within its limits | Reach, see or find a computer: no box number, no pair secret. Never reaches Glide's own handshake |
| Whoever runs the server, or took it over | Everything in the list above; block or delay; play an old ring again | Read, change or start a session, or put itself in between: ring, answer and tunnel are sealed with the pair secret, and inside runs Glide's handshake with pinned keys. A replayed ring makes a host send a few small packets to the old address and time out |
| Network in between (Wi-Fi, provider) | See that a meeting point is used, sizes and times, block it | The same as today: read or change nothing |
| A paired computer that was taken over | What it can do today. As a host: name another server **for itself**. As a viewer: give a server to a host that has none | Send your viewers to its server for *other* computers: a link from a host counts only for that host |
| A removed (unpaired) viewer | Still compute its old box number | Ring it: the host stopped waiting there |
| A program on the computer itself | What it can do today | The loopback sockets inside the app accept only the app's own ends, as for Glide Cloud |

### What gets better, what gets worse

- **Better than an open port:** the host listens on nothing new. A stranger can't even start Glide's handshake
  through this path, because rings from anyone but a paired viewer don't open.
- **Worse than not having it:** a paired viewer that is stolen can now reach the host from anywhere, not only from
  home. *Remove* on the host ends that at once, as always. The settings page says so.
- **New code that reads bytes from the network** in the apps: server messages, STUN answers, tunnel packets.
  Nothing in a tunnel packet is looked at before its tag is checked. All three parsers are small, bounded and
  fuzzed.
- **Forward secrecy:** the session has it, as today. The outer layer doesn't: whoever records everything and later
  steals a private key could read the addresses in rings and the tunnel's bookkeeping, not the session.

## Direct or not

Both sides send small sealed packets from the same UDP socket to every address the other side gave: its address in
its own network, the outside address that STUN saw, IPv6 if there is one. The first packets out open the way for the
packets in. A packet with a valid tag from an address nobody named counts too, which gets through one strict router.
Two strict routers (some mobile networks, some offices) can't be crossed like this; then the server keeps relaying.
Published numbers are rough: about one connection in five needs a relay.

UDP video starts only on a direct path. Through the server the picture stays in the tunnel, at the speed the server
allows.

## What a public server would cost

Nothing is set up, and none of this is decided. Per **100 active users**, each away for 1 hour a day, one session in
five relayed at 5 Mbit/s on average: 600 relayed hours and about 1,350 GB a month.

| Where | A month | Notes |
|---|---|---|
| Small rented machine in Europe with 20 TB included | about 6 € | Enough for roughly 1,000 to 1,400 such users before traffic costs extra. One place in the world: a relayed session between two computers far away from it is slow |
| Cloudflare, one Durable Object per call | about $6 to $14 | $5 plan. Traffic is free; incoming messages cost $0.15 per million after dividing by 20 (the range is how many packets share a message), computing time stays inside the free allowance. Close to every user. Needs a second, small server program in TypeScript that speaks the same protocol |
| Cloudflare's own relay (TURN) | about $18 | $0.05 per GB after 1,000 GB. For comparison |
| Introductions only | 0 to 6 € | One user in five couldn't connect in some places |

Traffic is what grows: at 20 Mbit/s instead of 5 the same users move 5,400 GB, still inside the small machine's
20 TB, and about $9 to $39 on Cloudflare. (Prices looked up on 2026-12-24.)

**What makes it fit Cloudflare:** everything important runs over one WebSocket. The server needs no disk and no memory
beyond the connections. STUN can come from Cloudflare's free service (`stun` in the config). A call has only two
parties, so it fits in one Durable Object, and an idle host costs nothing while its object sleeps (`ping` is a text
frame that Cloudflare can answer without waking it).

**A public server without accounts** would put one access key in the app. It then counts as public, and what is left
are the limits per address and per call. That is enough for introductions. For relaying it means a low speed limit and
a daily allowance, or people will use it as free transport between two computers of theirs, which is all it can be
abused for. That is a decision about money, so it is left open.

## Not in v1

- Pairing over the internet (above).
- Viewers without an address that only wait for the host to call.
- Waking a sleeping computer through the server. It would need another computer awake at home.
- Several servers for one computer; picking the nearest.
- Hiding sizes and times from the server.

## Testing

- The tunnel and the hole punching run as state machines in a simulated network with virtual time: loss, reordering,
  delay, and routers of the four usual kinds. Repeatable, no root, no real network.
- The Swift and Rust sides are checked against the same test vectors (`docs/away-vectors.json`, made by
  `tools/glide_away.py`).
- End to end on localhost: the real server, a real host and a real viewer through it, over sockets that a small
  in-process router stands between.
- Not testable here: real home routers, mobile networks, WinHTTP and URLSession against a real certificate.
