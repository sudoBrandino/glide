# Display management on a Mac host

By default, **Display Mode → Automatic** keeps the Mac's physical resolution and the viewer
scales the picture. With no physical display online, Glide normally creates a
[virtual display](VIRTUAL_DISPLAY.md).

## Black bars or missing edges

A wide desktop fitted into a taller window leaves bars above and below. A narrower desktop
leaves bars at the sides. To see the whole desktop with smaller bars, turn the device or
reshape the viewer window to match the desktop's proportions.

- **Edges cut off on iPhone or iPad?** Choose **More → Whole picture**. To enlarge the picture,
  pinch or choose **Zoom in** or **Fill height** when offered. Pan to see the edges. These
  controls change your view without requesting a new Mac display mode.
- **Higher stream resolution still leaves bars?** On Automatic with a physical monitor,
  **Stream resolution** limits video detail and preserves the desktop's shape.
- **Want to change the Mac's resolution?** In a desktop viewer, open **Display Mode** on
  Mac or **Mac display mode** on Windows and Linux. **Crisp**, **Retina** and **Smooth** can switch
  the monitor to a supported mode for this session. An exact fit depends on the monitor.
  Check the current mode under **Display Mode → Mac display** in the host's Glide menu.

## Match iPad

When the picture is on the iPad itself, open **More → Match iPad**.

- **Resize this Mac display…** asks macOS to fit your current desktop to the window. The
  monitor may flash and windows may move. **Match iPad and remember** saves the choice for
  this pairing and display. The resolution change is temporary.
- **Fit virtual display** resizes Glide's existing virtual desktop with 2× backing. To add
  one alongside a monitor, open Glide's **Settings → Display** on the Mac. Enable
  **Use a virtual display sized to the viewer**, choose **Add a Virtual Display** and reconnect.
- **Fit whole desktop** stops matching and scales the picture locally, even on older hosts.
  **Use default zoom** stops matching and returns to your usual zoom preference.

**Bars after rotation or Split View?** With matching enabled, Glide waits 0.8 seconds for
the usable window size to settle, then requests a desktop based on its size in points.
Turning the iPad doesn't rotate the Mac monitor. The keyboard, pinch zoom and stream quality
don't trigger a new [match request](PROTOCOL.md#33-display-preference-v13).

**No matching mode?** A physical screen needs a readable mode within 3% of the window's aspect ratio.
Even a match can leave small margins. A 1024×768 desktop in 1024×748 usable points leaves about
13 points on each side. If no mode fits, Glide shows the whole desktop and retries when the
window shape changes. Try landscape or a wider window.

**Resize option missing?** Check that you can control the Mac desktop, the display isn't
mirrored and **Display Mode** isn't **Don't Change**. Physical matching also requires
**Restore Mode on Disconnect** and pauses after a manual mode change. Fixed-size virtual
displays can't follow the window.

## Wrong monitor or missing windows

Choose the monitor by name in **Displays** on iPhone or iPad, **Display** in a desktop
viewer, or **Streamed Display** in Glide's menu bar on the Mac. Turn off **Show All Displays**
to return to one viewer window. A virtual display is a separate workspace. Select the original
monitor to find your windows, or move them to the virtual display on the Mac.

Switching monitors ends the old iPad match. Choose **Resize this Mac display…** again
for the new monitor. On desktop, Glide applies the session's display mode to the new screen.

## Return the Mac to normal

- **After Match iPad**, choose **Fit whole desktop**, switch displays or disconnect.
  Glide tries to restore the mode saved before the first match, even after several rotations.
- **After Crisp, Retina or Smooth**, leave **Display Mode → Restore Mode on Disconnect**
  enabled (the default). Choose **Automatic** while connected to restore now, or disconnect
  and allow 10 seconds for a possible reconnect. **Don't Change** leaves the current mode
  in place until then.
- **Still at the wrong resolution?** Reconnect the original monitor if needed. In the Mac's
  Glide menu, choose **Display Mode → Restore … Now** if a saved mode is listed. Otherwise
  choose the resolution in **System Settings → Displays**. Glide respects manual changes.
- **Still seeing an extra display?** Choose **Settings → Display → Use Physical Displays**
  in Glide on the Mac and disconnect. Allow 10 seconds by default. With a physical screen
  online, you can also choose **Virtual Display → Remove Virtual Display Now** when idle.
  Glide normally keeps a headless Mac's only screen.

## Why: the bug this replaces

Up to Glide 0.8.2 the defaults were:

1. `virtualDisplay.whenMonitorAttached: "mirror"`. With any external monitor attached, Glide
   created a `CGVirtualDisplay` and made the monitor mirror it for the whole session. Screens
   flashed on connect and on every resize, and windows were shuffled.
2. `display.mode: "automatic"` switched the physical display's hardware mode
   (`CGConfigureDisplayWithDisplayMode`) on connect and again on every `ViewSize` from the
   Windows viewer, so resizing the viewer window re-moded the Mac's monitor.
3. Closing the lid mid-session created a virtual display after 0.5 s without checking again
   whether it was still wanted. Reopening the lid left the virtual display alive (the lifecycle
   ignored display changes while a viewer used it), which gave black screens and odd mirroring.

All three are fixed by the model below.

## The reference model: Jump Desktop (Fluid)

Jump Desktop's Fluid protocol is the closest product to Glide (a remote desktop to a Mac with
physical displays attached). What its documentation says, and what Glide takes from it:

- **Host Displays.** Jump's Display menu has a mode that "uses the host computer's existing
  displays — no virtual displays created", and the viewer picks which host display to show
  ([Using the Display menu and virtual displays in Fluid sessions][jump-display]). Glide's default
  is this mode: it captures the physical displays directly, the viewer picks and switches between
  them (PROTOCOL.md §3.5 `DisplayList` / `SelectDisplay`), and the physical screens stay as they
  are through connect, resize, switch and disconnect.
- **Virtual displays.** Jump describes virtual displays as "software displays that Jump asks the
  host to create for the duration of your session", useful when "the host is headless (no physical
  monitor attached)" ([same article][jump-display]). They are an explicit choice in Jump's
  Displays menu ([Virtual Displays changelog][jump-vd]). Glide creates one automatically only
  while the Mac is headless, and otherwise only when you pick **Add an extra virtual display**.
  Jump's changelog notes that "once virtual displays are engaged Jump will replace the host's
  physical monitors with virtual monitors" ([Virtual Displays changelog][jump-vd]); Glide's opt-in
  instead places the virtual display *beside* the physical ones and never mirrors or hides them.
- **Resolution.** Jump's viewer offers "Match Display Resolution", which resizes the remote desktop
  to the local window, and "Match @ Retina" ([same article][jump-display]). To stop Jump from
  changing the host's resolution, its support article says to set the connection's Resolution to
  "Same as remote computer" ([How do I prevent Jump from changing my screen
  resolution][jump-noresize]). Glide's default for **physical** displays is that second setting:
  the viewer fits the picture, and the host can scale the capture down to meet stream and
  codec limits (`ViewSizeLimits.captureSize`). Glide's virtual display matches the viewer's
  resolution by default. Changing a physical display's mode (Crisp, Retina, Smooth or
  Match iPad) is opt-in.
- **Privacy Mode (curtain).** Jump's Privacy Mode "blanks out the host machine's physical displays
  and blocks inputs from physical keyboard and mice attached to the machine", and "will also
  automatically lock computer after a user's remote session ends"; it is turned on from the
  viewer with **Remote ▸ Privacy Mode** ([Privacy Mode for Fluid][jump-privacy]). It is a separate
  feature from choosing which display to stream. Glide's **Hide this Mac's screen** is also
  separate from fitting the picture or switching monitors.

[jump-display]: https://support.jumpdesktop.com/hc/en-us/articles/45768818796813-General-Using-the-Display-menu-and-virtual-displays-in-Fluid-sessions
[jump-vd]: https://changelog.jumpdesktop.com/virtual-displays-pbTZC
[jump-noresize]: https://support.jumpdesktop.com/hc/en-us/articles/360036955511-How-do-I-prevent-Jump-from-changing-my-screen-resolution
[jump-privacy]: https://support.jumpdesktop.com/hc/en-us/articles/18250305826573-Privacy-Mode-for-Fluid

## Glide's implementation

**The rule:** Glide never mirrors, rearranges or re-modes a physical display on its own. It creates a
virtual display by itself only while the Mac is **headless**: no physical display is online, for example a
Mac mini with no monitor or a MacBook with its lid closed. Anything else is an explicit choice, and Glide
restores what it changed on disconnect by default.

### Which display is streamed

These defaults assume virtual displays are enabled and the viewer hasn't selected a display.

| Displays online on the Mac | `whenMonitorAttached` | What Glide streams | Changed on the Mac |
| --- | --- | --- | --- |
| One or more physical (monitor, built-in panel, both) | `"stream"` (default) | the main display or the one pinned with `--display` | nothing |
| None (headless, or lid closed without a monitor) | any | a virtual display at the viewer's size and refresh rate | a virtual display exists while it is needed |
| One or more physical | `"extend"` (opt-in) | a virtual display beside the physical ones (made main if `makeMain`) | the extra display and, optionally, which display is main |

Under **With a physical display attached** in Settings → Display, the choices are
**Use Physical Displays** and **Add a Virtual Display**. The **Virtual Display** menu
spells out both choices. There is no mirror option.

A change of this choice applies from the next connection. The connected viewer keeps the choice
its session began with (`VirtualDisplayLifecycle.monitorMode(configured:)`): switching from
`"extend"` to `"stream"` mid-session leaves its virtual display in place until it disconnects
(later display changes don't remove it), and switching from `"stream"` to `"extend"` creates
none before then (closing the lid still creates the headless display, as in any stream session). An idle display follows the new choice at once.

**Make it the main display** (`makeMain`) is latched the same way
(`VirtualDisplayLifecycle.makeMain(configured:)`): turning it on or off mid-session changes
nothing until the viewer reconnects, so the session's windows, menu bar and Dock don't jump between
displays while it streams. While either choice differs from the connected session's, the menu bar
and Settings show "Applies from the next connection" under it.

`host.json` written by Glide 0.8.2 or earlier may still say `"whenMonitorAttached": "mirror"`. It
is read as `"stream"`, and the host logs once at startup that mirroring is no longer supported. The
file isn't rewritten; the next choice in the menu replaces the value.

### Display mode of a physical display

`display.mode` (menu **Display Mode**, Settings ▸ Display, or the viewer's per-session
`SetDisplayPreference`):

| Preference | Physical display | Virtual display |
| --- | --- | --- |
| **Automatic** (default) | untouched; the viewer scales the picture | sized to the viewer (Crisp, or the 4K choice for 4K-class viewers) |
| **Crisp / Retina / Smooth** | Glide chooses from supported modes and restores by default | that style |
| **Don't Change** | untouched | given a first mode once, never changed |

`DisplayModePolicy.switchesPhysicalDisplay` covers these general preferences. Match iPad separately checks the particular display and its available modes. `DisplayModeController`
checks it before choosing any mode for a physical display and logs once per display and session:

```
display: keeping physical display 2 in its current mode (automatic leaves physical displays untouched)
```

Going back to Automatic mid-session after an explicit Crisp/Retina/Smooth switch restores the
display's own mode at once (with "restore on disconnect" on), instead of waiting for the
disconnect.

A mode changed by hand (System Settings) mid-session wins until disconnect: Glide stops switching
the display and doesn't restore over it, now or at disconnect. Picking Automatic or Don't Change
afterwards keeps that mode, and so does changing the 4K-viewer option; only a new explicit Crisp,
Retina or Smooth choice switches again (`DisplayModePolicy.manualOverride`, unit-tested).

A controlled Windows PC or Linux computer fits its screen by itself, by other rules:
[design/FITTED_SCREEN.md](design/FITTED_SCREEN.md).

### Lid close and lid open

The virtual display lifecycle (`VirtualDisplayLifecycle`, GlideCore, unit-tested) follows the
physical displays:

1. **Lid closes mid-session, no external monitor.** The last physical display goes offline. Glide
   waits for the display changes to settle for `headlessCreateDelay` (1.8 s instead of the usual
   0.5 s; a newer change restarts the wait), so a lid that is closed and reopened quickly, or a
   monitor that blinks during a mode change, creates nothing. Then it creates the virtual display
   for the connected viewer, which keeps streaming on it.
2. **The lid reopens while that display is being created.** When the creation finishes, Glide
   checks again whether a virtual display is still wanted (`created(wanted:)`). A physical display
   is back, so the new display is discarded (`.discard`) and the viewer streams the physical
   display.
3. **The lid reopens (or a monitor is plugged in) mid-session.** With `"stream"`, the virtual
   display is removed once the display changes have settled for `settleDelay` (0.5 s; a newer
   change restarts the wait), even though a viewer is connected (`displaysChanged` returns
   `.destroy` in `.inUse` when it is no longer wanted). Releasing it clears `ActiveDisplay`'s
   virtual display, so the session re-captures the physical display in one step and sends an
   updated `DisplayList` / `DisplayChanged`. With `"extend"` the viewer keeps its virtual display.
4. **Lid closed, monitor unplugged, idle.** Unchanged: an idle headless virtual display is kept
   (removing the Mac's only screen would leave it with none) and removed when a physical display
   comes back.

### Never a mirror

- `VirtualDisplayTopology.choose` has no mirror outcome. With `"stream"` it never rearranges
  anything (no mirror, no "make main"); only `"extend"` with `makeMain` moves the main display.
- On every display change, `VirtualDisplayLayout.reconcile` ends any mirror involving the virtual
  display: a physical display that mirrors it (`.unmirror`, for example the built-in panel coming
  back in a mirror set when the lid opens) and, while a viewer streams it, the virtual display
  mirroring a physical one (`.unmirrorVirtual`).
- An idle always-on virtual display (`lifetime: "always"` with `"extend"`) still hides behind the
  main monitor by mirroring *it* (the virtual display is the mirror slave; the monitor is
  untouched). That hiding is undone before any viewer streams the display.

### Saved modes and recovery

- Every arrangement change is made `.forSession`, so nothing survives logout.
- Before switching a physical display for Crisp, Retina, Smooth or Match iPad, Glide saves
  its mode in `host.json` (`display.restore`) with the display identity. If a match or
  its verification fails, Glide tries to restore the original mode.
- Glide tries pending restores on graceful exit. After a crash, it allows 30 seconds at
  startup for a viewer to reconnect. It discards saves known to predate the last reboot.
- Upgrading from 0.8.2 or earlier with a mirror or a restore still pending: the existing cleanup
  paths remain. A monitor still mirroring a Glide display is un-mirrored, and its saved mode
  (`display.restoreFromMirror`) is restored once macOS has settled it, regardless of "restore on
  disconnect" ([VIRTUAL_DISPLAY.md](VIRTUAL_DISPLAY.md), "Mirroring: what macOS really does").

## Code map

- `mac/Sources/GlideCore/VirtualDisplayPolicy.swift`: `VirtualDisplayMonitorMode` (`stream`,
  `extend`), `VirtualDisplayConfig` (`hadLegacyMirror`), `VirtualDisplayLifecycle` (`created(wanted:)`,
  `displaysChanged`, `displaysChangedDelay`), `VirtualDisplayTopology`, `VirtualDisplayLayout.reconcile`.
- `mac/Sources/GlideCore/DisplayModePolicy.swift`: `DisplayModePolicy.switchesPhysicalDisplay`.
- `mac/Sources/glide-host/VirtualDisplay.swift`: creating, removing and arranging the virtual
  display.
- `mac/Sources/glide-host/DisplayModeController.swift`: the physical-display guard and restores.
- Tests: `mac/Sources/glide-selftest/VirtualDisplayTests.swift`, `HostSettingsTests.swift`,
  `main.swift` (policy checks), and `glide-host --selftest-ui`.
