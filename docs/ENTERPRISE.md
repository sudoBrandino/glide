# Glide for organizations (Glide Cloud)

Status: draft, normative for the managed-mode code in `mac/` and `windows/` and for the Glide Cloud
service's client-facing behaviour. If code and this file disagree, fix one of them. The service
itself is developed and operated separately; its internals are not part of this repository. The peer-to-peer wire protocol is unchanged and
stays in [`PROTOCOL.md`](PROTOCOL.md); this file specifies what sits around it.

Glide Cloud is a hosted service on Cloudflare (Workers, Durable Objects, D1). It gives an
organization single sign-on, central device enrollment and policy, a relay so machines connect
from anywhere without opening ports, and an audit log. **The organization hosts nothing**: it
deploys the signed apps with its MDM, points them at Glide Cloud with a managed setting, and
registers Glide Cloud as an app in its identity provider.

LAN mode (the rest of the docs) keeps working for personal use. A device is in **managed mode**
once it has a cloud enrollment; an org setting can then turn LAN mode off on it (§7).

## 1. Goals and non-goals

Goals:

- People, not machines, are authorized: every session is tied to a user signed in through the
  org's identity provider (OIDC: Microsoft Entra ID, Okta, Google Workspace, any compliant IdP).
- Central control of who may reach which machines, with which permissions (view only, clipboard,
  file transfer, audio), and whether the person at the host must approve.
- Reachability without inbound ports, VPN or port forwarding: both ends dial out over HTTPS (443)
  through the org's proxies.
- End-to-end encryption is kept: the relay and the cloud never see screen, input, clipboard or
  file contents (§3).
- A complete, exportable audit trail of sign-ins, sessions, approvals, file transfers and admin
  changes.
- Silent deployment: signed and notarized packages, managed configuration (macOS configuration
  profiles, Windows Group Policy / Intune), a PPPC profile for the Mac's privacy permissions.

Non-goals for this version: SAML (OIDC only), SCIM (users and groups come from ID-token claims at
sign-in), UDP transport, session recording, several viewers at once, a direct-LAN fast path for
managed sessions (they are always relayed).

## 2. Components

```
 viewer app ──HTTPS──► glide-cloud Worker ◄──HTTPS── host app
     │                  │  API (/v1/...), console (/console), OIDC (/auth/...)
     │                  ├── D1 "glide"     orgs, users, devices, policies, sessions, audit
     │                  ├── DO DeviceHub   one per device: presence, push
     │                  └── DO Relay       one per session: byte pump
     └──────wss──► Relay DO (session S) ◄──wss──────┘
                   Noise XX + records end to end inside
```

| Piece | What |
|---|---|
| Glide Cloud | The hosted service: API, admin console, OIDC client, and the `DeviceHub` (one per device: presence, push) and `Relay` (one per session: byte pump) Durable Objects, with state in D1. Developed and operated separately from this repository |
| Client, Rust | `windows/src/cloud/`: managed config, API client, hub, relay bridge, grants. WinHTTP on Windows (system proxy and trust store) |
| Client, Swift | `mac/Sources/GlideCore/Cloud/` plus glue in `glide-host` (the Glide app, viewer code under `Viewer/`). `URLSession` (system proxy and trust store) |

## 3. Trust model

### 3.1 What changes from LAN mode

In LAN mode a viewer is trusted because both users compared a pairing code once (PROTOCOL.md
§2.4). In managed mode **the org's Glide Cloud tenant is the authority** on which viewer key may
connect to which host, one session at a time:

1. Each device keeps its own X25519 static key exactly as today. The private key never leaves it.
2. At enrollment the device registers its **public** key and receives a device token (§5.1).
3. For each session the cloud tells the viewer the host's public key and tells the host the
   viewer's public key: a **session grant** (§6.3).
4. Noise XX runs end to end through the relay. The viewer refuses a host whose key isn't the one
   the cloud named; the host refuses a viewer whose key isn't the granted one. No pairing code.

### 3.2 What the cloud can and cannot do

- It **can** authorize a viewer key for a host; that is its job. Whoever controls the org's
  tenant (an org admin, or the Glide Cloud operator) can therefore grant a session. Mitigations:
  every grant is audited before it is delivered; `approval: "required"` makes the person at the
  host confirm; the host shows a persistent "NAME (email) is connected" indicator and can end the
  session at any time.
- It **cannot** read session contents, impersonate an enrolled device to another device (it holds
  no private keys), or reach a device that isn't connected to its hub.
- A stolen device token lets the thief act as that device toward the cloud. It is stored next to
  the static key with the same protection (a 0600 file on the Mac, DPAPI on Windows; §11.3). Revoking a device in the
  console closes its hub and any relay session at once.

### 3.3 Transport security

Client↔cloud traffic is HTTPS/WSS (TLS 1.2+, terminated by Cloudflare), validated against the OS
trust store so an org's TLS-inspection root works. Glide's Noise layer is independent of TLS and
is what protects session contents.

## 4. Tenancy and roles

- **Org**: a customer, with a slug, a name, an OIDC configuration, allowed email domains,
  settings (§7) and policies (§8).
- **User**: created at first SSO sign-in, identified by OIDC `iss` + `sub`. Email, name and groups
  (claim name configurable, default `groups`) are refreshed at each sign-in.
- **Role** (console access): `owner`, `admin`, `auditor` (read only, can export audit), `member`
  (no console). Mapped from IdP groups in org settings (`role_groups`) or granted explicitly. The
  bootstrap admin (§5.4) is `owner`; the last owner can't be removed.
- **Device**: an enrolled installation with `kind` `host` or `viewer` (a machine running both
  apps is two devices), a name, platform, app and OS version, tags, and its public key.
- **Enrollment token**: org-scoped secret admins put in the MDM profile, with optional default
  tags, expiry and maximum uses; revocable.

## 5. Flows

### 5.1 Device enrollment

1. The app reads its managed configuration (§11): `CloudURL`, `EnrollmentToken`, optional
   `DeviceName` and `Tags`.
2. With no stored enrollment (or one for a different `CloudURL`) it asks for a key challenge,
   `POST /v1/enroll/challenge` with the token, its kind and public key, and computes the proof
   below.
3. It calls `POST /v1/enroll` with the token, its kind, public key, name, platform, OS and app
   version, and `proof: {challenge_id, mac}`.
4. The cloud checks the token and the proof, creates the device and returns `device_id`,
   `device_token` and the effective settings. Audit: `device.enrolled`.
5. The app stores the enrollment (§11.3) and connects to the hub.

Enrolling again with the same public key, a valid token and a valid proof returns the existing
device (a fresh `device_token` replaces the old one). Without a proof that re-enrollment is
refused with `401 proof_required`, so an enrollment token and a device's public key are not
enough to take that device over. A first enrollment is accepted without a proof (a proof that is
sent is checked); both apps always send one. A revoked device is not brought back: enrolling its
key again is refused with `409 device_revoked`.

**Proof of possession.** The device key is X25519 and can't sign, so the proof is a MAC keyed by a
Diffie-Hellman with an ephemeral key the cloud makes for the challenge. The challenge answer
gives `challenge_id`, `server_public_key` (64 lowercase hex) and `expires_at`; it can be used once,
within 120 s, for the same org, kind and key. The device computes:

```text
shared = X25519(device_private_key, server_public_key)     (refuse an all-zero result)
info   = "glide-enroll-pop-v1\n" + origin + "\n" + challenge_id + "\n" + kind + "\n"
         + public_key + "\n" + server_public_key            (keys as 64 lowercase hex)
key    = HKDF-SHA256(ikm = shared, salt = "glide-enroll-pop-v1", info = info, length = 32)
mac    = hex(HMAC-SHA256(key, info))                         (64 lowercase hex)
```

`origin` is the `CloudURL` in origin form, `https://host[:port]`: lowercase, the default port left
out, no trailing slash. It binds the proof to one service, so it must be the address the service
knows itself by (its public origin). The cloud keeps only a hash of the expected MAC and discards
its ephemeral private key. A proof that is wrong, expired, already used, made for another origin
or for another key, kind or org is refused with `401 invalid_proof`; the enrollment token keeps
working in every refused case.

### 5.2 User sign-in on a viewer (device authorization grant)

The viewer never handles passwords. It uses the OAuth 2.0 device authorization grant (RFC 8628)
shape against Glide Cloud, which runs OIDC (authorization code + PKCE) with the org's IdP:

1. `POST /v1/auth/device/start` (device token) → `{device_code, user_code, verification_uri,
   verification_uri_complete, interval, expires_in}`.
2. The app opens `verification_uri_complete` in the default browser and shows `user_code`.
3. `/auth/device?user_code=…` redirects to the org's IdP; after `/auth/callback` a Glide Cloud
   page asks "Sign in to Glide on DEVICE-NAME?" (shows the code to compare) with Approve / Deny.
4. The app polls `POST /v1/auth/device/token` every `interval` seconds and gets
   `{user_token, expires_in, user}` once approved.
5. The user token is bound to that viewer device and is only accepted together with that device's
   token. Lifetime: `user_session_hours` (default 12). Audit: `user.signed_in`.

### 5.3 Starting a session

```
viewer                          cloud                             host (hub connected)
POST /v1/sessions {host_id} ──► policy check, insert session,
                                audit session.requested
                                hub: session_offer ─────────────►  approval prompt if required
                                ◄──────────────────────────────── session_answer {accept}
◄── 201 {session_id, relay_url, audit session.approved / denied
    ticket, host key, perms}
wss relay (viewer ticket) ────────────► Relay DO ◄─────────────── wss relay (host ticket)
Noise XX, viewer = initiator, through the relay; host checks viewer key == grant
records (PROTOCOL.md §2–6, unchanged)
close ────────────────────────► Relay DO: session.ended (duration, bytes, who closed)
```

- `POST /v1/sessions` waits for the host's answer: up to 60 s when approval is required, 10 s
  otherwise. No answer → `504 host_no_answer`. Host not on its hub → `409 host_offline`.
- The host's relay ticket comes in the offer; it opens the relay only after accepting.
- Tickets expire 120 s after issue (they only open the relay socket).
- A session ends when either socket closes, when `session_max_minutes` passes, when an admin ends
  it, or when either device is revoked.

### 5.4 Org onboarding (operator-provisioned)

1. The Glide Cloud operator creates the org (slug, name, owner email) and sends the owner a
   one-time **setup link** (`/setup/<token>`, valid 7 days).
2. The owner opens it and enters the OIDC issuer URL, client ID, client secret and allowed email
   domains; the page shows the redirect URI to register (`https://<cloud>/auth/callback`). The
   cloud validates the issuer with OIDC discovery.
3. The owner completes a test sign-in. The ID token's `email` must equal `owner_email` (and be
   `email_verified` when the IdP sends that claim). They become `owner`; the link is consumed.
4. Afterwards the console is at `/console`: enter the org slug or a work email, then SSO.

If an org loses access to its IdP, the operator issues a new setup link (audit
`org.setup_link_issued`, actor `operator`).

## 6. Wire formats

API bodies are JSON (`application/json; charset=utf-8`). Times are RFC 3339 UTC strings. IDs are
opaque: a prefix (`org_`, `usr_`, `dev_`, `ses_`, `pol_`, `enr_`, `evt_`) plus 26 random base32
characters. Errors look like

```json
{ "error": { "code": "host_offline", "message": "The host is not connected." } }
```

with a matching HTTP status. Clients ignore unknown fields.

### 6.1 Credentials

| Credential | Format | Sent as | Lifetime |
|---|---|---|---|
| Device token | `gd_` + 43 base64url chars (32 random bytes) | `Authorization: Bearer gd_…` | until revoked or re-enrolled |
| User token | `gu_` + 43 base64url chars | `X-Glide-User: gu_…` together with the device bearer | `user_session_hours` |
| Relay ticket | opaque URL-safe string, signed by the service; clients pass it on unchanged and never parse it | `?ticket=` on the relay URL (percent-encoded) | 120 s |
| Console session | 32 random bytes in cookie `glide_console` (`HttpOnly; Secure; SameSite=Lax; Path=/`); mutations also need the `X-CSRF-Token` header (or form field) from the page | cookie | 8 h idle, 24 h absolute |

The cloud stores only SHA-256 hashes of device, user, console, setup and enrollment tokens.
A ticket names one session, one role (host or viewer) and one device.

### 6.2 Device API

All with `Authorization: Bearer gd_…` unless noted; "user" = also needs `X-Glide-User`.

| Method & path | Request → response |
|---|---|
| `POST /v1/enroll/challenge` | no bearer. `{enrollment_token, kind, public_key (64 hex)}` → `201 {challenge_id, server_public_key (64 hex), expires_at}`: one use, 120 s (§5.1). Issued for any usable token and key, enrolled or not. Errors: `400 invalid_request` (also a public key that isn't a usable X25519 key), `401 invalid_enrollment_token`, `429 rate_limited` |
| `POST /v1/enroll` | no bearer. `{enrollment_token, kind, public_key (64 hex), name, platform ("macos"\|"windows"), os_version, app_version, tags?, proof?: {challenge_id, mac (64 hex)}}` → `201 {device_id, device_token, org:{id,slug,name}, settings}`. `proof` is required when the key is already enrolled (§5.1). Errors: `400 invalid_request` (also a non-canonical or low-order public key), `401 invalid_enrollment_token` (unknown, expired, revoked or used up), `401 proof_required` (the key is enrolled and no proof was sent), `401 invalid_proof` (wrong, expired, used, or for another origin, key, kind or org), `409 device_revoked`, `409 enrollment_conflict` (the same key enrolling concurrently: retry), `429 rate_limited` |
| `GET /v1/device` | → `{device_id, kind, name, tags, org, settings}`. Clients read the name, tags and org; they take settings only from `/v1/enroll` and the hub (§6.7) |
| `POST /v1/device/heartbeat` | `{app_version, os_version, name?}` → `204` |
| `POST /v1/audit` | `{events:[{type, ts, session_id?, detail}]}` (≤ 100) → `202`; only the client types of §9 |
| `GET /v1/hub` | WebSocket upgrade → hub (§6.4) |
| `POST /v1/auth/device/start` | viewer devices only → `{device_code, user_code, verification_uri, verification_uri_complete, interval, expires_in}` |
| `POST /v1/auth/device/token` | `{device_code}` → `200 {user_token, expires_in, user:{id,email,name}}`, or `400` with code `authorization_pending`, `slow_down`, `expired_token` or `access_denied` |
| `POST /v1/auth/signout` | user → `204` (revokes the user token) |
| `GET /v1/me` | user → `{user:{id,email,name,groups}, org}` |
| `GET /v1/hosts` | user → `{hosts:[{id, name, platform, tags, online, last_seen, permissions, approval}]}`: the hosts this user may reach and what a session would allow |
| `POST /v1/sessions` | user. `{host_id, view_only?}` → `201 {session_id, relay_url, ticket, host:{id,name,public_key}, permissions, approval_required, expires_at}`. Errors: `403 not_allowed`, `409 host_offline`, `403 denied_by_host`, `409 host_busy`, `504 host_no_answer` |
| `POST /v1/sessions/{id}/end` | user (the session's viewer) or the session's host device → `204`; idempotent: an already-ended session also answers `204`; a session the caller is not part of answers `404` |

`relay_url` is exactly `wss://<cloud>/v1/relay/<session_id>`, with no query, fragment or user
info (clients reject anything else); the client appends `?ticket=<ticket>`.

Errors use the envelope `{"error":{"code","message"}}`. Once a device is revoked, every
device-token call answers `401` with code `device_revoked`; that is the only `401` that means
revocation. Deleting a device in the console revokes it, so its token keeps answering
`device_revoked`. A device token the service doesn't recognise at all (malformed, never issued,
or from another deployment) answers `401` with code `invalid_device_token`. Any `401` other than
`device_revoked` (that code, no Glide envelope, a proxy or gateway, `unauthorized` on a user
call) is not a revocation: clients keep their credentials and retry with backoff (on a user call
the user token is gone and the user is signed out) and confirm with `GET /v1/device`. After 3
such confirmations in a row (`GET /v1/device` itself answering a non-revocation `401`), the app
shows "credentials refused" instead of "offline" and keeps retrying; the next answer from the
cloud clears it.

### 6.3 Session grant and permissions

The host's offer (§6.4) and the `POST /v1/sessions` response carry the same **permissions**:

```json
{ "control": true, "clipboard": "both", "files": "both", "audio": true }
```

- `control: false` = view only: the host drops all input messages, touch, pen and game controllers
  ([PROTOCOL.md](PROTOCOL.md) §3.10, §11) included, and refuses the viewer's file
  offers and clipboard pushes.
  The power commands and the privacy screen need `control`, too (§12.5). A managed session never learns the
  host's network cards, so it can't wake it.
- `clipboard`, `files`: `"both"`, `"to_host"`, `"to_viewer"` or `"off"`, from the data's point of
  view (`to_host` = viewer → host). Each side enforces both what it sends and what it accepts, so
  a modified peer can't get around the other side's check.
- `audio`: host → viewer system audio.
- `security_keys` (optional): security-key forwarding, `{"webauthn": false, "ctap": false,
  "agents": false, "smartcard": false}` ([SECURITY_KEYS.md](SECURITY_KEYS.md) §7.4,
  [PROTOCOL.md](PROTOCOL.md) §7.7). Only `true` allows a use; a missing object or key, or any
  other value, allows none without invalidating the grant, and `control: false` turns all of it
  off. Both apps honour it today; the cloud doesn't send it yet. To offer it, the cloud adds the
  object to policies' permissions, the host offer and the `POST /v1/sessions` response, caps it
  with an org setting `security_keys_allowed` (default `false`), and never lets a request raise
  it, like the other fields.

The host keeps a grant `{session_id, viewer_key, viewer_name, user:{email,name}, permissions,
expires_at}` in memory only and accepts exactly one Noise session from `viewer_key` while it is
live. It is never written to `pairedViewers`. The viewer pins `host.public_key` for target
`relay:<session_id>`, in memory only.

### 6.4 Hub protocol (`GET /v1/hub`, WebSocket, JSON text frames)

One JSON object per frame, with a `type`. Server → device:

| type | fields | meaning |
|---|---|---|
| `hello` | `device_id`, `settings`, `server_time` | first frame |
| `session_offer` | `session_id`, `viewer:{device_id,name,public_key}`, `user:{id,email,name}`, `permissions`, `approval` (`"none"`\|`"required"`), `relay_url`, `ticket`, `expires_at` | hosts only |
| `session_cancel` | `session_id`, `reason` | viewer gave up, admin ended it, or timeout |
| `settings` | `settings` (the keys that changed, or all of them) | org settings or policies changed |
| `revoked` | `reason` | delete the stored enrollment, end sessions, close |
| `ping` | `t` | every 30 s |

Device → server:

| type | fields |
|---|---|
| `session_answer` | `session_id`, `accept`, `reason?` (`"declined"`, `"busy"`, `"timeout"`, `"policy"`) |
| `session_state` | `session_id`, `state` (`"connected"`\|`"ended"`), `detail?` |
| `pong` | `t` |

With `approval: "none"` the host accepts at once unless it is busy with another session. With
`"required"` it shows a prompt: fixed text first, then the user's name and email on their own
labelled lines. **Decline** is the default button, Accept is enabled after 1 s, and the prompt
declines by itself after 50 s.

A `settings` frame's keys replace the current ones; a key it leaves out keeps its current value
(never the §7 default, so a partial frame can't turn LAN mode back on). A key of the wrong type
drops the frame. `hello` and `/v1/enroll` should carry the full object, but clients apply them
the same way: keys left out keep their current value, and with nothing known yet `lan_mode` and
`allow_local_pairing` stay off (§6.7). The `settings` in `GET /v1/device` are not applied.

Clients reconnect with exponential backoff (1 s doubling to 60 s, ±20 % jitter). A `revoked`
frame means the device is no longer enrolled. A `401` on the upgrade is retried with backoff;
the client asks `GET /v1/device` and treats the device as revoked only on `401 device_revoked`
(§6.2).

### 6.5 Relay protocol (`GET /v1/relay/{session_id}?ticket=…`, WebSocket)

- The ticket's `sid` must match the path and be unexpired, and its role must not already be
  connected; otherwise the upgrade is answered `401` or `409`.
- **Binary** frames are opaque bytes of the Glide stream (what would go over TCP). Frame
  boundaries mean nothing; order is kept per direction. Senders keep frames ≤ 1 MiB.
- **Text** frames are relay control, JSON, relay → client only: `{"type":"waiting"}` on connect
  while the other side is absent, `{"type":"peer_joined"}` to both once both are connected,
  `{"type":"peer_left"}` before the relay closes the remaining socket.
- A client sends no binary frame before `peer_joined`; the relay closes a socket that does
  (4002).
- The relay waits 60 s for the second side.
- Close codes: 1000 normal, 4001 ticket invalid, 4002 protocol violation, 4003 ended by an admin
  or revoked, 4004 peer did not join, 4005 session time limit.

### 6.6 Client-side relay bridge

The apps' session code runs on TCP streams. A managed session plugs the relay in with a loopback
**bridge**, so nothing below the transport changes:

1. Bind `127.0.0.1:0`, connect to it, accept. The accepted socket's peer port must equal the
   connecting socket's local port; otherwise close both and retry (another local process won the
   race). Close the listener.
2. Pump: socket → WebSocket binary frames (read up to 256 KiB, send as one frame), WebSocket
   binary → socket. Either side closing closes both.
3. Hand the other end to the existing code: the viewer treats it as a connection it dialed to
   target `relay:<session_id>`; the host treats it as a connection it dialed out (not charged to
   the inbound rate limiter, PROTOCOL.md §2.5). A relayed connection is never refused by the LAN
   rate limiter either: failed LAN handshakes from `127.0.0.1` must not block managed sessions.

Noise authenticates the peer whatever happens on the loopback hop.

### 6.7 Client behaviour (normative for both apps)

So that the Mac and Windows apps behave the same and fail safe:

- **Managed configuration source.** `CloudURL` and `EnrollmentToken` are honoured only when an
  administrator set them: on macOS only when `CFPreferencesAppValueIsForced` is true (a
  configuration profile), on Windows only from the `Policies` keys. A value a user or process
  wrote to ordinary preferences is ignored. `DisableLANMode` can only make things stricter: on
  macOS it is read from any preference source, on Windows from the `Policies` keys only (HKLM or
  HKCU).
- **Fail closed.** A device whose managed configuration names a Glide Cloud keeps LAN mode off
  (no listening, dialing or pairing) until it knows its org's settings: before the first
  enrollment answer, while the stored enrollment can't be read, after it was deleted or
  damaged, and after a revocation recorded without settings. An invalid `CloudURL` keeps LAN off
  too, and `DisableLANMode` keeps it off whatever the cloud says. An enrollment file that can't
  be read right now (locked, no permission) is retried with the enrollment backoff and never
  enrolled over; one that reads but doesn't decode is replaced by a new enrollment (the same key
  gets the same device, or `409 device_revoked`).
- **CloudURL** is an origin: `https://host[:port]` with no path, query or fragment (a lone `/` is
  allowed). Anything else is a configuration error. Plain `http` is accepted only when the host
  parses as a loopback IP address (`127.0.0.0/8`, `::1`).
- **Decoding.** Unknown fields are ignored. Missing optional or display fields take defaults (an
  offer without `user` is shown as "an organization user"). Missing permission fields mean the
  most restrictive value; missing `approval` means `"required"`. Settings from `hello`,
  `/v1/enroll` and `settings` frames are merged over the current ones (§6.4): a key left out
  keeps its current value. With nothing known yet (a first enrollment, a lost enrollment file),
  a missing key takes its §7 default except `lan_mode` and `allow_local_pairing`, which stay
  off; an empty or missing `settings` object therefore never turns LAN mode on. `GET /v1/device`
  settings are ignored, so a slow answer can't roll back a newer frame. A settings key of the
  wrong type drops that object (an enrollment then has no settings until `hello`). A frame or
  response missing a security field (`session_id`, a public key, `ticket`, `relay_url`) is
  rejected, and an offer is then declined with reason `policy`.
- **Offers.** A host declines an offer whose `expires_at` has passed (`timeout`), declines with
  `busy` without prompting while any session (LAN or managed) runs or files are copied over a
  connection for files only (PROTOCOL.md §15.1; one that is only open ends when the managed session
  is accepted), and declines with `policy` if
  `relay_url` isn't `wss://<CloudURL host:port>/v1/relay/<session_id>`. The grant's lifetime
  starts at acceptance and ends at the earlier of `expires_at` and acceptance + 120 s, on a
  monotonic clock (at most 16 grants are kept). After the prompt the host checks again for
  expiry, busy, pause and `min_app_version`.
- **One session.** From acceptance until the managed session ends, the host reserves its session
  slot. A LAN viewer that authenticates meanwhile is answered AuthResult busy (not counted as a
  failed attempt); a managed session never replaces a LAN session and is never replaced by one
  (it is declined `busy` if a LAN session holds the slot). A `session_cancel` closes the relay
  even while it is still opening or waiting for the viewer. A cancel that arrives before the
  host has started on the offer (its prompt or its accept) is remembered, and the offer is then
  dropped without an answer. On Windows the relay WebSocket connect itself (TCP, TLS, upgrade:
  at most 10 s each) can't be interrupted: a cancel during it takes effect when it returns, the
  socket is then closed and nothing is reported. If the host can't send its accept (the hub is
  down) it withdraws: no relay is opened and the slot is released; pausing while the relay waits
  for the viewer ends the session as ended by the local user and releases the slot too.
- **Prompts and labels.** Every display string from the cloud or a peer has controls, bidi
  marks and overrides, format characters, tag characters, variation selectors and invisible
  letters (Hangul fillers, braille blank, U+034F, U+FFFC) removed. Names are capped at 64
  characters with at most 4 combining marks per character, tags at 64 and 32 of
  them, cloud error messages at 200 and device codes at 16; an email is shortened in its local
  part, never its domain. The approval prompt says "see and control" or "see (view only)"
  according to `permissions.control`. Local logs never contain email addresses; ids and reasons
  from the cloud are cleaned before they are logged.
- **Browser.** The viewer opens only `https` URLs on the CloudURL's host.
- **View only.** With `control: false` the host still uses the viewer's size for scaling, but
  never changes its display mode or resolution because of the viewer; the viewer also doesn't send
  `SetDisplayPreference`. With `audio: false` the viewer doesn't send `AudioEnable(true)`
  (turning sound off is always allowed).
- **Permissions on the wire.** Each side filters what it sends and what it accepts. File
  messages belong to a transfer whose id says who sends the data (host ids have bit 31 set): every
  message of a forbidden transfer is refused whichever way it travels, except declines
  (`FileAnswer` with a nonzero status) and `FileCancel`. Pasting files copied on the host (PROTOCOL.md
  §6.7) needs both `clipboard` and `files` toward the viewer. Pasting files copied on the viewer's
  computer (§6.8) needs `control` and both toward the host. Each side drops the capability and
  refuses its messages otherwise, and pasted files are reported like other transfers. View only applies first: nothing the
  viewer would push, and no `FileCaps` / `ClipboardCaps` when nothing is left.
- **Revocation.** After a `revoked` frame or `401 device_revoked` (a `401` on the hub upgrade is
  confirmed with `GET /v1/device` first), the app deletes its credentials but keeps a record
  `{cloud_url, revoked: true, settings}` and keeps applying those last settings, across restarts,
  until the managed `CloudURL` is removed or changes. A bare `401` never revokes.
- **Cached settings (known limitation).** The last org settings are cached next to the
  enrollment so they apply at launch before the cloud answers: on macOS in a plain JSON file
  (`cloud-host.json` / `cloud-viewer.json`) in the user's Glide folder, on Windows
  DPAPI-protected under the same user. A user (or a
  process running as them) can edit that cache, for example to turn `lan_mode` back on until the
  next `hello` replaces it, or for good while the cloud is unreachable. The cache is a
  convenience for availability, not an enforcement boundary: `DisableLANMode` from MDM or Group
  Policy is the control to use when LAN mode must stay off on a device the user administers.
  Signing the settings (so a client can verify the cache came from the service) is future work.
- **LAN settings at runtime.** When `lan_mode` becomes false, both apps stop listening and dialing
  on the LAN, end any LAN session at once, and refuse LAN connections at admission. When
  `allow_local_pairing` is false (or `lan_mode` is false), neither app starts or accepts a
  pairing.
- **Retries.** Enrollment stops for good on `401 invalid_enrollment_token`, `409 device_revoked`
  or `401 proof_required` (shown as "update Glide": only another version can send the proof).
  A `401 invalid_proof` (the challenge expired or was used meanwhile) is tried once more at once
  with a fresh challenge. Other failures, including a second `invalid_proof` and a challenge
  the app can't answer, retry with backoff from 5 s doubling to 10 min (±20 % jitter). Device-code polling
  retries network errors, `429` and `5xx` (at least `interval` apart, backing off) until
  `expires_in`, and stops on any other error. An audit batch rejected with a `4xx` other than `401`
  or `429` is sent again in halves until the event at fault is alone; that one is dropped (logged
  locally and reported, §9) and the others go through.
- **Ending.** The viewer calls `POST /v1/sessions/{id}/end` whenever its side closes a session,
  including when it rejects the cloud's answer (the call is idempotent). Both apps report relay
  and handshake failures as `client.error`; a host whose relay fails after accepting also sends
  `session_state ended`. Pausing the host or quitting either app ends a managed session as ended
  by the local user (`session.local_end`); on quit (on the Mac: any exit, including Cmd-Q,
  logout, Restart and the `SIGTERM` that launchd, the installers and Homebrew send), queued audit
  events are sent first, waiting at most 2 s.
- **Refresh.** On each hub connection the app calls `GET /v1/device` to refresh its name, tags and
  org name (not its settings: those come from `hello` on the same connection).
- **View-only connect.** Both viewers offer "Connect" and "Connect (view only)".

## 7. Org settings (effective per device)

Returned by `/v1/enroll`, `/v1/device` and the hub's `hello` and `settings` frames. These are the
service's defaults for a new org; a client that is missing a key keeps its current value, and
with nothing known keeps `lan_mode` and `allow_local_pairing` off (§6.7):

```json
{
  "lan_mode": true,
  "allow_local_pairing": true,
  "owner_access": true,
  "user_session_hours": 12,
  "session_max_minutes": 480,
  "audit_file_names": true,
  "audit_retention_days": 365,
  "min_app_version": null
}
```

- `lan_mode: false`: the app neither listens on nor dials its LAN port; managed sessions only.
- `allow_local_pairing: false`: the LAN pairing window can't be opened. Already-pinned LAN peers
  still work while `lan_mode` is true.
- `owner_access`: enables the built-in owner rule (§8).
- `audit_file_names: false`: clients report file counts and sizes but not names.
- `min_app_version`: an older app says "update required" and refuses managed sessions. A
  leading `v`/`V` and a `-…`/`+…` suffix are ignored; a value that isn't dotted numbers
  (`latest`, `1.x`) can't be met, so it also means update required. Empty means no minimum.

A device's local `DisableLANMode` (§11) can only make this stricter.

## 8. Access policies

An org has an ordered list of rules. The first enabled rule that matches the (user, host) pair
decides; no match means deny.

```json
{
  "id": "pol_…",
  "name": "IT support",
  "enabled": true,
  "users": { "groups": ["it-helpdesk"], "emails": [] },
  "hosts": { "tags": ["staff-macs"], "device_ids": [] },
  "permissions": { "control": true, "clipboard": "both", "files": "to_host", "audio": false },
  "approval": "required",
  "session_max_minutes": 60
}
```

- `users` matches if the user is in a listed group or has a listed email (case-insensitive);
  `{"all": true}` matches every org user. An empty selector matches nobody.
- `hosts` matches a listed tag or device; `{"all": true}` matches every host.
- After the custom rules, a built-in **owner rule** (when `owner_access` is on): a host tagged
  `owner:<email>` is reachable by that user with full permissions and `approval: "none"`.
- `session_max_minutes` in a rule overrides the org setting when lower.
- `view_only: true` on a session request lowers `control` to false and `clipboard` and `files`
  to `"off"`. A request can never raise permissions.

## 9. Audit log

Each event: `{id, org_id, ts, actor:{type:"user"|"device"|"admin"|"operator"|"system", id, label},
type, target?:{type, id, label}, session_id?, ip?, country?, detail}`. `ip` and `country` come
from Cloudflare (`CF-Connecting-IP`, `request.cf.country`) for events the cloud observes.

Generated by the cloud: `org.created`, `org.setup_link_issued`, `org.sso_updated`,
`org.settings_updated`, `admin.signed_in`, `admin.role_changed`, `user.signed_in`,
`user.signed_out`, `user.sign_in_failed`, `device.enrolled`, `device.renamed`,
`device.tags_updated`, `device.revoked`, `enrollment_token.created`, `enrollment_token.revoked`,
`policy.created`, `policy.updated`, `policy.deleted`, `policy.reordered`, `session.requested`,
`session.denied` (`reason`: `not_allowed`, `declined`, `host_offline`, `timeout`, `busy`),
`session.approved`, `session.started` (both relay sockets joined), `session.ended`
(`duration_s`, `bytes_to_viewer`, `bytes_to_host`, `closed_by`), `session.terminated` (by an
admin).

Reported by clients through `POST /v1/audit`, attributed to the reporting device, accepted only
for a session that device is part of (or none): `session.file_sent`, `session.file_received`
(`count`, `bytes`, `names?`, `names_omitted?`, `partial?`), `session.clipboard` (`direction`,
`kind`: `text`|`image`, `bytes`; never contents; also when a viewer types its clipboard, §3.6 of
[PROTOCOL.md](PROTOCOL.md)), `session.local_end` (`by`:
`host_user`|`viewer_user`), `session.power` (`action`: `lock`|`sleep`|`sign_out`|`restart`|`shut_down`,
a command the host accepted), `session.privacy_screen` (`on`; when it ended, also `reason`:
`viewer`|`taken_back`|`not_allowed`|`not_locked`|`locked`|`failed`), `client.error` (`code`, `message`).

**Files.** A sender reports what it sent, however the transfer ended and whether or not the other
side confirmed it; that includes files copied on one computer and pasted on the other
([PROTOCOL.md §6.7 and §6.8](PROTOCOL.md)). One event covers the files whose contents were sent completely,
and one with `partial: true` a file that was cut short, where `bytes` is the part that was sent. A
receiver reports the files that arrived completely, also when the rest of the transfer didn't.

**Limits.** An event names at most 50 files or folders; `names_omitted` counts the others. Names
that would take the event over the service's 4096 bytes of `detail` are shortened in the middle
(`…`). Clients send every few seconds, and at once when 100 events wait. While that many wait,
repeats become one event: `count` and `bytes` are totals, `events` says how many it stands for, `ts`
is the first and `last_ts` the last. At most 1000 wait. Beyond that, the oldest `client.error` are
dropped first; then file events of the same session and direction become one event in the same way;
then the oldest `session.clipboard` and `session.local_end` are dropped, and a file event only if
nothing else is left. Dropped events are reported once the service can be reached, as a
`client.error` without a session: `code: "audit_dropped"`, `dropped` (how many), the number per type
(`session_clipboard`, `client_error`, …) and `since` (the time of the first). Events wait in memory:
those not sent when the app ends are lost.

The console filters by time, type, user, device and session, and exports CSV or NDJSON
(`GET /console/audit/export?format=csv&from=…&to=…`). A daily cron deletes events older than
`audit_retention_days`.

## 10. Data the service keeps

For an organization's privacy review. Glide Cloud stores, per org:

- the org's name, slug, settings (§7), policies (§8) and OIDC configuration (issuer, client ID,
  groups claim, allowed email domains; the client secret is encrypted at rest);
- users: IdP issuer and subject, email, name, groups, console role;
- devices: name, kind, platform, OS and app version, tags, public key, last-seen time and IP;
- sessions: who, which host, when, permissions, approval outcome, duration and byte counts;
- the audit log (§9), for `audit_retention_days`.

Device, user, console, setup and enrollment tokens are stored only as SHA-256 hashes. Session
contents (screen, input, clipboard, files, audio) never reach the service in readable form: the
relay carries only Noise ciphertext (§3). Every record is scoped to its org.

## 11. Managed configuration and local state

### 11.1 macOS

Preference domain `dev.brandino.glide`, read with `CFPreferencesCopyAppValue` (which sees
`/Library/Managed Preferences`, so a configuration profile sets it):

| Key | Type | Meaning |
|---|---|---|
| `CloudURL` | string | e.g. `https://glide.example.com` |
| `EnrollmentToken` | string | from the console |
| `DeviceName` | string | optional; default the computer name |
| `Tags` | array of strings | optional tags added at enrollment |
| `DisableLANMode` | bool | local override; can only be stricter than the org setting |
| `DisableUSBRedirection` | bool | `true`: the host never offers USB redirection, whatever host.json says ([USB_REDIRECTION.md](USB_REDIRECTION.md) §4.5); read from ordinary preferences too, since it can only turn something off; a value that isn't a boolean counts as `true` |

Bundle identifiers: `dev.brandino.glide.host` and `dev.brandino.glide.viewer`. A PPPC profile
template (`packaging/mdm/`) grants Accessibility and lets standard users approve Screen Recording
(Apple does not allow MDM to pre-grant it) for the host's Developer ID code requirement.

### 11.2 Windows

Registry, machine policy first, then user policy: `HKLM\SOFTWARE\Policies\Glide`, then
`HKCU\SOFTWARE\Policies\Glide`. Values: `CloudURL` (REG_SZ), `EnrollmentToken` (REG_SZ),
`DeviceName` (REG_SZ), `Tags` (REG_MULTI_SZ), `DisableLANMode` (REG_DWORD). ADMX and ADML
templates in `packaging/windows/admx/` work with Group Policy and Intune.

The first scope that has a `CloudURL` is used as a set (`CloudURL`, `EnrollmentToken`,
`DeviceName`, `Tags`): enrollment values in HKLM without a `CloudURL` are ignored (and logged).
`DisableLANMode` applies from either scope.

### 11.3 Enrollment state

- Mac host: `~/Library/Application Support/Glide/cloud-host.json` (0600, folder 0700).
- Mac viewer: same folder, `cloud-viewer.json`.
- Windows: `cloud-host.dpapi` / `cloud-viewer.dpapi` in `%APPDATA%\Glide`, next to the host's
  `host.json` and the viewer's `config.json` (DPAPI, current user). Every change (load, change,
  atomic replace or delete) holds an OS lock on an empty companion file (`cloud-viewer.dpapi.lock`,
  `cloud-host.dpapi.lock`), so the app and its session windows never save over each other.
- Cached settings (the startup LAN decision, `--bench`, the Windows app's reverse-connect
  listener) count only from a record for the same CloudURL that is a usable enrollment (a
  `device_id` and a `gd_` token) or a revocation record. Anything else means "not known" (LAN off).

Content: `{"cloud_url", "org_id", "device_id", "device_token", "enrolled_at"}`; the viewer also
keeps `user_token` and `user_token_expires` there so a restart within the token lifetime doesn't
force a new sign-in (a user token whose expiry is missing or unreadable is not used). An
enrollment answer is saved only if it has a valid `device_id` and a `gd_` token.

## 12. Limits

| Limit | Value |
|---|---|
| Relay frame | ≤ 1 MiB |
| Session request wait | 60 s with approval, 10 s without |
| Relay ticket lifetime | 120 s |
| Wait for the second relay peer | 60 s |
| Device code lifetime / poll interval | 600 s / 5 s |
| Audit batch | ≤ 100 events, ≤ 256 KiB |
| Enrollment challenge | one use, 120 s |
| Rate limits | 120 requests/min per device; 10/min per IP on `/v1/enroll` and `/v1/enroll/challenge` together (an enrollment makes two requests) and on `/auth/*`; 60/min per IP on all of `/v1/*` (clients behind one address share it) |

## 13. Operating Glide Cloud

Glide Cloud is operated by the Glide maintainers on Cloudflare (Workers, Durable Objects, D1).
Organizations run no part of it: they deploy the apps (see [`DEPLOYMENT.md`](DEPLOYMENT.md)) and
configure their identity provider.
