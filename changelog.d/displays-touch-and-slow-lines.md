### Fixed

- Windows and Linux: touch and pen on a second display follow the same rules as on the first. While the other computer shows a screen that takes no input, they are held back, and a finger or pen that is still down afterwards starts anew.
- Windows: a full-screen window that comes to a monitor with another scale fills that monitor. It became too small or too large.
- Linux: a picture that is larger than any display no longer ends the session.
- Windows and Linux hosts: a pen is always lifted at the end, also when the system refuses to lift a finger.
- Windows and Linux hosts: a window for files stays connected on a very slow line while something still arrives.
- Windows and Linux hosts: links in the file window that lead to what it doesn't show all look the same.
- `install.ps1` understands an IPv6 address without a port and checks whether the Mac answers there.
