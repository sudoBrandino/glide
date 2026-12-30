### Fixed

- On Windows, `install.ps1` checks release files before closing Glide and attempts to restore replaced files if installation or the version check fails. It protects unreadable or concurrently edited settings and guards against accidental downgrades when installing the latest release.
- The Windows MSI reports invalid values for its five on/off switches before replacing an existing installation.
