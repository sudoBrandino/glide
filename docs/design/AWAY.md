# Design: reaching your own computer from anywhere

Status: **built, for v1.** Needs its own security review before it merges.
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

**Ring and answer** are sealed with the pair secret and carry only random numbers for this call's keys. The two exchange
their network addresses afterwards, inside the tunnel.

**The tunnel** numbers, encrypts and authenticates every packet with keys of this call. The same packets go
through the server or directly, so moving between the two loses nothing. If the direct path goes silent for
2.5 s (another Wi-Fi, a closed lid), the tunnel goes back to the server and looks for a new direct path.

**In the apps**, a viewer first dials the known address. If that hasn't connected after 0.7 s, it also rings.
The first one that works wins. At home the server is normally never contacted by the viewer. A different computer
that happens to have the same address in a café network fails the key check, as today, and the other way goes on.

**Handing over the link.** After `ServerHello` the host says in the encrypted session where it can be reached
(`AwayServer`, PROTOCOL.md §3.9), and the viewer keeps that **for this computer only**. If the host has no server
and hasn't turned this off, a viewer that has one offers its own. A viewer offers only a server that a person set on it, never one it learned. A host that listens
only on Tailscale or on one address counts as turned off here. Never in managed or view-only sessions. A link that
somebody typed is never replaced by one from the other side.

**Nobody becomes reachable unnoticed.** When a computer takes a link from the other side, it says so on its own screen: a notice
that stays until somebody has seen it, with the server's name, who it came from, and a button to turn it off. Settings
shows the same for as long as it is on. **Off is a choice that stays**: the computer then answers "off", and no viewer can turn it
on again, only a person at the settings (or whoever can edit the config file). Turning it off, or changing the server, also ends
every session that came about through the server, at once and also when it runs directly.

**A server lasts as long as the computer that gave it.** The host stores the giver's key with the link. When that computer is removed, on
the settings page, on the command line or by editing the file, the host leaves its server and says so. It checks when a computer is
removed, at every start and every few seconds. A link that a person typed there stays.

## The server

`glide-meet`: one program, one small config file, a container file. No database; it writes nothing to disk.
Everything it knows is in memory and gone when a connection ends.

Limits, all in the config, with these defaults:

| Limit | Default |
|---|---|
| Connections in all / per address | 2000 / 32 |
| Connections that haven't shown a key yet, in all / per address | 256 / 8 |
| New connections per address, each minute | 60 |
| Boxes per connection | 64 |
| Rings per connection / per address, each minute | 12 / 30 |
| Calls at once per connection | 4 |
| Relay speed per call | 20 Mbit/s |
| Relay speed for the whole server | 200 Mbit/s |
| Relayed per access key and day | 100 GB |
| Longest relayed call | 24 h |
| Relaying at all | on (`relay = false`: introductions only) |
| STUN answers each second, in all / per address | 50,000 / 20 |

With IPv6 an address is a `/64`. Connections and attempts are also counted per `/48`, which gets four times as much.
Only an attempt that the `/64` may still make counts there, so one `/64` uses at most a quarter of its neighbours' share. Connections without a key have
places of their own: when those are full, the oldest goes, so a crowd that connects and says nothing keeps nobody out.

A slow receiver never makes the server collect data: each connection has a queue of 512 KiB, and what doesn't
fit is dropped, as a router would. Each message counts with 64 bytes more than it has, for what keeping it takes. The tunnel repairs what was
dropped. Whoever rings on and on after "too many" is disconnected. The Compose file gives the server 512 MB at most.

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
| Stranger on the internet | Open connections, guess keys, send UDP to the STUN port | Use the relay, list or find computers: a 128-bit key comes first, and an address gets 60 tries a minute. There is no longer ban for wrong keys: one device with an old link would lock out a whole home, and such a key can't be guessed. STUN answers are never larger than the question, so they are no use for flooding others |
| Someone who has the link but isn't paired | Use the server's capacity within its limits | Reach, see or find a computer: no box number, no pair secret. Never reaches Glide's own handshake |
| Whoever runs the server, or took it over | Everything in the list above; block or delay; replay or invent rings | Read, change or start a session, or put itself in between: ring, answer and tunnel are sealed with the pair secret, and inside runs Glide's handshake with pinned keys. Rings can't be used against others, see below |
| Network in between (Wi-Fi, provider) | See that a meeting point is used, sizes and times, block it | The same as today: read or change nothing |
| A paired computer that was taken over | What it can do today. As a host: name another server **for itself**. As a viewer: give a server to a host that has none, until it is removed there | Send your viewers to its server for *other* computers: a link from a host counts only for that host |
| A removed (unpaired) viewer | Still compute its old box number, and use the server as anybody with its link can | Ring the host: it stopped waiting there. Keep it at a server of its own: the host leaves that one, too, and the host's other viewers forget it when they next connect to that host. A new key for the server locks it out there ([how](../../meet/README.md#lock-somebody-out)) |
| A program on the computer itself | What it can do today | The loopback sockets inside the app accept only the app's own ends, as for Glide Cloud |

### Same key, second use

The pair secret comes from the X25519 keys that Noise uses. That is safe here, for these reasons:

- **Another input.** Noise XX mixes `ee`, `es` and `se`: always at least one fresh key. The pair secret is the product of the two *long-term*
  keys, which XX never computes for itself.
- **Another function.** The product is never used or sent as it is. It goes into HKDF-SHA256 without a salt, and the label `glide away pair v1` and both public
  keys say what the output is for. Noise puts its products into HKDF with a running chain key as the salt, which starts from the
  protocol's name and is never empty, and with no label. So the two never compute the same thing, and learning one output says
  nothing about the other.
- **No oracle.** Somebody can start a handshake with a host and give a paired viewer's public key as their "fresh" key. The host then computes
  the same product as `es`. All that comes back is a sealed message whose key also depends on `ee`, for which they'd need the
  viewer's private key. In the other direction, a ring is opened with a key that no handshake produces.
- **Labels.** Every key made from the pair secret has its own label (`box`, `ring`, `answer`, `tunnel v2h`, `tunnel h2v`), so a sealed ring never
  opens as an answer, and nothing sent one way opens in the other. The origin is in the box, the box in the ring's tag, `n_v` in the
  answer's tag, and both random numbers in the tunnel's keys.
- **Zero.** A public key of low order makes the product all zero, the same for everybody. All implementations check for it and refuse the
  pair. Pairing refuses such keys already, and the vectors hold them.
- Glide Cloud's enrollment uses the same key with a server's key and its own label. The same reasons hold.

What it costs: whoever steals one computer's private key can compute its pair secrets, past ones too. That thief can already pretend to be the
computer today. What they'd gain from recorded traffic is the tunnel's bookkeeping and addresses, not the session, which has forward secrecy of its own.

### A hostile server and rings

Could someone who runs a server use the hosts connected to it to flood somebody else? The rules (AWAY_PROTOCOL.md §2, §4.3):

- A ring names no address. The only thing it can cause is one answer, back to the server.
- The host sends UDP to an address only after a packet arrived that needs this call's keys. Those depend on a random number the host has just made,
  so an old ring gets nowhere.
- Addresses come from the paired computer, inside the tunnel. Until one has answered, it gets at most 36 packets of 62 bytes in 10 s and then one
  every 5 s, never on a port under 1024 and never in the ranges listed there. Addresses are tried again after a direct path was lost.
- An answer counts only with the 64 random bits of the question. A paired computer gone bad can forge the source of its packets, but it can't make
  somebody else's address look as if it had answered, so the session is never sent there.
- The server names the STUN servers. A host asks at most 4, three small questions each, and only during a real call, on public addresses.
  So a server can also make up the "own" address that a computer learns from them. The computer passes it on, and the paired one sends its few
  small packets there, within the same limits as above.
- Rings are limited per viewer and in total, and at most 2 tunnels wait for their first packet, one for each viewer. A viewer has at most 3 of the 4
  tunnels, so another one always finds a place.
- A link from another computer must be `https`, so it can't point a computer at a program of its own.

### What gets better, what gets worse

- **Better than an open port:** the host listens on nothing new. A stranger can't even start Glide's handshake
  through this path, because rings from anyone but a paired viewer don't open.
- **Worse than not having it:** a paired viewer that is stolen can now reach the host from anywhere, not only from
  home. *Remove* on the host ends that at once, as always, and the host leaves a server that this viewer gave it. The settings page says so.
- **New code that reads bytes from the network** in the apps: server messages, STUN answers, tunnel packets.
  Nothing in a tunnel packet is looked at before its tag is checked. All three parsers are small, bounded and
  fuzzed.
- **Forward secrecy:** the session has it, as today. The outer layer doesn't: whoever records everything and later
  steals a private key could read the addresses in rings and the tunnel's bookkeeping, not the session.

## The tunnel

The riskiest part, because it replaces TCP. Rules first, then how it is checked.

**Packet size.** Always at most 1200 bytes of UDP payload, 1248 with IPv6 and UDP headers. Every IPv6 path must carry 1280, and practically every IPv4 path and VPN does. There
is no search for larger packets in v1. A path that carries less is noticed: only a full-size `Ping` that was answered proves a path, so such a path is never
used, and the session stays on the server.

**How fast.** TCP finds a link's limit by filling the router's queue until it overflows. With a home upload that adds 100 ms and more to every key press. So the
tunnel goes by delay: it grows while the round trip stays near its lowest, and steps back when a queue builds up. If another program fills the queue all the time,
slowing down doesn't make it shorter. The tunnel notices that after four tries and then behaves like TCP for 10 s, so it gets a share instead of giving up everything. Every
8 s it lets its own queue run empty once, to see the real lowest round trip again.

**Loss** means "too fast" only if going slower helps. Wi-Fi and mobile links lose a few percent whatever the speed. After a cut the tunnel looks whether the loss went down; if not, it
stops reacting to that much of it for 10 s, then checks again. If it did, the window grows back on TCP's own curve. Without this, 5% loss would push any TCP-like sender to a crawl; without the check, the tunnel would crush TCP connections
on links with short queues.

**Retransmission** has limits: a lost piece is sent again at most once per round trip, silence doubles the waiting time up to 1 s, and after 10 s without any packet from
the other side the tunnel ends. Nothing is sent again for a tunnel that is over.

**Memory** has limits: 4 MiB of unacknowledged data to send, 4 MiB of received data not yet passed on, 64 gaps in the list of received packets, 12 addresses, 512 KiB waiting for the
server's connection. What the app has to send stays in its own socket until it is nearly due (32 KiB or a quarter of the window ahead), so keys don't wait behind a file. When a buffer is full, the app's own socket fills up, and the host's normal handling of a slow connection takes over (it skips pictures).

**Beside UDP video** (two senders on one path): video has its own speed control, which steps back at 25 ms of queueing and grows only under 8 ms. If the tunnel kept to its usual 10 to 20 ms, a file copy would keep the video from ever
growing. So while video datagrams go out on the path, the tunnel yields: it grows only under 4 ms and shrinks above 8 ms. Video takes what it needs, files take the rest, and keys and sound are
so small that they always fit into the smallest window.

**Checked in the simulated network, against a TCP model (CUBIC) on the same link:**

| Case | Must hold (tests) | Measured |
|---|---|---|
| Clean link, 5 to 20 Mbit/s, 10 to 100 ms round trip | at least 90% of TCP's speed, on average under 40 ms in the queue | about 97%, 10 to 20 ms |
| Beside one TCP stream, on 10 Mbit/s | TCP keeps over half of the link (over a quarter when the queue holds only 20 ms); the tunnel gets at least 8% | |
| 5% loss, 200 ms, 20 Mbit/s | every byte arrives, at 2 Mbit/s or more | 16 Mbit/s; TCP 0.4 |
| Reordering by 20 ms, 20 Mbit/s | every byte arrives, at 10 Mbit/s or more | 19 Mbit/s |
| Path change in the middle of a file (direct lost, relay, another direct path) | every byte arrives, no more than 3.5 s of standstill | |
| File beside UDP video | video keeps at least 90% of its bitrate, and the file gets half of the rest | video keeps all of it |

A simulation isn't a home network. How the tunnel does on real Wi-Fi, mobile networks and DSL uploads is the first thing to test outside.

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
- End to end on one computer, with real sockets: the real server, host session and viewer session. One test pairs at home,
  hands the link over, and reaches the host from away, with the picture on the direct path.
- Not testable here: real home routers, mobile networks, WinHTTP and URLSession against a real certificate.
