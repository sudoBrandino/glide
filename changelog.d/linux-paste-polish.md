### Changed

- **Windows and Linux viewers (file paste):** if a paste waits more than 5 seconds without data from the other computer, Glide now shows a notice explaining that a Mac on the other side may be asking for permission to read the files (matching the Mac viewer).

### Fixed

- **Linux (`glide host`):** running `glide host` (or `glide host status`) in a terminal while Glide's window is open now queries the running app for the host's live status instead of silently omitting the address, key, active connection, and update lines.
- **Linux viewer (GNOME, multiple displays):** shortcut inhibition is now requested only when each display window gains focus (and kept while active), avoiding stacked GNOME "inhibit shortcuts" dialogs when several display windows open at once.
