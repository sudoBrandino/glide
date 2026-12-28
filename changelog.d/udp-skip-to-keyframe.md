### Changed

- **UDP video (all viewers):** after packet loss or a brief network pause, viewers now skip past incomplete older frames as soon as a newer base keyframe arrives complete instead of waiting for the older frames' deadlines (~200 ms faster pause recovery).
