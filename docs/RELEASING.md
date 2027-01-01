# Releasing Glide

How a release is built, signed and published, and what the maintainer has to set up once for
signed builds. The day-to-day steps (version bump, changelog, tag) are in
[CONTRIBUTING.md](../CONTRIBUTING.md#versions-and-releases); IT administrators deploying a release
want [DEPLOYMENT.md](DEPLOYMENT.md).

## Desktop and iOS checks

**Desktop releases are on hold for session revision 3.** Tag builds and
`GLIDE_RELEASE_STRICT=1 tools/release.sh check` stop before signing. Branch
builds and packaging rehearsals still run. Keep the hold until the release
review covers mixed versions with 1.1.1 in both roles, upgrades and rollback
on Mac and Windows, direct and relayed connections, file transfers, UDP video,
and reconnecting on slow networks with packet loss. Record the tested revisions
and results. In the release PR, remove the temporary check in `tools/release.sh`
and its cases in `tools/test-release-verify.sh`, and update the unreleased
designation in [the protocol](PROTOCOL.md#15-session-handshake-v3-unreleased).
The iOS upload decision is separate.

Before each release and provider update, the release maintainer checks upstream
advisories and releases against the revisions Glide bundles. Record the results
with the release checks. Cargo audit does not cover these C sources.

| Bundled revision | Upstream |
|---|---|
| [mlkem-native](../mac/Sources/GlideCore/CGlideMLKEM/README.md) | [Advisories](https://github.com/pq-code-package/mlkem-native/security/advisories) and [releases](https://github.com/pq-code-package/mlkem-native/releases) |
| [mldsa-native](../mac/Sources/GlideCore/CGlideMLDSA/README.md) | [Advisories](https://github.com/pq-code-package/mldsa-native/security/advisories) and [releases](https://github.com/pq-code-package/mldsa-native/releases) |

For iOS, check that the [export compliance answers](../ios/AppStore.md#encryption) still fit before uploading.

Use Xcode 27.3 (27C47) for Mac and iOS distribution. On a build Mac select it for
the current shell with `export DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer`
(adjust the path for a versioned installation) and run `tools/check-xcode.sh`.
The build machine needs macOS 26.6 or newer. The resulting universal Mac app runs on
macOS 15 or later and requires a native Apple silicon slice in every bundled Mach-O file.

The separate Swift CodeQL job uses macOS 26 and Xcode 26.6 because
[GitHub's tracer requires them](https://github.blog/changelog/2026-10-19-codeql-changes-for-macos-27-xcode-27-and-swift-6-4/).
It scans both Mac and iOS targets. Its builds never enter release packages.

Prepare the desktop packages and run the iPhone and iPad walkthroughs in parallel. Record the full commit
and results for each. Keep required checks, reviews, signing and package verification in place.

- For Mac, Windows and Linux, use the desktop CI and release checks below. A delayed or unavailable iOS
  simulator alone does not block a desktop release. Investigate failures in shared code before releasing
  any affected platform.
- For iPhone and iPad, run the [simulator workflow](../ios/README.md#test) on the distribution revision.
  Verify logic, both device jobs and their mock-host checks before TestFlight or App Store distribution.
  A desktop tag does not distribute an iOS build.

Use local builds and focused tests for fast feedback on trusted commits. Keep untrusted pull requests,
privileged installation tests and release signing on isolated hosted machines.

## What the release workflow does

Pushing a tag `vX.Y.Z` runs [`.github/workflows/release.yml`](../.github/workflows/release.yml):

| Job | Runner | Produces |
|---|---|---|
| `check` | Ubuntu | tag = `VERSION`, tag on `main`, changelog entry, test vectors |
| `rust-test` | Ubuntu | Runs `cargo test --locked` in parallel with `windows-build` |
| `windows-build` | Ubuntu | MinGW builds the portable programs and a separate set for the MSI, including `glide-secure.exe` |
| `mac` | macOS, `release` environment | `Glide-X.Y.Z-macos-universal.{zip,dmg,pkg}` (one app, `Glide.app`, for Apple silicon and Intel; up to 0.7 these were `Glide-Host-*` and `Glide-Viewer-*`): the app signed with the Developer ID Application certificate (hardened runtime, secure timestamp), the pkg signed with the Developer ID Installer certificate, app, DMG and pkg notarized and stapled |
| `windows` | Windows, `release` environment | `Glide-X.Y.Z-windows-x64.zip` with the three exes and `Glide-X.Y.Z-windows-x64.msi` (strict ICE validation before signing the MSI) |
| `windows-files` | Windows | unpacks the finished zip and MSI and checks that nothing unreleased is in them and no program was built for tests (`windows/tests/release-files.ps1`; `windows-msix` does the same for its package). `publish` waits for it |
| `windows-msix` | Windows | `Glide_x64.msix` for the Microsoft Store, unsigned, as the separate workflow artifact `release-windows-msix`; not part of the GitHub Release ([Microsoft Store](#microsoft-store-msix)) |
| `linux` | Ubuntu, Arch container | `Glide-X.Y.Z-arch-linux-x64.pkg.tar.zst` ([the Linux packages](#the-linux-packages)): no secrets, not signed |
| `linux-any`, `linux-any-test` | Ubuntu, containers | `Glide-X.Y.Z-linux-x64.deb` and `.rpm`, then installs, starts and removes them on each of the systems they are for: no secrets, not signed |
| `publish` | Ubuntu | downloads `release-mac`, `release-windows`, `release-linux` and `release-linux-any` by name and checks that they hold exactly the eight packages of this version (`tools/release.sh verify`, nothing missing or extra), then `SHA256SUMS`, the Homebrew cask, release notes, the same check of the final set (`verify-final`), build provenance attestation, a **draft** GitHub Release |

| `update-list` | Ubuntu | starts [`update-list.yml`](../.github/workflows/update-list.yml), which signs `glide-update.txt` and adds it to the draft. Skipped unless the key is on GitHub: normally the maintainer signs on their own computer ([The update key](#the-update-key)). Never for release candidates |

**Each tag release waits for the maintainer's approval.** `mac` and `windows` run in the protected
`release` environment, which holds the signing secrets. Both wait for `check`, `rust-test` and `windows-build`,
so they reach the environment together and the run pauses once, with *Review deployments* listing
both jobs to approve together. Nothing is signed before that, and nothing outside those two jobs
can read the signing secrets.

Tag builds fail if any Developer ID Application, Developer ID Installer or Apple notarization
credential is missing, or if Windows has neither SignPath nor Azure signing set up. The first step of both signing jobs
(`tools/signing-preflight.sh`, run right after the approval, because only a job inside the
environment can see its secrets) checks every group for both platforms, names any missing one and
stops before anything is built, signed or notarized: missing Windows signing stops the `mac` job
too. The only way past it is the deliberate
[platform-specific override](#releasing-without-production-signing).

Pull requests that touch the release tooling and manual runs are dry runs: `mac-dry-run` and
`windows-dry-run` run the same steps with no environment (so they never wait for approval or meet
the tag-only deployment policy), emit warnings and build unsigned artifacts. They are separate
jobs, sharing the steps through YAML anchors, because GitHub doesn't document what an empty
`environment:` name does. Imported certificates are available to build steps through a temporary
keychain.

### GitHub settings

Configured:

- [x] **Tag ruleset:** only repository admins can create, update or delete `refs/tags/v*`.
- [x] **`release` environment** (Settings → Environments → `release`): required reviewer, the
  maintainer; deployment branches and tags limited to tags matching `v*`. The production signing
  secrets live there, not in the repository secrets (see [Secrets](#secrets)), so a workflow
  changed on a branch can't read them, and a tag run can't use them without the approval.
- [x] **`main` protection ruleset:** requires the aggregate `CI OK` check and blocks deletion and
  force-pushes.
- [x] **Full commit SHA pins & Dependabot alerts:** Actions require full commit SHA pins in
  repository Actions settings, and Dependabot alerts are enabled. Review and update the pinned
  gitleaks and WiX versions periodically.

Still open (maintainer decisions):

- [ ] Protect the Homebrew tap token in a separate environment for the tap update job, and limit
  its token to contents access on the tap repository. Configure environment rules compatible with
  published release events and intended manual runs.

These settings live in GitHub, not in this repository. Job permissions and pinned actions reduce
exposure but do not replace protected environments or tag and branch rules.

`tools/release.sh` runs the same steps locally (`tools/release.sh --help`), and
`tools/notarize.sh` notarizes and staples with the same API key.

## The Windows MSI

`packaging/windows/build-msi.ps1` builds `Glide-X.Y.Z-windows-x64.msi` from
`packaging/windows/wix/Glide.wxs` with the WiX Toolset v5 .NET tool (version pinned in the
script, with the matching firewall extension). Both packages are pinned by content as well: the
script downloads them from nuget.org, checks their SHA-512 against
`packaging/windows/wix/packages.sha512` (the hashes nuget.org's catalog lists), installs the tool
from that local folder only, and loads the extension DLL from its verified package. To update WiX,
change the version in the script and record the new hashes after checking them against the
catalog (`packageHash`, base64 SHA-512). The builder also uses x64 MinGW-w64 (`gcc.exe` on
PATH) to compile the embedded install and uninstall actions from `wix/lifecycle.c`.
It needs Windows and the .NET SDK, so the release
workflow runs it in the `windows` job, after the exes are signed (the MSI embeds them) and before
the MSI itself is signed. For a local rehearsal, run these commands from the repository root
in Git Bash on a Windows build machine with the MinGW toolchain.

```sh
export GLIDE_RELEASE_OUT="$PWD/out"
tools/release.sh msi-build
pwsh packaging/windows/build-msi.ps1 -SecureScreens -StrictIce -ExeDir out/windows-msi
```

Use a clean output folder. The all-users MSI includes four programs built with Secure Screens.
The services start disabled on a new installation. An upgrade retains prior setup.
Keep the three programs from `viewer-build` separate for the portable ZIP and Store inputs.
The workflow compares the hash of every packaged executable with its own build after signing.

The `UpgradeCode` in `Glide.wxs` must never change: it is how every Glide MSI finds and replaces
an earlier one (`MajorUpgrade`), and how admins' detection rules recognize it. MSI versions are
numeric, so a pre-release suffix (`0.5.0-rc.1`) is dropped from the MSI's ProductVersion; the file
name keeps it.

## The Linux packages

Three, all with the same files. They are only in the GitHub release: there is no AUR package and no package
server. They have no signature of their own, like the Windows files; `SHA256SUMS` and the attestation cover them.

### Omarchy and Arch

One pacman package, built from the tag with
[`packaging/linux/arch/PKGBUILD`](../packaging/linux/arch/PKGBUILD).

- **Built with Omarchy's versions.** Omarchy's stable mirror is a few weeks behind Arch, and a program built with
  Arch's newest C library may not start there. The other way round works. The job (`tools/linux-repos.sh`)
  brings its container to the versions on Omarchy's mirror, builds, installs and starts the package there, and
  then does the same with Arch's versions. The packages on that mirror carry Arch's signatures, which pacman
  checks.
- **If a mirror is down,** the job fails and nothing is published. Later, choose **Re-run failed jobs** on the run's page.
  That repeats only this job and what waits for it: the finished Mac and Windows files stay, and nothing has to be
  approved again.
- **Tied to one FFmpeg.** The package names the version of `libavcodec` it was built with, so pacman refuses an
  update to the next one instead of breaking Glide
  ([what users see](LINUX_HOST.md#when-a-system-update-stops)).

### Ubuntu, Debian and Fedora

`tools/build-linux-packages.sh` makes the `.deb` and the `.rpm` on Ubuntu 24.04, the oldest of these systems: a
program needs the C library it was built with, or a newer one.

- **One package for four versions of FFmpeg.** The systems have FFmpeg 6, 7, 8 and 9, and a program built for one
  doesn't start with another. So the package has Glide once for each, as a library in `/usr/lib/glide`, and
  `/usr/bin/glide` is a small program that starts the one that fits
  ([`starter.rs`](../packaging/linux/any/starter.rs)). `tools/linux-ffmpeg-libs.sh` builds the four FFmpegs from
  ffmpeg.org's archives, with their checksums in the script. They have no codecs, are only there to build
  against, and aren't in the packages.
- **The same commit gives the same bytes,** with the same Rust and the same Ubuntu packages.
- **Tried on every system it is for,** in a clean container, by `tools/test-linux-package.sh`: it installs with the
  system's own packages, starts with the system's own FFmpeg, updates, and leaves nothing behind.

A new version of one of these systems needs a line in the matrix of `linux-any-test`. If it has a new FFmpeg, it
also needs that in `tools/linux-ffmpeg-libs.sh`, in `build-linux-packages.sh`, in the dependencies of both
packages, and in `starter.rs`.

### A new FFmpeg on Arch

Once a week, [`linux-ffmpeg.yml`](../.github/workflows/linux-ffmpeg.yml) compares the latest release's package with
the FFmpeg in Arch's test repository, on Arch and on Omarchy (`tools/check-linux-ffmpeg.sh`). A warning means that
the next one is on its way. Red means that the package no longer installs on Arch or Omarchy.

Then publish a normal release, a patch release if there is nothing else in it. A published release is never
rebuilt: its checksums and attestation stay what they were. If Arch and Omarchy have different versions at
that moment, the package fits Omarchy; `install.sh` tells Arch users so, and how to build Glide themselves.

## Microsoft Store (MSIX)

`packaging/windows/build-msix.ps1` packs `Glide.exe` into `Glide_x64.msix` for the Microsoft
Store. The `windows-msix` job uploads it as the workflow artifact `release-windows-msix`, not to
the GitHub Release: it is unsigned, so users couldn't install it, and Partner Center signs it
after certification. The package identity comes from the `MSIX_*` repository variables, and its
version is `VERSION` with the major number plus one and the release candidate number in the
third part (`0.9.0-rc.1` → `1.9.1.0`, `0.9.0` → `1.9.99.0`), because the Store rejects a major
version of `0` and an RC and its release need different versions. [MICROSOFT_STORE.md](MICROSOFT_STORE.md) covers the variables,
local builds, how the packaged app differs from the MSI, and the Partner Center submission.

## Secrets

Store signing credentials as **environment secrets** of `release` under **Settings →
Environments → release → Environment secrets** (`gh secret set NAME --env release`). Only
`HOMEBREW_TAP_TOKEN` stays a repository secret. For tag releases, all production groups are
required (for Windows, Azure or SignPath).

### macOS: Developer ID signing and notarization

| Secret | What | Used by |
|---|---|---|
| `MACOS_CERT_P12` | base64 of a `.p12` holding the **Developer ID Application** certificate and its private key | imported into a temporary keychain; `tools/mac-sign.sh` signs Glide.app (whose `glide-host` and `glide-viewer` are links to its one executable) with `--options runtime --timestamp`; `tools/release.sh dmg` signs the DMG |
| `MACOS_CERT_PASSWORD` | the `.p12`'s export password | `security import` |
| `MACOS_INSTALLER_P12` | base64 of a `.p12` holding the **Developer ID Installer** certificate and its private key | same keychain; `tools/release.sh pkg` signs the installer with `productbuild --sign` |
| `MACOS_INSTALLER_PASSWORD` | its export password | `security import` |
| `APPLE_API_KEY_P8` | the App Store Connect API key: the full text of the downloaded `AuthKey_XXXXXXXXXX.p8` | `tools/notarize.sh` writes it to a 0600 temporary file for `xcrun notarytool submit --wait`, then staples |
| `APPLE_API_KEY_ID` | the key's Key ID (10 characters) | `notarytool --key-id` |
| `APPLE_API_ISSUER` | the Issuer ID shown above the keys list (a UUID) | `notarytool --issuer` |

The Mac release build runs the native selftest before signing the app. The DMG and installer
build in parallel from the same final zip. Both must succeed before their notarization begins.

The Mac packaging commands check the zip against the in-app updater's rules before unpacking
it. They verify the app signature, command links, version, bundle ID and architecture before
replacing a download. Use the same `GLIDE_BUNDLE_ID` for `host`, `dmg` and `pkg` on custom builds.

`tools/notarize.sh` stages each download beside the original. It replaces that file only after
Apple accepts the submission, the ticket validates and Gatekeeper accepts the result. For a zip,
these checks run on the app extracted from the rebuilt archive. If a later file fails, earlier
successful files stay stapled. Run `python3 tools/test_mac_packaging.py` for offline checks with
stand-ins, or `tools/test-mac-sign.sh` on macOS for those checks plus real ad hoc signing and archiving.

Optional, with the Developer ID only:

| Secret | What | Used by |
|---|---|---|
| `MACOS_PROVISIONING_PROFILE` | base64 of a **Developer ID** provisioning profile for the release bundle id (`dev.brandino.glide.host`) that grants `com.apple.developer.usb.host-controller-interface` (USB redirection, [USB_REDIRECTION.md](USB_REDIRECTION.md) §8 U2; Apple grants it on request) | written to a 0600 file as `GLIDE_PROVISIONING_PROFILE`; `tools/mac-sign.sh` checks it (team, bundle id, expiry, Developer ID, the grant), embeds it as `Contents/embedded.provisionprofile` and claims the entitlement. Unset: Glide.app is signed as before, with no restricted entitlement, and never offers USB redirection |

A restricted entitlement without its profile makes macOS kill the app at launch, so
`tools/make-host-app.sh` refuses to finish a build whose signature claims one with no profile embedded
(`tools/test-mac-sign.sh` covers both). After renewing the profile, update the secret before it
expires: a release signed with an expired profile is refused.

Production tag releases require both Developer ID identities and notarization. Dry runs are unsigned.

## Releasing without production signing

Tag releases require production signing by default. For an explicitly authorized exception,
set the appropriate repository variable under **Settings → Secrets and variables → Actions → Variables**.

- **Windows** requires `GLIDE_UNSIGNED_WINDOWS_FOR` set to the exact tag, an `@`, and the full
  40-character commit SHA. Generate the value with
  `printf 'v%s@%s\n' "$(tools/version.sh)" "$(git rev-parse HEAD)"` on the reviewed release
  commit. Both signing jobs reject a mismatched tag or commit. The old blanket `windows` value
  of `GLIDE_ALLOW_UNSIGNED` is rejected. A missing MSI configuration on an existing SignPath
  project must be fixed before signing.
- **Mac** always requires Developer ID signing and Apple notarization. Remove any legacy
  `GLIDE_ALLOW_UNSIGNED` variable before tagging. The draft job also checks the signing
  and notarization results before it downloads any artifacts.

Configured signers take precedence. An override never excuses failed signing or mixed signatures.
When an exception applies, both jobs print an `UNSIGNED RELEASE` warning and record the mode
in the run summary. The release notes warn about unsigned files. Build provenance attestations
and `SHA256SUMS` remain mandatory. Remove the temporary variable after both preflights pass.
The verification job reads the signing job's recorded mode, so it needs no live override.

Windows can display **Unknown publisher** or block unsigned programs. An administrator
approving setup needs to verify the download against the attestation and checksums first.
A stale Windows approval blocks a different tag or commit.

### Windows: Azure Artifact Signing

| Secret | What | Used by |
|---|---|---|
| `AZURE_TENANT_ID` | the Microsoft Entra tenant (directory) ID | `Azure/artifact-signing-action` (`azure-tenant-id`) |
| `AZURE_CLIENT_ID` | the app registration's application (client) ID | `azure-client-id` |
| `AZURE_CLIENT_SECRET` | a client secret of that app registration | `azure-client-secret` |
| `AZURE_SIGNING_ENDPOINT` | the signing account's regional endpoint, e.g. `https://eus.codesigning.azure.net/` | `endpoint` |
| `AZURE_SIGNING_ACCOUNT` | the Artifact Signing account name | `signing-account-name` |
| `AZURE_CERT_PROFILE` | the certificate profile name | `certificate-profile-name` |

The action (pinned to v2.0.0, commit `c7ab2a8`) signs the three ZIP programs and the four MSI
programs separately, then signs the MSI itself. It uses a SHA-256 file digest and an RFC 3161
timestamp from `http://timestamp.acs.microsoft.com`. Its dependency cache is turned off, like
every cache in the release workflow.

### Windows: SignPath (optional, not in use)

The release workflow can also sign through [SignPath](https://about.signpath.io). Glide has no SignPath
project, so these steps are skipped. They are described here because the workflow still contains
them. SignPath takes precedence over Azure when both are configured. Existing six-value
setups must add the separate MSI programs configuration before either platform can sign. It signs final `vX.Y.Z` tags only: a prerelease's exes carry `X.Y.Z-pre` but its MSI can
only carry `X.Y.Z`, so it can't meet the one-product-version rule. Release a prerelease with Azure
or with a separately approved Windows exception for that exact revision.

| Name | Kind | What |
|---|---|---|
| `SIGNPATH_API_TOKEN` | secret, in the `release` environment | API token of a SignPath CI user that may submit signing requests to the project |
| `SIGNPATH_ORGANIZATION_ID` | repository variable | the SignPath organization ID |
| `SIGNPATH_PROJECT_SLUG` | repository variable | the project's slug in SignPath (e.g. `glide`) |
| `SIGNPATH_SIGNING_POLICY_SLUG` | repository variable | the signing policy, e.g. `release-signing` |
| `SIGNPATH_EXES_ARTIFACT_CONFIGURATION_SLUG` | repository variable | artifact configuration for the exes, e.g. `exes` |
| `SIGNPATH_MSI_ARTIFACT_CONFIGURATION_SLUG` | repository variable | artifact configuration for the MSI, e.g. `msi` |
| `SIGNPATH_MSI_EXES_ARTIFACT_CONFIGURATION_SLUG` | repository variable | artifact configuration for the four MSI programs, e.g. `msi-exes` |

The `windows` job submits three signing requests in order. Each waits up to an hour
for approval. SignPath uses `actions: read` to verify the source workflow.

1. Link `sudoBrandino/glide` to the project as a GitHub **trusted build system**.
2. Set up three **artifact configurations** with a ZIP at the root. Restrict each to
   the product name `Glide` and the release version. Require Authenticode signing of every file.
   - `exes` accepts the `windows-exes` artifact containing `Glide.exe`, `glide-client.exe` and `glide-host.exe`.
   - `msi-exes` accepts `windows-msi-exes` with separate builds of those three files plus `glide-secure.exe`.
   - `msi` accepts the single `Glide-*-windows-x64.msi` built from the signed `msi-exes` payload.
3. A **signing policy** (`release-signing`) with manual approval by the Approvers in
   [CODE_SIGNING.md](CODE_SIGNING.md), restricted to the trusted build system and to `v*` tags
   on `main`.
4. A CI user with a submitter role on that policy; its API token is `SIGNPATH_API_TOKEN`.

Then set the variables and the secret:

```sh
gh variable set SIGNPATH_ORGANIZATION_ID --body <organization-id>
gh variable set SIGNPATH_PROJECT_SLUG --body glide
gh variable set SIGNPATH_SIGNING_POLICY_SLUG --body release-signing
gh variable set SIGNPATH_EXES_ARTIFACT_CONFIGURATION_SLUG --body exes
gh variable set SIGNPATH_MSI_EXES_ARTIFACT_CONFIGURATION_SLUG --body msi-exes
gh variable set SIGNPATH_MSI_ARTIFACT_CONFIGURATION_SLUG --body msi
gh secret set SIGNPATH_API_TOKEN --env release      # paste the token
```

## The update key

Glide installs a new version itself only if `glide-update.txt` in the release is signed with a key it knows
([design/UPDATES.md](design/UPDATES.md)). **Until the steps below are done, nobody is asked about updates and
no app updates itself**: a copy that doesn't know both keys asks nobody anything.

[`tools/glide_update.py`](../tools/glide_update.py) can sign in three ways, and an app can't tell them apart:

| | Where the key is | What is needed to sign |
|---|---|---|
| **In 1Password** (what this project uses) | two items in the maintainer's own vault, never in a file | the maintainer's computer and their fingerprint. A stolen GitHub token, a changed workflow or a server that was broken into can't sign anything |
| In a file | with a password, on a computer that builds nothing and runs no agents | that computer and the password. The most careful way, and the most work: [below](#with-the-key-in-a-file) |
| On GitHub | in the environment `update-signing` | the tag, and the approval of the reviewer. Whoever can approve as the maintainer can sign: also a program that has their GitHub login |

What 1Password doesn't protect from: both keys are in one place, so whoever gets into that account has the spare too.
And a program that runs under the maintainer's name on the same computer can ask 1Password as well. It can't answer
the question for a fingerprint, so **approve only what you have just started yourself**.

### Once

1. **Two keys.** In 1Password's app: *New Item* → *SSH Key* → *Add Private Key* → *Generate a New Key* → *Ed25519*, with
   the name `Glide update key`, and once more with the name `Glide spare key`. The first signs the releases. The second is
   the spare for the day the first one is lost or leaks. Both go into the *Private* (or *Personal*) vault, not into one that is shared
   or that a service account can read. Keep 1Password's Emergency Kit on paper: without the account both keys are gone.
2. **Public halves into the app.** The public keys (`ssh-ed25519 …`) aren't secret. As lines `current …` and `spare …` with
   the 32 bytes of the key in base64 they go to the end of [`packaging/update-keys.txt`](../packaging/update-keys.txt), as
   a pull request, `current` first. Check: `python3 tools/glide_update.py keys packaging/update-keys.txt` says
   `keys: current, spare`. Whoever has the keys that are in there decides what every Glide installs. So the tool compares
   them with those in 1Password before it signs a release.
3. **On the Mac that signs:** `brew install openssl@3 gh 1password-cli`, `gh auth login`, and in 1Password's app
   *Settings* → *Developer* → *Integrate with 1Password CLI*.

**Never sign anything with the real spare key as a test**, not even a list that you delete afterwards. Whoever gets
hold of such a list can use it at any time: every Glide that sees it stops taking releases from the first key. For
tests and rehearsals make two other key pairs.

The first release with both keys in it can't be installed by the versions before it: they know no key. From the
release after that on, Glide updates itself.

### With every release

When the draft is complete, in Terminal on that Mac:

```sh
python3 -I glide_update.py release vX.Y.Z --1password
```

Use a copy of the tool from a commit that you have read, with its checksum, never the one from the release's checkout: that
one could have been changed together with the release.

It checks that the keys in the tag's commit are exactly those in 1Password, in the same order,
that the commit is on `main`, that no newer release is out, that the two files were built by
`release.yml` from exactly this commit on GitHub's machines, and what is in the files. Then it shows the list and asks
for the version. Only then it takes the private key from 1Password, hands it to openssl without writing it to a disk, checks the
result as the apps do, and uploads it. Read the commit and the version before you type it. Close the window afterwards: for ten
minutes it may ask 1Password again. With `--no-upload` it leaves `glide-update.txt` in the folder instead. If you use several
accounts of 1Password and the release has [both kinds of keys](#a-release-with-both-kinds-of-keys), add `--account`.

**Signing approves these exact files for this version.** Before you confirm publication, *Update check* puts the signed
lists and downloads in a workflow artifact. Signed-in readers of the repository can download it even while the
release is a draft. Declining publication can't take those copies back. If you find a fault after signing, stop
and give the fix a new version number.

Then, instead of the button on GitHub:

```sh
python3 -I glide_update.py publish vX.Y.Z
```

It needs no key. A draft can change after it was signed, so this looks at all of it once more: the commit, both downloads,
where they were built, every file in the Windows one, and whether the list says exactly that. Then
[*Update check*](../.github/workflows/update-check.yml) starts the finished programs on a Mac and on Windows, and asks them which
keys they have and whether they take the list. That takes some minutes. Then it asks for the version, looks once more whether anything has changed,
publishes the draft, and fetches the list from where every Glide gets it.

GitHub may publish even if its reply never arrives. On an error sending that request the tool reads the release
again. If the status is still unknown, check the tag on GitHub. For a draft, retry `publish` only if you still
intend to publish. For a release that's out, `publish` only checks the files and the public download addresses.
It asks for no key and starts no workflow.

**Don't publish a draft without its list.** Such a release can be downloaded as always, but
Glide says *Couldn't check* instead of offering it. What people read about the new version comes from its
`CHANGELOG.md` section: the first sentence of every entry, or, better, a `### In short` list at its top.

**If the release workflow runs again** for a draft, it removes the lists. If you already signed, restore those exact
lists only for identical files. Changed files need a new version number.

**After a year without a release** apps no longer take the list as fresh. The first command with the newest release's
tag gives it a new date. Renew only an unchanged release. The tool checks the tag on `main`, the keys, both zip
attestations and the list against the downloads. With pairs it also checks the proofs, published key history,
signer, list numbers and any older lists that must stay, reads back each upload and checks the public URLs.
Renewal skips the draft workflow that starts the finished apps. If GitHub still serves the old lists, use
`publish` to check again without a key. With pairs, retrying `release` on the same Mac also reuses the pending
renewal until the public downloads match.

**Before a release goes out**, also ask: can the version before it still read every file that this one writes? If
the new one doesn't run well on somebody's computer, the old one comes back and has to live with those files.

### With the key in a file

1. **Two key pairs**, on your own computer, never on a shared one or a server. The first signs the releases. The
   second is the spare for the day the first one is lost or leaks. Each asks for a password of its own, three times:
   the third time shows that the key can be opened again. Take five or more words for each, really chosen at random
   (dice, a password manager): whoever gets the file can try a great many passwords per second.

   ```sh
   (
   set -e -o pipefail
   umask 077; mkdir ~/glide-update-keys; cd ~/glide-update-keys
   for k in current spare; do
     openssl genpkey -algorithm ed25519 -aes-256-cbc -out $k.pem
     p=$(openssl pkey -in $k.pem -pubout -outform DER | tail -c 32 | base64)
     test ${#p} -eq 44
     echo "$k $p" >> public.txt
   done
   cat public.txt
   )
   ```

   If it doesn't end with two lines, delete the folder and do it again.

   On a Mac use Homebrew's OpenSSL (`$(brew --prefix openssl@3)/bin/openssl`): the one from macOS can't make
   these keys. `glide_update.py` finds it by itself.
2. **Public halves into the app.** The two lines (`current …`, `spare …`) go to the end of
   [`packaging/update-keys.txt`](../packaging/update-keys.txt), as a pull request, `current` first. They aren't
   secret. Check: `python3 tools/glide_update.py keys packaging/update-keys.txt` says `keys: current, spare`.
   Whoever has the keys that are in there decides what every Glide installs. So compare the merged file with yours
   once more, with the copy of the tool from step 3:
   `python3 -I glide_update.py keys update-keys.txt public.txt` says `They are yours.` Comparing by eye isn't enough.
3. **A copy of the tool next to the key.** Read [`tools/glide_update.py`](../tools/glide_update.py) once and copy
   it into the folder. Sign with this copy, never with the one from a release's checkout: that one could have been
   changed together with the release. Take a new copy only after you have read what changed. Run it with
   `python3 -I`, so that Python takes no other file from the folder. `public.txt` stays there too: the tool compares
   every release with it.
4. **Put the spare away**: `spare.pem` onto something offline, apart from the first one, and its password not in
   the same place. Delete it from the folder.

With every release, on that computer: `cd ~/glide-update-keys`, then
`python3 -I glide_update.py release vX.Y.Z --key current.pem`. It compares the keys with `public.txt` and asks for the key's password
at the end; the rest is the same. For a release with [both kinds of keys](#a-release-with-both-kinds-of-keys), the ML-DSA-65
key is next to it in `current-mldsa65.pem`, and `public.txt` has both pairs, as in `packaging/update-keys.txt`.

If the key should never be on a computer with a network, `fetch` and `to-sign` make the few hundred bytes to sign on
one computer, `openssl pkeyutl -sign -rawin -inkey current.pem -in message -out signature` signs them on the other,
and `wrap` and `check` finish the list on the first. Give `fetch` and `check` your own `public.txt` as `--keys`.
For a release with both kinds of keys, `wrap` once more: sign the finished `glide-update.txt` with
`openssl pkeyutl -sign -rawin -pkeyopt context-string:glide-update-mldsa65-v1 -inkey current-mldsa65.pem -in glide-update.txt -out second`,
make `glide-update-2.txt` with `wrap glide-update.txt second`, and give `check` both files. `fetch` puts the lists that must stay as they are into its folder.
Upload all of them. `publish` finds out if one is missing or wrong.

### On GitHub instead

Only if signing on your own computer isn't possible. In this order; the last step switches it on, because naming an
environment that doesn't exist makes GitHub create one without protection.

1. Settings → Environments → *New environment* → `update-signing`. *Required reviewers*: the maintainer.
   *Deployment branches and tags* → *Selected* → a **tag** rule `v*`, and nothing else. Turn off *Allow
   administrators to bypass*.
2. The key without its password, in that environment, not in the repository and not in `release`:

   ```sh
   openssl pkey -in current.pem | gh secret set UPDATE_SIGNING_KEY --env update-signing
   ```

   For a release with [both kinds of keys](#a-release-with-both-kinds-of-keys) it needs the ML-DSA-65 key too, as `UPDATE_SIGNING_KEY_MLDSA65`.
   With only one of the two, nothing is signed.
3. `gh variable set GLIDE_UPDATE_SIGNING --body on`

Then the run of [*Update list*](../.github/workflows/update-list.yml) waits for a second approval with every release,
and does the same checks, except that it has no list of your own to compare the keys with. `publish` is the same. After a year without a release: `gh workflow run update-list.yml --ref vX.Y.Z` with the
newest release's tag. To go back to signing on your own computer, set the variable to `off` and delete the secret.

### If the key leaks or is lost, or a list was signed by mistake

**Today the only two-field file the release tool accepts is the original pair of Ed25519 keys in their original
order.** If both are safe and the problem was a bad build, leave them alone and ship a higher, corrected version.
If only the spare was lost, keep signing with the current key while preparing a replacement, provided you still
have the original public halves. The 1Password route needs both SSH items. Restore a missing item from backup.

If the current key is lost or exposed, a spare leaks, or a mistaken list needs the spare to override it, stop
normal releases. Changing a line in the two-field file or passing `--key spare.pem` won't rotate keys.
Complete the reviewed switch to [both kinds of keys](#the-second-kind-of-key) with the surviving signer and a
fresh spare, including the app readers, proofs, record and release checks. Until that is ready there is no
automatic rotation with this tool. If neither signer is safe, everyone must install the recovery release by hand.
For the switch and later releases, follow [If a pair is lost or leaks](#if-a-pair-is-lost-or-leaks).

**The Mac's signing certificate matters too.** A Mac takes an update only if it is signed like the running app. When
releases move from the self-signed certificate to a Developer ID, that one version has to be installed by hand, and
macOS asks for the two permissions again. Say so in its notes.

### The second kind of key

**You can rehearse now.** Wait for the reviews to finish before creating real keys. No release uses the
[second signature](design/UPDATES.md#a-second-signature-on-the-list) yet.

Each of the two Ed25519 keys gets an ML-DSA-65 key as its partner. The Ed25519 keys stay as they are. The partner is
another item in the same vault of 1Password, with the tag `glide-update-mldsa65`. The tool finds it by this tag and by
the Ed25519 key in it, not by its name. So leave the tag, the fields and the vault alone. When the spare moves up, only
the two SSH keys get other names. With both kinds in one account, whoever gets into that account has both.

Use the same Mac and login throughout, with OpenSSL 3.5 or newer (`brew upgrade openssl@3`). In a Glide
checkout, replace `FULL_COMMIT_ID` with the full ID of the commit you reviewed. This copies the tool to
a fresh folder outside the checkout and prints its SHA-256.

```sh
reviewed=FULL_COMMIT_ID
folder=$(mktemp -d "$HOME/glide-signing.XXXXXXXX") &&
  git show "${reviewed}:tools/glide_update.py" > "$folder/glide_update.py" &&
  cd "$folder" && shasum -a 256 glide_update.py
```

Compare the checksum with the one from the review. Run the commands below in that folder only if they match.

Before confirming either command, run `op account list --format json` and find your email address. Compare
`account_uuid` with the account ID in the prompt. The plain listing shows the user ID instead. Use that
`account_uuid` for `ACCOUNT_ID` in `op vault list --account ACCOUNT_ID` and, if you have several accounts,
add `--account ACCOUNT_ID` to both commands below. Check the vault name and ID against the prompt.
In 1Password check that both SSH items are in your own **Private** or **Personal** vault and that nobody
else has access. Cancel if either ID is wrong or the vault is shared.

1. `python3 -I glide_update.py new-keys --1password --rehearse` makes one worthless item and reads it back.
   Each retry makes another item. Delete every rehearsal item tagged `glide-update-rehearsal`, including any
   left by an interrupted run. If the rehearsal fails, stop before creating real keys.
2. `python3 -I glide_update.py new-keys --1password --dir .` says what it is going to make and asks. Up to
   there it reads only what is public. Then it makes the missing keys, reads each one back, and shows the public
   files. With `--dir` they are in that folder too.
3. The public files go into a pull request: the lines of `packaging/update-keys.txt`, all of
   `packaging/update-keys-check.txt`, and the new last line of
   [`packaging/update-key-sets.txt`](../packaging/update-key-sets.txt) with the version of the next release.

**If creation stops**, keep `~/.glide-update` on that Mac. Before asking 1Password, the tool writes
`creating-…/item.json` there with the time, account and vault IDs and both public keys. It adds the item ID
when it gets the reply and renames the folder to `key-…` after checking the item. No seed goes in the note.
The lock and notes are local. Never retry in a different home folder or on another computer.

Wait a few minutes, then retry on the same Mac with an empty output folder. The tool compares both public
keys and any recorded item ID. If it reports a known ID, a damaged note or a different key, stop and restore
the matching item or note. Keep completed `key-…` folders.

**Only for “no matching item” with “ID unknown”**, before the public files are merged, wait an hour. Sign in
to the same account on 1Password.com. Look for the named item in all vaults, the Archive and Recently Deleted.
Check the tag `glide-update-mldsa65` and the full `ed25519` and `mldsa65` fields against the note. If you
find it, restore it to the original vault if necessary and retry. If the keys disagree, stop.

If it's still absent and the only `creating-…` folder is the one for that key, move it aside and start again.

```sh
mv ~/.glide-update/creating-* ~/Desktop/
```

Before the public files are merged, the worst outcome of a late reply is two items for one key. The tool
detects duplicates when both are visible. Resolve them before merging any public files.

**What it compares with.** The keys in the finished Mac download of the newest release, which must be the ones at its tag
and in the last line of that release's `update-key-sets.txt`. The tool pins the original 1.0.0 entry for
releases that predate the record. Keep every byte of the published file, including comments. Append one line
only when keys change, naming the exact version being released. If you abandon 1.2.0 for 1.2.1 before
publication, change the version on the unpublished line to 1.2.1.

| The new key set | Who signs that release |
|---|---|
| The same two pairs | the first |
| The first pair and a new spare | the first |
| The spare moves up, with a new spare behind it | the spare that moved up |
| Two new pairs. Nobody can update by themselves, so the tool asks for a whole sentence | nobody that an installed copy knows |

**A key that was in a release never gets another partner**, and a dropped one doesn't come back. The new set would look right
everywhere but on the computers that are already installed: they know the old partner and refuse the release. So if the ML-DSA-65 key of a
published pair can't be found, the tool stops and says what it looked for. Look in the other vaults, in the archive and
under *Recently Deleted*, and put it back.

### A release with both kinds of keys

**There is none yet.** The commands are ready and stay the same two: `release` and `publish`. Which way they go depends only on
`packaging/update-keys.txt` at the tag. With exactly the two keys of 1.1.1 it is the way with one signature. With two complete pairs
every list needs both signatures. The tool refuses anything else, and nothing in the release changes that.

- **The files.** `glide-update.txt` stays for the versions that know only that name, and `glide-update-2.txt` has it inside, with the second signature.
  After each change of keys there is one more, `glide-update-3.txt` and so on: one for every line in
  [`update-key-sets.txt`](../packaging/update-key-sets.txt). Copies whose keys don't know the signer keep the last list that they can read,
  unchanged. They install that older version first and find the newest one from there. So **never delete an older
  release or its files**. The tool says which versions have to go that way, and asks for a whole sentence if some can't get there by themselves.
- **With these keys, both commands need OpenSSL 3.5** (`brew upgrade openssl@3`). They try that out first, before anything asks for a key.
- **What was signed stays in `~/.glide-update`**, with what was in the release before. All of it is public. If an upload breaks off,
  run the same command again: it goes on with those files and signs nothing. Only one of these commands runs at a time.
- **If GitHub doesn't let anybody change a published release** (immutable releases), a list can't be renewed. Then it takes a new version.

### If a pair is lost or leaks

For releases with ML-DSA-65 keys. A pair is lost as soon as one of its halves is.

| What happened | What to do |
|---|---|
| A half of the first pair is lost | The spare moves up |
| The first pair leaks, or a half of it | The same, at once |
| A half of the spare is lost | A new spare, with the next release |
| The spare leaks, or a half of it | A new spare, at once. If both halves leaked, somebody can take the first key out of use on a computer. That one then needs the newest version by hand |
| Neither pair can sign | Two new pairs. Everybody installs the next version by hand |

In 1Password rename a retired SSH item out of the way if it's still there. **For a lost spare**, keep
`Glide update key` in place and make a new `Glide spare key`. **To promote a surviving spare**, rename
`Glide spare key` to `Glide update key`, then make a new `Glide spare key`. A copy that sees a list signed by
the promoted spare permanently stops trusting the previous signer. Leave surviving ML-DSA-65 items alone.

Run `new-keys` as above. Review both public pairs, their proofs and the new record line together before tagging.
Sign with the first pair in the new file. For file-based signing, match `public.txt` to both complete pairs and
use the two private files of the first pair. If a leaked spare has already withdrawn the current signer on a
computer, install the corrected version there by hand.

## Getting the certificates and keys

### Apple (macOS)

You need a paid **Apple Developer Program** membership (USD 99 a year; an organization enrolment
needs a D-U-N-S number and shows the organization's name on the certificates, an individual one
shows the person's name). Only the **Account Holder** can create Developer ID certificates.

1. **Developer ID Application.** On a Mac, Keychain Access → Certificate Assistant → *Request a
   Certificate From a Certificate Authority* (saved to disk). At
   [developer.apple.com/account/resources/certificates](https://developer.apple.com/account/resources/certificates)
   → **+** → *Developer ID* → **Developer ID Application** (G2 Sub-CA), upload the request,
   download the certificate and double-click it. In Keychain Access → *My Certificates*, select
   "Developer ID Application: NAME (TEAMID)" together with its private key, *Export 2 items…* as
   `.p12` with a strong password. Then:

   ```sh
   base64 -i DeveloperIDApplication.p12 | pbcopy   # paste as MACOS_CERT_P12
   ```

   The team ID in parentheses is what the PPPC profile's code requirement names
   (`tools/fill-mdm-profiles.sh` reads it from a signed app).
2. **Developer ID Installer.** The same, choosing **Developer ID Installer**. Export it as a second
   `.p12` → `MACOS_INSTALLER_P12`, `MACOS_INSTALLER_PASSWORD`.
3. **App Store Connect API key.** At [appstoreconnect.apple.com](https://appstoreconnect.apple.com)
   → *Users and Access* → *Integrations* → *App Store Connect API* → *Team Keys* → **+**, name it
   (e.g. "Glide notarization"), access **Developer**. Download the `.p8` (only possible once) and
   paste its whole text as `APPLE_API_KEY_P8`; copy the **Key ID** (`APPLE_API_KEY_ID`) and the
   **Issuer ID** at the top of the page (`APPLE_API_ISSUER`). Check it locally:

   ```sh
   xcrun notarytool history --key AuthKey_XXXXXXXXXX.p8 --key-id XXXXXXXXXX --issuer <issuer-uuid>
   ```

The Developer ID certificates that Apple issues now end after about 13 months, not five years: ours on
**2028-01-24**. Renew them a month before (steps 1 and 2 again) and replace the secrets, or tag releases fail from
that day on. Signed and timestamped releases stay valid after it. Keep the `.p12` files and the `.p8` offline (a password manager), and delete the copies
you base64-encoded. If a key leaks, revoke the certificate at developer.apple.com and the API key
in App Store Connect, then replace the secrets.

### Microsoft Azure (Windows)

Azure Artifact Signing (formerly Trusted Signing) issues short-lived certificates from Microsoft's
CA and signs through an API, so there is no certificate file or hardware token to keep. It needs
an Azure subscription; the Basic tier costs about USD 10 a month (5,000 signatures). Public-trust
identity validation is available to organizations with a verifiable history and to individual
developers in supported countries (see Microsoft's current eligibility list).

1. **Signing account.** In the Azure portal, create an *Artifact Signing account* in a resource
   group, in the region closest to you; note its name (`AZURE_SIGNING_ACCOUNT`) and its
   **Account URI**, e.g. `https://eus.codesigning.azure.net/` (`AZURE_SIGNING_ENDPOINT`; the
   region must match the account).
2. **Identity validation.** Assign yourself the *Artifact Signing Identity Verifier* role on the
   account, then *Identity validation* → **New identity** → *Public*, as an organization or an
   individual. Microsoft checks the documents (often a few business days); the validated name is
   the publisher Windows shows.
3. **Certificate profile.** *Certificate profiles* → **Create** → *Public Trust*, pick the
   validated identity, name it (`AZURE_CERT_PROFILE`).
4. **App registration.** In Microsoft Entra ID → *App registrations* → **New registration**
   ("glide-release-signing", single tenant, no redirect URI). Note the **Directory (tenant) ID**
   (`AZURE_TENANT_ID`) and **Application (client) ID** (`AZURE_CLIENT_ID`). *Certificates &
   secrets* → **New client secret**; copy its **Value** (`AZURE_CLIENT_SECRET`) and put a
   reminder in your calendar before it expires (24 months at most).
5. **Role.** On the certificate profile (or the signing account) → *Access control (IAM)* →
   **Add role assignment** → **Artifact Signing Certificate Profile Signer** → assign it to the
   app registration. Nothing else needs access.

SmartScreen reputation follows the validated identity, so the first signed releases may still show
a warning for a short while until downloads build it up.

## Migrating from the old secret names

Releases up to 0.4.x used an Apple ID and an app-specific password to notarize, and passed the
identity name explicitly. The workflow no longer reads these; delete them once the new ones are in
place:

| Old secret | Replace with |
|---|---|
| `MACOS_SIGN_P12` | `MACOS_CERT_P12` (same content: base64 of the Developer ID Application `.p12`) |
| `MACOS_SIGN_P12_PASSWORD` | `MACOS_CERT_PASSWORD` |
| `MACOS_SIGN_ID` | nothing: the identity is read from the certificate |
| `MACOS_NOTARY_APPLE_ID` | `APPLE_API_KEY_P8` + `APPLE_API_KEY_ID` + `APPLE_API_ISSUER` (an App Store Connect API key instead of an Apple ID) |
| `MACOS_NOTARY_TEAM_ID` | nothing: the API key belongs to the team |
| `MACOS_NOTARY_PASSWORD` | nothing: revoke the app-specific password at account.apple.com |
| (none) | `MACOS_INSTALLER_P12`, `MACOS_INSTALLER_PASSWORD`: new, for the pkgs |
| (none) | `AZURE_*`: new, Windows signing |

Release builds no longer read the old `MACOS_SELF_SIGN_P12` or `MACOS_SELF_SIGN_P12_PASSWORD` secrets.

```sh
gh secret set MACOS_CERT_P12 --env release < <(base64 -i DeveloperIDApplication.p12)
gh secret set APPLE_API_KEY_P8 --env release < AuthKey_XXXXXXXXXX.p8
gh secret delete MACOS_SIGN_P12   # and the other old names (repository secrets)
```

**The bundle id changed too.** From the next release the apps are `dev.brandino.glide.host` and
`dev.brandino.glide.viewer` (up to 0.4.x: `io.github.sudobrandino.glide.host`). `install.sh`
and the pkg's postinstall move the LaunchAgent to the new label; macOS asks for Screen Recording
and Accessibility once more, because the grants belong to the old identifier.

## Checking a release

Before publishing the draft (for a release made under the override, expect the unsigned results
its notice lists, and check that the notice is there):

```sh
shasum -a 256 -c SHA256SUMS
spctl -a -vv -t exec Glide.app                 # accepted, source=Notarized Developer ID
xcrun stapler validate Glide-X.Y.Z-macos-universal.dmg
pkgutil --check-signature Glide-X.Y.Z-macos-universal.pkg
spctl -a -vv -t install Glide-X.Y.Z-macos-universal.pkg
gh attestation verify Glide-X.Y.Z-macos-universal.pkg --repo sudoBrandino/glide
```

```powershell
Get-AuthenticodeSignature .\Glide.exe, .\glide-client.exe, .\glide-host.exe, .\Glide-X.Y.Z-windows-x64.msi |
  Format-Table Status, SignerCertificate -AutoSize
```

Then generate the PPPC profile's code requirement from the signed host app with
`tools/fill-mdm-profiles.sh` (see [packaging/mdm/README.md](../packaging/mdm/README.md)); it
stays the same from release to release as long as the team ID does.
