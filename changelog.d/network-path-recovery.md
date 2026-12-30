### Fixed

- Away connections can switch from the relay to direct UDP after lost probes or a router address change. If the relay drops, Glide resends pending data as soon as a direct path is ready.
- When a paired `.local` name stops resolving, Glide tries up to four distinct additional LAN addresses and keeps alternate paired ports available.
