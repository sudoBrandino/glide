### Changed

- Windows: any PC can now show another computer's screen. Microsoft's HEVC Video Extensions and a graphics card
  that decodes HEVC are no longer needed, only better. Glide tries what the PC can decode and asks for that;
  without a graphics card the processor does it, with at most 1920 pixels in width and 60 pictures a second. If
  the extensions would make the picture sharper, **Settings → Picture and sound** says so and opens them in the Store.

### Fixed

- Windows: on a PC without Microsoft's HEVC Video Extensions, the window stayed black. Now there is a picture. If
  a decoder stops working during a session, Glide switches to another kind of video by itself, and tries the
  better one again in the next session. A driver update or waking from sleep doesn't count as a failure.
- Controlling a computer with a very large display, such as 3840 x 2560 pixels, from one
  that uses H.264: the picture is now made small enough for its decoder.
- Controlling a PC whose graphics card keeps failing at HEVC: Glide sends H.264 instead of trying forever.
