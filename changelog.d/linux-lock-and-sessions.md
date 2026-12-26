### Fixed

- Linux: after Glide locked a desktop with hyprlock or swaylock, because the other computer asked for it or because a hidden screen ended, the right password was refused at that computer. Now it unlocks.
- Linux: if PipeWire stopped during a session and didn't come back, nobody could connect any more after that session ended, until Glide was started again.
- Linux: on desktops that ask before another computer may see the screen, the answer is heard also if the desktop's portal only started, or started again, after Glide began to listen.
- Omarchy: Glide notices that Omarchy's own lock is already starting, and doesn't start it again.
