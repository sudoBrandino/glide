### Added

- Two computers in the same network now talk to each other directly, even if a VPN is on or the saved address is the
  VPN's. Glide tries the direct way first and takes the usual one if there is none. Nothing to set.
  [How it works](docs/WINDOWS_HOST.md#the-direct-way-comes-first)
- You pair two computers once. At a new address, or with another name, Glide knows a paired computer by its key,
  connects without a new code and tells you which one it is. Two entries for the same computer can be combined.

### Changed

- Unpairing a computer forgets it at every address it was reached at.
