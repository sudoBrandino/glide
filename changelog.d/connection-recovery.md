### Changed

- Mac, Windows and Linux viewers suggest what to check when a connection or pairing fails. The Mac viewer points to Local Network settings if access is denied. Desktop diagnostics distinguish retries from sessions that never received video.

### Fixed

- Windows and Linux viewers reconnect after 20 seconds without a ping reply, even if video keeps arriving. When only dialing, retries start a second apart and back off to 30 seconds. **Reconnect** skips the wait.
- Mac, iPhone and iPad viewers send pings twice a second. A busy Mac window no longer holds them up.
- When a paired `.local` name stops resolving, viewers can try up to four additional LAN addresses and other paired ports.
- With a meeting point, Glide can retry a direct UDP connection after lost probes or a router address change. If the relay drops, pending data can continue over the direct path.
