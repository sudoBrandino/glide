# Design: administrator prompts and the lock screen on a controlled PC

Status: **architecture approved, stage 0 done** ([results](#stage-0-results)). Every building block
works, and three details were [decided](#decided-after-stage-0) from them. The independent security
review of 2026-12-23 found the design **sound with changes**, and a second look at them cleared stage 1.
Everything it asked for is in this version ([list](#security-review)). Step 1 (the viewer says what the
PC is showing, PROTOCOL.md §3.7) is separate. Points marked *(real PC)* couldn't be checked in CI and are checked in stage 3, before any release. If a building block turns out not to work there,
the alternative is reviewed first; nothing moves into SYSTEM just because it is easier there.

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
| *Send Ctrl+Alt+Del* from the viewer at any other time | no | [own step](#later-send-ctrlaltdel) |
| Glide Cloud sessions | no | stage 4 |
| Nobody signed in (after a restart or signing out) | no | [own proposal](REMOTE_SIGN_IN.md) |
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
- **R4.** No network data is parsed as SYSTEM. One exception: the helper draws the Mac's name in the line at the top.
  The other computer chose that name, so it is cut to 32 characters without control and format characters before it
  is saved, and an administrator has seen it in set-up. Drawing it with Windows' text functions is the only thing
  that a SYSTEM process does with it.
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

**Agent.** Offers the Mac the inner connection and passes its bytes on. It can drop or delay them, so
malware can block the feature. It can't use it.

**Broker.** Runs as its own service account (`NT SERVICE\GlideSecureBroker`) with a write-restricted
token. Its service entry lists the one privilege it may have, `SeChangeNotifyPrivilege`: without such a
list, Windows gives a service all the defaults. It ends the inner connection, checks the Mac against the
allowed list, and turns pixels into H.264 with Windows' software encoder.

**Service.** Accepts connections from the broker only. It reads the policy and permissions itself instead
of taking the broker's word. It checks the session, starts the helper, and stops it when the secure
screen goes away, the session changes or the broker goes quiet. Its service entry lists four privileges:
`SeTcbPrivilege` to ask for the user's token, `SeAssignPrimaryTokenPrivilege` and `SeIncreaseQuotaPrivilege` to
start a program with another token, and `SeChangeNotifyPrivilege`. A Glide process runs as SYSTEM in the user's
session only while an allowed Mac is connected and the desktop isn't confirmed: for a moment after the Mac
connects, and after that while a secure screen is up. During set-up it also runs from the right code until the person has
compared the codes, and while something else is on the screen than the set-up window.

**Which screen it is,** the service and the helper find out themselves, because the Mac opens the normal
session on the word "desktop". While an allowed Mac is connected, the service checks at least four times a
second whether that session is locked, and whether `consent.exe` or `LogonUI.exe` runs in it. If so, it
starts the helper, which sees the desktop itself. The broker reports the desktop only if the service finds
neither and the helper has confirmed it, or if the helper sees the normal desktop beside a prompt's program. What the agent says never counts for that, and
if a check fails, the screen counts as unknown. The service reports every look, not only changes, and the
broker takes a report that is older than two seconds as "unknown": a service that hangs leaves no old "desktop"
standing while a prompt opens. The age counts from before the service began to look, or from the helper's look if
the answer rests on that and it is older, on a clock that both see,
and a look that took more than a second says "unknown" itself. Writing to the disk has its own thread, so a slow
disk doesn't stop the looking.
*(CI in stage 2.)*

The two program names can miss another program on the secure desktop. So the helper checks the name of the desktop
itself, and a program there that it doesn't know makes the screen closed, never the desktop. What the helper says
counts for one second. How it is put together:

| Service finds | Helper sees | The Mac gets |
|---|---|---|
| nothing, and the desktop is confirmed | isn't running | the desktop |
| nothing, and it isn't confirmed | the normal desktop, since the last doubt | the desktop, and now it is confirmed |
| nothing, and it isn't confirmed | anything else, or nothing yet | unknown |
| `consent.exe` | its prompt | a prompt |
| `consent.exe` | the normal desktop, for a second | the desktop. Windows can be set to show prompts there, and then they belong to the ordinary Glide |
| locked | the sign-in screen | the lock screen, with a picture |
| locked | the normal desktop | the lock screen with its clock, no picture |
| locked | a screen saver's desktop | the same. A key ends the saver |
| nothing | a screen saver's desktop, and Windows asks for a password after it | the same: Windows locks the PC as soon as the saver ends. Also closed for a Mac that may not use the lock screen, and where a policy turns locking off |
| locked or `consent.exe` | a program that isn't expected there, or the service can't confirm it | closed, without a picture |
| nothing, but the policy forbids the feature | mustn't run | the desktop, on the service's look alone |

**The desktop needs the helper's word once for each connection**, and again after every doubt. A doubt is a secure
screen or its program, a session that can't be served at that moment, and any notice from Windows about the session:
a lock and an unlock can both fit between two looks. Only what the helper saw after the last doubt confirms the
desktop. The confirmation is kept in memory with the connection. So after a restart of the service, and for every new
or returning Mac, the desktop is unconfirmed until the helper has looked, which takes a fraction of a second.
Where the policy forbids the feature, no helper may run, and "unknown" would block ordinary sessions on such a PC.
Only an administrator can set it.
*(CI in stage 2.)*

**A locked session never counts as the desktop**, whatever the helper sees: Windows can draw the lock screen's
clock on the normal desktop. If the broker reported the desktop then, the first keys of a password typed at
the clock would go through the ordinary Glide.

**Helper.** Started on `winsta0\Winlogon`. All privileges but one are removed from its token
(`SeChangeNotifyPrivilege` stays). That is tidiness, not a boundary: it still has the SYSTEM identity,
and whoever takes it over has SYSTEM. It copies the screen with GDI at a low rate rather than Desktop
Duplication, so no graphics driver loads into a SYSTEM process. A prompt or lock screen barely moves.
The service starts it with the two handles that it needs and no other, in a job that ends with the service, and
with Windows' switch against programs that hook into others. It also takes its own service SID out of the token,
because that SID opens the broker's process (below). A helper that says nothing for five seconds is ended, and a
new one takes its place. If helpers go on failing, the pause from one start to the next doubles, up to 30 seconds. The
event log names each reason once.
*(Colours with HDR on: real PC. Desktop Duplication, which Microsoft documents for this, would bring the
graphics driver into SYSTEM, so it needs a new review first.)*

### What runs with which risk

| Taken over | Gives an attacker |
|---|---|
| Agent, or anything else running as the user | nothing here beyond blocking the feature or removing Macs from the list (R1) |
| Broker | what the allowed Mac could do: answer prompts, so in effect administrator. If somebody sets up a Mac meanwhile and types its code, the broker can put a key of its own on the list under that Mac's name. That entry stays when the broker is itself again, until somebody removes it |
| Service or helper | SYSTEM |
| An allowed Mac | administrator of this PC |

The broker is therefore part of what must be right, although it has no privileges itself. Its input
is one Noise handshake and a short list of fixed-size messages. They are written in Rust and fuzzed
like the rest.

## The inner connection

New capability bit 23 and message types `0xC0–0xCF`: `SecureOpen`, `SecureData` and `SecureClose`.
To everything but the Mac and the broker they are opaque. The exact format is in
[PROTOCOL.md §10](../PROTOCOL.md#10-secure-screens-v113); test vectors come with the code.

- The same Noise XX handshake and 6-digit code as normal pairing, with a different prologue, so
  messages from one can't be used in the other. The code is typed at the PC, not compared by eye
  ([Consent](#consent)). The broker's key is separate from the PC's normal
  Glide key, which programs of the user can read.
- The Mac stores the broker's key next to the PC's, but only after the person has compared a code on the
  Ctrl+Alt+Del screen ([Consent](#consent)), never on the PC's "paired" alone: malware in the middle can
  say that too. If the key changes later, the Mac refuses and says so.
- Broker → Mac: which screen it is and what is allowed, prompt number, challenge, video configuration,
  video frames, end.
- Mac → broker: whole key presses, whole clicks, pointer, wheel, Ctrl+Alt+Del, "this picture was shown",
  answer to a challenge, answer to dropped input, keyframe request. Half a key press or click can't be
  sent, so nothing can stay held, and a lost message can't complete a click. No text, no names, no
  lengths chosen by the sender.
- A password typed on the Mac for a prompt or the lock screen passes the user's programs encrypted.

**The picture goes the same way.** If the ordinary process sent it, malware could show a harmless
prompt over a real one. The Mac draws a frame with a lock symbol, outside the picture, only for
pictures from the inner connection.

**The normal session opens only on the broker's word.** Malware can cut both connections in the middle of
a password, claim that the desktop is back and show a false lock screen as normal video. So for a PC with a
stored broker key, the Mac opens the inner connection with every session and keeps it open. It sends normal
input and shows the normal picture only after the broker reported the desktop on the *current* inner
connection. Without that connection, both stay blocked, and so do the clipboard and copied files. A short
gap isn't mentioned. After five seconds the Mac says what is missing and offers *Continue without it*, for
this session only, with a warning not to type a password there.

**A click meant for something else must not approve a prompt.** The ordinary Glide passes the bytes on,
so malware can hold the picture, the confirmation or a click back and choose when each arrives. Three
rules, each checked by a part that it can't influence:

1. **The Mac waits.** After it first drew that prompt, it drops all input until no key and no button was
   down for one second in a row. That every key was up once isn't enough: a fast typist does that between
   two letters. The Mac is the only part that knows what its user could see.
2. **The broker waits too,** 500 ms from the Mac's confirmation, not from sending the picture.
3. **The helper gives each prompt a number.** It is random, 64 bits, and stands for one window: process,
   the time the process was created, and window. Every input command carries the number from the Mac all
   the way to the helper. The helper compares it in the same step as its window check, right before
   `SendInput`. The number is new *each time* a window comes to the front and is never used again.
   Whatever is still queued for the old one is discarded, and after its first drop the helper drops
   everything until the Mac has reacted. The first picture of every number is a complete one. Before it
   accepts input for a new number, the helper releases all modifiers, so that a held Alt can't turn a "y"
   into Alt+Y.

**Old messages must not count as new.** Malware can't forge the Mac's messages, but it can save them up
and pass them on later: signs of life to keep the PC unlocked, or a password with Enter.

- The broker sends a random challenge: every second while a secure screen is up, otherwise every 5
  seconds. An answer is a sign of life if its challenge was sent at most 10 seconds ago.
- Every input carries the latest challenge that the Mac has. The broker drops input whose challenge it
  sent more than 2 seconds ago. The age counts from the broker's own clock, so a withheld challenge
  doesn't help either.
- After one dropped input, the broker drops all of it until the Mac has answered that it knows. The Mac
  answers only after the same second without a key or button, and asks the person to type again. Otherwise
  the end of a password, with Enter, could arrive behind a missing letter.
- After a secure screen, the keyboard needs the same second without a key before it works on the desktop.
- On a connection with more than about a second of delay, input is then dropped too. The Mac says that
  the connection is too slow for this screen, instead of losing keys silently.
- Pictures don't cause that delay themselves: the broker sends the next one only when the Mac has the one before.
  On a slow connection the Mac gets fewer pictures, and its input still arrives in time.

**What malware on the PC can still do:**
- It sees when each sealed message passes and how large it is. From that it can estimate how long a password
  is and the rhythm in which it was typed.
- On the real desktop it can always draw a false lock screen, as it can for someone sitting at the PC. The lock frame
  helps to tell them apart, and set-up says to type a password only inside it. A frame can be drawn as well, but not the
  two words in the real one: the viewer chose them at set-up, and no other computer gets to know them. That helps only
  someone who looks for them, so nothing here relies on it.

## Who checks what

A service in session 0 can't see another session's desktop, so it can't know which window is in front
there. Only the helper can. The checks are split accordingly:

| Check | Broker | Service | Helper |
|---|---|---|---|
| The Mac is allowed (key), age of the input, 500 ms after the confirmation | yes | | |
| The prompt number fits the window that gets the input | passes it on | passes it on | yes |
| 1. The machine policy doesn't forbid the feature | | yes, itself | |
| 2. The session is the one at the PC's own screen, and active | | yes, itself | |
| 3. It belongs to the Windows account for which this Mac was allowed | | yes, itself | |
| 4. The desktop on screen is `Winlogon` | | can't | yes |
| 5. Which programs have a window there, and which one gets the input | | confirms the program | yes |
| The permission fits that program | | yes | |

- **Service:** before it starts the helper, on every session change, and once a second while it runs.
- **Helper:** before and after copying every picture, which it throws away if the prompt number changed in
  between, and again right before every input event. A key goes to the window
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
waiting times make that hard to use, but don't exclude it.

**Nothing arrives late, and nothing behind a missing letter:**
- The broker marks each input with the time at which it passed it on, on the PC's own clock. The helper drops what
  is older than a second when its turn comes: it waited behind something that hung.
- Whoever drops an input, broker, service or helper, drops everything after it until the Mac has said that it
  knows (`DropSeen`), a quiet pause later.
- **A broker that hangs needs no extra sign of life for typing.** The Mac notices only after 15 seconds that the
  connection is dead, and shows its last picture until then. That is safe on the PC's side: every input carries a
  challenge that the broker itself sent at most two seconds before, by its own clock, so what waited in the pipe
  is dropped when it goes on. If its last word was "desktop", malware gains nothing by holding the connection
  back: it can draw a false lock screen on the real desktop anyway.
- But the Mac must not lose letters without a word. So on a secure screen it sends nothing if its newest challenge
  is older than two seconds. It says that something didn't arrive, and waits for a quiet pause.

**Between processes:**
- Who is at the other end is read from its **token**, never from a pipe's process ID, which a program can
  fake ([Project Zero](https://projectzero.google/2019/09/windows-exploitation-tricks-spoofing.html)). A
  client that doesn't let its token be read is refused.
- **Pipe A: one for each session, open to the account signed in to it.** So a program of another account that
  connects without a pause can't keep the real agent out. The service tells the broker who is signed in. The
  broker also checks session and account in the client's token, and takes neither from a message. It rejects
  remote clients and limits size and rate. A session has at most four connections and one allowed Mac at a
  time. A connection that ends has three seconds to read what is left. The commands are listed below.
- **The names of these pipes are 16 numbered places.** The broker takes them all when it starts, before it
  lets anybody in, and keeps them while it runs. With the session's number in the name, another user could
  take the name before that session is there. A program tries all 16: only its own lets it in, and it counts
  only if the broker's account owns it. When someone signs out, the broker cuts off everyone at that place
  before anyone else can get it. If more than 16 are signed in, the last ones wait for a free place, but the
  session at the PC's screen comes first: only that one has anything to show.
- **An account that is signed in twice can open the pipes of both sessions.** The broker ends a connection from the
  wrong one without a word. Its first answer therefore tells a program that it found its own, also before it carries
  anything; until then the program goes on looking.
- **When Windows gives no answer about who is signed in,** its last one counts for five seconds more. After that
  the person counts as gone, so an error that never ends keeps nobody signed in.
- **A program that takes a name before the broker starts** only takes that place away; the others work. If all
  16 are taken, the broker doesn't start, so any user of the PC can switch the feature off this way until
  that program ends. Nobody gets access through it, and the event log names the reason.
- Pipe B accepts the broker's service account only. The service sets SYSTEM as its owner explicitly, and
  the broker checks that.
  The service creates the pipe as its first instance, or not at all.
- **A client that keeps its end doesn't keep the name of the pipe** when the server crashes or stops, whatever
  Microsoft's page on pipe instances suggests. Tested on Windows Server 2022 and 2025, alone and with both
  services *(CI in stage 2)*, so a server that starts again gets its name.
- **A viewer that was taken off the list** loses access at once. The answer is "removed" only when the file
  is written; until then the list still shows it, and the service tries again, at the latest when it stops.
  A program waits for the removals of its own account only.
- **What the service reports about a screen counts for one connection of one Mac.** Each gets a new number,
  and the service repeats it. A report for the Mac before, or one that was on its way when the Mac changed,
  says nothing. Until the service has looked for this one, the screen is unknown.
- **The set-up window** talks to the service over a third pipe that accepts elevated administrators only. In the
  token of an administrator's ordinary programs that group only forbids, and the pipe has the label for high
  integrity as well. It takes one window at a time.
  - A service that starts right after another one has stopped can find the name still taken: Windows hears that a service has
    stopped before its process is gone. So it tries for ten seconds. Each try creates the first instance or fails, and the
    service never joins a pipe that is there already. If the name stays taken, the event log says so, and set-up doesn't work
    until the next start.
  - The window hears the Mac's name and which step comes next, never the code. It sends the code that the person
    typed, once for each attempt, and the permissions they chose.
  - The service takes the account from Windows. It opens set-up only for the session at the PC's screen, unlocked,
    and ends it when that session is locked, somebody else is at the screen, a policy forbids it, the broker or the
    window goes, or nobody asks for ten minutes.
  - The Mac is on the list only once the file is written. If anything ends before that, the entry is taken back, and
    an older one of the same Mac stays as it was.
  - Another program that has the name of this pipe first stops only set-up. The event log says so.
- **The broker's process can be opened by the service alone,** and only to pass a handle to it. The broker sets that
  itself when it starts, for the SID of the service `GlideSecure`: whoever may copy handles can take over the whole
  process, so SYSTEM in general doesn't get this right. Administrators with the debug privilege can always do it.
  The service learns the broker's process number from Windows' service manager, not from the pipe, and asks again
  when it has the process open.
- Shared memory has no name. The service hands its handle to the two processes that need it, and gives
  it an access list when creating it: the broker may only read. Without a list, a read-only handle
  [can be reopened for writing](https://projectzero.google/2014/10/did-man-with-no-name-feel-insecure.html).
  TightVNC had a flaw of a similar kind: a named mapping that any user could open
  ([CVE-2026-107612](https://www.sentinelone.com/vulnerability-database/cve-2026-107612/)).

**Everything an untrusted program can ask for (pipe A).** Assume that malware sends these:

| Command | Effect |
|---|---|
| `Carry`, `Data`, closing the pipe | carries sealed bytes between the Mac and the broker |
| `Status` | the caller's own account only: the allowed Macs, their permissions, when each was last used, version |
| `Remove(Mac)`, `RemoveAll` | takes a Mac, or all of them, off the list of the caller's own account |

`Remove` is what makes "turn it off without an administrator" possible (R7). The broker passes it to
the service, which deletes the entry and ends a running connection of that Mac. If the file can't be written,
the entry is gone all the same, the answer says so, and the service tries again until it is. It can only ever
reduce access:
- There is no command to add a Mac, change a permission or undo a removal. Those exist only in the
  elevated set-up window, on a separate pipe that accepts administrators only.
- It doesn't cancel a pending "lock again" (below). Otherwise malware could keep the PC unlocked.
- The worst that malware can do with it is a nuisance: the Mac has to be allowed again at the PC. Set-up
  has to be safe even when malware chose the moment, and it is built for that (below).

## The lock screen and other accounts

The service never starts a helper in another session, also not at the sign-in screen that *Switch user*
leaves. But the lock screen of the streamed session is itself a door to other accounts:

- **Somebody at the PC signs in to another account there.** Until Windows switches, the Mac sees the
  name chosen and dots for the password. The notice line is there for that person.
- **The allowed Mac picks another account and tries passwords.** Glide can't see which account is
  selected. Windows' own limits on wrong passwords apply, and the event log shows that the Mac typed at
  the lock screen. Whoever wants to exclude this can hide the account choice with the Windows policy
  *Hide entry points for Fast User Switching* *(effect on the lock screen: real PC)*.
- **After a successful sign-in to another account,** the session at the screen changes. The service ends the helper
  and the Mac gets screen 4 without access. If a Mac has pressed a key or clicked since that lock screen appeared, the
  service also locks the new session at once. The Mac never sees or controls it (R3). Someone at the PC who signs in
  just after a Mac typed there has to sign in a second time, with the same exception as for the own session
  ([Consent](#consent)). The second time they get in, also while the Mac is still connected to its own session.

What else the lock screen offers:

| Item | What an allowed Mac can do |
|---|---|
| Power: restart, shut down | use it, if `LogonUI.exe` draws it. After a restart nobody is signed in, so the Mac can't reconnect. It can do the same from the desktop |
| Network | use it only if `LogonUI.exe` draws it |
| Accessibility: Magnifier, Narrator, on-screen keyboard | open the menu with a click, but nothing in it. They are programs of their own: picture and input stop while one has a window there. Someone who needs them at the PC keeps them, and the Mac waits |
| "I forgot my PIN" | the link itself, but nothing in the window it opens, if that is another program |
| Lock picture (clock) before the password field | seen in a VM with Windows Server 2025: it is on the *normal* desktop, and `LockApp.exe` runs. The user's programs can open that desktop, so the ordinary Glide takes it for the desktop. `Winlogon` is up for up to a second while Windows locks, and again from the password field on. The broker must not report the desktop then: a locked session never counts as one. The Mac gets past it with `ShowSignIn` ([Getting past the clock](#stage-2-in-parts)). On a machine with Windows 11 in CI, `LogonUI.exe` drew it on `Winlogon`: there it is shown like the password field, and any key gets past it. *(Windows 11: real PC; only `LogonUI.exe` on `Winlogon` gets access)* |

Rule for all of them: a window that isn't `LogonUI.exe`'s gets neither picture nor input.

## Consent

Two permissions, for each Mac and each Windows account, both off:

- **Answer administrator prompts**
- **Use the lock screen.** The password or PIN is still needed. This doesn't include the first.

**In the settings,** *This computer → Administrator prompts and lock screen* lists the computers that are allowed for this
account, each with *Remove*, which needs no administrator. If the services don't answer or can't read the list,
it says so instead of showing an empty one. While they are off it says only that, because the list can have old entries.

**Turning it on**, at the PC: *Set up…* there. Windows asks for an administrator. Then `glide-secure.exe` opens its set-up window:

- **On a desktop of its own**, like Windows' own prompts. Only administrators and SYSTEM may open that
  desktop, and administrators own it. Its name is random, and `glide-secure.exe` checks owner and access
  list before it shows anything: if a desktop with that name exists, Windows hands out that one instead
  of creating it. If the screen switches to any other desktop, set-up is cancelled. Only while the person compares the codes
  may it be `Winlogon`. Blocking
  clicks isn't enough: on the normal desktop, any program can draw over an elevated window, for example
  another code. The ordinary Glide and a Mac that controls the PC can't reach it. The helper doesn't
  serve it either: it works on `Winlogon` only.
  - An administrator's program can't open `Winlogon`, so it can't tell it from a desktop that a program closed to
    administrators *(CI, Server 2022 and 2025)*. The window only says that its own desktop is off the screen.
  - **Until a code has been typed, nothing else may be on the screen, however briefly.** Any program of the user can show a
    copy of the window for a moment, with a code of its own. When its desktop closes, Windows goes back to the real window
    *(CI, Server 2022 and 2025)*, and the person would type that code there. `Winlogon` is no excuse either: every program can
    bring up a prompt for an administrator, and show its copy right before or after. So a Ctrl+Alt+Del that comes too early
    ends set-up too, and so does the prompt of another program. The person can start again. The window ends it itself
    until the service answers, and after that the service does.
  - A thread of the window does nothing but look, about every 10 ms, and what it has seen counts before the next key or click.
    Any program can keep all processors busy with threads of the highest ordinary priority, and show its copy just then. A
    thread with that same priority then waits up to 200 ms each time, and one with a normal priority for seconds. So the thread
    has a real-time priority, which only administrators can give (without it, the window itself keeps a normal one): at most 26 ms between two looks with the programs that ran beside it
    *(measured on Server 2022 and 2025)*. More than 60 ms count like something else on the screen, and so do several times
    of more than 35 ms if they come to more than 200 ms within ten seconds. While the codes are
    compared, the attempt goes on then, but no other one may follow it.
  - After something else was on the screen, Windows can leave no window in front, and refuse the front to this one *(Server
    2022)*. Then it goes to the taskbar and comes back, without Windows' animations and at most once a second, and covers all
    displays again. It never makes input to get there, not even a
    pointer that moves by nothing: Windows doesn't say who the last input came from, so for a minute the PC would count as
    used by somebody there, for the helper and for the ordinary Glide.
  - **While the codes are compared,** the helper has to see `Winlogon` before the window is back. If it saw anything else
    before that, or for more than a second after it, or nobody could tell for ten seconds, set-up is over. If the window can
    open the other desktop itself, it is over at once. Once the window was off the screen, an attempt that
    fails ends set-up: what was there can have shown a code for another computer that asks next.
  - When the window comes to the screen, Space and Enter count only after they were let go, or didn't come for 1.2
    seconds, and longer if Windows is set to filter keys. Somebody can still hold one that was meant for what was there before. Windows doesn't know that: it takes
    all keys for released when another desktop comes, and the next repeat for a new key *(tests on Server 2022 and 2025)*.
  - The window is a process of its own. The one that made the desktop waits for it and then puts the user's desktop
    on the screen again, also after a crash. While the Ctrl+Alt+Del screen is up, it waits with that.
  - Esc doesn't close the window, because Esc is the way back from the Ctrl+Alt+Del screen, and somebody can press it twice.
  - When set-up is over, the window closes by itself after five minutes, or as soon as the user's desktop is back on the
    screen. Until then the PC can't be used from away.
  - One at a time: while it is open, a file beside the program is locked, which only administrators and SYSTEM can open. A
    second one ends before it changes anything.
  - The field for the code has no menu. Windows' own one would stop every check while it is open.
  - Limits: no screen reader and no on-screen keyboard runs on that desktop, and the window has colours of its own instead of
    a contrast theme.
- **It starts both services** if they are off, as the installer leaves them. They start with Windows only once a computer is
  allowed: a set-up that is interrupted, for example by a power cut, leaves nothing on after the next start. If nobody was
  allowed or only one of them started, it turns them off again as soon as set-up is over, before anything that a program can
  make last. Services that are on but have stopped are started too, and *Cancel* changes nothing about them.
  The broker can come too early for the service and then tries again after a second. So the service waits up to five seconds
  for it before it turns the window away.
  Set-up ends when both have stopped: the broker needs the service, so Windows doesn't stop the
  service before the broker has gone. After ten seconds it gives up and tries no more, so that it can't stop the services of
  the next set-up. Glide's settings then name the service that still runs and say to restart the PC. Neither of them starts with Windows then. If a policy forbids the feature, they stay off.
- **It says who is allowed already,** before anybody asks and again at the end: up to three names for this account, and how many
  there are for others. Old entries can still be in the list when the services were off, and they count again as soon as those run.
- **The service has the last word.** *Cancel*, and every other end that the window decides, is a message to the service. The
  window waits up to two seconds for the answer: either set-up is closed, or the computer was allowed just before, and the
  window says that. If there is no answer after a code was right, it says that nobody knows, and to look in the settings.
- **What goes wrong** in set-up is in Windows' common event log (Application).
- **The user types the 6-digit code that the Mac shows.** The window never shows a code itself. The
  broker works out its own code and the service compares the two. With malware between Mac and PC, the
  codes differ and nothing is allowed.
- The rules of PROTOCOL.md §2.4 stay: a second request while one is running ends both, and after three
  failures the window closes. One click on the Mac is one attempt; the Mac never tries again by itself.
  On both sides, every attempt that ends after handshake message 3 counts as a failure, also a
  connection that just drops. Otherwise malware could throw away attempts until its code happens to fit.
- Only the Windows session that the window is in can pair. A program of another signed-in account has a
  pipe of its own; its requests are refused and don't count.
- **The account** is the one of the session that the window is in. The service reads it from Windows,
  and the window shows it. Neither the ordinary Glide nor the window can choose it. When a standard user
  starts set-up and an administrator types their password, the window runs as the administrator; the
  permission still goes to the standard user's account.

It shows the Mac's name, the account and the two choices, both off:

> **What may this computer do?**
> Computer: *Studio Mac*
> Account on this PC: *Kim*
>
> ☐ **Use the lock screen**
> ☐ **Answer administrator prompts**
>
> Type the code that the other computer is showing: `___ ___`

Below the second one it says that whoever uses that computer can then install software and change anything on this PC. A name
never stands in a sentence: with the right name, a sentence could say something else.

**Last step: the Mac checks the PC.** The typed code proves the Mac to the PC, not the other way round.
Malware in the middle could tell the Mac that all went well, become the broker that the Mac trusts, and
later collect the password typed there. So the window asks the person to press **Ctrl+Alt+Del**. On that
screen, where the user's programs can't draw, the helper shows "Glide: *Studio Mac*", and on a line of its
own the code of the broker's connection: `973 429`. The person compares it with the Mac and confirms
there. Only then does the Mac store the broker's key. Without the line or with another code, the answer
is *Doesn't match*, and nothing is stored. This happens once per Mac. In CI the code shows over that
screen. *(Windows 11: real PC.)*

**The comparison can be imitated.** A program can show a false set-up, wait until the person has pressed Ctrl+Alt+Del, seen
Windows' menu and pressed Esc, and only then draw the dark blue screen with the Mac's code. So the window and the Mac both
say it in plain words: the code appears by itself after Ctrl+Alt+Del. If Windows' menu or a clock is there instead, or the
code comes only after Esc, the answer is *Doesn't match*, even if the codes are the same.

The user's programs can't draw there, but they can change what everything in the session draws with:
- **Letters.** Every program can take Windows' own fonts away and add a "Segoe UI" that shows other digits. That is what
  the protected desktop then draws with too *(CI, Server 2022 and 2025)*. So Glide brings its own letters. Windows finds a font only by its name, and
  Glide gives it a random one each time. If Windows takes another font all the same, nothing is shown. Glide's font has
  Latin, Greek and Cyrillic letters. Any other letter in a name is shown as "•": a font of the session never gets into a
  process that runs as SYSTEM, because Windows would also lay out the letters with it. Marks that go above or below another
  letter are left out: a stack of them would reach into the row with the code.
- **The pointer** can be as large as the whole code, with another one on it *(CI, Server 2022; the machine with 2025 has no
  pointer)*. So during the comparison everything around the
  code is covered by a window that shows no pointer. Clicks do nothing there; Esc leads back.
- **Colours** can be the same for letters and background. Glide uses its own.

The same holds for the set-up window: its own letters, colours and pointer, and buttons that it draws itself.

A policy that blocks fonts from outside `C:\Windows\Fonts` also blocks Glide's. Then the helper stops, and the event log says
why.

A copy of the set-up window on the normal desktop gains nothing: a code typed there allows nothing on
the PC, and a false "Done" doesn't get past the last step. The Mac's name is its own claim; the code is
what proves it.

A Mac can only be allowed by someone at the PC. A Mac that may answer prompts could still start other
programs as an administrator, so it can do whatever an administrator can.

**While it is used**, the helper shows a line at the top of the secure screen: "*Studio Mac* is
controlling this screen through Glide". It is there from the first picture that the Mac gets, and while it isn't up,
the helper gives no input to the window. Clicks go through it. The name is the one from the list of allowed Macs,
so it comes from the service and not from the agent. A long name is shortened with "…" until the whole sentence fits
on the display, and before nothing recognisable is left of it, the letters get smaller. *This computer* lists the allowed Macs and when each was last
used.

**Turning it off** takes one click and no administrator: for one Mac, or altogether (R7). Uninstalling
Glide removes the services, key and list.

**After a remote unlock, the PC always locks again** when the session ends, so it isn't left open in an
empty room. No setting. The privileged side does this, not the ordinary Glide:
- The service notes "must lock again" when Windows reports an unlock and a Mac has pressed a key or clicked since
  that lock screen appeared. Every such input passes through the service, so it knows. It can't know who typed the
  password: Windows doesn't tell a service whether input came from the keyboard. Someone at the PC who unlocks just
  after a Mac typed there therefore finds the PC locked again once that Mac leaves. Moving the pointer and the wheel
  can't unlock anything and don't count. Neither does anything at an administrator prompt: whoever answers one and goes
  leaves the PC as it was.
- **The exception:** if no Mac was connected for the 30 seconds before the unlock, someone at the PC did it, and there
  is no note. Letters in the field unlock nothing by themselves. But Windows can take minutes over a right password,
  for example when it asks a server. So after Enter, Space, a digit (the last one of a PIN sends it off), a click or
  the key at the clock, an unlock in the next five minutes counts, whether or not the Mac is still there. If it
  isn't, the PC is locked again at once. That can hit somebody at the PC too: once when a Mac just went, but **again and
  again** if an allowed Mac does it on purpose. It connects after each lock, clicks and goes. The person at the PC then
  has half a minute at a time at most: if the Mac has been gone for that long, the PC locks at once. That is enough to
  take the Mac off the list (*Forget*), and that ends it. If it happens twice in a row within 15 minutes, no Mac can
  use that lock screen for 15 minutes, and the event log says why. That covers only a Mac that has gone before the
  unlock. One that stays until then looks just like somebody with a bad connection, who must not be refused.
- The note survives a restart of the service, but not of the PC. It is cleared when the session is locked.
- **Only input that really goes out counts:** the service has seen this session's lock screen open for this Mac, and
  passes the input on to the helper. What the broker asks for otherwise leaves no mark, whatever session it names.
  Whoever takes over the broker could lock the person at the PC out again and again with that.
- The key at the clock counts, always, when the service presses it: with Windows Hello, or in an account without a
  password, it may be enough to sign in. That input came is kept as well, not only the unlock, so a service that is
  restarted in between knows it.
- *Idea for later:* leave out the lock when somebody at the PC has clearly unlocked it themselves: the Mac's last key,
  click or wish for the sign-in field is some minutes old, none of its letters are in the field, and the helper has
  seen several separate key presses at the PC since.
- The note is a value in `HKLM\SOFTWARE\Glide Secure\Again`, a key that Windows forgets when the PC restarts.
  Only administrators and SYSTEM can write or read there. It isn't under the service's own registry entry, because an update
  removes that and makes it anew. Beside it the service keeps where letters that a Mac typed can
  still be in a field ([Special cases](#special-cases)), before the helper gets the first one. If saving fails, it
  tries again every second.
- It counts as ended when there was no sign of life for 30 seconds, whatever the reason: the Mac
  disconnected, or Glide was closed, ended or crashed. Only an answer to a recent challenge counts, so a
  program on the PC can neither fake signs of life nor save them up.
- **When the service stops**, it locks at once what a Mac had unlocked, also if that Mac is still connected: after a
  removal nobody would do it any more. If Windows doesn't say whether a session is locked, it counts as open. It tries for up to
  4 seconds, from the second try on also with disconnecting the session, each session for itself. The event log says that it locked or disconnected it. If the Mac had sent something off that Windows hasn't answered yet, it waits that long too. A stop doesn't
  wait longer: a server that takes minutes to check a password can still unlock the PC after a removal.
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

- The MSI uses Windows Installer's own service tables and no custom actions for this part
  (`packaging/windows/wix/SecureScreens.wxs`, only with `build-msi.ps1 -SecureScreens`). An update
  keeps the services enabled if they were, and starts them. How a service starts can't depend on a property there, so two
  components hold the same program, and which one is installed depends on how the services started before.
- An update doesn't wait until the services run: a damaged list, for example, must not keep Glide from being updated.
- **An update that fails halfway** brings the old version back, with its services as they were. For that, the old version is
  removed inside the new one's transaction (`afterInstallInitialize`). Removed any earlier, it would stay gone. Windows Installer
  doesn't bring back everything: the services' own names in their processes, the short list of privileges and the restart
  after an error are lost. The service would then have every privilege of SYSTEM, and the broker could write wherever its
  account may. So the service checks these limits at each start and sets them again. What counts is what the running process
  has, by its own token: Windows gives it that once. If the service has more than it should, or can't find out, it ends before
  anything is open, and Windows starts it again. The broker does the same, but only once the service has set its limits and the
  restart, or after 30 seconds: any earlier, Windows might not start it again (`secure::rights`).
- The service sets how Windows starts both again only if that differs. Whether setting it makes Windows count the failures
  from the start isn't known.
- `GlideSecure` starts after Windows' event log (`EventLog`): the first lines after a start of the PC would be lost otherwise.
- **Updates** come only with a new MSI. The services never download or replace anything. The MSI
  already refuses to go back to an older version.
- **Two versions.** Glide in the user's own folder can update itself, the services only come with the MSI. So one can be
  older than the other. What counts is the version of the language that agent and broker speak (`pipe_a::VERSION`), not
  Glide's release number: most updates don't change it. If the two don't fit, the broker names its own version and passes
  nothing on. The feature is off then, and *This computer* says which of the two is the old one and what to do; computers
  that are allowed stay allowed. The Mac says it too. The head of a message, the version at its start and this one answer
  stay the same in every version.
- **Fixed folder.** `glide-secure.exe` always goes to `%ProgramFiles%\Glide Secure`, also if the
  administrator chose another folder for Glide (`INSTALLFOLDER`). A folder of their choice could be one
  that users can write to.
- **Removal and upgrade only.** Once Glide is installed, the MSI allows only removing it and upgrading to
  another version. Repairing it and changing its features are refused, for administrators too.
- **Key and list** are two files in `%ProgramFiles%\Glide Secure\Data`. The service creates both, with
  SYSTEM as owner: an owner can always change who has access, so it must never be the user who ran
  set-up. The folder has its own access list and inherits nothing: SYSTEM and administrators full
  access, the broker read, nobody else. Not in `%ProgramData%`: there any user can create a folder
  before the installer does.
- **An upgrade keeps both.** It removes the old version first, but Windows Installer only removes files
  that it installed itself, and these two it didn't. A real uninstall removes them through the
  installer's own table for such files. That table has no conditions, so it gets the folder from a
  property that stays empty during an upgrade. The *old* version does the removing, so the very first
  release has to contain this. The contents never become an MSI property and, being files instead of
  registry values, don't end up in its log. *(CI in stage 2.)*
- **What stays after a removal:** the event log with its access rule, so that administrators can still read who was there and
  nobody else can. Until the PC restarts also the empty key with the notes about what to lock.
- Windows starts the services again when they crash. Windows Installer has a table for that too, but it fails (error 1939).
  Set-up configures recovery for both services before starting either. The service checks it again at every start.
  Windows waits a second for each of the first five retries, then half a minute for each further retry.
- If a list is there already, for example from an uninstall that failed, set-up shows it.
- Libraries come from System32 only, with the checks CI already runs for `Glide.exe`.
- **Not signed** also means that Windows and antivirus programs may warn about an unknown program that
  runs as a service. The release notes have to say so.
- **What only a signature can fix:** malware can swap the MSI after the user checked it, or show its own
  "Unknown publisher" prompt just when *Set up…* is clicked. Stage 2 states this in THREAT_MODEL.md.

### Switching from the per-user install

Most people have the per-user install, so this has to be one guided step: *This computer →
Administrator prompts and lock screen → Switch to Glide for all users…*

1. **Glide checks and explains.** It says what stays and what goes, and opens the release page for the
   MSI, with the way to check the file. Glide doesn't download or start it, for the reason above.
2. **The user opens the MSI** and Windows asks for an administrator. Someone has to be at the PC; if it
   is being controlled, Glide says so first, as in step 1 of this work.
3. **Glide waits for the installed version.** Once the MSI has installed the same or a newer
   version and sessions and prompts have ended, the guide stops its agent and starts the installed
   Glide with `--from-switch`. The old app holds its mutex until that child requests the handover.
4. **The installed Glide takes over.** It checks the shared settings and, if control is enabled,
   waits up to 15 seconds for its own host agent to report ready. Only then does it change the
   sign-in and Start menu entries and remove the old programs.
5. **Glide offers firewall review.** After review and any approved changes, the guide opens
   *Set up…* if the services and policy allow it. Windows asks separately for administrator
   approval to change its firewall and to set up access.

If verification fails, the installed Glide reports the problem and leaves the old programs and
shortcuts in place. It restarts the previous Glide only if that copy was running and yielded.
A direct MSI launch also requests a handover or looks for an inactive install. In the foreground
it opens *This computer* for review. A background launch leaves review for the next visit there.

| | What happens | Today |
|---|---|---|
| Settings, pairings, saved computers, keys, Cloud enrollment (`%APPDATA%\Glide`) | Both installs use the same folder and account | `win/glide_app/switch.rs` reads `config.json` and `host.json` before cleanup |
| "Allow this computer to be controlled", "Open Glide when I sign in" | Kept as saved | `app_migrate.rs` plans the switch and `verify_agent` checks the child PID and status |
| 0.7 shortcuts and sign-in entries | Removed only when they belong to the previous folder | `is_ours` and `finish` check the targets |
| Sign-in entry `HKCU\…\Run\Glide`, Start menu entry | Retarget sign-in if needed and remove the old shortcut in favor of the machine shortcut | `retarget_for_msi` and `finish` respect the machine Run entry and unrelated copies |
| Two Glides running | The installed copy waits for the mutex before starting its agent | `HandOver` checks the launcher's process path against the HKLM install. Older copies get a session query and a request to quit when idle |
| Old programs | Keep logs and unknown files | `finish` and `clear_update` remove known files only. They check for reparse points and never recursively delete the directory |
| Firewall rules | Review in *This computer* | `firewall.rs` plans the changes. `win/firewall.rs` compares the approved snapshot again and elevates only the Windows Firewall COM object |
| USB sharing | Shared devices and the rule for `usbipd.exe` stay in place | A migration test checks that the USB rule is untouched |
| Taskbar | Pin the installed copy again | The guide and foreground takeover both show a reminder |

Glide looks first in `%LOCALAPPDATA%\Glide`. For another inactive install inside the user's
profile it checks the sign-in and Start menu targets. One of those entries is enough when both
Glide forwarders are present. Otherwise the two entries must agree.

**Firewall.** The guide warns before installation when the MSI's Private and Domain rules could
allow more traffic. Those defaults apply until the user approves the move. Glide checks each
port across both profiles, disables wider MSI rules first, then copies Blocks before Allows.
It reads back each copy's limits before enabling it and removes old rules only after all copies
succeed. Rules using an MSI-owned name get a ` (kept)` suffix so an upgrade can distinguish them.
*This computer* offers another review if an upgrade restores a wider rule. Group Policy rules and
limits Glide cannot reproduce stay in place for manual review, along with any Allow that depends
on a Block it cannot copy.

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
- **Record:** the service writes to the Windows event log which Mac opened which kind of screen, when, for how long,
  and whether it sent input. The user's programs can't change those entries. Never what the screen showed or what was
  typed. It also records each unlock after input from a Mac, and whether locking again worked. The service has a log
  of its own, *Glide Secure*, that only SYSTEM can write to: in the common log *Application*, any program of the user
  can add lines under any name, and enough of them push the real ones out. Administrators can read it and clear it,
  nobody else: it says who was there and when. The installer creates it with its access list in one step, before the
  service first starts. In stage 4 the agent also reports `session.secure_screen` to the cloud. It runs as the user,
  so malware could hold that report back; the event log is the one to rely on.

## Special cases

- **Ctrl+Alt+Del.** `SendSAS` lets a service trigger it, if the Windows policy *Disable or enable
  software Secure Attention Sequence* allows services. By default it doesn't. Glide never changes that
  policy silently: where the lock screen asks for Ctrl+Alt+Del and the policy blocks it, the Mac says so
  and names the setting. The service calls it only while checks 1–3 pass and the Mac may use the lock
  screen. Until half a second after it, keys and clicks are dropped, and the Mac hears that: Windows would lose the
  first letters of a password while the field comes up, and Enter behind the rest would cost an attempt. A wish that
  is older than a second counts no more.
- **Standard Windows accounts.** The prompt asks for an administrator's password. It is typed on the
  Mac and passes through the inner connection.
- **Administrator protection** (Windows 11) replaces the usual prompt and can ask for Windows Hello. A
  PIN can be typed remotely, a face or fingerprint can't. Which program draws it isn't known yet *(real
  PC)*. Until then it is an unknown screen and gets no access.
- **Several displays.** The helper sends the display that has the prompt. The others are dimmed or
  empty at that moment.
- **Fast user switching:** see *The lock screen and other accounts*. The Mac shows "The PC switched to
  another user" (screen 4).
- **Nobody signed in.** No Glide runs then, so nothing answers the Mac. That needs a part that listens
  on the network from startup, which is a much bigger step ([proposal](REMOTE_SIGN_IN.md)). Until then: lock
  the PC, don't sign out.
- **Elevated windows on the normal desktop.** Controlling them is as powerful as answering prompts, and
  malware can draw over them. The picture would have to come from the helper too.

- **Guessing.** Windows' own limit on wrong passwords locks the account for everybody, also at the PC, and many PCs
  have none. So the service slows down the Mac: three tries are free, then it takes no keys or clicks from there for 5
  seconds, then for 10 and 15, and from the sixth try on for 15 minutes each time. Each pause is in the event log, but
  not when Windows just takes long to unlock: it is written at the next input or after 30 seconds. One that an unlock
  doesn't end is written at once. The person at the PC never waits. A try is Enter, a click, or Space on a button after
  something was typed: what Windows makes of it, a service can't see. Enter with an empty field is one too, because the lock screen sends it off and Windows counts a
  wrong password *(VM)*. Only the Enter right after a try is free: it closes the message. It counts again after 20
  seconds, after Ctrl+Alt+Del and for a new viewer, because the message can be gone then. A letter,
  Tab or Escape doesn't close it *(VM)*.

  **A click without a letter before it** can be on the arrow of an empty field, and Windows counts that as a wrong
  password too, also for Space after such a click *(VM)*. But it can be anywhere else as well, and the service doesn't
  see what was hit. So these are counted apart: they bring no short pause, but the seventh in a row, tries included,
  brings the pause of 15 minutes. Only every second one counts, because after a wrong password the next one can do no
  more than close the message. So ten clicks and then the password cost nothing. An unlock ends this pause and takes
  something off again, but not everything: it can be the unlock of another account.
  - Up to two that count, so four clicks, go with it. If there were more, two go together with the try before the unlock.
    After two clicks that count and a password, all three go: a connection that drops costs that each time. The next pause
    then comes one click that counts sooner, at the sixth.
  - Once two tries came without an unlock between them, one was wrong for certain. From then on in this row an unlock takes
    no click off and doesn't end the pause for clicks. The one for a password stays from the eighth on, clicks included.

  So with one unlock Windows counts nine at most, for example after five clicks on the arrow, a wrong password, somebody's
  PIN, and three more. *Known limit:* on the lock screen alone it can count ten after two unlocks or more, with everything
  less than ten minutes apart and no password that was wrong for certain: six clicks on the arrow, a PIN, two more, a
  PIN, and two more.
  A connection that drops all the time looks the same from here. The service
  doesn't ask Windows for its own count. For Microsoft and domain accounts that may not be there to read, and this way
  works the same for all.

  The count belongs to the
  Windows session and is in the service, so connecting again doesn't help, and neither does another broker or helper. It
  ends with the service itself, which only an administrator can restart. An unlock ends the pause and takes its own try
  off the count, and once in 15 minutes two slips before it as well. Not all: it can be the unlock of another account
  than the one that was tried, again and again. One more is forgotten every 15 minutes. A PIN is sent off without Enter,
  so it isn't counted; the PC's security chip limits those tries itself.

  **At an administrator prompt** the same count goes on: whoever has to wait at one has to wait at the other. The
  service can't see whether a prompt asks for a password or only for yes or no. After something was typed, an Enter, a
  click, Space on a button, or Alt with a letter is a try. The menu of the field counts as typing, by the right mouse
  button or Shift+F10: its *Paste* writes there. What was typed at one prompt doesn't count for the next. Nothing says
  that a password was right there: a prompt also goes away when somebody says no, and by itself after a while. So right
  ones count too, until they are forgotten or the PC is unlocked, and somebody who types an administrator's password
  for one prompt after the other has to wait from the third on. An allowance for prompts that go away would give
  everybody free tries, because they can start the next one themselves. The pause is in the event log at once.

  **An answer without a password** can be a plain yes or no. But a prompt that asks for a password sends the empty field off, and
  Windows counts that as a wrong one, each time, by Enter, Alt+Y or a click, without a message in between *(Server 2025: ten
  Enters locked the administrator's account in 31 seconds)*. So there are only so many of them:
  - They bring no short pause, and seven in a row cost nothing. The eighth brings the pause of 15 minutes, together with all tries
    and clicks less than ten minutes apart. A new prompt for each doesn't help.
  - A second one by a key at the same prompt is a try, with the short pauses as well. One that asks only for yes or no has gone after
    the first.
  - No unlock ends this pause or takes anything off the row: it says nothing about the administrator's account. The same goes for
    every row with a password at a prompt in it.
  - Escape sends nothing off and never counts. After a click or an answer, Space can press a button or be in the password. It counts
    for the row then, but not as a try. Space with Alt, Ctrl or AltGr can lead away from the
    field, as Tab does.

  So once a prompt is part of a row, Windows counts eight at most, or one more than the lock screen alone had before it.
  AltGr goes to the PC together with Ctrl: on a keyboard without AltGr that key would be Alt, and press a button.

  **Why the jump to 15 minutes:** new Windows 11 PCs lock an account for ten minutes after ten wrong
  passwords, and count from the start again ten minutes after the last one
  ([Microsoft](https://learn.microsoft.com/windows/security/identity-protection/account-lockout-policy)). A Mac that
  only has wrong passwords gets no further than six in a row. But an unlock says nothing about the
  account that was tried: it can be somebody at the PC with their own password. So the service also counts as Windows
  does, all tries less than ten minutes apart, and an unlock takes nothing off that count. From the eighth on, the pause
  is always 15 minutes. The unlock that follows ends it only if every try before was followed by one too. That is
  somebody whose connection drops all the time, and who knows the password. So Windows counts eight at most, as
  long as not every try is followed by an unlock. It could count ten only if the PC was unlocked after
  each of the first nine, every time within ten minutes. The Mac can do the first seven of these unlocks itself, with a
  PIN or another account's password. After the eighth and the ninth it has to be somebody at the PC.
- **Half a password.** When the Mac goes, or another one takes its place, the helper takes back what was typed since
  the last Enter: End, Shift+Home and Backspace, only while the program that got the keys is in front on the secure
  desktop. If a Tab or a click came after the letters, something else may have the focus. Only plain Enter in the field
  lets the helper assume the letters are gone. AltGr+Enter can submit a password on Server 2025 and counts as a try even
  with an empty field. For clearing, the helper assumes the letters may still be there after any modified Enter. With
  AltGr, Ctrl or Alt it also assumes the focus may have moved. The helper then sends Escape, which says no to a prompt
  but leaves the lock screen's field as it is. After a new look it goes round all buttons with Shift+Tab and does the
  same at each, 16 stops in one go, however many there are, and the same way back.
  So the focus is in the field again if somebody typed there, or if only the viewer's own Tabs led away from it:
  otherwise the next Enter would press another button. None of these keys presses a button. A prompt gets Escape again
  until it has gone, and never the round. It gets none if nobody typed there. If somebody at the PC did and then left
  it for a minute, the prompt is refused: they can have gone on from the password to the name or to the eye, and nobody
  knows where their letters are. The menu of the field, by the right mouse button or Shift+F10, counts as typing and as
  moving the focus. While something else is open above the field, it waits, and the next viewer gets no picture and no
  input until this is done. Otherwise the next person at the PC could finish the password, or look at it with the eye
  beside the field. In a list of accounts these keys only move the focus: the chosen account stays. *(Seen on Server
  2025; on Windows 11 in stage 3.)* Caps Lock comes back at the same time. The service gives the helper half a second
  for this before it ends it.

  Windows takes the keys at once and draws the empty field some time later. Until then a picture would still show the
  letters. That is so after an Enter as well, which leaves nothing to clear. So the helper says "clean" only when all of
  this came together, one after the other, for the same window: its program answers a message without contents, half a
  second goes by, two pictures at least 0.1 seconds apart are equal, and the program answers again. If one of them
  fails, the check starts anew, without an end and without more keys. A busy PC gets more time that way, and a
  program that hangs shows its old field without a change, but doesn't answer. These pictures stay in the helper's own
  memory. All of it together is a good margin and not proof: Windows doesn't say when a field was drawn again. Each
  new viewer waits for it, so the first picture comes about 0.7 seconds later.

  Half a second is five times the longest that was measured *(VM with Windows Server 2025)*: the empty field was on the
  screen after 96 ms at most, with four cores idle, with eight busy programs on them, and with one core idle. Programs
  with a high priority that take all of the processor freeze the screen for longer. Only one run like that got as far as
  a second viewer: the helper didn't answer the service either and was ended, and the first picture came from a new one,
  with an empty field. One run is no proof.

  The service doesn't rely on time for this. For each new viewer it asks the helper with a number, and passes
  on no picture until the answer to exactly this question says that the field is clean. So a picture that was on its
  way at that moment goes nowhere, although the window has the same number for both viewers. A helper that ends
  answers too, and the next one starts only after that one's process has ended. If the answer was no, or none came
  because the helper hung or crashed after keys had gone to it, the service remembers that for the session. The next
  helper then starts as if it had typed into whatever is in front, and takes the last input in that session, as Windows
  says it, for somebody's at the PC: its viewer gets nothing until that is a minute ago and the field has been cleared.
  So a connection that drops again and again doesn't start the minute anew. Nor does the helper itself: Windows counts
  its keys too, but it sends none while it waits, and once its keys for clearing are out, its last word is "clean".
  A crash right in between costs another minute. So does a PC that is so slow that Windows' time for these keys is more
  than 0.04 seconds after they were sent: they then look like somebody's at the PC. That can repeat as long as it is
  that slow. It shows nobody anything, but the next viewer waits, and the event log names a cause that isn't one. *(Seen
  once in the VM; Windows 11: stage 3.)* A prompt gets Escape then. This ends early when the field itself has gone:
  neither of Windows' two programs runs in the unlocked session any more, the clock is back (it empties the field; seen
  on Server 2025), or nobody is signed in there. The clock is on the normal desktop, `Default`. Any other one, such as a
  screen saver's, says nothing about the field. Without a viewer the service looks every five seconds for that, as long
  as it remembers something.

  The helper goes by the same when it ends. As soon as it sees the normal desktop with the input, nothing is in the field
  any more, and it says so at once. It doesn't take that back if the PC is locked again in the same moment and the new
  lock screen has no window yet. Otherwise the next viewer would wait a minute for somebody who has unlocked the PC and
  locked it again *(seen on Server 2025)*. It then says that it has watched only until it saw that desktop, so what
  somebody pressed after that counts for the next helper. The Enter that unlocks the PC can also come when no window is
  in front any more. It counts for the lock screen before, not for the next one. If the same lock screen comes back
  after its clock, everything counts as before.

  If a helper that was told to end is still running after ten seconds, the event log says so: no other one starts
  until it has ended, and nobody gets a secure screen of this PC until then.

  Somebody at the PC may be typing at the same time, and nothing tells their letters from the viewer's in the field.
  So the helper clears nothing until nobody has pressed a key or a mouse button there for a minute, unless the
  viewer's Enter has come since. It asks Windows when the last input was, at every look and right
  before it clears, and leaves out its own. It never reads which key it was. A mouse that only moves doesn't count.
  A busy PC can set that time late. The helper waits up to 0.1 seconds for the time of its own keys. What comes more
  than 0.04 seconds after the call that sent them counts as somebody's at the PC, although it can still be Glide's:
  then the next viewer waits for nothing, but no key of theirs is taken for one of Glide's.
  The next viewer waits that long, because it could look at their password with the eye. It gets nothing for as long
  as somebody goes on typing. That doesn't depend on whether a viewer had typed anything itself.

  A new helper hasn't seen what was pressed before it started. The one before says until when it has watched, and the
  service passes that on. If Windows' last input is later than that, or if there was no helper, it can be somebody who
  is typing: the minute counts from it, and then the field is cleared as well, and a prompt refused. Nobody waits for
  input from the first three seconds of a lock screen or a prompt: the keys of Windows+L come up again, and the
  viewer's mouse still moves on the desktop. Otherwise nearly everyone who locks the PC and goes to the Mac would wait
  for a minute. But it can be letters, so the helper clears the field once before the first picture, without Escape:
  that would refuse a prompt, and can bring back the lock screen's clock *(Windows 11: stage 3)*. On the lock screen it
  makes the round as well. It does that when nothing has been pressed for 2 seconds. If another key comes by then,
  somebody is typing a password there, and the minute counts. Input from before a prompt came up can't be in its field.
  On the lock screen that is cleared too: Windows says when the program began by the PC's clock, and after that was set
  back, the lock screen looks newer than it is. *Known limit:* a prompt looks newer then as well, and there it isn't
  cleared. The helper asks for that once for each program: if the clock is put right during those 2 seconds, nobody
  waits a minute because of it.

  A viewer's Enter doesn't say that letters typed at the PC are gone: whoever typed them can have moved on to the eye,
  and Enter then only shows them. So the next viewer doesn't wait, but the field is cleared for it, with the round on the
  lock screen, and a prompt that is still there is refused. If Windows doesn't
  say which desktop is on the screen, what is pressed counts as well.

  If no other viewer comes, there is no helper that could clear the field later, and the
  letters stay with the person who is there. When they stay for this reason, or because Windows didn't take the keys,
  the event log says so.

  The service keeps what it remembers with its notes for locking again, so a restart doesn't lose it.

  **A prompt behind the lock screen.** The helper remembers one field, and when the PC is locked, that is the lock
  screen's. A prompt can be behind it and come back with half a password. So the service remembers by itself that a
  viewer has typed at a prompt, and in which process. The helper says which prompt's field is clean, and only that one
  is forgotten. What it says about the lock screen or the clock doesn't change anything, also if they come before
  Windows tells the service that the PC is locked. When the prompt is in front again, the helper is told that something
  was left there: it waits until nobody at the PC has pressed anything for a minute, clears the field and says no,
  before anybody gets a picture, also whoever typed it. The service forgets it when that process has ended, when
  another prompt is in front, or when the user signs out.

  *Known limit:* while the viewer keeps moving the pointer, Windows' time of the last input is nearly always the
  viewer's own, so single keys that somebody presses at the PC can be missed. The next key without that counts. Clearing
  the field after every viewer that has moved the pointer would close this, but it has its own cost: the keys for that
  would go to each prompt and lock screen that a viewer only looked at, and could take letters from somebody who is
  typing there. That viewer sees the screen anyway.

  **A viewer that is connected sees what somebody types at the PC,** like everything else on that screen: dots, and the
  letters if it opens the eye beside the field. At a prompt that can be the password of another administrator. All of the
  above is only about the next viewer. The set-up window says so for each of the two permissions, and the line at the
  top of the screen names whoever is connected.
- **What is typed doesn't stay in memory.** The three programs wipe every block of memory that they free, and the
  buffers of their pipes after each message. When one of them crashes, it ends itself before Windows can write a
  report with its memory. The installer also puts `glide-secure.exe` on Windows' list of programs that are left out of
  error reports, for the crashes that don't come by there. *(CI in stage 2.)* What is left: the
  paging file and the one for hibernation, copies on the stack until something else is written there, and someone who
  can read the memory of a SYSTEM process. An administrator can do that anyway.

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

Each belongs to the stage that builds what it tests; nothing goes to the next stage without them.

**Stage 1, in CI** (inner connection, without Windows' secure screens):
- A relay between Mac and broker that holds, delays, drops, repeats and saves up messages: a held
  picture, a held confirmation, a saved password with Enter, an hour of saved signs of life. None may
  count.
- A man in the middle at set-up with its own key: the typed code never fits. It says "paired" to the
  Mac: the Mac stores nothing. It drops attempts after message 3: three, then it is over, and the Mac
  never tries again by itself. A second request.
- A request from another Windows session while the window is open: refused, not counted, and the running
  pairing goes on. A confirmation before the code was typed.
- After one input that was too old, nothing arrives until the Mac has reacted. Someone who types a password
  fast through a lost key: neither the rest nor Enter arrives.
- **Cutting in the middle of a password,** then claiming that the desktop is back and showing a false lock
  screen: the inner connection alone, the whole session with a reconnect, both. The same without
  `SecureCaps`, with AuthResult 1, with a changed key and with screen 4. No key, click, clipboard content or
  file name reaches the normal session, and none of its video is drawn. After the broker reports the desktop
  on a new inner connection, both work again. What was copied in between isn't sent later.
- *Continue without it* is never the default, ends with the session, and *Forget* ends the question.
- Every message in every phase, on both sides: only those in the table of PROTOCOL.md are accepted. Input
  from a Mac that is still pairing, a picture before the last step.
- A Mac that is allowed for one account, connecting through the session of another: unknown.
- The first picture of a prompt isn't a complete one, or arrives late: nothing is drawn or confirmed. A
  confirmation for a picture that was never sent.
- A click whose second half would be late: there is none to hold back. Moving away before letting go sends
  nothing.
- An unfinished handshake or a pairing while an allowed Mac is connected: its connection stays.
- Unknown values for the screen end the connection. A false broker that answers 2 or 5 uses up attempts.
- Two prompts in a row, with input sent as the first one closes: the second gets none of it.
- The Mac's one second without a key, keys held from before, a slow connection. Every key that isn't on
  the list in PROTOCOL.md is refused.
- Fuzzing for the inner connection. Test vectors in Rust, Swift and Python.

**Stage 2, in CI**, on throwaway Windows machines:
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
- The helper drops one input, and the same window comes back to the front: nothing that was on its way counts.
- The agent claims the desktop while a prompt or the lock screen is up: the broker doesn't repeat it.
- Fuzzing for pipe A and pipe B.
- **Two real prompts, one queued behind the other,** with input sent as the first one closes. Alt held
  from the first to the second.
- **The set-up window:** as a normal program, draw over it, open its desktop, switch away from it, show
  a copy of it, create a desktop first. Started by a standard user with an administrator's password: the
  right account is allowed.
- **The installer:** as a standard user, only removal and upgrade are allowed. An upgrade keeps key and
  list, a removal deletes them, and neither is in a verbose log. An empty folder property removes
  nothing. Another folder for Glide. An update that fails halfway leaves everything as it was, the limits of both
  services too.
- **Between processes:** a fake process ID on the pipe, a client that hides its token, a pipe with the
  same name created earlier, and writing to the shared memory from the broker's account. Owner and access
  of pipe B, of the key and of the list, also when a standard user started set-up.
- Locking turned off by policy. An automatic sign-in setting that can't be read.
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
- Unlock by face, fingerprint or phone just after the Mac sent input.
- The line on Windows 11: its colours in the copied picture, with Glide's 32 widest names, at 200 %, on several
  displays.
- Typing slowly with Caps Lock on, with other keyboard layouts, and with *show password* open: what is on the screen,
  and what is left when the Mac goes in the middle. Also after a Tab, below an open flyout, and with a list of
  accounts on the screen.
- Windows 11: whether disconnecting locks the PC, also with only `AutoAdminLogon` set, and which windows
  input methods (for example Japanese) keep on the secure screens.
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
| Glide's own line at the top of the screen | visible over the Ctrl+Alt+Del screen, a prompt and the lock screen; the input still goes to Windows' own window |
| Asking the accessibility menu to close (`WM_CLOSE`) | closes, `Utilman.exe` ends, the lock screen is usable again |
| Alt held from one prompt to the next | not held any more at the next prompt; a plain "y" there answers nothing |
| Input while a program with administrator rights is in front | `SendInput` reports success, but the key never arrives |
| Releasing keys as a prompt closes | **can get lost.** On 2025, Alt+Y answered the prompt and the release of Alt was no longer accepted |

**The CI machines couldn't show:** HDR, several displays, Windows 11's lock picture, PIN or Windows
Hello, Administrator protection, the power and network menus, and "I forgot my PIN". A prompt that asks
a standard account for a password and the Sticky Keys shortcut (Shift five times) weren't tried. The
latter two can be tested in CI in stage 2; the rest needs a real PC.

### Decided after stage 0

**1. When locking fails three times.** The service reads the automatic sign-in setting at that moment,
not when it starts. A setting that it can't read counts as on.
- Off: it disconnects the session, which locks it. Then it checks that the session now at the screen has
  nobody signed in. If somebody is, it treats that session like one that must be locked.
- On: it keeps trying the normal lock, every few seconds for the first minute and then once a minute,
  until the session is locked.
- Either way it writes to the event log. If the Mac is still connected, or connects again before the PC
  is locked, it says plainly that the PC couldn't be locked. The broker tells it through the inner
  connection.
- If a Windows policy turns off locking (`DisableLockWorkstation`), set-up doesn't offer the lock screen
  permission, and an existing one doesn't count: the Mac hears that a policy forbids it. The service reads the
  policy for the PC and for this account; one that it can't read counts as set.
- The remaining gap: on a PC with automatic sign-in, a program of the user that blocks locking can keep
  the PC open. That program already runs in the open session, and whoever restarts such a PC gets in
  without a password anyway.

**2. The Mac must not lock itself out.** One shortcut or a click on the accessibility icon opens a
program there, and the Mac then has neither picture nor input until that program is closed.
- The helper never sends the Windows key on a secure screen, and never the Sticky Keys and Filter Keys
  shortcuts. Nothing on these screens needs them. It decides this itself, whatever the Mac or the
  broker asks for. Capital letters in a password still work: only the fifth press of Shift alone in a
  row is dropped.
- The icon can still be clicked. If a visible window of `Utilman.exe` appears within two seconds of
  **any** input from the Mac (Tab and Enter reach the icon too), the helper asks it to close
  (`WM_CLOSE`), once per input. It is on that desktop anyway, so the service gets no new command and
  nothing is ended by force. In CI the menu closed and the lock screen was usable again.
- The helper asks only if it is `Utilman.exe` from `System32`, in the same session, created after that
  input. At worst it closes a menu that someone at the PC opened in the same two seconds.
- If the menu stays, the Mac says that it has to be closed at the PC. Programs started from the menu are
  left alone: the Mac has no input while it is open, so someone at the PC started them.

**3. Keys must not stay held.**
- The helper sends a key with its modifiers, press and release, in one call.
- If Windows takes only a part of them, the helper releases what is down at once.
- **Caps Lock** of the PC would turn a password around. The helper switches it off before a key and on again
  before Enter or a click, or when the window or the Mac goes. The ordinary Glide presses no lock key while the PC is locked.
- Before it accepts input for a new prompt number, it releases all modifiers. In CI a held Alt didn't
  reach the next prompt anyway, but that isn't documented.
- If the last key is still down as the screen closes, the helper names it to the broker, and the broker to the
  Mac, through the inner connection. Not the keys before it. The Mac then sends the ordinary Glide a normal release for it. The
  ordinary Glide learns nothing about other keys, so nothing about a password. That a key is down now is
  something any program of the user can see.
- The ordinary Glide repeats only releases, only for keys that this Mac pressed on the secure screen,
  and never a press. It stops when the key is up, or after five seconds.
- `SendInput` doesn't report input that Windows blocked: in CI it accepted a key that never arrived. So
  Glide checks the key's real state instead. That answer can be wrong too: while a program with
  administrator rights is in front, as after an allowed prompt, Windows may report a held key as up
  ([documented](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getasynckeystate)).
  Glide can see that such a program is in front (checked in CI). Then the state counts as unknown, not
  as up.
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

### Stage 2 in parts

Remote unlocking comes first, administrator prompts second. Each part is a PR with its own tests, and each
stays behind the build switch that keeps the feature out of releases.

| Part | Contents | Needs |
|---|---|---|
| 2.1 | `glide-secure.exe` with service and broker: pipes and who may use them, key and list, session and lock state, machine policy, version check | |
| 2.2 | Helper for the lock screen, in two PRs. First: which window is there, the picture, prompt numbers, the way past the clock. Then: input, with the line on the screen that names the Mac | 2.1 |
| 2.3 | Lock again, sign-in to another account, event log | 2.2 |
| 2.4 | Set-up window, typed code, comparison on the Ctrl+Alt+Del screen, *Remove* | 2.2 |
| 2.5 | Agent passes the bytes on; the Mac uses its side of stage 1: blocking, lock frame, set-up, *Forget* | 2.1 |
| 2.6 | MSI: services, fixed folder, key and list across an upgrade, nothing left after removal | 2.1 |
| | *From here the lock screen works from end to end on a test machine* | |
| 2.7 | Administrator prompts: `consent.exe`, prompts one behind the other, the second permission | 2.3 to 2.6 |
| 2.8 | Switch from the per-user install, with its firewall rules | 2.6 |
| 2.9 | THREAT_MODEL.md, user guide, text for the release notes | all |

2.3, 2.4, 2.5 and 2.6 don't depend on each other. Stage 3 needs all of them.

Left for the later parts by the security review of 2.3:
- **2.5:** a Mac that gets no picture because somebody may be typing at the PC, or because the field isn't clean yet,
  has to say so. Now it only looks as if nothing happened.
- **2.6 (done):** an upgrade that deletes the service's registry entry deletes the notes under it: a PC that was unlocked
  from away would stay open, and letters in a field would be forgotten. Now the notes have a key of their own, and the
  service also locks before it stops.
- **2.6 (done):** the event log holds 16 MB. With Windows' own maximum, somebody with an allowed Mac can push old lines out
  by connecting again and again.
- **2.6 (done):** who may read the event log must not depend on the order in which the installer writes the registry. If Windows
  notices a new log before the rule (`CustomSD`) is there, it never uses the rule, and every user can read who was there
  and when (measured on Server 2022: 0.3 s too late was enough every time). So the service sets the rule of the log
  directly each time it starts, as `wevtutil sl` does (this worked 80 times out of 80), and writes nothing there until that
  has worked. If it fails, the common log says so, and the lines after that try again, at most every five seconds. It doesn't rely on what Windows says the rule is: that may be the one in the registry, not the one in use. The
  test reads the log as a user who isn't an administrator.
- **2.7 (done):** the helper remembers letters in one program only. Half a password at a prompt was forgotten when the PC
  was locked in between, and the clock of that lock screen counted as "the field has gone" for it. Now the service
  remembers it (see *Half a password*).
- **A screen saver** has a desktop of its own, where the helper isn't. If the PC is locked, or Windows asks for a
  password after the saver, the Mac gets the lock screen's clock (`reason` 5), and `ShowSignIn` ends the saver: the same
  small program presses the same key, on the saver's desktop. If the clock comes after it, a second key press brings up
  the field, as at the PC. A saver that asks for no password changes nothing. Whether it asks is read from the user's
  settings and the policy; if that can't be read, it counts as asking. If the Mac may not use the lock screen, or a policy
  turns locking off, it gets the closed lock screen with that reason (1 or 2). Windows calls the session open for up to a
  second after the saver has ended, so the key counts as input at the lock screen only once it is locked. What is pressed while the saver has the input
  can't be in the password field, so it makes no viewer wait. *(VM with Windows Server 2025.)*
- **Stage 3, on a real PC:** how fast Windows 11 draws the empty field, and how late its time for Glide's keys can be.
  Whether it counts Ctrl+Alt+Del from a service as input: the two servers don't, and if it does, the next viewer waits a
  minute for nothing.
  And whether the moving face of Windows Hello ever lets two pictures be equal: if not, the next viewer gets none.

**Getting past the clock** belongs to 2.2. The password field appears after any key press, and that press
holds no secret. Where the clock is on the normal desktop, the helper doesn't serve it. The Mac asks with
`ShowSignIn` ([PROTOCOL.md §10.4](../PROTOCOL.md)), which has no content. The service then runs a small program
with the user's own rights that presses one fixed key, only while the session is locked. That is how it already
locks.
- The key is F24: it does nothing on a desktop, in case someone unlocks the PC in that moment. Windows takes it at
  the clock, and the password field is there within a second. Moving the pointer isn't enough. After about 30
  seconds without input the clock comes back *(VM with Windows Server 2025)*.
- **What it could be misused for:** nothing that the user's programs can't do already. They can press a key at the
  clock too. The agent can hold the message back, but not make one or change it.
- Where Windows wants Ctrl+Alt+Del at that point, the service sends that instead, under the conditions in
  [Special cases](#special-cases). If it may not, the Mac says so before anyone tries (`reason` 6). *(Both cases:
  VM.)*
- The key press alone may already sign in: Windows Hello, or an account without a password. So it counts as input
  from the Mac, and the PC locks again when that Mac leaves. In the VM an account without a password didn't
  sign in by itself: a *Sign in* button came up. *(Windows Hello: real PC.)*
- The program starts by its full path in Glide's protected folder, with the user's normal token and not an
  administrator's. It inherits no handles, runs once at a time and only for a short time. The service doesn't
  believe its result, but asks Windows again. A program of the user can stop it or slow it down, no more. Seen in
  the VM for an administrator's account: the full path, the limited token, and nothing left running.

*(CI and the VM first, Windows 11: real PC.)*

### Later: Send Ctrl+Alt+Del

A menu item in the viewer, on the Mac and on Windows, that opens the Ctrl+Alt+Del screen on the PC at any
time, not only where the lock screen asks for it. **Not part of stages 1 to 3, and it changes nothing in
them.** It gets its own security review before anything is built.

What is clear already:
- Windows takes it from a system service only (`SendSAS`), and only if its policy allows services. So the
  request goes through the inner connection to the broker, never through the ordinary Glide. As in
  [Special cases](#special-cases), Glide doesn't change that policy silently and says so if it is in the way.
- The same consent and the same checks as for secure screens: only a viewer that is allowed for the account
  whose session is at the screen, never another session.
- What comes up is a secure screen like any other. The rules for pictures and input stay as they are.

What the review has to settle:
- **A new message or a new condition.** Today `SecureAttention` needs the prompt number of the lock screen
  (PROTOCOL.md §10.4), and the normal desktop has none. What replaces it as the proof that the person has
  just asked for this?
- **The set-up relies on this screen.** The person presses Ctrl+Alt+Del at the PC and compares the code
  there ([Consent](#consent)). While a set-up window is open, a request from a viewer has to be refused, so
  that this screen only ever comes up there because someone at the PC pressed the keys.
- **Someone at the PC is interrupted by it.** How often may it come, and what does the line at the top say?
- **What that screen offers:** signing out, switching the user, changing the password. Which of these may a
  viewer reach, and does the PC have to lock again afterwards?
- **The Windows viewer** has no inner connection yet. It needs the viewer's side of PROTOCOL.md §10 first,
  with everything that belongs to it: storage, set-up, lock frame, quiet pause.

In THREAT_MODEL.md, stage 2 adds an actor ("a Mac allowed to answer administrator prompts: an
administrator of this PC"), the broker's key and list as assets, the table of risks above, and the
remaining risks: what malware can still do ([above](#the-inner-connection)), an allowed Mac that is taken
over, the unsigned MSI and the unsigned prompt (see *Installing and updating*), and what the lock screen
shows and offers of other accounts.

## Security review

An independent review on 2026-12-23 (commit 2b6848f) found the split Mac → broker → service → helper
right, and eight points to change. It found no way in from the network or for a paired Mac that wasn't
allowed, beyond what a program of the user can do, and no way to see or control another account's
session.

| | Finding | Now |
|---|---|---|
| 1, high | Malware can draw another code over the set-up window | [Consent](#consent): own desktop, the code is typed |
| 2, high | The 500 ms could run out before the user sees the prompt | [The inner connection](#the-inner-connection), rules 1 and 2 |
| 3, high | Only the broker checked the prompt number | same place, rule 3 |
| 4, medium | Saved-up messages counted as new | same place, challenges |
| 5, medium | A service can't tell who unlocked | any Mac input counts ([Consent](#consent)) |
| 6, medium | Which account is allowed wasn't defined | the session of the set-up window ([Consent](#consent)) |
| 7 | Installer: what it allows, its folder, key across upgrades, unsigned files | [Installing and updating](#installing-and-updating) |
| 8, low | Process IDs, privileges, shared memory | *Between processes*, *Broker* |

A second look on the same day (commit dcc64cc) cleared stage 1 and added five points, which are in the
text above: the Mac checks the PC on the Ctrl+Alt+Del screen, one attempt per click, a random name for
the set-up desktop, SYSTEM as owner of key, list and pipe B, and the prompt number checked again after
copying the picture.

A third look read the protocol text (PROTOCOL.md §10, commit f0bab50) and cleared the broker's code with
eight points, which are in both files: the normal session opens only on the broker's word, which messages
are valid when, no clipboard while input is blocked, no input behind a drop in the helper, a complete first
picture, whole clicks, when an old connection ends, and unknown screens.

In the first look it agreed with the first and third point of
[Decided after stage 0](#decided-after-stage-0), with additions that are included, and replaced ending `Utilman.exe` by asking
its window to close.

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
