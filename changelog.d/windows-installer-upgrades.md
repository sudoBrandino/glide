### Fixed

- On Windows, `install.ps1` checks the release files before closing Glide and rolls back file changes if replacement or the new app's version check fails. It also leaves unreadable or concurrently edited settings alone and prevents an accidental downgrade when installing the latest release.
- The Windows MSI reports invalid values for its five on/off switches before replacing an existing installation.
