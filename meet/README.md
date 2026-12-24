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
docker compose build meet
docker compose run --rm --no-deps meet init https://meet.example.org --docker > config.toml
chmod 644 config.toml
echo GLIDE_MEET_HOST=meet.example.org > .env
docker compose up -d
docker compose exec meet /glide-meet link
```

The program runs in its container as a user of its own, without any rights, so it can only read a `config.toml` that everybody
may read. The last line prints the link. Paste it into Glide's settings on **one** of your computers. The others get it the
next time they are connected.

Treat the link like a password for your server. Somebody who has it can't reach your computers, but can use your
server for their own.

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

## The config

| Line | What it does |
|---|---|
| `url` | Where the apps reach the server. Goes into the links |
| `listen` | Addresses and ports, for example `["[::]:443"]` (IPv4 and IPv6) |
| `certificate`, `private_key` | PEM files. Leave out behind a proxy |
| `trusted_proxies` | Addresses of your web proxies. Keep it to exactly those: they may connect without HTTPS, and what they say about who is calling is believed |
| `keys` | Access keys. One link each, printed by `glide-meet link`. Remove one and restart to lock its users out |
| `stun_listen` | UDP address that tells computers what they look like from outside |
| `stun` | Other servers for that, up to 4, for example `["stun.example.net:3478"]` |
| `relay` | `false`: only introduce computers, never carry their bytes. About one session in five then doesn't connect |

Under `[limits]`, with what applies if you leave a line out:

| Line | Default | |
|---|---|---|
| `connections`, `connections_per_address` | 2000, 32 | At once |
| `connects_per_address` | 60 | New ones each minute |
| `rings_per_connection`, `rings_per_address` | 12, 30 | Calls started each minute |
| `calls_per_connection` | 4 | At once |
| `call_mbit`, `total_mbit` | 20, 200 | Speed through the server: each call each way, and everything together |
| `gigabytes_per_key_and_day` | 100 | Carried for each key |
| `call_hours` | 24 | After this the server lets go of a call |

It writes nothing to disk. Every 10 minutes it prints how many connections and calls there are and how much it carried, never
who or from where.

## Where it is in the code

`src/hub.rs` is the whole logic, without sockets. `src/server.rs` has the sockets. The protocol is in
[docs/AWAY_PROTOCOL.md](../docs/AWAY_PROTOCOL.md), the reasons and the threat model in
[docs/design/AWAY.md](../docs/design/AWAY.md). `cargo test` runs it against a client that isn't Glide's.
