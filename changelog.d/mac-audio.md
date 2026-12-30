### Changed

- Mac hosts stop sending audio after a second of digital silence and resume when sound returns.

### Fixed

- Mac viewers play short sounds through to the end and discard old audio when the host changes channel count or stops sending sound.
- On Windows, playback and sound capture follow the default output device. When the output returns, playback catches up with the picture. A Windows viewer sharing its microphone with a Linux host follows the default input for calls.
