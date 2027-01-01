# Glide wire protocol — v2

This is the normative draft for v2, implemented by `mac/` and `windows/`. Its handshake
(§1.1–1.4) replaced the v1 password handshake (§2.7). **Section 1.5 is an unreleased
proposal** for revision 3 of the ordinary session handshake. Both revisions use the v2
records, authentication and application messages in §2 onward.

## Conventions

- All integers are **little-endian**. `f32` is IEEE-754 little-endian.
- `str` = `u16 byte_length` + UTF-8 bytes.
- "Host" = the machine being controlled. "Client" / "viewer" = the machine in front of the user.
  Glide's original pairing is a Mac host and a Windows viewer; a Windows host and a Mac viewer speak
  the same protocol ([WINDOWS_HOST.md](WINDOWS_HOST.md)). Where this document says "Mac" or "PC" it
  describes the original pairing; the rules apply to the role.
- Default TCP port: **7420** (the Windows host listens on **7421** by default, so it doesn't
  collide with a Windows viewer on the same PC; [WINDOWS_HOST.md](WINDOWS_HOST.md); the Linux host
  listens on **7422**, so the two systems of a dual-boot PC keep separate pins, §2.3;
  [design/LINUX.md](design/LINUX.md)). Both sides set `TCP_NODELAY`.
  A viewer given an address without a port, of a computer it has no pin for, tries the three at the same
  time and takes the first that answers in the order 7421, 7422, 7420. The computer it then pairs with is
  dialed on that port only (§2.3).
- `‖` = concatenation. `SHA-256` as in FIPS 180-4.

## 0. Connection direction

Either side may open the TCP connection. The protocol after connect is identical.
When both sides listen and dial, whichever direction the network allows connects.

- The **Mac host** listens (port 7420). Once it knows the viewer's address
  (`glide-host --connect VIEWER[:PORT]`, `connect` in host.json, or its setup window) it also
  dials it, redialing every 2 s while disconnected (backing off to 60 s while the viewer keeps
  refusing it, see §2.5). Its dialer stays idle while a viewer that dialed in is connected, and
  while it has no paired viewer and the pairing window is closed (opening the window dials at
  once).
  `"listen": false` (or `--no-listen`) with a viewer address turns listening off. (The Windows
  host only listens, on 7421; it doesn't dial yet.)
- The **Windows viewer** dials a saved address and also listens if reverse connect is enabled
  (`accept_incoming`, off for new computers). A positional host passed to `Glide.exe --viewer`
  requests both directions. With either kind of address, `--no-listen` means dial only.
  Without an address (`--listen [PORT]`, or no `host` in the config) it only listens.
- Dial-only on one side needs listening on the other: for networks that only allow
  host→viewer connections (e.g. a locked-down admin VLAN), the viewer listens and the host dials.

For each connection, whichever side dialed, the **viewer** writes first and is the
Noise **initiator**; the host is the **responder**.

## 1. Handshake

### 1.1 Overview and design

Each side has a long-term **static X25519 key pair** (its identity). The handshake is
**Noise_XX_25519_ChaChaPoly_SHA256** (Noise Protocol Framework, revision 34): mutual
authentication with both static keys, forward secrecy from ephemeral keys, and the viewer's
static key encrypted to the host. There is no password and nothing derived from a human secret,
so a recorded or actively intercepted handshake gives an attacker nothing to guess offline.

Who may connect is decided by **key pinning** (§2.3): the host keeps the public keys of paired
viewers; the viewer keeps the host's public key per target. Keys get pinned once, by a
**pairing** (§2.4) that both users confirm by comparing a 6-digit code (Short Authentication
String, SAS) bound to the handshake.

Why not a PAKE: v1 mixed a password into the KDF, which hands an active impostor of either side a
value to test guesses against offline. A PAKE (CPace/SPAKE2) fixes that but needs raw curve
arithmetic that CryptoKit doesn't expose. Static keys + pinning + a one-time SAS pairing needs only
X25519/ChaCha20-Poly1305/SHA-256/HMAC, available on both platforms.

Implementations: Swift `mac/Sources/GlideCore/{Noise,Crypto,Channel}.swift`, Rust
`windows/src/{noise,handshake,net}.rs` (viewer) and `windows/src/host/auth.rs` (host), Python reference `tools/glide_noise.py`. All three are
hand-written from the Noise spec and checked against the official vectors (§4).

### 1.2 Wire sequence

```
viewer → host   ClientPreamble (24) ‖ u16 len ‖ msg1          -> e
host → viewer   HostPreamble (8)   [‖ u16 len ‖ msg2]         <- e, ee, s, es
viewer → host   u16 len ‖ msg3   [‖ ClientHello record]       -> s, se
                ---- transport records (§2) from here ----
host ↔ viewer   auth phase (§2.4): ServerHello, or AuthResult, or pairing
```

Handshake messages are framed as `u16 length ‖ message`, length ≤ **1024** (larger = protocol
error, close). The Noise **prologue** is the 24-byte ClientPreamble, so tampering with it breaks
the handshake.

**ClientPreamble** (24 bytes):

| off | size | field |
|----|----|----|
| 0 | 4 | magic `"GLD2"` |
| 4 | 2 | `u16` max version the viewer speaks (= 2) |
| 6 | 2 | `u16` min version it accepts (= 2) |
| 8 | 16 | reserved, zero |

The reserved bytes also make the viewer's first flight 58 bytes: a v1 host reads exactly 54 bytes,
sees the wrong magic and closes at once instead of waiting for its auth timeout.
The host must receive the entire flight within the offer deadline (§2.5).

**HostPreamble** (8 bytes): `"GLD2"`, `u16 version`, `u16 status`.

| status | meaning | then |
|----|----|----|
| 0 | OK, `version` is the negotiated version (2) | msg2 follows |
| 1 | no common version (`version` = host's highest) | host closes |
| 2 | host is paused (not accepting viewers) | host closes |
| 3 | rate limited: too many failed attempts from this address (§2.5) | host closes |

The host decides the status after reading ClientPreamble + msg1 and **before any DH**. Status ≠ 0
is unauthenticated; the viewer only uses it for its status text and retry timing.

**Version negotiation.** The host picks the highest version in `[min, max]` it supports. A
v2-only host picks 2 for the 3/2 offer in §1.5. The negotiated version is repeated inside
msg2's encrypted payload. The viewer aborts if it differs from the preamble's.

### 1.3 Payloads

- **msg1** payload: empty (it is unencrypted). A nonempty payload is a protocol error.
- **msg2** payload (encrypted to the viewer's ephemeral, from the host):

  | size | field |
  |----|----|
  | 2 | `u16 version` (= HostPreamble version) |
  | 1 | `u8 flags`: bit0 = the host's pairing window is open |
  | 32 | pairing commitment `C = SHA-256("glide-v2 pair commit" ‖ n_h)` |

  Revision 3 HostInfo flags for identity proofs (§2.8):

  | Bit | Meaning |
  |---|---|
  | 1 | From the next version (A), offer identity proofs for ordinary sessions |
  | 2 | Proposed (B) only. Offer proofs for new pairings as well. Requires bit1 |

  `n_h` is 32 random bytes the host draws per connection. msg2 also reveals the host's static key
  to whoever initiates (XX): it is not secret.
- **msg3** payload (encrypted, from the viewer):

  | size | field |
  |----|----|
  | 1 | `u8 flags`: bit0 = **pair request** (§2.4) |
  | 32 | `n_v`: 32 random bytes |
  | str | viewer name (≤ 255 bytes; truncated on a character boundary) — shown in the Mac's list |

  Revision 3 ViewerInfo flag for identity proofs (§2.8):

  | Bit | Meaning |
  |---|---|
  | 1 | The viewer will send a proof. From the next version (A), only in an ordinary session in response to host bit1. A response to bit2 in a pair request is proposed (B) |

The viewer checks the host's static key from msg2 against its pin **before** writing msg3; on a
mismatch it closes without sending msg3 (an impostor learns nothing about the viewer's identity).

### 1.4 Keys and hash

After msg3 both sides run Noise `Split()`: the first key encrypts viewer→host (`c2s`), the second
host→viewer (`s2c`). `h` = Noise `GetHandshakeHash()` (32 bytes) after msg3. Rekeying is not used.

Low-order public keys (all-zero DH output) are rejected by all implementations.

### 1.5 Session handshake v3 (unreleased)

This revision adds an ephemeral ML-KEM-768 exchange to X25519 in the ordinary `GLD2` session.
It applies to direct and reverse connections (§0), including separate files-only sessions
(§15.1), and to the session carried by a [Cloud relay](ENTERPRISE.md) or an
[Away tunnel](AWAY_PROTOCOL.md). The viewer still writes first. A host-key probe that stops
after msg2 follows the same negotiation up to that point.

#### Offer and selection

A v3 viewer always starts with a valid v2 first flight. It offers maximum 3 and minimum 2
on every attempt, with a fresh X25519 ephemeral for the trial XX msg1. The v2 Noise prologue
is the exact ClientPreamble sent, including the offered range. A v2-only viewer sends 2 and 2.
The selection is the HostPreamble from §1.2.

```
ClientPreamble = "GLD2" ‖ u16 max ‖ u16 min ‖ 16 zero bytes
offer          = ClientPreamble ‖ u16 32 ‖ trial msg1                  (58 bytes)
selection      = "GLD2" ‖ u16 version ‖ u16 status                     (8 bytes)
```

For a 3/2 offer the first 26 bytes are fixed. Append the fresh 32-byte trial public key.

```
47 4c 44 32 03 00 02 00   00 00 00 00 00 00 00 00   00 00 00 00 00 00 00 00   20 00
```

Keep §1.2 admission and §2.5 limits. Check the preamble, range and trial frame length
before doing DH or KEM work. Reject malformed offers, including `min = 0`, `min > max` or a trial msg1
length other than 32. A host may still close for lack of a slot or refuse a throttled peer
early. A nonzero status ends the attempt as in §1.2. It is unauthenticated. On success the
host **must select the highest common revision**. A viewer rejects an unknown selection or
one outside its offer.

| Viewer offer (max/min) | v2-only host | v3 host |
|----|----|----|
| 2/2 | 2 | 2 |
| 3/2 | 2 | 3 |
| 4/2 | 2 | 3 |

Send zeros in the 16 reserved bytes. Accept and authenticate the actual bytes received,
even if nonzero. Select `min(max, 3)` if it is at least `max(min, 2)`. Otherwise refuse
with status 1 and highest revision 3. Ignore the version field for statuses 2 and 3.
The legacy reply to a v1 viewer still reports 2 (§2.6). Revision 4 is unassigned.
Only record the negotiated revision as authenticated after the handshake succeeds.

- **2** — Continue the trial XX handshake. The host sends `47 4c 44 32 02 00 00 00` and
  framed v2 msg2 together (§1.2). Use the original 24 bytes as the prologue even for a
  3/2 offer. The v2 framing and 1024-byte limit still apply.
- **3** — The host sends only `47 4c 44 32 03 00 00 00` and waits. Discard the trial Noise
  state. Start a fresh XXhfs handshake on the same stream. Each side uses the exact bytes
  it sent or received for the **66-byte prologue** `offer ‖ selection`, including the trial
  length and public key, with no other prefix. The trial secret has no further use.

Never retry with a reduced offer, including after refusal, timeout, disconnect or provider
failure. Changing a 3/2 offer to 2/2 breaks transcript authentication even on the v2 path.
Changing the selected revision makes the peers run different handshakes. A network peer
can still interrupt a session. No minimum revision is stored with a pin. An older binary
with the same identity can still complete v2.

#### XXhfs wire sequence

Use [Noise revision 34](https://noiseprotocol.org/noise.html) with the XXhfs pattern from
[Noise HFS revision 1](https://github.com/noiseprotocol/noise_hfs_spec/blob/025f0f60cb3b94ad75b68e3a4158b9aac234f8cb/noise_hfs.md),
an **unofficial draft** dated 2018-11-17. Glide fixes the KEM name and the exact ASCII
protocol name `Noise_XXhfs_25519+MLKEM768_ChaChaPoly_SHA256` (no terminator). Initialize
`h` and `ck` to SHA-256 of that name (longer than 32 bytes), then `MixHash` the prologue once.
Generate fresh independent X25519 ephemerals for both sides and a fresh ML-KEM key pair for
the viewer. Never reuse the trial ephemeral.

```
viewer → host   offer
host → viewer   selection (3, 0)
viewer → host   u16 1216 ‖ msg1                 -> e, e1
host → viewer   u16 1235 ‖ msg2                 <- e, ee, ekem1, s, es
viewer → host   u16 len  ‖ msg3                 -> s, se
                ---- v2 transport records (§2) from here ----
```

Lengths count only the Noise message. Require **exactly 1216 and 1235 bytes** for msg1 and
msg2 respectively. Check each length before allocating or reading its body. These are the
only exceptions to the 1024-byte limit. Read across stream fragments and leave any following
record for §2. There is no second HostPreamble. The exchange adds one round trip and 2322
bytes over v2 (1218 for the new first message with its length and 1104 more in msg2). Keep
the existing pre-authentication deadline and slot through the extra round trip.
The initial offer limit (§2.5) ends at admission. The host waits for
the new msg1 within the five-second total budget. As in v2, the Mac host allows ten
seconds total on already connected reverse and bridge sockets to cover the time
spent in the viewer's accept queue. An inbound peer that stalls or leaves after
selection counts as a failed attempt (§2.5). Before encapsulation, check the host's
pause and network policies again. Close without charging if the host now refuses
the connection. Read the current pairing state for msg2. Measure round-trip time
from msg2 to msg3, excluding the extra exchange.

Both update helpers perform the same exchange through msg2 to check the host's
pinned identity. An older helper still offers 2/2 when checking a newer host.
Keep that path to avoid rolling back a successful upgrade.

Offsets start at zero within each Noise message and include both endpoints. The 66-byte
prologue includes the trial length as part of `offer`. The three length prefixes below
stay outside Noise.

| Message | Length bytes (hex) | Wire fields in order |
|----|----|----|
| msg1 | `c0 04` | 0–31 viewer ephemeral, 32–1215 ML-KEM encapsulation key |
| msg2 | `d3 04` | 0–31 host ephemeral, 32–1135 encrypted KEM ciphertext, 1136–1183 encrypted host static, 1184–1234 encrypted HostInfo |
| msg3 | `u16 len` | 0–47 encrypted viewer static, 48 through the end encrypted viewer payload |

1. **msg1** carries the viewer's 32-byte ephemeral X25519 public key, then `e1`. Apply
   `EncryptAndHash` to the 1184-byte ML-KEM encapsulation key. It goes in clear because
   there is no cipher key yet. Process the empty Noise payload too, including its hash step.
2. **msg2** starts with the host's 32-byte ephemeral X25519 public key. After `ee`, the host
   encapsulates to the viewer's validated key. For `ekem1` it calls `EncryptAndHash` on
   the 1088-byte KEM ciphertext (1104 bytes on the wire). The viewer calls
   `DecryptAndHash` before decapsulating. Both call `MixKey` on the 32-byte KEM shared
   secret **before** `s`. Then come the encrypted host static key (48 bytes), `es` and
   the encrypted §1.3 payload (35 bytes plus a 16-byte tag). Require exactly 35 plaintext
   bytes starting with `03 00` (`HostInfo.version = 3`). Check the host key and pairing
   policy before msg3.
3. **msg3** uses the existing encrypted viewer static key and §1.3 payload, with the
   1024-byte frame limit. Finish with §1.4 `Split()` and take `h` after msg3. Keep the
   `glide-v2 pair commit` and `glide-v2 sas` labels and §2.4 confirmation rules. The SAS
   uses this handshake's `h`. Pins stay X25519 and need no rotation. `ClientHello`,
   `FilesHello` and `ServerHello` still carry version **2**.

Use an established [FIPS 203 ML-KEM-768](https://csrc.nist.gov/pubs/fips/203/final) provider.
Reject noncanonical encapsulation keys and all-zero DH outputs. An invalid full-length KEM
ciphertext can yield a replacement secret through implicit rejection. Decapsulation alone
cannot establish success. Require the subsequent Noise authentication checks and the existing
peer authorization checks. On any error close and discard the failed state without exposing
its keys or accepting application data.

#### Threat model and review limits

The goal is confidentiality of a completed v3 session against a passive observer who records
it now and can recover X25519 secrets later. It depends on the security of ML-KEM-768, the
Noise HFS construction and the symmetric primitives, as well as fresh randomness and
uncompromised endpoints. Authentication remains classical. An active quantum adversary
able to defeat X25519 during the exchange is outside this model. Earlier recordings and
sessions that select 2 get no additional protection. Traffic sizes, timing and routing
metadata remain observable.

- Cloud carries the handshake and records as an ordered byte stream across relay frames.
  Its control plane, tickets and grant checks are unchanged. Each endpoint still requires
  the key named for the other by the grant. Away retains its own tunnel keys and paired-only
  admission. Neither carrier permits pairing.
- UDP video (§9.1) uses independent random path keys delivered in session records.
  Secure Screens (§10.2) keeps its separate classical broker handshake. Only the outer
  session carrying its bytes can negotiate this revision.

The combined construction has no published proof. The HFS draft is unstable. This revision fixes the bytes above even if the draft changes.
FIPS 203 specifies the primitive. It does not validate a provider build or this protocol. The Rust
[`ml-kem` 0.3.8 package](https://github.com/RustCrypto/KEMs/blob/9bcd024f0d18641e967ce1e05e86acad31b4ddaf/ml-kem/README.md#L56-L60)
reports no independent audit. The vectors (§4) check interoperability only. Release
requires cross-implementation testing and independent review of the handshake and its
integration, including provider use and failure handling.

## 2. Record layer and authentication

### 2.1 Records

After the handshake every message travels as a record:

| size | field |
|----|----|
| 4 | `u32` ciphertext length `L` (includes 16-byte tag), `17 <= L <= 32 MiB` |
| L | ChaCha20-Poly1305 ciphertext + tag |

- Key: `c2s` for client→host, `s2c` for host→client (from §1.4).
- Nonce (12 bytes): `00 00 00 00` ‖ `u64` little-endian record counter. Each direction has its own
  counter starting at **0**, incremented per record. End the session before the counter would
  wrap. AAD is empty. This is exactly a Noise transport `CipherState` (`EncryptWithAd("", …)`).
  Glide frames it with its own `u32` length and does not apply Noise's 65535-byte message limit.
- Plaintext: `u8 message_type` ‖ payload.

Any decrypt failure is fatal: close the connection.

### 2.2 Auth-phase messages

Message types `0x08–0x0F` are reserved for the auth phase; they are only valid before
`ServerHello`.

| dir | type | name | payload |
|----|----|----|----|
| H→C | `0x08` | AuthResult | `u8 code` (below) |
| H→C | `0x09` | PairReveal | 32 bytes `n_h` |
| C→H | `0x0A` | PairConfirm | `u8 match` (1 = the user confirmed the codes match, 0 = declined) |

From the next version (A), both sides send this record in ordinary sessions when
negotiated (§2.8). Its use in pairing is proposed (B).

| dir | type | name | payload |
|----|----|----|----|
| Both | `0x0B` | IdentityProof | `u8 flags` ‖ 1952-byte public key ‖ 3309-byte signature |

AuthResult codes — the host closes the connection after any nonzero code:

| code | meaning | viewer shows |
|----|----|----|
| 0 | paired: both users confirmed; the viewer pins the host key and sends ClientHello | — |
| 1 | unknown viewer: key not paired, no pair request | "doesn't recognize this PC — Pair New Viewer…" |
| 2 | pair request, but the host's pairing window is closed | "Not paired yet — Pair New Viewer…" |
| 3 | pairing declined (on the Mac, or a typed code didn't match) | "declined on the Mac" |
| 4 | pairing timed out (nobody confirmed on the Mac within 60 s) | "timed out" |
| 5 | busy: another device was already pairing, so the host stopped both pairings (§2.4); or the host runs a session this viewer may not replace (a Glide Cloud session, docs/ENTERPRISE.md §6.7) | "busy with another pairing or session — if you were pairing, open pairing again" |

**Proposed (B) only.** A never sends code 6. It can read it in place of a negotiated
host proof (§2.8).

| code | meaning | viewer shows |
|----|----|----|
| 6 | identity proof refused | The host could not verify this viewer |

Reference bytes: `AuthResult{1}` = `08 01`, `PairConfirm{1}` = `0a 01`, `PairReveal` = `09` ‖ 32 bytes.

These three payloads have exactly the sizes above. Reject a truncated or padded payload, an
undefined result code or a confirmation other than 0 or 1. Only a single `PairConfirm{1}`
counts as the viewer's approval. A viewer accepts `AuthResult{0}` only after checking the
reveal and sending that approval.

### 2.3 Identities and pinning

- **Host identity:** X25519 key in `~/Library/Application Support/Glide/host-key` (64 hex chars,
  mode 0600, folder 0700), created on first start. It is a file rather than a Keychain item: the
  host is a LaunchAgent on a usually headless Mac; a legacy-keychain item is bound to the code
  signature, so a rebuilt binary or the CLI could raise an "allow access" prompt nobody can click,
  and the data-protection keychain needs a provisioning-profile entitlement. Same-user code can
  read the file — but it could also replace the app. An unreadable/corrupt key file is fatal
  (never silently regenerated: that would look like an impersonation to every viewer).
- **Host pin list:** `host.json` `"pairedViewers": [{"name", "key" (hex), "paired" (ISO 8601)}]`.
  Menu: *Paired Viewers ▸ name ▸ Unpair…*; CLI `glide-host --paired`, `--unpair NAME|KEY`.
  Removing a viewer ends its session.
- **Viewer identity:** `identity.dpapi` next to `config.json` (DPAPI `CryptProtectData`, current
  user, extra entropy). Created on first use; an undecryptable file is an error, not replaced.
- **Viewer pins:** `config.json` `"pinned_hosts": {target: {"key", "name", "paired"}}` where
  `target` is `host:port` (lowercase, default port added) when the viewer knows the host's address
  (for connections in both directions), or `listen:PORT` in listen-only mode; with an address and
  no pin under it, a `listen:PORT` pin is used and copied to the address. Optional, next to the key:
  `network_names` and `found_at` (Mac: `networkNames`, `foundAt`), where else to dial a computer whose
  address changed ([WINDOWS_HOST.md](WINDOWS_HOST.md#when-a-computers-address-changes)). They are hints for
  dialing only: the key pinned for `target` must match there too, and rule 1 applies. `port`: where the computer
  answers, for an address without a port. Pins with the same key are the several addresses of one computer (rule 5).
  Tray *Forget host (unpair)…* or `--forget-host` removes them all.

Rules:

1. Viewer, after msg2: if a key is pinned for the target and differs → abort before msg3
   ("HOST KEY CHANGED"). Unpinned → msg3 with the pair request bit, but only if msg2 says the
   host's pairing window is open; otherwise the viewer closes without msg3 and says to open
   *Pair New Viewer* on the Mac. A viewer that did not dial (the host connected to it) accepts a
   pairing only during its **inbound pairing window**: 15 minutes from start, from opening or
   closing its setup dialog, from *Forget host*, or from the tray's *Allow the Mac to pair*; one
   successful pairing closes it. Outside it, an unpinned inbound connection is closed after msg2
   with no prompt.
   A known computer needs no pairing there, see rule 5.
2. Viewer pair request bit = no pin for this target (and rule 5 doesn't apply), **or** the host answered AuthResult 1 earlier
   in this process (it forgot us): then pairing runs again, still requiring the pinned host key.
3. Host, after msg3: pair request → pairing (§2.4) if the window is open (else 2, or 5 if busy).
   No pair request → paired key: continue (`ClientHello` → `ServerHello`); unknown key: AuthResult 1.
   A paired viewer is answered 5 instead while a session it may not replace runs (a managed
   session; ordinary LAN sessions are replaced as before).
4. Paired viewers pipeline `ClientHello` right after msg3. `ServerHello` (as before) means
   accepted; there is no AuthResult 0 on this path.
5. **A pin stands for the computer, not for the address.** Two computers pair once:
   - If nothing is pinned for the target and msg2 proves the key of a known computer, the
     viewer goes on as with a pinned key: no pair request, no code. Known are the computers in the viewer's list of
     saved connections, that is the keys pinned for the target of an entry. It then keeps a copy of that pin for the new
     target, and tells the person in one line which computer it is ("This is Studio, already paired."), with the name
     saved in the viewer. If that computer answers AuthResult 1, they pair again (rule 2).
   - If the address of an entry is changed, the computer that it led to before is known at the new target too, until a
     computer has answered there (the entry keeps `moved_from`, on a Mac `movedFrom`). If another computer pairs
     there, the one from before is forgotten, unless another entry is that computer.
   - A pin without an entry counts for its own target only, for example a computer that was used without saving it, or
     one that an older version left behind.
   - A target that has a pin accepts only that key (rule 1), also if the other key is pinned elsewhere.
   - Unpairing, and removing the last saved entry of a computer, forgets its key at every target, together with its
     cards (§12.3). So pairing again after a changed key can't bring the old key back through another address.
   - Only for connections that the viewer dialed. One that comes in counts only with the pin of its target, and managed
     sessions (§6) only with the key that Glide Cloud named.

   The rule is in one place for each language: `mac/Sources/GlideCore/Pins.swift` and `windows/src/pins.rs`.

A viewer may try several addresses of a paired computer at the same time (the pinned ones and the cards of §12.1).
Each attempt stops after msg2 until its key has matched the pin. One of them then goes on to msg3, and the others are
closed, so no one but the paired computer learns who the viewer is, and the computer gets one session.

### 2.4 Pairing

The host's **pairing window** opens for **2 minutes** from the menu (*Pair New Viewer…*) or
`glide-host --pair`; one successful pairing closes it; only one pairing runs at a time.

- **Announcement.** While the window is open, a host that the local network can reach announces the DNS-SD
  service `_glide._tcp` in `local.` over multicast DNS: the instance name is the computer's name, the port is
  the one it listens on, and the TXT record is empty. It stops when the window closes, for whatever reason,
  and is never sent outside it. A host that listens on Tailscale or on itself only doesn't announce, and one
  whose system can't, or isn't allowed to, pairs without it. A viewer uses what it finds as an address to
  offer and nothing more: it isn't authenticated, and never replaces a pin or the code comparison.

- **Contention.** A second pair request while a pairing runs gets AuthResult 5, and the window
  closes. The pairing in progress stops too: AuthResult 2, and the key is never pinned, even if
  both users already confirmed. One of two devices pairing at once may be an impostor that
  raced the real viewer, and the host can't tell which, so it warns the user, naming both
  devices (name, address, key fingerprint), and the user opens the window again. Two of the
  user's own unpaired viewers asking at once look the same: pair them one at a time.
  The same viewer key asking again is not a second device (the key is proven by the handshake):
  a viewer retrying after its network dropped silently would otherwise contest its own stale
  connection. The new connection takes the slot and gets a fresh prompt; the stale one ends
  with AuthResult 2, is not charged, doesn't count as a failed pairing, and no warning is shown.
  An opening allows 3 such replacements; the next one counts as contention.
- **Closing.** Closing the window (*Stop Pairing*, `glide-host --pair` cancelled, policy) stops
  a pairing in progress the same way, right away, even after the host user already confirmed.
  Expiry doesn't: a pairing that started before the window ran out may finish within its 60 s.
  Re-opening a window that is open (or just expired) doesn't stop it either. Once a pairing was
  stopped, its connection no longer counts as pairing: it can't contest the next opening.
- **Failure budget.** After 3 failed pairings (declined on either side, timed out, viewer
  left), the window closes.
- **Charging** (§2.5). AuthResult 5 and a pairing the host stopped (closed, contested, or turned
  off by policy) are not charged to the rate limiter; the budget above limits retries instead.

```
viewer                                   host
msg3 (pair request, n_v)  ─────────────►
                          ◄───────────── PairReveal (n_h)
check SHA-256("glide-v2 pair commit" ‖ n_h) == C from msg2, else abort
both show SAS = code(h, n_v, n_h); each user confirms on their own screen
PairConfirm (1/0)         ─────────────►
                          ◄───────────── AuthResult 0 (after both said yes; host pins the viewer)
pin the host key; ClientHello ─────────► ServerHello …
```

**SAS:** `d = SHA-256("glide-v2 sas" ‖ h ‖ n_v ‖ n_h)`;
`code = (d[0] << 24 | d[1] << 16 | d[2] << 8 | d[3]) mod 1 000 000`, shown as two groups of three
digits, `"%03u %03u"` (e.g. `973 429`).

Why the commitment and nonces: with a 20-bit code, a man in the middle running one handshake with
each side could otherwise grind its own ephemeral keys/payloads until both codes match. Here the
host commits to `n_h` in msg2 before it sees anything the viewer contributes in msg3, the viewer's
fresh `n_v` arrives only after the host side's msg2 is fixed, and `n_h` is revealed only after
msg3. Whichever side the attacker completes last, the code it ends up with is uniformly random to
it: each attempt succeeds with probability 10⁻⁶ and each failed attempt shows two different codes
to the users. (Same structure as ZRTP's hash commitment / Bluetooth numeric comparison.)

**Confirmation.** The viewer shows a dialog with the code and both key fingerprints
(fingerprint = first 8 bytes of SHA-256(public key) in hex, `aaaa bbbb cccc dddd`) and buttons
*The codes match* / *Cancel*. On both sides **Cancel is the default** (Return/Escape), the
confirm button is enabled only once the prompt has been in front for 1 s, and the prompt does not take keyboard
focus from another app (the viewer flashes its taskbar button; the Mac alert floats on top). The
viewer's prompt names the address the connection actually came from. The Mac confirms either in a
menu-bar alert (*Codes Match — Pair* / *Cancel*) or by
**typing** the code the PC shows (`glide-host --pair` in a terminal, or `glide-host --pair-code
NNNNNN`); a typed code is compared by the host, so a mismatch declines (AuthResult 3).

**Timeouts (pre-auth resources).**
- Until the viewer has received a PairReveal of at most 49 bytes (record body) whose nonce opens
  the msg2 commitment, the normal pre-auth deadline applies (5 s wall clock when dialing; the
  listen-mode pre-auth deadline), counted as a total, not per read. Only then is the user
  prompted; the prompt plus the host's verdict get a total of **120 s**, after which the viewer
  closes the prompt and the connection. AuthResult after the prompt must be ≤ 18 bytes (body).
- The host enters the pairing state only after an authenticated msg3 with the pair request bit
  **and** an open window; it waits at most **60 s** for both confirmations (then AuthResult 4).
  The PairConfirm record body is limited to 18 bytes (including its tag). Other pre-auth
  records, including ClientHello after pairing, are capped at 64 KiB.
- Closing the window on either host stops a pairing in progress, even one both users already
  confirmed (see Contention/Closing above).

### 2.5 Rate limiting

For a direct inbound LAN connection, the host allows **2.5 seconds** to receive the
entire 58-byte offer, including from older v2 viewers. This leaves time for TCP to
resend a lost offer on a slow link. The limit starts with the host's five-second
authentication budget (§1.5). Neither clock restarts on partial reads. An offer
timeout counts as a failure even if no bytes arrived. A timeout, reset
or hangup after admission counts even if the host is now paused. A host that
closes the connection because its policy changed at the check before msg2
does not count that refusal against the viewer.

The host counts failed attempts per address (IPv4-mapped IPv6 as IPv4): handshake errors,
timeouts, AuthResult 1–4, a viewer hanging up after msg2 (not AuthResult 5, and not a pairing
the host stopped, §2.4). The address is then refused with HostPreamble status 3 for 1 s,
doubling to 60 s. An IPv6 /64 is refused as a whole, for 60 s, once 8 different addresses in
it failed within 10 minutes (a peer rotating addresses inside its prefix); while those are
remembered, every further failure in the /64 refuses it again. Below that threshold IPv6
is limited per address, because every device on a home LAN shares one /64. The /64 rule
skips link-local addresses (all of fe80::/64) and Tailscale IPv6 addresses (fd7a:115c:a1e0::/48,
where every node of every tailnet shares one /64): they are limited per address, and so are their
pending-session slots. It also skips any address that completed a session within the last 24 hours. A
successful session clears only its own address (never a neighbour's record or the /64 block).
Residual: a device whose first session is still ahead (or that changed its temporary address)
can be refused while someone rotating through its /64 keeps the /64 blocked; pairing it, or
an allow-listed address on the Windows viewer, avoids that. The Windows viewer's listen mode limits the hosts that dial it the same
way, except that a host named by a single-address `allowed_peers` entry is limited on its
exact address only: the /64 rule neither refuses it nor counts its failures, so other devices
in its /64 can't lock it out. Opening the pairing window clears all of it (the viewer being paired may
have been refused a moment ago).

Unauthenticated connections are capped in total and per IPv4 address / IPv6 /64 (per address
for link-local and Tailscale IPv6). A
rate-limited address is answered status 3 without taking a slot that would push anyone else
out. A pairing in progress and connections the host dialed (or bridged from the relay) are never
evicted to make room. When the host dials out, its redial interval backs off the same way (2 s → 60 s)
while the viewer keeps refusing it, and opening the pairing window redials immediately.
Sessions the host dialed are never charged to the inbound limiter (its own failed dials must not
refuse the viewer when it dials in).

The viewer keeps its own per-address backoff and IP allowlist (`allowed_peers`, TOFU-pinned IP;
`windows/src/peers.rs`) in front of the handshake for connections it accepts. Answers that prove
a real host (AuthResult 1, 2 and 5), the viewer declining to pair because the host's window is
closed, and a connection closed before the host sent a byte (left over in the accept queue) are
not counted; handshake errors, timeouts, key mismatches and AuthResult 3/4 are. If `allowed_peers`
holds only the TOFU-pinned IP and a host key is pinned, a connection from a new address (the Mac
got a new DHCP lease) is still admitted, under a stricter backoff, and must present the pinned
key before msg3; after an authenticated session the pin moves to the new address. A CIDR entry or
several entries keep the strict allowlist. Refusals show in the viewer's status line.

Rejections are logged (before authentication through a per-address limiter: routine connection
lines and security events such as unknown viewers or pair requests have separate budgets, with a
summary of what was suppressed); the host's menu shows the last one ("Rejected unknown viewer “X” (ip)",
with a repeat count). No dialog appears for them. After authentication the Mac host still bounds
the log lines a viewer's routine messages cause (`ViewSize`, `SetMode`, mute and timing toggles
and the like): at most 20
per session per minute, then one summary of what was suppressed.

### 2.6 Version detection

- **v1 viewer → v2 host:** the host sees `"GLD1"`, reads the rest of the 54-byte v1
  ClientHandshake and replies 70 bytes `"GLD1"`, `u16 2`, 64 zero bytes; the v1 viewer reports
  "unsupported protocol version 2". The host logs it and notes "Rejected a Glide v1 viewer".
- **v2 viewer → v1 host:** the v1 host reads 54 bytes, rejects the magic and closes without
  answering; the viewer reports that the host closed before answering and is probably still v1.

### 2.7 Legacy: v1 password handshake (removed)

v1 (`"GLD1"`, version 1) sent a 54-byte ClientHandshake (X25519 ephemeral + nonce) and a 70-byte
HostHandshake (+ a per-host salt), and derived `c2s`/`s2c` with
`HKDF-SHA256(ikm = X25519 ‖ PBKDF2-HMAC-SHA256(password, salt, 100000, 32), salt = SHA-256(transcript),
info = "glide v1 session keys", L = 64)`. Its flaw: an active impostor of either side obtained a
value (the peer's first record) to test password guesses against offline. It is no longer
implemented; v2 hosts leave `salt`/`password` in host.json and v2 viewers leave `password.dpapi`
in place (unused) so a rollback to v1 binaries still works.

### 2.8 Identity proofs

**The next version implements A.** Glide 1.1.1 and earlier exchange no identity proofs.
B and all behavior specific to B below are proposals. Learning adds no protection
against impersonation. Access still depends on the paired X25519 key.

- **A** learns. It sends and verifies proofs in ordinary sessions and remembers the first
  valid signing key. It never refuses a peer on the strength of a signing key or signature.
- **B** (proposed) would enforce the table below and exchange signing keys during pairing.
- **R** (proposed) is a signed request from a key's owner to require that key in future. Only B sets
  or acts on R. A sends flags = 0 and ignores R after checking the signed flags.

A never sets `required`. Under the proposal, each B computer would decide independently
whether to require a proof based on its saved entry. A successful exchange alone tells
neither side what the other has saved.

The **X key** is the existing static X25519 public key. The **M key** is a new ML-DSA-65
public key, distinct for viewer and host. §1.5 deals with the contents of a recording.
Here the question is who can authenticate while a connection is being made.

#### Negotiation

The viewer offers 3/2 as in §1.5, even with a requirement. The offer reveals no requirement.
In revision 3 the host offers ordinary proofs with HostInfo bit1 (A and B) and pairing
proofs with bit2 (B). Neither depends on bit0. The viewer sets ViewerInfo bit1 only in
response to the right offer for this connection. With a proof the host/viewer flags are
2/2 or 3/2 with A, 6/2 or 7/2 with B, and 7/3 for a new pairing. For example, 3/2 works
with the pairing window open, while 3/3 is invalid. A never sets bit2. An A viewer
sends 1 for a pair request even when the host offers 7.

Earlier implementations ignore the new bits. A and B close for any identity bit in
revision 2, host bit2 without bit1, or viewer bit1 without the corresponding offer.
If the viewer leaves bit1 clear, neither side sends a proof. All three bits enter the
handshake hash. A failed exchange never authorizes a downgrade. Revision 4 remains free.

#### IdentityProof

| Plaintext offset | Bytes | Value |
|---|---|---|
| 0 | 1 | `0x0B` |
| 1 | 1 | flags, bit0 = R. Sign all bits and ignore unknown bits when interpreting them |
| 2 | 1952 | sender's M key, FIPS 204 encoding |
| 1954 | 3309 | pure ML-DSA-65 signature |

Sign these 161 bytes with the indicated ASCII context (no terminator). Use fresh
randomness and verify the signature locally before sending it.

```
h ‖ S_viewer ‖ S_host ‖ SHA-256(M_viewer) ‖ Y ‖ flags
viewer   Y = 32 zero bytes      context "glide identity v1 viewer" (24 bytes)
host     Y = SHA-256(M_host)    context "glide identity v1 host"   (22 bytes)
```

`h` is the 32-byte Noise hash after msg3. Each S is the 32-byte X key for the logical
role, even when the host dialed. The viewer signs first and need not know the host's M key.
Send the full M key every time. The checker hashes the received key and verifies the
signature with that same public key. In ordinary sessions B compares any saved hash
before verification. Each signature speaks only for its sender's flags.

#### Existing pairings

The first ordinary exchange learns the peer's M key hash using the existing X pairing.
Each checker keeps one entry per peer role and full X key, shared by all addresses.
An entry grants no access on its own. It applies only while that X key is paired.
The last *Forget* or *Unpair* removes it. A confirmed new pairing replaces it.

| B's saved entry | No proof negotiated | Valid, same key | Valid, new or different key | Bad signature |
|---|---|---|---|---|
| `unknown` (none) | accept | — | accept and store, require if R | refuse |
| `stored` (hash) | accept | accept, require if R | refuse | refuse |
| `required` (hash and requirement) | refuse | accept with or without R | refuse | refuse |

A accepts in every row, ignores R and learns only a valid first key for an unknown
entry. A bad signature counts as absent for A. Neither a refusal nor a failed save
changes an entry. If saving fails in an ordinary session, continue with the old entry.
Only a successful save with R by B raises it to `required`. Absence of R never lowers it.

Someone able to impersonate a paired X key during learning could supply their own M key.
Even after learning, an impersonator with the X key can omit a proof while the hash is
only `stored`. With a saved requirement a B checker needs a valid signature for this
handshake. Its fresh ephemerals and ML-KEM exchange bind the proof to this transcript.
The separate contexts and key fields distinguish roles. A relay copying the whole
exchange still needs the ML-KEM secret to derive record keys, even with the X secrets.
This assumes the algorithms in §1.5 and ML-DSA-65 hold. A proof says nothing about location.

#### Ordinary session

```
viewer                                            host
msg1 ────────────────────────────────────────────►
                         ◄─────────────────────── msg2 (bit1)
msg3 (bit1) ‖ IdentityProof ‖ hello ─────────────►
                         ◄─────────────────────── IdentityProof ‖ answer
```

Use §2.1 counters, starting at zero in each direction. Check the body length before
allocating or reading it. A proof is exactly 5,279 bytes including the tag. A missing
negotiated proof or a duplicate, misplaced or unsolicited proof ends the connection,
even in A. A refusal can end the exchange in place of a proof.

1. The viewer checks the X key. A B viewer with `required` stops before msg3 on revision 2
   or absent bit1. Otherwise it sends msg3, the negotiated proof and `ClientHello` or
   `FilesHello` in one flight, then waits.
2. The host checks pairing, permission and availability after msg3, before ML-DSA work.
   B with `required` but no viewer bit1 sends AuthResult 1. If negotiated, read exactly
   one proof. B sends 6 on a different M key or bad signature. Admit before reading the
   hello, replacing a session, waking or unlocking, or saving a name or address.
3. With proofs the host sends its proof before any answer, including a files refusal
   or late busy. The viewer expects a proof or an 18-byte AuthResult. It verifies the
   proof and decides admission before giving the host anything beyond the hello.
4. Without proofs the host decides admission after msg3. The viewer waits for the first
   proper answer to the hello (§3 or §15.1) before admission. Neither msg2 nor an
   AuthResult suffices. The existing hello and reply limits apply.

In A the usual X key checks decide access. Under the proposal, B would decide
admission again immediately before the first action, checking the current entry
against the table, the X key at this address, permission, cancellation and time.
A party with the host X key can learn the viewer's name, public keys and hello before
the viewer decides.

An AuthResult before the host's proof, or without a proof, is unproven. For an already
paired peer, B treats it as advice only. It changes no keys, entries or saved addresses
and starts nothing. This would replace the second half of §2.3 rule 2 and its use in
rule 5. The person decides whether to pair again. Code 1 reports an unknown viewer,
5 means busy and 6 reports failure to verify the viewer. Only a viewer that set bit1
may receive 6. A retains the existing behavior for 1 and 5.

#### New pairing

A follows §2.4 without proofs. Save just the X key and remove any old M entry for
it. An ordinary session can subsequently learn the M key. This also applies to B
without negotiated pairing proofs (including 3/1 and 7/1) or in revision 2.

**Proposed for B.** A new pairing ignores the saved M key entry and the ordinary-session table, even if
the entry is `required`. A successful save replaces that entry.
For a 7/3 exchange the order after msg3 is fixed.

| Sender | Records in order | Receiver |
|---|---|---|
| Host | PairReveal | Viewer checks the 49-byte body and commitment as in §2.4. An 18-byte refusal can end the exchange instead |
| Viewer | PairConfirm 1, IdentityProof | Host reads the 18-byte confirmation and waits for local approval before reading the proof |
| Host | AuthResult 0, IdentityProof | Viewer treats the 18-byte success as provisional until the proof verifies and saving succeeds |
| Viewer | hello | Only after saving. The host has the usual five seconds to read it |

Both people compare the code as in §2.4. Each side verifies the peer's proof, checks
that this is still the same allowed, uncanceled pairing within its deadline and saves
the X key and M key hash together in one write. The host does this before sending success
and sends 3 on a failed proof or save. The viewer also checks that the address still has the key it
had at the start. The 60 s host and 120 s viewer deadlines include proofs. If the host's
reply is lost or the viewer cannot save, the host may be the only side with the new
pairing. The viewer then keeps any earlier entry.

The six-digit code stays unchanged. For honest peers with fresh randomness, a binding
and hiding commitment and the same revision 3 handshake, the keys derived with ML-KEM
authenticate records on the connection whose codes were compared. The shared secret
enters key derivation, not `h` directly. The M keys arrive after the nonces, too late
to include them in this code without letting the last sender choose a key to influence it.

Before confirming a pairing without proofs, B would say “Only one key can be checked
with this computer.” Revision 2 lacks ML-KEM.

#### Routes, limits and privacy

Direct, reverse, bridge, files-only and command-line sessions, full sessions with
`glide-probe`, iPhone and iPad viewers and sessions inside direct or relayed Away
tunnels use the same negotiation. The relay itself exchanges no proofs.
The creator of a connection identifies its purpose. In B, when several routes compete,
keep other routes, wake-up and the current session until admission on a route with a
verified host proof or, where permitted without one, a proper hello answer. Only then
learn the address, name or meeting point. A keeps the existing route selection.

The Windows connection prompt, reachability probes, the updater's local knock, Away signaling and
tunnel keys, Glide Cloud enrollment and granted sessions, and the inner Secure Screens
connection remain X25519-only. Managed sessions leave the identity bits clear. UDP video
still gets keys inside the session. Wake packets, TLS, update and app signatures, SSH
and security keys are unchanged.

Each proof adds 5,283 bytes on the wire, about 42 ms at 1 Mbit/s, with no extra round
trip. The host’s five-second pre-auth budget includes proofs. Only after verifying the host key
and answering its revision 3 proof offer with bit1 does the viewer add three seconds to
its original deadline through the hello reply. Allow one body per slot and bound
concurrent verification and saves by the existing slots. Discard work after its connection
ends. A stranger gets no ML-DSA work in an ordinary session. B compares a saved hash before
signature verification. In B a wrong proof would cost the same allowance as a failed handshake.
A local fault does not. If the signing key is unusable, leave identity bits clear until
restart. A signing failure after announcing a proof ends the connection. If the checker
cannot read its entries in time, A skips learning, a B host sends 5 and a B viewer reports
a local error.

Proofs are encrypted, but an observer can see fixed record lengths. A connecting viewer
can see the host's offers, which reveal capabilities independently of saved entries.
A recipient could show a signature to others as evidence of participation with an X key.
It contains no time, session content or consent. Do not log or retain proofs.

A continues to allow revision 2 for older peers and the updater's knock. B would
limit that choice for peers with a saved requirement. Removing revision 2 and requiring
proofs even for `unknown` or `stored` peers would be a major-version change.

[Shared examples](identity-vectors.json) use throwaway keys and deterministic signatures
for reproducibility only. Run `python3 tools/gen_identity.py OUTPUT` and
`python3 tools/test_identity.py` with the pinned Python packages and OpenSSL 3.5 or later.

## 3. Messages

### Client → Host

| type | name | payload |
|----|----|----|
| `0x0A` | PairConfirm | auth phase only, see §2.2 |
| `0x01` | ClientHello | `u16 version` (= 2), `u32 codec_caps`, `u16 view_w`, `u16 view_h` (physical pixels of the monitor the viewer window is on — not necessarily the primary), `u8 mode`, `u8 max_fps`, `str client_name` |
| `0x10` | MouseMove | `f32 x`, `f32 y` — normalized 0..1 over the host display |
| `0x11` | MouseButton | `u8 button` (0 L, 1 R, 2 M, 3 back, 4 fwd), `u8 down` (1/0) |
| `0x12` | MouseWheel | `f32 dx`, `f32 dy` — in wheel notches (1.0 = one notch, fractional OK). `dy > 0` = wheel pushed away from user (scroll up). `dx > 0` = scroll right |
| `0x13` | Key | `u16 hid_usage` (USB HID Keyboard page 0x07), `u8 down` (1/0). A down for an already-held key is an autorepeat |
| `0x14` | ReleaseAll | (none) — host releases every held key/button. Viewers send a `Ping` at least once a second. After 2 seconds without a byte a Windows or Linux host lets go of held keys, except Shift, Ctrl, Alt and Super and except mouse buttons; after 15 seconds every host ends the session, which releases the rest |
| `0x15` | ViewSize | `u16 view_w`, `u16 view_h` — physical pixels of the monitor/area the viewer will present on (the window's current monitor in fullscreen). Sent whenever it changes (window moved to another monitor, display mode change). The host re-captures so the encoded width ≤ `view_w` and follows with `VideoConfig` + keyframe. Optionally followed by `u16 screen_w`, `u16 screen_h`, `u16 scale`, see §3.3 |
| `0x16` | SetDisplayPreference | `u8 mode` — display-mode preference for this session, with a body for mode 5, see §3.3 |
| `0x17` | Scroll | `u8 flags`, `f32 dx`, `f32 dy` — wheel/touchpad scroll with its source, see §3.6 (only after `InputCaps` bit0) |
| `0x18` | MouseDelta | `i16 dx`, `i16 dy` — relative pointer motion, see §3.6 (only after `InputCaps` bit1) |
| `0x19` | KeyExtra | `u8 kind`, then a kind-specific body: lock-key state, a consumer (media) key or typed text, see §3.6 (only after `InputCaps` bit2/bit3/bit4) |
| `0x1A` | SelectDisplay | `u32 display_id` — which Mac display to stream (0 = the host's default), see §3.5 |
| `0x1B`, `0x1C` | Touch, Pen | fingers and pen, see §3.10 (only after `InputCaps` bit5/bit6) |
| `0x20` | RequestKeyframe | (none) |
| `0x21` | SetMode | `u8 mode` (0 fast, 1 sharp, 2 hybrid), `u32 bitrate_kbps` (0 = auto), `u8 max_fps` (0 = keep) |
| `0x30` | Ping | `u64 client_time_us` |
| `0x48` | AwayServer | a server for a host that has none — see §3.9 (only after the host sent one with state 0) |
| `0x49` | UpdateHost | (none) — "install the newest Glide on yourself", see §3.11 (only after a `HostApp` that allows it) |
| `0x50` | Clipboard | clipboard snapshot, see §5 (only after the host sent `ClipboardCaps`) |
| `0x52` | ClipboardSwitch | `u8 on` — clipboard sync on or off for this session, see §5 (only after a `ClipboardCaps` with bit 3) |
| `0x53` | ClipboardTakes | `u32 formats` — which formats the viewer takes, see §5.1 (only after a `ClipboardCaps` with bit 4 or 5) |
| `0x62` | AudioEnable | `u8 enabled` — see §3.2 |
| `0x70`–`0x7F` | File transfer | see §6 (only after the host sent `FileCaps`; `0x7B` and `0x7D` only after it set `FileCaps` bit 2, §6.7; `0x7A` and `0x7C` only after it set bit 3, §6.8) |
| `0x80` | LatencyEnable | `u8 flags` — see §3.4 |
| `0x82` | LatencyReport | viewer latency breakdown — see §3.4 |
| `0x91`, `0x93`–`0x95` | Security keys | `SkEnable`, channel data/acks/closes, see §7 (only after the host sent `SkCaps`) |
| `0xA1`–`0xA4` | USB redirection | `UsbAttach`, device data/acks/detaches, see §8 (only after the host sent `UsbCaps`; specified, not implemented) |
| `0xB1`, `0xB3` | UDP video | `UdpAnswer`, `UdpClose`, see §9 (only after the host sent `UdpOffer`) |
| `0xE1` | AudioCodec | `u8 codec` — see §3.2 (only after a `SoundCaps` with bit 0) |
| `0xE2`–`0xE3` | Microphone | `MicConfig`, `MicFrame`, see §14 (only after a `SoundCaps` with bit 1) |
| `0xC1`–`0xC3` | Secure screens | `SecureOpen`, inner data/closes, see §10 (only after the host sent `SecureCaps`; specified, not implemented) |
| `0xD1`, `0xD3` | Power and privacy screen | `PowerCommand`, `PrivacySwitch`, see §12 (only after the host sent `PowerCaps`) |
| `0xD9`–`0xDB` | Game controllers | `PadAttach`, `PadState`, `PadDetach`, see §11 (only after a `PadCaps` with `status` 0) |
| `0xE9`, `0xEA`, `0xEC`, `0xED` | Every display at once | `StreamOpen`, `StreamClose`, `StreamData`, `StreamFocus`, see §13 (only after the host sent `StreamCaps`) |
| `0xF0`, `0xF2`, `0xF4`, `0xF5` | The host's files | see §15 (only after the host set `FileCaps` bit 5) |
| `0xF6` | FilesHello | `u16 version` (= 2), `u32 flags` (0), `str client_name` — in the place of ClientHello: only files, no screen, see §15 |

`codec_caps` bits (despite the name, a general capability mask): bits 0–7 are video codecs —
`0` HEVC 4:2:0, `1` HEVC 4:4:4, `2` H.264 4:2:0; bits 8+ are non-video features — `8` clipboard
sync (§5), `9` audio PCM, `10` audio Opus (§3.2), `11` file transfer (§6), `12` input
extensions (§3.6), `13` display selection (§3.5), `14–15` viewer keyboard geometry (a 2-bit
field, §3.6), `16` clipboard privacy (§5), `17` security keys (§7), `18` USB redirection (§8, specified, not
implemented), `19` UDP video transport (§9), `20` pasting the host's copied files (§6.7), `21` host screen state
(§3.7), `22` pasting the viewer's copied files on the host (§6.8), `23` secure screens (§10, specified, not implemented),
`24` clipboard switch (§5), `25` power, wake and privacy screen (§12), `26` game controllers (§11), `27` microphone (§14), `28` touch and pen (§3.10), `29` every display at once (§13), `30` window matching (§3.3). Hosts ignore bits
they don't know;
codec selection looks at bits 0–7 only.
`mode`: `0` fast (4:2:0 only), `1` sharp (4:4:4 every frame), `2` **hybrid** (4:2:0 while the screen
changes + a 4:4:4 refinement layer once it settles; see §3.1). Hybrid requires `codec_caps` bit 1;
the host falls back to fast otherwise. Viewers that support it should default to hybrid.

Modifier remapping (e.g. Windows Ctrl → Mac Command) is the **client's** job:
the host injects exactly the HID usages it receives.

`MouseMove` coordinates span the edges of the captured display, not the centers of its edge
pixels: `x = 0` is the left edge and `x = 1` the right edge, so the host maps `x · width` (in its
own units, e.g. points), clamped inside the display. Viewers send the center of the pixel under
the pointer within the drawn video rectangle, `(px + 0.5) / rect_width` (likewise for `y`),
clamped to 0..1 when the pointer is over a letterbox bar.

Input values are untrusted. A `MouseMove` or `MouseWheel` with a NaN or infinite `f32`,
a `MouseMove` coordinate outside ±1000, or a `MouseWheel` delta outside ±10000 notches
is malformed. The Mac host applies the same finite-value and ±10000 checks to both axes
of `Scroll`. The host drops malformed input and keeps the session open. Finite mouse
coordinates outside 0..1 are clamped to the display.

The Mac host clamps nonzero `SetMode` requests to 1000–250000 kbps and 10–240 fps, subject to
the host's configured frame-rate cap. The Windows host clamps them to 1000–200000 kbps and
10–144 fps (and `ClientHello.max_fps` to 10–144, 0 = 60). A zero bitrate selects automatic
bitrate, and zero fps keeps the current limit subject to the host cap. `ViewSize` carries the
dimensions separately.

### Host → Client

| type | name | payload |
|----|----|----|
| `0x08` | AuthResult | auth phase only, see §2.2 |
| `0x09` | PairReveal | auth phase only, see §2.2 |
| `0x02` | ServerHello | `u16 version` (= 2), `str host_name`, then a `VideoConfig` body (below) |
| `0x04` | SharpLayerConfig | `VideoConfig` body for the refinement layer (hybrid mode only; sent right after `ServerHello`/`VideoConfig`). Same width/height as the base layer, HEVC 4:4:4 |
| `0x05` | DisplayInfo | `u8 preference`, `u16 mode_w`, `u16 mode_h`, `u8 hidpi` — see §3.3 |
| `0x4B` | DisplayMatchResult | `u32 token`, `u8 result` — see §3.3 (only to clients with caps bits 13 and 30) |
| `0x06` | DisplayList | the Mac's displays and which one is streamed — see §3.5 (only to clients with caps bit 13) |
| `0x07` | DisplayChanged | `u32 display_id`, `u8 reason`, `u32 requested_id` — see §3.5 (only to clients with caps bit 13) |
| `0x03` | VideoConfig | `u16 width`, `u16 height` (encoded pixels), `u8 codec` (1 HEVC, 2 H.264), `u8 chroma` (0 4:2:0, 1 4:4:4), `u8 color` (0 BT.709 limited), `f32 scale` (host backing scale, e.g. 2.0) |
| `0x31` | Pong | `u64 client_time_us` (echoed), `u64 host_time_us` |
| `0x40` | VideoFrame | `u32 frame_id`, `u64 capture_time_us` (host monotonic), `u8 flags`, [rects], then Annex-B elementary stream bytes. Flags: bit0 keyframe; bit1 refresh (re-encode of unchanged content for quality — `capture_time_us` is the original capture, so exclude from latency stats); bit2 **sharp layer** (decode with the refinement-layer decoder, see §3.1); bit3 **has rects**: the payload starts with `u16 n` then `n` × (`u16 x, y, w, h`) in encoded pixels, before the Annex-B bytes |
| `0x41` | CursorPos | `f32 x`, `f32 y` (normalized), `u8 visible` |
| `0x42` | CursorShape | `u32 shape_id`, `u16 w`, `u16 h`, `u16 hot_x`, `u16 hot_y`, then `w*h*4` bytes BGRA, straight (non-premultiplied) alpha, top-down rows |
| `0x43` | CursorShapeRef | `u32 shape_id` — switch to a previously sent shape |
| `0x44` | InputCaps | `u32 flags` — which §3.6 input messages the host accepts (only to clients with caps bit 12) |
| `0x45` | TextMissing | (empty) — not all of a typed text was seen where it went, see §3.6 (only after `Text`; v1.30) |
| `0x46` | HostState | `u8 screen`, `u8 access` — what the host's screen shows, see §3.7 (only to clients with caps bit 21) |
| `0x47` | HostType | `u8 type` — what kind of computer the host is, see §3.8 |
| `0x48` | AwayServer | where the host can be reached from anywhere — see §3.9 |
| `0x49` | HostApp | `u8 how`, `str version` — the host's Glide and who updates it, see §3.11 |
| `0x4A` | UpdateState | `u8 state`, `u8 percent`, `str version` — how the update goes, see §3.11 (only after `UpdateHost`) |
| `0x50` | Clipboard | clipboard snapshot, see §5 (only to clients with caps bit 8) |
| `0x51` | ClipboardCaps | `u32 formats`, `u32 max_bytes` — see §5 (only to clients with caps bit 8) |
| `0x60` | AudioConfig | see §3.2 (only to clients with caps bit 9) |
| `0x61` | AudioFrame | see §3.2 (only to clients with caps bit 9) |
| `0x70`–`0x7F` | File transfer | see §6 (only to clients with caps bit 11; `0x7A` and `0x7C` only to clients with caps bit 20, §6.7; `0x7B` and `0x7D` only to clients with caps bit 22, §6.8) |
| `0x81` | FrameTiming | per-frame host timestamps, see §3.4 (only after `LatencyEnable`) |
| `0x90`, `0x92`–`0x95` | Security keys | `SkCaps`, channel opens/data/acks/closes, see §7 (only to clients with caps bit 17) |
| `0xA0`, `0xA2`–`0xA4` | USB redirection | `UsbCaps`, device data/acks/detaches, see §8 (only to clients with caps bit 18; specified, not implemented) |
| `0xB0`, `0xB2` | UDP video | `UdpOffer`, `VideoPath`, see §9 (only to clients with caps bit 19) |
| `0xE0` | SoundCaps | `u32 flags` — see §3.2 and §14 (only to clients with caps bit 10 or 27) |
| `0xE4` | MicState | `u8 state`, `u8 why` — see §14 (only to clients with caps bit 27) |
| `0xC0`, `0xC2`–`0xC3` | Secure screens | `SecureCaps`, inner data/closes, see §10 (only to clients with caps bit 23; specified, not implemented) |
| `0xD0`, `0xD2`, `0xD4` | Power and privacy screen | `PowerCaps`, `PowerResult`, `PrivacyState`, see §12 (only to clients with caps bit 25) |
| `0xD8`, `0xDC`, `0xDD` | Game controllers | `PadCaps`, `PadRumble`, `PadResult`, see §11 (only to clients with caps bit 26) |
| `0xE8`, `0xEB`, `0xEC` | Every display at once | `StreamCaps`, `StreamState`, `StreamData`, see §13 (only to clients with caps bits 13 and 29) |
| `0xF1`, `0xF3` | The host's files | answers to `0xF0` and `0xF2`–`0xF6`, see §15 |

Rules:
- Host sends `ServerHello` after it accepted the viewer (§2.3) and received `ClientHello`.
- A `VideoConfig` (or `ServerHello`) always precedes the first `VideoFrame` of a new
  configuration, and the next `VideoFrame` is a keyframe. Client must reset its decoder.
- Keyframes carry VPS/SPS/PPS (HEVC) or SPS/PPS (H.264) in-band, Annex-B with 4-byte start codes.
- An H.264 picture has at most 36864 blocks of 16x16 pixels (4096 x 2304 has exactly that many; level 5.2):
  many decoders take no larger ones. The host scales a larger display down, in its shape. Hosts up to
  Glide 0.9.8 may send larger ones.
- No B-frames; decode order == display order. Client should display every frame immediately.
- The host only sends frames when the screen changes; long gaps are normal.
- `CursorShape` sizes are in **host pixels**; client may scale by its own view scale. `w` and `h`
  are at most 256 (hosts don't send larger shapes; viewers ignore them). Viewers bound their shape
  cache (Glide's: 1024 shapes / 64 MiB, then it starts over); a `CursorShapeRef` to a shape the
  viewer doesn't have leaves the current cursor unchanged.

## 3.1 Hybrid mode and the viewer canvas

The viewer keeps a **canvas**: an RGB texture the size of the encoded video, which is what it
presents. Two independent decoders feed it:

- **Base layer** (`flags` bit2 = 0): the normal continuous 4:2:0 stream (P-frames reference
  earlier base-layer frames only). Every base frame must be decoded, in order. After decoding:
  - if bit3 (has rects) is set and the frame is not a keyframe, copy **only those rectangles**
    from the decoded frame into the canvas (content outside them is unchanged on the host, and
    the canvas may hold sharper pixels there);
  - otherwise copy the whole frame.
- **Sharp layer** (`flags` bit2 = 1): always a standalone keyframe (IDR, HEVC 4:4:4, format per
  `SharpLayerConfig`). Decode it with a separate decoder and copy the **whole** frame into the canvas.

The host requests a sharp frame (an on-demand screenshot) only once the screen has been still and
every base frame captured before the request has been sent; the sharp frame's `capture_time_us`
is the request time. Base frames captured after the request may arrive before the sharp frame
(its capture and encode take a while), so the sharp frame can briefly overwrite newer content;
the host then sends a base-layer patch (rects, or a full update) re-applying everything that
changed since the request. Applying frames in arrival order is therefore always correct: the
canvas ends up matching the host once the patch arrives.

When to sharpen is the host's choice, and viewers don't rely on it. A host may encode the picture it
captured last instead of taking a new one (the Windows host does). It then has nothing to send again
if that picture was still the latest when the sharp frame went out. A host drops a sharp frame when a
large part of the screen changed while it was being made. In hybrid mode a host that can't make sharp
frames for a while (all encoder sessions of its graphics card are in use, say) sends base frames
only: a `SharpLayerConfig` doesn't promise that a sharp frame follows.

A viewer whose decoders run side by side doesn't have to make the base layer wait for a sharp frame
before it. It may show a later base frame first, as long as the sharp frame, once decoded, doesn't
cover it: the later rects go back on top (from the newest base picture, which has them all), and a
sharp frame older than a whole base picture on screen is dropped. While the canvas holds no sharp
pixels, a base frame with rects may also be shown whole. Both end in the same picture as arrival order.

Both layers MUST be converted to RGB in exactly the same way, whatever color description (VUI) their
streams carry: BT.709 matrix, limited range, 4:2:0 chroma sited on the even columns, between two rows.
A viewer whose sharp-layer decoder keeps failing sends `SetMode` with mode 0 and goes on without it.

Rects are clamped to the frame, already padded by the host for codec bleed; the viewer applies
them as-is. Hosts MUST align rect edges to multiples of 16 encoded pixels (so 4:2:0 chroma never
straddles a rect edge). A base-layer frame without bit3 is a full update (used for keyframes,
large changes, and modes 0/1). bit3 with `n = 0` means "decode only, leave the canvas unchanged"
(the frame still advances the base decoder's reference chain).

A `VideoConfig` resets the base decoder and the canvas and invalidates the sharp layer; in hybrid
mode the host always follows it with a fresh `SharpLayerConfig`.

## 3.2 Audio (v1.2, Opus v1.25)

What the host plays, streamed to the viewer's speakers. One-way, host → client; lowest latency first. (The
other way, §14.)

**Capability.** ClientHello `codec_caps` bit **9** = `AUDIO_PCM`: the viewer can play `AudioFrame`s with codec
1. Bit **10** = `AUDIO_OPUS`: also with codec 2; only together with bit 9. A viewer that doesn't set bit 9
never receives `AudioConfig` or `AudioFrame`; a host without audio support ignores the bits.

| dir | type | name | payload |
|----|----|----|----|
| H→C | `0x60` | AudioConfig | `u8 codec` (0 off, 1 PCM s16le, 2 Opus), `u32 sample_rate` (Hz), `u8 channels`, `u16 frame_samples` (nominal samples per channel per `AudioFrame`; informational) |
| H→C | `0x61` | AudioFrame | `u32 seq`, `u64 capture_time_us` (host monotonic clock — the same clock as `VideoFrame`/`Pong` — of the frame's **first** sample), then the payload. Codec 1: interleaved signed 16-bit little-endian samples, `n × channels × 2` bytes (`n` = payload bytes / (2 × channels)). Codec 2: one Opus packet (RFC 6716 §3) |
| C→H | `0x62` | AudioEnable | `u8 enabled` — 1 = send audio, 0 = stop sending (viewer muted) |
| H→C | `0xE0` | SoundCaps | `u32 flags` — bit 0: the host can send Opus, so `AudioCodec` works; bit 1: it takes a microphone (§14). Other bits are ignored |
| C→H | `0xE1` | AudioCodec | `u8 codec` — 1 or 2: which one the viewer wants from now on |

Rules:
- Audio is **on by default** when the viewer sets bit 9; no `AudioEnable` is needed to start it.
- The host sends `AudioConfig` before the first `AudioFrame`, whenever the format or the codec changes, and
  again before the first frame after each `AudioEnable(1)`. An `AudioConfig` starts a new audio stream. If
  sample rate and channels are the same as before and the viewer hasn't muted in between, it plays on: it
  keeps what it has buffered and joins the new stream by the capture times (see Opus). Otherwise it flushes its
  jitter buffer and reopens its output device. `codec = 0` means the host has no audio for this session
  (disabled or capture unavailable): the viewer releases its output device.
- PCM frames carry **at most 10 ms** of audio (≤ 480 samples at 48 kHz) and are sent as soon as
  they are captured (no pacing). The host splits larger capture buffers into near-equal frames.
- `seq` increments by 1 for every frame the host produces, **including frames it drops** (it
  drops audio only when the connection backlog is far beyond the video backpressure limit). A
  gap in `seq` is lost audio; the viewer doesn't insert silence for it — that would only add latency.
- A PCM payload whose length is not a multiple of `2 × channels`, or an Opus packet that can't be decoded or doesn't
  hold exactly 20 ms, is malformed; the viewer drops it.
- A viewer may ignore a host that sends new `AudioConfig`s all the time (Glide's: more than 20 at once, then two a second) and play
  nothing until that stops.
- `AudioEnable(0)`: the host stops sending `AudioFrame`s until `AudioEnable(1)`. Muting is the
  viewer's job; the host never changes the Mac's own volume.

**Opus.** For connections where 1.5 Mbit/s matter. Always 48000 Hz, 1 or 2 channels, one packet of **20 ms**
per `AudioFrame` (`frame_samples` 960) and at most 1500 bytes, encoded at a **constant bit rate**: with a variable one the
sizes of encrypted packets tell something about what is said. Glide's hosts send stereo at 128 kbit/s, and half
of that, down to 32, each time they have to drop sound.
- To a viewer with bits 9 and 10, a host that has Opus sends `SoundCaps` after `ServerHello` (after the other
  capability messages) and before its first `AudioConfig`. It starts with PCM.
- The viewer decides, because it sees the round trip, the queue and the lost frames. It sends `AudioCodec`
  whenever its choice changes, only after a `SoundCaps` with bit 0. The host follows with an `AudioConfig` as soon as
  it can. It ignores a codec it doesn't know and keeps sending PCM while its sound isn't 48000 Hz with 1 or 2
  channels.
- An encoder looks ahead (6.5 ms in libopus), so the sound that comes out of the decoder is older than what
  went into the encoder for the same packet. `capture_time_us` is the time of the first sample that comes
  **out**, so that both codecs mean the same time.
- After a change of codec, the new stream begins where the old one ended or up to 40 ms before (an encoder may
  start with sound that was sent already, so that it doesn't begin with a jump). It SHOULD repeat at
  least 5 ms: some encoders shift low tones a little, which would click at a hard change. The viewer keeps one copy
  of what it gets twice, and goes over from one to the other in the last few ms of it. From Opus to PCM, the host
  sends as PCM what the encoder still had, with 5 ms from before.

Glide's viewers (non-normative) ask for Opus when the shortest round trip of the last 8 is 30 ms or more, when frames are
lost, and when a queue of 40 ms or more stands on the way for three seconds; and for PCM again below 15 ms,
once there was no such trouble for a minute (twice as long after each time, up to 16 minutes). In a session through a
meeting point (§3.9) they always ask for Opus, however short the round trip is.

**Hosts other than a Mac.** A Windows or Linux host sends what its default output plays, converted to
48 kHz stereo, and follows when another output becomes the default. Unlike a Mac host's, that includes
what a Glide viewer on that computer plays. If two such computers control each other, each would send back
what the other plays, and it echoes. A host that can leave out what its own viewer plays SHOULD do so.
While nothing plays, it may send nothing.

A host may send `AudioConfig` as soon as it captures: before there is any sound, and also while the
viewer has sound off. The viewer then knows that there is something to mute. For the viewer, a new
stream after `AudioEnable(1)` still starts with the next `AudioConfig`; it drops `AudioFrame`s that
arrive before that.

**Playback** (non-normative; all of Glide's viewers do the same, `windows/src/audio.rs` and
`mac/Sources/GlideCore/ViewerSound.swift`). Arrival time minus `capture_time_us`, compared with the smallest one of
the last 30 s, is how late a frame is. A sample is played as long after its capture as covers

- the lateness of the last 10 s, and of the last 5 minutes but for the two worst seconds,
- what the output device takes at once, and
- 8 ms to spare.

That is about 18 ms on a wired network with 10 ms periods, and more on a worse one, at most 160 ms (counted from
what arrives now if a queue holds up everything, the picture too). While the delay is within −2.5/+6 ms of this, output is
bit-exact. Outside, the sound is resampled by 0.2 to 0.5 % until it is back; where more is needed (12 ms too
little, or more than 100 ms in all), a few ms are repeated or left out where the waveform fits best, with a
crossfade. When nothing is left, the last few ms repeat, fading out within 70 ms. More than 200 ms too late, sound is
dropped.

Reference encodings (`docs/sound-vectors.json`; `docs/opus-vectors.json` has packets made by libopus to decode):

```
AudioConfig {codec 1, 48000 Hz, 2 ch, 480}              60 01 80bb0000 02 e001
AudioFrame  {seq 7, t 1000000 µs, L/R 1,-1, 32767,-32768} 61 07000000 40420f0000000000 0100 ffff ff7f 0080
AudioEnable {0}                                         62 00
AudioConfig {codec 2, 48000 Hz, 2 ch, 960}              60 02 80bb0000 02 c003
SoundCaps   {Opus, microphone}                          e0 03000000
AudioCodec  {Opus}                                      e1 02
```

## 3.3 Display preference (v1.3)

The host may switch its display mode to suit the viewer (`automatic` policy, configurable on
the host). The viewer can choose the preference **for the current session**:

| dir | type | name | payload |
|----|----|----|----|
| C→H | `0x16` | SetDisplayPreference | `u8 mode`, followed by the window request below for mode 5 |
| H→C | `0x05` | DisplayInfo | `u8 preference`, `u16 mode_w`, `u16 mode_h`, `u8 hidpi` |

`mode` / `preference`: `0` automatic, `1` crisp (non-HiDPI, pixels 1:1 with the viewer), `2` smooth
(HiDPI looking like ~2/3 of the viewer), `3` retina (HiDPI, backing pixels 1:1 with the viewer),
`4` manual ("don't change").

- `SetDisplayPreference` applies immediately (the host may switch modes, then re-captures:
  `VideoConfig` + keyframe as usual). It lasts until the session ends; it is not persisted, and a
  change of the policy on the host itself overrides it. Unknown values are ignored.
- `DisplayInfo` reports the preference in force for this session and the current mode: `mode_w` ×
  `mode_h` is the "looks like" size in points, `hidpi` = 1 if the mode has Retina backing (pixels =
  2× points). `0×0` = unknown. The host sends it right after `ServerHello` (and the clipboard/audio
  messages that follow it) and again whenever the preference or mode changes.
- Older peers ignore these: viewers ignore unknown host message types; a host that doesn't know
  `0x16` logs and drops it. A viewer that never got `DisplayInfo` should treat the feature as unavailable.

**Match a window (Mac, optional).** A viewer sets ClientHello bits 13 and 30. A Mac that
accepts display control can then mark each eligible display in DisplayList with bit 5 and
identify its own virtual display with bit 4. Without both capabilities and the offer, the
viewer fits the picture locally. Other hosts and viewers continue using modes 0–4.

Only for the main stream, SetDisplayPreference mode `5` carries these additional fields in order.

| Field | Meaning |
|---|---|
| `u32 token` | Viewer request number, different for each request in this session |
| `u32 display_id` | Nonzero ID of the display being streamed |
| `u8 kind` | 0 restore, 1 physical, 2 Glide virtual |
| `u16 width`, `u16 height` | Usable window in logical points, 640–1920 by 480–1728, or both zero for restore |

The viewer asks for the settled window, independently of zoom, keyboard and video size.
The Mac checks control permission, session ownership, current display ID and kind, host
settings and manual overrides. It prefers a desktop mode of the requested shape (up to 3% difference for safe insets)
or a Retina mode on the existing virtual display. It never creates a display or changes
the arrangement for this request. ViewSize still limits capture and cannot resize a match.
DisplayInfo continues to report the underlying policy and actual mode.

DisplayMatchResult echoes the token. Result `0` means restored or released, `1` matched
after read-back, `2` no suitable mode, `3` refused or failed, `4` superseded on the Mac.
The latter can follow a success for the same token. Only the latest request counts.
A newer request may supersede a pending one. Restore on failure, release, display change
or disconnect, except that a manual mode change wins. A viewer never substitutes an
extended desktop for a physical one without a separate choice.

**PC and Linux hosts (v1.17)** use the same messages (docs/design/FITTED_SCREEN.md):

- `mode_w` × `mode_h` in `DisplayInfo` is the display's mode in pixels and `hidpi` is 0; the scale is
  the one in `VideoConfig`. `crisp`, `smooth` and `retina` stand for a scale of 100, 150 and 200 %, on
  the mode that suits the viewer best. `automatic` changes the mode and the scale only if that is
  clearly better.
- The host answers every `SetDisplayPreference` with a value it knows with a `DisplayInfo`, even if nothing
  changed. It may refuse one (a full-screen game runs): it then goes on with the one before, and the
  `DisplayInfo` says so.
- Nothing of this happens in a view-only session (§3): the host sends no `DisplayInfo` there.

**The viewer's screen.** `view_w` × `view_h` in `ViewSize` can be a window, and a monitor that follows
every change of a window's size would flicker. So a viewer adds three fields to `ViewSize`:

| field | |
|----|----|
| `u16 screen_w`, `u16 screen_h` | the whole screen its window is on, in physical pixels, as it is turned now, within the viewer's own limit for the picture's size if it has one |
| `u16 scale` | how much that screen enlarges its content, in percent: 100, 150, 200 on a Retina display |

- The payload has 4 bytes, or 10 with these fields. A receiver takes one or the other, ignores what
  follows the 10 bytes, and treats a payload of 5 to 9 bytes as malformed.
- A screen that isn't between 320×200 and 16384×16384 is unknown, and so is a scale that isn't
  between 50 and 500. `0` says it on purpose.
- A viewer sends such a `ViewSize` once, right after the `HostType` (§3.8) of a PC or Linux computer,
  and again when one of the values changed. A screen that is being turned is sent when it is at rest.
- A host whose `automatic` needs the screen leaves its display alone until it knows it. It doesn't
  switch a real monitor again because the viewer's screen changed.
- Older hosts read the first 4 bytes and ignore the rest.

Reference encodings (both implementations test these):

```
SetDisplayPreference {3 retina}                     16 03
DisplayInfo {automatic, 1920x1080, hidpi}           05 00 8007 3804 01
DisplayInfo {manual, 2560x1600, not hidpi}          05 04 000a 4006 00
ViewSize {1600x900}                                 15 4006 8403
ViewSize {1600x900, screen 3024x1964, 200 %}        15 4006 8403 d00b ac07 c800
```

More of `ViewSize` is in `docs/display-vectors.json` (`view_sizes`).

## 3.4 Latency instrumentation (v1.4)

Message types `0x80–0x8F` are reserved for latency measurement. Everything here is optional and
informational: a peer that doesn't implement it loses nothing but numbers.

| dir | type | name | payload |
|----|----|----|----|
| C→H | `0x80` | LatencyEnable | `u8 flags` — bit0: send `FrameTiming` for every `VideoFrame` (1 = on, 0 = off) |
| H→C | `0x81` | FrameTiming | `u32 frame_id`, `u64 capture_us`, `u8 flags`, then five `u32` offsets in µs after `capture_us`: `callback`, `submit`, `encoded`, `enqueued`, `sent` |
| C→H | `0x82` | LatencyReport | `u16 samples`, `u8 flags`, then eight `u32` µs: `host`, `network`, `queue`, `decode`, `render`, `scanout`, `total`, `ground_truth` |

Rules:
- A viewer that wants timing sends `LatencyEnable(1)` after `ServerHello`, and `LatencyEnable(0)`
  when it no longer does (it is not gated by a caps bit; a v1.2 host ignores the unknown message).
  The Windows viewer enables timing only while its HUD or latency test is on, and toggles it
  during the session as they change. While enabled, the host follows **every**
  `VideoFrame` (base and sharp layer, refresh frames included) with a `FrameTiming` carrying
  the same `frame_id`, sent once the network stack has accepted the whole `VideoFrame` record
  (so it usually arrives right after the frame, possibly after later frames — match by id).
- `FrameTiming` fields (host monotonic clock, the clock of `capture_time_us` and `Pong`):
  `capture_us` = the frame's `capture_time_us` (ScreenCaptureKit presentation time);
  `flags` = the frame's `VideoFrame` flags; `callback` = the capture callback ran;
  `submit` = handed to the encoder; `encoded` = encoder output; `enqueued` = record queued on
  the connection; `sent` = send completion (whole record accepted by the TCP stack — not wire
  time). `0xFFFFFFFF` = not measured. For refresh frames, offsets are relative to the original
  capture and are not latencies.
- `LatencyReport` is the viewer's p50 breakdown over its last ~2 s (definitions in
  `docs/LATENCY.md`); `0xFFFFFFFF` = not measured. `flags` bit0: `total` ends at scan-out
  (else at the `Present()` call); bit1: `ground_truth` is valid (latency test mode). Viewers send
  it at most every 2 s and only after receiving at least one `FrameTiming` (proof that the host
  implements §3.4). The host uses the breakdown for its log and display. A viewer that stops
  timing sends one report with all eight timing fields set to `0xFFFFFFFF` to clear the last
  breakdown. The Mac host also clears it on `LatencyEnable(0)` and when the session ends.

Reference encodings (Rust, Swift `glide-selftest` and `mock_host.py --selftest` check these):

```
FrameTiming {id 7, capture 1000000, flags 1, callback 1500, submit 1600, encoded 9800, enqueued 9900, sent 10100}
  81 07000000 40420f0000000000 01 dc050000 40060000 48260000 ac260000 74270000
LatencyEnable {1}  80 01
LatencyReport {120 samples, flags 1, host 11000, network 1200, queue 300, decode 1800, render 400,
               scanout 6900, total 21600, ground_truth unknown}
  82 7800 01 f82a0000 b0040000 2c010000 08070000 90010000 f41a0000 60540000 ffffffff
```

The glass-to-glass test pattern (a block code of the host clock drawn on the host screen and
read back by the viewer) is not part of the wire protocol; its layout is in `docs/LATENCY.md`.

## 3.5 Multiple displays (v1.6)

A Mac can have several displays (built-in panel, external monitors, virtual displays). The host
streams exactly one of them; the viewer can see the list and pick which one (§13 adds the others). Message types
`0x06–0x07` (H→C) and `0x1A` (C→H) are reserved for this.

**Hosts other than a Mac** use the same messages. There, `id` is any nonzero number that names one
connected display for the connection; `x`, `y`, `width` and `height` are physical desktop pixels
(so `width` = `pixel_width`, `height` = `pixel_height`, and bit2 of `flags` is zero); and `vendor`,
`model`, `serial` and `name` come from the display's EDID as far as the system tells (the Windows host
sends `serial` 0). A host that can't tell a serial number makes the names of connected displays with the
same `vendor`, `model` and `name` distinct, as in `DELL U2720Q (1)` and `DELL U2720Q (2)`, numbered by
connector and not by position, so that the matching rule below finds the right one of two identical
monitors. "Someone on the Mac" is someone at the host.

**Capability.** ClientHello `codec_caps` bit **13** = `DISPLAYS`. A host sends `0x06`/`0x07` only
to viewers that set it, so an old viewer never sees them; an old host ignores the bit and logs and
drops `0x1A`. A viewer sends `SelectDisplay` only after it received a `DisplayList`.

| dir | type | name | payload |
|----|----|----|----|
| H→C | `0x06` | DisplayList | `u32 streamed_id`, `u32 selected_id`, `u8 count`, then `count` × display (below) |
| H→C | `0x07` | DisplayChanged | `u32 display_id`, `u8 reason`, `u32 requested_id` |
| C→H | `0x1A` | SelectDisplay | `u32 display_id` |

Display entry (35 bytes + name):

| size | field |
|----|----|
| 4 | `u32 id` — the macOS `CGDirectDisplayID`. **Volatile**: valid for this connection only |
| 1 | `u8 flags` — bit0 main display, bit1 built-in panel, bit2 HiDPI (current mode has Retina backing), bit3 default (what `SelectDisplay(0)` streams), bit4 Glide virtual display and bit5 window matching offered (§3.3, only with caps 13 and 30), other bits zero |
| 4 + 4 | `i32 x`, `i32 y` — top-left corner in global points (the main display's top-left is 0,0; y grows downwards) |
| 2 + 2 | `u16 width`, `u16 height` — current mode, points ("looks like") |
| 2 + 2 | `u16 pixel_width`, `u16 pixel_height` — current mode, backing pixels |
| 2 | `u16 refresh` — refresh rate in 1/100 Hz (5994 = 59.94 Hz), 0 = unknown |
| 4 + 4 + 4 | `u32 vendor`, `u32 model`, `u32 serial` — EDID identity (`CGDisplayVendorNumber`/`ModelNumber`/`SerialNumber`), 0 = unknown |
| 2 + n | `str name` — the display's localized name (`NSScreen.localizedName`), e.g. `Built-in Retina Display` |

`DisplayChanged.reason`:

| value | meaning |
|----|----|
| 0 | selected — the viewer's `SelectDisplay` was applied |
| 1 | unavailable — `requested_id` is not a display the host can stream; nothing changed |
| 2 | fallback — the selected display went away (unplugged, lid closed, asleep); streaming the default |
| 3 | restored — the selected display came back; streaming it again |
| 4 | host — someone on the Mac picked the display (menu bar) |
| 5 | default — no display is selected and the host's default changed (e.g. a new main display) |

Rules:
- **Default display.** Without a selection the host streams its default: its configured display
  (`glide-host --display ID`) while that is online, otherwise the current main display. It
  re-resolves on every capture start, never caching an ID.
- **List.** The host sends `DisplayList` once after `ServerHello`, before the first `VideoFrame`,
  and again whenever its content changes: a display appears or goes away, a mode/arrangement changes, or the
  streamed display changes. It lists the online, non-mirrored displays (at most 32) ordered by `x`,
  then `y`, then `id` (left to right), so "next display" is the one to the right. `streamed_id` is
  the display being captured; `selected_id` is the session's selection (0 = none, following the
  default; while the selected display is away it keeps the selection's last id, which is then
  not in the list). `streamed_id` may be missing from the list too (e.g. the only display is
  asleep); viewers must cope.
- **Selecting.** `SelectDisplay(id)` selects display `id` for the rest of the session (0 clears the
  selection). The host does not persist it. If `id` is not in its current list the host answers
  `DisplayChanged(streamed, 1, id)` and changes nothing. Otherwise it re-captures that display
  (`VideoConfig` + keyframe as usual), moves input mapping to it (`MouseMove` etc. are normalized
  over the streamed display), applies its display-mode policy (§3.3) to the new display and gives
  the previous display its pre-session mode back. Selecting the display already streamed answers
  `DisplayChanged(id, 0, id)` without re-capturing.
- **Order after a switch:** `VideoConfig` (+ `SharpLayerConfig`), `DisplayList`, `DisplayChanged`,
  then the keyframe of the new capture. A viewer can therefore name the new display from the list
  it just received. A `DisplayInfo` describing the new display's mode follows (it may arrive after
  the keyframe).
- **Hot-plug.** When the selected display goes away the host falls back to the default display
  and sends `DisplayChanged(default, 2, selected)`. It keeps the selection's identity (vendor,
  model, serial, name) for the rest of the session: when a display with that identity comes back
  (possibly under a new id) it switches back and sends `DisplayChanged(id, 3, id)`. Without a
  selection, a change of the default display is reported as reason 5.
- **Identity.** Display ids can change across reconnects, reboots and re-plugs. A viewer that wants
  to remember a choice stores the display's identity and, after the first `DisplayList` of a new
  connection, maps it back with the matching rule below; if it matches a display other than the
  streamed one it sends `SelectDisplay`. If nothing matches it leaves the default alone.

**Identity matching (normative; both sides use it, checked by the vectors).** Given a remembered
`(id, vendor, model, serial, name)` and the current list, the match is:

1. the entry with the same `id` **and** the same `vendor`, `model`, `serial`, if any; else
2. if the remembered `serial` ≠ 0: the first entry with the same `vendor`, `model` and `serial`;
   else none (a different unit of the same model is not the same display); else
3. (remembered `serial` = 0) the entries with the same `vendor` and `model` and `serial` = 0 —
   when `vendor` and `model` are both 0, only those whose `name` is also equal — preferring the
   first whose `name` is equal, else the first; else none.

"First" is in list order. Names are compared exactly (UTF-8 bytes).

Reference encodings (`docs/display-vectors.json`, generated by `tools/mock_host.py
--display-vectors`; checked by `glide-selftest`, `cargo test` and `mock_host.py --selftest`):

```
SelectDisplay {id 2}                    1a 02000000
SelectDisplay {automatic}               1a 00000000
DisplayChanged {id 2, fallback, req 5}  07 02000000 02 05000000
DisplayList {streamed 1, selected 0, [id 1 "Built-in Retina Display" main|builtin|hidpi|default,
             0,0 1512x982 pt 3024x1964 px 120 Hz, 0610/a04e/0]}
  06 01000000 00000000 01 01000000 0f 00000000 00000000 e805 d603 d00b ac07 e02e
     10060000 4ea00000 00000000 1700 4275696c742d696e20526574696e6120446973706c6179
```

## 3.6 Input extensions (v1.7)

Optional input messages for native-feeling control: scrolling that keeps its source (touchpad
or wheel), relative pointer motion for games and 3D apps, lock-key sync and media keys. They are
negotiated, so old peers on either side lose nothing:

- Bits 14–15 of `ClientHello.codec_caps` are a 2-bit field (`(codec_caps >> 14) & 3`) with the
  viewer's physical keyboard geometry: `0` unspecified, `1` ANSI, `2` ISO, `3` JIS. It is
  independent of bit 12 and needs no answer. Older hosts ignore these bits, and older viewers
  send `0`. The Mac host uses it for the session's injected keyboard type and the ISO key swap
  (HID `0x35` ↔ `0x64`). `0` keeps the host's own keyboard type, and the host override
  `GLIDE_KEYBOARD_TYPE` always wins. The Windows viewer derives it from the active keyboard
  layout: US → ANSI, Japanese → JIS, common European layouts → ISO, anything else `0`.
- The viewer sets `codec_caps` bit **12** in `ClientHello` when it implements this section.
- A host that implements it answers such a viewer with **`InputCaps` (`0x44`)** once, after
  `ServerHello` (next to `ClipboardCaps` / `FileCaps`). It never sends `InputCaps` to a viewer
  without bit 12.
- The viewer sends `0x17`–`0x19` **only** for features whose `InputCaps` bit is set. Without
  `InputCaps` (an older host) it keeps using `MouseWheel` / `Key` as before. (An older host logs
  and drops an unknown message after authentication, but viewers must not rely on that.)

`InputCaps` flags (viewers ignore bits they don't know; hosts set only what they implement):

| bit | feature | message |
|----|----|----|
| 0 | scroll with source | `0x17` Scroll |
| 1 | relative pointer motion | `0x18` MouseDelta |
| 2 | lock-key state | `0x19` kind 0 |
| 3 | consumer (media) keys | `0x19` kind 1 |
| 4 | typed text | `0x19` kind 2 |
| 5 | touch (only to viewers with caps bit 28) | `0x1B`, §3.10 |
| 6 | pen (only to viewers with caps bit 28) | `0x1C`, §3.10 |

### `0x17` Scroll (C→H)

`u8 flags`, `f32 dx`, `f32 dy`. The deltas have the units and signs of `MouseWheel` (`0x12`):
notches, 1.0 = one detent = Windows `WHEEL_DELTA` 120, `dy > 0` scrolls up, `dx > 0` scrolls
right. They describe the scroll the user wants: a viewer-side "natural scrolling" option is
applied by the viewer before sending. `flags` bit0 **precise**: the source is continuous (a
precision touchpad or a high-resolution wheel) rather than a notched wheel. Other bits are 0 and
ignored. A viewer that negotiated bit0 sends `Scroll` instead of `MouseWheel`.

The host should inject:
- **discrete** (bit0 = 0): a line-based mouse-wheel scroll, 3 lines per notch (the Windows
  default), so applications apply their own wheel behavior (for example smooth-scroll animation);
- **precise** (bit0 = 1): pixel scrolling (48 px per notch) as a gesture: the first event after
  a pause begins it, later events continue it, and the host ends it after about 100 ms without a
  precise event (or when a discrete scroll, `ReleaseAll` or a disconnect intervenes).

For `MouseWheel` from viewers without this section, hosts may infer the source: whole-notch deltas
are discrete, fractional ones precise.

### `0x18` MouseDelta (C→H)

`i16 dx`, `i16 dy`: relative motion in device counts, without pointer acceleration (Windows raw
input), `+x` right, `+y` down. The viewer sends it only while its relative ("pointer lock") mode
is on, which hides and confines its local cursor; larger motions are split over several messages.
The host moves its pointer by (`dx`, `dy`) points from where it is, clamped to the display, and
reports the unclamped motion as the event's delta, so applications that read deltas (games, 3D
viewports) keep turning at the screen edge. Buttons and scrolling keep using `0x11`/`0x12`/`0x17`.
A later `MouseMove` returns to absolute positioning.

### `0x19` KeyExtra (C→H)

`u8 kind`, then:

| kind | name | body |
|----|----|----|
| 0 | LockState | `u8 locks` — bit0 Caps Lock on, bit1 Num Lock on, bit2 Scroll Lock on |
| 1 | ConsumerKey | `u16 usage` (USB HID Consumer page `0x0C`), `u8 down` (1/0) |
| 2 | Text | `str text` — characters to type, 1 to 256 bytes |

Hosts ignore kinds they don't know.

- **LockState** is the viewer's absolute lock-key state. With bit2 negotiated the viewer leaves
  the Caps Lock and Num Lock keys to its own OS (so its LEDs and state stay right) instead of
  forwarding them as `Key`, and sends `LockState` after `InputCaps`, whenever it regains focus and
  whenever a lock key changes. The host applies Caps Lock to the key events it injects. A Mac has
  no Num Lock or Scroll Lock, so a Mac host ignores those bits (the viewer sends navigation usages
  for keypad keys while Num Lock is off).
- **ConsumerKey** carries media keys that have no Keyboard-page usage: `0xCD` Play/Pause, `0xB5`
  Next track, `0xB6` Previous track, `0xB7` Stop, `0xE2` Mute, `0xE9` Volume up, `0xEA` Volume
  down, `0x6F` Brightness up, `0x70` Brightness down. Hosts ignore other usages. (Keyboard-page
  Mute / Volume up / Volume down, `0x7F`–`0x81`, sent as `Key` by any viewer, are the same keys.)

- **Text** (v1.24) is for viewers that know which character is meant but not which key, such as the on-screen
  keyboard of a phone. The host types exactly these characters, whatever its keyboard layout and whatever
  its Shift and Caps Lock are.
  - Only text: valid UTF-8 without control characters (U+0000–U+001F, U+007F–U+009F), without U+2028
    and U+2029, and without U+F700–U+F8FF (macOS uses these for arrow and function keys). Enter, Tab,
    Backspace, Esc, arrows and every shortcut stay `Key`. A host drops a message that breaks a rule, or is
    empty or too long, as a whole. A viewer sends longer text in several messages and doesn't tear a
    character made of several code points apart.
  - **It never becomes a shortcut.** While Ctrl, Alt or Cmd/Win is held, the host drops it. A viewer that wants
    Ctrl+C sends `Key`s.
  - It counts as key presses that are over at once: it follows the `Key`s sent before it, nothing stays held,
    and it needs the same permission. A view-only session and a screen that input doesn't reach (§3.7) get none.
    It never comes in a `StreamData` (§13), as keys don't.
  - Like keys, it is never logged, not even its length.
  - A host may take its time to type it, so that programs keep up: a PC types one UTF-16 unit after another, about 45 a
    second, and waits for a program that is busy. The rest of the session doesn't wait for it, and neither do pointer
    moves. Keys, clicks and more text come after it, in order. `ReleaseAll` ends it: what isn't typed yet never is, nor are keys that waited for it.
  - **Nothing is typed twice (v1.30).** A character that seems lost may only be late, so a host never types it again. A PC looks at
    Windows' own text fields after each character. If one wasn't seen there within 2 seconds, or the host gave up on the
    rest of a text because the program doesn't answer, it sends **`TextMissing` (`0x45`)**, without a body, at most once
    for each text, and only to a viewer that sent `Text`. It isn't sent for what `ReleaseAll` ended. Where a host can't
    tell, as in programs with text fields of their own, it says nothing. A viewer tells the person to compare the text with
    the original, once it has sent all of it, and ignores bytes after the type.
  - A host that can't type a character leaves it out; it never types another one. A Mac and a PC type every
    character. A Linux host types characters available in its active keyboard layout. GNOME, KDE and
    portal sessions advertise bit 4 when the host has a keyboard mapping for typed text.

**Typing the clipboard.** A viewer may offer to type its own clipboard's text, for fields that take no paste. It is
nothing new on the wire: `Text`, and `Key` presses of Return (`0x28`) and Tab (`0x2B`) between them. Because the text
may be long and nobody presses each key, a viewer keeps to this:

- One click by the person types the text that is on the clipboard then, once. Nothing the host sends starts it.
- At most 5000 characters, or nothing. Every kind of line break is one Return, other control characters are left
  out, and so are line breaks at the end.
- With a line break or a tab in it, the person is asked first and told what those keys can do.
- Pieces of at most 20 characters (more only so as not to tear one apart) with 50 ms between them, so that little is
  on its way when it is stopped. A host that is neither a Mac nor runs Linux (§3.8) gets
  22 ms for each UTF-16 unit, if that is more. Held keys are released first.
- It ends, and doesn't go on by itself, with any key, click or touch in the session, when the session's window loses
  the keyboard, when the connection ends, also if another one follows, and when `HostState` (§3.7) says anything but the
  desktop. The key or click that ended it does nothing else. If the connection is still there, the viewer sends
  `ReleaseAll`, which also stops what the host has of the text.
- It needs `InputCaps` bit 4 and control. In a managed session it also needs the clipboard allowed toward the
  host, and is recorded like a clipboard transfer. It doesn't need clipboard sync: the host's clipboard isn't touched.
- Text that a password manager marked may be typed, since the person asked for exactly this. It is never logged.

**Windows host and Mac viewer.** The rules above hold for every host, with these differences where
the host is a Windows PC or the viewer a Mac:

- **Scroll:** Windows has one wheel message for both sources, so both are injected as wheel motion
  in units of 1/120 notch, and the PC's own lines-per-notch setting applies.
- **MouseDelta** is injected as motion of a mouse on that PC: programs that read the motion itself get
  the counts, and the pointer moves by the PC's pointer speed and acceleration. A pointer that
  leaves the streamed display is put back at its edge. A Mac viewer sends motion without macOS's
  pointer acceleration wherever macOS reports it.
- **LockState:** a Windows host presses Caps Lock or Num Lock when its own state differs. When the
  session ends, for whatever reason, it puts each of them back to its state before the host's first
  change, unless somebody at the PC switched that key in the meantime; if a secure screen or an
  administrator's window has the input, it does so once that is gone. (Num Lock left on turns part
  of some laptops' letters into digits.) It ignores bit2; viewers send Scroll Lock as a `Key`. A Mac
  viewer has no Num Lock, so it reports bit1 as set (its keypad types digits) until the user presses
  Clear, which switches it. It sends `LockState` again when input reaches the host's screen again
  (§3.7).
- **ConsumerKey:** a Windows host presses and releases the media key on `down` = 1 and ignores
  `down` = 0. It has no brightness keys. Viewers keep volume and brightness keys to themselves, as
  their speakers and screen are the ones in use.

Reference encodings (`docs/input-vectors.json`, generated by `tools/mock_host.py --input-vectors`;
`glide-selftest`, `cargo test` and `mock_host.py --selftest` check them):

```
InputCaps {0x1f}                          44 1f000000
Scroll {precise, dx 0, dy 0.25}           17 01 00000000 0000803e
Scroll {discrete, dx -1, dy 0}            17 00 000080bf 00000000
MouseDelta {dx 5, dy -3}                  18 0500 fdff
KeyExtra LockState {caps}                 19 00 01
KeyExtra ConsumerKey {0xcd play, down}    19 01 cd00 01
KeyExtra Text {"ßé字👩‍💻"}                 19 02 1200 c39f c3a9 e5ad97 f09f91a9 e2808d f09f92bb
TextMissing                               45
```

## 3.7 Host screen state (v1.12)

A host can show a screen that its stream can't carry or that the viewer's input doesn't reach. On
Windows that is the **secure desktop**: administrator (UAC) prompts and the lock and sign-in
screens. Without this message the viewer sees a picture that has stopped, and no reason.

**Capability.** ClientHello `codec_caps` bit **21** = `HOST_STATE`. A host sends `0x46` only to
viewers that set it. An older host ignores the bit and never sends the message, and one that can't tell
what its screen shows stays silent too, so a viewer must not conclude anything from its absence.

`HostState` (`0x46`, H→C): `u8 screen`, `u8 access`.

| `screen` | what the host shows |
|----|----|
| 0 | the user's desktop (the normal state) |
| 1 | an administrator approval prompt |
| 2 | the lock or sign-in screen (on Windows also the Ctrl+Alt+Del screen) |
| 3 | another protected screen, or the host can't tell which |
| 4 | another session: the streamed user's session is still running, but isn't the one at the screen (after *Switch user*, which can also leave the sign-in screen there) |

| `access` bit | meaning |
|----|----|
| 0 | the stream shows this screen |
| 1 | the viewer's input reaches this screen |
| 2 | (v1.29) only with `screen` 0: the host said before what its screen shows, and can't tell any more |

Rules:
- Until it hears something else, a viewer goes on as with `{0, 3}`: the desktop, shown and controllable.
- **At the start (v1.29).** A host that can tell what its screen shows says so in every session, right after
  `ServerHello`, also when that is `{0, 3}`, and from then on whenever it changes. Before v1.29 it said only
  what differed from `{0, 3}`.
- A host can tell only if it has a definite answer: who is at the screen, and whether it is locked. No
  answer, or a desktop that isn't known to report its lock, is none. Where somebody at the computer has
  to allow the session first ([LINUX_HOST.md](LINUX_HOST.md#what-each-desktop-allows)), it says nothing until
  they have. A host that can't tell sends nothing, and starts to when it can.
- A host that has told and can't any more sends `{0, 7}`. That takes back what it said last: the viewer goes
  on as at the start, with everything usable. The next definite answer ends it.
- A viewer that must be certain that it sees the desktop, to keep a picture of it for example, needs a
  `screen` 0 without bit 2 as the last `HostState` of this connection.
- `screen` 0 always comes with `access` 3 or 7, and for what can be seen and used a viewer treats `screen` 0
  with any `access` as `{0, 3}`: a normal desktop never locks input out.
- `access` bit 1 without bit 0 is forbidden: nobody answers a prompt they can't see. A host never
  sends it, and a viewer treats it as `access` 0.
- `screen` 4 always comes with `access` 0, and a viewer treats any other `access` as 0. A paired
  computer is trusted by the streamed user, not by the other people who use the host, so a host
  never shows or controls another session.
- A view-only session (ENTERPRISE.md §6.3) changes nothing here: `access` describes the host's
  screen, not the session's permissions.
- This version reports no prompt on the normal desktop: not an administrator prompt with the secure
  desktop turned off in Windows, nor a window of a program running as administrator. The host drops
  input to those alone, and the rest of the desktop stays usable; with bit 1 clear the viewer would
  stop all of it.
- While `access` bit 0 is clear the host sends no new `VideoFrame`. When the desktop returns it sends
  `HostState {0, 3}` and a keyframe (with a `VideoConfig` before it if the configuration changed), in
  either order.
- A viewer without `access` bit 0 says what the host is showing instead of leaving the stopped
  picture on its own. Only a `HostState` ends that message: a `VideoFrame` sent earlier can arrive
  after it, above all over UDP (§9).
- Without bit 1 a viewer sends `ReleaseAll` once and then no input until the bit returns, so that
  nothing typed at a stopped picture arrives somewhere else later. From then on it sends new presses
  only: a key or button still held from before is neither pressed again (auto-repeat included) nor
  released on the host. The viewer's own shortcuts (disconnect, leaving full screen) keep working
  throughout.
- Everything else goes on in every state: clipboard, files, sound, `Ping` / `Pong`.
- The host doesn't rely on the viewer for that: it releases everything held itself as soon as it
  notices such a screen, keeps a release it couldn't deliver pending and retries it when the desktop
  returns.
- A viewer with a stored broker key follows §10.5 instead, once that is implemented.
- Viewers treat an unknown `screen` as 3, and ignore unknown `access` bits and any bytes after the two
  fields. The message carries no text: the viewer words it, and what a prompt is about stays on the
  host.

Reference encodings (`docs/display-vectors.json`):

```
HostState {administrator prompt, no access}   46 01 00
HostState {lock screen, seen and controlled}  46 02 03
HostState {desktop}                           46 00 03
HostState {it can't tell any more}            46 00 07
```

## 3.8 Host type (v1.14)

What kind of computer the viewer controls, so that it can name it ("Send to PC", "Mac display mode")
and offer what that system understands. The saved connection and the port only allow a guess.

| type | name | payload |
|----|----|----|
| `0x47` (host → viewer) | HostType | `u8 type`: `1` Mac, `2` Windows, `3` Linux |

Rules:
- The host sends `HostType` to every viewer, once, as the first message after `ServerHello`. It has no
  caps bit: older viewers ignore unknown host message types, as with `DisplayInfo` (§3.3).
  Where another section sends something "right after `ServerHello`", it comes after this one.
- Viewers treat `0` and every value they don't know as "a computer": they name it that way, and offer
  nothing that is specific to one system. They ignore any bytes after the field.
- A viewer that gets no `HostType` has an older host, and goes on with what it assumed before this
  message existed.
- The type is for wording and for choosing what to offer. What the host can do is still told by the
  capability messages (`InputCaps`, `DisplayInfo`, `DisplayList`, `FileCaps`, …), never by its type.
- It belongs to the connection: a new `ServerHello` starts without one. It is the host's own
  statement, so a viewer bases no permission and no trust decision on it.

Reference encodings (`docs/display-vectors.json`):

```
HostType {Mac}      47 01
HostType {Windows}  47 02
HostType {Linux}    47 03
```

## 3.9 Meeting point (v1.22)

Two paired computers can reach each other from anywhere through a meeting point, a small server that somebody
runs ([AWAY_PROTOCOL.md](AWAY_PROTOCOL.md)). They tell each other about it in a normal session.

| type | name | payload |
|----|----|----|
| `0x48` (both ways) | AwayServer | `u8 state`: `0` none, `1` set, `2` off. With state 1, `str link` follows: `https://HOST[:PORT]/#KEY`, at most 512 bytes |

Rules:
- A host that knows this message sends it once, right after `HostType`, also when it has no server. It has no caps
  bit: older viewers ignore it. Where the host's desktop asks somebody there first ([LINUX_HOST.md](LINUX_HOST.md#what-each-desktop-allows)),
  it is sent only once they have allowed the control, and an offer that comes before that is ignored. `2` means that a person turned this off there, or that the host listens only on some networks on purpose.
- A viewer sends one only after it got one with state 0, at most once in a session, and only with state 1. An older host would drop it, but viewers don't
  rely on that (§3.6). It offers only a link that a person set on the viewer, never one that it got from another computer. A view-only viewer offers
  nothing.
- **What a host does with an offer:** if it still has no server and nobody turned this off, it uses this one, and says so on its
  own screen until somebody there has seen it. The first offer in a session counts. It remembers the viewer's key with the link: when that viewer
  is removed, the host stops using the server at once and says so on its screen.
- **Only `https`.** A link in this message with `http` is ignored on both sides, also one to a loopback address (AWAY_PROTOCOL.md §1).
- **What a viewer does with the host's link:** it keeps it for this host only, next to the host's pinned key, and uses it for no other. State 0 and 2 remove it (with
  0, the link it offers takes its place).
- Neither side sends this in a managed session, on a managed device or when LAN mode is off. Both ignore one that arrives there.
- Neither side sends it on a connection for files only (§15.1). Such a connection can itself come through a meeting point.
- The link holds the server's access key: it is never logged. It gives nobody access to a computer.
- A state that isn't listed, a missing or longer link and one that doesn't parse are ignored. So are bytes after the fields.

Reference encodings: `handover` in `docs/away-vectors.json`.

## 3.10 Touch and pen (v1.18)

A touchscreen or pen in front of the user arrives on the host as touch and as a pen, with pressure and
tilt, not as a mouse. An iPad sends the same messages.

**Capability.** ClientHello `codec_caps` bit **28** = `POINTER_INPUT`, set together with bit 12
(§3.6). The host answers in `InputCaps` (§3.6), and only to viewers with bit 28:

| `InputCaps` bit | feature | message |
|----|----|----|
| 5 | touch | `0x1B` Touch |
| 6 | pen | `0x1C` Pen |

`0x1D` is reserved for this section. Hosts set only the bits they can inject as what they are: a Mac
has no touch input, so a Mac host sets bit 6 only. Where a bit is missing the **viewer** turns that device
into mouse messages, so it works with every host. Which gesture means what is the viewer's choice.

### `0x1B` Touch (C→H)

`u8 count` (1..=10), then `count` × 12 bytes: `u8 id`, `u8 phase`, `f32 x`, `f32 y`, `u16 pressure`.

| `phase` | meaning |
|----|----|
| 0 | down: a finger touches the screen |
| 1 | moved, or still there |
| 2 | up |
| 3 | cancelled: the contact ends without being a tap (a palm, the system took it over) |

- `x`, `y` as in `MouseMove` (§3): 0..=1 across the **streamed** display (§3.5), clamped to it by the host. `pressure` 0..=65535; 0 = the
  screen doesn't report any.
- `id` tells the fingers that are down apart. It is free again after `up` or `cancelled`. At most
  10 are down at once; the host drops a further `down` and everything about that finger.
- One message is one moment: it has each `id` once, and only the fingers that changed. What isn't in it
  stays where it was.
- `moved` for an id that isn't down is dropped: it was released on the host meanwhile. `down` for one that
  is down counts as `moved`.
- The numbers, the limit of 10 and the one pen count for the whole session. With several displays shown a
  contact stays with the display on which it began, up to its end.

### `0x1C` Pen (C→H)

`u8 flags`, `f32 x`, `f32 y`, `u16 pressure`, `i8 tilt_x`, `i8 tilt_y`, `u16 rotation` (16 bytes with the
type).

| `flags` bit | meaning |
|----|----|
| 0 | in range: the pen is over or on the screen |
| 1 | it touches the screen |
| 2 | first barrel button |
| 3 | second barrel button |
| 4 | the eraser end |

- Every message is the pen's whole state. There is one pen. Bit 1 without bit 0 counts as both; without
  either, the pen is gone and the rest of the message means nothing.
- `pressure` 0..=65535, only while it touches. A pen without pressure sends 65535.
- `tilt_x`, `tilt_y`: degrees from upright, −90..=90, positive to the right and towards the user.
  `rotation`: degrees clockwise around its own axis, 0..=359; 65535 = not reported. The host clamps
  what is outside.
- Turning the pen around (bit 4 changes) takes it out of range on the host first.

### Rules for both

- A message with a non-finite coordinate or one outside ±1000, a `count` of 0 or over 10, an unknown
  `phase`, the same `id` twice, or a length that doesn't fit is malformed: the host drops all of it and
  keeps the session open.
- **Held contacts need to be confirmed.** While a finger is down or a pen in range, the viewer sends its
  last state again (`moved` for fingers) when it has sent nothing about it for **500 ms**. The host ends
  a contact it has heard nothing about for **2 s**: fingers are cancelled, the pen is lifted. So
  nothing stays pressed when the viewer hangs or the network is gone.
- `ReleaseAll`, a change of the streamed display (§3.5), a screen that takes no input (§3.7) and the end of
  the session cancel every finger and
  take the pen away. (With several displays shown, a change of one ends only what is on that one, §13.) A viewer sends nothing more about a contact from before, until a new `down` or
  until the pen was lifted.
- While fingers or the pen are down, the viewer sends no mouse messages for them.
- Where input isn't allowed (view-only sessions, [ENTERPRISE.md](ENTERPRISE.md) §6.3) the viewer drops bit 28,
  and the host drops the messages.

Reference encodings (`docs/pad-vectors.json`, with §11's):

```
InputCaps {touch, pen}                          44 60000000
Touch {id 1 down 0.5, 0.25}                     1b 01 01 00 0000003f 0000803e 0000
Pen {touching, 0.5, 0.5, half, tilt 30, -10}    1c 03 0000003f 0000003f 0080 1e f6 ffff
```

## 3.11 Updating the host (v1.26)

A viewer can ask the host to install the newest Glide on itself ([design/UPDATES.md](design/UPDATES.md)).
The viewer sends no file, no address and no version: the host finds the newest release itself and checks
that it comes from the Glide project.

| type | name | payload |
|----|----|----|
| `0x49` (host → viewer) | HostApp | `u8 how`, `str version`: who updates the host's Glide, and its version (`1.2.3`, at most 64 bytes) |
| `0x49` (viewer → host) | UpdateHost | (none) |
| `0x4A` (host → viewer) | UpdateState | `u8 state`, `u8 percent`, `str version` (the version it is about; empty = not known yet) |

| `how` | who updates this Glide |
|----|----|
| 1 | Glide itself, also when a viewer asks |
| 2 | Homebrew |
| 3 | the Microsoft Store |
| 4 | an organization |
| 5 | the system's package manager |
| 6 | the user, by hand |
| 7 | Glide itself, but the host's user turned off updates from other computers |

| `state` | |
|----|----|
| 1 | looking for the newest version |
| 2 | downloading; `percent` 0–100 |
| 3 | restarting: the connection ends now, and the host is back in about a minute |
| 4 | nothing newer exists |
| 16 | couldn't check: no answer from GitHub, or one that is out of date or not signed by the project |
| 17 | the download failed or isn't the file that was released |
| 18 | Glide is in use there: the host controls another computer, transfers files or is pairing, or somebody there has just said no |
| 19 | not allowed |
| 20 | it can't be written there, for example because the disk is full |
| 21 | the last update of the host went back to the old version |

Rules:
- The host sends `HostApp` once, after `HostType` (and `AwayServer`, §3.9), in a direct session with control. There is
  no caps bit: older viewers ignore it, as with `HostType`. Where the host's desktop asks somebody there first
  ([LINUX_HOST.md](LINUX_HOST.md#what-each-desktop-allows)), it is sent only once they have allowed the control, and an
  `UpdateHost` that comes before that is ignored.
- None of these messages is sent in a managed session (Glide Cloud), where the organization decides, on a connection
  for files only (§15.1), or in an envelope (§13).
- A viewer sends `UpdateHost` only after a `HostApp` with `how` 1. The host checks for itself that it may be
  asked, and answers `UpdateState` 19 otherwise. In a managed or view-only session it ignores the message.
- One update at a time. More `UpdateHost` messages while one runs change nothing. After state 4 or a state
  of 16 or higher, the host answers further requests within 60 s with the same state, whoever asks. The exception is
  an 18 given at once, before anything was downloaded: the next request is looked at again.
- If somebody at the host cancels an update, the host answers every request with 18 for an hour, or until
  somebody there starts an update.
- The host may answer 21 instead of installing a version that didn't run well there in the last day.
- The host sends `UpdateState` when the state changes, and `percent` at most twice a second. After state 3 it
  ends the session. A viewer whose connection ends without a state 3 treats that as any lost connection.
- States 1–15 are steps, 16 and higher are ends without an update. Viewers show an unknown one in general
  words. They treat an unknown `how` as 6.
- State 21 is sent without a request, right after `HostApp`, in the first session after the host went back, if this
  viewer (its key) had asked for that update. It is the only one: a viewer that hasn't asked ignores every other
  state, and a second 21 in the same connection.
- The viewer goes by the version in the next `HostApp` for whether it worked, not by `UpdateState`.
- The version is the host's own statement: for wording and for offering an update, never for trust.

Reference encodings (`docs/update-vectors.json`, `messages`):

```
HostApp {itself, 1.2.3}               49 01 05 00 31 2e 32 2e 33
UpdateHost                            49
UpdateState {downloading, 40 %, 1.3.0}  4a 02 28 05 00 31 2e 33 2e 30
```

## 4. Test vectors

- `docs/noise-vectors.json`: the official Noise_XX_25519_ChaChaPoly_SHA256 vectors (cacophony,
  noise-c, snow; copied verbatim). Swift (`glide-selftest`), Rust (`cargo test`) and Python
  (`tools/glide_noise.py`) run all of them in both roles.
- `docs/test-vectors.json`: Glide v2 transcripts — a pairing session and a pinned session — from
  fixed static/ephemeral keys and nonces: preambles, msg1–3 and payloads, `h`, transport keys,
  commitment, SAS, every record and the exact bytes each side writes. Generated by
  `tools/gen_vectors.py` (Python reference); CI regenerates and compares it.
- `docs/test-vectors-rust.json`: the same schema with other inputs, generated by the Rust
  implementation (`GLIDE_REGEN_VECTORS=1 cargo test rust_transcript`).
- `docs/display-vectors.json`: §3.5 and §3.7 message encodings and identity-matching cases, generated by
  `tools/mock_host.py --display-vectors`; CI regenerates and compares it.
- `docs/stream-vectors.json` (§13): message encodings, messages that are refused, and cases of the
  crossing and the arranging rule, generated by `tools/glide_streams.py --vectors`; CI regenerates and
  compares it, and `glide-selftest` and `cargo test` check it.
- `docs/file-transfer-vectors.json` (§6) and `docs/input-vectors.json` (§3.6): message encodings
  (and, for files, name-sanitizer cases) generated by `tools/mock_host.py --file-vectors` /
  `--input-vectors`; CI regenerates and compares both and runs `mock_host.py --selftest`.
- `docs/sk-vectors.json` (§7): security-key message encodings with their decoded fields, and the
  policy cases (switch × session permissions → kinds), generated by `tools/mock_host.py
  --sk-vectors`; CI regenerates and compares it.
- `docs/usb-vectors.json` (§8): USB redirection message encodings, and the two USB/IP stream
  checks (the viewer's on the host's commands, the host's on the replies), generated by
  `tools/mock_host.py --usb-vectors`; CI regenerates and compares it. Only the Python reference
  checks it until phase U1 brings the Swift and Rust codecs.
- `docs/sound-vectors.json` (§3.2, §14): sound and microphone messages, generated by `tools/glide_sound.py
  --vectors`; CI regenerates and compares it.
- `docs/opus-vectors.json` (§3.2): Opus packets made by libopus 1.6.1 (`glide_sound.py --opus-vectors`, not in CI: it
  needs the library) and the tones they must decode to, in Rust and Swift.
- `docs/udp-vectors.json` (§9): UDP path messages, sealed datagrams, fragmentation, replay-window
  and NACK cases, generated by `tools/glide_udp.py --vectors`; CI regenerates and compares it,
  and `glide-selftest` and `cargo test` check it.
- `docs/pad-vectors.json` (§3.10, §11): touch, pen and game controller encodings, and messages that must be
  refused, generated by `tools/glide_pads.py --vectors`; CI regenerates and compares it.
- `docs/power-vectors.json` (§12): power, wake and privacy screen messages, wake packets and which card is
  woken from which network, generated by `tools/glide_power.py --vectors`; CI regenerates and compares it,
  and `glide-selftest` and `cargo test` check it.
- `docs/update-vectors.json` (§3.11 and design/UPDATES.md): the update messages, key files, and signed lists of
  releases with what an app decides about each, generated by `tools/glide_update.py --vectors`; CI
  regenerates and compares it. Only Python checks `paired`, the proposed second signature on update lists.
- `docs/clipboard-privacy-vectors.json` (§5 step 4): a ClientHello with the clipboard-privacy
  bits, `ClipboardCaps` with the privacy bit, a concealed text item and a clear; fixed bytes,
  checked by `glide-selftest` and `cargo test`.
- `docs/clipboard-vectors.json` (§5.1): the messages for formatted text, and what is left of HTML and RTF after
  cleaning, generated by `tools/glide_clipboard.py --vectors`; CI regenerates and compares it, and
  `glide-selftest` and `cargo test` check it.

Swift replays both v2 transcripts as host and as viewer byte for byte; Rust replays the Python one;
`tools/gen_vectors.py --check docs/test-vectors-rust.json` replays the Rust one in Python.

**Unreleased v3 fixtures (§1.5).** Keep the v2 and `GLS1` vectors unchanged. All inputs in
these additional fixtures, including private keys, are public test data.

- `docs/mlkem768-vectors.json` is a NIST ACVP ML-KEM-768 **key generation** case
  (`tgId` 2, `tcId` 26). The seed `d ‖ z` must produce the encapsulation key `ek`.
- `docs/xxhfs-vectors.json` specifies a separate Glide pairing transcript from the Python
  reference. Replay the captured KEM ciphertext with the fixture key. A fresh randomized
  encapsulation will differ. Compare the offer, selection, prologue, three Noise messages,
  final hash, both transport keys, commitment, SAS and records across Python, Rust and Swift.
  Fixed inputs and replay of the captured secret belong only in tests.

## 5. Clipboard sync (v1.1)

Message types `0x50–0x5F` are reserved for clipboard sync. Text and images sync in both
directions; only changes made while a session is authenticated are sent (connecting does not
push either side's current clipboard to the other).

### Negotiation

1. The client sets `codec_caps` bit 8 in `ClientHello` if it supports clipboard sync.
2. If (and only if) bit 8 is set and the host supports it, the host sends `ClipboardCaps` right
   after `ServerHello`: `u32 formats` (bit0 text, bit1 PNG image; the later bits are explained below), `u32 max_bytes` (the largest
   total item payload it accepts, normally 16 MiB).
3. The client sends `Clipboard` only after it received `ClipboardCaps`, and only formats listed
   there. The host never sends `0x50`/`0x51` to a client without bit 8 (v1.0 viewers parse
   `0x50` with the old reserved `str` layout and would drop the connection).

4. A viewer supporting concealed items and clears sets bit 16 alongside bit 8. A supporting
   host answers it with bit 2 of `ClipboardCaps.formats`, and never sets that bit for a viewer
   without bit 16. Neither peer sends format-3 items unless both bits were exchanged. A new
   sender skips marked (private) items when talking to an older peer, even when local secret
   sync is enabled, because the older receiver can't keep them out of clipboard history. Older
   senders supply no privacy information, and their items are applied as ordinary content.

### `0x50` Clipboard (both directions)

| size | field |
|----|----|
| 4 | `u32 seq` — sender's counter, starts at 1 per connection, +1 per Clipboard message |
| 1 | `u8 count` — number of items |
| … | `count` × item: `u8 format`, `u32 len`, `len` bytes |

Item formats (each at most once; a receiver uses the first and skips duplicates):

| format | content |
|----|----|
| `1` | text: UTF-8, **LF** line endings, no NUL terminator |
| `2` | image: a complete PNG file |
| `3` | privacy metadata (only once negotiated, see step 4 above), exactly one byte. `1` marks all content concealed. `2` is a clear: the receiver empties its clipboard only if the clipboard still holds what this session last wrote there (its OS change marker is unchanged); otherwise the clear is ignored. A clear must be the only item. A format-3 item with a length other than 1, a value other than 1 or 2, a second format-3 item, or a clear next to other items makes the whole message malformed: it is never applied. New values need a new capability bit. |
| `4` | HTML (only once negotiated, see §5.1): a fragment, UTF-8, LF line endings |
| `5` | RTF (only once negotiated, see §5.1): a whole document, ASCII |

A negotiated sender emits a clear when its system clipboard becomes empty (no formats at all).
A clipboard with only unsupported formats, private content that isn't sent, and a read failure
do not mean clear, except after a concealed item (below). macOS confirms an empty pasteboard on the next poll before sending a clear,
because another app's copy empties the pasteboard and then fills it at the same change count.
On Wayland the clipboard also becomes empty when the app that the content was copied in closes. A
Linux host therefore sends a clear only if the last item it sent was concealed and the viewer may
still hold it. Ordinary content stays on the viewer.
If the last item a negotiated sender sent was concealed and the receiver may still hold it, the sender
also sends a clear when anything that it doesn't send takes that item's place (sync or private content
turned off meanwhile, an unsupported format, too large, unreadable), and before it announces copied
files (§6.7) that do.
Privacy metadata is excluded from the content byte limit.
A concealed receiver publishes its privacy markers along with the content. macOS uses
`org.nspasteboard.ConcealedType`. Windows installs the monitor exclusion plus DWORD zero for
history and cloud upload while holding the clipboard lock, before adding text or image data.
Linux offers `x-kde-passwordManagerHint` with the value `secret`.
Content hashes distinguish concealed, ordinary, and clear snapshots. Reference encodings (a
ClientHello with bits 8, 15 and 16, `ClipboardCaps` with the privacy bit, a concealed text item
and a clear) are in `docs/clipboard-privacy-vectors.json`; Swift and Rust both test them.

All items of one message describe the same clipboard content (alternative representations); the
receiver replaces its whole clipboard with them. Unknown formats are skipped (forward compatible).
`count = 0` is valid and is ignored. Invalid UTF-8 in a text item is replaced (U+FFFD), not fatal.

Limits: the sum of item `len`s is at most **16 MiB** (`CLIPBOARD_MAX`, also bounded by the peer's
`max_bytes`). A sender never truncates: content over the limit is not sent and the sender logs a
line saying so (a partial paste is worse than none). A receiver ignores (and logs) a message over
its limit.

### `0x52` ClipboardSwitch (viewer → host, v1.16)

The user can turn clipboard sync off and on during a session. With this message the host stops
sending what the viewer would only throw away, and turning sync on takes no new connection.

`u8 on`: `1` on, `0` off. The host ignores any other value.

**Negotiation.** `codec_caps` bit **24** = `CLIPBOARD_SWITCH`: the viewer implements this section. It
sets the bit whether sync is on or off there, and bit 8 only if sync is on. To such a viewer the host
sends `ClipboardCaps` even without bit 8, and sets bit 3 of `formats`: "this session's sync starts as
your bit 8 says, and I follow `ClipboardSwitch`". Wherever this section, §6.7 and §6.8 ask for bit 8
in a negotiation, bit 24 does as well: the viewer sets bits 16, 20 and 22 by what it can do, also while
its sync is off, and the host answers them as if it were on. Otherwise sync turned on later would have
no privacy marks. If they weren't negotiated, no marked content is sent after a switch either (step 4
above). The host never sets bit 3 for a viewer without bit 24, and the viewer never sends `0x52`
without bit 3.

So a viewer whose sync is off gets nothing from the first moment, whatever the host's version. An
older host sees no bit 8 and has no clipboard sync in that session: turning it on takes a new
connection, and turning it off only makes the viewer ignore what still arrives, both as before.

**When it is sent.** Whenever the user's choice changes, and right after a `ClipboardCaps` with bit 3
if the choice changed since `ClientHello`. The switch belongs to one connection. After a reconnect the
new `ClientHello` carries the current choice.

**Off** holds from the moment the host reads the message:

1. The host sends no `Clipboard` and no `FileClip`. It discards those that wait to be sent; one that
   is already partly sent is completed.
2. It ends every fetch of §6.7 and §6.8 (`FileCancel`, reason 7), forgets the clips of both
   directions, and takes a promise of the viewer's files off its own clipboard if it is still there.
   Until sync is on again it answers a `FileClipList` with `status` 11 and refuses every fetch.
3. It ignores a `Clipboard` or a `FileClip` that arrives.

The viewer does the same on its side when the user turns sync off, before it sends the message.
It drops what was already on its way, as it always did, without applying it. Text and images that were
synced earlier stay on both clipboards, but not concealed ones: see "Secrets don't outlive the sync".

**On** sends nothing by itself, as with connecting: only what is copied from then on. Both sides keep
following their own clipboard's change marker while sync is off, so that what was copied meanwhile
isn't taken for a new copy, and forget the content hash (guard 2 below) when it goes on, so that
copying the same thing again is sent. The one exception: if the last item the host sent before Off was
concealed and something else has replaced it since, the host sends a clear. The viewer removed that item
at Off, unless it was still on its way.

Off and soon On again: what the host sent before it read Off can reach a viewer that is on again, which
then applies it. That is accepted, because the user wants sync at both moments. A list or a fetch for a
clip from before Off gets `status` 11 or a `FileCancel` with reason 11, and the user sees the usual
message that the files are no longer there.

**What it doesn't change.** Transfers the user starts (§6.4, and `FilePull`) go on: they are file
transfer, not clipboard sync. The message grants nothing. The host's own switch, a view-only viewer's
limits and a managed session's permissions apply as before; where they allow no clipboard, there is no
`ClipboardCaps` and so no switch. In a managed session without a clipboard permission the viewer
clears bit 24 along with bit 8. The audit records what was really sent, so nothing while sync is off.
A view-only viewer may send the message: it only concerns what that viewer gets.

Reference bytes: off `52 00`, on `52 01`; `ClipboardCaps{text, PNG, privacy, switch, 16 MiB}` =
`51 0f000000 00000001`.

### Secrets don't outlive the sync

A concealed item is removed from the receiver's clipboard by the sender's clear. After sync has gone off,
or the session has ended, no clear can arrive any more. So at that moment each side empties its own
clipboard if it still holds a concealed item that this session last wrote there (the check of a clear:
the OS change marker is unchanged). This holds however the session ends, a lost connection included, and
when Glide quits; only a crash can leave the item. Ordinary content stays. The rule needs no
negotiation: each side applies it to its own clipboard.

### Sender rules

- If the clipboard holds text, send the text item, and with it what §5.1 allows. To a peer that takes no
  formatted text, send the text item only (apps like Excel also put a rendered image of the cells there;
  it is not sent). Otherwise, if it holds an image, send it as PNG.
- If copied-file announcements were negotiated (§6.7) and the clipboard holds copied files, the
  host sends `FileClip` instead of a `Clipboard`. A Finder copy also carries the file names as
  text and the file's icon as an image; neither is sent. (A clipboard with a file reference, an
  image and no text is an image an app copied, such as a screenshot tool's: it is sent as an
  image.)
- Line endings on the wire are LF. Windows converts CRLF → LF when sending and LF → CRLF when
  applying. macOS sends text as-is apart from CRLF → LF.
- macOS skips auto-generated pasteboards and treats `org.nspasteboard.TransientType` and
  `org.nspasteboard.ConcealedType` as private
  (password managers; nspasteboard.org conventions).
- Windows by default skips content carrying a privacy marker (registered formats):
  `ExcludeClipboardContentFromMonitorProcessing`, `Clipboard Viewer Ignore`, or
  `CanIncludeInClipboardHistory` / `CanUploadToCloudClipboard` holding DWORD 0.
- Linux by default skips content offered with the type `x-kde-passwordManagerHint`, whatever its value.
- **A locked computer sends nothing of its own clipboard**, whichever end of the session it is. Locked is
  what it is for files (§6.7): also a screen saver that asks for a password, and another user at the
  screen. It looks when a change is noticed and again before the content is sent. What is copied while it
  is locked isn't sent after unlocking either, not even the last item; only what is copied from then on.
  That holds too if the computer was busy sending something else and notices the copy only after unlocking.
  A message that has begun is finished. Copied files aren't announced, and those announced before are
  withdrawn once something else is copied. One thing still goes: if the other side may hold a secret from
  here and this clipboard changes, a clear (format 3). It has no content, and leaving the secret there
  would be worse. Ordinary content that is cleared here stays there. What the other side sends is applied
  as always.
- A computer that doesn't get an answer from its system asks again for about 2 seconds, and then counts as
  locked for that copy. The next one is asked about anew. The log says why, once.
- Skipping logs a line without the content. Opt in to syncing such secrets, on the computer they are
  copied on: a host's host.json `"clipboard": {"syncConcealed": true}`; the Windows viewer's
  `--clipboard-sync-secrets` or `GLIDE_CLIPBOARD_SYNC_SECRETS=1`; the Mac viewer's viewer.json
  `"clipboardSecrets": true`.

### Receiver rules

- An image item is untrusted: before any decoder sees it, the receiver checks the PNG signature
  and that `IHDR` is the first chunk, and rejects it if width or height is 0 or
  width × height > 64 Mi pixels (decompression bombs). A rejected image is dropped; text in the
  same message is still applied.

### Echo suppression (normative)

A peer that applies a received `Clipboard` to its local clipboard MUST NOT send that change back.
Both implementations use the same guards (`ClipboardEchoGuard` in Swift, `EchoGuard` in Rust):

1. **Change marker** — after writing the clipboard, record the OS change marker (macOS
   `NSPasteboard.changeCount`, Windows `GetClipboardSequenceNumber()`; the Windows viewer also
   checks `GetClipboardOwner()` == its own window). A local change whose marker equals the recorded
   one is our own write and is not sent.
2. **Content hash** — remember a 64-bit FNV-1a hash of the last content sent *or* applied (the
   UTF-8 text if there is text, else the image bytes — the PNG as received/sent, or the raw
   image data read locally before conversion). Content whose hash equals it is not sent again,
   so a clipboard manager re-writing the same data cannot start a ping-pong. When reading an
   image, both sides prefer an existing PNG representation, so re-reading what was applied
   hashes identically.

3. **Apply check** — a receiver does not rewrite its clipboard with content whose hash equals
   the last content sent/applied while the clipboard's marker is still the one that content was
   read/written at (it is already there; rewriting would only drop richer formats such as
   RTF/HTML that the source app provided). Received content that brings such formats itself is applied.

The hash is that of the text, also for formatted text (§5.1). So that the same words with another look
count as new, each side also remembers what the last text looked like: plain, formatted (a hash of the
HTML and RTF as they were read), or received. The same text is sent again if it is formatted now and
looked different before, unless it was received: programs write received text back in formats of their own,
and that must not start a ping-pong. So received text whose look is changed there, with the same words, isn't sent
back.

`seq` is informational (logs, debugging); echo suppression does not depend on it.

### Reference bytes

`Clipboard{seq=1, text "hi\n"}` = `50 01000000 01 01 03000000 68690a`;
`ClipboardCaps{formats=3, max_bytes=16 MiB}` = `51 03000000 00000001`.
Both implementations and `tools/mock_host.py --selftest` check these.

### 5.1 Formatted text (v1.27)

Text can bring its look along: as HTML, as RTF, and with the picture that the program itself offers of it
(Excel's cells, for example). There is no setting for it. It is part of clipboard sync, and everything above
that stops a text stops its formatted versions too: the switch, a computer's own settings, permissions, the
lock, and the marks of password managers.

**Negotiation.** No bit in the hello messages.

1. A host that takes formatted text sets bits 4 (HTML) and 5 (RTF) in `ClipboardCaps.formats`. The viewer may then send items
   of these formats, and a PNG item next to a text.
2. A viewer that takes it answers such a `ClipboardCaps` at once with `0x53 ClipboardTakes {u32 formats}`, the
   same bits: text, PNG, HTML and RTF are `0x33`. The host looks only at bits 4 and 5, for which each viewer has its own
   answer; text and PNG always count as taken. Only after this message does the host send items 4 and 5, or a
   picture next to a text. A later `ClipboardTakes` replaces an earlier one.

A peer that knows none of this ignores the two bits and gets what it always got. Viewers for iPhone and iPad
never send `0x53` and get plain text.

**Sender**

- The plain text always goes along, first. Without text on the clipboard nothing formatted is sent.
- Text that a program marked as secret is sent plain only, where it is sent at all. Its HTML and RTF aren't even read.
- What is read goes through the cleaning below, and only the result is sent. If nothing formatted is left, only
  the text goes.
- The picture goes along only next to HTML or RTF, only if the program itself offers a PNG, and only
  if that PNG has at most 4 MiB. Nothing is converted for it.
- Each cleaned item has at most 4 MiB, all items together at most the peer's `max_bytes`. If it is too much, the picture is left out,
  then the RTF, then the HTML. A text that is too large by itself isn't sent, as before.
- Next to a text of more than 1 MiB nothing formatted is read.
- A program that doesn't hand over the formatted versions in time must not hold up the text. On Linux it has one
  second for all of them.

**Receiver**

- It cleans again what it gets, by the same rules, before anything reaches the clipboard. Cleaning something clean changes
  nothing.
- It drops items 4 and 5 if there is no text item, and if the message is marked concealed.
- It offers the text, HTML, RTF and PNG together, as one copy. Glide never displays HTML or RTF and loads nothing that is
  named in them.

**On each system**

| | HTML | RTF |
|---|---|---|
| Windows | `HTML Format`: the header with byte offsets is written new; when reading, offsets that make no sense are ignored and the whole is searched for the markers. Its `SourceURL` is never sent | `Rich Text Format` |
| macOS | `public.html` | `public.rtf` |
| Linux | `text/html` (UTF-8; UTF-16 is understood too) | `text/rtf`, `application/rtf` |

**Cleaning.** Nothing is passed through. The input is taken apart, and what is on a list is written anew. What
isn't on the list goes; its text stays, unless noted. The lists are in `tools/glide_clipboard.py`, the reference;
`docs/clipboard-vectors.json` has the cases.

*HTML* keeps elements for text, headings, lists, tables and links, with a fixed set of attributes and CSS
properties whose values name no address and call no function but a color. Simple rules of a `<style>` (`td`,
`.name`, `td.name`) are written into the elements, because spreadsheets need them. These go:

- pictures, sound, video, frames, forms and everything else that loads something; `url(…)` in styles;
- scripts, event attributes, `<style>`, `<title>`, SVG and MathML elements;
- links other than `http:`, `https:` and `mailto:`: so links to files and `javascript:`. The words of the link stay;
- comments, `class`, `id`, `data-…` and other attributes, and the address of the page it was copied from;
- what is outside `<!--StartFragment-->` and `<!--EndFragment-->`.

At most 256 elements are nested; deeper ones are left out.

*RTF* keeps fonts, colors, character and paragraph formatting, tables and links (`HYPERLINK` to the same three kinds of address).
These go, with what is in them: pictures, embedded objects, all other fields, information about the document
(author, title, template), styles, headers and footers, comments, bookmarks, binary data, and everything marked optional (`\*`)
apart from the instruction of such a link and `\nesttableprops`. More than 100 nested groups or 4096 fonts, or no `{\rtf` at
the start: the whole RTF is dropped.

**Reference** (`docs/clipboard-vectors.json`, generated by `tools/glide_clipboard.py --vectors`; Swift and Rust
check it): the messages, and the cleaning of HTML and RTF. `ClipboardTakes{0x33}` = `53 33000000`.


## 6. File transfer (v1.5)

Message types `0x70–0x7F` are reserved for file transfer: files and folders in both directions,
over the existing encrypted record layer, only inside an authenticated session.

### 6.1 Negotiation

1. The viewer sets `codec_caps` bit **11** (`FILES`) if it supports file transfer.
2. If (and only if) bit 11 is set and file transfer is enabled on the host, the host sends
   `FileCaps` right after `ServerHello` (after `ClipboardCaps`, if any). The host never sends
   `0x70–0x7F` to a viewer without bit 11.
3. The viewer sends file messages only after it received `FileCaps`, offers files only if `flags`
   bit 0 is set, and sends `FilePull` only if bit 1 is set. Copied files are what is on the host's
   clipboard: with clipboard sync turned off on the host, it leaves out bit 1 or answers `FilePull` with
   status 1 and says so in `detail`.

### 6.2 Messages

"S" is the side sending the files, "R" the side receiving them; either peer can be either.

| type | name | dir | payload |
|----|----|----|----|
| `0x70` | FileCaps | H→C | `u32 flags` (bit0 the host accepts files, bit1 the host can send files, bit2 it announces copied files, §6.7, bit3 it can paste the viewer's copied files, §6.8, bit4 it goes on with a transfer after a lost connection, §6.9, bit5 the viewer may look through its files, §15, bit6 it goes on with pastes of copied files, §6.9), `u64 max_total_bytes`, `u32 max_files` (the host's limits for what it accepts) |
| `0x71` | FileOffer | S→R | `u32 transfer_id`, `u64 total_bytes`, `u32 count`, then `count` × (`str path`, `u64 size`, `i64 mtime_ms`) |
| `0x72` | FileAnswer | R→S | `u32 transfer_id`, `u8 status` (0 = accept, else a decline reason, §6.5), `str detail` |
| `0x73` | FileChunk | S→R | `u32 transfer_id`, `u32 file_index`, `u64 offset`, then 1..262144 bytes of file data (the rest of the message) |
| `0x74` | FileEnd | S→R | `u32 transfer_id`, `u32 file_index`, 32 bytes SHA-256 of the file's content |
| `0x75` | FileAck | R→S | `u32 transfer_id`, `u64 bytes` — chunk bytes of this transfer received and written so far |
| `0x76` | FileCancel | either | `u32 transfer_id`, `u8 reason` (§6.5), `str detail` |
| `0x77` | FileDone | R→S | `u32 transfer_id`, `u32 files` — every file was verified and saved |
| `0x78` | FilePull | C→H | (none) — "send me the files on your pasteboard" (Finder copy; viewer Ctrl+Alt+Shift+V) |
| `0x79` | FilePullResult | H→C | `u8 status` (0 = an offer follows, else a reason, e.g. 11 nothing to send), `str detail` |
| `0x7A` | FileClip | either | `u32 clip_id`, `u32 items` — the sender's clipboard now holds `items` copied files and folders (0 = it no longer holds the announced ones), §6.7, §6.8 |
| `0x7B` | FileClipList | either | `u32 clip_id` — "which files are those?", §6.7, §6.8 |
| `0x7C` | FileClipListing | either | `u32 clip_id`, `u8 status` (0 = ok, else a reason, §6.5), `str detail`, `u64 total_bytes`, `u32 count`, then `count` × (`str path`, `u64 size`, `i64 mtime_ms`) as in `FileOffer`. `count` = 0 unless `status` = 0 |
| `0x7D` | FileClipFetch | either | `u32 fetch_id`, `u32 clip_id`, `u32 first_index`, and only in a paste that goes on `u64 offset` — "send the listed files from this one on", §6.7, §6.8, "and this one from byte `offset` on", §6.9 |
| `0x7E` | FileResume | C→H | `u32 transfer_id`, 32 bytes SHA-256 of the transfer's `FileOffer` message (type byte included), `u32 file_index`, `u64 offset` — "go on with this transfer", or with the pastes of a list of copied files, §6.9 |
| `0x7F` | FileResumeAt | H→C | `u32 transfer_id`, `u8 status` (0 = it goes on, else a reason, §6.5), `str detail`, `u32 file_index`, `u64 offset` — where it goes on, §6.9 |

- `0x7A`–`0x7D`: the side with the copied files sends `FileClip` and `FileClipListing`, the other side
  `FileClipList` and `FileClipFetch`. §6.7 is the host's files, §6.8 the viewer's.
- `path` is the file's path relative to the transfer, `/`-separated UTF-8 (a dropped folder
  `Photos` yields `Photos/a.jpg`, `Photos/2024/b.jpg`). Only regular files are listed: folders are
  implied by the paths (empty folders are not transferred). Invalid UTF-8 in any `str` of these
  messages is replaced (U+FFFD), never fatal.
- `mtime_ms`: modification time in ms since the Unix epoch (0 = unknown). The receiver applies it
  only if `1 ≤ mtime_ms ≤ 253402300799999` (year 9999); any other value is ignored, never an error.
- `total_bytes` must equal the sum of the sizes.
- **Transfer ids** are chosen by the sender: the viewer's are `1..=0x7FFFFFFF`, the host's have
  bit 31 set. In both ranges ids with bit 30 set are fetches (§6.7, §6.8). A `FileCancel` therefore always
  identifies the transfer unambiguously. An offer whose id is outside the sender's range is
  refused (status 9).

### 6.3 Received names (normative)

Every path in an offer is untrusted. Receivers process it exactly like this (both
implementations are checked against `docs/file-transfer-vectors.json`, generated by
`tools/mock_host.py --file-vectors`):

1. **Refuse the offer** (status 3) if a path is empty, longer than 4096 bytes, starts with `/`
   or `\`, starts with a drive (`X:`, ASCII letter + colon), has more than 32 components, or
   has an empty (`a//b`, trailing `/`), `.` or `..` component. Also refuse an offer in which a
   path is both a file and a folder (case-insensitively), e.g. `x` and `x/y`.
2. **Sanitize each component**, in this order:
   1. replace with `_`: control characters U+0000–U+001F and U+007F; `\ : * ? " < > |`
      (`:` also blocks NTFS alternate data streams); invisible format characters U+061C,
      U+200B–U+200F, U+202A–U+202E, U+2060–U+2064, U+2066–U+2069, U+FEFF (bidi overrides
      that disguise extensions, zero-width characters);
   2. strip trailing `.` and ` ` (Windows drops them silently); if nothing is left, use `_`;
   3. if the part before the first `.`, without trailing spaces, is a Windows device name
      (case-insensitive ASCII: `CON PRN AUX NUL CONIN$ CONOUT$ COM0–COM9 LPT0–LPT9` and
      `COM¹²³ LPT¹²³`), prefix `_` (`con.txt` → `_con.txt`);
   4. if longer than 200 UTF-8 bytes, cut it to 200 bytes at a character boundary, keeping the
      extension (from the last `.`, if not at position 0 and at most 32 bytes); strip trailing
      `.`/` ` again. (200 leaves room for the collision suffix under the 255 limits of
      APFS/NTFS.)
   5. if step 4 cut the name, apply step 3 again: a cut can expose a device name
      (`CON` + 197 spaces + `xyz` → `CON` → `_CON`). A component is therefore at most 201 bytes.
3. **Never overwrite.** Files are saved under the receiver's download folder
   (host: `~/Downloads/Glide`, viewer: `<Downloads>\Glide`; configurable). Each top-level folder
   of the offer becomes a *new* folder — `Photos (2)`, `Photos (3)`… if the name is taken — so a
   transfer never writes into an existing folder (and never through an existing symlink). A file
   whose name is taken gets ` (2)` before its extension (`a.txt` → `a (2).txt`; dotfiles and
   folders get it at the end). The final rename is atomic and fails instead of replacing
   (`renamex_np(RENAME_EXCL)` / `MoveFileExW` without `REPLACE_EXISTING`).

### 6.4 Transfer flow

1. S sends `FileOffer` and waits for `FileAnswer`. R accepts or declines (limits, disabled,
   busy, bad names …). A sender runs one outgoing transfer at a time (it queues further requests
   locally); a receiver may decline a second concurrent offer with status 4.
2. After an accept, S sends the files in offer order. For each file: `FileChunk`s with
   contiguous offsets starting at 0 (each 1..262144 bytes, summing to the file's size), then
   `FileEnd` with the SHA-256 — also for empty files (no chunks).
3. R writes each file to a temp file (`.glide-<id>-<index>-<random>.tmp`) in its own hidden
   staging folder, `.glide-staging` in the download folder (removed again when the transfer ends;
   leftovers of a crash are swept only from there, never from the download folder itself). The name
   ends in `.tmp` because OneDrive and iCloud Drive don't upload such files. On `FileEnd`
   it checks the size and SHA-256; only then it applies `mtime`, marks the file as downloaded
   (§6.6) and renames it into its final folder (§6.3). A chunk for the wrong file, a gap, an
   overlap, data beyond the declared size, or a mismatch at `FileEnd` → R sends `FileCancel`
   (reason 9 or 8) and deletes the temp file. Files already completed stay.
4. **Flow control.** R sends `FileAck` after writing each chunk (and after each `FileEnd`). S keeps
   at most **1 MiB** of chunk data unacknowledged (`FILE_WINDOW`; Glide's senders use 512 KiB).
   A receiver may cancel (reason 9) if more than 4 MiB of chunks pile up unprocessed.
   It may count 128 bytes for each message besides its data, if it allows 256 bytes more for each file of
   the offer: small and empty files are sent without waiting.
5. After the last file verifies, R sends `FileDone`. S reports success only on `FileDone`.
6. Either side may send `FileCancel` at any time (user cancel, read/write error, the source file
   changed while it was being read — reason 10). Both then drop the transfer; R deletes the
   partial file. Messages for an unknown or finished transfer id are ignored (not an error).
7. A disconnect ends all transfers; receivers delete partial files. Unless they go on once the viewer
   is connected again (§6.9).

**Priority (normative intent: files never delay video or input).** Chunks are low-priority traffic:

- The host sends a chunk only while the connection's queued bytes (video backlog) are below
  256 KiB; otherwise it waits (re-checking when a chunk leaves the queue and every few ms).
- The viewer's sender is shared by input, control and chunks: a chunk is only written when no
  input/control message is waiting, so an input event never waits behind more than one chunk
  (≤ 256 KiB). Together with the ack window this bounds the file data ahead of any input event
  or video frame to ~512 KiB.

### 6.5 Status / reason codes

| code | meaning |
|----|----|
| 0 | ok / accepted (FilePullResult: an offer follows) |
| 1 | declined (receiving turned off) |
| 2 | too large (total size or file count over the receiver's limit) |
| 3 | unsafe file name (§6.3) |
| 4 | busy (another transfer in progress) |
| 5 | disk full |
| 6 | I/O error |
| 7 | cancelled by the user |
| 8 | verification failed (size or SHA-256 mismatch) |
| 9 | protocol error (bad id, order, offsets, flow control) |
| 10 | a source file changed while it was being sent |
| 11 | nothing to send (FilePull with no files on the pasteboard; FileResume for a transfer that isn't kept) |
| 12 | not now: ask again in a few seconds (FileResumeAt, and §15 while the host is locked) |
| 13 | no access: the host's operating system refuses it (§15) |

### 6.6 Receiver safety

- Received files are **never opened or executed** automatically. Notifications only reveal them:
  Finder (`activateFileViewerSelecting`) on the Mac, Explorer `/select` on Windows.
- Files are marked as downloaded from the internet: macOS sets `com.apple.quarantine`
  (`0081;<hex time>;Glide;`) on every file and folder it creates, so Gatekeeper checks them on
  first open; Windows writes the Mark-of-the-Web stream `<file>:Zone.Identifier` with
  `[ZoneTransfer] ZoneId=3` (SmartScreen, Office Protected View). On file systems without
  streams (FAT/exFAT) the mark is skipped and logged. Linux has no such mark; received files are
  never made executable there.
- Windows saves file types that Explorer acts on just by listing, selecting or previewing them
  (`.url`, `.lnk`, `.pif`, `.scf`, `.library-ms`, `.searchConnector-ms`, `.search-ms`,
  `.settingcontent-ms`, `.website`, `.appref-ms`, `.theme`, `.themepack`, `.deskthemepack`, `.msstyles`,
  `desktop.ini`, and any `.{CLSID}` extension) with `.txt` appended, and folders with a
  `.{CLSID}` extension (shell junctions) with `_` appended, so a remote icon path can't leak
  credentials. This happens after sanitizing (step 2 above stays
  identical on both platforms).
- A transfer that stops before every file arrived (cancel, error, disconnect) deletes only the
  partial file. Each top-level folder whose files didn't all arrive ends up named
  `<name> (incomplete)` (with ` (2)`… if taken, never replacing), so what arrived stays but
  can't pass for the complete folder; finished folders keep their names. The Windows receiver
  creates each folder under the `(incomplete)` name and renames it once its last file arrived
  (if that rename fails, e.g. a scanner holds a file open, it stays marked incomplete); the Mac
  renames unfinished folders when the transfer stops.
- Senders refuse symlinks (and Windows junctions) and special files (FIFOs, devices, sockets)
  and never follow links inside folders; they skip `.DS_Store`. Both sides enforce size/count
  limits before sending/accepting (default 8 GiB, 10 000 files).

### 6.7 Pasting copied files (v1.11)

Copy files in Finder, paste them in Explorer. The host announces that its clipboard holds files,
without names or contents; the viewer puts a *promise* of files on its own clipboard and fetches
the names, then the contents, only when something there pastes.

**Negotiation.** The viewer sets `codec_caps` bit **20** next to bits 8 and 11 if it can paste
announced files. The host then sets `FileCaps.flags` bit **2** if both its clipboard sync and its
file transfer are on and the session allows both toward the viewer. Without bit 20 the host never
sets that bit and never sends `0x7A` or `0x7C`; without bit 2 the viewer never sends `0x7B` or
`0x7D`. A peer that knows neither bit works as before: the viewer asks with `FilePull`.

**Announcing.**

1. When the host's clipboard changes to copied files, the host sends `FileClip` with a new
   `clip_id` (a counter from 1, per connection). As with §5, connecting announces nothing, and
   content marked private or auto-generated is not announced (unless `syncConcealed` is on).
   Copying the same files again is a new announcement.
2. When the clipboard changes from announced files to anything else, the host sends `FileClip`
   with a new `clip_id` and `items` = 0, before the `Clipboard` message for the new content, if
   any. The viewer then takes the promise off its clipboard if it is still there.
3. A paste that already started goes on. The host remembers the files of at least the last 4
   announcements.

**Listing.** `FileClipList` asks for the files of a `clip_id`. The host walks them as for an offer
(§6.6: no links or special files, its own limits) and answers with one `FileClipListing`; asked
again, it answers with the same list. At most one answer per clip waits to be sent: requests that
arrive meanwhile get no answer of their own. If a copied item is gone, nothing is left to send, or
the clip is unknown, `status` says so. With `status` 0, `detail` may say what was left out. The
viewer treats the list like an offer: §6.3 steps 1 and 2 (a bad path refuses the whole list), its
own limits, and the renames of §6.6 (`.txt` on `.lnk`, `.url`, …). Names that become equal get the
` (2)` suffix, because the pasting program would otherwise see one file twice. The final names, the
folder and what happens to existing files are up to the program that pastes: Explorer asks the user
as for any copy.

**Fetching.** `FileClipFetch` starts a transfer without offer or answer. The viewer picks the
`fetch_id` from `0xC0000001..=0xFFFFFFFF`: bit 31 says the host sends the data, as for any transfer
id, and the host's own ids stay below `0xC0000000`. The host sends the listed files from
`first_index` to the end of the list, in order, as `FileChunk` and `FileEnd` (§6.4 step 2;
`file_index` = the index in the list) with the same window and the same priority below video and
input. Then:

- The viewer acknowledges with `FileAck` as in §6.4, but may hold acknowledgements back while the
  pasting program reads slowly. So the host **doesn't time out** a fetch: a paste may be paused.
- The viewer ends every fetch: with `FileDone` (`files` = how many files of it were used) when it
  needs no more, which may be before the last file, or with `FileCancel`.
- Up to **4** fetches may be open at once (two pastes, or a skipped file). They are independent of
  the transfers of §6.4, which stay one at a time per direction.
- The host refuses or stops a fetch with `FileCancel`: an unknown clip, one that wasn't listed, a
  bad index or id, too many fetches (reason 4), a read error, or a source file whose size or
  modification time is not the listed one, before or after reading it (reason 10, `detail` = its
  path).

**Locked host.** While the host is locked, or runs a screen saver that asks for a password, it answers
`FileClipList` with `status` 1 and `FileClipFetch` with `FileCancel` reason 1, whenever the files were
copied, and `FilePull` (§6.2) with status 1 too. `detail` says that it is locked. A file of a fetch that
is on its way may finish, but the next one isn't started: the host ends the fetch the same way. The clip
stays known, so after unlocking the same requests work again. A transfer that a `FilePull` started
before the lock ends like that too: the file on its way may finish, then the host sends `FileCancel`
reason 1. If the host is locked after `FilePullResult` 0 but before the offer, it sends no offer but
another `FilePullResult`, with `status` 1. Files that the person at the host sends (§6.4) aren't affected.

**Receiver rules.** The viewer must not let a file look complete before it is verified: it holds
back the last chunk until `FileEnd` arrived and the SHA-256 matches, and fails the read otherwise,
so the pasting program sees an error, not an end of file. When the connection ends, the
promise comes off the clipboard and every read in progress fails, unless pastes go on (§6.9): then
only the promise goes. Contents are requested only when the pasting program reads a file's data,
never when something lists the clipboard's formats or reads the names. The viewer asks clipboard history and clipboard managers to skip the promise, and marks
every file as coming from the internet, unless the drive can't store that. (On Windows the promise
lists `<file>:Zone.Identifier` with `[ZoneTransfer]\r\nZoneId=3\r\n` after each file: the shell applies
the `ZoneIdentifier` clipboard format to the first entry only. Linux has no such mark. There the promise is a
list of paths in a file system that fetches on read, and asking for that list is what asks for the names.) Folders without files are not
transferred, as in §6.4.

### 6.8 Pasting the viewer's files on the host (v1.15)

Files copied on the viewer's computer can be pasted on the host in the same way. §6.7 applies with
"host" and "viewer" swapped, except for the following.

**Negotiation.** The viewer sets `codec_caps` bit **22** next to bits 8 and 11 if it can announce its
copied files. The host then sets `FileCaps.flags` bit **3** if it can paste them, its clipboard sync and
its receiving of files are both on, and the session allows control as well as clipboard and files toward
the host. Without bit 22 the host never sets bit 3. Without bit 3 the viewer never sends `0x7A` or
`0x7C`, and the host never sends `0x7B` or `0x7D`. Bits 20 and 22 are independent: either direction can
exist without the other.

**Ids.** Each side counts its own `clip_id`s, and the direction of a message says whose clip it means.
The host picks the `fetch_id` from `0x40000001..=0x7FFFFFFF`: bit 31 is clear because the viewer sends
the data. A viewer that sets bit 22 keeps the ids of its own transfers below `0x40000000`. `FileAck`,
`FileDone` and `FileCancel` with a fetch id belong to that fetch.

**Limits.** The viewer lists files within its own limits and those in the host's `FileCaps`. The host
checks the list like an offer (§6.3) against its own limits.

**Echo.** A promise that one side put on its clipboard is its own write (§5, change marker): it is never
announced back.

**Sending.** Chunks have the priority of §6.4: an input event never waits behind more than one chunk.

**Permissions.** In a managed session both sides enforce the permissions named above, and both record the
files that were really sent, as in §6.7.

**Privacy of the viewer's files.** In §6.7 the side that asks already controls the computer whose files it
reads. Here the controlled computer asks, so the viewer gives away less by itself:

1. The viewer announces copied files only while its session window has the keyboard. Files copied while
   another window is in front are announced when the session window next gets the keyboard, and never if
   the clipboard has changed by then. Pasting needs that window anyway. The keyboard decides only about the
   announcement: the host can list an announced clip, and fetch from it, while another window is in front.
2. After the clipboard has changed, the viewer answers no first `FileClipList` for an older clip
   (`status` 11). Clips that were already listed stay readable, so a running paste can finish. That ends
   with Cancel (point 3), when clipboard sync goes off, with the session (if the connection was only lost, up to
   2 minutes later, §6.9), or when newer clips push the clip out (§6.7).
3. The viewer shows every fetch as it shows its own transfers (what, how much, Cancel) and records it.
   Cancel ends that fetch, and the viewer refuses further lists and fetches for every clip that was listed
   until then (reason 7), until something is copied again. Turning clipboard sync off on the viewer ends
   every fetch and takes back every clip.
4. The listing has only the names relative to what was copied, never the folder on the viewer's computer.
   The same holds for every `detail`.
5. The host asks for names or contents only when a program there really pastes (the receiver rules of
   §6.7): names when something reads the promised list of files, contents when it reads a file.
6. While the viewer's computer is locked, it answers `FileClipList` and every new `FileClipFetch` as a
   locked host does (§6.7). The clip stays known, so after unlocking the same requests work again. A fetch
   that runs when the computer locks goes on to its end, with all its files. That differs from a locked
   host on purpose: the paste began while the computer was open, normally by the person in front of it, and
   a computer that only watches locks by itself after a few minutes, so a large folder would never arrive.

A host that can't put a promise on its clipboard doesn't set bit 3. The viewer then sends copied files as
an ordinary transfer into the host's download folder when the user asks for it.

**Status:** the Windows and Linux hosts, and the Mac, Windows and Linux viewers, since 1.0.

### Reference bytes

All in `docs/file-transfer-vectors.json` (checked by `glide-selftest`, `cargo test` and
`mock_host.py --selftest`), for example:

```
FileCaps   {flags 3, 8 GiB, 10000}            70 03000000 0000000002000000 10270000
FileChunk  {id 1, file 0, offset 0, "hello"}  73 01000000 00000000 0000000000000000 68656c6c6f
FileAck    {id 1, 5 bytes}                    75 01000000 0500000000000000
FileCancel {id 0x80000001, 7, "user"}         76 01000080 07 0400 75736572
FilePull                                      78
FileClip   {clip 7, 2 items}                  7a 07000000 02000000
FileClipFetch {0xC0000001, clip 7, first 1}   7d 010000c0 07000000 01000000
FileClipFetch {0xC0000002, 7, 1, offset 256K} 7d 020000c0 07000000 01000000 0000040000000000
```

### 6.9 Going on after a lost connection

A transfer that a lost connection cut short goes on where it was, if the host set `FileCaps` bit 4 on
both connections. Only the viewer asks. Without the bit it never sends `0x7E`, and §6.4 step 7 applies.

1. **What is kept.** The receiver keeps the partial file and its position: the index of the next file to
   complete and the bytes of it that were written. The sender keeps the list of the offer, not the open
   file. Both keep it in memory only (quitting ends it), for at most **30 minutes**, and only for the same
   identity key of the other side; in a managed session also only for the same user.
2. **What ends it.** Cancelling, disconnecting on purpose (either side), a pairing or permission that is
   gone, and the 30 minutes. A pairing that is removed ends it at once, also while nobody is connected.
   For the host also a new `FileOffer` from that viewer: the viewer sends `FileResume` before any new
   offer. The receiver then deletes the partial file. A connection that a newer one of the same viewer
   replaces was lost, not ended on purpose. A side that can't tell whether the other one left on purpose
   takes it for lost.
3. **Asking.** Once it has the new connection's `FileCaps`, the viewer sends `FileResume` for each
   transfer it kept (at most one in each direction). For one it receives, `file_index` and `offset` are its
   position; for one it sends they are 0. An `offset` equal to the file's size is fine: only its `FileEnd`
   is missing then. `file_index` = the number of files means that everything arrived.
4. **The answer.** The host looks for a kept transfer of this viewer with that id and that hash:
   - Status 0: it goes on, with the same id, at the position in the answer. For a transfer that the host
     sends that is the viewer's own position. For one it receives it is the host's, and if everything had
     arrived (only `FileDone` was lost, which a receiver remembers as long as it would keep the file),
     `FileDone` follows.
   - Status 12: not now. Both keep everything, and the viewer asks again after a few seconds. A
     host that is locked answers this for files that were copied on it: going on is a new request, and
     a locked host sends none of them (§6.7). A host may also answer it while it still sends something
     else, while it is putting the last connection away, or until somebody there has allowed the connection.
   - Status 1: files aren't allowed in that direction any more, or clipboard sync is off on the host now and
     these were copied there. Going on is a new request, so the host goes by the settings and permissions
     of now.
   - Any other status (11 if it isn't kept, for example after a restart): the transfer is over on both sides.
   - A position that doesn't fit the offer, or that is beyond what was sent, ends the transfer: the host
     answers with status 9, the viewer sends `FileCancel` (reason 9).
5. **Going on.** The sender opens the file again and checks that its size and modification time are those
   of the offer (else reason 10). It reads the part that isn't sent again too, because `FileEnd` still carries
   the SHA-256 of the whole file; the receiver's own hash simply goes on. A file that changed meanwhile
   therefore never passes for a complete one. `FileAck` counts all bytes since the offer, and the send window
   starts at the position.
6. Ids stay unique for as long as something may be kept: a host doesn't start again with the same ids on
   each connection. A viewer that was started again may: a new `FileOffer` with the id of a finished
   transfer makes the host forget that one.
7. The clean-up of leftovers in the staging folder (§6.4 step 3) leaves files alone for longer than
   the 30 minutes.

#### Pastes of copied files (v1.28)

A program that is reading a pasted file when the connection is lost can go on once it is back, if the host set
`FileCaps` bit **6**. What goes on is not one fetch but the **list** (`FileClipListing`): after that the side that
pastes fetches again, from the byte that it needs. This works for the host's files (§6.7) and the viewer's
(§6.8), and only the viewer asks, for both. Without the bit the viewer never asks, no `FileClipFetch` has an
`offset`, and every paste ends with the connection, at once and with an error. The bit says that the host knows
all this; which pastes really go on, its answers say.

1. **What is kept.** Each side keeps the lists with `status` 0 that crossed the connection: the side with the
   files what it listed, the other one what it received. In memory only, for at most **2 minutes**, and only for
   the same identity key of the other side; in a managed session also only for the same user. At most the 4 that
   §6.7 remembers, for at most 4 other sides, and not more than 50,000 files in all lists for one of them. Clips
   that nobody has read, and fetches, aren't kept.
2. **What ends it.** Whatever would have ended these pastes without a loss, also when it happens while nobody is
   connected: Cancel on the viewer (§6.8, privacy 3), clipboard sync turned off, files or the clipboard no longer
   allowed in that direction, disconnecting on purpose (either side), a pairing that is removed. Also a new session
   of the same viewer in which these files can't be pasted. A list that waits is dropped when the time is over, not when
   somebody asks for it.
3. **Clip numbers go on.** A side that keeps lists counts its `clip_id`s on from the last one, so that no number
   means two things. A side that receives a `FileClip` with the number of a list that it kept drops that list.
4. **Asking.** Once it has the new connection's `FileCaps`, the viewer sends `FileResume` for each list that it
   kept. `transfer_id` is the clip's number with the upper bits of a fetch of it: `0xC0000000` + `clip_id` for the
   host's files, `0x40000000` + `clip_id` for the viewer's. (A `clip_id` above `0x3FFFFFFF` isn't kept.) The hash is
   the SHA-256 of the `FileClipListing` message (type byte included), as it was sent. `file_index` and `offset` are 0.
   Such a number is only the name of a list: a fetch may have the same id.
5. **The answer** is `FileResumeAt` with that id; its `file_index` and `offset` are 0.
   - Status 0: both sides have the list again as if the connection had never been away. Everything that §6.7 and
     §6.8 say about a listed clip holds, and every fetch is judged anew: a locked computer refuses it, and so does
     one that doesn't allow it any more.
   - Status 12: not now, for example until somebody there has allowed the connection. The viewer asks again after a
     few seconds, until the 2 minutes are over.
   - Any other status: the list is gone on both sides, and pastes that wait end with an error. A host answers 11 to
     everything that it doesn't have: an unknown number, another hash, a list whose time is over, one that isn't
     allowed any more, a direction that it can't go on with. So nobody learns which lists there are.
   A side doesn't use a kept list before the answer, and refuses a fetch from it like one of an unknown clip.
6. **Fetching the rest.** For such a list `FileClipFetch` may have a `u64 offset` after `first_index`; 0 is left
   out. The first file then starts at that byte (`FileChunk.offset` too), the others at 0. An `offset` equal to the
   file's listed size is fine: only `FileEnd` follows. A larger one is refused (reason 9). `FileAck` counts the chunk
   bytes of this fetch, so the first `offset` bytes don't count.
7. **Never a file made of two.** The sender opens the file again and compares it with what it knew when it made the
   list: the size, the modification time, and with an `offset` also which file it is (volume and file number). If
   anything differs, or an `offset` is asked for on a file system without such numbers, it refuses with reason 10. It reads the part that isn't sent again too, because
   `FileEnd` still carries the SHA-256 of the whole file, and the side that pastes goes on with its own hash. As
   always it holds the last chunk back until that matches (§6.7, receiver rules).
8. **Programs aren't left hanging.** A read waits for at most **60 seconds** without a connection, then it fails. It
   fails at once if the new connection's `FileCaps` lacks the bit, or the list isn't given back.

**Status:** pastes on a Mac, a Windows and a Linux computer go on, whichever of the three the files were copied on and
whichever computer controls the other. In 1.0.0 only pastes on a Mac do, of files copied on a Windows or Linux computer.

## 7. Security keys (v1.8)

Message types `0x90–0x9F` are reserved for security-key forwarding: the viewer lends the host the
security keys plugged into it, so a client on the host (`ssh`, a browser) can use them as if they
were local ([SECURITY_KEYS.md](SECURITY_KEYS.md) has the design and the security model). It is
additive and negotiated: the wire version stays 2, and a peer that didn't negotiate it never sees
a `0x90–0x9F` message. Everything travels over the existing record layer, only inside an
authenticated session.

**Status:** specified, with reference vectors checked by all three implementations. Both sides
implement kind 1 (ssh-agent), experimental: the Windows viewer sets caps bit 17 only with config
`"security_keys": true` (§7.8), and the Mac host sends `SkCaps` only to a viewer that sets bit 17,
and only while host.json `securityKeys.enabled` is on. Unless both switches are on, nothing past
the bit happens on the wire. Neither side offers it in a Glide Cloud session yet.

**Model.** Each connection a client makes on the host's side (an `ssh` process connecting to the
agent socket the host exposes, later a browser extension or a virtual device) becomes a
**channel**: an ordered, reliable byte stream in both directions, of one **kind**. The host opens
channels; the viewer connects each one to a local endpoint (the Windows OpenSSH agent, later
`webauthn.dll` or the key itself). The protocol carries the stream opaquely; the viewer reads it
to show and confirm what will be signed and to filter what reaches the key (SECURITY_KEYS.md
§7.2–7.3) before passing it on.

### 7.1 Kinds

`kinds` fields are bit masks: bit *n* stands for kind *n*.

| kind | bit | name | stream | status |
|----|----|----|----|----|
| `1` | `0x02` | ssh-agent | one SSH agent connection (OpenSSH's agent protocol, `PROTOCOL.agent` / the IETF ssh-agent draft): the bytes the client wrote toward the agent, and the agent's answers, exactly as written | defined |
| `2` | `0x04` | webauthn-proxy | reserved for the Chromium `webAuthenticationProxy` bridge (SECURITY_KEYS.md §2.3); its stream format comes with it | reserved |
| `3` | `0x08` | ctap | reserved for raw CTAP to a virtual CTAPHID device (SECURITY_KEYS.md §2.2); its stream format comes with it | reserved |

Kind `0` and kinds `4–31` are reserved: senders never set their bits, receivers ignore unknown
bits, and an `SkOpen` with a kind that isn't enabled is refused (§7.4). A new kind needs a change
to this section, not a new capability bit.

### 7.2 Negotiation

1. The viewer sets `ClientHello.codec_caps` bit **17** (`SECURITY_KEYS`) if it implements this
   section and at least one kind is usable: implemented, its own switch on (§7.8), and allowed by
   the session's permissions (§7.7).
2. If (and only if) bit 17 is set and the host offers at least one kind (implemented, its switch
   on, allowed by the permissions), the host sends `SkCaps` right after `ServerHello`, after the
   other capability messages it sends there (`ClipboardCaps`, `FileCaps`, `InputCaps`). A host
   never sends `0x90–0x9F` to a viewer without bit 17, and never starts a session with
   `SkCaps{0}`.
3. The host may send `SkCaps` again at any time when what it offers changes (a setting, a
   policy); the new mask replaces the old one, and `0` withdraws everything.
4. The viewer sends `SkEnable` with the kinds the user switched on for this session, and again
   every time that changes. Until its first `SkEnable` nothing is enabled: forwarding starts off in
   every session (SECURITY_KEYS.md §7.2, requirement 1). The viewer sends `SkEnable` only after it
   received `SkCaps`, and only with kinds from the latest `SkCaps`; the host ignores any other bit.
   When a new `SkCaps` drops a kind the user had switched on, the viewer forgets that choice and
   sends `SkEnable` again without it: if the host offers the kind again later, the user switches it
   on again. A kind never comes back on without the user.
5. The **enabled set** is the latest `SkCaps.kinds` ∩ the latest `SkEnable.kinds`. The host opens
   channels only of enabled kinds. When a kind leaves the enabled set (a new `SkEnable` or `SkCaps`
   without it), each side closes its open channels of that kind at once and sends `SkClose`
   (reason 1) for each. Both sides send it, because an `SkOpen` may cross the change: a viewer
   that switched a kind off and on again can accept an `SkOpen` the host then closes when the
   `SkEnable{0}` arrives, and only the host's `SkClose`, which follows its `SkOpen` on the same
   stream, closes it on the viewer. The other side's copy is a stale message (§7.4) and is
   ignored.

### 7.3 Messages

| type | name | dir | payload |
|----|----|----|----|
| `0x90` | SkCaps | H→C | `u32 kinds` — the kinds the host offers (§7.2) |
| `0x91` | SkEnable | C→H | `u32 kinds` — the kinds switched on for this session (§7.2) |
| `0x92` | SkOpen | H→C | `u32 channel`, `u8 kind`, `str label` — a new channel (§7.4) |
| `0x93` | SkData | either | `u32 channel`, then 1..16384 bytes of the stream (the rest of the message) |
| `0x94` | SkAck | either | `u32 channel`, `u64 bytes` — stream bytes of this channel the sender of the ack has consumed so far (§7.5) |
| `0x95` | SkClose | either | `u32 channel`, `u8 reason` (§7.6), `str detail` — the channel is gone, or refused |

- `label` is informational, for logs: what the host knows about the client (`ssh (pid 4242)`).
  The viewer never decides anything from it, and never shows it as fact; whatever it shows the
  user (a relying party, a destination host key) it reads from the stream itself.
- `label` and `detail` are at most **255** bytes: senders cut longer text at a character
  boundary. Receivers accept up to the 65535 bytes a `str` can hold and never reject a longer one
  (they cut it for display). Invalid UTF-8 is replaced (U+FFFD), never fatal.
- Receivers ignore bytes after the fields defined here (room for later additions); `SkData`'s
  payload is everything after `channel`.

### 7.4 Channels

- **Ids.** The host picks channel ids: nonzero, and each `SkOpen`'s id greater than every id it
  sent before in the session, whether that channel was accepted or refused. Ids are never reused,
  so a message still in flight for a closed channel (a refusal's `SkClose` included) can't be taken
  for a new one. The viewer keeps the highest id of any `SkOpen` it accepted or refused, and
  ignores (and logs) an `SkOpen` whose id is 0 or not greater than that; it sends nothing for it.
  That id is the only state a closed channel leaves behind.
- **Opening.** A channel is open on both sides from its `SkOpen`; there is no accept message. The
  host may send `SkData` right after `SkOpen`, within the window (§7.5): the viewer holds it while
  it connects its endpoint. The viewer refuses a channel with `SkClose` and the reason: kind not
  enabled (1), not allowed by policy or permissions (2), no endpoint (3, e.g. no agent running),
  declined by the user (4), too many channels (5). Refusing discards whatever data arrived for it.
- **Limits.** At most **8** channels are open at once in a session (`SK_MAX_CHANNELS`); the viewer
  refuses more (reason 5). A kind may set a lower limit of its own (a raw CTAP device handles one
  request at a time).
- **Data.** Concatenating the payloads of a channel's `SkData` messages, in order, gives its
  stream in that direction. Each `SkData` carries 1..**16384** bytes (`SK_DATA_MAX`). Message
  boundaries mean nothing: an agent message may span several `SkData`, several may share one.
- **Closing.** Either side ends a channel at any time with `SkClose`: when its client or endpoint
  closed the connection (reason 0), on an error, or to refuse it. The receiver stops sending on that
  channel at once and closes its local end; data it received before the `SkClose` may still be
  passed on first. Nothing is sent in reply. There is no half-close.
- **Stale messages.** `SkData`, `SkAck` and `SkClose` for a channel that isn't open (never
  opened, already closed, or of a kind that was just disabled) are ignored: they may have crossed a
  close.
- **Session end.** A disconnect closes every channel; nothing carries over to the next session.

### 7.5 Flow control

The same scheme as file transfer (§6.4), per channel and per direction:

- A sender counts the payload bytes it sent on a channel (`sent`) and the highest `SkAck.bytes` it
  received for it (`acked`). It sends `SkData` only while `sent − acked` stays at most
  **256 KiB** (`SK_WINDOW`), counting the message it is about to send.
- A receiver acknowledges what it consumed: bytes it passed to its local endpoint. Nothing is
  acknowledged, and no count is kept, for a channel that isn't open: its sender has stopped
  sending on it. `SkAck.bytes` is the running total for that channel, never decreasing. It sends an `SkAck` once it has nothing more of that channel waiting, or once
  64 KiB (`SK_WINDOW / 4`) were consumed since its last `SkAck` for the channel, whichever comes
  first, so a sender never waits on an ack that isn't coming.
- **Violations** close the channel (`SkClose`, reason 6) on the side that sees them: an `SkData`
  with no payload or more than 16384 bytes; received data more than `SK_WINDOW` ahead of the last
  `SkAck` it sent; an `SkAck` lower than an earlier one, or above what was sent.
- **Priority.** §7 messages are small and bounded (16 KiB each, 256 KiB per channel and
  direction, 8 channels): both sides queue them with control messages, ahead of file chunks and not
  behind the video backlog. Like a file chunk (§6.4), an `SkData` is written only when no input or
  control message is waiting, so an input event never waits behind more than one.
- **Bounded replies.** What a side sends in answer to the other is bounded, so a peer that floods
  and never reads can't make it buffer without limit (THREAT_MODEL.md). A side keeps at most one
  `SkAck` queued per channel: a newer one replaces it, since acks are cumulative. The viewer keeps
  at most `SK_MAX_CHANNELS` refusals (`SkClose` for an `SkOpen`) queued; an `SkOpen` that arrives
  while that many are still waiting to be written is ignored without a reply.

### 7.6 Close reasons

| code | meaning |
|----|----|
| 0 | closed: the client or endpoint closed the connection, or the user turned the channel off |
| 1 | kind not enabled (§7.2) |
| 2 | not allowed: session permissions (§7.7) or a local policy |
| 3 | no endpoint: the local agent or device isn't there, or refused the connection |
| 4 | declined by the user |
| 5 | too many channels (§7.4) |
| 6 | protocol error: window, payload size or ack (§7.5) |
| 7 | I/O error on the local endpoint |
| 8 | rate limited: too many requests or denials (SECURITY_KEYS.md §7.2, requirement 7) |

A receiver closes the channel whatever the reason; an unknown value is logged as a number, never fatal.

### 7.7 Receiver rules and managed sessions

- **Negotiated only.** A host ignores §7 messages from a viewer that didn't set bit 17, and before
  it sent `SkCaps`; a viewer ignores them before it received `SkCaps`. A message in the wrong
  direction (`SkCaps` or `SkOpen` from the viewer, `SkEnable` from the host) is ignored.
- **Malformed.** A §7 message too short for its fixed fields is dropped and the session stays up
  (as for input, §3). Violations inside an open channel close only that channel (§7.5).
- **Nothing is trusted from the host's side.** The protocol carries no "approved" flag: the
  viewer confirms and filters from the stream content (SECURITY_KEYS.md §7.2–7.3), and user
  presence stays a touch on the key.
- **Glide Cloud sessions** ([ENTERPRISE.md](ENTERPRISE.md) §6.3). The grant's permissions carry an
  optional `security_keys` object:

  ```json
  "security_keys": { "webauthn": false, "ctap": false, "agents": true, "smartcard": false }
  ```

  `agents` allows kind 1 (ssh-agent), `webauthn` kind 2, `ctap` kind 3; `smartcard` has no kind
  yet. A missing object, a missing key, any value other than `true`, or anything but an object
  allows nothing, without making the grant invalid; `control: false` (view only) forces all of it
  off. Both sides enforce it on what they send and what they accept, like `clipboard` and `files`:
  the viewer clears bit 17 unless a granted kind is also implemented and switched on (§7.2); the
  host offers only granted kinds; and at the transport both drop `SkCaps` with any kind not
  granted (`SkCaps{0}` passes), `SkOpen` of a kind not granted, `SkEnable` other than
  `SkEnable{0}` when nothing is granted, and `SkData` / `SkAck` unless some kind is granted.
  `SkClose` always passes: it only ends a channel. An `SkOpen` the transport drops gets no
  `SkClose` back: only a host that ignores the grant sends one, and its channel waits until the
  session ends.

### 7.8 Local switches

Each side has its own switch, **off by default**, that has to be on before it negotiates
anything:

- **Host:** host.json `"securityKeys": {"enabled": true}`: the host offers kinds at all.
- **Viewer:** config.json `"security_keys": true`: the viewer sets bit 17 at all. The per-session
  choice (`SkEnable`) is separate and starts off in every session.

The kinds a side may offer or enable before it applies what it implements: none with its switch
off; every defined kind in a LAN session; in a Glide Cloud session, the kinds `security_keys`
allows (§7.7). `tools/mock_host.py` (`sk_policy`), Rust `seckey::allowed_kinds` and Swift
`SecurityKeyPolicy.allowedKinds` implement it, checked against the `policy` cases of
`docs/sk-vectors.json`.

### Reference bytes

All in `docs/sk-vectors.json` (generated by `tools/mock_host.py --sk-vectors`; checked by
`glide-selftest`, `cargo test` and `mock_host.py --selftest`), with the decoded fields, for example:

```
SkCaps   {ssh-agent}                          90 02000000
SkEnable {ssh-agent}                          91 02000000
SkOpen   {channel 1, ssh-agent, "ssh"}        92 01000000 01 0300 737368
SkData   {channel 1, REQUEST_IDENTITIES}      93 01000000 000000010b
SkAck    {channel 1, 5 bytes}                 94 01000000 0500000000000000
SkClose  {channel 2, 3, "no agent"}           95 02000000 03 0800 6e6f206167656e74
```

## 8. USB redirection (v1.9)

Message types `0xA0–0xAF` are reserved for USB redirection: the viewer lends the host whole USB
devices plugged into it (first target: a YubiKey), and the host presents each one on a virtual USB
host controller, as if it were plugged in there ([USB_REDIRECTION.md](USB_REDIRECTION.md) has the
design and the security model). It is additive and negotiated like §7: the wire version stays 2,
and a peer that didn't negotiate it never sees a `0xA0–0xAF` message.

**Status:** specified; the Windows viewer implements it (U1, `windows/src/usb/`), the Mac host is
in progress (USB_REDIRECTION.md §8, phases U1–U3). The reference codec,
the two stream checks and the host's descriptor checks are in `tools/mock_host.py`, with vectors in
`docs/usb-vectors.json`.

**Model.** The viewer's side runs usbipd-win, a USB/IP server, on its own machine. For each device
its user picks, the viewer imports the device from usbipd over loopback (USB/IP `OP_REQ_IMPORT` to
`127.0.0.1:3240`), then relays the connection's **URB phase** over a **device channel**: the host is
the USB/IP client of that one device. The USB/IP operation phase (`OP_REQ_DEVLIST`,
`OP_REQ_IMPORT`) never crosses the session: the host can't list the PC's devices or name one, and
gets only what the viewer's user attached. Unlike §7, where the host opens channels and the viewer
confirms each request, here the viewer opens every channel and nothing inside it is confirmed: the
user's choice of the device is the consent (USB_REDIRECTION.md §4).

USB/IP is the Linux kernel's protocol
([usbip_protocol.rst](https://github.com/torvalds/linux/blob/master/Documentation/usb/usbip_protocol.rst)).
Its fields are big-endian; Glide's own fields around them stay little-endian.

### 8.1 Negotiation

1. The viewer sets `ClientHello.codec_caps` bit **18** (`USB`) if it implements this section, its
   switch is on (§8.7) and the session's permissions allow some category (§8.6).
2. If (and only if) bit 18 is set and the host can present devices (implemented, its switch on,
   allowed by the permissions, and its virtual controller works: on macOS that takes the
   `com.apple.developer.usb.host-controller-interface` entitlement), the host sends `UsbCaps` right
   after `ServerHello`, after the other capability messages it sends there (`SkCaps` included). A
   host never sends `0xA0–0xAF` to a viewer without bit 18, and never starts a session with a
   `UsbCaps` whose `speeds`, `max_devices` or `categories` is 0.
3. The host may send `UsbCaps` again at any time; the new one replaces the old, and the host itself
   detaches, right after it, the attached devices the new one no longer covers (the viewer doesn't
   detach on its own; it gets a `UsbDetach` for each):
   - `speeds` 0 or `max_devices` 0 withdraws the feature, whatever the other fields: every device is
     detached (reason 1), and the viewer attaches none until a later `UsbCaps` has both nonzero.
   - Otherwise a device whose speed left `speeds` is detached with reason 1, and one with an
     interface in a category left out of `categories` (§8.6) with reason 2.
   - If more than `max_devices` devices remain, the most recently attached go (reason 5).

   Reference: `usb_caps_effect` in `tools/mock_host.py`, the `caps` cases of `docs/usb-vectors.json`.
4. The viewer sends `UsbAttach` only after it received `UsbCaps`, only for a device whose speed bit
   is in `speeds`, and with at most `max_devices` attached at once. It may leave out a device whose
   interfaces it knows fall outside `categories`; the host checks anyway (§8.5).

### 8.2 Messages

| type | name | dir | payload |
|----|----|----|----|
| `0xA0` | UsbCaps | H→C | `u32 speeds` (bit *n*: the host can present a device of USB/IP speed *n*: 1 low, 2 full, 3 high, 5 super), `u8 max_devices` (at most 8; a viewer treats more as 8), `u32 categories` (the interface categories the host presents, §8.6: bit 0 `hid`, 1 `hid_input`, 2 `smart_card`, 3 `other`; other bits are sent 0 and ignored) |
| `0xA1` | UsbAttach | C→H | `u32 device`, `u32 devid`, `u8 speed`, `u16 vendor`, `u16 product`, `u16 bcd_device`, `u8 class`, `u8 subclass`, `u8 protocol`, `u8 configuration`, `u8 num_configurations`, `u8 num_interfaces`, `str name` — a new device channel (§8.3) |
| `0xA2` | UsbData | either | `u32 device`, then 1..16384 bytes of the device's URB-phase stream (the rest of the message) |
| `0xA3` | UsbAck | either | `u32 device`, `u64 bytes` — stream bytes of this device the sender of the ack has consumed so far (§8.4) |
| `0xA4` | UsbDetach | either | `u32 device`, `u8 reason` (§8.8), `str detail` — the device is gone, or refused |

- `UsbAttach`'s fields from `devid` to `num_interfaces` are the device fields of usbipd's
  `OP_REP_IMPORT`, converted to little-endian: `devid` = `busnum << 16 | devnum`, `speed` is
  USB/IP's (Linux `enum usb_device_speed`), and the rest are the device descriptor's and the active
  configuration's values. They are the viewer's claim, for the host's first check and its UI. The
  host uses exactly these: `vendor` and `product`, compared with the device descriptor the device
  returns (§8.5) and, on macOS, refused when a driver matches them whatever the class (§8.6);
  `speed`, refused if `UsbCaps.speeds` doesn't offer it; `class` 0x09 (a hub), refused at once; and
  `devid`, which every command carries (§8.4). `bcd_device`, `subclass`, `protocol`,
  `configuration`, `num_configurations` and `num_interfaces` are not compared with anything: the
  descriptors decide.
- `name` is informational (the product name the PC shows, "YubiKey OTP+FIDO+CCID"). `name` and
  `detail` follow §7.3's rules: senders cut them at 255 bytes on a character boundary, receivers
  accept up to 65535 and replace invalid UTF-8.
- Receivers ignore bytes after the fields defined here; `UsbData`'s payload is everything after
  `device`.

### 8.3 Devices

- **Ids.** The viewer picks device ids: nonzero, and each `UsbAttach`'s id greater than every id
  it sent before in the session. Ids are never reused. The host ignores (and logs) a `UsbAttach`
  whose id is 0 or not greater than the highest it has seen, and sends nothing for it.
- **Attaching.** The viewer sends `UsbAttach` once usbipd has answered its `OP_REQ_IMPORT` with
  status 0. The device is attached on both sides from then on; there is no accept message. The host
  starts the stream: its first `UsbData` carries the first commands of enumeration (a
  `GET_DESCRIPTOR` on endpoint 0). The host refuses a device with `UsbDetach` and the reason: not
  enabled (1), not allowed by its policy or the permissions, or ids a macOS driver matches
  whatever the class (2, §8.6), its controller unavailable (3), too many devices (5), a speed it
  doesn't offer or a hub (8).
- **Attach timeout.** Since an ignored `UsbAttach` gets no reply, the viewer detaches a device
  (reason 3) if nothing arrives for it, neither `UsbData` nor `UsbDetach`, within **10 s** of its
  `UsbAttach` (`USB_ATTACH_TIMEOUT`). The device goes back to Windows.
- **Checked while attached.** The host checks the descriptors the device returns, every time one
  is read, before its USB stack sees them (§8.5, "The host, on descriptors").
- **Limits.** At most **8** devices are attached at once in a session (`USB_MAX_DEVICES`), and
  never more than the host's `max_devices`.
- **Detaching.** Either side ends a device at any time with `UsbDetach`: the user detached it (0),
  the device was unplugged from the PC (4), the local end failed (7: usbipd closed the connection or
  its replies didn't parse, the virtual port failed), a stream check failed (2, 6, 8, 9). The
  receiver stops sending for that device at once. The host removes the device from its virtual
  controller (its USB stack sees an unplug, and every pending transfer fails); the viewer closes its
  usbipd connection, which gives the device back to Windows. Nothing is sent in reply.
- **Stale messages.** `UsbData`, `UsbAck` and `UsbDetach` for a device that isn't attached are
  ignored.
- **Session end.** A disconnect detaches every device; nothing carries over. Attaching again after
  a reconnect is the viewer's decision (USB_REDIRECTION.md §2.5), with a new id.

### 8.4 Streams and flow control

- **Host → viewer:** USB/IP commands, `USBIP_CMD_SUBMIT` (1) and `USBIP_CMD_UNLINK` (2), exactly
  as a USB/IP client writes them on the TCP connection after `OP_REP_IMPORT`: a 48-byte header,
  then a submit's OUT data. Every command's `devid` is `UsbAttach.devid`; `seqnum`s are the
  host's, per device.
- **Transfer type.** usbipd-win doesn't read the endpoint descriptor: it takes a submit on endpoint
  0 as a control transfer, one with `number_of_packets` > 0 as isochronous, one with `interval` 0 as
  bulk and any other as interrupt. So the host sends `interval` **0** for a bulk endpoint and the
  endpoint's `bInterval` (at least 1) for an interrupt endpoint.
- **Handled on the host.** USB/IP carries no port operations and usbipd-win has no port-reset path;
  on the PC the device keeps the address Windows gave it. The host's virtual controller therefore
  completes port reset, enable, suspend and resume locally and sends none of them. The device's
  address on the Mac is the one the controller gives in its answer to the kernel's DeviceCreate
  command; a `SET_ADDRESS` request, should one reach endpoint 0, is completed locally and never
  sent. `SET_CONFIGURATION`, `SET_INTERFACE` and `CLEAR_FEATURE(ENDPOINT_HALT)` go over the stream
  like any control request: usbipd-win acts on them itself.
- **Viewer → host:** the replies, `USBIP_RET_SUBMIT` (3) and `USBIP_RET_UNLINK` (4), exactly as
  usbipd writes them: a 48-byte header, then a submit's IN data.
- **Aborting.** When its USB stack aborts a transfer (for example, on a reset), the host
  completes it at once, as cancelled, and sends `USBIP_CMD_UNLINK` for it. The submit stays pending
  (a tombstone) until its `RET_SUBMIT` or the `RET_UNLINK` that ends it; the host checks that reply
  like any other and drops its data, so nothing is written to a buffer after the abort. Until then
  the host sends no submit on that endpoint number, in either direction: usbipd-win aborts the
  whole endpoint once it has an unlink for every pending submit on it, which could take a new one
  too. A transfer on the other direction of that number is unlinked as well but not completed at
  once: its own reply completes it (an OUT the device already took is never sent twice), and only
  one that comes back cancelled is submitted again. Its unlink holds the number the same way: no
  submit goes on it while any request there has an unlink unanswered. The paused endpoint submits
  nothing until its stack resumes it.
- **Idle reads.** The host leaves a bulk or interrupt IN read outstanding while the device
  is quiet. On an endpoint pause, if cancellations are approaching the limits in §8.5 rule 7,
  it may keep that one read pending. This sends no unlink in either direction. A reply during
  the pause is checked and discarded. Only the same transfer, still waiting for its reply,
  can resume that read. A reset, a replacement transfer, endpoint destruction or a device
  pause still aborts it. The host never writes to a paused or replaced buffer.
- **Flow control** is §7.5's, per device and direction, with `USB_DATA_MAX` = **16384**,
  `USB_WINDOW` = **256 KiB** and an ack once nothing more of that device waits or every 64 KiB.
  Consumed means: on the viewer, written to the usbipd connection; on the host, taken into the transfer buffers of its pending requests. Violations
  close the device with reason 6. A held-back command is not consumed, so the window, not a
  detach, is what stops a host that keeps too many requests pending.
- **Priority.** A device with at least one category, all of them `hid` or `smart_card` (a security key), is queued
  with control messages, as in §7.5: ahead of file chunks and not behind the video backlog, and
  written only when no input or control message is waiting. Any other device (`hid_input` or
  `other` among its interfaces) is queued with file chunks (§6), so a storage-like device can't
  crowd out input. One side keeps at most one `UsbAck` queued per device, and the host at most
  `USB_MAX_DEVICES` refusals.

### 8.5 Stream checks (normative)

Both sides parse the stream they receive; neither passes on bytes it hasn't checked. A failed check
detaches the device with the reason given. Reference: `UsbGate`, `usb_replies`,
`usb_check_device`, `usb_hid_interfaces`, `UsbDescriptorReads` and `usb_probe` in
`tools/mock_host.py`, with the `gate`, `replies`, `descriptors`, `reports`, `rereads` and `probes`
cases of `docs/usb-vectors.json`.

**The viewer, on the host's commands**, before any byte reaches usbipd. The viewer also reads the
replies it relays from usbipd, to know which requests are pending: a request is pending from its
command until its reply (a `RET_SUBMIT`, or a `RET_UNLINK` for an unlink and for the submit it
named). A reply from usbipd that doesn't parse by the host's rules below, or answers nothing
pending, detaches the device with reason **7**.

1. `command` is 1 or 2, and `devid` is `UsbAttach.devid`. Otherwise reason **9**.
2. The command's `seqnum` is not in use: not that of a pending submit or unlink, nor of one of the
   last **64** submits that completed (`USB_RECENT`). Otherwise **9**.
3. A submit's `direction` is 0 (OUT) or 1 (IN) and its `ep` is 0–15. Otherwise **9**. (An unlink's
   `direction` and `ep` aren't checked.)
4. A submit's `number_of_packets` is `0xFFFFFFFF` or 0: not isochronous (the spec says
   `0xFFFFFFFF`; Linux often sends 0). Anything else is an isochronous transfer, which v1 doesn't
   carry: reason **8**.
5. A submit's `transfer_buffer_length` is at most **1 MiB** (`USB_URB_MAX`). Otherwise **9**. An OUT
   submit is followed by exactly that many data bytes, an IN submit by none; an unlink is 48 bytes.
6. An unlink's `unlink_seqnum` names a pending submit, or one of the last 64 that completed, and no
   other pending unlink names it. Otherwise **9**. (A submit that just completed may still be
   unlinked: the host may have sent the unlink before the reply reached it, the race the kernel
   document describes. usbipd answers such an unlink with status 0.)
7. **Limits.** usbipd-win queues every submit it is given and allocates its whole buffer at once,
   so a submit goes to usbipd only while fewer than **64** requests are pending (`USB_MAX_PENDING`,
   submits and unlinks counted together) and the buffers of pending submits, its own included, come
   to at most **4 MiB** (`USB_MAX_PENDING_BYTES`, the sum of their `transfer_buffer_length`s). The
   limits apply when a submit is let through: unlinks (at most one per pending or recent submit,
   rule 6) can add up to 128 more pending requests.

   **A cancelled submit still counts.** An unlink reply ends a submit for the stream (host rule 3),
   but usbipd-win can't cancel one transfer: it keeps the submit's buffer until the transfer
   completes or the endpoint is aborted, and it aborts an endpoint only once it has had an unlink
   for every submit pending on it (`AttachedEndpoint.HandleUnlinkAsync`, v5.3.0). So a submit
   whose unlink reply ended it stays counted against both limits, as *cancelled*, until one of:
   - **The endpoint is aborted.** An unlink that names a pending submit, at a time when every
     submit counted on the same endpoint (the submit's `ep`, with 0x80 for IN), pending or
     cancelled, has had an unlink, aborts the endpoint if it wins (its reply is `-ECONNRESET`).
     Its reply releases every submit counted there at the time the unlink went through: the
     cancelled ones at once, the pending ones as their own replies arrive. Not on endpoint 0:
     usbipd keys its IN and OUT halves apart, and whether aborting one frees the control pipe's
     transfers isn't known, so cancelled control transfers wait for the next rule.
   - **A later transfer on the endpoint completes.** A `RET_SUBMIT` for a submit on the same
     endpoint that went through after the cancelled one releases it: an endpoint's transfers
     complete in order.

   Otherwise cancelled submits fill the limits, and the hold-back below (then reason 6) applies.
   Without this, a host could keep one submit pending and repeat "submit 1 MiB, unlink it", and
   usbipd, a SYSTEM service, would keep a MiB for every 96 bytes of the stream.

   **An abort is inferred, so what it releases stays unconfirmed.** usbipd can lose a race: its
   reader queues an unlink, and its writer may answer it `-ECONNRESET` before the reader looks the
   submit up, in which case that unlink never counts toward an abort and the endpoint isn't
   aborted. The `-ECONNRESET` looks the same either way. So every submit an inferred abort
   releases (cancelled or pending) is kept, per device, as *unconfirmed*: its endpoint, length and
   order. A `RET_SUBMIT` for a submit on that endpoint that went through after it removes it (the
   same proof as the second rule; nothing else does). An inferred abort releases nothing, and its
   submits stay counted as above, if afterwards the unconfirmed submits would come to more than
   **16 MiB** (`USB_UNCONFIRMED_BYTES`) or more than **1024** (`USB_UNCONFIRMED`). Unconfirmed
   submits don't count against the two limits. So what usbipd can hold for one device beyond what
   the gate counts is at most 16 MiB in 1024 buffers, however often it loses the race.

   **The host keeps within both limits itself**, counting its own requests as pending until it
   receives their replies and counting cancelled submits as above. Even an honest host can hit
   the limits by repeatedly unlinking and resubmitting an idle IN read. No later transfer
   completes to confirm the aborts. The viewer sees replies first, so it can infer an abort
   before the host does. At the unconfirmed cap the two sides can then count different sets
   of cancellations, and either side can run out of room first. If cancelled buffers alone
   block the next submit on the host and no reply can arrive, the host fails that transfer
   locally. No header would reach the viewer to start its timer.

   The viewer holds back the header of a submit that would go over either limit, unconsumed,
   until replies bring the device under both limits. The window stops the host meanwhile
   (§8.4). The stream is ordered, so whatever the host
   sent after the held header waits too, unlinks included (an unlink is never held back on its own
   account). A device whose gate has held a submit back for **10 s** (`USB_HOLD_TIMEOUT`) with no
   reply from usbipd meanwhile is detached with reason **6**: usbipd-win aborts a whole endpoint
   only once it has an unlink for every pending submit on it, so an unlink stuck behind the held
   header could otherwise leave the device hung for good.
8. Only an incomplete header, or one held by rule 7, is held back. A checked header goes to usbipd
   at once, and so does the OUT data after it as it arrives: a request larger than the window still
   flows.

Control requests on endpoint 0 (the 8 `setup` bytes) are not filtered: the user's choice of the
device grants raw access to it (USB_REDIRECTION.md §4.1).

**The host, on the viewer's replies**, before its USB stack sees them:

1. `command` is 3 or 4. Otherwise **9**.
2. A `RET_SUBMIT`'s `seqnum` is that of a submit still pending; its `number_of_packets` is
   `0xFFFFFFFF` or 0; its `actual_length` is at most the submit's `transfer_buffer_length`, and it
   is followed by `actual_length` data bytes if the submit was IN, none if OUT. Otherwise **9**.
3. A `RET_UNLINK`'s `seqnum` is that of an unlink still pending. Otherwise **9**. It ends the submit
   it named if that is still pending, whatever its status: `-ECONNRESET` (−104) means the unlink
   won, 0 usually that the submit had completed, but Linux's server can also answer 0 for a submit
   it then never answers, and Linux's client ends the request on any unlink reply. Either way, a
   `RET_SUBMIT` for a submit that an unlink reply ended is **9**.
4. The header's other fields (`devid`, `direction`, `ep`, `start_frame`, `error_count`) are ignored.

**The host, on descriptors.** Before it presents a device, the host reads its device descriptor,
every configuration descriptor in full (indexes 0 to `bNumConfigurations` − 1) and the report
descriptor of each HID interface of every configuration and alternate setting, whichever
configuration `UsbAttach` names (the host's stack may select any), and presents the device only if
they pass. While the device is
attached, it checks the same way every later reply to a `GET_DESCRIPTOR` for the device (type 1),
a configuration (2), an other-speed configuration (7) or a HID report descriptor (0x22), whoever
asked for it (its own USB stack after a port reset, a short read followed by the full one, another
configuration), before that stack sees it. A failed check detaches the device with the reason
given, without completing the transfer.

1. **Device descriptor.** `bLength` 18, `bDescriptorType` 1, and vendor and product as in
   `UsbAttach`. Otherwise **2**. A hub (`bDeviceClass` 0x09) is **8**. A device with no
   configuration (`bNumConfigurations` 0) or more than **8** (`USB_MAX_CONFIGS`) is **2**.
   `bDeviceClass` 0 (defined by the interfaces) and 0xEF (miscellaneous: interface associations)
   defer to the interfaces; any other device class must itself map to a category the host presents,
   as an interface class would (§8.6): otherwise **2**, or **8** for a class v1 never carries.
2. **Configurations.** A configuration or other-speed configuration read in full (as many bytes as
   its `wTotalLength`) is well formed: a 9-byte or longer header of type 2 or 7, every descriptor in
   it with `bLength` ≥ 2 and ending within `wTotalLength`, every interface descriptor at least 9
   bytes. Its `wTotalLength` is at most **4096** (`USB_CONFIG_MAX`), and it holds at least one and
   at most **32** interface descriptors (`USB_MAX_INTERFACES`, alternate settings counted).
   Otherwise **2**.
3. **Interfaces.** Every interface descriptor, every alternate setting of every configuration
   included, falls in a category (§8.6) the host presents (its `UsbCaps.categories`). Otherwise
   **2**; a class v1 never carries is **8**, and so is an interface with an isochronous endpoint
   (an endpoint descriptor after it whose `bmAttributes` transfer type is 1), in any category.
4. **HID report descriptors** parse (no truncated item, no reserved item type, no `Pop` without a
   `Push`; otherwise **2**), and decide whether the interface is `hid` or `hid_input` (§8.6). A
   report descriptor is read by interface number, so two HID interfaces with the same number (in
   two configurations or alternate settings) whose HID descriptors declare different report
   descriptor lengths are **2**. A report read for an interface number that is HID in no
   configuration is **2**, and so is a read of fewer bytes than the declared length (and than it
   asked for) before a full read of that report descriptor was kept. A report descriptor over
   **4096** bytes (`USB_REPORT_MAX`), declared or read, is **2**. Each report descriptor is
   classified once, when its full read is kept.
5. **Same answer every time.** Each read of a descriptor (the device's; configuration *n*;
   other-speed configuration *n*; the report descriptor of interface *n*) agrees with every earlier
   read of it on their common length, and once a read of its full length is kept, none is longer.
   Otherwise **2**. A changed descriptor is a different device, which the user didn't attach.

String and BOS descriptors, class-specific requests and the data the device returns are not
checked.

### 8.6 Receiver rules and managed sessions

- **Negotiated only.** A host ignores §8 messages from a viewer that didn't set bit 18, and before
  it sent `UsbCaps`; a viewer ignores them before it received `UsbCaps`. A message in the wrong
  direction (`UsbCaps` from the viewer, `UsbAttach` from the host) is ignored.
- **Malformed.** A §8 message too short for its fixed fields is dropped and the session stays up.
  Violations inside a device's stream detach only that device.
- **Nothing is trusted from the other side.** The host decides what it presents from the
  descriptors the device returns (§8.5), never from `UsbAttach` alone; the viewer checks every
  command (§8.5). The host can never ask for a device: only the viewer attaches. The viewer can
  fabricate any device, so the host never allows one for its vendor and product ids: it decides by
  what the descriptors say the device is.
- **Ids that reach a driver (macOS).** Ids still matter for refusing. A kext or dext personality
  that matches `idVendor` (and optionally `idProduct`) on a USB device or interface, with no
  `bDeviceClass` or `bInterfaceClass`, binds to any device with those ids, whatever its class: a
  viewer could pick ids to reach it with a device that passes §8.5. One that names only classes a
  device passing §8.5 can have (0, 0xEF, HID, CCID) reaches it the same way: a vendor's own HID or
  CCID driver; so does one on the HID layer above it (`IOHIDInterface`, `IOHIDDevice`) that names a
  `VendorID`. So the Mac reads the installed drivers' personalities (a value it can't read counts
  as matching) and refuses a `UsbAttach` whose `vendor` and `product` one of those matches, and any
  with Apple's vendor id 0x05AC (reason **2**; the detail names no driver). For as long as a device
  is presented it looks at what bound to it every 2 s and detaches it (reason **2**) if a driver
  outside HID, CCID and the USB host family did (an entry from a bundle that isn't Apple's counts,
  whatever its class: a dext's entry has Apple's class), or if no look in 15 s finds it settled:
  its configuration's interfaces all there, IOKit done matching, something bound to one.
- **Categories.** Each interface falls in one category:
  - `hid`: a HID interface (`0x03`) that isn't a boot keyboard or mouse (subclass 1, protocol 1 or
    2) and whose report descriptor uses only the FIDO page (0xF1D0) and vendor-defined pages
    (0xFF00–0xFFFF), an allowlist: every Usage Page item names one of them (a value above 0xFFFF
    doesn't); a 4-byte usage's own page is one (page 0 there also counts the page in effect); and a
    short Usage, Usage Minimum or Usage Maximum counts with the page in effect where it is declared
    and with the page in effect at the next Main item (parsers differ), so one before any Usage
    Page (page 0) is not `hid`. FIDO security keys are `hid`. Until its report descriptor is read,
    a HID interface that isn't a boot keyboard or mouse counts as `hid`; the read decides (§8.5).
  - `hid_input`: any other HID interface: a boot keyboard or mouse, or a report descriptor that
    uses any other page (keyboards, pointers, buttons, consumer and system controls, game
    controllers, digitizers, LEDs and every page HID may define later). A real HID keyboard or
    pointer on the Mac is a way around macOS's protections against synthetic input
    (USB_REDIRECTION.md §4.1).
  - `smart_card`: `0x0B` (CCID).
  - `other`: any other class.

  Audio (`0x01`), video (`0x0E`), audio/video (`0x10`) and hub (`0x09`) interfaces are never
  carried in v1: a device with one, in any configuration or alternate setting, is refused (reason
  8), whatever the policy. A device is allowed when every one of its interfaces is in an allowed
  category.
- **Glide Cloud sessions** ([ENTERPRISE.md](ENTERPRISE.md) §6.3). The grant's permissions carry an
  optional `usb` object:

  ```json
  "usb": { "hid": false, "hid_input": false, "smart_card": false, "other": false, "devices": ["1050:*"] }
  ```

  `hid`, `hid_input`, `smart_card` and `other` allow those categories. `devices`, if present, is a
  list of `"VVVV:PPPP"` (hex vendor and product ids; `PPPP` may be `*`) and the device must also
  match one entry. A missing object, a missing key, any value other than `true`, a malformed
  `devices` (not a list of such strings), or anything but an object allows nothing, without making
  the grant invalid; `control: false` (view only) forces all of it off. Both sides enforce it on
  what they send and accept: the viewer clears bit 18 unless some category is allowed, and
  attaches only allowed devices; the host leaves the categories it doesn't allow out of `UsbCaps`
  and checks again on every descriptor read (§8.5); at the transport both drop `UsbCaps` with
  nonzero `speeds`, `UsbAttach`, `UsbData` and `UsbAck` when nothing is allowed. `UsbDetach` always
  passes. (`devices` only narrows what an honest viewer attaches: a viewer can claim any ids.)

### 8.7 Local switches

Each side has its own switch, **off by default**:

- **Host:** host.json `"usb": {"enabled": true}`, and `"allow"`, the categories it presents
  (default `["hid", "smart_card"]`). `hid_input` (keyboards and pointers) is a separate switch in
  Settings, off by default, and `other` is added only by the Mac's user.
- **Viewer:** config.json `"usb_redirection": true`. Attaching a device is a separate choice, per
  device and session (USB_REDIRECTION.md §2).
- **Managed configuration** can only make either stricter: `DisableUSBRedirection` (macOS
  preference domain, Windows `HKLM`/`HKCU\SOFTWARE\Policies\Glide`), and on Windows
  `USBAllowedDevices` (REG_MULTI_SZ, the grant's `devices` syntax).

### 8.8 Detach reasons

| code | meaning |
|----|----|
| 0 | detached: the user detached it, or the device's local end closed normally |
| 1 | not enabled: the feature is off or was withdrawn, or the device's speed was (§8.1) |
| 2 | not allowed: the permissions, a local policy, a category no longer offered (§8.1), or a descriptor check (§8.5) |
| 3 | unavailable: no virtual controller (host), usbipd isn't there, or no answer to `UsbAttach` within 10 s (viewer) |
| 4 | unplugged from the PC |
| 5 | too many devices (§8.1, §8.3) |
| 6 | protocol error: window, payload size or ack (§8.4), or a submit held back for 10 s (§8.5 rule 7) |
| 7 | I/O error on the local end (the usbipd connection or a reply from usbipd that doesn't parse, the virtual port) |
| 8 | unsupported: an isochronous transfer, a speed, a class or a hub v1 doesn't carry |
| 9 | invalid USB/IP stream (§8.5) |

A receiver detaches the device whatever the reason; an unknown value is logged as a number, never
fatal.

### Reference bytes

All in `docs/usb-vectors.json` (generated by `tools/mock_host.py --usb-vectors`; checked by
`mock_host.py --selftest`, and by `glide-selftest` and `cargo test` from phase U1), for example:

```
UsbCaps   {low, full, high; 8 devices;         a0 0e000000 08 05000000
           hid, smart_card}
UsbAttach {device 1, devid 0x0001000f, full,   a1 01000000 0f000100 02 5010 0704 2605 00 00 00 01 01 03
           1050:0407, "YubiKey OTP+FIDO+CCID"}    1500 597562694b6579204f54502b4649444f2b43434944
UsbAck    {device 1, 160 bytes}                a3 01000000 a000000000000000
UsbDetach {device 2, unplugged, "unplugged"}   a4 02000000 04 0900 756e706c7567676564
```

The `UsbData` vectors carry the USB/IP example of the kernel document itself (an interrupt IN and
an interrupt OUT on endpoint 1, the OUT holding a CTAPHID `INIT` for a FIDO key, and both replies),
so the codec is checked against bytes Glide didn't write.

## 9. UDP video transport (v1.10)

Message types `0xB0–0xBF` are reserved for the UDP video path. TCP has one weakness for video:
**head-of-line blocking**. One lost segment holds back every byte behind it until it is
retransmitted, so a single drop stalls the whole stream, input echoes and cursor included. This
section moves the **video frames** to an encrypted UDP path with its own fragmentation, selective
retransmission (NACK), pacing and rate control. Everything else (video configs, input, cursor,
audio, clipboard, files, security keys, USB, timing) stays on the TCP session, which remains the
control channel and the fallback. It is additive and negotiated like §7: the wire version stays 2,
and a peer that didn't negotiate it never sees a `0xB0–0xBF` message.

**Status:** implemented by the Mac host and the Windows viewer since Glide 0.9, and by the Windows
host and the Mac viewer since 1.0. The reference codec is `tools/glide_udp.py`, with vectors in
`docs/udp-vectors.json`.

### 9.1 Negotiation and path setup (TCP)

A **path** is one `UdpOffer` with its `conn_id` and keys. A session has at most one path at a
time; a retry (§9.7) is a new path with a new offer. With several displays at once (§13) that holds for
each stream: this section describes one of them, and its messages are about that stream.

1. The viewer sets `ClientHello.codec_caps` bit **19** (`UDP_VIDEO`) if it implements this
   section and its switch is on (§9.9).
2. The host offers a path with `UdpOffer` only if the viewer set bit 19, its own switch is on, it
   has a bound UDP socket, and the session is **direct**: not relayed by Glide Cloud
   (ENTERPRISE.md) and not reached over a loopback peer address. For Away, judge the tunnel's
   direct path instead of its local bridge ([Away §4.5](AWAY_PROTOCOL.md#45-udp-video-on-the-direct-path)).
   The first offer follows `ServerHello` and the other caps messages.
3. The viewer answers every `UdpOffer` with a `UdpAnswer`. Status 0 accepts: the viewer has bound
   a UDP socket of the same address family as the TCP connection, on any port, and reports that
   port. Status 1 declines; the video stays on TCP. A viewer that accepts a new offer while it
   still has a path drops the old path first (its keys, `conn_id` and socket state).
4. Both sides then **probe** (§9.5). The viewer probes the TCP peer's address at the offered port.
   The host probes the TCP peer's address at the answered port. Probing in both directions at the
   same time opens stateful firewalls and NATs on either side: one direction blocked for new flows
   is enough to get through, as long as replies are allowed.
5. The path is **up** for the host once it holds a `ProbeAck` for one of its own probes (host →
   viewer works) from a viewer whose datagrams it has authenticated (viewer → host works; a
   `ProbeAck` is one). The host then moves the video frames with `VideoPath` (§9.6). If the path
   isn't up within **3 s** of `UdpAnswer`, the host stops probing, drops the path and the session
   stays on TCP (it logs why); it may retry (§9.7). The viewer considers the path up when it gets
   `VideoPath(1)`.

| dir | type | name | payload |
|----|----|----|----|
| H→C | `0xB0` | UdpOffer | `u8 version` (= 1), `u16 port`, `u32 conn_id`, `u16 max_datagram`, `[32] key_h2c`, `[32] key_c2h` |
| C→H | `0xB1` | UdpAnswer | `u8 status` (0 accept, 1 decline), `u16 port` (the viewer's local UDP port; 0 when declining) |
| H→C | `0xB2` | VideoPath | `u8 path` (0 TCP, 1 UDP), `u16 epoch`, `u32 first_seq` (= 0) |
| C→H | `0xB3` | UdpClose | `u16 epoch` (the current epoch, 0 if none), `u8 reason` (1 nothing received for 3 s, 2 no resync point for 2 s, 3 protocol error) |

- `conn_id` is a random nonzero `u32`, unique among the host's live paths, that names the path on
  the host's UDP socket. A host serves every session from one socket and drops a datagram whose
  `conn_id` it doesn't know before any crypto.
- `key_h2c` and `key_c2h` are fresh 32-byte keys from the CSPRNG, one per direction and per path.
  The host sends them in an encrypted `UdpOffer` record. The selected handshake (§1) protects
  that delivery. Neither key is derived from Noise. The datagrams themselves use §9.2 even
  with the proposed v3 handshake or on an Away direct path.
- `max_datagram` is the largest UDP payload either side sends on the path, in bytes. Version 1
  hosts send **1200**: that fits the IPv6 minimum MTU (1280), and so Tailscale and other tunnels,
  with no path MTU discovery.
- The viewer **declines** (status 1, port 0) an offer with `version` ≠ 1, a zero `conn_id` or
  `port`, a `max_datagram` outside 576–1452, or an all-zero key, and stays on TCP.
- The host's UDP port defaults to its TCP listening port (7420 on the Mac), so one firewall rule
  covers both protocols. When that port can't be bound it uses an ephemeral port and offers that.
  The host sends from the local address of the session's TCP connection, which is the address the
  viewer sends to (a viewer may only accept datagrams from that address and port).

### 9.2 Datagrams

Every datagram on the path, in either direction, is:

| off | size | field |
|----|----|----|
| 0 | 1 | `u8 marker` = `0xC1` (version 1) |
| 1 | 4 | `u32 conn_id` |
| 5 | 8 | `u64 seq`: this direction's packet number |
| 13 | n+16 | ChaCha20-Poly1305 ciphertext of the payload, then the tag |

- Key: `key_h2c` for host → viewer, `key_c2h` for viewer → host. Nonce: `00 00 00 00` ‖ `u64 seq`
  little-endian. AAD: the 13 header bytes.
- Each direction numbers its datagrams from **0**, one per datagram sent, retransmissions included.
  `seq` and the replay window belong to the path: they live exactly as long as its keys, across
  every epoch, and are never reset. A sender that would wrap drops the path (§9.7).
- Receivers keep a **replay window**: the 4096 numbers up to the highest authenticated `seq`. A
  datagram below the window or already seen in it is dropped. The window updates only after the
  tag verifies.
- A datagram that's malformed, has an unknown marker or `conn_id`, fails to decrypt or is a replay
  is **dropped silently**. This is unlike TCP records, where any failure is fatal: anyone can send
  a UDP datagram. Implementations count drops for the log.
- The decrypted payload is `u8 type` ‖ body:

| type | name | dir | body |
|----|----|----|----|
| `0x01` | VideoFragment | H→C | §9.3 |
| `0x02` | Probe | both | `u64 probe_id`, `u64 sent_us` (sender's monotonic clock) |
| `0x03` | ProbeAck | both | `u64 probe_id`, `u64 sent_us` (both copied from the Probe) |
| `0x04` | Feedback | C→H | §9.4 |

  A receiver drops a payload of an unknown type or the wrong direction, or one with trailing bytes.
- **Addresses.** The viewer sends everything, `ProbeAck`s included, to the host's TCP address at
  the offered port. The host starts with the TCP peer's address at the answered port. An
  authenticated datagram from any other source makes that address a **candidate**. The host
  sends only `Probe`s there until a matching `ProbeAck` comes from the candidate for a probe
  sent since it became the candidate. Only then does the host move the destination.
- **Candidate probes.** The host probes immediately, then every 20 ms for a total of 50 fast
  probes, then every 250 ms. Changing candidates invalidates the old challenges but preserves
  the count and the time of the last probe. Validation or 3 s without a datagram from any
  candidate ends this schedule. The next address change gets an immediate probe again.
  These probes have a separate budget from path setup (§9.5).

### 9.3 The video frame stream

While the path carries video, the host sends `VideoFrame` (`0x40`) messages only on UDP, each with
the same plaintext as the TCP record would carry (`u8 type` ‖ payload). `VideoConfig` and
`SharpLayerConfig` always stay on TCP (§9.6). The frames of an **epoch** form one ordered stream,
numbered by `msg_seq`: contiguous from 0, one per frame. The viewer hands them to the same code
that handles `VideoFrame` from TCP, **in `msg_seq` order**. It must not infer loss from
`VideoFrame.frame_id`.

Each frame is cut into fragments, one per datagram:

| size | field |
|----|----|
| 1 | `u8 type` = `0x01` |
| 1 | `u8 flags`: bit0 reserved (0), bit1 **resync point** (a base-layer keyframe), bit2 retransmission, bit3 **independent** (a sharp-layer frame, §3.1: no later frame depends on it) |
| 2 | `u16 epoch` (from `VideoPath`) |
| 4 | `u32 msg_seq` |
| 4 | `u32 msg_len`: the whole message's length in bytes, 1 to 32 MiB |
| 2 | `u16 frag_index` |
| 2 | `u16 frag_count` |
| 4 | `u32 sent_us`: the host's monotonic clock in µs at this send, low 32 bits |
| … | fragment bytes |

- `frag_size = max_datagram − 13 − 16 − 20` (1151 at 1200). Fragment `i` holds message bytes
  `[i·frag_size, min((i+1)·frag_size, msg_len))`. `frag_count = ceil(msg_len / frag_size)`.
- The viewer drops a fragment with bit0 set, or whose fields disagree with each other or with an
  earlier fragment of the same `msg_seq`: wrong count for the length, wrong byte count for its
  index, or a different `msg_len`, `flags & 0b1010` or `frag_count`. A message's first accepted
  fragment fixes those fields. Bit2 may differ between copies.
- Fragments of an epoch other than the current one are dropped, and so are fragments below the
  viewer's `next_seq` (they still count in `rx_packets`). Fragments of a later epoch the viewer
  hasn't seen `VideoPath` for yet may arrive first, because UDP can beat the TCP record: the viewer
  buffers them (at most 4 MiB, at most 1 s) and replays them when that `VideoPath` arrives, as if they arrived
  then: without `Feedback` the host sends no more than a window (§9.8), so no clock runs before.
- A viewer buffers at most **64 MiB** (counted by `msg_len`) of incomplete or undelivered messages
  and at most 512 messages ahead of `next_seq`. Past either limit it abandons (below) the oldest.
- **Abandoning.** Each undelivered message has a **deadline clock**. It starts at the earliest of:
  the message's last fragment arriving; any fragment of a later message arriving (for a message
  the viewer has seen nothing of, this is the only start); or, once it has a fragment, the moment
  no fragment of any message has arrived for `max(srtt, 5 ms)`. A clock started only by that
  silence is withdrawn when a fragment of the message with bit2 clear arrives with an index above
  every index received for it before: its first pass is still under way, and a later silence starts
  the clock again. Retransmissions (bit2 set) never withdraw it. The message is abandoned when it's
  still incomplete `clamp(4 · srtt + 20 ms, 40 ms, most)` after its clock started, with
  `most = clamp(1.5 · srtt + 40 ms, 250 ms, 800 ms)`: far away, a repair takes a round trip and more.
  Abandoning is final. A viewer judges this when its timers run: datagrams it read before then count as in time,
  since it has no arrival timestamps (so a fragment read just past a deadline may still complete
  its message). So a large keyframe sent at the pace rate is never abandoned for being large, nor for one
  gap in arrivals while it is still coming. `srtt` is the viewer's smoothed RTT from its probes,
  40 ms until it has one (for every rule in this section).
- An abandoned message is skipped. If it was **independent** (bit3), delivery simply continues.
  Otherwise, the viewer delivers nothing more of the epoch until a resync point (bit1) is complete,
  and asks for one through `Feedback.resync_after` (§9.4). A viewer that has waited
  `2 s + min(5 · srtt, 2 s)` for a resync point sends `UdpClose(epoch, 2)` (§9.7).
- **Skipping ahead to a complete keyframe.** If an older message is still incomplete while a later
  base resync point (bit1 set, bit3 clear, valid base-layer keyframe) is already complete, the viewer
  skips past the earlier messages at once instead of waiting for their deadlines and delivers from the
  newest complete base resync point onward (advancing `next_seq` and clearing `resync_after`).
- **Host retransmission buffer.** The host keeps each message's fragments until `Feedback`
  acknowledges it (`next_seq` past it), and at most 1 s after its last fragment was first sent (so a
  large message paced out slowly still gets its full second of repair) or 32 MiB in all, the oldest
  first. A NACK for a
  message or fragment the host no longer holds, or hasn't sent yet, is ignored. When the host drops
  an unacknowledged message that isn't independent, its next frame is a resync point, unless it has
  already sent one after that message (so a viewer that stops acknowledging doesn't get a run of
  keyframes).

### 9.4 Feedback and retransmission

The viewer reports what it has with `Feedback`:

| size | field |
|----|----|
| 1 | `u8 type` = `0x04` |
| 2 | `u16 epoch` |
| 4 | `u32 next_seq`: every message below this was delivered or abandoned |
| 8 | `u64 highest_rx`: highest authenticated `seq` received from the host on this path |
| 4 | `u32 rx_packets`: authenticated host datagrams received on this path (replays excluded), wrapping |
| 4 | `u32 rx_bytes`: their total UDP payload bytes, wrapping |
| 4 | `u32 queue_delay_us`: one-way queueing delay estimate (below), saturating |
| 4 | `u32 resync_after`: `msg_seq` of the last abandoned message the viewer still needs a resync point after; `0xFFFFFFFF` = none |
| 1 | `u8 n` (≤ 64), then `n` × NACK range: `u32 msg_seq`, `u16 first_frag`, `u16 count` (≥ 1) |

- **When.** At once when a NACK becomes due or `resync_after` changes, but at most one `Feedback`
  every 2 ms; otherwise every 10 ms while fragments arrive, and every 250 ms when idle, which also
  serves as the viewer's keepalive.
- **Counters are cumulative** over the path, so a lost `Feedback` costs nothing. The host derives
  loss over an interval from the change in `rx_packets` against the number of datagrams it sent
  with `seq ≤ highest_rx`.
- The host processes a `Feedback` only if its datagram `seq` is above the last processed
  `Feedback`'s and its `epoch` is the current one (any epoch's `Feedback` still counts as
  authenticated traffic for §9.7). It clamps NACK ranges to the message's `frag_count`.
- **Queueing delay.** For each fragment the viewer computes `d = (recv_us − sent_us) mod 2³²` with
  its own monotonic clock (low 32 bits), compared with serial arithmetic (as signed 32-bit
  differences). It keeps the minimum `d` over the last 2 s and reports the smallest `d` seen since
  its previous `Feedback` minus that minimum (0 when it saw no fragment). The clocks' offset
  cancels out; only growth, which is queueing, remains.
- **NACKs.** A fragment is **missing** once a later fragment of the same message, or any fragment
  of a later message, has arrived, and 2 ms have passed since then (fragments go out in order, so
  this tolerates small reordering). When no fragment of any message has arrived for
  `max(srtt, 5 ms)`, every hole of every incomplete message is missing (tail loss). If a fragment
  of such a message with bit2 clear then arrives above every index received for it before, the
  holes above that fragment stop being missing: they are still to come in its first pass, and are
  not NACKed again unless another rule here makes them missing. A message at or
  after `next_seq` that the viewer has seen no fragment of, once a later message has arrived and
  2 ms have passed, is missing whole: NACKed as `(msg_seq, 0, 65535)`, and the host resends every
  fragment of it. The viewer NACKs missing fragments, oldest first, and NACKs them again
  `max(1.25 · srtt, 5 ms)` after the last NACK until they arrive or the message is abandoned.
  Ranges cover only fragments still missing; past 64 ranges, the oldest go first.
- **Retransmission.** The host resends each NACKed fragment it still holds and has sent, at most
  once per `max(srtt, 2 ms)` for the same fragment. It sends it as a new datagram with a new `seq`,
  bit2 set and a fresh `sent_us`. Retransmissions go ahead of new fragments in the pacer.
- **Resync.** While `resync_after` is set, the host makes its next frame a resync point unless it
  has already sent one with a `msg_seq` above `resync_after`. The viewer keeps sending the same
  value until a resync point above it is delivered, then sends `0xFFFFFFFF`.
- **Tail probe.** While the host's newest message is unacknowledged, it resends that message's
  last fragment `max(2 · srtt, 20 ms)` after the last one was sent, then at doubling intervals up
  to 250 ms (100 ms while the line stands still, §9.8). If the whole message was lost, the probe tells the
  viewer it exists.
- **RTT.** Each side measures RTT from `ProbeAck`s of its own probes and keeps
  `srtt = 7/8 · srtt + 1/8 · sample` (the first sample sets it). Once the path is up, each side
  sends a `Probe` every 1 s.

### 9.5 Probing

- Before the path is up, each side sends a setup `Probe` every 20 ms, at most 150 in all.
- Each side answers authenticated `Probe`s at once with a `ProbeAck` to its destination, except
  that the host only challenges unvalidated candidates (§9.2).
- `probe_id` is a per-sender counter. A `ProbeAck` for an id the side never sent is ignored.

### 9.6 Video configs and epochs (`VideoPath`)

`VideoConfig` and `SharpLayerConfig` always travel on TCP. Each new configuration while the path
carries video starts a new **epoch**:

- **To UDP, or a new configuration while on UDP.** The host sends on TCP the current
  `VideoConfig`, then `SharpLayerConfig` in hybrid mode, then `VideoPath(1, epoch, 0)`, where
  `epoch` is one more than the session's last epoch (the first is 1; epochs count across paths).
  The epoch's frames go on UDP from `msg_seq` 0, and frame 0 is a resync point. A host starts a new
  epoch the same way, with the same config, before `msg_seq` would wrap.
- **The viewer**, on a TCP `VideoConfig` while it receives video on UDP, ends the current epoch:
  it drops its pending messages and every later fragment of it, then handles the config as always.
  On `VideoPath(1, e)` it starts delivering epoch `e` (replaying any early fragments of it).
- **To TCP.** The host sends `VideoPath(0, epoch, 0)` (`epoch` = the current one), then the
  current `VideoConfig`, `SharpLayerConfig` and a keyframe, all on TCP, and drops the path: both
  sides forget its keys, `conn_id` and state. `VideoPath(0)` always ends the path.
- A viewer that gets a `VideoFrame` on TCP while it receives video on UDP, or a fragment of no
  current or announced epoch, drops it. `VideoPath(1)` with an epoch that isn't higher than every
  earlier one, or with `first_seq` ≠ 0, and `VideoPath(0)` for an epoch that isn't the current one
  (0 while the path has carried no epoch), are protocol errors, except as §9.7 allows: the viewer
  sends `UdpClose(epoch, 3)` and ignores the message.
- `FrameTiming` (§3.4) stays on TCP. For a frame sent on UDP, `enqueued` is when it entered the
  pacer and `sent` when its last fragment was first sent. It may arrive before its frame or for an
  abandoned frame: viewers match by `frame_id` and forget unmatched entries after 1 s.

### 9.7 Failure and fallback

The host moves the video back to TCP (§9.6), dropping the path, when any of these happens:
- it has authenticated nothing from the viewer for **3 s**;
- `Feedback` shows that none of the last 20 datagrams it sent more than `max(2 · srtt, 300 ms)` ago
  arrived (all their `seq`s are above the latest `highest_rx`), and `highest_rx` hasn't moved for as long
  either; datagrams sent more recently don't count, since no `Feedback` could report them yet. Once the
  viewer has had a fragment on this path, it is `max(4 · srtt, 1 s)`: a line that stands still for a moment
  (Wi-Fi, mobile data and VPNs do) is no failed path. TCP stands still there, too, and needs longer to
  recover;
- loss stays above 20% for 2 s while the rate controller is at its floor;
- it gets `UdpClose` from the viewer, whatever its reason (a receiver treats a reason it doesn't
  know as a close; senders use only 1–3);
- its send `seq` would wrap.

The viewer sends `UdpClose(epoch, reason)` on TCP and stops expecting UDP video when it has
authenticated nothing for 3 s (reason 1), has waited too long for a resync point (§9.3, reason 2), or sees a
protocol error (reason 3). It keeps the path's state until `VideoPath(0)` arrives, which the host
sends at once on `UdpClose`. Once the viewer has sent `UdpClose`, any `VideoPath(0)` ends the path,
whatever its epoch: the host's own fallback may cross the close. For a path that hasn't carried an
epoch yet, the host sends `VideoPath(0, 0, 0)` (0 is never a real epoch). A host that has no path
ignores `UdpClose`, so a close that crosses the end of a path can't start an exchange of errors.

After a fallback, or a path that never came up, the host may retry with a **new offer** (fresh
`conn_id` and keys, both sides probe again, §9.1) after 10 s, then 30 s, then 90 s. After the third
retry the session stays on TCP. Paths that failed in the viewer's last session over the same line count, too
(§9.8): the first offer then waits as well. After a path that carried the video for 2 minutes the count
starts again.

On a slow line a `Pong` can wait behind the video. The iPhone, iPad and Mac viewers end the session after 6 s
without TCP bytes or authentic datagrams. Windows and Linux viewers do so after 15 s without a byte on TCP.
Even if data keeps arriving, all viewers end the streaming session after 20 s without a `Pong`, counting from
the start of pinging if the host never answered. A pause of the viewer itself doesn't count toward that limit.

When the TCP session ends, the path ends with it. Both sides forget the keys and `conn_id`.

### 9.8 Pacing and rate control (host policy)

The viewer's rules don't depend on this section; it describes what Glide's host does.

A host starts carefully, finds out within a few round trips what the line carries, and stays just below
that. The rules are the same for video on UDP and on TCP, and in both hosts: `Rate` in
`windows/src/udp/rate.rs` and `LineRate` in `mac/Sources/GlideCore/LineRate.swift`.
`docs/rate-vectors.json` holds recorded lines, and what both have to make of every look at them.

- **What is measured.** On UDP, every processed `Feedback`: the bytes sent up to `highest_rx`,
  `rx_bytes`, how long ago `highest_rx` was sent (if it was a new fragment) and `queue_delay_us`. On
  TCP, at most every 5 ms, how many bytes the viewer's system has acknowledged, and how long that took.
  `base` is the shortest round trip of the last 10 to 20 s, the handshake's included; the *queue* is what
  a round trip takes longer than that (and 12 ms, 10 ms on TCP), or `queue_delay_us` if that is more.
- **Window.** At most so many bytes are under way at a time. On an unknown line it starts at 32 KiB, and
  doubles with every round trip in which at least a third of it was used and no queue came up. Until the
  line turns out slow, `bitrate = window / (base + 20 ms)`. So a line at home reaches the ceiling in
  about 0.1 s, and a slow one never gets seconds of video at once.
- **A slow line.** A queue over 25 ms (60 ms on TCP) is measured: what arrives in the next 100 ms or
  more is what the line carries, `capacity`. Then `bitrate = 0.85 × capacity`, and the window becomes
  `capacity × (base + 30 ms)`, half of that while a queue is being measured. A queue that stays between
  8 ms (30 ms on TCP) and that counts after 400 ms. Time in which nothing arrives at all for over 30 ms and
  a round trip doesn't count: Wi-Fi stands still at times and isn't slow. If four decreases in a row
  leave the queue as long as it was, it isn't Glide's, and `base` is measured again.
- **Loss** (UDP) is judged over the shortest recent window that spans at least 200 ms and holds at least
  100 sent datagrams; at low rates it widens up to 2 s, and a 2 s window is judged however few datagrams
  it holds. A window holding fewer than 20 datagrams (an idle screen's keepalives) never lowers the
  bitrate and doesn't count toward the floor-loss fallback (§9.7). Loss is congestion when it is over 5%
  by more than two standard deviations of the window's `n` sent datagrams:
  `lost > 0.05 · n + 2 · √(0.0475 · n)` (10 of 100, 64 of 1000). A few percent of random loss, which NACKs
  repair, is not congestion. If it is, `capacity` is what arrived, and at most 0.94 × `bitrate`. This
  needs no known queue. Loss counts each datagram once, whether or not it was a retransmission.
- **Back up.** While no queue shows and the window is used, the bitrate rises by 5% every 200 ms (or round
  trip, if that is longer): in the first 5 s after a decrease up to 0.9 × `capacity`, then beyond it. At 1.3 ×
  `capacity` or the ceiling the line counts as unknown again, and the window doubles as at the start.
- `floor` = 1 Mbps, or the ceiling if that is lower. `ceiling` = auto or the viewer's `SetMode` bitrate.
  With a new one, `bitrate = min(bitrate, new ceiling)`.
- **What is known already.** Video that moves between TCP and UDP goes on at the bitrate it had. For 10
  minutes a host also remembers, in memory only, what a line carried and how many UDP paths failed on it,
  for the same viewer key between the same two addresses. A viewer that connects again starts there,
  unless the new connection's round trip is very different.
- **The move to UDP** waits until less than 32 KiB of what went on TCP is under way, or 2 s: `VideoPath`
  would arrive late behind it.
- **Pacing.** The host releases fragments through a token bucket with a burst of 64 KiB, at
  `clamp(4 × bitrate, 8 Mbps, 1 Gbps)`, or on a slow line at `max(1.1 × capacity, 1.25 × bitrate, 1 Mbps)`:
  faster, they would only wait in the line's queue, in front of `Pong` and everything else. A 1.5 MB
  keyframe at 4K's auto bitrate (about 200 Mbps) leaves in about 15 ms, at a steady rate instead of as one
  burst that overflows a switch or Wi-Fi buffer.
- **Backpressure.** The host skips encoding a new frame while more than 50 ms of data at the pace rate, or
  more than 2 MiB, waits in the pacer; on TCP, while the window is full.
- **Old frames.** If the bitrate falls and what waits would take over 300 ms at the new pace, the frames of
  which nothing was sent yet are dropped, and the next one is a resync point.
- **Lost altogether.** If nothing that is under way passes for `2 · base + 300 ms`, it counts as lost, and
  the window halves. If it was 20 datagrams or more, the line stands still: frames of which nothing was sent
  yet are dropped, none is encoded until `highest_rx` moves, and the next one is a resync point. So the
  viewer gets the newest picture then, not all that were made in between. Meanwhile the tail probe (§9.4)
  goes out at least every 100 ms, so that the host soon learns when the line goes on.
- **Lost in a pause.** If `highest_rx` moves for the first time in `srtt + 150 ms` or more, and 20 or more
  of the datagrams it passed are missing, the line stood still and lost them. That says nothing about what it
  carries: loss is measured anew from there. If no frames were encoded meanwhile, the messages from before are
  not repaired any more.

### 9.9 Local switches

- Mac host: host.json `"udp": {"enabled": false}` or `GLIDE_UDP=0` turns the offer off (default on).
- Windows viewer: config `udp_video: false` or `--no-udp` clears bit 19 (default on).
- Windows host: the same as on the Mac host, in its own host.json.
- Mac viewer: viewer.json `"udpVideo": false` or `GLIDE_UDP=0` clears bit 19 (default on).
- Either side's switch off means the session runs entirely on TCP, as before this section. These
  are for troubleshooting: the defaults adapt and fall back on their own.

### 9.10 Reference bytes

All in `docs/udp-vectors.json` (generated by `tools/glide_udp.py --vectors`; checked by
`glide_udp.py --selftest`, `glide-selftest` and `cargo test`). It holds the TCP messages, sealed
datagrams for each payload type with fixed keys, a message fragmented at a small `frag_size`, and
replay-window, NACK and deadline cases. For example:

```
UdpOffer   {v1, port 7420, conn 0x11223344, 1200, key_h2c 00…1f, key_c2h 20…3f}
           b0 01 fc1c 44332211 b004 000102…1f 202122…3f
UdpAnswer  {accept, port 50000}     b1 00 50c3
UdpAnswer  {decline}                b1 01 0000
VideoPath  {udp, epoch 1, seq 0}    b2 01 0100 00000000
UdpClose   {epoch 1, no resync}     b3 0100 02
```

## 10. Secure screens (v1.13)

Starting with Glide 1.1.1, a packaged Mac viewer and the all-users Windows MSI support
[Secure Screens](WINDOWS_HOST.md#secure-screens) on direct connections. The PC grants access
to administrator prompts and unlocking separately. See the [design](design/SECURE_DESKTOP.md).

The host process that ends the normal session (the **agent**) runs as the user, so any program of that
user can take it over. It is **not trusted** here. The viewer has a second, *inner* connection to the
**broker**, a separate service on the PC. The agent passes the inner connection's bytes along: it can
delay, drop or end them, but not read, change or forge them. Every rule below assumes that it is hostile.

### 10.1 Outer messages

ClientHello `codec_caps` bit **23** = `SECURE_SCREENS`. A host with a broker answers such a viewer with
`SecureCaps` after `ServerHello`, or later if the PC is set up while the session runs, and again when the flags
change. Managed sessions (Glide Cloud), Away tunnels and view-only sessions don't use this section.
Whether a session is one of those is decided by what the viewer itself knows, never by what the host says.

| dir | type | name | payload |
|----|----|----|----|
| H→C | `0xC0` | SecureCaps | `u8 version` (= 1), `u8 flags` — bit0: the set-up window is open. A hint, never a permission |
| C→H | `0xC1` | SecureOpen | `u32 conn` — starts an inner connection. The viewer counts up from 1 and never uses a number twice in a session |
| both | `0xC2` | SecureData | `u32 conn`, then 1 to 65536 bytes of the inner byte stream |
| both | `0xC3` | SecureClose | `u32 conn`, `u8 reason` — 0 done, 1 broker unavailable, 2 busy, 3 protocol error, 4 versions don't fit |

`0xC4`–`0xCF` are reserved. For the viewer and the agent there is one inner connection at a time: after a
`SecureOpen` they drop data and closes for any other `conn`. The broker doesn't rely on that (§10.2). The
sizes of the `SecureData` pieces mean nothing. A reason comes from the agent, so a viewer uses it for its
text only.

### 10.2 Inner handshake

Use the original XX exchange (§1.1–1.4) and §2.1 with the differences below. The proposed
v3 negotiation (§1.5) applies only to the ordinary viewer–agent session that carries
`SecureData`. The agent terminates that session and can record the inner stream. Protection
against that agent still depends on the separate classical viewer–broker handshake.

- Both preambles start with `"GLS1"` instead of `"GLD2"`, and the versions are 1.
- The Noise prologue is the 23 ASCII bytes `glide secure screens v1`, then the 24-byte ClientPreamble. A
  handshake or record of a normal session therefore never fits here, nor the other way round.
- The labels in §1.3 and §2.4 are `glide-secure-v1 pair commit` and `glide-secure-v1 sas`.
- The viewer uses its normal identity key. The broker has its own, which the agent doesn't know.
- Records from the viewer are at most 1 KiB of ciphertext, records from the broker at most 4 MiB. A
  larger one ends the connection before anything is allocated for it.
- `msg2` flags bit0 = the set-up window is open **in the Windows session that this inner connection comes
  from**. The broker takes the window's state from the service and the connection's session from the
  agent's token, never from a message.

The viewer keeps the broker's key next to the PC's. If a stored key differs from the one in msg2, for
example after Glide was reinstalled on the PC, it stops before msg3 and says so. The message has no button
that accepts the new key. The way out is a separate step in the viewer's settings for that PC, *Forget*, and
then the whole set-up again. Without a stored key it connects only to pair (§10.3).

Only *Forget* removes a stored key, or a new set-up. In particular, pairing the PC again (§2.4) MUST NOT: a
program on the PC can change Glide's ordinary key and so make the person do that. The viewer finds the stored
key by the PC's ordinary key, and if that is new, by the address. So a PC with a new ordinary key at a known
address still counts as one with a stored key. The viewer takes a new ordinary key or address over into its
entry only after the stored broker has answered in that session.

**Allowed** means: allowed for the Windows account of the session that this inner connection comes from. For
every other account the viewer is unknown. An unknown viewer without the pair request bit gets AuthResult 1,
and a pair request without a set-up window in the same session gets 2. After AuthResult 1 a viewer with a
stored key can pair again when the person asks for it; the key must still match.

For an allowed viewer there is no AuthResult: the broker's first message is `Screen`. The handshake has to be
complete 5 seconds after `SecureOpen`. Because every inner connection comes from an agent, there is no
limit per address (§2.5). The broker accepts at most 10 handshakes a minute from one Windows session and
160 in all, which is 10 for each of the 16 sessions that it serves at the same time. So one account can't use up
the attempts of another.

For each Windows session the broker has at most one connection of an allowed viewer, one pairing and one
unfinished handshake. A new handshake ends an unfinished one. The connection of an allowed viewer ends for a
new one only when an allowed viewer has completed that, never because of an unfinished handshake or a
pairing.

**With a stored key** the viewer opens the inner connection at the start of every session and keeps it open.
If no message from the broker arrives for 15 seconds, the viewer ends it. When it ends, the viewer opens a
new one by itself: at once, then after 1, 2 and 5 seconds, then every 10 seconds. These waiting times start
over only after a connection that lasted a minute. After an AuthResult or a changed key it doesn't try again
by itself.

**Phases.** A message that isn't listed for the current phase ends the connection, also if its format is
right.

| the broker is in phase | and accepts |
|----|----|
| handshake | msg1, msg3 |
| pairing, until it has sent `AuthResult` | nothing |
| pairing, after `AuthResult 0` | one `PairConfirm` |
| running: an allowed viewer, or after `PairConfirm 1` | `Alive`, `Shown`, `Input`, `DropSeen`, `NeedKeyframe`, `ShowSignIn` |

| the viewer is in phase | and accepts |
|----|----|
| handshake | msg2 |
| pairing, after msg3 | `PairReveal`, or an AuthResult other than 0 |
| pairing, after `PairReveal` | `AuthResult` |
| pairing, after `AuthResult 0` and before it has sent `PairConfirm 1` | nothing |
| start: after `PairConfirm 1`, or after msg3 without a pair request | `Screen`, or an AuthResult other than 0 |
| running, after the first `Screen` | `Challenge`, `Screen`, `ScreenVideo`, `Frame`, `InputDropped`, `KeyHeld`, `LockResult` |

In phase *start* the viewer waits at most 5 seconds for `Screen`. The 15 seconds above and the signs of life
in §10.5 count from the phase *running*.

### 10.3 Pairing

§2.4 with two more steps, because here each side must be proven to the *other* one, with a hostile agent
in between:

```
viewer                                     broker
msg3 (pair request, n_v, name)  ─────────►
                                ◄───────── PairReveal (n_h)
check the commitment, show the code
                                           the person types that code into the set-up window
                                ◄───────── AuthResult 0 (it matches) or 3
ask for Ctrl+Alt+Del on the PC             the code of this connection shows on that screen
the person compares the two
store the broker's key
PairConfirm (1/0)               ─────────►
                                           allow this viewer
                                ◄───────── Screen
say that it's done
```

1. **The code is typed at the PC.** The set-up window never shows one. The service compares. The line on the
   Ctrl+Alt+Del screen appears only after the typed code matched.
2. **`AuthResult 0` proves nothing to the viewer:** an attacker in the middle can send it too. The viewer
   MUST NOT store the key, call the PC set up or draw the lock frame because of it. It shows its code, asks
   for Ctrl+Alt+Del on the PC, and stores the key only after the person has confirmed that the same code
   shows on that screen. The default answer is *Doesn't match*.
3. **The broker allows the viewer only after both:** the typed code matched, and then `PairConfirm 1`. A
   `PairConfirm` before `AuthResult 0` is a protocol error. After `PairConfirm 0`, a drop or a timeout, the
   broker keeps nothing. The viewer says "done" only when `Screen` arrives. If its confirmation got lost, it
   has a key but the PC has no entry: the next connection gets AuthResult 1, and the person pairs again. The
   normal session stays blocked until then (§10.5).
4. **One click, one attempt.** A viewer starts a pairing only when the person asks for it. It MUST NOT try
   again by itself, for whatever reason the attempt ended.
5. **Every attempt that ends after msg3 without success is a failed pairing,** on both sides: a wrong
   code, *Doesn't match*, a timeout, and a connection that just drops. The viewer counts from sending
   msg3, the broker from receiving it. For the viewer every AuthResult other than 0 after msg3 counts,
   also 2 and 5: a false broker could send those to get free attempts. After three, the set-up window
   closes, and the viewer refuses to pair with this PC for 10 minutes, after which its count starts at
   zero. An attacker knows the viewer's code before the viewer shows it, so it could otherwise throw
   attempts away until one fits.
   - "This PC" is the PC's normal pinned key (§2.3). The broker's key doesn't count here: an attacker can
     change it with every attempt.
   - The viewer's count and the 10 minutes survive a reconnect, a restart of the app and *Forget* (§10.2).
     Only a successful pairing clears them.
6. **Only the window's own session can pair.** The broker takes a pair request only from an inner connection
   of the Windows session that the set-up window is in. Any other gets AuthResult 2, doesn't count as a
   failed pairing and doesn't disturb the one that is running. Otherwise a program of another account could
   use up the attempts, or be allowed for the wrong account.
7. **Contention** within that session is as in §2.4, but the same viewer asking again gets no free
   replacement: the older attempt ends as a failed one.
8. Typing the code: 60 s. Comparing on the Ctrl+Alt+Del screen: 120 s.
9. **The viewer's name is chosen by whoever asks.** Where the set-up window and the line show it, it is cut
   to 32 characters, without control, format and line-separator characters (Unicode Cc, Cf, Zl, Zp; that
   includes text direction). The code is on a line of its own.
10. At the end the viewer tells the person to type a password for this PC's prompts and lock screen only
    inside the lock frame.

### 10.4 Inner messages

Every message has one fixed size, except `Frame`. A message of any other size, an unknown type or a value
that isn't allowed ends the connection. There is no text and no length chosen by the viewer. `prompt` is a
random `u64`, never 0, that the PC's helper gives to one window **each time** it comes to the front. A number
is never used again, also not for the same window. The broker sends `Screen` first and again whenever
anything in it changes.

Broker → viewer:

| type | name | payload |
|----|----|----|
| `0x08`, `0x09` | AuthResult, PairReveal | as in §2.2 |
| `0x20` | Challenge | 16 random bytes |
| `0x21` | Screen | `u64 prompt`, `u8 screen` (0–4, meaning as in §3.7), `u8 access` (0, 1 or 3, bits as in §3.7), `u8 reason` |
| `0x22` | ScreenVideo | `u16 width`, `u16 height` — even, at most 3840 × 2160 (a larger display is scaled down). H.264 4:2:0, BT.709 limited. The next `Frame` is a keyframe |
| `0x23` | Frame | `u64 prompt`, `u32 frame_id`, `u8 flags` (bit0 keyframe), then Annex-B bytes. The first one of every prompt number is a keyframe |
| `0x24` | InputDropped | `u32 drop`, `u8 reason` — 0 too old, 1 too early, 2 another prompt, 3 too many tries without an unlock; then `u16 seconds` follows. A viewer takes a reason that it doesn't know as well, ignores what follows it, and only says that input was lost |
| `0x25` | KeyHeld | `u16 hid_usage` — this key was still down when the screen closed |
| `0x26` | LockResult | `u8 state` — 0 the PC was locked again, 1 it couldn't be locked |

`Screen.reason`, only for the viewer's text: 0 none, 1 this viewer isn't allowed to, 2 forbidden by policy,
3 another program has a window there, 4 the accessibility menu has to be closed at the PC, 5 and 6 the PC shows
the clock of its lock screen (below). 5 and 6 come only with `screen` 2 and `access` 0. With `access` 0,
and with `screen` 0, `prompt` is 0. `screen` 0 always has `access` 3, and `screen` 4 always 0. Every other
value or combination ends the connection. The rule in §3.7 that reads unknown values as 3 doesn't apply here.

`Screen` comes from what the service and the helper see themselves. **Nothing that the agent says may lead to
`screen` 0.**

Viewer → broker:

| type | name | payload |
|----|----|----|
| `0x0A` | PairConfirm | as in §2.2 |
| `0x30` | Alive | the 16 bytes of the `Challenge` that it answers |
| `0x31` | Shown | `u64 prompt`, `u32 frame_id` — the first picture of this prompt is on the viewer's screen |
| `0x32` | Input | 16 bytes challenge, `u64 prompt`, `u8 kind`, 8 bytes body (below) |
| `0x33` | DropSeen | `u32 drop` |
| `0x34` | NeedKeyframe | `u64 prompt` |
| `0x35` | ShowSignIn | — bring up the sign-in field, instead of the clock |

**What the picture shows:** the one display that has the prompt or the sign-in field. Other displays aren't
sent, and the pointer can't reach them. If the window moves to another display, or its display changes size
or rotation, the prompt number changes.

**The clock.** A locked PC first shows a clock, and the sign-in field only after a key press. If Windows draws
the clock on the normal desktop, where the user's programs can draw too, there is no picture of it and no input
for it. If Windows draws it on its protected desktop, it is shown like the sign-in field. The PC shows the clock
when Windows says that the session is locked and the helper sees that the desktop with the input isn't `Winlogon`.
Names of programs say nothing here, because any program can have them. A screen saver counts as the clock while the
session is locked, and also before that if Windows asks for a password after it: no key may reach the normal desktop
then. Here `ShowSignIn` ends the saver, and the clock or the sign-in field comes after it. If any of this
is unknown, `reason` is 0. A policy that forbids the lock screen comes before the clock (`reason` 2), and so does a
viewer that may not use the lock screen (1). Otherwise `reason` says what is possible:

- 5: the viewer may send `ShowSignIn`.
- 6: Windows wants Ctrl+Alt+Del first, and the PC's settings don't let a service send it. Someone has to press
  it at the PC.

`ShowSignIn` has no content, so it can say nothing but this. It is never sent by itself, only after the person
pressed a key or a button in the viewer, or chose it there. The press must be a new one: a key that was already
down, or its auto-repeat, doesn't count. **That key press is used up:** the viewer sends neither the key nor
anything typed after it, until the sign-in field is drawn and the quiet pause (§10.5) is over.

While the PC is unlocked, a program there can draw a clock and a sign-in field of its own. So the viewer's text
for `reason` 5 names the mark that no program on the PC can draw: type the password only while the viewer shows its
lock frame around the picture.

`Input.prompt` is the number of the picture that is on the viewer's screen, which isn't always the number in
the latest `Screen`.

`Input` bodies; unused bytes are 0. Positions are `u16` and relative to the picture: 0 = left or top edge,
65535 = right or bottom edge.

| kind | name | body |
|----|----|----|
| 0 | KeyPress | `u16 hid_usage`, `u8 modifiers` — bit0 Ctrl, bit1 Shift, bit2 Alt, bit3 AltGr. The whole key press: modifiers down, key down, key up, modifiers up. Auto-repeat is another KeyPress |
| 1 | Pointer | `u16 x`, `u16 y` |
| 2 | Click | `u16 x`, `u16 y`, `u8 button` (0 L, 1 R). The whole click: pointer to this place, button down, button up. A double click is two of them |
| 3 | Wheel | `u16 x`, `u16 y`, `i16 dy` in 1/120 notch |
| 4 | SecureAttention | — Ctrl+Alt+Del, on the lock screen only |

- There is no way to send a modifier on its own, half a key press or half a click. So nothing can stay held,
  and no lost message can turn into a click. Dragging isn't possible on these screens.
- The viewer sends `Click` when the button comes up, with the place where it went down, and only if the
  pointer is still close to it (8 points). Whoever moves away first cancels the click.
- **Caps Lock:** the viewer applies its own, as Shift, and only to keys that give a letter in its keyboard
  layout. The helper turns the PC's Caps Lock off before the first key of a prompt. If it was on, the helper
  turns it on again before Enter or a click, which may close the screen, and when the window goes.
- **Keypad** digits and the decimal key always mean the digit or the decimal sign, whatever the PC's Num
  Lock says.

`hid_usage` is on the Keyboard page (`0x07`). In `KeyPress` only these are allowed:

| usage | keys |
|----|----|
| `0x04`–`0x27` | letters, digits |
| `0x28`–`0x2C` | Enter, Esc, Backspace, Tab, Space |
| `0x2D`–`0x38` | punctuation |
| `0x3A`–`0x45` | F1 to F12 |
| `0x4A`–`0x52` | Home, Page Up, Delete, End, Page Down, arrows |
| `0x54`–`0x63` | keypad |
| `0x64`, `0x87`, `0x89` | international: the key left of Z (ISO), Ro and Yen (JIS) |

The viewer leaves out any other key without a message; for the broker it is a protocol error. The Windows
keys, Caps Lock, Num Lock, Scroll Lock, Print Screen and Menu are missing on purpose: with modifiers, some
of them switch on accessibility features. `KeyHeld` can name any key of that page, because it only leads to
a release.

### 10.5 Rules

**The normal session stays blocked until the broker says that the PC shows the desktop.** The agent can cut
either connection in the middle of a password, claim that the desktop is back and show a false lock screen
as normal video. So with a stored broker key:

- The viewer sends normal input (keys, pointer, buttons, text) and draws normal video only after `Screen` with
  `screen` 0 arrived **on the current inner connection**. Keys and text also need the quiet pause after it,
  the pointer needs all buttons up once.
- Everything else keeps both blocked: `screen` 1 to 4, an inner connection that ended or isn't there yet, a
  new outer session, no `SecureCaps`, any AuthResult, a changed broker key.
- While normal input is blocked, the viewer also announces no clipboard contents and no copied files, and
  doesn't do it later: only what is copied after that counts. Someone may copy a password while a prompt is
  up. The same goes for the viewer's sessions with other computers, until *Continue without it* is offered in this
  one. Nor does it begin to type the clipboard (§3.6) in any of them. File transfers that already run go on, and so does everything else in the session, except the microphone (§14 rule 2).
- Nothing that a message from another computer causes takes the keyboard meanwhile: no question, no alert, no window
  that comes to the front. That holds for the viewer's other sessions as well while somebody types in this one. It waits
  until the screen is gone, and is dropped if it doesn't apply any more. What the person chooses at the viewer themselves
  doesn't wait.
  - They may type on when the screen goes, whether it closed or the connection ended. So after that it also waits until
    no key was pressed for 1 second, without a limit, or until they click in the viewer. A window that gets the keyboard
    doesn't count as a click. Until then, Return and Escape press no button of the viewer's own either.
  - While the person is in another program, it is still the turn of the session that had the keyboard last.
  - Once *Continue without it* is offered, this session holds the others up no longer, after the same second.
  - No key answers such a question with yes.
- `HostState` (§3.7) doesn't count.
- Two messages still go out. Both only release, and neither can type anything:
  - `ReleaseAll`, exactly once each time normal input becomes blocked, so that no key stays held on the PC.
    The PC doesn't wait for it: it releases what is held itself (§3.7).
  - The release after `KeyHeld`.

How the viewer shows it:

- A short gap, for example while it reconnects, is shown only after 1 second.
- After 5 seconds, or at once after an AuthResult or a changed key, it says that the protected connection is
  missing and offers *Continue without it*, with the warning not to type a password on this PC then. This is
  never the default button. It is valid until this outer session ends; the next one asks again. If the PC
  doesn't offer the feature any more, or its key has changed, the text names the way out: *Forget* in the
  settings for that PC. It has no button for that.
- After *Continue without it* the viewer opens no inner connection in this session, except when the person
  asks to pair again. `HostState` counts again, but with `access` 0 for `screen` 1 to 3, whatever it says.
- *Forget* (§10.2) ends all of this for that PC. Without a stored key, §3.7 applies unchanged.

The lock frame is drawn for pictures from the inner connection only. The PC's name in it is the one from the set-up, in
a place of its own, and shortened. Before both stand two words that the viewer chose by chance at the set-up. It keeps
them with the broker's key, shows them only there and in the set-up, and never sends or logs them: a program on the PC
can draw the frame in the ordinary picture, but not the words. If nothing else fits beside them, they stay.
While such a picture takes the keys, no other program on the viewer's computer may read them, if its system can do that
(macOS: secure event input). If the inner connection ends while something was typed that no Enter sent off, the
viewer says so when the screen is back: its field is empty then.

**The quiet pause** is 1 second in a row in which no key and no button is down on the viewer's computer. A
key pressed during it isn't sent and starts it again. It passes only while the keyboard is with the session, and at a
secure screen it starts again whenever a window of the session gets the keyboard: someone who comes back from another
program may not have seen what changed meanwhile. Someone who types fast has every key up between two
letters, so "all keys were up once" isn't enough. If the person types while a pause holds keys back, the
viewer says so briefly, so that it doesn't look broken.

**Life.** The broker sends a `Challenge` every second while a secure screen is up, otherwise every 5
seconds, and one more directly before and one directly after each `Frame`. The viewer answers each at once with `Alive`. An answer counts as a sign of life if the broker sent
that challenge at most 10 seconds ago. After 30 seconds without one the viewer counts as gone, and the
broker closes the inner connection.

**Input** counts only if all of this holds:

| who checks | rule |
|----|----|
| viewer | a quiet pause has passed since it first drew this prompt, and another one since the latest `InputDropped` |
| viewer | its newest challenge arrived at most 2 seconds ago |
| broker | 500 ms have passed since `Shown` for this prompt arrived |
| broker | it sent the challenge in the message at most 2 seconds ago |
| helper | the prompt number still belongs to the window that would get the input, checked in the same step |
| helper | the broker passed the input on at most 1 second ago |

- The viewer puts the newest challenge it has into every `Input`.
- If that challenge is older than 2 seconds, the broker has gone quiet and the picture may be an old one. The
  viewer doesn't send the input, tells the person as for a dropped one, and starts the quiet pause. There is
  no `DropSeen` for it, because the broker dropped nothing. Pointer moves are left out without a message.
- Service and helper have the same rule as the broker below: after the first input that they dropped, they drop
  everything until the broker passes `DropSeen` on. More input may already be on its way to them.
- After `SecureAttention`, the service drops keys, clicks and the wheel in the same way until Windows has had half a
  second to show the field. It leaves out pointer moves without a message.
- After three tries without an unlock, the service drops keys and clicks for 5 seconds, then for 10 and 15, and
  for 15 minutes after the sixth and each further one. A try is Enter, a click, or Space on a button after
  something was typed. About a dozen clicks without anything typed bring the 15 minutes too, until an unlock. If an
  allowed viewer has the PC locked again twice in a row and was gone each time, `ShowSignIn` and Ctrl+Alt+Del get the
  same answer (`InputDropped`, reason 3) for 15 minutes. The count belongs to the Windows session, not to the connection. Passwords at an administrator
  prompt count as well, also right ones. Its Yes and No bring no short pause, but the eighth of them in a row, each less than ten
  minutes after the one before, brings the 15 minutes, and no unlock ends those. A second one by a key at the same prompt
  counts as a password. The viewer hears how
  many seconds are left, sends nothing but pointer moves until then, and tells the person that the PC's own
  keyboard works.
- After it dropped an input, the broker sends `InputDropped` with a new `drop` number and drops every other
  input until `DropSeen` with that number arrives. The viewer sends `DropSeen` only after the quiet pause,
  never at once. So the rest of a password, a Tab or an Enter can't arrive behind a missing letter. The
  viewer tells the person that some input didn't arrive, and to clear the field and try again if they were typing. After two
  "too old" in a row it says that the connection is too slow for this screen.
- Helper: before it accepts input for a new prompt number, it releases all modifiers, because someone may
  hold one from before.
- Broker and helper never queue input: what can't be delivered now is dropped, as above.

**Pictures.** When `Screen` brings a new prompt number, the viewer takes the old picture away at once and
sends no input until it has drawn one with the new number, in a window that can be seen. It drops a `Frame` whose `prompt` isn't the one in
the latest `Screen`. Before the keyframe that starts a number it draws nothing and sends no `Shown`: another
frame could show parts of the prompt before. The broker ignores a `Shown` for a frame that it didn't send
with that number. The helper throws a picture away if the prompt number changed while it copied it.

**One picture at a time.** The broker sends the next `Frame` only when the viewer has answered the `Challenge`
directly after the latest one, or a later one. Pictures that came up meanwhile are left out, not queued. So on a
slow connection there are fewer pictures, and at most one of them is ahead of a new challenge. The `Challenge`
directly before a `Frame` is there for what is typed while that picture arrives.

**`ShowSignIn`** counts only if the latest `Screen` that the broker sent has `reason` 5, and at most once in 2
seconds. Otherwise the broker ignores it: the screen may have changed while it was on its way. The service then
checks for itself, right before it acts, that this session is at the PC's screen, is locked and shows the clock,
that this viewer may use its lock screen, and that no policy forbids it. It has its own limit of once in 2 seconds
for each session, because a new inner connection starts the broker's again, and it never does it twice at once. It
does one fixed thing: the key press that Windows expects there, or Ctrl+Alt+Del where Windows wants that. No part of
it comes from the viewer, the agent or the broker.

There is no answer: the next `Screen` shows whether it worked. That can also be the desktop, because Windows Hello or
an account without a password may sign in on a key press alone. Then the desktop rule above applies, with its quiet
pause. For locking the PC again, the key press counts as input from the viewer.

**When the screen closes,** the broker sends `Screen {0, 0, 3, 0}`. For a `KeyHeld` after it, the viewer
sends a normal release of that key in the normal session (§3). It never sends a press. `KeyHeld` can also come
just before that `Screen`; the viewer does the same then.

**Vectors.** `docs/secure-vectors.json`, written by `tools/glide_secure.py`: a pairing and a stored key byte
for byte, each message, messages that must be refused, and which phase accepts which message. Rust and Swift
both check all of it. The rules with times and with more than one connection are tests of the side that
has them: `windows/src/secure/broker_tests.rs` and `glide-selftest/SecureScreenTests.swift`.

## 11. Game controllers (v1.19)

Message types `0xD8`–`0xDF` are reserved for game controllers. A controller connected to the viewer's
computer works in games on the host, which presents a controller of its own to them and sends
rumble back.

The host never gets the device itself, its serial number, its name or its raw reports, only what is
pressed: §8 is for whole devices.

### 11.1 Negotiation

1. The viewer sets ClientHello `codec_caps` bit **26** = `GAMEPADS`.
2. The host answers such a viewer once with **`PadCaps`**, after `ServerHello`, also when it can't
   present controllers: the viewer then says why instead of letting a controller do nothing.
3. The viewer sends `PadAttach` for each controller it lends, but only after a `PadCaps` with `status` 0.

A host that never sends `PadCaps` is older and can't do it.

### 11.2 Messages

| dir | type | name | payload |
|----|----|----|----|
| H→C | `0xD8` | PadCaps | `u8 status`, `u8 max_pads`, `u32 features` |
| C→H | `0xD9` | PadAttach | `u8 pad`, `u8 kind`, `u32 features` |
| C→H | `0xDA` | PadState | `u8 pad`, `u32 buttons`, `u16 left_trigger`, `u16 right_trigger`, `i16 left_x`, `i16 left_y`, `i16 right_x`, `i16 right_y` |
| C→H | `0xDB` | PadDetach | `u8 pad` |
| H→C | `0xDC` | PadRumble | `u8 pad`, `u16 strong`, `u16 weak` |
| H→C | `0xDD` | PadResult | `u8 pad`, `u8 result` |

`0xDE` and `0xDF` are reserved. Receivers ignore bytes after these fields.

`PadCaps.status`:

| value | the host |
|----|----|
| 0 | presents controllers, up to `max_pads` at once (1..=16) |
| 1 | can't: this kind of computer offers no way to |
| 2 | could, but something is missing on it: on Windows the ViGEmBus driver, on Linux access to `/dev/uinput` |
| 3 | is set not to |

Viewers treat an unknown status as 1. The host may send `PadCaps` again when that changes. A status
other than 0 ends every attached controller.

`features` bit 0: rumble. A host sends `PadRumble` only for a controller that was attached with it.

`PadAttach.kind` is what the controller looks like, so that the host can choose the closest one it has: `0`
unknown, `1` Xbox, `2` PlayStation, `3` Nintendo. It changes no meaning below.

`PadResult.result` answers each `PadAttach`: `0` connected, `1` too many controllers, `2` it couldn't be
created. After `1` or `2` the pad isn't attached.

### 11.3 State

`PadState` is the controller's whole state, never a change. Buttons go by **place**, not by their
label: Nintendo's A is on the right and is sent as `east`.

| bit | button | bit | button |
|----|----|----|----|
| 0 | south (A, ✕) | 8 | guide (Xbox, PS, Home) |
| 1 | east (B, ○) | 9 | left stick pressed |
| 2 | west (X, □) | 10 | right stick pressed |
| 3 | north (Y, △) | 11 | D-pad up |
| 4 | left shoulder | 12 | D-pad down |
| 5 | right shoulder | 13 | D-pad left |
| 6 | back (View, Create, −) | 14 | D-pad right |
| 7 | start (Menu, Options, +) | 15 | share or microphone |
| | | 16–19 | back paddles |
| | | 20 | touchpad pressed |

The host ignores bits it has no button for. Triggers go from 0 to 65535, sticks from −32768 to 32767 with
positive **right and down**, as for the mouse. Neither side applies a dead zone: games do.

- `pad` is 0..=15 and chosen by the viewer. Attaching one that is attached replaces it.
- The viewer sends `PadState` right after a `PadResult` of 0, and on every change, at most 250 times a
  second. When the link is behind it may skip states, but never one in which a button changed.
- **A controller that isn't at rest needs to be confirmed:** the viewer repeats its `PadState` after
  **500 ms** without one. The host puts a controller it has heard nothing about for **2 s** at rest, so
  that no car keeps driving when the network is gone.
- `PadRumble` holds until the next one. The host repeats one that isn't zero every second, and sends
  zero when it puts a silent controller at rest. The viewer stops the motors after **2 s** without one, when
  it sends no states (below), and when the connection ends.

### 11.4 When input doesn't go to the host

- `ReleaseAll` puts every controller at rest; they stay attached. So does a screen that takes no input
  (§3.7), and until that is gone the host keeps them at rest.
- The viewer sends states only while its window has the keyboard, so that a game on its own computer
  can be played beside a session. When that ends it sends `ReleaseAll`, as for keys.
- Buttons that were down before input came back are not pressed again until they were released, as with
  keys (§3.7). Sticks and triggers count at once.
- When a session ends, for whatever reason, the host unplugs its controllers. Those the host's own
  process leaves behind in a crash are removed by the system.
- Permissions: controllers follow `control` ([ENTERPRISE.md](ENTERPRISE.md) §6.3). A view-only viewer drops
  bit 26 and sends none of the messages, and the host drops them. `PadDetach` always passes: it only
  ends something.

### 11.5 What the hosts do

| host | presents | needs |
|----|----|----|
| Linux | an Xbox 360 controller per pad, through `uinput`, with rumble | write access to `/dev/uinput` ([LINUX_HOST.md](LINUX_HOST.md)) |
| Windows | an Xbox 360 controller per pad (at most 4), with rumble | the ViGEmBus driver, if the user has installed it; Glide neither brings nor installs it |
| Mac | nothing: `status` 1 | an entitlement that Apple grants per app ([design/CONTROLLERS.md](design/CONTROLLERS.md)) |

A `PadAttach` that the host can't check against a `PadCaps` it sent, a `pad` over 15, or a wrong length is
malformed and dropped.

### Reference bytes

`docs/pad-vectors.json`, generated by `tools/glide_pads.py --vectors`; `glide-selftest`, `cargo
test` and `mock_host.py --selftest` check them:

```
PadCaps {0, 4 pads, rumble}                           d8 00 04 01000000
PadAttach {pad 0, Xbox, rumble}                       d9 00 01 01000000
PadState {pad 0, south + D-pad up, right trigger full,
          left stick (-32768, 32767)}                 da 00 01080000 0000 ffff 0080 ff7f 0000 0000
PadDetach {pad 0}                                     db 00
PadRumble {pad 0, strong full, weak half}             dc 00 ffff 0080
PadResult {pad 0, connected}                          dd 00 00
```

## 12. Power, wake and privacy screen (v1.23)

Message types `0xD0`–`0xD7` are reserved for this. The viewer sets caps bit 25. A host with this feature then
says what it offers, and only then does the viewer ask for anything. Older hosts and viewers never see these
messages. They are about the whole computer: they never travel in a `StreamData` (§13), and never in a connection for
files only (§15.1), which ends when one comes.

| type | name | direction | payload |
|----|----|----|----|
| `0xD0` | PowerCaps | host → viewer | `u8 actions`, `u8 flags`, `u8 privacy`, `u8 n`, `n` × card (below) |
| `0xD1` | PowerCommand | viewer → host | `u8 action` |
| `0xD2` | PowerResult | host → viewer | `u8 action`, `u8 status` |
| `0xD3` | PrivacySwitch | viewer → host | `u8 on` (1/0; any other value is ignored) |
| `0xD4` | PrivacyState | host → viewer | `u8 on`, `u8 reason` |
| `0xD5`–`0xD7` | — | | reserved |

Receivers ignore bytes after the last field, bits they don't know, and actions they don't know.

### 12.1 What the host offers

The host sends `PowerCaps` after `ServerHello` and the other caps, and again whenever it changes, for example when
somebody changes a setting on the host. The latest one counts.

A host that first asks somebody there whether the viewer may control it (Linux with the desktop portal) sends none
until that is allowed, and does nothing of this section but `PrivacySwitch {0}`. An empty one would delete the
viewer's cards (§12.3). If the permission ends, an empty one follows, and what the host still answers says only "not
allowed" (status 1, `reason` 3).

- `actions`: one bit per action. `0` lock, `1` sleep, `2` sign out, `3` restart, `4` shut down. The number of the
  bit is also the `action` in the other messages. The host sets only bits that work there without a question at the
  computer. The exception is a Mac: macOS asks once, the first time a viewer wants to sign out, restart or shut
  down, whether Glide may do that. Until somebody allows it, the answer is status 4.
- `flags`: bit 0: the viewer can use the lock screen (§3.7), so it can unlock what it locked.
- `privacy`: bit 0: the host can hide its screen (§12.4). Bit 1: its own keyboard and mouse are ignored meanwhile.
  Bit 2: some parts of the system can still show on it. Bit 3: any use of its keyboard or mouse ends it.
  Bit 4: it locks itself when somebody there takes it back. Clear if the host can't lock itself, or knows that its
  user has no password. Bit 5: the host can't tell whether there is a password.
- A card is 12 bytes: `u8[6] mac`, `u8 kind` (0 unknown, 1 wired, 2 Wi-Fi), `u8 wake` (0 unknown, 1 the system says
  it can be woken through this card, 2 the system says that is off), `u8[4] ipv4` in network order. At most 4 cards,
  wired ones first. More than 4 is malformed. The host lists network cards that are up and have an IPv4 address, and
  leaves out tunnels as far as the system names them. Some others can be among them: virtual cards on Windows, bridges
  on Linux. Waking through a virtual card does nothing. A bridge often has the address of its real card.

### 12.2 Power commands

The viewer asks the person before sign out, restart and shut down, before lock if `flags` bit 0 is clear, and before
sleep if it couldn't wake the computer again from where it is now (§12.3). It sends one `PowerCommand`. The host answers each with a `PowerResult`:

| `status` | meaning |
|----|----|
| 0 | it does it now |
| 1 | not allowed: turned off on the host, or by the session's permissions |
| 2 | not possible on this computer |
| 3 | the system refused, or it failed |
| 4 | the system first wants permission for Glide, at the host |

- A `PowerResult` with status 0 goes out before the action starts. A later one for the same action with another
  status takes it back.
- A Mac or a Windows PC doesn't force apps to quit. An app with unsaved work can stop a sign-out, a restart or a
  shutdown. The session then simply goes on. On Linux, the system ends all programs without a question, and unsaved
  work can be lost. The viewer knows the host's system (§3.8) and says so when it asks.
- If its screen is hidden (§12.4), the host locks itself before it sleeps, signs out, restarts or shuts down, also if
  an app then stops that. Before sleep, it also ends the session itself.
- A command that still waits when the session ends isn't carried out. At most 16 wait; more are ignored.
- For 2 seconds after a `PowerCommand` that it accepted, the host answers another one with status 3.

What the viewer does when the connection ends within 10 minutes of status 0:

| action | then |
|----|----|
| restart | it waits and connects again by itself, for up to 10 minutes |
| sleep | it stays disconnected and offers to wake the computer |
| shut down, sign out | it stays disconnected |

### 12.3 Waking a computer

The viewer keeps the cards of the latest `PowerCaps` of an authenticated session under the same key as the pinned
host key (§2.3), and deletes them with it. An empty list deletes them. The host never sends cards in a relayed
session.

Their addresses have a second use: the viewer tries the ones in its own networks first when it connects
([The direct way comes first](WINDOWS_HOST.md#the-direct-way-comes-first)). A host whose power commands are turned
off sends no cards, and is then reached at the saved addresses only.

**When.** The viewer can wake a computer when it has cards for it, and one of the viewer's own networks contains the
address of one of them. A network with a prefix longer than 30 bits doesn't count. The person can ask for it in the
list of computers. The viewer also does it by itself when the person connects and nothing answers for 2 seconds, or
the network says that the computer can't be reached. A refused connection means that it is awake. The viewer never
wakes a computer by itself after a session was lost: somebody may just have put it to sleep.

**How.** The packet is six bytes `0xFF`, then the card's `mac` 16 times: 102 bytes. The viewer sends it over UDP to
port 9, from its address in that network, to the network's broadcast address and to `255.255.255.255`. It repeats
this every 5 seconds until the host answers, for up to 90 seconds. A `mac` that is all zeros or has the lowest bit
of its first byte set is never used.

These packets have no protection: everyone in the same network can wake a computer that allows it, with or without
Glide. Waking gives no access. The viewer then connects like always.

**When it can't work,** the viewer says why: a different network, only Wi-Fi, or switched off on that computer
(`wake` 2). It still tries with Wi-Fi and with `wake` 2, because the system's answer isn't always right.

### 12.4 Privacy screen

`PrivacySwitch {1}` makes the host's own displays black. The viewer still gets the normal picture, and its input
still works. The host sends `PrivacyState` each time the state changes, and when it refuses. A `PrivacySwitch` that
changes nothing gets no answer. The desktop behind the black is unlocked, so only the viewer who hid it gets it back
unlocked.

| `reason` | meaning |
|----|----|
| 0 | the viewer asked for it |
| 1 | somebody at the computer took it back, and it is locked now |
| 2 | it didn't work, or stopped working. If it was hidden before, the computer is locked now |
| 3 | not allowed: turned off on the host, or by the session's permissions |
| 4 | it ended, whatever the cause, and the computer isn't locked: it couldn't be, or somebody signed in before the black went. Its screens show the desktop. The viewer says so in a message that stays, and offers to lock it |
| 5 | the computer was locked: by the viewer, by itself, or because another viewer connected |
| 6 | nothing would lock the computer if Glide crashed there (see below). If it was hidden before, the computer is locked now |
| 7 | the host is set not to ask for a password after locking |
| 8 | refused: somebody at the computer took it back less than 10 minutes ago |

- **All displays or none.** The host covers every display, also one that is connected later. If it can't, it covers
  none and answers `{0, 2}`. On Linux, a display that is connected later ends it instead, and shows the desktop until the
  computer is locked.
- **Never a black picture for the viewer,** in none of its streams (§13). If the host can't keep the cover out of the
  captured picture, it ends the privacy screen.
- **There is always a way out at the computer,** and nothing in the session can turn it off. Where the host ignores
  its keyboard and mouse, the black screen says how: press Esc, or double-click; on Windows, Ctrl+Alt+Del as well.
  Input from the viewer never counts: the host marks it, or knows it by its process. Esc or a double-click from another
  program on the host does count, because a key remapper passes on what somebody pressed there.
  Where the host can't ignore them (`privacy` bit 3), any use of them is the way out. Such a host isn't told
  who used them. It asks the desktop whether it is done with the viewer's last input: whatever is used after that is
  used by somebody there, also between two key presses of the viewer. If the viewer hasn't paused for 1.2 seconds
  within the last 25, the host holds its input back for 2.6 seconds (at most 4) and listens then;
  it doesn't change its displays for the viewer during that, nor in the 3 seconds before. When that begins, the host
  lets go once of the keys that would repeat (not of Ctrl, Shift, Alt and the Windows key, nor of mouse buttons).
  From then on nothing of the viewer's input gets through, releases included, and choosing, opening and closing
  displays waits, too. Everything else goes on, and what waited arrives afterwards in its order. If
  the computer was locked in between, only releases still arrive. So somebody who presses a key every 2 seconds is
  noticed within 30 seconds, or a minute if the computer is very busy.
- **Secure screens (§10) change nothing here.** On the lock screen the privacy screen is over, as always. An
  administrator prompt shows above the black, and what the viewer does there isn't use of the computer.
- **Whoever takes it back is left alone.** For 10 minutes, the host refuses every viewer (`reason` 8). A viewer never
  asks for the privacy screen by itself, also not after an interruption.
- **Nothing in the session holds the way out up.** The host doesn't wait for the network there: a viewer that stops
  reading changes nothing.
- **Taking it back locks the computer first.** The host locks, waits until the lock screen hides the desktop, and
  only then takes the black away: a system can say that it is locked before it has drawn that (a Mac up to a second
  before). Where the host can't tell, it waits 1.5 seconds more, a Mac 2. If somebody signs in meanwhile, the black
  goes at once (`reason` 4). It tries to lock again after 1.5 and after 3 seconds, in another way if there is one.
  After 5 seconds the host takes the black away all the same, because the way out always works (`reason` 4 if the
  computer isn't locked then).
- **It is over when the black is really gone.** Only then does the host send `PrivacyState {0, …}`.
- **The end of the session does the same,** whatever ended it. The host first keeps the screen black for 10 seconds.
  If the same viewer is back by then, the new session has the privacy screen, and `PrivacyState {1, 0}` follows the
  `PowerCaps`. For any other session, also one of the same viewer without
  caps bit 25 or without `control`, the host locks the computer first, and only then captures or takes input.
- **`PrivacySwitch {0}` shows the desktop** without locking.
- **A locked computer has no privacy screen:** the lock protects the desktop, and whoever signs in at the computer
  must not find a black screen. The host ends it when the computer gets locked, and doesn't start it while it is.
  A screen saver that still ends without a password is no lock: the privacy screen goes on beneath it.
- **Glide quitting on the host** locks it, then shows the screen. A Mac that goes to sleep does the same first.
  **If Glide crashes,** the system takes the black away at once, because it belongs to the process. A second process
  that only waits for this then locks the computer. The desktop can be seen for a moment.
- **Without that second process, nothing is hidden** (`reason` 6). It first has to say, within 2 seconds, that it watches. If it ends
  while the screens are black, the host starts it again. If that fails, or the new one ends within 10 seconds, the
  host locks the computer and ends the privacy screen.
- **If Glide hangs,** the second process locks the computer, waits at most 5 seconds for that, and ends the process
  that draws the black. It does so when it hasn't heard from it for 10 seconds, or when the black isn't gone 3 seconds
  after it should be.
- **The viewer says what can go wrong before it starts,** and asks: with bit 2, that parts of the system can still
  show; without bit 4, that anyone at the computer can open the desktop; with bit 5, that this is so if there is no
  password. That sound still plays there is part of the same question.
- **A Mac that never asks for a password after locking** refuses (`reason` 7): Esc would open the desktop. If it asks
  only after a delay, the host waits until macOS says that the screen is locked, as always.

**What each system can do without a driver:**

| host | how | limits |
|----|----|----|
| Mac | a black window above everything, left out of the capture. An event tap ignores the Mac's own keyboard and mouse | the pointer stays visible. While a password field has the keyboard, macOS hides key presses from Glide: they reach that field, and only the double-click is a way out |
| Windows 10 (2004) and newer | a black window above everything, left out of the capture. Input hooks ignore the PC's own keyboard and mouse; using a touch screen or a pen takes it back, like Esc | Windows draws the Start menu, notifications, administrator prompts and its on-screen keyboard above every normal window: they can show (bit 2). While an app that runs as administrator is in front, Windows keeps the hooks from seeing the keys. Ctrl+Alt+Del always works, and takes it back. An administrator prompt doesn't |
| Linux with `wlr-gamma-control` and `ext-idle-notify` (Hyprland, Sway) | black color tables in the graphics card, which captures don't contain | ignoring the keyboard and mouse needs rights Glide doesn't have: any use is the way out (bit 3). A black color table can't show text. Locking needs a screen locker, such as hyprlock or swaylock |

Left out: older Windows, where the cover would also be black for the viewer; turning the monitor off through its cable,
because Windows then moves the windows and a crash leaves it off. GNOME, KDE and desktops that Glide reaches only
through the portal can't be covered safely, so there the host never sets `privacy` bit 0. Their power commands work like
elsewhere on Linux; GNOME and KDE lock themselves and need no screen locker.

### 12.5 Permissions and local switches

- A session without `control` (view only) gets no `PowerCaps`, and the host ignores `0xD1` and `0xD3` in it. The viewer
  sends neither, and drops a `PowerCaps` that comes anyway.
- host.json `"power": {"enabled": true}` allows the power commands, `"privacyScreen": {"enabled": true}` the privacy
  screen. Both are on by default, because a viewer with control can already do nearly the same with the mouse. They
  are also in the host's settings. With `power` off, the host sends no cards.
- Turning `privacyScreen` off on the host ends a privacy screen that is on, with `reason` 3. It locks the computer
  first, like taking it back.

### 12.6 Vectors

`docs/power-vectors.json`, written by `tools/glide_power.py`: every message, messages that must be refused, wake
packets, and which card is woken from which network. Rust and Swift check all of it.

## 13. Every display at once (v1.21)

§3.5 streams one display and lets the viewer switch. With this section a viewer gets several at the same
time, each in its own window, over the same connection. Sound, clipboard, files, keys and buttons stay what
they are: one of each per session. Why it is built this way:
[design/ALL_DISPLAYS.md](design/ALL_DISPLAYS.md).

**Capability.** ClientHello `codec_caps` bit **29** = `STREAMS`, which needs bit 13 too. A host that can do
it answers with `StreamCaps` after `ServerHello` and before the first `DisplayList`. A viewer sends the
messages below only after that, and a host drops them from a viewer without the bit. Without the bit, or with
a host that doesn't answer, nothing in a session changes. `0xE8`–`0xEF` are reserved for this section; `0xEE` and `0xEF` are unused.

| dir | type | name | payload |
|----|----|----|----|
| H→C | `0xE8` | StreamCaps | `u8 version` (= 1), `u8 max_streams` — how many extra streams the host sends at the same time (1–15) |
| C→H | `0xE9` | StreamOpen | `u8 stream`, `u32 display_id`, `u16 view_w`, `u16 view_h` |
| C→H | `0xEA` | StreamClose | `u8 stream` |
| H→C | `0xEB` | StreamState | `u8 stream`, `u8 state` (1 open, 0 closed), `u32 display_id`, `u8 reason` |
| both | `0xEC` | StreamData | `u8 stream`, then one whole message (type and payload) about that stream |
| C→H | `0xED` | StreamFocus | `u8 stream` — the display the user works on |

**Streams.** Stream **0** is the *main stream*: the video of §3, §3.5 and §9, whose messages never travel in
a `StreamData`. An *extra stream* has a number from 1 to 15 that the viewer picks. It shows one display from
its beginning to its end, and has its own `VideoConfig`, frame ids, encoder, decoder, canvas and UDP path.

- `StreamOpen` asks for an extra stream of `display_id` (an id from the latest `DisplayList`). `view_w` and
  `view_h` mean what they mean in `ClientHello`. The host answers with `StreamState` open, then sends the
  stream's `VideoConfig`, or with `StreamState` closed and a reason.
- Every `StreamOpen` gets exactly one `StreamState` closed in the end: as its refusal, as the answer to
  `StreamClose`, or because the host ended the stream. It is the last message about that stream. Until it
  arrives, the viewer doesn't use the number again, and drops what still comes for a stream it closed. A
  `StreamOpen` for a number in use is dropped. So is a `StreamClose` for one that isn't: it crossed the
  host's own closed.
- **A display is in at most one stream.** The main stream goes first: if it moves to a display that an extra
  stream shows (`SelectDisplay`, or the fallback when a display is unplugged), the host first closes that
  stream with reason 2.
- `StreamClose(0)` pauses the main stream: its window was closed, and others are still open. The session
  goes on, the host stops capturing for it and answers `StreamState(0, closed, 0, 0)`. `StreamOpen(0, 0,
  view_w, view_h)` lets it go on, with `StreamState` open, a `VideoConfig` and a keyframe. `SelectDisplay`
  before it picks the display. While it is paused, `streamed_id` in `DisplayList` is 0, it shows no display,
  and a `SelectDisplay` is answered when it goes on.

`StreamState.reason` (0 with state 1):

| value | meaning |
|----|----|
| 0 | the viewer closed it |
| 1 | the display isn't there, or not any more |
| 2 | another stream shows the display |
| 3 | the host's limits are reached (below) |
| 4 | the display can't be captured or encoded now |

A viewer treats any other reason as 4. After 1, the next `DisplayList` says what is there. After 4 it waits
at least 10 seconds before it asks for that display again.

**What travels in a StreamData.** Only what a display needs, and nothing that belongs to the session:

| dir | inner types |
|----|----|
| H→C | `0x03` VideoConfig, `0x04` SharpLayerConfig, `0x40` VideoFrame, `0x41` CursorPos, `0xB0` UdpOffer, `0xB2` VideoPath |
| C→H | `0x10` MouseMove, `0x15` ViewSize, `0x1B` Touch, `0x1C` Pen, `0x20` RequestKeyframe, `0xB1` UdpAnswer, `0xB3` UdpClose |

- The receiver checks this list before anything else looks at the message. It drops everything else: keys,
  buttons, clipboard, files, pairing, power, secure screens, types that don't exist yet, and another
  `StreamData`. A `StreamData` for stream 0 or for a stream that isn't open is dropped too.
- So a new message type can't get past a check by being wrapped. A type is added here only if its position
  belongs to one display; it then means a place on that stream's display.
- The messages mean for that stream what they mean for the main one, with the same limits and checks.
  `MouseMove`, `Touch` and `Pen` are input: they need a session with control ([ENTERPRISE.md](ENTERPRISE.md)
  §6.3), and are blocked with all other input (§3.7, §10.5).

**Input is one.** Held keys and buttons are one state for the session, whichever window they were pressed
in, and so are game controllers (§11), whose messages never travel in a `StreamData`. `ReleaseAll`, a viewer
that fell silent, and the end of the connection release all of it. While the host
shows a screen the viewer can't use (§3.7), the block holds for every display, and **no stream sends
pictures**: the extra streams stay open and go on with a keyframe. With §10, all of them are "normal video".

**UDP.** Each stream has a path of its own (§9): an own offer, keys, `conn_id`, epochs and rate. A lost
datagram or a path that failed on one stream doesn't touch the others. On that path the `VideoFrame`s are
what §9.3 says, without `StreamData` around them; `conn_id` tells the streams apart. A session through a
meeting point (§3.9) carries the path of the main stream only: a host offers no other there, a viewer
declines one, and the extra streams stay on TCP, inside the tunnel.

**Session-wide.** `SetMode` holds for every stream, a bitrate in it for each of them. `HostState`,
`CursorShape` and `CursorShapeRef` count for all. `FrameTiming` and `LatencyReport` are about the main
stream.

**A display that fits the viewer, or every display** (PC and Linux hosts, §3.3): one or the other, because the
arrangement of a desk with one monitor in another size isn't the user's any more. From the first `StreamOpen`
until no extra stream is open and the main one isn't paused, the display preference in force is `manual`. The host
gives the display its own mode back *before* it opens the first extra stream, and says so with `DisplayInfo` if the
session gets any. It answers a `SetDisplayPreference` that comes meanwhile the same way, and forgets it. Afterwards
the preference from before is in force again. A host that can't give the mode back now (a full-screen program runs),
or whose desktop doesn't answer within a second, opens the streams anyway. A viewer that is going to show every
display from the start sends its `ViewSize` without the screen's fields until it shows one display only, so that the
host doesn't fit one first. A Mac changes no other display for the viewer: there the preference goes on applying
to the main stream's display.

**Pointer.** A plain `MouseMove` is over the main stream's display, one in a `StreamData` over that
stream's. Buttons, wheel, relative motion and keys go wherever the pointer and the focus are, as always.
`MouseDelta` keeps the pointer in the display it is on. The host sends `CursorPos` for the stream whose
display the pointer is on, and a hidden one for the main stream if it is on none. The newest `CursorPos`
replaces every earlier one, whichever stream it was for. `CursorShape` is in encoded pixels of the stream it
is on.

**Touch and pen** (§3.10) work like `MouseMove`: plain for the main stream's display, in a `StreamData` for
another one. The ids of fingers, the limit of ten and the one pen count for the whole session.

- A finger stays with the stream in which it went down, also while it moves outside that display. What another
  stream says about that id is ignored.
- A pen that is in range in one stream has left all others. "Out of range" from a stream that it isn't in any
  more is ignored: it was overtaken.
- When a stream is closed or paused, or its display gets another place, size or mode, the host cancels the
  contacts of this stream and ends its pen. All others stay. `ReleaseAll`, and everything else that releases all
  input, ends them on every display.

While a button is held, a window system reports the pointer outside the window where the drag began. The
viewer sends the position in the window that is under it. Where it can't know that, it uses the *crossing
rule*, so that a drag goes on as on the real desk. Given the display `from`, a position normalized over it
(which may be outside 0..1), and the displays that have a stream:

1. inside `from` (0 ≤ x, y ≤ 1): it stays there; else
2. the position in desktop coordinates, `(X + x · width, Y + y · height)` with `from`'s entry in
   `DisplayList`: the first display in list order that has a stream and contains it (left and top edge
   included, right and bottom not), normalized over that one; else
3. `from`, with both coordinates clamped to 0..1.

**Full screen.** When every display is shown in full screen, the viewer puts them on its own monitors so
that neighbours stay neighbours (*arranging rule*). It numbers its monitors beginning with the one where the
user asked for full screen. As many displays as possible get a monitor of their own, in the way with the
smallest total cost:

1. Take the box around the displays that get a monitor, and the one around their monitors. `X`, `Y`, `W`,
   `H` = a box's place and size, `S` = its longer side. A rectangle's place in its box is `px = (2·(x − X) +
   w + S − W) · 500 / S` and `py = (2·(y − Y) + h + S − H) · 500 / S` (integer division).
2. A display on a monitor costs `|px − px'| + |py − py'|`, plus 300 if one is taller than wide and the other
   isn't.
3. Among equals, the way whose first display has the monitor with the lowest number wins, then the second,
   and so on; no monitor counts as the highest number.

Only the first 8 displays and monitors count. Displays without a monitor keep a normal window.

**Limits** (the host enforces them; a viewer only sees the results).

- At most `max_streams` extra streams. One more is refused with reason 3.
- A budget of pixels per second for all streams together, encoded width × height × frame rate. Glide's hosts
  take 2 000 000 000 with an encoder in the graphics card (four 4K displays at 60 fps), and 40 000 000 for
  each processor thread without one. The stream in use has no limit, and neither has a single one. The others
  share evenly, by pixels, what that leaves, as a lower frame rate, but get at least 15 fps each. A further
  stream is refused with reason 3 only if 15 fps for each of them, also for the one in use, are more than the
  budget.
- For each stream, `view_w` and `view_h` have the limits of `ViewSize`, and at most two encoded frames wait
  to be sent. On UDP, §9.8 limits what waits.

**When it gets tight** (host policy). The stream in the latest `StreamFocus` is the one in use; before one,
it is stream 0. If its frames wait for the network or the encoder, or its UDP bitrate was cut to under 60%
of its ceiling, the host halves the frame rate and the bitrate of the others, again every half second while
that lasts, down to an eighth, but at least 5 fps and 2 Mbps. After five calm seconds it goes back one step;
if that brings the shortage back at once, it waits twice as long before the next try, at most a minute.
Every stream only ever sends its latest picture.

Reference encodings and the two rules as vectors: `docs/stream-vectors.json`, written by
`tools/glide_streams.py --vectors`; checked by `glide_streams.py --selftest`, `glide-selftest` and `cargo
test`.

```
StreamCaps {max 7}                       e8 01 07
StreamOpen {1, display 5, 2560x1440}     e9 01 05000000 000a a005
StreamClose {1}                          ea 01
StreamState {1, open, display 5}         eb 01 01 05000000 00
StreamData {1, MouseMove 0.5, 0.25}      ec 01 10 0000003f 0000803e
StreamFocus {1}                          ed 01
```

## 14. Microphone (v1.25)

The microphone of the computer that somebody sits at, for programs on the one they control: calls, dictation.
Client → host. What it means for privacy is in [THREAT_MODEL.md](THREAT_MODEL.md), "Microphone"; which systems can take one, and
what the others would need, in [design/MICROPHONE.md](design/MICROPHONE.md).

| dir | type | name | payload |
|----|----|----|----|
| H→C | `0xE0` | SoundCaps | §3.2. Bit 1: this host takes a microphone |
| C→H | `0xE2` | MicConfig | the body of `AudioConfig`: `u8 codec` (2 Opus, 0 off), `u32 sample_rate` (48000), `u8 channels` (1), `u16 frame_samples` (960) |
| C→H | `0xE3` | MicFrame | the body of `AudioFrame`: `u32 seq`, `u64 capture_time_us` (the viewer's monotonic clock), one Opus packet |
| H→C | `0xE4` | MicState | `u8 state` (0 off, 1 on, 2 on and a program is recording), `u8 why` (with 0: 0 the viewer turned it off, 1 the host can't, 2 turned off at the host) |

`0xE5`–`0xE7` are reserved. These messages, like `AudioCodec` (`0xE1`), are about the whole session, which has one sound
and one microphone however many displays it shows: they never travel in a `StreamData` (§13), and never in a connection
for files only (§15.1), which ends when one comes.

1. The viewer sets `ClientHello.codec_caps` bit **27** (`MICROPHONE`) if it could send one. A host that takes
   microphones sends a viewer with bit 27 a `SoundCaps` with bit 1, after the other capability messages. It
   sends `SoundCaps` again when that changes; without the bit, a microphone that is on ends (`MicState` 0, why 1).
   A host that first asks somebody there whether the viewer may control it (Linux with the desktop portal) sets bit 1 only
   while that is allowed, and sends it then. Permission to watch isn't enough. Without it, the host drops every
   `MicFrame` and every `MicConfig` but "off", and sends no `MicState` but (0, why 0 or 1).
2. **Off in every new session.** The person at the viewer turns it on; then the viewer sends `MicConfig` with codec 2. It never
   does that by itself, neither after a reconnect nor because it was on the last time. It turns it off by itself when its computer is
   locked or can't say whether it is, when another user is at its screen, and after sleep; and when no `MicState` has
   answered after 10 s. It MAY do so when a host changes the state all the time.
   While normal input is blocked for a secure screen (§10.5), it sends no `MicFrame`, whatever the state, keeps its microphone
   closed, and lets nobody turn it on. What was on goes on after it.
3. The host adds a microphone to its system that programs can choose, and answers `MicState` 1, or 0 and why. The
   microphone exists only while it is on. A host MUST accept codec 2 as above, and refuses (0, why 1) every other format. It MAY
   refuse a viewer that turns it on and off all the time.
   It answers every `MicConfig`, also one that changes nothing, with the state as it is then; when several come quickly, one answer may
   stand for all. A viewer that turned it off and on again takes one (0, why 0) as the answer to "off".
   A viewer whose microphone is off sends codec 0 once more if the state is 1 or 2, unless its last `MicConfig` was "off" and has
   no answer yet: both sides may have changed it at the same time.
4. While any program records from it, the state is 2. The viewer sends `MicFrame`s **only in state 2**, and
   closes its own microphone in the others: nobody is listening. The host drops frames that arrive in another state.
5. `MicConfig` with codec 0, or the end of the connection, turns it off; the host removes the microphone at
   once. The host may end it at any time (`MicState` 0); the viewer then stops, and only a person turns it on again.
6. The viewer shows it from the click on, before any answer; the host while the state is 1 or 2. Both can turn it off. A sign that
   a user can close comes back when a program starts to record. A host that has no way to show it, with a way to turn it off, refuses
   (0, why 1), also when that way goes away later. A viewer that is also a host never sends the microphone that Glide added there.
7. Glide Cloud sessions have no microphone: the host never sends bit 1 there, and both sides drop `0xE2`–`0xE4`.
   A session that only views has none either.
8. After "off" the viewer hands no more frames to the network. Frames follow §3.2's rules for Opus (20 ms, constant bit rate, at most 1500 bytes, numbers, times). The host
   plays them out as viewers play sound, but at most 160 ms late. Malformed ones are dropped. Nothing is recorded.

Reference encodings (`docs/sound-vectors.json`):

```
MicConfig {Opus, 48000 Hz, 1 ch, 960}   e2 02 80bb0000 01 c003
MicConfig {off}                         e2 00 00000000 00 0000
MicFrame  {seq 1, t 20000 µs, f8 ff fe} e3 01000000 204e000000000000 f8fffe
MicState  {a program is recording}      e4 02 00
MicState  {turned off at the host}      e4 00 02
```

## 15. Looking through the host's files (v1.20)

A window on the viewer that shows the host's folders. Files go from there to the viewer and from the viewer into the
folder that is open. It works inside a session with the screen, or on a connection of its own without the screen.

**Offered** with `FileCaps` bit 5, on both kinds of connection. The host sets it only if the person there has left the
switch in Sharing on, the session may control the host (not view-only) and, with Glide Cloud, files may go in at
least one direction. Without the bit the viewer sends none of `0xF0`–`0xF5`, and the host answers none.

| type | name | dir | payload |
|----|----|----|----|
| `0xF0` | FolderOpen | C→H | `u32 request`, `u32 folder` (0 = the starting points), `u8 flags` (bit0 hidden files too) |
| `0xF1` | FolderListing | H→C | `u32 request`, `u8 status` (§6.5), `str detail`, `u8 more` (1 = another part follows), `u16 count`, then `count` × (`u32 id`, `u8 kind`, `u64 size`, `i64 mtime_ms`, `str name`) |
| `0xF2` | FilesGet | C→H | `u32 request`, `u16 count`, then `count` × `u32 id` |
| `0xF3` | FilesResult | H→C | `u32 request`, `u8 status`, `str detail`, `u32 id` (FilesGet: the transfer that follows; FolderNew: the new folder; else 0) |
| `0xF4` | FilesPut | C→H | `u32 request`, `u32 folder`, `u32 transfer_id` (the `FileOffer` with this id, which follows, goes into this folder) |
| `0xF5` | FolderNew | C→H | `u32 request`, `u32 folder`, `str name` |
| `0xF6` | FilesHello | C→H | `u16 version` (= 2), `u32 flags` (0), `str client_name` |

`request` is a number that the viewer picks; the answers repeat it. Invalid UTF-8 in a `str` is replaced, except in
`FilesHello`, which is read like `ClientHello`.

### 15.1 A connection for files only

1. The viewer sends `FilesHello` in the place of `ClientHello` (§2.4). It goes through **every** check that
   `ClientHello` goes through: pairing, view-only, PIN or lock, paused sharing, the organization's rules and the
   limits on attempts. An implementation uses one function for both, so that a later check can't be forgotten here.
2. The host answers with `ServerHello` with no display (width and height 0), then `FileCaps`. If it refuses, or
   `FileCaps` bit 5 wouldn't be set, it sends `FilesResult` with request 0, a status and a detail, and closes.
3. It starts no capture, sound, input or clipboard. A message other than Ping, `0x70`–`0x7F` and `0xF0`–`0xF5` ends
   the connection.
4. It is a session of its own: it doesn't end or replace the one that has the screen, and isn't ended by a new one. A
   host allows one for each viewer (a new one replaces the old one, once that has left, and only the newest waits for
   that) and four in all. A fifth gets
   AuthResult 5 (busy) in the place of `ServerHello`, and so does one while a managed session has the host. A managed
   session ends the connections that only are open, when it is accepted: they get `FilesResult` with request 0 and
   status 7. While one of them has a transfer, the managed session is refused as busy (ENTERPRISE.md §6.7). Transfers
   that wait for it to come back (§6.9) are apart from those of a session with a screen.
5. An older host accepts only `ClientHello` here and closes. It never starts its screen for such a connection. The
   viewer then says that Glide on the host needs an update, and doesn't try again by itself.
6. The viewer sends a Ping at least every 10 seconds. A host that hears nothing for 60 seconds ends the connection.
7. When the connection is ended on purpose (its person's Disconnect, or a managed session), the host sends
   `FilesResult` with request 0 and status 7 first. The viewer then doesn't connect again by itself, as it does after a
   lost connection. Whatever ends it on the host, the socket is shut within 2 seconds: a viewer that reads slowly, or
   nothing, can't stay longer.
8. Glide Cloud grants sessions with a screen only, so far: over the relay, a host refuses `FilesHello`. In a managed
   session the file window uses the session's own connection, within its permissions.

### 15.2 What the viewer can name

1. **Ids, never paths.** The host numbers what it lists, for this connection only. So the viewer can't name anything
   that the host didn't list. The host keeps at most 200,000 ids. When there are more, the oldest listings go, and
   an id from them gets status 11.
2. **Starting points:** home, Desktop, Documents, Downloads, and the drives (Windows) or volumes (Mac, Linux). None is
   on the network, or a link to something there.
3. **Checked again at every use:** the host opens what the id stands for without following a last link. It must be of the
   kind that was listed, still inside a starting point after all links are resolved, and not on a network file system.
   Glide's own folders with settings and keys are never listed and never sent, whatever leads to them: on Linux and the
   Mac a second path to the same folder (another mount) is recognized by the file system's number for it, and Windows
   says one path for all. A folder named `glide` that has files named like Glide's keys in it counts as one too: it can
   be in a snapshot, on a backup disk or in another system's home folder.
4. **Kinds:** 0 folder, 1 file, 2 link to a folder, 3 link to a file, 4 something else (shown, but nothing can be done
   with it; the same for a value that the viewer doesn't know), 5 starting point. A link can be opened if rule 3
   allows its target.

### 15.3 Listing

1. A listing never opens a file. What exists only in the cloud (OneDrive, iCloud) is shown and not downloaded; it is
   fetched only when somebody asks for that file.
2. Parts are at most 256 KB. The viewer sorts. A new `FolderOpen` ends the one that still runs.
3. After 100,000 entries the host stops with status 2. What it sent up to there counts. A viewer keeps no more than that
   of any host.
4. The viewer cleans each name (§6.3) when the listing arrives, and uses the cleaned one everywhere, so that its person
   sees the name that a download would have. (A starting point is never saved: only its control and format characters are
   replaced.)

### 15.4 Getting and putting files

1. **Getting:** the host answers with `FilesResult` 0 and the id of the transfer, and sends the normal `FileOffer`. From
   there §6 applies unchanged. The viewer accepts this offer without asking and saves the files into the folder that its
   person chose. Each thing has the name that the listing gave it (a link its own, not its target's), and the viewer
   refuses the whole offer if anything else is in it, a picked file more than once, or a folder where a file was picked:
   the chosen folder can be one where a file with the right name would be run. The offer can follow its answer at once,
   so a viewer handles both in the order in which they arrive. On a connection for files only it refuses every offer
   that it didn't ask for; in a session with a screen that goes where received files always go. The answer can take a
   while: it comes when the transfers before it are over. If something was left out (links, special files, folders that
   are never shown), `detail` says how much.
2. **Putting:** `FilesPut` first, then a `FileOffer` with that id. Names are cleaned (§6.3) and nothing is
   overwritten ("name (2)").
3. The host holds the target folder open from the check to the end, and works with that handle, not with the path
   again. Partial files are in the hidden `.glide-staging` folder inside the target, as for received files (§6.4), and
   get their real name only when they are complete and verified. So nothing is copied between drives, and the free space
   that counts is the target's. The staging folder must be the user's own, because others may write to the target.
   While a transfer runs, a list in Glide's own folder says which folders have one. After a crash, the next start goes
   through it and deletes the partial files of the process that crashed, and only those. The viewer does the same for
   the folders that its person chose.
4. The host checks the folder when the offer arrives. If it refuses, `FilesResult` has the status, and the answer to the
   offer has the same one. The files go nowhere else then.

### 15.5 Who may, and who sees it

1. While the host is locked, shows its sign-in screen or has another user at the screen, `0xF0`, `0xF2`, `0xF4` and `0xF5`
   get status 12. A host that can't tell counts as locked. Transfers that run are treated as §6 says.
2. Files turned off, or not allowed in that direction: status 1. The operating system says no: status 13.
3. The host shows its session sign for the whole time ("NAME is looking at files on this computer", with
   Disconnect). NAME is the one saved when the viewer was paired, not what it calls itself now. Every transfer is in the
   log, in Recent Transfers where the host has them, and in the audit of a managed session. A new folder is in the log.
4. The host tells its person about each new window with a notification that has Disconnect too, and says where the switch
   is. It doesn't when the same viewer is back within 5 minutes after its connection got lost (not closed in order).
   Files that arrive are told as well ("NAME put 3 files into Documents", with a way to see them), those that follow each
   other within a few seconds together, also when the rest of their transfer didn't come. When the window is closed, its
   notification stays as "NAME looked at files on this computer", without Disconnect. Each viewer is told about at most
   three times in 5 minutes, visits and files each, and then once for all others. Where the system shows no
   notifications, the sign has to be enough.
   The switch (host.json `files.folders`, on unless it was turned off) counts at once, also for a window that is open:
   its questions get status 1, and a connection for files only ends together with its transfers.
   (Windows: while a transfer waits for its viewer (§6.9), the target folder stays open for up to 30 minutes, so it can't be
   renamed or deleted. Found again by its name it could be another folder, which would then get the rest.)
5. A computer that is paired with control can put a file where the host's system starts programs from. It can do the
   same with the screen, but there it is easier to see. There is no list of forbidden folders, because it would only
   look safe: the sign and the log are what shows it.
6. A Mac asks its person before Glide may see some folders, and the look at the folder waits until they answer. Nothing
   else on the host waits for that. For each viewer one listing, one read of what it wants to get and one opening of a
   target folder run at a time, whatever happens to its connections: a further `FileOffer` gets status 4 meanwhile.
   `~/Library/Containers` and `~/Library/Group Containers` are listed with kind "other" and never opened, because macOS
   may ask about them each time. A folder that they are in is sent without them.

Vectors: `docs/file-transfer-vectors.json`, from FolderOpenStart to FilesHello.
