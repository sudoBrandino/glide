### Added

- An address without a port just works: Glide looks for a Mac, a Windows PC and a Linux PC there at the same time,
  remembers where it was found, and goes straight there from then on. Before, Windows and Linux took every such
  address for a Mac's, and the Mac took it for a Windows PC's.
- Computers found on Tailscale: every Mac, Windows PC and Linux PC is listed, on every system. Before, Windows
  listed only Macs, and the Mac listed only Windows PCs.
- Windows and Linux: the list of computers says which system a paired computer runs.

### Changed

- Texts no longer take the other computer for a Mac, or for a PC, where it can be either.

### Fixed

- From one Mac to another, ⌘ and ⌃ no longer arrive swapped: ⌘C copies there, too.
