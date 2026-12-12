# Code signing policy

Free code signing provided by [SignPath.io](https://about.signpath.io), certificate by
[SignPath Foundation](https://signpath.org).

This policy covers the Windows files that Glide releases sign with SignPath Foundation's
certificate: `Glide.exe` (the Windows app), `glide-client.exe` and `glide-host.exe` (small
programs that start `Glide.exe`, for shortcuts and scripts made for 0.7) and the
`Glide-<version>-windows-x64.msi` installer. The Mac apps are signed separately, with Apple's
tools.

**Status:** Glide is applying to SignPath Foundation. The release workflow is ready to sign with
SignPath once the project is set up there. Until then, Windows releases are signed with
another certificate or not at all; a release whose Windows files are unsigned says so at the top of
its notes. `Get-AuthenticodeSignature` (or the file's Properties → Digital Signatures) shows
whether a file is signed and by whom.

## What gets signed

Only files built from this repository's source by its GitHub Actions
[release workflow](../.github/workflows/release.yml), from a `vX.Y.Z` tag on a commit in `main`:

1. The `windows-build` job runs the Rust tests and cross-builds the exes from source on a
   GitHub-hosted runner (`tools/release.sh viewer-build`).
2. The `windows` job runs in the protected `release` environment, which waits for the
   maintainer's approval in GitHub. It sends the exes to SignPath, builds the MSI from the signed
   exes, and sends the MSI. Each SignPath signing request is approved separately, in SignPath, by
   an Approver.
3. The `publish` job writes `SHA256SUMS`, records a GitHub
   [build provenance attestation](https://docs.github.com/actions/security-for-github-actions/using-artifact-attestations)
   for every download, and creates a **draft** release that the maintainer reviews before
   publishing it.

Every signing request is approved by hand (see the roles below), in GitHub and in SignPath.
Builds made anywhere else (pull-request dry runs, local builds) are never signed with this
certificate. Every signed file
carries the product name `Glide` and the release's version in its Windows file properties. Only
final `X.Y.Z` releases are signed with this certificate: a prerelease's exes carry `X.Y.Z-pre`
while Windows Installer can only hold `X.Y.Z`, so the two can't match.

The two exes are compiled from this repository and the open source Rust crates locked in
[`windows/Cargo.lock`](../windows/Cargo.lock) (all under OSI-approved licenses), with Rust's
standard library and the MinGW-w64 toolchain, whose runtime is linked in statically. The MSI packs those
two signed exes and is built with the [WiX Toolset](https://github.com/wixtoolset/wix) (MS-RL,
OSI-approved), whose firewall extension adds its own native custom-action DLL to the MSI; that
upstream binary is included as WiX ships it, not signed by this project.

You can check a download against its provenance:

```sh
gh attestation verify Glide-<version>-windows-x64.msi --repo sudoBrandino/glide
```

## Team roles

Glide has one maintainer, who holds every role:

| Role | Who | What it means |
|---|---|---|
| Authors | [Brandon Wilcox (@sudoBrandino)](https://github.com/sudoBrandino) | may change the source in this repository without further review |
| Reviewers | [Brandon Wilcox (@sudoBrandino)](https://github.com/sudoBrandino) | reviews every pull request from anyone else before it is merged |
| Approvers | [Brandon Wilcox (@sudoBrandino)](https://github.com/sudoBrandino) | approves each release for signing, in the `release` environment and in SignPath |

Every team member must use multi-factor authentication for GitHub and for SignPath.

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

Report a security problem as described in [SECURITY.md](../SECURITY.md). Report a misuse of
the SignPath Foundation certificate to support@signpath.io.
