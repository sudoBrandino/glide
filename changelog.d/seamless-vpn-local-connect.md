### Changed

- **All viewers (iOS, Mac, Windows, Linux):** when connecting to a paired Bonjour (`.local`) computer over a VPN with no direct LAN route, Glide now starts racing pinned-key fallbacks immediately instead of waiting for mDNS to time out, tries the bare short hostname so VPN DNS search domains resolve automatically, and keeps learning the host's IP and unicast DNS name even when connected through a fallback or direct path.
