### Added

- **Computers nearby.** Start pairing on the other computer, and it shows up in **Add a computer** on Windows
  and on the Mac: one click fills in its name and address. On Linux, `glide connect` without an address lists the
  computers nearby and asks which one. As before, the six digits decide. Glide opens no port for this and looks only
  while you add a computer. In another network, or over Tailscale, type the address.
- While its pairing window is open, and only then, a computer announces its name in the local network, so that
  the device you pair can find it. The announcement stops when the window closes or a device is paired.
  [What it contains](docs/PRIVACY.md).
