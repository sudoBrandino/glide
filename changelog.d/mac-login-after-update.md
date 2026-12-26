### Changed

- Mac: **update from 0.9 to 1.0 when you're at the Mac.** 1.0 is signed with another certificate, so macOS asks for both
  permissions once more. `install.sh` says so before it changes anything, and asks first when you run it over SSH or
  from another computer. It also leads you to the permission for the mouse and keyboard, which macOS 27.3 no longer
  asks about by itself.

### Fixed

- Mac: after an update from 0.9 to 1.0, macOS could refuse to start Glide at the next login. Glide, `install.sh`
  and the `.pkg` now renew its entry in macOS's login items. If you replace the app by hand, **open Glide once after
  updating, before you restart**: until it has run, it can't renew anything. When you update with the `.dmg`,
  macOS may say once, right after the new Glide opens, that Glide quit unexpectedly. That's part of the renewal: click
  Ignore, Glide is running.
- Mac: uninstalling with `--purge` said that it removed the Screen Recording and Accessibility permissions, but macOS
  kept them. They are removed now, or the uninstaller says how to do it.
- Mac: opening a new Glide from the `.dmg` after quitting the old one ran it from there and installed nothing, so the old
  one was back after a restart. Glide now offers to move itself to Applications.
- Mac: when one Glide took over from another, at login or after an update, it could run without answering the installer,
  updates and other copies of Glide until it was restarted.
