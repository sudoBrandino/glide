### Fixed

- Windows and Linux viewers reconnect when the host stops answering pings even if video keeps arriving. With reverse connect off, they retry a dropped connection after a second and space out repeated attempts. Reconnect skips the wait.
- Mac viewers keep sending pings while the window is busy. Mac, iPhone and iPad viewers send them twice a second to reduce dropped sessions and early key releases on slow connections.
