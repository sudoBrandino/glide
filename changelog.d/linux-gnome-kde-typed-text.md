### Added

- **Linux host (GNOME, KDE, and portal):** supports typed text (`InputText`, e.g. from iPhone/iPad keyboards or "Type the clipboard") using the desktop's own keyboard layout via evdev keycodes and modifiers, including live layout selection on KDE and preserving viewer-held Shift.

### Fixed

- **Linux host (portal):** closes an open portal permission prompt immediately if the viewer disconnects before it is answered, and drops ended portal sessions outside the state lock.
