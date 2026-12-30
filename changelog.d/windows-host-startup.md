### Changed

- Windows logs identify the process that stopped and, when available, the source location or exception code. [Troubleshooting](docs/USER_GUIDE.md#troubleshooting) explains where to look.

### Fixed

- On Windows, Glide keeps existing sign-in entries if it can’t save settings during migration. It waits for the host to start before opening pairing and retries if a host it started fails to report its status within a minute.
