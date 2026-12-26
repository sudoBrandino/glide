### Fixed

- Mac: after an update from 0.9 to 1.0, macOS could refuse to start Glide at the next login, because 1.0 is signed with
  another certificate. Glide, `install.sh` and the `.pkg` now renew its entry in macOS's login items. If you replace the
  app by hand, **open Glide once after updating, before you restart**: until it has run, it can't renew anything.
