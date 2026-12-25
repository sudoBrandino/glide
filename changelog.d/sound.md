### Added

- Controlling a Linux computer: its programs can use the microphone of the computer you sit at, for calls and
  dictation. **Use your microphone** in the menu turns it on; it is off in every new session. While it's on, a
  microphone stays in the bar, red while a program over there listens, and the Linux computer shows a notification.
  Either side can turn it off, and it goes off by itself when your computer is locked or sleeps. Needs this version
  on both computers. Windows PCs and Macs [can't take a microphone yet](docs/design/MICROPHONE.md).
- Sound over slow or distant connections is compressed (Opus) and takes about a tenth of the bandwidth. Glide
  decides that by itself. On a fast local network it stays uncompressed. Needs this version on both computers.

### Fixed

- Sound no longer breaks up for a moment when the network is uneven. How much waits now follows the network: less
  than before on a cable, as much as needed on Wi-Fi or far away, and short gaps are covered up.
