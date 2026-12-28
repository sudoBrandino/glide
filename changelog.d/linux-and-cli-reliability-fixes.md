### Fixed

- **Linux host:** closing a session no longer waits for another PipeWire retry tick when PipeWire is unavailable.
- **Linux viewer:** decoded frames that arrive while all Wayland buffers are busy are retained and painted once a buffer frees, and unplugged monitors are removed on `wl_registry::global_remove` instead of leaving stale duplicates behind.
- **Windows and Linux viewer:** the `the host's screen` log entry now includes `unsure` when the host reports an uncertain screen state.
- **macOS:** `install.sh --uninstall --purge` and `glide-uninstall --purge` remove the full `dev.brandino.glide.host` preference plist, and `glide-probe` handles `--help` and rejects unknown options instead of treating them as a hostname.
