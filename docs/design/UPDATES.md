# Updating Glide

N denotes the first future release with paired update keys. The release note for N is

> Starting with N, Glide's built-in updater on Mac and Windows requires both Ed25519 and ML-DSA-65 signatures from the same trusted pair before installing a newer release. The updater already on the computer decides what it requires, including when a paired viewer asks. This protection starts after upgrading to N.

## What it does

1. **This computer.** Glide says when a newer version exists, shows what changed and installs it with one
   click, on Mac and Windows. On Linux it names the package manager.
2. **The computer you control.** If it runs an older Glide, the viewer offers to update it. The session comes
   back by itself.
3. Glide installed by the Microsoft Store, Homebrew, an `.msi`, a `.pkg` or an organization is updated by
   them. Glide says so and stays out of it.

## What must hold

- Nothing runs that didn't come from this project's release.
- An older version is never passed off as a new one.
- A broken download changes nothing.
- A session somebody is using is never cut.
- If the new version doesn't start, the old one comes back by itself, and it stays there to come back until the
  new one has proved itself.
- A version that somebody installs meanwhile is theirs: no old one ever takes its place.
- Glide asks nobody about updates unless the user said yes or pressed a button.
- Paired devices, settings, "open at login" and the Mac's privacy permissions stay as they were.

## Who vouches for a download

| Way | Good | Bad |
|---|---|---|
| **A. Same signer as the running app** (macOS code signature) | Exists today. Also what makes macOS keep the privacy permissions | Mac only: the Windows files are not signed. The same key signs every build, so it says nothing about which release is the newest |
| **B. Sign the list of files** | The same on every system, works offline, no dependency on a service. Covers version, file, size and hash together | Signing keys to make, keep and replace |
| **C. GitHub's build attestations, checked in the app** | No key to keep. Names repository, workflow and tag | The app would need X.509, Sigstore's transparency log and its changing root keys, in Rust and in Swift. An app that isn't updated for a year may no longer be able to check anything, and then can't update. Another request to GitHub for every file |

The built-in updater uses B, plus A on the Mac. The signing tool checks C before signing the lists.

## The signed list

The original `glide-update.txt` stays next to the downloads for 1.1.1. It also forms the inner
part of the [new file](#a-second-signature-on-the-list).

```
glide-update-v1 <base64 Ed25519 signature>
{"type":"glide-update","version":"1.0.1","date":"2027-01-20","number":1800000000,
 "files":[{"for":"macos-universal","name":"Glide-1.0.1-macos-universal.zip","size":10745115,"sha256":"…"},
          {"for":"windows-x64","name":"Glide-1.0.1-windows-x64.zip","size":5469244,"sha256":"…",
           "contents":[{"name":"Glide.exe","size":13207552,"sha256":"…"}, …]}],
 "notes":[{"kind":"new","text":"…"},{"kind":"fixed","text":"…"}]}
```

The signature covers every byte after the first line, with the first line's `glide-update-v1` and a line
break in front. The app checks it **before** it parses anything. Limits: 64 KiB in all, 8 files, 40 notes of
300 characters, a download of at most 200 MiB. Unknown fields are ignored, so the list can grow.

- `version` is `X.Y.Z`. Release candidates are never offered.
- `number` is when the list was signed, in seconds since 1970. It only ever rises. A list from more than two days
  ahead of the computer's clock is refused.
- `for` is the system: `macos-universal` (one app for Apple silicon and Intel) and `windows-x64`. The apps also know
  `macos-arm64`, a Mac download for Apple silicon alone. No release has one since 1.0, but a later one could be
  offered that way. A Mac takes `macos-universal` if it is there, and `macos-arm64` only on Apple silicon. Systems an
  app doesn't know are skipped.
- `contents` names every file inside the Windows download. Windows files carry no signature of their own, so
  this is what the unpacked files are checked against. On the Mac the app's code signature covers every file.
- `name` must be the exact name for that version and system. The address is built from version and name, never
  taken from the list.
- `notes` comes from the version's section in `CHANGELOG.md`: the first sentence of each entry. A
  subsection `### In short` replaces that when there is one.

Each copy requests its [own filename](#which-file-a-copy-asks-for) under
`https://github.com/sudoBrandino/glide/releases/latest/download/`.
GitHub answers with the newest published release that isn't a pre-release. Drafts are never offered.

**Never backwards.** A version is offered only if it is newer than the running one. Glide also remembers the
highest `number` and the highest version it has seen from each key. A list that is behind either of them is
refused, and Glide says *Couldn't check*, not *Up to date*.

**The spare key has the last word.** The keys in the app have an order. A valid list from a later one withdraws all
before it for good on that computer, with everything they had signed. That is kept in two places
([The settings](#the-settings)). So a list signed by mistake, for example with
a far too high version, or a stolen key is put right with the next release, signed with the spare.

**Not frozen either.** A list that was signed more than a year ago is too old to say that nothing newer exists:
also *Couldn't check*. A year without a release is possible, so the signing job can be run again for the same
release and gives its list a new number. Between two releases somebody who breaks TLS to GitHub could still show
yesterday's list for up to a year. A shorter limit would mean signing every few weeks.

## A second signature on the list

In N, Windows reads the built-in pairs in `windows/src/update/mod.rs`. The Mac reads the app resource
in `mac/Sources/glide-host/Updates.swift`. Neither reader accepts a two-field key file. An empty set
disables checking and installation. The helper checks the staged list again against current withdrawals
and settings before replacing files. Recovery after the exchange can proceed offline.

Run `Glide.exe --check-update-list [FILE]` or `Glide.app/Contents/MacOS/Glide --check-update-list [FILE]`
to print the keys this build trusts and, given a file, its decision as one line of JSON. This reads no
settings, contacts no server and installs nothing. See the `paired` cases in
[`update-vectors.json`](../update-vectors.json).

`glide-update-2.txt` adds one line to the front of `glide-update.txt`:

```
glide-update-mldsa65-v1 <ML-DSA-65 signature in base64>
glide-update-v1 <Ed25519 signature in base64>
{"type":"glide-update","version":…}
```

Pure ML-DSA-65 signs **every byte after the first LF**, including the Ed25519 line and its LF.
The context is the 23 ASCII bytes of `glide-update-mldsa65-v1`. The signature is 3,309 bytes,
or 4,412 standard base64 characters without padding. The new line takes exactly 4,437 bytes.
The rest must match `glide-update.txt` byte for byte, including any final newline.

### Keys and proofs

The key file for N has two lines of keys in order, current and spare. Each has a name, an
Ed25519 public key (32 bytes) and an ML-DSA-65 public key (1,952 bytes). The keys take 44 and
2,604 characters in canonical base64. The existing rules for spaces, comments and line endings
still apply. A missing or extra field, a wrong length, an invalid key or a repeated name or key
invalidates the whole file. A length check alone cannot tell whether the ML-DSA key is the right partner.

For the release checks, `update-keys-check.txt` has exactly one line per pair, in the same order. Each line has
the base64 Ed25519 public key, one space and a base64 ML-DSA-65 signature over the **32 raw bytes**
of that key, with context `glide-update-pair-v1`. A proof checks the pairing at the time of signing.
The reader needs only the public pairs to open a list.

### How to read the file

1. Require both pairs. Use one copy of the bytes throughout. Allow at most 69,973 bytes in all
   and at most 65,536 bytes after the first LF.
2. Check the new header, then the Ed25519 header. Each is the exact ASCII label, one space,
   canonical standard base64 (88 characters ending in `==` for Ed25519) and one LF. No trimming
   or line ending conversion. A wrong length, label or character gives `format`.
3. Find the Ed25519 signer among keys still in use, as for the original list. Verify ML-DSA-65
   with **only the partner on that line**. Either mismatch gives `signature`, even over broken JSON.
   The old file alone gives `format`. There is no fallback.
4. Only now parse the JSON. A malformed list gives `format`. Apply the existing clock, version
   and memory rules below.

### What a list may change

The signer ID in `seen` and `withdrawn` remains the base64 Ed25519 public key, even when the
spare moves up. The settings hold both, and a second store also holds withdrawals.

| List | Effect on remembered versions and keys, in order |
|---|---|
| Wrong format or either signature missing or wrong | Nothing changes in either store |
| Signed more than two days ahead of this computer's clock | Nothing changes |
| Valid and within that clock limit, signed by the spare | Permanently withdraw earlier keys and clear their seen versions, even if the next decision is `old` |
| Result is `newer` or `current` | Keep the highest number and version seen from this signer |

The spare can therefore offer a lower version than the first key showed if it is newer than the
running version. A list's age alone can rule out “nothing newer” but cannot rule out a newer version.

### Which file a copy asks for

Its name belongs to the key set in the copy: `glide-update.txt` for the first one, `glide-update-2.txt` for the second, and so on.
[`packaging/update-key-sets.txt`](../../packaging/update-key-sets.txt) has every set that was ever in a release, one line each. **Every release has
a file under every name in it.** If a set knows the signer, its file is the new list. If not, it is the last list that this set
can read, unchanged, from the release before. Such a copy finds an older version there, which it can still install, and asks
for the next name from then on. With the new list under one name only, a copy that missed two changes of keys
would stay where it is.

Both clients pin the name for their key generation. When adding a record after N, change
`Keys::file_name` in `windows/src/update/list.rs` and `UpdateKeys.listName` in
`mac/Sources/GlideCore/Updates.swift` together. The next set needs `glide-update-3.txt`.
Tests compare each name with the last record. The finished-program check independently derives
the expected name from the record length. The server cannot choose the generation for an app.

### Making and publishing it

`release` signs a list only after it has checked the release and the maintainer has typed the version, with both signatures or
none. It keeps both files before it uploads them one by one, so that after an upload that broke off the same bytes can be
uploaded again. Signing approves this version. The check makes the signed lists and downloads available to
signed-in readers as an artifact before publication. A correction needs a new version number.
`publish` looks at the draft as it is at that moment, not as it was when it was signed. It has the finished programs started on
GitHub's machines, by jobs without rights, and accepts only a run for the same commit and the same bytes. If anything has changed at the end, it stops.

The Python vectors and self-test need OpenSSL 3.5 or newer with ML-DSA-65 and the packages in
`tools/requirements.txt`. Only the test fixtures use deterministic ML-DSA signatures so the file
can be regenerated byte for byte.

## Asking: privacy

PRIVACY.md promised "no automatic update checks". The new promise: **Glide looks for new versions only if you
say so.**

- The computer list shows one question, once: *Let Glide look for new versions?* It says that Glide then asks
  GitHub once a day, and that GitHub sees your IP address, as with any download. **Yes** or **No thanks**.
  Until it is answered, nothing is sent. It doesn't block anything, and Settings can change it.
- On copies that Glide updates itself, **Look now** in Settings works whatever the answer was.
  On Mac, **Check for Updates…** in either menu and **Check Again** beside an available release
  do the same. On Mac and Windows, retrying a failed check only asks for the list, even when an older
  check found a release. Retrying a failed installation can start another installation.
- The request is a plain download of a public file. It carries no version, system, name, number or cookie, and
  its `User-Agent` is just `Glide`.
- Updating the other computer makes *that* computer ask GitHub. Pressing the button there is the consent.
- No question and no daily request where Glide isn't the one who updates (Store, Homebrew, `.msi`, `.pkg`,
  organization) and in test builds. A Glide that doesn't have both keys of the project sends no request at all,
  whoever asks for one.

## Who updates this copy

| Found | Glide says | Updates itself |
|---|---|---|
| Mac: `/Library/LaunchAgents` entry, app not writable, or managed settings | your organization updates it | no |
| Mac: a Homebrew cask folder for `glide-host` | Copy `brew upgrade --cask glide-host`, with `&& glide-setup` when hosting is on | no |
| Mac: outside Applications, or a test build (another signature or none) | install it from getglide.dev | no |
| Mac: anything else | | **yes** |
| Windows: Store package | the Microsoft Store updates it | no |
| Windows: a Glide policy | your organization updates it | no |
| Windows: the `.msi`'s folder | get the newer `.msi` | no |
| Windows: folder not writable, build folder, or running as administrator | download it | no |
| Windows: anything else | | **yes** |
| Linux | the package manager | no |

Glide never asks for administrator rights to update. That keeps the known weak spot of steps that run as
administrator from a folder the user can write to (#129) exactly as it is.

## Installing

Everything up to step 4 happens while the old version keeps running.

1. Get the list, check the signature and compare versions. Windows offers a release only if the list includes a Windows download.
2. Download into a new private folder on the same disk as the app. Stop as soon as it is larger than the list
   says. Compare size and SHA-256.
3. Unpack. Windows: only the files Glide has, by name. Mac: first look through the names in the archive: all below
   `Glide.app`, no `..`, none twice, links only to a name next to them and never with anything below a link. Every
   entry is also unpacked in memory (at most 512 MB in all): it must end exactly where the table says, with the size
   and checksum given there. So a program that reads the archive from the start finds nothing else in it. Only
   then `ditto`, and then check the app's signature: complete,
   valid, **satisfies the running app's own requirement** (same signer and bundle id, so macOS keeps the
   permissions), and its version is the one in the list.
4. Wait until nobody uses Glide here (below).
5. A helper takes over. It is a copy of the version that runs now, so the code that can go back is code that is
   known to work. It writes down how this computer stands (next section), **checks the
   signed list and every new file once more**, waits for Glide to end, swaps the files, and starts the new version
   the way the old one was started. On Windows the entry for the next sign-in is made first, and Glide leaves only
   when the helper has said that it is ready.
6. The new version has to prove itself within 60 seconds, and still be there 5 seconds later (next section).
7. If it doesn't, the helper stops it, puts the old files back and starts the old version. That version says
   what happened, and doesn't offer the failed one again by itself for three days. Settings still has it, with
   *Try again*. Another computer can't have it tried again for a day.

### What the new version has to prove

| | Before and after must be the same |
|---|---|
| It is the right one | version and place |
| It can be controlled | the switch is as it was. If it was on, it listens, **and the helper gets in**: it connects to it like a viewer, up to the point where the host shows its key (PROTOCOL.md §1.2, message 2). That must be the key it had before |
| Signing keys | If the new app checks signing keys, it must still be able to sign with each key that worked before restart, even on a viewer-only computer |
| Pairings | the same number of paired computers |
| Opens at login | as before |
| Mac: Screen Recording and Accessibility | a permission it had is still there |

An update can always turn off session proofs or leave the signing code out altogether.
The old app records the SHA-256 of each usable ML-DSA-65 public key in the local update job.
An app with the check says so in its local health reply, even with proofs off or no usable keys.
It reports the hashes it can still use. Both checks reopen the existing keys and sign and verify
a test message without creating or repairing any files.

For each hash in the job, a missing or different hash in a reply that advertises the check
fails the update. A job without hashes requires none. A reply without the check, like the one
from 1.1.1, skips only this comparison. All the other checks still apply.

The helper connects on the computer itself, to an address Glide listens on. Whether the network lets somebody
in from outside isn't checked: the update changes no address, port or program path, so the firewall rules and
the router see no difference. A viewer that asked for the update and can't come back is no reason to go back,
since its own network may be the reason.

### Stopped half way

| Stopped | What is there |
|---|---|
| Glide's helper, before it is ready | the old version, which still runs |
| Before the swap (full disk, no network, kill, power) | the old version, untouched. Leftovers are deleted at the next start |
| Mac, during the swap | the old or the new app: it is one step of the file system |
| Windows, between two files | each file is replaced in one step, and a note in `.update` says how far it got. The first Glide that starts, old or new, sees the note and puts **all** old files back |
| After the swap, before the proof | Windows: the note is still there, and a one-time entry for the next sign-in lets the helper finish: prove or go back. Mac: the new app is complete and starts at the next login. It finds the note and lets the old one, from the working folder, finish: prove or go back |
| While going back, or something holds an old file | what is there now runs. The old files stay in the working folder, and every start of Glide goes on (Windows: also every sign-in). Glide says that the old version isn't back yet |
| Somebody installs another version meanwhile, by hand or with the installer | theirs stays, and the update ends without news. Windows: `Glide.exe` names a version that is neither the old nor the new one. Mac: another app folder, or another version |
| A new file is damaged after the swap | the old version comes back. A `Glide.exe` that names no version, or an app that doesn't, is damaged and not somebody's other version |

The way back is given up only when it worked, when the new version has proved itself, or when the old files are
damaged. Glide then says that it has to be installed again.

What is left on the Mac: a power cut within about a minute, together with a new version that doesn't start at
all. Then nobody is there to find the note.

Until all of this is over, the working folder has the only way back, so no other update begins. An update that is
given up before the exchange leaves nothing behind. `install.ps1` ends an update that is under way, removes its folder and
its entry for the next sign-in, and never takes the working folder for Glide's.

macOS refuses to start an app whose certificate was revoked. Then the new version never answers, and the old one
comes back, if macOS still starts that one.

`windows/tests/update.ps1` does all of it on a real Windows, as a user without administrator rights: the update,
versions that don't start, a killed or changed helper, one that ends too early, a computer switched off half way
(also twice), a changed file or list, an older list, one from the future, one signed by mistake and the spare key
that puts it right, a damaged new `Glide.exe`, a file in use, an old file that can't go back at once, another version
installed over an unfinished update, a Glide without keys and a full disk. The code that decides is tested by stopping
it before every single step (`update::swap`, `UpdateFolder`).

To rehearse the transition in a disposable VM, build `v1.1.1` with `test-hooks`. Build the
candidate twice with `test-hooks` and versions 90.1.0 and 90.1.1, including both forwarders
beside the first candidate. Pass their paths to `update.ps1` as `-PreviousExe`, `-Exe` and
`-NextExe`, respectively. The test compares executable hashes, records the HTTP requests and
restarts the helper from an interrupted exchange with hosting off and on. The viewer case
calls the updater at the point where an authenticated request enters it.

**Mac.** The app is swapped in one step (`RENAME_SWAP`), so there is always a whole app in its place. macOS
ties "open at login" to one build: after the swap the install script's LaunchAgent is written again (same
content, a new file) and loaded, as `install.sh` does since 0.9.7. The app's own login item is registered
again by the new version, as today after a manual update. Nothing turns a login item off, and one the user
switched off in System Settings stays off. The helper doesn't start the app itself: `launchd` or `open` does,
so macOS sees Glide and not a child of something else.

**Windows.** Programs in use can't be overwritten, so the helper runs from a copy. It keeps the old files
until the new version is well. A new version that Windows can't run at all is an error for it, not a window that
waits for a click. The folder stays the same, and with it the firewall rules and the sign-in entry.
The working folder `.update` belongs to this user only, whatever the folder around it allows.

### The settings

What Glide knows about updates is in `updates.json`: the two answers, the newest list, which keys are out of use,
and how the last update went. If the file is there but can't be opened, nobody knows what it says. Then Glide saves
nothing over it, looks for nothing, installs nothing and lets no other computer start an update, until it can be
read. It tries again each time it needs it. A file that can be opened but is broken counts as empty, except that
other computers can't start an update until somebody allows it again.

**Which keys are out of use is also kept in a second place**: `WithdrawnUpdateKeys` in this user's registry
(`HKCU\Software\Glide`) on Windows, and in the app's preferences on the Mac. A key is out of use if either place says so.
So a settings file that is lost, broken or comes out of a backup brings no key back, and the place that has lost it
gets it again at the next start. If the second place can't be read, that counts as settings that can't be opened.
Only removing both, as uninstalling with `-Purge` or `--purge` does, makes Glide forget.

## Never cutting a session

| Who is using Glide here | Click on this computer | Asked by the viewer |
|---|---|---|
| Nobody | now | – |
| Another computer controls this one | after that session has ended | now, if it is that session that asks |
| This computer controls another one | asks: **When I'm done** or **Now** | refused: *in use there* |
| A file is being transferred, also on a connection only for files (PROTOCOL.md §15.1), a pairing is open | when it is done | refused: *in use there* |

The computer that asks must also be the one that is connected: if another one has connected since, nothing is
installed. It is checked again right before Glide ends. Waiting is shown and can be cancelled. Without a session for ten
seconds counts as ended, so that a short loss of the network doesn't start an update in the middle of
somebody's work.

## Updating the other computer

No capability bit is needed. As with `HostType`, older viewers ignore an unknown message from the host. The
viewer sends its message only to a host that has sent the first one (PROTOCOL.md §3.11).

| Message | Direction | Content |
|---|---|---|
| `0x49` HostApp | host → viewer | the host's version, and who updates it |
| `0x49` UpdateHost | viewer → host | nothing: "update yourself" |
| `0x4A` UpdateState | host → viewer | what it is doing: looking, downloading (percent), restarting, or why not |

- The viewer offers it when the host's version is older than its own, or than the newest version it knows.
- **The viewer names no version, no address and sends no file.** The other computer gets the list itself and
  checks it with its own keys. A viewer that was taken over can at most cause an update to the newest genuine
  Glide.
- The host accepts it only from a paired viewer in a direct session with control. Not view-only, and not in a
  session through Glide Cloud: there the organization decides.
- **The host has a switch**: *Let paired computers update Glide here*. It is on, because a computer nobody sits
  at is the reason for this feature. Off, the host says so in `HostApp` and refuses.
- At most one at a time. For a minute after it ended, however it ended, every request gets the same answer. That
  includes *in use there*, if somebody came while it was downloaded.
- If somebody at the computer cancels an update, no other computer can start one for an hour. The answer is *in use
  there*. Whoever sits there can start it at any time, and that ends the hour.
- Who asked is known by the key, not by the name: two computers can have the same name.
- The viewer shows what the host says about an update only after it has asked for one. Without that it shows only
  that the last update went back, once per connection.
- **The host shows it on its own screen**: *Glide was updated to 1.0.1 by "Laptop" at 14:05*, until somebody
  closes it. The same is in its log.
- The viewer says *Updating Glide on …* over the last picture and keeps connecting, as after any lost
  connection. When the host is back it says which version runs there now. If that is the old one, it says so.
- A host without `HostApp` is older than this feature and can't be updated from the viewer. The viewer says
  nothing it doesn't know.

## Threats

| Who | Tries | What stops it |
|---|---|---|
| Somebody on the network, or a false GitHub | another file | the signature, checked before anything is parsed |
| | an old, signed version with known holes | only newer than what runs, never behind the newest list seen |
| | keep a computer at its version | a list behind the last one or older than a year is "couldn't check" |
| | another system's file, or a file from another release | system, exact name, size and hash are in one signed list |
| | an endless, very slow or broken download | size limits while reading, a time limit for the whole answer (about a minute for the list), hash |
| | a list dated far ahead, so that no honest one comes after it | refused, and the spare key withdraws the other one |
| Somebody with write access to the releases, without the key | a changed download, a new release | the signature. The signing tool itself first checks that the tag's commit is on `main`, that the release is the newest, and each file's build attestation: from this commit, by the release workflow, on GitHub's machines. It also signs only if that commit has exactly the keys that the maintainer made |
| Somebody with access to the signing account | sign a false list and distribute it | both members of a pair can be in the same account. Keep the spare available for recovery. The Mac also checks the app signature |
| A taken-over viewer | make the host run its file | it can send none |
| | restart the host again and again, or keep it busy | it can only update to something newer, and a version that went back not again for a day. For a minute the answer is the same and costs nothing |
| | update against the wish of the person there | it could do that today with the mouse. Somebody using Glide there isn't interrupted |
| Another user of the computer | swap a file between check and use | the working folder belongs to the user alone. The helper checks every file again right before the swap |
| A program of the same user | the same | not a boundary Glide has: that program can replace Glide itself (THREAT_MODEL.md). No step runs with more rights than it already has |
| A list that lies in its text | commands or links in the notes | plain text only, limited, control characters removed. Links aren't clickable |

## The key: the maintainer's step

See [RELEASING.md](../RELEASING.md#the-update-key). Use the [key and proof format](#keys-and-proofs)
for `packaging/update-keys.txt` and `packaging/update-keys-check.txt`. Keep the key history in
`packaging/update-key-sets.txt`. The first pair signs releases. Keep the spare for recovery.

`tools/glide_update.py release` signs on that computer (recommended). It compares the keys in the release's commit
with the maintainer's own, in 1Password or in `public.txt` next to the key: the same names and keys in the same order, or nothing is signed. `publish` then looks at the finished draft once more, tries the finished programs with the
list, and publishes it. The workflow `update-list.yml` can do the same with the key in an environment
`update-signing`. It is off until the variable `GLIDE_UPDATE_SIGNING` says `on`. A workflow that names an
environment that doesn't exist makes GitHub create one **without protection**, which is why the job waits for the
variable and not only for the key.

The key never belongs into the `release` environment, because the jobs there run code from others (signing actions,
package tools).

## Decided against

- **Installing without asking.** A remote desktop that restarts by itself is a remote desktop you can't rely on.
- **Sending the update through the session.** It would help a computer without internet, and would make the
  viewer a source of programs.
- **Running `install.sh` or `install.ps1` from the app.** They ask questions, turn control on, and check only
  a checksum that comes from the same place as the file.
- **Updating the `.msi` from the app.** It needs administrator rights and a file from the user's folder.
- **Asking getglide.dev.** GitHub already sees Glide's downloads. This way nobody new does.
