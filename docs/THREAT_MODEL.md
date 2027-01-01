# Threat model

This page says what Glide's security design protects, what it doesn't, and what it assumes. The
mechanism is specified in [`PROTOCOL.md`](PROTOCOL.md) §1–2; how to report a problem is in
[`SECURITY.md`](../SECURITY.md).

## Assets

- **Control of the Mac.** A session can type, click and paste, so a paired viewer can do anything
  the logged-in Mac user can do.
- **What the Mac shows and plays:** screen content and system audio.
- **What is said near the viewer,** while its microphone is on for the other computer.
- **Clipboards** on both machines, and **files** sent in either direction.
- **Identity keys.** Whoever holds one of these keys, plus the other side's pin, can impersonate
  that machine:
  - Mac host key: `~/Library/Application Support/Glide/host-key`, mode 0600 in a 0700 folder.
  - Windows viewer key: `identity.dpapi`, encrypted with DPAPI for the Windows user.
  - Windows host key (PC as host): `%APPDATA%\Glide\host-identity.dpapi`, DPAPI with its own
    extra entropy.
  - Mac viewer key (Mac as viewer): `viewer-key`, mode 0600.
  - Linux host and viewer keys: `host-identity.key` and `identity.key`, mode 0600.
- **Signing keys.** The second private key for each role is also a secret. Its name
  includes the SHA-256 hash of that role's public X25519 key in lowercase hex.
  Mac and Linux store `glide-mldsa65-host-<hash>.key` and `glide-mldsa65-viewer-<hash>.key`
  beside the corresponding keys above, mode 0600. Windows uses
  `glide-mldsa65-host-<hash>.dpapi` and `glide-mldsa65-viewer-<hash>.dpapi` with DPAPI.
  On iPhone and iPad, `glide-mldsa65-viewer-<hash>.key` is a Keychain account under
  `dev.getglide.ios.identity`.
- **Pairing lists:** the Mac host's `host.json` and the Windows host's `host.json`. The
  Windows file's integrity rests only on the `%APPDATA%` permissions: whoever can write it can
  add a viewer.

## Actors

| Actor | Can | Glide's answer |
|---|---|---|
| Passive observer on the network | See every byte | All traffic after the handshake is encrypted and authenticated (ChaCha20-Poly1305 with Noise XX keys, forward secret). See *What leaks* below |
| Active attacker on the network (spoofing, ARP poisoning, a rogue Wi-Fi AP) | Read, drop, change or inject traffic; impersonate either side | Mutual authentication against pinned static keys. A man in the middle can't complete a handshake with a paired peer. During pairing it has one chance in 10⁶ per attempt, and every failed attempt shows two different codes (§2.4) |
| Unpaired peer that can reach the port | Open TCP connections, send anything | Before authentication, [per-message limits](#session-handshake-revisions), a 5 s deadline, a cap on pending sessions (total and per address or /64; a pairing in progress, dialed and relay sessions are never evicted, and a rate-limited peer can't push anyone out), and a per-address backoff (1 s doubling to 60 s; a whole IPv6 /64 once 8 of its addresses fail within 10 minutes, except link-local addresses and ones that completed a session in the last 24 hours). Until authenticated: 64 KiB records. An unknown key is refused unless the user opened the pairing window *and* confirms the code on both screens |
| Paired viewer | Full control of the Mac (by design) | Can't go beyond the protocol: file names are sanitized, files land only in the download folder and never overwrite anything, clipboard and image sizes are capped, malformed messages are dropped |
| Compromised or malicious host | Send the viewer arbitrary video, cursor images, clipboard content, audio and files | Treated as untrusted input by the viewer: same size caps and name sanitizing, bounded caches; received files get Mark-of-the-Web (not on drives that can't store it, and a paste cancelled right after a file can leave that one without) and are never opened; files copied on the host reach the PC only when a program there reads them from the clipboard (a paste, or any local program that asks for the contents; nothing on the host's side can start it), with the same name rules, and a file whose SHA-256 doesn't match fails the paste; it can't make the viewer send input it didn't produce. It can still drop files into `Downloads\Glide` without a prompt (`file_receive`, on by default) and keep the viewer busy |
| Meeting point, if one is set, and whoever runs it or has its link | See both computers' internet addresses, when they are connected, and sizes and timing of what it carries; block or delay; invent or replay calls | It holds no key of either computer. Only a paired viewer's call opens, and inside runs the same handshake with pinned keys. See [below](#meeting-point) |
| Another local user on either machine | Read world-readable files, connect to local sockets | Key files and the host's control socket are owner-only (0600 / 0700, DPAPI on Windows) |
| Code running as the same user | Everything that user can do | Out of scope: it can read the key files, use the control socket, or simply replace the app |

## Session handshake revisions

Glide 1.1.1 uses revision 2. The following describes the **unreleased** revision 3
of the ordinary session handshake. Application messages still use protocol version 2.

- **What changes.** Revision 3 combines fresh X25519 and ML-KEM-768 secrets to protect
  session contents against passive recording and later decryption. This includes files,
  desktop records and the UDP media keys delivered inside the session. It applies in either
  connection direction, including the inner session over Away or a Cloud relay. It does
  nothing for past recordings, sessions with older software, traffic timing or packet sizes.
- **What stays classical.** Authentication still depends on the paired X25519 keys.
  Starting with the next version, two paired computers can exchange ML-DSA-65 proofs in
  ordinary revision 3 sessions. Each remembers the hash of the first valid signing key it
  sees for the other computer. This is preparation only. **It adds no protection yet.**
  Glide still allows a peer with just its paired X25519 key, even after learning a second
  key. A changed signing key or a bad signature does not bar the peer or replace the
  saved hash. Someone who can already pose as the other computer during that first
  exchange could have their own signing key remembered. See [§2.8](PROTOCOL.md#28-identity-proofs).
  Away discovery and its outer tunnel, Cloud control messages and the separate
  Secure Screens handshake do not gain
  independent post-quantum protection. Secure Screens records travel inside the session.
- **Negotiation.** The viewer offers both revisions. The host must select the highest
  supported revision in range. Revision 2 authenticates the original client preamble,
  including the offered range. Revision 3 binds the full offer and the host selection.
  Both check the selected revision inside the encrypted host response. A network
  intermediary can interrupt a connection. It cannot make two upgraded peers complete
  revision 2 by rewriting the offer. Failures never authorize a reduced offer. A genuine
  legacy peer with the pinned key can still use revision 2, including after a rollback.
- **Resource limits.** The trial message is 32 bytes. Only after admission and selection
  of revision 3 can the host read a 1,216-byte first message and the viewer read a
  1,235-byte second message. Check those exact lengths before allocating. Revision 2,
  the final message and the separate Secure Screens exchange retain the 1,024-byte cap.
  The extra round trip must fit the existing handshake deadline, including on a Mac
  host's preconnected reverse and bridge sockets, which retain ten seconds total. An unpaired peer can
  still cause a key encapsulation, so rate limits and concurrent handshake caps matter.
- **Evidence.** [FIPS 203](https://csrc.nist.gov/pubs/fips/203/final) specifies the KEM.
  [Noise HFS](https://github.com/noiseprotocol/noise_hfs_spec/blob/025f0f60cb3b94ad75b68e3a4158b9aac234f8cb/noise_hfs.md)
  is an unofficial extension. The wire format is fixed in [§1](PROTOCOL.md#1-handshake).
  Published primitive vectors and cross-language transcript checks test interoperability.
  They provide neither a proof of this composition nor an audit of its implementations.

## What pairing protects

Pairing pins each side's long-term public key once, after both users compare a 6-digit code
derived from the handshake (Short Authentication String). From then on:

- the viewer refuses a host whose key differs from the pin, **before** it sends its own identity
  (`HOST KEY CHANGED`);
- a pin stands for the computer, not for one address of it: at an address without a pin, the viewer accepts the key of
  a paired computer in its list, without a new code, and says which computer it is. Any other key needs the code, and an address with a pin still accepts only that key. Unpairing forgets the computer at
  all its addresses (PROTOCOL.md §2.3, rule 5);
- the host refuses a viewer whose key it hasn't pinned (AuthResult 1);
- nothing secret comes from a human: there's no password to guess, online or offline, and a
  recorded handshake gives an attacker nothing to work with.

The pairing commitment (§2.4) stops a man in the middle from grinding keys until both codes match.

Pairing works the same in both directions: Mac host with a Windows viewer, and Windows host
(`glide-host.exe`) with a Mac viewer. In the reverse direction, the Windows host asks in a
dialog, or on the console where the user types the code, which the host then compares itself.

**One paired computer in the place of another.** Whoever controls a computer that you have paired with, and the network
too, can let it answer at an address that you type for the first time and mean for another computer. No code is asked
then, because you have trusted that computer before. The line "This is Studio, already paired." shows the name that
you gave it, not one it sends. It can't take the place of a computer that you have already paired with at that
address. After an entry's address was edited, the computer it led to needs no code at the new one either. Once a different
computer has paired there, the first is forgotten, unless another entry is that computer. So the computers known everywhere are
the ones in the list, and unpairing or removing one ends that. A key without an entry counts at its own address only.

**Pairing races.** An attacker on the LAN can see that the window is open (msg2 says so) and can
ask to pair first. It can't pass the code comparison, but it could keep raising prompts whose
name mimics the real viewer, hoping the user clicks through. The hosts limit this:
- When a second device asks while one is pairing, both pairings stop, the window closes, and the
  host warns that two devices tried at once.
- A window allows 3 failed pairings, then closes.
- A pairing never completes after the window was closed, even if both users had confirmed.
- The viewer name is shown cleaned (control, bidi and format characters removed), in a field of
  its own, never inside the instruction text.
The user still has to compare the codes; that comparison is the defence.
What it can't stop is a user who confirms without comparing the codes. **The comparison is the
security step.** Decline any pairing prompt you didn't start.

## What pairing does not protect

- **A compromised endpoint.** If the Mac is compromised, the attacker sees and controls
  everything a viewer would, and can send the viewer hostile video, cursor images, clipboard data
  and files. If the PC is compromised, the attacker holds a paired viewer key: full control of
  the Mac. Pairing authenticates *machines*, not the person at them.
- **Files you copied and brought along into a session.** When you control a Windows or Linux PC, files copied on
  your own computer can be pasted on it (PROTOCOL.md §6.8). A compromised PC doesn't have to wait for a paste: it
  can read every copy that was announced to it. A copy is announced only while the session window has the
  keyboard. Files copied while another window is in front wait until you return to the session, and are
  never announced if something else was copied by then. Once a copy is announced, the PC can ask for its
  list until the clipboard changes, also while another window is in front. A copy that it has listed
  stays readable after the clipboard has changed, so that a running paste can finish. That ends with
  Cancel, when clipboard sync goes off, with the session, or once four newer copies were announced. The PC
  can't reach anything else on your computer. Every read is shown in the session with its size and a Cancel
  that holds until the next copy, and managed sessions record it. Turn off clipboard sync or file exchange on
  your computer before controlling a PC you don't trust.
- **The file window.** A computer paired with control can look through the folders of a computer that it may control, get files and
  put files there, also without its screen ([PROTOCOL.md §15](PROTOCOL.md)). That is no more than it can do with the
  keyboard, but it is less visible, and a file can be put where the system starts programs from. There is no list of
  forbidden folders, because it would only look safe. Instead that computer shows who has its files open, with Disconnect, notes
  every transfer in its log, shows a notification for each new window and for files that arrived (after three in 5 minutes, one for
  the others together), and has a switch that counts at once. Notifications can be off, or missing on a Linux desktop: then only the sign says it. Locked, it shows
  nothing.
  Glide's own keys and settings are never listed, sent or replaced. The other way round, a compromised PC can only fill
  the folder chosen on the viewer with what the viewer picked, under the names that were shown.
- **Files offered on Linux.** There, copied files of the other computer are paths in a read-only file system of
  Glide's under `$XDG_RUNTIME_DIR/glide`. The kernel lets only programs of the same user in, not even root. Any
  program of that user can read them while they are offered, as it could read the clipboard, and a clipboard
  manager that ignores the mark for secrets learns their names.
- **Files offered on a Mac.** There, copied files of the other computer are paths in a read-only file system that Glide
  serves over NFS on a Unix socket in a folder of the user's. It never listens on the network. Another account of the
  Mac gets nothing from it. Root may look up names that it knows already, because macOS mounts it as root, but gets no
  lists and no contents from Glide. What the user has just listed or read, macOS can show root from its own memory. If
  Glide crashes, the file system goes within about a minute, and nobody answers for it any more. Any program of the user can read the files while they are offered, as it could read the
  clipboard, and a clipboard manager that ignores the mark for promised files makes Glide fetch their names. macOS
  counts that file system as a network volume, and asks the person once whether Glide may read those. The permission is
  for all network volumes, macOS has none for a single one, but Glide reads only its own there: a paired computer that
  looks through this Mac's files never gets to a network volume (PROTOCOL.md §15.2). If the
  connection is lost, the names and sizes of what somebody pasted stay in memory for up to 2 minutes
  (PROTOCOL.md §6.9), on both sides.
- **What a clipboard history puts back.** What is copied on a locked computer isn't sent, also not after
  unlocking (PROTOCOL.md §5). If a clipboard manager there puts such an item on the clipboard again once
  the computer is unlocked, that is a new copy, and clipboard sync sends it.
- **What a program does with formatted text.** Glide takes apart the HTML and RTF of the other computer and writes
  anew only what it knows ([PROTOCOL.md §5.1](PROTOCOL.md)). Pictures and everything else that loads
  something, scripts, embedded objects, links to files and the address of the source page don't get through. Glide itself never displays it.
  Links to the web and to mail addresses stay, and a link can say one thing and lead to another, as in a mail. The program that you paste into
  reads the result with its own code. The marks of a password manager come from that program: if it copies a secret without a mark, the
  secret is sent like other text.
- **The typed clipboard.** The other computer can't start it, and gets only the text of that one click, also if a password
  manager marked it. But Glide can't see which field there takes the characters: they go to whatever has the
  keyboard, and a compromised computer can put anything there. A program that opens its own window in the middle gets the
  rest until the person stops it. Glide stops by itself when that computer shows a lock screen or an administrator prompt,
  as soon as its message says so: up to 20 characters or so may already be on their way.
- **A stolen key.** First unpair the affected device on every other computer that trusts
  it. That stops someone using a copy of its X25519 key from connecting as that device.
  A signing key alone grants no access. Removing the last pairing for a peer forgets its
  X25519 pin and the saved signing key hash. Pairing again also clears the old hash, so
  the next ordinary exchange can learn it again. Neither action replaces local keys.
  On a trusted desktop, quit Glide and stop its host, then delete the affected role's
  X25519 file and its matching signing key file listed under [Assets](#assets). Glide
  creates new keys the next time that role starts. Pair each computer that knew the old
  key again. On iPhone and iPad, Glide has no way to reset the device's Keychain keys.
- **Key material in memory.** The Rust clients wipe private keys, DH results, chaining keys and
  session keys when they are dropped (`zeroize`). The Mac's Swift code keeps keys in `Data`
  and CryptoKit types, which it can't reliably wipe: copies may linger in freed memory until
  reused. Reading them needs code running as the user (or root), which is already a
  compromised endpoint.
- **The person at the viewer.** A paired viewer is trusted to control the Mac. There is no
  per-session approval and no restricted (view-only) mode in LAN mode; managed mode has both
  ([below](#managed-mode-glide-cloud)).
- **Other programs on a Linux computer.** To show and control the screen, Glide uses what the desktop gives
  programs. On GNOME, every program the signed-in user runs outside a sandbox can use the same interfaces, with
  or without Glide. On KDE, a program needs a launcher entry that asks for them. Glide's entry asks for
  `/usr/bin/glide`, but every program outside a sandbox can install an entry of its own. Other programs may also be able
  to read the picture that the desktop hands to Glide. Neither lets another computer in: Glide listens only after the
  user turned it on (`glide host on`), and only paired computers can connect.
- **What somebody at a Linux computer sees and can do.** GNOME shows an orange button while a computer is connected.
  Pressing it ends the session, and nobody can connect until somebody at the computer allows it again or signs in
  again. KDE shows nothing. On KDE and Hyprland, a paired computer sees the lock screen and can type there.
- **A Linux computer that never locks.** GNOME ends screen sharing when it locks, so its owner may turn off
  the automatic lock or turn on automatic sign-in to reach it from away. Then anybody who stands in front of it
  can use it. Glide changes neither setting. While somebody is connected, it only keeps GNOME from locking
  because nobody is at the computer. That ends with the connection, with Glide itself, and 15 seconds after the
  last sign of life from the viewer. A lock that somebody asks for always works.
- **Denial of service** from the local network: anyone who can reach the port can keep it busy
  or reset connections. A paired peer can also overload the other side (for example a host
  flooding video reconfigurations); the caps above prevent crashes and unbounded memory from
  parsing, not every way to waste CPU.

- **Power commands and waking.** A paired viewer with control can lock, restart or shut down the host. It
  could do nearly the same with the mouse. The host can turn it off. The wake packet
  (Wake-on-LAN) has no protection by design: anyone in the same network who knows a card's address can wake
  the computer, with or without Glide. Waking gives no access: pairing and the lock screen still hold.
- **Hiding the host's screen:** see [Privacy screen](#privacy-screen).

### What leaks

- The plaintext preambles show that a connection is Glide and which versions it speaks.
- Noise XX reveals the **host's** public key (and so its fingerprint) to anyone who connects,
  and tells them whether the host's pairing window is open. The viewer's key is encrypted and
  is sent only after the host key matched its pin.
- A host tells its paired viewers the hardware and IP addresses of its network cards (at most four), inside the
  encrypted session and not in managed ones. The viewer keeps them until the pairing is removed.
- To take the direct way, a viewer connects to such an address if it lies in a network that the viewer is in, also
  while a VPN is on, and then around the VPN. In another network with the same address range, a stranger's computer
  can have that address. It sees that a Glide viewer tried, with one-time keys. It doesn't learn the viewer's name
  or key: they are sent only after the pinned key was proven.
- While the pairing window is open (two minutes at most), the host announces its name, port and local
  addresses to the local network (`_glide._tcp`), so anyone there can see that it waits to be paired. It
  announces no version and no key, and nothing at any other time. A viewer treats the names it finds as a
  hint for the address only: anyone in the network can announce any name, so what decides is still the
  six-digit code, compared on both screens.
- Record sizes and timing aren't hidden. An observer can tell when the screen changes, roughly
  how much, and **when keys are pressed** (each key event is its own small record). It can't
  tell which keys were pressed. Text typed on a phone's on-screen keyboard is sent as characters: there
  an observer can also tell how many bytes each piece has, so the length of a word that was swiped or
  suggested, and whether a single letter is a plain or an accented one.

## Trust in the network

Glide is built for a **trusted LAN**. The cryptography doesn't depend on the network, but the
exposure does: the host listens on all interfaces (TCP 7420 on the Mac, 7421 for the Windows
host), and its pre-auth defences limit load rather than prevent it. On Tailscale, `--tailscale-only`
(host.json `tailscale.bindOnly` on the Mac, `tailscaleOnly` on Windows) binds the host to its
Tailscale address only and listens on nothing while Tailscale is down ([TAILSCALE.md](TAILSCALE.md)). A viewer that is given an address without a port looks for Glide on the three ports it uses;
once paired, it goes only to the port it paired on, and the key decides there as always. Don't forward the port to the internet. To reach a computer remotely,
use a VPN (WireGuard, Tailscale and so on) and treat it as part of the LAN, or a [meeting point](#meeting-point).

## Dial-out mode (host → viewer)

Once the Mac host knows the Windows viewer's address (setup window, `glide-host --connect PC` or `connect` in
host.json), it dials the viewer. For a saved Mac, the viewer listens as well as dialing when
reverse connect is on (`accept_incoming`, off for new computers). Passing a Mac address directly to
`Glide.exe --viewer` enables both directions for that run unless you add `--no-listen`.
By default the Mac **keeps listening** too. To have nothing listening on the Mac (a Mac on a
locked-down segment), set `"listen": false` in host.json or pass `--no-listen`; the viewer's
counterpart is `"accept_incoming": false` / `--no-listen`. The cryptography is the same either
way: the viewer is still the Noise initiator, and pins still decide.

What changes is the exposure of the viewer:

- Anyone who can reach the viewer's port can start a handshake. The viewer answers only after
  admission control (`windows/src/peers.rs`): the `allowed_peers` IP/CIDR allowlist, or, if
  that's empty, the IP of the first host that completed an authenticated session (trust on first
  use); plus a per-address backoff.
- An unpaired viewer shows a pairing prompt to a Glide host that connects to it only during its
  15-minute inbound pairing window (from start, the setup dialog, *Forget host* or the tray's
  *Allow the Mac to pair*), and only if that host's pairing window is open. Cancel is the default
  button and confirming is possible only after 1 s, so a stray keystroke can't pair. Pair only
  while you are pairing your own Mac, and only if both screens show the same code.
- The trust-on-first-use IP may move: with a pinned host key, a connection from a new address must
  present that key before the viewer reveals anything, and only then replaces the pinned IP. List
  the Mac's address as a CIDR (or several entries) in `allowed_peers` to forbid that.
- Recommended: set `allowed_peers` to the Mac's address and add a Windows Firewall rule that
  admits only the Mac to `glide-client.exe`.

The host redials every 2 s (backing off to 60 s while it is refused), doesn't dial while a viewer
that dialed in is connected, and doesn't dial at all while it has no paired viewer and its pairing
window is closed. Its own dialed sessions never count against the inbound rate limiter. It sends nothing about
itself beyond what any host sends to a connecting viewer.

## Meeting point

With the link of a meeting point set, paired computers reach each other over the internet ([AWAY_PROTOCOL.md](AWAY_PROTOCOL.md); the full threat
model is in [design/AWAY.md](design/AWAY.md#threat-model)). Off until somebody sets a link. In short:

- **Trust stays with pairing.** The host dials out to the server and listens on nothing new. A call from anyone but a paired
  viewer can't be opened, so a stranger doesn't even reach Glide's handshake this way. Then the usual handshake runs, with the pinned keys. There is no
  pairing over this path.
- **The server is untrusted.** It can refuse, delay, or see what is listed under [What the server learns](design/AWAY.md#what-the-server-learns). It can't
  read, change or start a session, or use hosts to flood somebody else.
- **What gets worse:** a stolen paired viewer can now reach the host, and the files it may look through, from anywhere. *Remove* on the host ends that at once, and the host leaves a server that this viewer had given it.
- **Handing the link over** (PROTOCOL.md §3.9). A paired viewer can give a host that has no server its own. The host then says so on its screen until
  somebody has seen it, with a button to turn it off, and no viewer can turn it on again. Turning it off ends every session that came this way. A host limited to Tailscale or to one address takes none from
  others. A host's link counts only for that host, so a compromised host can't send your viewers elsewhere for other
  computers.
- **Managed computers** don't use one.

## Managed mode (Glide Cloud)

In managed mode ([ENTERPRISE.md](ENTERPRISE.md) §3) the organization's Glide Cloud tenant, not a
pairing code, decides which viewer key may reach which host, one session at a time. Each device
keeps its own X25519 key and registers only the public half at enrollment. For each session the
cloud sends the viewer the host's public key and the host the viewer's (a *session grant*), and
Noise XX runs end to end through a relay: the viewer refuses a host whose key isn't the granted
one, and the host refuses a viewer whose key isn't. Everything in *What pairing protects* about
records and keys still holds; what changes is who decides, and that every session passes through
a relay. Client↔cloud traffic is HTTPS/WSS (TLS 1.2+) validated against the OS trust store, but
Noise, not TLS, is what protects session contents.

| Actor | Can | Glide's answer |
|---|---|---|
| Org admin (console `owner` / `admin`) | Write policies, enroll and revoke devices, change org settings, so grant any org user (themselves included) a session to any org host | By design: the admin decides access. Every grant is audited before it is delivered; a policy with `approval: "required"` makes the person at the host accept each session (Decline is the default, 50 s timeout); the host shows a persistent "NAME (email) is connected" indicator and can end the session. A local `DisableLANMode` can only make a device stricter |
| Glide Cloud operator (runs the service, holds `OPERATOR_TOKEN` and the database) | Everything an org admin can, in any org; read and change the database, including the audit log; issue a new setup link | Same as for an admin: approval prompts and the connected indicator are enforced by the apps, not the cloud. It holds no device private keys, so it can't impersonate an enrolled device to another device or read sessions. The audit log is only as trustworthy as the operator: an organization that needs more should keep `approval: "required"` and export the log regularly |
| The relay (a Durable Object per session, or anyone who can observe or alter its traffic) | See, delay, drop, reorder or alter the bytes of a session | Records are authenticated end to end (ChaCha20-Poly1305, Noise XX keys): changes and reordering are detected and end the session. A relay acting as a peer fails the handshake: it holds neither granted key. See *What leaks to the relay* |
| Holder of a stolen device token (`gd_…`, stored next to the device key with the same protection: a 0600 file on the Mac, DPAPI on Windows) | Act as that device toward the cloud: connect its hub, receive its session offers (user names and emails, permissions), report audit events, read org settings | Can't complete a session without the device's private key: peers check the granted key. A viewer token alone can't request sessions: that needs a user token (`gu_…`) bound to that device, obtained only by an SSO sign-in. Revoking the device in the console closes its hub and relay sessions at once; tokens are stored hashed in the cloud |
| Another organization | Use the same Glide Cloud | Every row carries `org_id` and every query is scoped by it; grants and relay tickets name the session's devices |

### What leaks to the relay

The relay sees what a passive observer on the LAN sees in LAN mode (*What leaks* above), plus the
session's timing:

- the plaintext preambles: that it is Glide, and which protocol versions both sides speak;
- record sizes and timing in both directions: when the screen changes and roughly how much, and
  **when keys are pressed** (each key event is its own small record), not which keys;
- with USB redirection (once a Mac host offers it), when a redirected device is busy, and for a
  redirected keyboard, when its keys are pressed;
- both ends' IP addresses, as Cloudflare sees them.

It doesn't see the static keys (Noise XX encrypts both) or anything inside the records: screen,
input, clipboard, files, audio.

### What the cloud sees

Session **metadata**, not contents: which user (email, name, IdP groups) asked for which host from
which viewer, when, with which permissions, whether the host approved, how long the session lasted,
how many bytes went each way and who closed it; devices' names, platforms, OS and app versions,
tags, public keys, last-seen times, IP addresses and countries. Clients also report file transfers
(counts, sizes and, unless the org turns `audit_file_names` off, names) and clipboard use
(direction, kind, size; never contents). All of it is in the organization's audit log
([ENTERPRISE.md §9](ENTERPRISE.md#9-audit-log)).

## Security keys

Security-key forwarding lets a client on the host (`ssh`, later a browser) use a key plugged into
the viewer's PC ([SECURITY_KEYS.md](SECURITY_KEYS.md), wire format in
[PROTOCOL.md](PROTOCOL.md) §7). Both sides implement the ssh-agent kind (experimental,
SECURITY_KEYS.md §9 phase 5): the Windows viewer lends the PC's SSH agent and the Mac host serves
it on a local socket. Both sides' switches are off by default, nothing is forwarded unless both
are on, and neither side offers it in a Glide Cloud session yet. These are the rules every
implementation follows (SECURITY_KEYS.md §7 has the full model):

- **What changes.** The key never gives up its secrets, but **the host decides what gets
  signed**. A compromised host (malware running as the Mac user, or a replaced host process) could
  ask for a sign-in to one site while the user thinks they are signing in to another, probe which
  accounts the key holds with silent requests, register credentials, or try to reset or
  reconfigure the key. That is the main new risk.
- **What doesn't.** A compromised PC already has the key in its USB port: forwarding gives it
  nothing new. The network and the Glide Cloud relay see only message sizes and timing: the
  channels travel inside the end-to-end encrypted session. Another paired viewer can't use the
  key: requests go only to the viewer of the session that turned forwarding on.
- **Off unless the PC's user turns it on.** Both the host (host.json `securityKeys`) and the viewer
  (config `security_keys`) must allow it, and then the viewer's user switches it on for each
  session: every session starts with nothing enabled. A Glide Cloud grant allows nothing unless its
  `security_keys` permission says so, view only forces it off, and both apps enforce the grant on
  what they send and accept (PROTOCOL.md §7.7).
- **The PC confirms before the key sees anything.** The viewer shows a window of its own, outside the
  video, naming the host, the operation and what it can verify (the relying party, or the SSH
  destination's host key from `session-bind@openssh.com`, "unknown" when there is none). It
  decides from the request itself, never from what the host labels it. Allow once, or for that
  relying party for 5 minutes; silent requests are answered only inside such a window.
- **User presence stays physical.** The PC never synthesizes a touch.
- **No key management from the host.** The viewer passes only sign-in, registration and signing
  operations: reset, PIN changes, credential management and configuration (CTAP, PIV, agent
  `add`/`remove`/`lock`) are refused. They stay on the PC.
- **Visible and bounded.** A key icon in the connection bar while it is on and a toast per request;
  at most one pending confirmation, 10 per minute and 3 denials in a row before it turns itself off
  for the session; disconnecting cancels everything in flight. On the wire: at most 8 channels,
  16 KiB messages and a 256 KiB window per channel and direction (PROTOCOL.md §7.4–7.5), so a host
  can't make the viewer buffer without bound.
- **The Mac's agent socket** (`~/Library/Application Support/Glide/agent/agent.sock`, 0600 in a
  0700 folder) exists only while a session has the SSH agent switched on (a crash can leave the
  file behind until Glide starts again and removes it; nothing answers on it, and the setup
  lines' `Match exec` test skips it), and accepts only
  processes of the same user (kernel-checked peer credentials). Any of them can ask for a
  signature through it: same-user processes are inside the Mac's trust boundary, as with any SSH
  agent, and the PC's confirmation is what stands between them and the key. The client's process
  name and pid go to the PC as a label for its log only, never as proof. Glide doesn't set
  `SSH_AUTH_SOCK` for anyone: `ssh` uses the socket only where the user configured it.
- **Residual.** The dialog can only show what the request carries: for raw CTAP (design A) the
  relying-party id, while the page's origin can't be verified, and the dialog says so. A user who
  allows a relying party for 5 minutes allows it for whatever the host asks of it in that time.
  For SSH, the destination is only as good as the PC's agent's check of `session-bind`: the
  Windows OpenSSH agent verifies the server's signature (SECURITY_KEYS.md spike S4), and a login
  without a binding is shown as "unknown destination" with no 5-minute option. The viewer talks to
  whatever serves `\\.\pipe\openssh-ssh-agent`, as `ssh.exe` does, at identification level (the
  server can't act as the user); a process on the PC that took that name first is a compromised
  PC, out of scope above.

## USB redirection (PC side built, Mac host in progress)

USB redirection would let the viewer's user attach a whole USB device plugged into the PC to the
host for a session ([USB_REDIRECTION.md](USB_REDIRECTION.md), wire format in
[PROTOCOL.md](PROTOCOL.md) §8). Unlike security keys, nothing inside the device's traffic is
confirmed: the user's choice of the device is the consent. The PC's half ships in the Windows
viewer, experimental and off by default; the Mac's virtual USB controller needs an Apple
entitlement and isn't released yet. These are the rules both follow:

- **What the host gets: raw access to the chosen device, and nothing else.** A compromised host can
  send any request the device accepts, including resets and management (a YubiKey's OTP slots,
  OATH, PIV and OpenPGP can be wiped without a touch; FIDO sign-ins still need one) and firmware
  updates on devices that take them over USB. It can't list the PC's devices, ask for one, or keep
  one after a detach, an unplug or the end of the session. It can't exhaust usbipd, a SYSTEM
  service that queues every request and allocates its whole buffer at once: the viewer's gate tracks
  the requests it relays and keeps each device to 64 pending requests and 4 MiB of pending buffers,
  holding the next command back (the window then pushes back) rather than detaching. A submit an
  unlink cancelled keeps counting until usbipd has really let go of its buffer (usbipd-win frees it
  only when the transfer completes or the endpoint is aborted). The gate infers an abort from the
  unlinks it relays, and usbipd can lose a race that skips the abort, so a device's inferred aborts
  may release at most 16 MiB (1024 buffers) until a completed transfer on the endpoint confirms
  them. "Submit, unlink, repeat" is thus bounded at 20 MiB of usbipd's memory per device (16 MiB
  unconfirmed plus the 4 MiB limit), then the gate holds back and detaches after 10 s; it isn't
  zero. Port reset stays on the host's virtual controller, and so does the device's address (given
  in the controller's answer to DeviceCreate). SSH stays better served by agent forwarding,
  which confirms each signature.
- **What a viewer can now reach on the host.** A paired viewer could so far act only through
  Glide's messages, as the Mac user. A redirected device is parsed by the Mac's kernel USB stack
  and class drivers. So: off by default on the host (host.json `usb`), forced off by view only,
  only for a paired viewer or a grant that allows it, HID and smart cards only unless the Mac's
  user allows more. The viewer can fabricate any device, with any vendor and product ids, so ids
  allow nothing: the host decides by the descriptors. Ids still select drivers on macOS (a kext or
  dext can match by vendor and product whatever the class, the HID layer by `VendorID`), so the
  host refuses ids an installed driver matches that way and Apple's vendor id, and while a device
  is presented it looks every 2 s and detaches it if a driver outside HID and CCID (or from a
  bundle that isn't Apple's) binds to it, or if it can't confirm its drivers for 15 s; a driver
  installed since the host last read them (at most every 5 minutes) or matching on keys it doesn't
  read is caught only by that second check, once bound (up to 2 s later). It reads the device descriptor, every
  configuration (every interface and alternate setting) and each HID report descriptor before it
  presents the device, checks every later read of them (after a port reset, a full-length reread,
  another configuration or the other-speed one) before its USB stack sees it, and detaches the
  device if one is malformed (`bLength` under 2, past `wTotalLength`), over the caps (8
  configurations, 4 KiB per configuration or report descriptor, 32 interfaces per configuration),
  is a hub, a class v1 doesn't carry or has an isochronous endpoint, names a category it doesn't
  accept, or differs from the first full read.
- **Keyboards and pointers are their own category.** A real HID keyboard or pointer on the Mac
  types and clicks as hardware: outside Glide's input path (view only doesn't stop it) and past
  macOS's limits on synthetic input (the Accessibility permission, security prompts that ignore
  synthetic clicks). So the host's default `hid` category is an allowlist: HID interfaces whose
  report descriptors use only the FIDO page (0xF1D0) and vendor-defined pages, never a boot keyboard
  or mouse interface; any other usage page makes it `hid_input`.
  Keyboards and pointers (`hid_input`) sit behind a separate host switch, off by default, and a
  separate grant key. That includes a YubiKey's OTP interface, a boot keyboard: a default host
  refuses a YubiKey with OTP on, and the owner either turns that switch on or turns OTP off on the
  key (`ykman config usb --disable otp`).
- **usbipd on the PC has no authentication** and listens on every interface, and its installer
  allows the local subnet in. Glide adds an inbound block rule for usbipd's program before it binds
  any device, checks it (and that Windows Firewall is on) before every attach, warns in Settings and
  at launch whenever a device is bound and the rule isn't in effect (a bound device is exposed as
  long as it stays bound), connects only over loopback, and refuses to attach when it can't check.
  If WSL is installed, the user is told first that the rule stops `usbipd attach --wsl` and chooses
  between excluding WSL's current subnet and blocking it too. Residual (accepted): any local
  process, in any account on the PC, can import a shared device over loopback whenever Glide
  isn't holding it, for as long as it stays shared; that is usbipd's model, and a shared PC
  shouldn't bind devices. The viewer imports only from usbipd's own process (checked by process
  id), so another local program listening on usbipd's port doesn't get the device. Residual
  (accepted, remote): with *Keep WSL working*, the rule exempts WSL's subnet (at most a `/16`) by
  address. Glide checks all other active non-loopback IPv4 adapters against the exempt range and
  refuses to attach (and warns on shared devices, with Repair falling back to blocking everything)
  whenever a live overlap exists, whether WSL is running or stopped. While WSL is stopped with no
  active overlap, attaching isn't refused (WSL would lose usbipd each time it stopped), and while a
  device is shared the USB devices menu says so and offers Repair. *Block everything* avoids it
  ([USB_REDIRECTION.md §4.2](USB_REDIRECTION.md#42-on-the-pc-usbipd-and-its-port)).
- **Elevation on the PC** is one UAC prompt per device, for Glide's own `--usb-setup` step, which
  runs `usbipd.exe` by an absolute path only administrators control (HKLM, the Program Files known
  folder), with fixed arguments, and refuses when the file or its folders are writable by anyone
  else. What that prompt can and can't promise is in
  [Administrator approval on Windows](#administrator-approval-on-windows). Glide never bundles or
  downloads usbipd-win itself.
- **Bounded and checked on both sides.** At most 8 devices, 16 KiB messages, a 256 KiB window per
  device and direction, 1 MiB per transfer, no isochronous transfers; the viewer checks every USB/IP
  command before usbipd sees it (no request number already in use, no unlink of a request that isn't
  pending, the pending limits above), the host checks every reply against a pending request, and an
  unlink reply ends its request whatever its status (PROTOCOL.md §8.5).
- **Relay and cloud.** Device traffic is inside the end-to-end session: the relay sees sizes and
  timing, which for a redirected keyboard includes when keys are pressed. The grant's `usb`
  permission is default deny; clients report `session.usb` attach and detach events, never the
  traffic.

## Privacy screen

A viewer can make the host's own screens black (PROTOCOL.md §12.4). What it is for: people who pass by, or sit at the
host, don't see what the viewer does, and don't find an unlocked desktop afterwards. It is no protection from
somebody who prepares the computer, opens it up or runs programs on it.

- **The desktop behind it is unlocked.** The viewer can show it again without locking. The host locks first when
  somebody takes the screen back, another viewer connects, the switch in the host's settings is turned off or Glide
  quits. It also locks 10 seconds after the session ends unless the same viewer reconnects. Glide recognizes that
  viewer by its static key. Another viewer gets no picture and no input while Glide waits for the lock.
- **The system can report a lock before it draws the lock screen.** Glide keeps the screens black until the lock
  screen covers the desktop. On Hyprland it waits another 1.5 seconds after that, because hyprlock can fade in from a
  picture of the desktop. If it can't tell when the lock screen is there, as on Sway, it waits 1.5 seconds after the lock
  on Linux or 2 seconds on a Mac. All of this is within the 5 seconds below. On a Mac, a screen saver that still lets you back in without
  a password leaves the desktop hidden underneath.
- **The way out can't be taken away.** Input from the viewer never counts as the way out, and nothing the viewer
  sends, or doesn't read, can switch it off or hold it up. After somebody took the screen back, no viewer can hide it
  again for 10 minutes, and a viewer never does so by itself. A restart of Glide or of the computer, which a viewer may
  ask for, ends these 10 minutes. Glide waits at most 5 seconds for the lock screen so nobody is shut out of the
  computer. If locking failed, or somebody signed in before the black was gone, Glide tells a connected viewer that the
  computer isn't locked. It warns before the start if the host can't lock or
  if Glide can't tell whether the account has a password. A Mac set never to ask for a password after locking
  doesn't hide its screen at all. A grace period in hyprlock lets anyone in without a password while it lasts.
- **If Glide crashes** or is killed, the system takes the black away at once, because the windows (or the color tables) belong
  to the process. A small second process waits for exactly that and locks the computer. The desktop can be seen
  for a moment. On test machines with Windows, the lock came less than 0.1 seconds later. Without this second process
  nothing is hidden; if it ends, it is started again, or the computer is locked. If both processes are killed at the
  same time, nothing locks. That takes a program of the same user, which could unhide the desktop anyway.
- **If Glide hangs** while the screens are black, that second process locks the computer and then ends Glide's host,
  so nobody is left in front of a black screen. On Windows, the same happens if only the thread that draws the black and
  watches for the way out hangs.
- **What still shows:** on Windows the Start menu, notifications, administrator prompts and the on-screen keyboard;
  on a Mac the pointer. The viewer says so before it starts.
- **What still works at the host:** on Windows, the keyboard and mouse while a program that runs as administrator is
  in front, and Ctrl+Alt+Del, which takes the screen back; on a Mac, keys pressed while a password field has the keyboard go to that field; on Linux, keys and mouse
  always reach the desktop, but any use ends the privacy screen. While the viewer itself uses the mouse or keyboard,
  Linux doesn't say who it was: use at the computer counts when it comes after the desktop was done with the viewer's
  last input. If the viewer doesn't pause for 25 seconds, the host holds its input back for 2.6 seconds to find out, so
  a key pressed there every 2 seconds is noticed within 30 seconds, or a minute if the computer is very busy. A display that is
  connected on Linux while the others are black shows the desktop until the computer is locked. The
  other text consoles of a Linux computer (Ctrl+Alt+F2) aren't covered.
- **Programs that make key presses** (key remappers, macro tools): on a Mac and on Windows, keys that go through one
  reach the hidden desktop. Its Esc and its double-click are a way out like those of the keyboard and mouse. So a
  program that presses Esc by itself ends the privacy screen, and the computer locks.
- **Sound isn't hidden.** What plays through the host's speakers can be heard there, and Glide doesn't turn them down. The
  viewer says so before it starts. The viewer's microphone (below) doesn't come out of them, unless a program there plays it.
- **Never a trap for the viewer:** if the black would get into the captured picture, the host ends it.
- **An abusive viewer** could hide the screen to work unseen. It needs control, which already lets it do anything the user
  can. On a Mac or Windows PC the black screen says how to take it back. On Linux (Hyprland and Sway only) the
  screen can't show text. Any key or mouse movement there takes it back. The host can turn the feature off.
  An organization sees in its audit log when a power command was accepted, when the screens went black, and why that
  ended ([ENTERPRISE.md §9](ENTERPRISE.md)).

## Administrator approval on Windows

Glide runs as an ordinary user. Two things it offers need an administrator, one UAC prompt each.
Code running as the same user is out of scope above, but it shouldn't get administrator rights
because the user approved something of Glide's.

- **Firewall changes** (This computer → **Repair firewall…**, and repairing the USB rule) run no
  Glide code as administrator. Windows starts its own firewall object elevated (the COM elevation
  moniker for `HNetCfg.FwPolicy2`: `dllhost.exe` and `FirewallAPI.dll` in System32, from their
  registration in HKLM), the prompt names Windows Firewall, and the unelevated Glide asks that
  object for each change. Replacing `Glide.exe` or planting a library beside it gives an attacker
  no code in that process. What approving it grants is limited to changing firewall rules and
  settings: malware that has already taken over the running Glide could ask for other firewall
  changes with it, but can't run a program as administrator through it.
- **Sharing and unsharing a USB device** needs `usbipd.exe` as administrator. For this step Glide
  starts only `Glide\Glide.exe` under the Program Files known folder, with that installation as
  its working directory. The MSI's machine-wide `InstallDir` must agree. Before the prompt Glide
  checks the local drive, the path up to its root and all files and folders in the installation.
  It rejects reparse points, untrusted owners and permissions that let ordinary users replace the
  program or change its folder or contents. It holds the executable open without write or delete
  sharing through launch. The `--usb-setup` process checks its own path and the installation again
  before making changes. A missing or unverified MSI stops setup. The Store package never elevates.

  In that process, the libraries `Glide.exe` is linked to, and every library
  looked up by name once its own code runs, come from System32 only. Paths in firewall rules and
  services are expanded with the machine's environment variables only, never the user's.
  For the linked ones, `Glide.exe`'s own setting isn't enough: if one of Windows' libraries needs
  another of them and asks first, its search counts, which can start in the program's folder.
  `d3d11.dll` did that with `dxgi.dll` in about 1 start in 200, and `wtsapi32.dll` does it with
  `sspicli.dll` in every start. So Glide isn't linked to either and loads them when it needs them:
  for a graphics device, and to tell which secure screen is up. CI checks the released programs for this on Windows
  Server; Windows' libraries on other versions may need different ones, and aren't checked.
- **Limits of these checks.** They rely on administrators protecting the MSI installation.
  Windows releases are still [unsigned](CODE_SIGNING.md). A program already running as the user
  could show its own approval prompt, and Windows can't identify Glide's publisher yet.
  Some Windows libraries look in the program's folder for other libraries before Glide runs
  (`RTWorkQ.dll` and `umpdc.dll` on the Windows Server image used by CI). This is why Glide checks
  the installation folder and its contents before starting USB setup, even with a locked executable.
- **Unelevated, the protection is narrower.** All three programs (`Glide.exe`, `glide-client.exe`,
  `glide-host.exe`) load the libraries they are linked to from System32 only, as far as CI can
  check (above), and Glide loads the ones it asks for by name (`uxtheme.dll`, `d3d11.dll`,
  `wtsapi32.dll`) from there too. Windows components, drivers and shell
  extensions running inside an ordinary Glide process still follow Windows' default search for what
  they load by name, which includes Glide's folder. Such a library would run with the user's own
  rights, which its author had already.
- **[Secure Screens](WINDOWS_HOST.md#secure-screens)** requires a separate grant for each Mac
  and Windows account. Unlocking and administrator prompts have separate permissions. The
  ordinary host carries an inner connection to the broker. The broker checks the viewer,
  the service checks policy and account, and the helper checks the desktop and target window
  before sending input. Clipboard sync pauses across viewer sessions on the Mac while a
  protected screen is visible. Existing file transfers can continue.
  - Check the two words in the Mac's lock frame before entering credentials. A compromised Mac
    or an administrator controlling the PC can defeat this protection. A trusted viewer can
    misuse its grants. Windows account lockout rules still apply, even when Glide limits remote
    attempts. Treat an unconfirmed lock as an open session.
- **Setting up administrator prompts and the lock screen**
  ([design](design/SECURE_DESKTOP.md)) runs `glide-secure.exe --setup` elevated, by its full path in
  the machine's own Program Files folder. Only administrators can write there, so another program of
  the user's can't replace it.
  - **Residual: the prompt can be somebody else's.** Glide's programs aren't signed yet, so the prompt says
    "Unknown publisher". Malware can show a prompt of its own that looks the same, just when the user clicks
    *Set up…*, and whoever approves that one makes it an administrator. It may also be able to put its
    own program behind Glide's request, through what Windows keeps for each user about starting
    programs; that wasn't tested. It gains no more by that than with its own prompt. Signed
    releases make the difference visible, for those who read the name.
- **Always possible:** any program of the user's can show a UAC prompt of its own at any time. Read
  what the prompt names.

## Game controllers, touch and pen

They follow the same permission as keyboard and mouse: a view-only viewer sends none, and the host drops what comes
anyway. A paired viewer that may control the host gains nothing by them that it couldn't do with the mouse.

- **Linux: `/dev/uinput`.** Whoever can write to it can type and click as anybody at the computer, so only root
  can at first, and Glide's package doesn't change that. The command in
  [LINUX_HOST.md](LINUX_HOST.md#game-controllers-touch-and-pen) gives access to the person signed in at the screen.
  **Residual:** all programs of that person get it, not only Glide, so one that runs in a sandbox with access to
  devices, or that Wayland would keep from typing into other windows, can do that then. It is a choice, off by
  default, and the guide says what it means.
- **Another user at the screen.** A program keeps a device it has opened, even after the access was taken away. So
  Glide asks before every write who is at the screen, and writes nothing for anybody else, or if that can't be told.
  Between question and write there are microseconds in which the screen could change hands.
- **Windows: ViGEmBus** is a kernel driver without a maintainer. Glide doesn't install it, so the risk is there only
  where another program has brought it. Glide sends it fixed-size reports and takes back two motor strengths.
- **The viewer's side.** Controllers are read only while a session wants them, and nothing is sent while the window
  doesn't have the keyboard or the computer is locked. The host can only run a controller's motors, which stop after
  2 seconds without a new message.

## Microphone

The person at the viewer can let programs on the computer they control use their microphone (PROTOCOL.md §14).
The risk is that a paired host, or any program on it, listens without the person knowing.

- It is off in every new session and after every reconnect. Only a click at the viewer turns it on. The host can't, and
  a host that says it is on when it was never asked for is ignored.
- The viewer opens its microphone only while a program on the host records, and closes it when that ends, when either side turns
  it off and when the connection ends. It doesn't wait for the network to close it. After that nothing more is handed to the
  network; what was handed over before, at most a fraction of a second, can still arrive.
- It goes off by itself when the viewer's computer is locked, when another user is at its screen, after sleep, and when the host
  doesn't answer within 10 seconds. If Glide can't tell whether the computer is locked, that counts as locked. It doesn't come back by itself.
  Glide looks twice a second. An answer counts for 1.5 seconds: if the next one is late, nothing is sent until it is there.
- From the click on, a microphone in the viewer's bar says that it is on, red while a program records. It can't be hidden
  *there*, but the window can: minimized, covered or on another workspace, it is out of sight. While the device is open, macOS and Windows
  show their own signs. Linux desktops have none to rely on, so a Linux viewer shows a notification for as long.
- The notifications (that one, and the host's while the microphone is on there) have a **Turn off** button. Glide listens for
  the button only from the program that shows them. While another program takes that over, nothing is heard until the notification is there
  again. Without such a program, or if it has no buttons, there is no microphone. A
  desktop set to "do not disturb" may still hold a notification back, and Glide isn't told.
- **What it can't prevent:** while it is on, *every* program on the host can record, not only the one it was turned on for. A
  compromised host can lie about whether a program records, and can keep what it hears. The sign at the viewer shows when
  sound is sent, whatever the host says. How often a host may change it is limited.
- While a protected screen of a PC is shown, nothing is sent and the microphone is closed.
- **A third computer.** A Linux computer that takes a microphone can be a viewer at the same time. It never lends another computer
  the microphone that Glide added to it, even if that is the one its desktop has chosen. A program there that passes sound on under another
  name can't be recognized.
- Voice packets always have the same size. With a variable size, their lengths would tell somebody who watches the encrypted
  connection something about what is said. That somebody is speaking at all isn't visible either; that the microphone is
  on may be.
- macOS and Windows also ask for, or offer, their own permission for the app.
- Glide Cloud sessions and view-only sessions have no microphone. On a Linux host that asks somebody there first, the
  microphone needs the permission to control: until then it isn't offered, and it ends when the permission does.

## Updates

Glide can replace itself with a new version ([design](design/UPDATES.md), with the full list of threats). What that
rests on:

- **Two keys of the project, built into the app.** A Glide without both of them asks nobody anything, installs
  nothing and leaves alone what looks like an unfinished update. The list of a release is signed with one of them, and names
  the version and every file with size and SHA-256. Glide checks the signature before it reads anything else. On
  the Mac the new app must also have the signature of the running one.
- **On Windows the update key alone decides.** The Windows files have no signature of their own yet. Whoever has
  the key and can also publish a release, or stands between a computer and GitHub, can install programs on it with
  the user's rights. So the key belongs on a computer of the maintainer's own, with a password, and not on GitHub
  or a server ([RELEASING.md](RELEASING.md#the-update-key)).
- **The second key takes the first one out of use.** Once a computer has seen a list signed with the spare key, it
  never again takes one from the key before it. It notes that in two places, its settings and the registry or the Mac's
  preferences, so that a lost or old settings file doesn't bring the first key back. That is how a stolen key or a list signed by mistake is put right.
- **Never backwards.** Glide installs only something newer than itself, and refuses a list that is behind the newest
  one it has seen from the same key, or that is dated more than two days ahead of the computer's clock. When a new
  version doesn't run well, only the version it replaced comes back, and only if nobody has installed another one
  meanwhile. Somebody who can stand between a computer and GitHub in spite of TLS can still hide a new version,
  for up to a year.
- **A paired viewer can start an update, not choose what is installed.** It sends no file, address or version. It
  could control the computer anyway. Asking often costs the computer nothing: for a minute the answer is the same,
  a version that didn't run well isn't tried again for a viewer within a day, and an update that somebody at the
  computer cancelled not within an hour.
- **No administrator rights.** Glide updates itself only in a folder that the user can write to, and the helper
  refuses to run as administrator. Any program of the user's can change such a folder, with or without updates.
- **Test builds take other keys.** The code for that isn't in a normal build, and the release workflow refuses to
  publish a program that has it (`windows/tests/release-files.ps1`). The Mac app has no such way in.

## Untrusted input, by side

- **Host** (from any peer): [bounded handshake messages](#session-handshake-revisions), records (≤ 64 KiB until
  authenticated, ≤ 32 MiB after), input events (non-finite or absurd coordinates and wheel
  deltas are dropped; at most 10 fingers, one pen and 16 controllers, whose messages have fixed sizes),
  extra displays (a limit on their number and pixels per second; a wrapped message is taken only from a
  short list, PROTOCOL.md §13), clipboard (≤ 16 MiB, PNG header checked before decoding, ≤ 64 Mpx; HTML and RTF ≤ 4 MiB each,
  taken apart and written anew from a list of what is allowed, nesting and work bounded, fuzzed), file
  offers (names per §6.3, ≤ 8 GiB and 10 000 files by default, never overwriting, quarantined). On Linux:
  microphone packets, only while it is on (Opus as for viewers, below; at most 160 ms kept, never recorded).
  With USB redirection: USB/IP replies (each matched to a pending request, IN data at
  most the request's length) and the descriptors a redirected device returns (device,
  configurations, other-speed configurations, HID report descriptors; parsed and checked on every
  read before macOS's USB stack sees them, PROTOCOL.md §8.5), and then whatever the allowed
  classes' drivers parse.
- **Viewer** (from the host): the same record, clipboard and file rules (PNG decoding also skips
  colour-profile and text chunks), plus video bitstreams (passed to the Windows Media Foundation
  decoder), cursor images (at most 256×256, cache bounded), audio (format checked, and how often it changes limited; Opus packets at most 1500 bytes and exactly 20 ms, decoded by macOS on a
  Mac, and on Windows and Linux by `opus-pure`: libopus ported to Rust. Most of it is safe Rust, but in more than a hundred places it has
  `unsafe` code, also in what decodes. So its version is pinned, changes are read before an update, damaged packets are part of the tests,
  and a panic in it costs one packet, not the session) and display
  lists (bounded), and security-key channels (16 KiB messages, a 256 KiB window per channel, 8
  channels; the stream is filtered before it reaches the agent or a key; ssh-agent requests at
  most 64 KiB, the agent's answers at most 256 KiB, one request in flight per channel). Once USB
  redirection is built: USB/IP commands (submit and unlink only, for the attached device, 1 MiB per
  transfer, no isochronous, request numbers checked, at most 64 requests and 4 MiB pending per
  device), checked before usbipd sees them; and usbipd's own replies, parsed to track what is
  pending. The video decoder is the largest parsing surface that Glide
  doesn't control. Its exposure is limited to a host the viewer has paired with.

- **Both, with a meeting point set:** what the server sends (WebSocket messages over HTTPS, with a limit), answers of STUN servers, rings, and tunnel
  packets from the internet. Nothing in a ring or a tunnel packet is read before its tag has been checked, and every
  buffer has a limit (AWAY_PROTOCOL.md).
- **Both** (from GitHub): the update list (≤ 64 KiB, nothing but its first line is read before the signature is
  checked) and the download (≤ 200 MiB, unpacked only after its size and hash were checked).

Both sides' decoders are fuzzed in CI: `cargo test` (`windows/src/fuzz_tests.rs`) and
`glide-selftest` (`FuzzTests.swift`) mutate every message in the test vectors with fixed seeds.
