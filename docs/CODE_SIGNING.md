# Code signing policy

Free code signing provided by [SignPath.io](https://about.signpath.io), certificate by
[SignPath Foundation](https://signpath.org).

This policy covers the Windows files that Glide releases are signed with SignPath Foundation's
certificate: `glide-client.exe` (the Windows viewer), `glide-host.exe` (the Windows host) and the
`Glide-<version>-windows-x64.msi` installer. The Mac apps are signed separately with Glide's own
Apple Developer ID and notarized by Apple.

## What gets signed

Only files built from this repository's source by its GitHub Actions
[release workflow](../.github/workflows/release.yml), from a `vX.Y.Z` tag on a commit in `main`:

1. The `windows-build` job runs the Rust tests and cross-builds the exes from source on a
   GitHub-hosted runner (`tools/release.sh viewer-build`).
2. The `windows` job, in the protected `release` environment, signs those exes, builds the MSI
   from them, and signs the MSI.
3. The `publish` job writes `SHA256SUMS`, records a GitHub
   [build provenance attestation](https://docs.github.com/actions/security-for-github-actions/using-artifact-attestations)
   for every download, and creates a **draft** release that the maintainer reviews before
   publishing it.

Every signing request is approved by hand (see the roles below). Builds made anywhere else
(pull-request dry runs, local builds) are never signed with this certificate. Every signed file
carries the product name `Glide` and the release's version in its Windows file properties.

Glide contains no third-party binaries: everything in the signed files is compiled from this
repository and from the open source Rust crates in [`windows/Cargo.lock`](../windows/Cargo.lock),
which are all under OSI-approved licenses.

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

Glide changes the system only when you ask it to, and says what it will change first. See
[PRIVACY.md](PRIVACY.md#system-changes) for the list.

## Uninstalling

See [INSTALL.md](INSTALL.md#6-uninstall) for every way Glide can be installed.

## Reporting a problem

Report a security problem as described in [SECURITY.md](../SECURITY.md). Report a misuse of
the SignPath Foundation certificate to support@signpath.io.
