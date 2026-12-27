# The film

The sources of Glide's film: about 27 seconds, 1920 × 1080, 60 pictures a second, made with
[Bloodshot](https://github.com/anomalyco/bloodshot) 0.1.1 (MIT). There are square and upright versions
and a short loop, all from the same files. Nothing here is part of the apps, and CI doesn't build it.

| File | What it is |
|---|---|
| `glide_film.blood` | The film. What it says and when it cuts stands at the top. |
| `glide_layout.blood` | Where the camera stands in each format, and where the screens are then |
| `glide_set.blood` | The devices in 3D, as neutral shapes; gives the backdrops |
| `desktops.html` | The three made-up desktops |
| `window.html`, `pictures.py` | Put Glide's windows and the desktops into the exact size they are shown in |
| `screens/` | Pictures of Glide itself |
| `build.sh`, `backdrops.sh`, `render.sh` | Build, render the backdrops, render the films |

## Rendering it

You need Bloodshot's source with its toolchain (its README says how; the download for Linux has only the
viewer), FFmpeg, Python 3 and a headless Chromium. A graphics card isn't needed. Bloodshot wants
FFmpeg 8.1; with 8.0, take the `alpha_mode` lines out of `src/linux/backstep.h` and `linear_writer.c`.

```sh
./build.sh ~/bloodshot        # glide_set and glide_film
./backdrops.sh                # 13 pictures, one to three minutes each on 24 cores
./pictures.py                 # everything on the screens, under a minute
./render.sh launch-wide       # the film; about seven minutes. render.sh lists the others
```

Everything lands in `img/` and `out/`, which Git ignores. To look at single moments:
`./glide_film --stills out/stills --at 4.3s,22s`. A rough draft takes under a minute:
`./glide_film --draft --no-verify --render out/draft.mp4`.

`./glide_film --lint` checks movement and type. It counts every picture that runs past the frame as
an error, which happens here on purpose, and small type while it is still fading in. The film is also
quieter than its target for music.

## Which film for what

- **`launch-*`: without the phone.** For Glide 1.0, as long as the iPhone app isn't in the App Store.
- **`phone-*`: with the phone.** For the day the iPhone app is there.
- **`loop`**: 8 seconds without words or sound. GitHub plays the `.webp` in a README; the website
  can use the `.webm` and `.mp4`.

These films are not for the App Store, which wants recordings of the app itself.

## Rules

- **Glide's windows are real.** They come from the app's own code (`screens/screens.patch` has the
  tests that draw them, for the 1.0 sources; run them with `GLIDE_UI_SHOTS=folder cargo test film`).
  In shot 3 the box with the six digits is a cut-out of that window, enlarged for a moment.
- **The iPhone's picture is real,** from the app's own test run (`ios.yml`).
- **Everything else is made up:** desktops, names, keys and the code. No real computers, addresses
  or people, no logos, wallpapers or screens of other companies.
- No numbers about speed, no comparisons, and nothing Glide can't do in the version the film is for.
  Linux is marked as a preview.

## Where things come from

| What | Source | Licence |
|---|---|---|
| Plus Jakarta Sans, Inter, JetBrains Mono | `../fonts` | SIL OFL 1.1 |
| Logo | `../logo` | Glide's own |
| Devices, desktops, pointer | drawn here in code | Glide's own |
| Clicks and tone | made by code in `glide_film.blood` with Bloodshot's synthesizer, no recordings | Glide's own |
| Textures, photos, music | none | |
