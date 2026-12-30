# Display management on a Mac host

How Glide treats the Mac's own displays while a viewer is connected: which display is streamed,
when a virtual display exists, when (if ever) a physical display's mode changes, and what happens
when the lid closes or a monitor is plugged in mid-session. The virtual display's internals are in
[VIRTUAL_DISPLAY.md](VIRTUAL_DISPLAY.md).

**The rule:** Glide never mirrors, rearranges or re-modes a physical display on its own. Physical
displays (external monitors and a laptop's built-in panel alike) are streamed as they are. A
virtual display is created automatically only while the Mac is **headless**: no physical display
is online, for example a Mac mini with no monitor or a MacBook with its lid closed and no external
monitor. Anything else is an explicit opt-in, and every opt-in change is undone on disconnect.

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
  the viewer fits and scales the picture, and the host only scales the capture down when it is
  wider than the viewer's stream-resolution cap (`ViewSizeLimits.captureSize`). Matching the
  viewer's resolution is what Glide's virtual display does by construction (it is created at the
  viewer's size), so a headless Mac or the "extend" opt-in still gets a pixel-exact desktop.
  Changing a physical display's mode (Crisp, Retina, Smooth or Match iPad) is opt-in, and the mode is always
  restored on disconnect.
- **Privacy Mode (curtain).** Jump's Privacy Mode "blanks out the host machine's physical displays
  and blocks inputs from physical keyboard and mice attached to the machine", and "will also
  automatically lock computer after a user's remote session ends"; it is turned on from the
  viewer with **Remote ▸ Privacy Mode** ([Privacy Mode for Fluid][jump-privacy]). It is a separate
  feature from choosing which display to stream. Glide doesn't have it yet; it would be its own
  opt-in feature, and display streaming never blanks, mirrors or locks the physical screens as a
  side effect.

[jump-display]: https://support.jumpdesktop.com/hc/en-us/articles/45768818796813-General-Using-the-Display-menu-and-virtual-displays-in-Fluid-sessions
[jump-vd]: https://changelog.jumpdesktop.com/virtual-displays-pbTZC
[jump-noresize]: https://support.jumpdesktop.com/hc/en-us/articles/360036955511-How-do-I-prevent-Jump-from-changing-my-screen-resolution
[jump-privacy]: https://support.jumpdesktop.com/hc/en-us/articles/18250305826573-Privacy-Mode-for-Fluid

## Glide's implementation

### Which display is streamed

| Displays online on the Mac | `whenMonitorAttached` | What Glide streams | Changed on the Mac |
| --- | --- | --- | --- |
| One or more physical (monitor, built-in panel, both) | `"stream"` (default) | the physical display the viewer selects (default: the main display) | nothing |
| None (headless, or lid closed without a monitor) | any | a virtual display at the viewer's size and refresh rate | a virtual display exists while it is needed |
| One or more physical | `"extend"` (opt-in) | a virtual display beside the physical ones (made main if `makeMain`) | the virtual display, and the main display while streamed; restored on disconnect |

The menu bar (**Virtual Display ▸ With a Physical Display Attached**) and Settings ▸ Display offer
exactly these two choices: **Use physical displays (virtual display only when headless)** and
**Add an extra virtual display alongside physical displays**. There is no mirror option.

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

### Match iPad

**More → Match iPad** uses a session-only request ([protocol §3.3](PROTOCOL.md#33-display-preference-v13)).
The iPad sends the window in points after safe insets and 0.8 seconds of stable layout.
Rotation and Split View count. The keyboard, pinch zoom, stream resolution and encoder changes
do not. The Mac keeps its configured stream limit.

- **Resize this Mac display** asks before changing a physical screen. The iPad remembers
  that choice for this pairing and display. The Mac must allow control and restore on
  disconnect. *Don’t Change*, a mirror set or a manual override prevents switching.
  Glide prefers a matching desktop shape and readable logical size, with Retina backing
  when possible. Up to 3% difference allows for safe insets. For example, a 1024×768 mode
  fits inside 1024×748 points with about 13 points on each side. Wider differences leave
  the Mac alone and the iPad fits the entire picture with borders.
- **Fit virtual display** sizes Glide’s existing display at 2× backing. With a monitor attached
  this is an extended workspace and requires the Mac’s **Add an extra virtual display**
  setting. Existing windows stay on their own displays. A fixed size is honored.
- **Fit whole desktop** releases the match and scales the picture locally. It works without
  host support. **Use default zoom** returns to the iPad’s zoom preference.

A failed switch or read-back, a change of display, or leaving the session ends the temporary
mode. The original physical mode is saved before the first switch and kept across resizes.
A manual mode change on the Mac takes precedence over restoring it.

### Display mode of a physical display

`display.mode` (menu **Display Mode**, Settings ▸ Display, or the viewer's per-session
`SetDisplayPreference`):

| Preference | Physical display | Virtual display |
| --- | --- | --- |
| **Automatic** (default) | untouched; the viewer scales the picture | sized to the viewer (Crisp, or the 4K choice for 4K-class viewers) |
| **Crisp / Retina / Smooth** | opt-in: switched to the matching mode, restored on disconnect | that style |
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

### Restore guarantees

- Every arrangement change is made `.forSession`, so nothing survives logout.
- A physical display's mode is changed only by an explicit Crisp/Retina/Smooth choice. Its own mode
  is saved first (host.json `display.restore`, by §3.5 identity) and restored on disconnect, on
  Quit, Restart and termination signals, and at the next start after a crash.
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
