### Fixed

- Computers paired via Bonjour (`.local` names) now reconnect automatically over L3 VPNs (such as WireGuard) and across VLANs on iPhone, iPad, Mac, Windows, and Linux: Glide remembers the computer's unicast DNS name (via reverse lookup) and private LAN IP(s) with its pin, and falls back to them when `.local` can't resolve while still requiring the pinned key.
