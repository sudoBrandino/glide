# Design: the toolkit for Glide's own windows (Windows and Linux)

Status: **decided, 2026-12-23.** Applies to the computer list, Settings, dialogs, prompts and menus.
The session's video window and its D3D11 rendering are not part of this; what lies over the video
(the bar, notes, connection details, status) is drawn with the same look into see-through pictures
(`ui/session.rs`), which the renderer blends over the video as textures.

## Decision

Glide draws its windows itself, with the **egui core** (0.38, MIT OR Apache-2.0) for layout, text
and input, and three thin pieces of its own:

| Piece | Where | What it does |
|---|---|---|
| Look and views | `windows/src/ui/` | The brand's colors, type and icons, Glide's controls, and the windows' contents. No operating system calls apart from finding a font. |
| Painter | `windows/src/ui/raster.rs` | egui's shapes to pixels in memory, on the CPU: rounded boxes directly, the rest as triangles. |
| Window | Windows: `windows/src/win/ui_window.rs`; Linux: its own | One native window: pixels out; mouse, keyboard, input method, clipboard, scale and accessibility in. |

`ui::surface::Surface` is the seam: a size, a scale and events go in; `0xAARRGGBB` pixels, the
cursor, the input method's position, clipboard text, an AccessKit tree and "paint again in x ms"
come out. A Linux window needs nothing else from it: the pixels are what `wl_shm` calls
XRGB8888, and the tree goes to `accesskit_unix`. No winit, `eframe`, `wgpu` or OpenGL.

## Numbers

One real window (the computer list at 920 × 620) in each toolkit, built with MSVC in Glide's
release profile, on GitHub's Windows runner, which has no GPU. Eight starts; the time is from
starting the process to the first correct pixel, and the first start of each reads from a cold
disk, so the median counts.

| | egui core + own painter | Slint 1.19.1 | iced 0.14.0 | gpui 0.3.0 |
|---|---|---|---|---|
| License | MIT OR Apache-2.0 | GPL-3.0, royalty-free or paid | MIT | Apache-2.0 |
| Exe | 5.3 MB | 11.9 MB | 4.7 MB | 12.9 MB |
| First frame (median) | 109 ms | 114 ms | 122 ms | 170 ms |
| Memory (working set / private) | 20.5 / 5.7 MB | 24.4 / 5.6 MB | 22.9 / 6.9 MB | 39.0 / 21.1 MB |
| CPU when idle | 0 | 0 | 0 | 47 ms in 5 s |
| Seen by UI Automation | yes | yes | **no** | not in this test |
| Packages in the lock file (all platforms) | 105 | 533 | 230 | 583 |

The runner's times are close to each other and noisy; they rule nothing out. What decided:

- **It fits the program Glide is.** Glide has its own message loops, modal windows, a tray icon and
  a pipe. The other three own the event loop and the window. Here a dialog stays a Win32 window
  with a Win32 loop, so owner, focus, single instance, the Store package and the tray behave as
  before.
- **Nothing new in the process.** No graphics driver starts for a settings window, and the exe
  adds one import outside `\KnownDlls`, `uiautomationcore.dll` (CI plants libraries beside the exe).
- **Accessibility is in it.** egui describes every frame through AccessKit.
- **The same pixels everywhere.** The tests draw the real windows on Linux without a screen, in
  dark and light and at every scale.
- **The license** asks for nothing in the app or on the website.

## Rejected

- **Slint**: the best of the finished toolkits, and the runner-up. The exe is twice the size, the
  royalty-free license wants an attribution in the app or on a public page, and winit owns the loop.
- **iced**: a screen reader sees an empty window (UI Automation found no elements).
- **gpui**: starts Direct3D for every window, so it is the slowest to start and takes twice the
  memory; it has no text field of its own, and is the largest dependency tree.
- **WinUI 3** (`windows-reactor`): needs the Windows App Runtime installed or shipped beside the
  exe, is a preview, and does nothing for Linux.
- **Our own Direct2D layer**: Windows only; text fields, focus and accessibility would all be ours
  to write.

## Text

Glyph outlines are rasterised at their exact size with four horizontal sub-pixel positions and
light hinting, in grayscale, as WinUI 3 does. How much coverage becomes ink then depends on the
text's color, with DirectWrite's own formula and defaults (`raster::Tone`), so light on dark and
dark on light have the weight they have elsewhere in Windows. Compared with DirectWrite itself, the
same words have 97 to 101.5% of its ink, in both looks and at 100 to 200%.

A name in Arabic or Hebrew is put in its order, its cursor and selection included, by
`ui/bidi.rs`; egui alone lays out left to right. Glide's own text is English.

Icons are drawn once for each size and half pixel, as coverage in egui's texture, and then copied
like a letter (`ui/icons.rs`).

## Repainting

Each frame is compared with the last one shape by shape, and only the areas that differ are drawn
again (`Surface::draw`; a test checks that the pixels are the same as after a full repaint). Large
areas are shared out among a few threads. Without input or motion there is no frame at all: 0 ms of
processor time in 5 s on GitHub's Windows runner, with a working set of 28 MB at 100% and 34 MB at
150%.

Frames of the computer list there, which has no GPU, with forty computers in it, from the event to
the pixels in the window (ms):

| | 980 × 680 p50 / p95 | 3840 × 2160 at 150% p50 / p95 |
|---|---|---|
| Pointer over the rows | 0.8 / 1.3 | 0.8 / 1.2 |
| Scrolling | 1.6 / 1.8 | 2.6 / 2.9 |
| Resizing | 2.6 / 2.9 | 4.9 / 8.6 |

A 120 Hz screen gives 8.3 ms. `cargo test --release --lib win::ui_window -- --ignored --nocapture`
measures them on a PC, and `ui::computers::tests::motion` without a window anywhere.

## Size

Glide.exe grows by 3.4 MB, from 6.6 to 10.0 MB (MinGW, as released): about 0.45 MB is fonts, the rest
egui, its text shaping and font reading, and AccessKit. Two things in `Cargo.toml` keep it there; a plain
build would be 2 MB bigger:

- `lto = "fat"` and one codegen unit. A release build takes about a minute longer.
- What only draws a letter for the first time (`vello_cpu`, `harfrust`, `skrifa` and theirs) is built for
  size. Each letter is kept after that, so it doesn't show in the frames above.

## What it costs

- Controls are drawn, not native, so contrast themes, text size, "animation effects" off, keyboard
  use and input methods are Glide's job. Each is in `ui/` or the window, and tested.
- The brand's fonts are in the exe (0.45 MB after leaving out unused characters). Other scripts
  come from the system's fonts, read when a character needs one.

## Updating egui

The version is pinned exactly in `windows/Cargo.toml`, since Glide uses the parts below the ones
egui's own windowing covers. To move to a new one:

1. Read its changelog for `RawInput`, `Event`, `PlatformOutput`, `TexturesDelta`, `ClippedShape`
   and `FontProvider`. `Surface` handles each of them itself.
2. Run the tests in `src/ui`. They cover partial repaints, the text tone and the brand's colors.
3. Save the pictures before and after (`GLIDE_UI_SHOTS=folder cargo test --lib ui::`) and compare
   them: text position, weight and line height are where a new version shows first.
4. Compare the size of Glide.exe: a renamed crate loses its line in `[profile.release.package]`.
5. Check that `accesskit_windows` uses the same `accesskit` version as egui.
6. On Windows, type through an input method (Japanese) and read a window with Narrator: neither has
   an automatic test.
