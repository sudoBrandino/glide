# glide-meet: a meeting point for Glide

With this small server you can reach your own computer from anywhere: without Tailscale, and without opening
a port on your router. It introduces two computers that are already paired. Where they can't reach each
other directly, it passes their encrypted bytes on.

You need a small machine on the internet with a name (`meet.example.org`) that points to it, and one that
lets in TCP 443 and UDP 3478. The cheapest one you can rent is enough. **You don't have to trust the machine or whoever runs it** with
your screen or your files: it can't read a session, change it or start one. What it does learn is
[listed here](../docs/design/AWAY.md#what-the-server-learns).

## Set it up with Docker

```
git clone https://github.com/sudoBrandino/glide && cd glide/meet/docker
echo GLIDE_MEET_HOST=meet.example.org > .env
docker compose build meet
(umask 077; docker compose run --rm --no-deps meet init https://meet.example.org --docker > config.toml)
sudo chown 65532 config.toml
docker compose up -d
docker compose exec meet /glide-meet link
```

Put the name of your machine in both places where it says `meet.example.org`. Docker Compose needs `.env` for every one of these commands,
so write it first.

The program runs in its container as a user of its own (65532) without any rights. So `config.toml`, which has the access key,
belongs to that user, and nobody else on the machine can read it. Other containers often use the same number, so don't give them this folder.
The last line prints the link. Paste it into Glide's settings on **one** of your computers. The others get it the
next time they are connected.

Treat the link like a password for your server. Somebody who has it can't reach your computers, but can use your
server for their own.

The network in `compose.yml` has IPv6. If Docker says that it can't create it because the machine has none, take out the four lines
with `ipv6` or `fd47:`.

## Lock somebody out

A computer that you removed in Glide can't reach yours any more, but it still knows the link of your server. If you don't trust it, make
a new key:

1. `docker compose exec meet /glide-meet init https://meet.example.org --docker` prints a config with a new key. Put that key in the place
   of the old one in `config.toml`.
2. `sudo chown 65532 config.toml`. Some editors make a new file, which then belongs to you or root, and the server can't read it.
3. `docker compose restart meet`, then print the link as above.
4. Paste the new link on **each** of your computers. One that has a link already doesn't take another one by itself.

If somebody broke into the server, build it anew first, with `docker compose build --no-cache --pull meet` and
`docker compose up -d --force-recreate`, and then make a new key as above. If they got into the machine itself, set up a new one.

## Without Docker

```
cd meet && cargo build --release
target/release/glide-meet init https://meet.example.org > config.toml
target/release/glide-meet run --config config.toml
```

Give it a certificate in the config, or put a web proxy in front (`init … --behind-proxy`). A renewed certificate is
picked up without a restart. Without a certificate it answers only this computer and the proxies in `trusted_proxies`,
because the access key must never cross the internet in the open.

A proxy must pass WebSockets on and set `X-Forwarded-For`, as Caddy does by itself. UDP 3478 doesn't go through the
proxy.

Caddy keeps no list of who connects, but the errors it prints can have a caller's address in them. Docker keeps those until the container
is made anew (`docker compose up -d --force-recreate caddy`).

## The config

| Line | What it does |
|---|---|
| `url` | The public HTTPS address used in links, for example `https://meet.example.org:8443`. Use an ASCII DNS name, IPv4 address or bracketed IPv6 address. Leave off any path. For local tests, HTTP works on `127.0.0.0/8` and `[::1]` |
| `listen` | Addresses and ports, for example `["[::]:443"]` (IPv4 and IPv6) |
| `certificate`, `private_key` | PEM files. Leave out behind a proxy |
| `trusted_proxies` | Addresses of your web proxies. Keep it to exactly those: they may connect without HTTPS, and what they say about who is calling is believed |
| `keys` | Access keys. One link each, printed by `glide-meet link`. Remove one and restart to lock its users out |
| `stun_listen` | UDP addresses where this server answers STUN, for example `["[::]:3478"]`. By default the apps use the host from `url` and the first UDP port |
| `stun` | Overrides the servers advertised to apps. Give up to four addresses with ports, for example `["stun.example.net:3478", "[2001:db8::1]:3478"]`. Use `[]` to advertise none |
| `relay` | `false`: only introduce computers, never carry their bytes. About one session in five then doesn't connect |

Under `[limits]`, with what applies if you leave a line out:

| Line | Default | |
|---|---|---|
| `connections`, `connections_per_address` | 2000, 32 | At once |
| `connects_per_address` | 60 | New ones each minute |
| `strangers` | 256 | Connections that haven't shown a key yet, at once. When there are more, the oldest has to go. One address gets 8 of them |
| `rings_per_connection`, `rings_per_address` | 12, 30 | Calls started each minute |
| `calls_per_connection` | 4 | At once |
| `call_mbit`, `total_mbit` | 20, 200 | Speed through the server: each call each way, and everything together |
| `gigabytes_per_key_and_day` | 100 | Carried for each key. Everybody with the same link shares it |
| `call_hours` | 24 | After this the server lets go of a call |

With IPv6, one line has a whole range of addresses. A `/64` counts as one address here, and connections and attempts are also
counted for each `/48`, which gets four times as much. One `/64` can use at most a quarter of that.

It writes nothing to disk. Every 10 minutes it prints how many connections and calls there are and how much it carried, never
who or from where.

## Where it is in the code

`src/hub.rs` is the whole logic, without sockets. `src/server.rs` has the sockets. The protocol is in
[docs/AWAY_PROTOCOL.md](../docs/AWAY_PROTOCOL.md), the reasons and the threat model in
[docs/design/AWAY.md](../docs/design/AWAY.md). `cargo test` runs it against a client that isn't Glide's.
