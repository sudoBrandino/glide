### Fixed

- Mac: files that are being copied without a session count as "Glide is in use". That goes for a window with another
  computer's files as well as for a computer that copies files from or to this Mac. Installing or removing Glide asks
  first instead of cutting them off (unattended it stops, or leaves the running Glide alone), the switch **Allow this
  computer to be controlled** asks before it turns off, and the Glide that starts at login waits until they are copied.
  A window that is only open is never in the way.
