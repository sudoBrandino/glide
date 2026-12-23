# Design: administrator prompts and the lock screen on a controlled PC

Status: **architecture approved, stage 0 done** ([results](#stage-0-results)). Every building block
works, and three details were [decided](#decided-after-stage-0) from them. Stage 1 waits for an
independent security review of this design. Step 1 (the viewer says what the PC is showing, PROTOCOL.md §3.7) is
separate. Points marked *(real PC)* couldn't be checked in CI and are checked in stage 3, before any
release. If a building block turns out not to work there, the alternative is reviewed first; nothing
moves into SYSTEM just because it is easier there.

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
   │  pipe A: sealed bytes, Status, Remove
   ▼
 GlideSecureBroker          service, own account, no        ends the Mac's inner connection, holds
   │                        privileges, session 0           its key, encodes the picture
   │  pipe B: fixed-size commands      ▲ shared memory: pixels, read only
   ▼                                   │
 GlideSecure                service, SYSTEM, session 0      checks policy, session and account
   │                                                        itself, starts and stops the helper
   ▼
 helper                     SYSTEM, in the user's session,  checks desktop and window, copies the
                            only while a secure screen is up     screen, sends input
```

All three privileged roles are one new program, `glide-secure.exe`. It contains no network, clipboard,
file or cloud code.

**Agent.** Notices the secure desktop (as in step 1) and offers the Mac the inner connection. It can
drop or delay bytes, so malware can block the feature. It can't use it.

**Broker.** Runs as its own service account (`NT SERVICE\GlideSecureBroker`) with a write-restricted
token and no privileges. It ends the inner connection, checks the Mac against the allowed list, and
turns pixels into H.264 with Windows' software encoder.

**Service.** Accepts connections from the broker only. It reads the policy and permissions from the
registry itself instead of taking the broker's word. It checks the session, starts the helper, and
stops it when the secure screen goes away, the session changes or the broker goes quiet. While no
allowed Mac is at a secure screen, no Glide process runs as SYSTEM in the user's session.

**Helper.** Started on `winsta0\Winlogon`. All privileges but one are removed from its token
(`SeChangeNotifyPrivilege` stays). That is tidiness, not a boundary: it still has the SYSTEM identity, and whoever takes it over
has SYSTEM. It copies the screen with GDI at a low rate rather than Desktop Duplication, so no
graphics driver loads into a SYSTEM process. A prompt or lock screen barely moves. *(Colours with
HDR on: real PC. Desktop Duplication, which Microsoft documents for this,
would bring the graphics driver into SYSTEM, so it needs a new review first.)*

### What runs with which risk

| Taken over | Gives an attacker |
|---|---|
| Agent, or anything else running as the user | nothing here beyond blocking the feature or removing Macs from the list (R1) |
| Broker | what the allowed Mac could do: answer prompts, so in effect administrator |
| Service or helper | SYSTEM |
| An allowed Mac | administrator of this PC |

The broker is therefore part of what must be right, although it has no privileges itself. Its input
is one Noise handshake and a short list of fixed-size messages. They are written in Rust and fuzzed
like the rest.

## The inner connection

New capability bit 23 and message types `0xC0–0xCF`: `SecureOpen`, `SecureData` and `SecureClose`.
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

## Who checks what

A service in session 0 can't see another session's desktop, so it can't know which window is in front
there. Only the helper can. The checks are split accordingly:

| Check | Broker | Service | Helper |
|---|---|---|---|
| The Mac is allowed (key), prompt number, 500 ms | yes | | |
| 1. The machine policy doesn't forbid the feature | | yes, itself | |
| 2. The session is the one at the PC's own screen, and active | | yes, itself | |
| 3. It belongs to the Windows account for which this Mac was allowed | | yes, itself | |
| 4. The desktop on screen is `Winlogon` | | can't | yes |
| 5. Which programs have a window there, and which one gets the input | | confirms the program | yes |
| The permission fits that program | | yes | |

- **Service:** before it starts the helper, on every session change, and once a second while it runs.
- **Helper:** before every picture and again right before every input event. A key goes to the window
  in front, but a click goes to the window under the pointer, so for clicks it checks that one.
- **Check 5** passes only for `consent.exe` (permission "administrator prompts") and `LogonUI.exe`
  (permission "lock screen"). If any other program has a visible window on that desktop, there is
  neither picture nor input until it is gone, because a picture of the display would include it. The
  exception is Glide's own notice line. On Windows Server, Windows itself keeps no other window there.
  *(Windows 11: real PC.)*
- **"Any other visible window" is the rule that counts**, not "the window in front". With Magnifier or
  Narrator running, `LogonUI.exe` is still in front and under the pointer.

**When the helper reports something the service can't confirm:** the helper names the process. The
service looks it up itself: file in `System32`, running as SYSTEM, in that session. If that fails, the
screen counts as unknown: the service stops the helper, and the Mac gets screen 3 without access. For
the rest, that the desktop is `Winlogon` and that this program's window is really in front, the
service has only the helper's word. That is acceptable because the helper is the same program with
the same rights, started by the service. It isn't a second opinion, and this file doesn't count it
as one.

A window can still change between the helper's check and the input reaching it. Prompt numbers and the
500 ms make that hard to use, but don't exclude it.

**Between processes:**
- Pipe A accepts local signed-in users only, rejects remote clients, limits size and rate, and allows
  one connection per session. The session and account come from Windows, not from the message. Its
  commands are listed below.
- Pipe B accepts the broker's service account only. The broker also checks that the other end is the
  process of the `GlideSecure` service.
- The set-up window talks to the service over a third pipe that accepts elevated administrators only.
- Shared memory has no name. The service hands its handle to the two processes that need it. TightVNC
  had a flaw of exactly this kind: a named mapping that any user could open
  ([CVE-2026-107612](https://www.sentinelone.com/vulnerability-database/cve-2026-107612/)).

**Everything an untrusted program can ask for (pipe A).** Assume that malware sends these:

| Command | Effect |
|---|---|
| `Open`, `Data`, `Close` | carries sealed bytes between the Mac and the broker |
| `Status` | the caller's own account only: the allowed Macs, their permissions, when each was last used, version |
| `Remove(Mac)`, `RemoveAll` | takes a Mac, or all of them, off the list of the caller's own account |

`Remove` is what makes "turn it off without an administrator" possible (R7). The broker passes it to
the service, which deletes the entry and ends a running connection of that Mac. It can only ever
reduce access:
- There is no command to add a Mac, change a permission or undo a removal. Those exist only in the
  elevated set-up window, on a separate pipe that accepts administrators only.
- It doesn't cancel a pending "lock again" (below). Otherwise malware could keep the PC unlocked.
- The worst that malware can do with it is a nuisance: the Mac has to be allowed again at the PC.

## The lock screen and other accounts

The service never starts a helper in another session, also not at the sign-in screen that *Switch user*
leaves. But the lock screen of the streamed session is itself a door to other accounts:

- **Somebody at the PC signs in to another account there.** Until Windows switches, the Mac sees the
  name chosen and dots for the password. The notice line is there for that person.
- **The allowed Mac picks another account and tries passwords.** Glide can't see which account is
  selected. Windows' own limits on wrong passwords apply, and the event log shows that the Mac typed at
  the lock screen. Whoever wants to exclude this can hide the account choice with the Windows policy
  *Hide entry points for Fast User Switching* *(effect on the lock screen: real PC)*.
- **After a successful sign-in to another account,** the session at the screen changes. The service
  ends the helper and the Mac gets screen 4 without access. If the last input before it came from a
  Mac, the service also locks that new session at once: nobody at the PC opened it. The Mac never sees
  or controls it (R3).

What else the lock screen offers:

| Item | What an allowed Mac can do |
|---|---|
| Power: restart, shut down | use it, if `LogonUI.exe` draws it. After a restart nobody is signed in, so the Mac can't reconnect. It can do the same from the desktop |
| Network | use it only if `LogonUI.exe` draws it |
| Accessibility: Magnifier, Narrator, on-screen keyboard | open the menu with a click, but nothing in it. They are programs of their own: picture and input stop while one has a window there. Someone who needs them at the PC keeps them, and the Mac waits |
| "I forgot my PIN" | the link itself, but nothing in the window it opens, if that is another program |
| Lock picture before the password field | on Windows Server `LogonUI.exe` draws it. *(Windows 11: real PC; only `LogonUI.exe` on `Winlogon` gets access)* |

Rule for all of them: a window that isn't `LogonUI.exe`'s gets neither picture nor input.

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

**After a remote unlock, the PC always locks again** when the session ends, so it isn't left open in an
empty room. No setting. The privileged side does this, not the ordinary Glide:
- The service notes "must lock again" when Windows reports an unlock and the last input at the lock
  screen came from a Mac. The note survives a restart of the service, but not of the PC. An unlock by
  someone at the PC clears it.
- It counts as ended when the inner connection has been silent for 30 seconds, whatever the reason:
  the Mac disconnected, or Glide was closed, ended or crashed. The signs of life come from the Mac
  through the inner connection, so a program on the PC can't fake them.
- The service starts `LockWorkStation` in that session with the user's own rights, so nothing of ours
  runs as SYSTEM on the normal desktop. Then it asks Windows whether the session is locked. A program
  of the user could have interfered. If three tries fail, see
  [Decided after stage 0](#decided-after-stage-0).

## Installing and updating

| Install | Gets it? | Why |
|---|---|---|
| **MSI** (`C:\Program Files\Glide`) | yes; the services are installed disabled, and *Set up…* enables them | everything it loads is writable by administrators only |
| **Per-user** (`%LOCALAPPDATA%\Glide`) | no; the button starts the switch to the MSI ([below](#switching-from-the-per-user-install)) | see next paragraph |
| **Microsoft Store** | no; the button explains | a SYSTEM service in a package needs restricted capabilities that Microsoft approves case by case, and our listing says Glide installs no services |

**Why not from the per-user install:** Glide would have to download an installer and start it as
administrator. Our Windows files aren't signed, so the prompt says "Unknown publisher" whether the
file is ours or was swapped a moment before. For a firewall rule that is a known, small gap. For a
SYSTEM service it is too much. Someone who downloads the MSI themselves can check it first
([CODE_SIGNING.md](../CODE_SIGNING.md)). Once releases are signed, a one-click setup can come back.

- The MSI uses Windows Installer's own service tables and no custom actions for this part. An update
  keeps the services enabled if they were, the way the MSI already keeps its other choices.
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

### Switching from the per-user install

Most people have the per-user install, so this has to be one guided step: *This computer →
Administrator prompts and lock screen → Switch to Glide for all users…*

1. **Glide checks and explains.** It says what stays and what goes, and opens the release page for the
   MSI, with the way to check the file. Glide doesn't download or start it, for the reason above.
2. **The user opens the MSI** and Windows asks for an administrator. Someone has to be at the PC; if it
   is being controlled, Glide says so first, as in step 1 of this work.
3. **The rest is automatic.** The running per-user Glide sees the finished install, with the same or a
   newer version. It waits until no session is running, stops its agent, starts the installed Glide
   and quits.
4. **The installed Glide takes over.** It checks that it can read the settings and that its agent runs.
   Only then does it change the sign-in entry and Start menu entry, and remove the old programs.
5. **Set-up opens** (one more administrator prompt): it allows the Mac and moves the firewall rules.

If step 4 fails, nothing has been removed: the old Glide starts again and says why. If somebody just
installs the MSI without the guide, the installed Glide finds the old copy at its first start and does
steps 3 to 5.

| | What happens | Today |
|---|---|---|
| Settings, pairings, saved computers, keys, Cloud enrollment (`%APPDATA%\Glide`) | stay where they are; both installs use the same folder and account | works |
| The switch "Allow this computer to be controlled", "Open Glide when I sign in" | kept as saved | `app_migrate.rs` (`plan`) |
| 0.7's shortcuts and sign-in entries | removed if they belong to the same folder | `app_migrate.rs` (`plan`, `is_ours`) |
| Sign-in entry `HKCU\…\Run\Glide`, Start menu entry | must point to the installed Glide, or go if the MSI has its own | **missing.** `retarget` leaves them with a copy in another folder that still exists. Right for a copy in Downloads, wrong here |
| Two Glides running | never. Today the second start hands over to the first, whichever folder it is in, so the old one would stay in charge | **missing:** compare the folder of the running Glide, and ask it to quit. The app has no such command yet; versions up to 0.9.4 need the way `install.ps1` stops Glide |
| Old programs in `%LOCALAPPDATA%\Glide` | only Glide's own files are deleted. The logs are in the same folder and stay | `install.ps1` does this when uninstalling; the app can't yet |
| Firewall rules | see below | `firewall.rs` finds the old ones; moving them is **missing** |
| USB sharing | the shared devices stay; its firewall rule moves with the others | **missing** |
| Pinned to the taskbar | Windows offers no way to change that; Glide says to pin it again | |

**Firewall.** Rules belong to a program's path, so the old ones don't cover the installed Glide. The MSI
adds its own for Private and Domain networks. A rule that the user narrowed, for example to certain
addresses, must not become wider, and one widened by hand must not quietly get lost. So the set-up
window compares: standard rules are replaced by the MSI's; changed ones are carried over to the new path
with their limits, and the MSI's wider rule is turned off. The old rules are deleted, because their path
is writable by the user's programs. The window lists the changes before it makes them. Until step 5 is
done, the MSI's standard rules apply, so for a narrowed rule the guide says so before step 2.

If other people use the same PC with their own per-user Glide, each switches at their next start of
Glide.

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
  so and names the setting. The service calls it only while checks 1–3 pass and the Mac may use the lock screen.
- **Standard Windows accounts.** The prompt asks for an administrator's password. It is typed on the
  Mac and passes through the inner connection.
- **Administrator protection** (Windows 11) replaces the usual prompt and can ask for Windows Hello. A
  PIN can be typed remotely, a face or fingerprint can't. Which program draws it isn't known yet *(real
  PC)*. Until then it is an unknown screen and gets no access.
- **Several displays.** The helper sends the display that has the prompt. The others are dimmed or
  empty at that moment.
- **Fast user switching:** see *The lock screen and other accounts*. The Mac shows "The PC switched to another user" (screen 4).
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
- As a standard user: open pipe B or the set-up pipe, send input without the Mac's key, add a Mac or a
  permission, open the broker's process and memory. All must be refused. `Remove` must work for the
  caller's own account only, and must not cancel a pending lock.
- Lock again: end the session, kill the agent, kill Glide, stop the broker, freeze the locking program.
- The switch from the per-user install: with standard, narrowed and widened firewall rules, with Glide
  running, with a session running, with a failure in step 4, and without the guide.
- Broker, service and helper together on a protected test desktop, with a test build that accepts it.
  Release builds don't contain that switch, and CI checks this.
- Rules without Windows: permissions, prompt numbers, the 500 ms, session changes, policy, versions.
- Fuzzing for pipe A, pipe B and the inner connection. Test vectors in Rust, Swift and Python.
- Locking that fails, with automatic sign-in on and off, and switched on while Glide runs.
- A key held while the prompt closes, also with a program with administrator rights in front afterwards.
  It must come up, and no press may be repeated.
- Shift five times, Shift held, NumLock held and the Windows key on the lock screen: nothing opens. A
  password with many capital letters still arrives whole.
- **Real prompts and the real lock screen.** CI machines can show them, so the whole path is tested
  there: allow and refuse a prompt, unlock, lock again, a second account, *Switch user*, Magnifier and
  Narrator on the lock screen.

**On a real PC, with someone at it:**
- Administrator and standard account; yes, no, password, PIN; prompt while locking.
- Lock and unlock, lock after disconnect, Ctrl+Alt+Del with the policy on and off, sleep.
- *Switch user* from the Start menu and from the lock screen, with a second account signed in. Sign in
  to the second account from the Mac: it must be locked at once and never shown.
- Lock screen extras: power, network, on-screen keyboard, Magnifier, "I forgot my PIN".
- The switch from the per-user install on a PC with years of settings.
- Two displays, scaling, rotation, HDR, laptop with two graphics chips.
- Antivirus and SmartScreen reactions to the unsigned service.

## Stage 0 results

A throwaway test program ran on GitHub's Windows Server 2022 and 2025 machines on 2026-12-23. Both gave
the same results unless noted. It is not part of Glide and was never merged.

| Question | Result |
|---|---|
| GDI picture of the secure desktop | works for the prompt, lock screen, password field, Ctrl+Alt+Del screen and sign-in screen. Complete pictures, 7 to 60 ms at 1024×768 |
| Helper without privileges | still captures and sends input |
| Answering a real prompt | allowed and refused, each by keyboard and by mouse |
| Unlocking | the right password unlocks in about 0.1 s; a wrong one gets Windows' normal answer |
| Windows on that desktop | prompt: only `consent.exe`. Lock, sign-in and Ctrl+Alt+Del screens: only `LogonUI.exe` |
| Software H.264 in the broker's account | 30 of 30 frames of 1080p in 237 to 294 ms. The account can't write to `C:\Windows` or get a user's token |
| Locking with the user's own rights | locked in about 0.1 s, confirmed by asking Windows |
| `SendSAS` | works when the policy allows services |
| Second account signs in at the lock screen | noticed in 0.2 to 0.3 s and locked 0.26 to 0.37 s after Windows reported the user |
| *Switch user* | the PC's screen moves to a new session, the streamed one is disconnected and locked |
| Helper in a session that isn't on screen | Windows refuses the picture ("Access is denied"). This supports R3 |
| Accessibility on the lock screen | Magnifier, Narrator and the accessibility menu (`Utilman.exe`) open as programs with their own windows. The shortcut for the on-screen keyboard did nothing |
| Disconnecting the session as a second way to lock | **locks only if automatic sign-in is off.** With `AutoAdminLogon` and `ForceAutoLogon` on, Windows signed in again and the PC was open |
| Releasing keys as a prompt closes | **can get lost.** On 2025, Alt+Y answered the prompt and the release of Alt was no longer accepted |

**The CI machines couldn't show:** HDR, several displays, Windows 11's lock picture, PIN or Windows
Hello, Administrator protection, the power and network menus, and "I forgot my PIN". A prompt that asks
a standard account for a password and the Sticky Keys shortcut (Shift five times) weren't tried. The
latter two can be tested in CI in stage 2; the rest needs a real PC.

### Decided after stage 0

**1. When locking fails three times.** The service reads the automatic sign-in setting at that moment,
not when it starts.
- Off: it disconnects the session, which locks it.
- On: it keeps trying the normal lock, every few seconds for the first minute and then once a minute,
  until the session is locked or someone at the PC unlocks it.
- Either way it writes to the event log. If the Mac is still connected, or connects again before the PC
  is locked, it says plainly that the PC couldn't be locked. The broker tells it through the inner
  connection.
- The remaining gap: on a PC with automatic sign-in, a program of the user that blocks locking can keep
  the PC open. That program already runs in the open session, and whoever restarts such a PC gets in
  without a password anyway.

**2. The Mac must not lock itself out.** One shortcut or a click on the accessibility icon opens a
program there, and the Mac then has neither picture nor input until that program is closed.
- The helper never sends the Windows key on a secure screen, and never the Sticky Keys and Filter Keys
  shortcuts. Nothing on these screens needs them. It decides this itself, whatever the Mac or the
  broker asks for. Capital letters in a password still work: only the fifth press of Shift alone in a
  row is dropped.
- The icon can still be clicked. The Mac then says that the menu has to be closed at the PC.
- **Open, not to be built yet:** the service could end `Utilman.exe` when a click from the Mac opened
  it. That adds to what runs as SYSTEM, so it needs the security reviewer's agreement. At least these
  checks would apply: full path in `System32`, the right session, created after the click, and one
  handle, opened once, for both the check and the ending.

**3. Keys must not stay held.**
- The helper sends a key with its modifiers, press and release, in one call.
- If a key is still down as the screen closes, the helper names it to the broker, and the broker to the
  Mac, through the inner connection. The Mac then sends the ordinary Glide a normal release for it. The
  ordinary Glide learns nothing about other keys, so nothing about a password. That a key is down now is
  something any program of the user can see.
- The ordinary Glide repeats only releases, only for keys that this Mac pressed on the secure screen,
  and never a press. It stops when the key is up, or after five seconds.
- `SendInput` may not report input that Windows blocked, so Glide checks the key's real state instead.
  That answer can be wrong too: while a program with administrator rights is in front, as after an
  allowed prompt, Windows may report every key as up. Then the state counts as unknown, not as up
  *(CI in stage 2)*.
- If the five seconds aren't enough, the next press and release of that key on the Mac clears it.

## Stages

Each is its own reviewed PR or small group of PRs. Nothing reaches a release before stage 3 passes on
a real PC. They start from Glide 3's move of the platform-neutral host code.

| Stage | Contents |
|---|---|
| 0 | Done. Throwaway test program, CI only. [Results](#stage-0-results) |
| 1 | Inner connection: PROTOCOL.md, vectors, broker logic, Mac side. No privileges, not reachable in releases |
| 2 | Service, helper, MSI, switch from the per-user install, set-up window, policy, event log, THREAT_MODEL.md, user guide |
| 3 | Real-PC test, a security review by someone who didn't build it, then release |
| 4 | Glide Cloud: signed grants, permission, audit event (needs changes in glide-cloud) |

In THREAT_MODEL.md, stage 2 adds an actor ("a Mac allowed to answer administrator prompts: an
administrator of this PC"), the broker's key and list as assets, the table of risks above, and the
remaining risks: an allowed Mac that is taken over, the unsigned MSI, and what the lock screen shows
and offers of other accounts.

## Decisions

Approved on 2026-12-23:

1. **Trust from the Mac to the broker, not through `Glide.exe`.** More work than a plain service, but
   the only variant found that meets R1.
2. **MSI only until releases are signed.** The cost: most people have the per-user install and must
   switch once.
3. **Lock screen and prompts together in the first version,** as two permissions.
4. **No access for Cloud sessions at first,** with a policy to forbid the feature from the start.
5. **Always lock again after a remote unlock,** without a setting, done by the privileged side.

Three more after stage 0: [Decided after stage 0](#decided-after-stage-0).
