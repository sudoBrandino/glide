# Code signing policy

How Glide's downloads are built, who approves them, and how to check one.

**Status today:** the Windows files (`Glide.exe`, `glide-client.exe`, `glide-host.exe` and the
`.msi`) are not code-signed, so SmartScreen shows an unknown publisher; the app in the Microsoft Store
is signed by Microsoft. The Mac app is signed with an Apple Developer ID and notarized by Apple. Before
1.0 it had the project's own certificate, "Glide Release Signing", and macOS blocked it the first
time. Each release's notes say how its files are signed.

Signed or not, every download is built from this repository by GitHub Actions, listed in the
release's `SHA256SUMS`, and has a build attestation.

## Check a download

```sh
gh attestation verify Glide-<version>-windows-x64.msi --repo sudoBrandino/glide
```

This confirms that the file was built from this repository by its release workflow. It works for every
file in a release. [INSTALL.md](INSTALL.md#1-verify-the-download) also shows how to compare a file
with `SHA256SUMS`. On Windows, `Get-AuthenticodeSignature` (or the file's Properties → Digital
Signatures) shows whether a file is signed and by whom.

## How a release is built

Only from this repository's source, by its GitHub Actions
[release workflow](../.github/workflows/release.yml), from a `vX.Y.Z` tag on a commit in `main`:

1. On separate GitHub-hosted runners, `rust-test` runs the Rust tests while `windows-build`
   cross-builds two separate sets of programs from source. `tools/release.sh viewer-build` produces
   the portable build. `tools/release.sh msi-build` includes Secure Screens and its service in the
   all-users installer. Both jobs must pass before signing.
2. The `mac` and `windows` jobs run in the protected `release` environment, which waits for the
   maintainer's approval in GitHub. They build and package the apps, and sign them when signing is
   set up. No signing credential is available outside these two jobs.
3. The `publish` job writes `SHA256SUMS`, records a GitHub
   [build provenance attestation](https://docs.github.com/actions/security-for-github-actions/using-artifact-attestations)
   for every download, and creates a **draft** release that the maintainer reviews before
   publishing it.

4. After that, the maintainer signs the list `glide-update.txt` on a computer of their own, with a key that is
   nowhere on GitHub ([RELEASING.md](RELEASING.md#the-update-key)). The tool that does it first checks the
   attestations of the downloads, for exactly the tag's commit. Glide installs a new version only if this list names it, with its exact size and hash
   ([UPDATES.md](design/UPDATES.md)).

Builds made anywhere else (pull-request dry runs, local builds) are never published as releases. The
exes carry the product name `Glide` and the release's version in their Windows file properties.

The exes are compiled from this repository and the open source Rust crates locked in
[`windows/Cargo.lock`](../windows/Cargo.lock) (all under OSI-approved licenses), with Rust's
standard library and the MinGW-w64 toolchain, whose runtime is linked in statically. The MSI packs
those exes and is built with the [WiX Toolset](https://github.com/wixtoolset/wix) (MS-RL,
OSI-approved), whose firewall extension adds its own native custom-action DLL to the MSI; that
upstream binary is included as WiX ships it.

## Team roles

Glide has one maintainer, who holds every role:

| Role | Who | What it means |
|---|---|---|
| Authors | [Brandon Wilcox (@sudoBrandino)](https://github.com/sudoBrandino) | may change the source in this repository without further review |
| Reviewers | [Brandon Wilcox (@sudoBrandino)](https://github.com/sudoBrandino) | reviews every pull request from anyone else before it is merged |
| Approvers | [Brandon Wilcox (@sudoBrandino)](https://github.com/sudoBrandino) | approves each release in the `release` environment, before anything is packaged or signed |

Every team member must use multi-factor authentication for GitHub.

## Privacy policy

See [PRIVACY.md](PRIVACY.md). In short: this program will not transfer any information to other
networked systems unless specifically requested by the user or the person installing or operating
it.

## System changes

Glide changes the system only as part of something you choose. [PRIVACY.md](PRIVACY.md#system-changes)
lists each change and how you are told about it.

## Uninstalling

See [INSTALL.md](INSTALL.md#6-uninstall) for every way Glide can be installed.

## Reporting a problem

Report a security problem as described in [SECURITY.md](../SECURITY.md).
