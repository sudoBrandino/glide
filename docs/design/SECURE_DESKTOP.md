# Design: administrator prompts and the lock screen on a controlled PC

Status: **proposed, not built.** Step 1 (the viewer says what the PC is showing, PROTOCOL.md §3.7) is
separate. Points marked *(to verify)* are assumptions that stage 0 checks before anything is built on
them.

## Summary

Windows shows administrator (UAC) prompts and the lock and sign-in screens on the *secure desktop*.
Only software running as SYSTEM can capture it or type there, so Glide needs a privileged part.

**The main risk is on the PC itself.** Suppose a SYSTEM service took clicks from Glide's ordinary
process. Every program of the same user can write into that process, replace it in a per-user
install, or read its keys and pairings. Any of them could then open an administrator prompt and
press Yes. The service would be a standing way around UAC.

**So the ordinary Glide process is never trusted.** The proposal:

1. The Mac has its own encrypted connection to a small protected part of Glide on the PC, inside the
   normal session. The ordinary process passes its bytes along and can't read, change or forge them.
2. That part has its own key and its own list of allowed Macs. Only an administrator can change them.
3. It is split in two. A **broker** without privileges talks to the Mac. A **SYSTEM service** never
   sees network data and only accepts a handful of fixed-size commands from the broker.
4. It comes only with the MSI, in Program Files. It is off by default and is allowed per Mac and per
   Windows account, by an administrator sitting at the PC.

A Mac that may answer administrator prompts is in effect an administrator of the PC. The UI and the
threat model say so in those words.

## Scope

| Situation | First version | Later |
|---|---|---|
| Administrator prompt on the secure desktop, user signed in | yes | |
| Lock screen of the streamed user's own session | yes | |
| Ctrl+Alt+Del where the lock screen asks for it | if Windows' policy allows it | |
| Glide Cloud sessions | no | stage 4 |
| Nobody signed in (after a restart or signing out) | no | own design |
| Windows of elevated programs on the normal desktop | no | own design |
| Prompts on the normal desktop (secure desktop turned off) | no | no |
| Another account's session | **never** | **never** |
| A session used over Microsoft Remote Desktop | no | no |

## Security requirements

- **R1.** A program running as the user gains nothing from this feature: no input to a secure screen,
  no picture of one, no change to who is allowed.
- **R2.** A paired computer that wasn't allowed gains nothing.
- **R3.** Another account's session is never shown or controlled. With `HostState.screen` 4, `access`
  is always 0. A paired computer is trusted by this user, not by the other people on the PC.
- **R4.** No network data is parsed as SYSTEM.
- **R5.** Everything privileged loads only from folders that only administrators can write.
- **R6.** Anything unknown is refused: another program on the secure desktop, another session state, a
  version mismatch.
- **R7.** Turning it off needs no administrator. Turning it on, or allowing another Mac, always does.
- **R8.** View-only sessions never get input or a picture here.

## Parts

```
 Mac viewer
   │  Glide session (as today)
   ▼
 Glide.exe --host-agent     the user, medium integrity      NOT trusted: passes sealed bytes on
   │  pipe A: Open / Data / Close
   ▼
 GlideSecureBroker          service, own account, no        ends the Mac's inner connection, holds
   │                        privileges, session 0           its key, encodes the picture
   │  pipe B: fixed-size commands      ▲ shared memory: pixels, read only
   ▼                                   │
 GlideSecure                service, SYSTEM, session 0      checks every rule itself, starts and
   │                                                        stops the helper
   ▼
 helper                     SYSTEM, in the user's session,  copies the screen, sends input
                            only while a secure screen is up
```

All three privileged roles are one new program, `glide-secure.exe`. It contains no network, clipboard,
file or cloud code.

**Agent.** Notices the secure desktop (as in step 1) and offers the Mac the inner connection. It can
drop or delay bytes, so malware can block the feature. It can't abuse it.

**Broker.** Runs as its own service account (`NT SERVICE\GlideSecureBroker`) with a write-restricted
token and no privileges. It ends the inner connection, checks the Mac against the allowed list, and
turns pixels into H.264 with Windows' software encoder *(to verify in this account)*.

**Service.** Accepts connections from the broker only. It reads the policy and permissions from the
registry itself instead of taking the broker's word. It checks the session, starts the helper, and
stops it when the secure screen goes away, the session changes or the broker goes quiet. While no
allowed Mac is at a secure screen, no Glide process runs as SYSTEM in the user's session.

**Helper.** Started on `winsta0\Winlogon` with every privilege removed from its token *(to verify)*.
It copies the screen with GDI at a low rate rather than Desktop Duplication, so no graphics driver
loads into a SYSTEM process. A prompt or lock screen barely moves. *(GDI on this desktop, and colours
with HDR on: to verify. Desktop Duplication, which Microsoft documents for this, is the fallback.)*

### What runs with which risk

| Taken over | Gives an attacker |
|---|---|
| Agent, or anything else running as the user | nothing here beyond blocking it (R1) |
| Broker | what the allowed Mac could do: answer prompts, so in effect administrator |
| Service or helper | SYSTEM |
| An allowed Mac | administrator of this PC |

The broker is therefore part of what must be right, although it has no privileges itself. Its input
is one Noise handshake and a short list of fixed-size messages. They are written in Rust and fuzzed
like the rest.

## The inner connection

New capability bit 22 and message types `0xC0–0xCF`: `SecureOpen`, `SecureData` and `SecureClose`.
To everything but the Mac and the broker they are opaque. The exact format comes with stage 1, for
review, in PROTOCOL.md with test vectors.

- The same Noise XX handshake and 6-digit code as normal pairing, with a different prologue, so
  messages from one can't be used in the other. The broker's key is separate from the PC's normal
  Glide key, which programs of the user can read.
- The Mac stores the broker's key next to the PC's. If it changes, the Mac refuses and says so.
- Broker → Mac: which screen it is and what is allowed, video configuration, video frames, end.
- Mac → broker: key, pointer, button, wheel, release all, Ctrl+Alt+Del, "this picture was shown",
  keyframe request. No text, no names, no lengths chosen by the sender.
- A password typed on the Mac for a prompt or the lock screen passes the user's programs encrypted.

**The picture goes the same way.** If the ordinary process sent it, malware could show a harmless
prompt over a real one. The Mac draws a frame with a lock symbol, outside the picture, only for
pictures from the inner connection. For a PC with a stored broker key, `access` in `HostState` counts
for screens 1–3 only while that connection is up.

**A click meant for something else must not approve a prompt.** Each prompt gets a number:
- Every input message carries the number of the prompt it was meant for. Others are dropped.
- Input counts only after the Mac confirmed showing that prompt's picture, and 500 ms after the
  broker sent it.
- Keys and buttons held from before don't count (the gate from step 1).
- A new prompt, or another program coming to the front, starts a new number.

## What the service checks

On its own, before it starts the helper and again for each input event:

1. The machine policy doesn't forbid the feature.
2. The session is the one at the PC's own screen, and is active.
3. It belongs to the Windows account for which this Mac was allowed.
4. The desktop is `Winlogon`.
5. The program in front is `consent.exe` or `LogonUI.exe`, from `System32`, running as SYSTEM in that
   session. The first needs the permission "administrator prompts", the second "lock screen".
   Anything else gets neither picture nor input (R6).

A window can still change between check 5 and the input reaching it. Prompt numbers and the 500 ms
make that hard to use, but don't exclude it.

**Between processes:**
- Pipe A accepts local signed-in users only, rejects remote clients, limits size and rate, and allows
  one connection per session. Its session comes from Windows, not from the message.
- Pipe B accepts the broker's service account only. The broker also checks that the other end is the
  process of the `GlideSecure` service.
- Shared memory has no name. The service hands its handle to the two processes that need it. TightVNC
  had a flaw of exactly this kind: a named mapping that any user could open
  ([CVE-2026-107612](https://www.sentinelone.com/vulnerability-database/cve-2026-107612/)).

**Other accounts (R3).** The service never starts a helper in another session, also not at the sign-in
screen that *Switch user* leaves. A session change ends the helper first and is reported afterwards.
One case remains: at the lock screen of the streamed session, somebody at the PC can start signing in
to another account. Until Windows switches, the Mac sees the name chosen and dots for the password.
The notice on the PC's screen (below) is there for that person. *(What Windows shows at which moment:
to verify on a real PC.)*

## Consent

Two permissions, for each Mac and each Windows account, both off:

- **Answer administrator prompts**
- **Use the lock screen.** The password or PIN is still needed. This doesn't include the first.

**Turning it on**, at the PC: *This computer → Administrator prompts and lock screen → Set up…*
Windows asks for an administrator. Then a window of `glide-secure.exe` opens. The ordinary Glide and
any Mac controlling the PC can't click in it, because Windows blocks input from normal programs to
elevated ones. It shows the Mac's name, the two choices and the 6-digit code to compare:

> **Let "Studio Mac" answer administrator prompts on this PC?**
> Whoever uses that Mac can then install software and change anything on this PC. That makes them an
> administrator of this PC.

The first Mac can therefore only be allowed by someone at the PC. A Mac that may answer prompts could
allow others later, as any administrator could.

**While it is used**, the helper shows a line at the top of the secure screen: "*Studio Mac* is
controlling this screen through Glide". It doesn't take clicks. *This computer* lists the allowed Macs
and when each was last used.

**Turning it off** takes one click and no administrator: for one Mac, or altogether (R7). Uninstalling
Glide removes the services, key and list.

**After a remote unlock**, the PC locks again when the session ends or the connection is lost, so it
isn't left open in an empty room. This is always on, with a short wait for reconnects.

## Installing and updating

| Install | Gets it? | Why |
|---|---|---|
| **MSI** (`C:\Program Files\Glide`) | yes, as a feature that is off unless chosen | everything it loads is writable by administrators only |
| **Per-user** (`%LOCALAPPDATA%\Glide`) | no; the button explains and links to the MSI | see below |
| **Microsoft Store** | no; the button explains | a SYSTEM service in a package needs restricted capabilities that Microsoft approves case by case, and our listing says Glide installs no services |

**Why not from the per-user install:** Glide would have to download an installer and start it as
administrator. Our Windows files aren't signed, so the prompt says "Unknown publisher" whether the
file is ours or was swapped a moment before. For a firewall rule that is a known, small gap. For a
SYSTEM service it is too much. Someone who downloads the MSI themselves can check it first
([CODE_SIGNING.md](../CODE_SIGNING.md)). Once releases are signed, a one-click setup can come back.

- The MSI uses Windows Installer's own service tables and no custom actions for this part.
- **Updates** come only with a new MSI. The services never download or replace anything. The MSI
  already refuses to go back to an older version.
- Agent and service compare versions. If they don't fit, the feature is off and *This computer* says
  why (R6).
- The key and list are under `HKLM\SOFTWARE\Glide\SecureScreens`, where only administrators can write.
  The key is readable by the broker, SYSTEM and administrators. Not in `%ProgramData%`: there any user
  can create a folder before the installer does.
- Libraries come from System32 only, with the checks CI already runs for `Glide.exe`.
- **Not signed** also means that Windows and antivirus programs may warn about an unknown program that
  runs as a service. The release notes have to say so.

## Glide Cloud and organizations

- **Forbid:** a new machine policy `SecureScreens` (`HKLM\SOFTWARE\Policies\Glide`, in the ADMX).
  `0` turns it off for every session, also direct ones. The service reads it itself. If the PC is
  managed (`CloudURL` in the same place), it stays off until the policy is `1`.
- **Cloud sessions get no access in the first version.** The PC learns from the cloud who may connect,
  through the ordinary process, and that isn't trusted here. Stage 4 needs session grants signed by
  the cloud, checked by the broker against a key that an administrator put in the machine policy.
- **Allowing it then:** a new permission `secure_screens: {"prompts": false, "lock": false}`, with the
  rules `security_keys` has: only `true` allows, an organization setting caps it, a request can never
  raise it, and `control: false` turns it off.
- **View only:** the inner connection isn't opened at all (R8).
- **Record:** the service writes to the Windows event log which Mac opened which kind of screen, when,
  for how long, and whether it sent input. The user's programs can't change those entries. Never what
  the screen showed or what was typed. In stage 4 the agent also reports `session.secure_screen` to
  the cloud. It runs as the user, so malware could hold that report back; the event log is the one to
  rely on.

## Special cases

- **Ctrl+Alt+Del.** `SendSAS` lets a service trigger it, if the Windows policy *Disable or enable
  software Secure Attention Sequence* allows services. By default it doesn't. Glide never changes that
  policy silently: where the lock screen asks for Ctrl+Alt+Del and the policy blocks it, the Mac says
  so and names the setting. The service calls it only while check 1–3 pass for the lock permission.
- **Standard Windows accounts.** The prompt asks for an administrator's password. It is typed on the
  Mac and passes through the inner connection.
- **Administrator protection** (Windows 11) replaces the usual prompt and can ask for Windows Hello. A
  PIN can be typed remotely, a face or fingerprint can't. Which program draws it isn't known yet *(to
  verify)*. Until then it is an unknown screen and gets no access.
- **Several displays.** The helper sends the display that has the prompt. The others are dimmed or
  empty at that moment.
- **Fast user switching:** see R3 above. The Mac shows "The PC switched to another user" (screen 4).
- **Nobody signed in.** No Glide runs then, so nothing answers the Mac. That needs a part that listens
  on the network from startup, which is a much bigger step. Until then: lock the PC, don't sign out.
- **Elevated windows on the normal desktop.** Controlling them is as powerful as answering prompts, and
  malware can draw over them. The picture would have to come from the helper too.

## Alternatives

| Alternative | Verdict |
|---|---|
| The service trusts `Glide.exe` after checking its path, or a signature | **Rejected.** Programs of the same user can still write into the running process. Breaks R1 |
| Run the whole host as SYSTEM | **Rejected.** Network, clipboard, files, images and graphics drivers would all run as SYSTEM. Breaks R4 |
| Run the host as administrator (`--allow-elevated`) | **Rejected.** Still doesn't reach the secure desktop, and gives every paired Mac an administrator's rights without a question |
| `uiAccess` | **Not possible now.** Windows requires a signature, which we don't have. It reaches elevated windows but not the lock screen. For prompts it relies on a Windows policy that moves them off the secure desktop |
| Turn off the secure desktop | **Rejected.** Weakens the PC for every program all the time, and Windows would still block Glide's input to the prompt |
| Only the message from step 1 | Safe, and stays the behaviour everywhere this isn't set up. Doesn't solve it |

### What others document

- **AnyDesk:** the installed version can use administrator prompts. The portable one can't, unless
  started or raised to administrator by someone at the PC
  ([source](https://support.anydesk.com/docs/administrative-privileges-and-elevation-uac)).
- **RustDesk:** the portable version can't send the screen while a prompt is up. Raising it needs
  someone at the PC; they recommend installing it
  ([source](https://rustdesk.com/docs/en/client/windows/windows-portable-elevation/)).
- **Microsoft Remote Assistance** uses `uiAccess` and the policy that moves prompts to the normal
  desktop
  ([source](https://learn.microsoft.com/en-us/windows/security/application-security/application-control/user-account-control/settings-and-configuration)).

Both products tie this to an installed version, as proposed here. Their pages don't describe how they
keep local programs from using their service. TeamViewer, Parsec, Splashtop and Chrome Remote Desktop:
no official page found or readable, so nothing is claimed about them.

Microsoft's documentation: only SYSTEM can duplicate the secure desktop
([DuplicateOutput](https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_2/nf-dxgi1_2-idxgioutput1-duplicateoutput)),
who may open it ([Desktops](https://learn.microsoft.com/en-us/windows/win32/winstation/desktops)),
[SendSAS](https://learn.microsoft.com/en-us/windows/win32/api/sas/nf-sas-sendsas), and
[restricted capabilities](https://learn.microsoft.com/en-us/uwp/schemas/appxpackage/uapmanifestschema/element-desktop6-service)
for services in packages.

## Tests

**In CI**, on throwaway Windows machines:
- Install the MSI with the feature. Check that no file, folder, registry key, service or pipe can be
  written by a normal user. Uninstall and check that nothing is left.
- As a standard user: open pipe B, send input without the Mac's key, change the allowed list, open the
  broker's process and memory. All must be refused.
- Broker, service and helper together on a protected test desktop, with a test build that accepts it.
  Release builds don't contain that switch, and CI checks this.
- Rules without Windows: permissions, prompt numbers, the 500 ms, session changes, policy, versions.
- Fuzzing for pipe A, pipe B and the inner connection. Test vectors in Rust, Swift and Python.
- Whether CI machines can show a real prompt or lock screen isn't known *(to verify)*.

**On a real PC, with someone at it:**
- Administrator and standard account; yes, no, password, PIN; prompt while locking.
- Lock and unlock, lock after disconnect, Ctrl+Alt+Del with the policy on and off, sleep.
- *Switch user* from the Start menu and from the lock screen, with a second account signed in.
- Two displays, scaling, rotation, HDR, laptop with two graphics chips.
- Antivirus and SmartScreen reactions to the unsigned service.

## Stages

Each is its own reviewed PR or small group of PRs. Nothing reaches a release before stage 3 passes on
a real PC. They start from Glide 3's move of the platform-neutral host code.

| Stage | Contents |
|---|---|
| 0 | Throwaway test program, CI only: the points marked *(to verify)* that CI can answer. Results go into this file |
| 1 | Inner connection: PROTOCOL.md, vectors, broker logic, Mac side. No privileges, not reachable in releases |
| 2 | Service, helper, MSI feature, set-up window, policy, event log, THREAT_MODEL.md, user guide |
| 3 | Real-PC test, a security review by someone who didn't build it, then release |
| 4 | Glide Cloud: signed grants, permission, audit event (needs changes in glide-cloud) |

In THREAT_MODEL.md, stage 2 adds an actor ("a Mac allowed to answer administrator prompts: an
administrator of this PC"), the broker's key and list as assets, the table of risks above, and the
remaining risks: an allowed Mac that is taken over, the unsigned MSI, and the lock screen case under
R3.

## Decisions for the reviewer

1. **Trust from the Mac to the broker, not through `Glide.exe`.** More work than a plain service, but
   the only variant found that meets R1.
2. **MSI only until releases are signed.** The cost: most people have the per-user install and must
   switch once. Recommended.
3. **Lock screen and prompts together in the first version.** They share everything except one check.
4. **No access for Cloud sessions at first.** The alternative delays everything until glide-cloud can
   sign grants.
5. **Always lock again after a remote unlock,** without a setting.
