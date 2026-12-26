### Fixed

- Windows and Linux: after a lost connection, a file transfer with a very long list no longer holds up the window or other transfers while it goes on. The list is hashed once instead of for every question about it.
- Windows and Linux: what waits to be handled of file transfers, pastes and game controllers has a limit, so a slow disk or a slow line doesn't make Glide use more and more memory. Large transfers of many small files work as before.
- Windows and Linux: if a list of copied files is replaced by another one with the same number, pasting starts anew. A program that still pastes from the old list never gets files of the new one under the old names.
