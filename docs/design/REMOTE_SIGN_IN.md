# Proposal: signing in from the Mac when nobody is signed in

Status: **proposal, nothing built and nothing approved.** A step after stage 3 of
[SECURE_DESKTOP.md](SECURE_DESKTOP.md), whose terms it uses (agent, broker, service, helper). It doesn't
delay that work. It opens a new way in from the network, so it needs a security review of its own before any
code. Points marked *(check)* are assumptions to test first.

## What is missing today

After a restart or after signing out, no Glide runs on the PC. Everything that listens on the network is the
agent, which starts when its user signs in. So the Mac finds nothing to connect to, even with secure screens
set up. Until this exists: lock the PC, don't sign out.

## What it could look like

The Mac reaches the PC's sign-in screen inside the lock frame. The person picks their account, types the
password, and the normal session follows. When the Mac leaves, the PC locks, as after every remote unlock.

## What it needs

| Part | From stage 2 | New |
|---|---|---|
| Broker: the Mac's inner connection, its key, the list of allowed Macs | yes | |
| Helper: picture and input for `LogonUI.exe` | yes | |
| Set-up window, the comparison on the Ctrl+Alt+Del screen, *Remove* without an administrator | yes | a third permission, below |
| Service: which session is at the screen, locking again | yes | a state "nobody is signed in" that allows the sign-in screen |
| MSI | yes | a third service, installed disabled |
| **Something that listens before anybody signs in** | | yes, the door |
| Handing over to the agent after signing in | | yes, in the PC and the Mac |

**The door.** A small service, `GlideSecureDoor`, with its own account and no privileges, like the broker. It
replaces the agent only while nobody is signed in:

- The service starts it when no user is signed in on the PC, and stops it as soon as one is.
- It has its own key and does its own handshake with the Mac, on a port of its own. It answers only Macs with
  the new permission and passes their sealed bytes to the broker, as the agent does. Like the agent it can
  block or delay, but not read or change anything.
- It must not use the PC's normal Glide key. That one is in the user's profile, where the user's programs can
  read it.
- The Mac learns the door's key and port from the broker, through the inner connection, while the user is
  signed in. So there is no second pairing.

**Why not let the broker listen itself?** It would save a service. But today a stranger on the network has to
get past the agent's handshake before a single byte reaches the broker, and whoever takes over the broker is
in effect an administrator. The door keeps two handshakes, in two processes, between the network and that.

**A third permission, off by default:** *Sign in when nobody is signed in*. The other two don't include it,
because it does something new: the PC becomes reachable from the network while nobody uses it. Allowing it
needs an administrator at the PC, like the others.

**After signing in.** The door stops only after the agent has taken over, or after a time limit. The agent
starts only if *Open Glide when I sign in* is on, so set-up has to check that. The Mac shows the desktop and
sends normal input only after the broker reported the desktop on the new connection, as always. If the agent
never comes, there is no sign of life, and the PC locks after 30 seconds.

## New risks

1. **A port that is open when nobody is there.** Today a PC at the sign-in screen offers nothing of Glide's.
   The door parses bytes from strangers at a time when nobody would notice. Against that: one handshake and
   nothing else, an account without rights, limits on size, rate and attempts, fuzzing, and a firewall rule
   for private and domain networks only, which exists only while the permission does.
2. **An allowed Mac can try passwords after every restart,** for every account that the sign-in screen
   offers, also accounts of other people. Windows' limits apply and the event log shows it. After signing in,
   the service checks the account. If this Mac isn't allowed for it, the service locks at once and the Mac
   sees nothing of that session (R3).
3. **The Mac sees the names of the accounts** on the sign-in screen, before anyone agreed for theirs. Set-up
   has to say that.
4. **A stolen or taken-over Mac** no longer needs somebody to have signed in at the PC. The password is still
   needed. Removing the Mac at the PC ends it.
5. **A sign-in screen isn't always the empty one.** *Switch user* shows the same screen while others are still
   signed in. The rule has to be strict: any signed-in session on the PC, also a disconnected one, or a state
   that Windows can't tell for sure, means no access.
6. **The PC is open after signing in** until the agent has taken over. "Must lock again" therefore has to be
   noted before the first key goes to the sign-in screen, not after Windows reports the sign-in.

What the user's own programs can do doesn't grow: they don't run at that time, and can't write to the folder
the door loads from.

## What Glide can't solve

- **BitLocker with a PIN** asks before Windows starts. No program in Windows can help.
- **Tailscale** on Windows disconnects when nobody is signed in, unless its *Run unattended* setting is on
  ([Tailscale](https://tailscale.com/docs/how-to/run-unattended)). Glide has to say so in set-up.
- **Wi-Fi** that is saved for one user only connects after signing in *(check)*. A PC that sleeps or is
  switched off has to be woken first.
- **Signing in by face or fingerprint** needs someone at the PC. A password or PIN can be typed.
- **Glide Cloud** sessions stay out, as in stage 2.

## Alternatives

| Alternative | Verdict |
|---|---|
| Let Windows sign in automatically | **No.** Whoever switches the PC on is in, and the password is saved on the PC. |
| Windows' own sign-in after an update ([ARSO](https://learn.microsoft.com/en-us/windows-server/identity/ad-ds/manage/component-updates/winlogon-automatic-restart-sign-on--arso-)): it signs the last user in and locks | **Good where it works, and nothing for Glide to build.** If Glide starts in that locked session *(check)*, stage 2 already covers restarts for updates. It doesn't help after signing out. Test this first: it decides how urgent the rest is |
| Run the whole host before sign-in, as SYSTEM | **No.** Breaks R4 |
| The broker listens itself | Possible, but not proposed (above) |

## What stage 2 should keep open

No code for this in stage 2, and nothing that waits for it. Three choices cost nothing now and would be hard
to change later:

- The list of allowed Macs has a version number, and an unknown permission in it counts as not allowed.
- "May this session be served?" is decided in one place in the service.
- The broker knows its client on pipe A as "a carrier of sealed bytes in this session", so that a second kind
  of carrier can be added without touching the inner connection.

## If this goes ahead

1. Test the points marked *(check)* on the throwaway Windows VM, ARSO first.
2. A security review of this design, with the door and the hand-over as the main questions.
3. Protocol text and test vectors, then the door and the third permission, then the hand-over on both sides.
4. The same gate as stage 3: a test on a real PC and a review before any release offers it.
