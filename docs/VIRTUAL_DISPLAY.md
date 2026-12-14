# Virtual display

Glide uses a **virtual display** when the Mac is headless (no physical display online: a Mac mini
without a monitor, or a laptop with its lid closed and no external monitor), and, as an opt-in
(`whenMonitorAttached: "extend"`), beside your physical displays. With a physical display online
Glide streams it as it is by default and never mirrors it ([DISPLAY_MANAGEMENT.md](DISPLAY_MANAGEMENT.md)).
The virtual display is a monitor whose pixel size and refresh rate match the viewer, captured 1:1.
That gives:

- **No downscale.** The Mac renders exactly the pixels the viewer shows. Without it, a Mac driving
  a 4K monitor at "looks like 2304×1296" renders 4608 px wide, and ScreenCaptureKit downsamples
  that to the viewer's 2560.
- **The viewer's refresh rate.** A 120 Hz or 144 Hz viewer gets a 120/144 Hz panel, so a change
  waits about 4 ms on average for the next composite instead of 8 ms at 60 Hz
  ([LATENCY.md](LATENCY.md), hypothesis b).
- **No mode switching of your monitor** to fit the viewer, and no BetterDisplay or HDMI dummy plug
  on a headless Mac.

| Viewer monitor | Display Mode | Virtual display |
| --- | --- | --- |
| 2560×1440 @ 144 Hz | Automatic | 2560×1440 at 1x, 144 Hz |
| 3840×2160 @ 120 Hz | Automatic (4K → Retina) | looks like 1920×1080, HiDPI, 3840×2160 px, 120 Hz |
| 3840×2160 | Automatic, "More Space" | looks like 2560×1440, HiDPI, 5120×2880 px (the encoder scales to 3840) |
| 2560×1440 | Retina | looks like 1280×720, HiDPI, 2560×1440 px |
| 3440×1440 | Automatic | 3440×1440 at 1x |

It uses a private macOS API. If the API is missing or fails, Glide logs why, shows it in the menu
(**Virtual Display ▸ Status**), and streams the physical display as before.

**Opting out:** untick **Virtual Display ▸ Use a Virtual Display Sized to the Viewer** in the menu
bar, or set `"virtualDisplay": {"enabled": false}` in host.json. Glide then always streams the
Mac's physical display. Its mode changes only if you pick Crisp, Retina or Smooth under **Display
Mode** (Automatic leaves physical displays untouched), and is restored on disconnect.

## What you see on the Mac

**With a physical display online** (an external monitor, the built-in panel, or both; the default
`whenMonitorAttached: "stream"`): Glide creates no virtual display. It streams the display the
viewer selects, as it is: no mirroring, no rearranging, and with Automatic no mode switch. The
viewer scales the picture (a 16:10 panel shows with thin bars on a 16:9 viewer). Built-in panels
and external monitors are treated alike.

**Without a physical display** (headless, or a laptop with the lid closed and no external
monitor): the virtual display is the Mac's only screen, so it is the main display by itself. It is
kept when the viewer disconnects, because removing the Mac's only screen would leave it with none.

**The lid closes or opens during a session:** when the last physical display goes away, Glide
waits 1.8 s for the change to settle, then creates the virtual display for that session. When a
physical display comes back (lid reopened, monitor plugged in), the virtual display is removed
once the change has settled for 0.5 s (a newer change restarts the wait), even mid-session, and
the session streams the physical display again. A lid reopened while the display was still being
created discards it. See
[DISPLAY_MANAGEMENT.md](DISPLAY_MANAGEMENT.md), "Lid close and lid open".

**With `"extend"`** (opt-in: **Add an extra virtual display alongside physical displays**): while a
viewer is connected, the virtual display sits beside your monitors and, with `makeMain` (the
default), is the main display (menu bar, Dock, new windows). Both choices are taken when the viewer
connects: changing either mid-session applies from the next connection (the menu bar and Settings
say so), so windows don't jump between displays while you work. When the viewer disconnects, Glide
waits `keepAliveSeconds` (10 s) in case it reconnects, then restores the arrangement and removes
the display. Every arrangement change is made `.forSession`, so nothing survives logout.

**If your main monitor already matches the viewer exactly** with `"extend"` (same points and
pixels, for example a 4K monitor at "looks like 1920×1080" and a 4K viewer on Retina), Glide
streams the monitor directly and creates nothing.

### Why physical displays are streamed as they are

| Option | Remote viewer sees | Windows | Your monitor | Verdict |
| --- | --- | --- | --- | --- |
| **Stream the physical display** (default) | everything, at the monitor's own size, scaled by the viewer | untouched | untouched | nothing on the Mac flashes, moves or changes mode |
| Extend (+ make main), opt-in | an extra desktop with the menu bar and Dock; your windows stay on the monitor | new windows open on the virtual display | untouched | useful for a second, pixel-exact workspace |
| Mirror (the default up to 0.8.2, removed) | every window | shrunk to the viewer's desktop | mirrored, in a mode macOS picks | flashed screens and shuffled windows on connect and resize |

`host.json` from 0.8.2 or earlier may still say `"mirror"`: it is read as `"stream"` and the host
logs that once at startup. `"stream"` means no virtual display at all while a physical display is
online, even with `lifetime: "always"`: an idle always-on display is removed when you pick it (or
when a physical display comes back), and created again when the Mac is headless.

Sleep: a session keeps the displays awake (as before). When idle, the displays sleep normally.

## Configuration

`~/Library/Application Support/Glide/host.json`. Every key is optional:

```json
"virtualDisplay": {
  "enabled": true,
  "lifetime": "session",
  "keepAliveSeconds": 10
}
```

| Key | Default | Meaning |
| --- | --- | --- |
| `enabled` | `true` | Master switch. `false` opts out. A `--display N` pin also turns the default off; set `true` explicitly to use both. |
| `whenMonitorAttached` | `"stream"` | `"stream"`: physical displays are streamed as they are; a virtual display only while the Mac is headless, always-on included. `"extend"`: a virtual display beside your physical displays while a viewer is connected. The legacy `"mirror"` is read as `"stream"`. |
| `makeMain` | `true` | `"extend"` only: make the virtual display the main display (menu bar, Dock, new windows) while it is streamed. A change applies from the next connection. |
| `lifetime` | `"session"` | `"session"`: created when a viewer connects, removed `keepAliveSeconds` after it leaves (kept while it is the only display). `"always"`: created at launch and kept; when idle it hides behind your main monitor (the virtual display mirrors the monitor, which is untouched), so it adds no invisible desktop area. Not with `"stream"` while a physical display is online. |
| `keepAliveSeconds` | `10` | After a disconnect, keep the streaming arrangement this long, so a quick reconnect changes nothing. `0` = at once. |
| `refreshRate` | unset | Panel refresh rate in Hz (24–240). Unset: the viewer's monitor refresh rate (ClientHello `max_fps`, which the Windows viewer fills from its monitor), else 120 Hz. If macOS refuses the rate, Glide uses 60 Hz. |
| `width`, `height` | unset | Fixed panel size in pixels instead of the viewer's size. |

Glide's capture rate is capped by `--fps` / `GLIDE_FPS` (default 120) and by the viewer's
refresh rate. The panel refresh cuts the compositor wait either way.

HiDPI or 1x follows the **Display Mode** policy (`"display"` in host.json, the menu, or the
viewer's per-session choice): Crisp gives a 1x panel at the viewer's size, Retina a HiDPI panel
whose pixels match the viewer, Smooth a HiDPI panel that looks like two-thirds of the viewer, and
Automatic picks Crisp, or the "Automatic on 4K Viewers" choice for 4K-class viewers. On a
physical display Automatic changes nothing; only Crisp, Retina and Smooth switch its mode. "Don't
Change" gives a new display the Automatic mode once and never changes it afterwards. No protocol
messages were added: ClientHello (`view_w`, `view_h`, `max_fps`), `ViewSize` and
`SetDisplayPreference` drive it.

The display picker (PROTOCOL.md §3.5) lists it as "Glide Virtual Display", and **Automatic** (the
viewer's `SelectDisplay(0)`, the Mac menu's **Streamed Display ▸ Automatic**) means the virtual
display. Precedence, in
`ActiveDisplay`: the session's explicit selection, then the virtual display while it is online,
then the `--display` pin, then the main display.

## Lifetime: what macOS really does (macOS 27.3, M3 Pro)

Measured with short-lived displays on the owner's Mac (WindowServer log in brackets):

1. **Releasing the `CGVirtualDisplay` object removes the display at once while any display is
   awake** [`CGXVirtualDisplayDestroy` … `Remove N from the console display set`]. That holds after
   several re-applied settings, HiDPI toggles and child-process mode queries, and after mirroring.
   Process exit (or a crash) removes it the same way.
2. **While every display sleeps, removal is deferred.** WindowServer logs `Deferred hotplugs cannot
   be processed in a non-wake state`, then `CGXVirtualDisplayDestroy … not found`. The display
   stays online, **even after the creating process exits**, until the next display wake, when
   WindowServer removes it. This is what left display 10 behind after the first real-hardware
   self-test: the OMEN was asleep with the lid closed. Waking the displays (any user activity, or
   `caffeinate -u -t 2`) removed displays 10 and 11 at once, without a logout.
3. **Re-applying settings does not pin the display**, and neither do mode queries from another
   process. The older report that a mode switch keeps a display until its process exits
   (go-macos/virtualdisplay) did not reproduce. Glide still never switches the virtual display's
   mode with `CGConfigureDisplayWithDisplayMode`; it only re-applies its own settings.
4. **A second display with the same vendor/product/serial can't be created while a leftover one
   is pending removal** [`CGXVirtualDisplayCreate … no displayID available`]; `initWithDescriptor:`
   returns nil.
5. **When the master of a mirror set is removed, macOS dissolves the set and can leave the former
   slave in a default mode.**

What Glide does about it:

- One display at a time per host process. It is created when a viewer connects, resized by
  re-applying settings within limits of at least 6K (6144×3456 px), so moving the viewer to a
  bigger monitor doesn't re-create it, and kept through `keepAliveSeconds`.
- It is removed only when idle, and **only while a display is awake**. If every display is
  asleep at that moment, Glide takes it out of service (it is no longer streamed or listed) and
  releases it at the next display wake, or reuses it if a viewer connects first.
- Before releasing, Glide always ends any mirror explicitly (Glide no longer creates one, but a
  host upgraded from 0.8.2 or earlier, or macOS itself, may leave one) and restores your monitor's
  mode. That
  includes Quit, Restart, `SIGTERM` (`launchctl`, install scripts) and `SIGINT`: Glide ends the
  mirror and removes the display first, waits about 1.5 s for macOS to give the monitor a mode of
  its own (a restore before that is undone by macOS), restores the saved mode synchronously, and
  only then exits. The wait runs from the last time the monitor stopped mirroring, so a Quit right
  after a session ended still waits out the rest of the 1.5 s. `display.restore` is cleared only
  once the switch succeeded; a failed switch is retried at the next start. A wedged main queue
  still exits 10 s after the signal (launchd sends `SIGKILL` after 20 s). A mode Glide switched on
  a monitor it streamed directly (virtual display off) is restored on exit too.
- If ending the mirror fails, Glide still forgets the mirror (removing the display ends it) and
  restores the monitor's mode once it settles. While every display sleeps, removal is deferred, so
  the monitor stays a mirror slave: Glide then keeps the saved mode and restores it after the
  displays wake and the display is really gone. A monitor that mirrors **any** Glide display (ours,
  or one macOS kept after an earlier process exited while the displays slept) is never restored
  until that mirror ends.
- At startup and before creating a display, Glide looks for a leftover Glide display (same
  vendor/product). If one exists, it wakes the displays (a connecting session wakes them anyway),
  waits up to 3 s for macOS to finish the removal, and then uses serial 2 if serial 1 is still
  taken.
- A leftover can only come from a process that exited while every display slept. It is harmless:
  nobody can see it, and it disappears at the next wake, or at logout or reboot.

## Reading the mode back

macOS doesn't always apply single-mode settings exactly as asked, so Glide checks what it got:

- **The creating process gets nothing useful from CoreGraphics or AppKit for its own virtual
  display.** `CGDisplayCopyDisplayMode` and `CGDisplayCopyAllDisplayModes` return nothing, and
  `NSScreen.screens` doesn't list it, even with a run loop. That is why the first real-hardware
  self-test failed its AppKit checks: they were the wrong check, not a broken display. Inside the
  creator, ScreenCaptureKit's `pointPixelScale` also reports 1.0 for a HiDPI virtual display.
- **Other long-running processes are unreliable too.** A process without an AppKit event loop
  gets no mode for a display that appeared after it started. One with `NSApplication.run()` sees
  it, but kept a stale mode after a later re-apply.
- **A fresh process always reports the truth**, and `CGDisplayBounds` (points) is correct
  in-process.
- **The first settings applied to a never-seen identity are sometimes ignored.** macOS picks a
  default instead: 1x at twice the size, or HiDPI for a 1x request. Applying the same settings
  again fixes it.
- `CGDisplayIsOnline` and `CGDisplayIsActive` return **-1** for a removed display ID in some
  processes, so Glide compares with `== 1`, not `!= 0`.

So after every create or re-apply, Glide:

1. polls `CGDisplayBounds` until it shows the planned looks-like size, re-applying the settings
   once after 2 s if it doesn't;
2. reads the pixel size from a child process (`glide-host --list-display-modes ID`, about 100 ms,
   off the main thread);
3. records that mode (`ActiveDisplay.mode(of:)`), which capture, input mapping, cursor scale,
   `DisplayInfo` and the menu use, and posts a screen-parameters notification so the session
   re-captures at that size.

If the child can't run, matching points mean the plan.

## Mirroring: what macOS really does

Glide no longer mirrors a physical display onto the virtual one (up to 0.8.2 that was the
default). What follows still matters for cleaning up after such a mirror (a host upgraded
mid-session, or macOS bringing the built-in panel back in a mirror set when the lid opens) and for
the idle always-on display hiding behind the main monitor. Measured with two virtual displays
standing in for a monitor. The self-test repeats this, and no physical display is touched:

- Mirroring, un-mirroring and swapping master and slave each work as one display-configuration
  transaction.
- **macOS switches the slave to a mode matching the master.** The master keeps its mode. When the
  mirror ends, macOS gives the slave its *persisted* preferred mode back. That need not be the mode
  it had: a `.forSession` switch, or a new display's first default, is lost. So Glide remembers your
  monitor's mode before mirroring (persisted in host.json `display.restore`, so a crash is covered
  by the startup restore) and puts it back if macOS didn't.
- A restore that is already pending for the monitor is **never overwritten** by the next mirror:
  the pending mode is the monitor's own, while the current one may already be the mirrored mode (an
  earlier mirror whose restore failed or is still due, or a mode switch while the display was being
  created). If a restore for another connected display is pending, the monitor's mode isn't saved
  (one slot); a pending restore for a display that is no longer connected is replaced.
- The saved mode records the monitor by its §3.5 identity (`display.restoreIdentity`: vendor,
  model, serial), because display IDs are reused after a reboot or a replug. At startup and on
  every restore Glide finds the monitor by identity: the same ID with the same hardware, else the
  same vendor/model/serial, else (no serial) the only display with that vendor/model; never a
  different monitor that got the old ID. Files written before this (`display.restoreDisplay`
  only) still work by the bare ID. A restore whose monitor isn't connected is kept until it is.
- The restore matches **size and refresh rate** (within 0.5 Hz), so a 165 or 240 Hz monitor that
  mirrored a 60 Hz virtual display comes back at 165/240 Hz. If that rate no longer exists, the same
  size at the closest rate is used.
- Settings applied to a mirror slave take effect only once it is master again.
- **macOS's own mode change after the mirror ends is not a manual change.** About 1.5 s after the
  mirror ends, macOS switches the monitor to its persisted mode. Glide records when each mirror
  ends (`MirrorSettle`) and, until the mirror-ended restore has run plus a 1 s grace (at most 10 s),
  treats mode changes on that monitor as macOS settling it (logged as `settled to … after the
  mirror ended`). Other restores of that monitor (the session's restore-on-disconnect, for
  example) wait for the mirror-ended one, because a restore before macOS settles is undone. If
  macOS changes the monitor again after the restore, Glide re-applies it once, 1 s later.
- A mode saved before a mirror (`display.restoreFromMirror`) is your monitor's own mode. It is
  restored regardless of "restore on disconnect" and is never dropped as a manual change. A manual
  change only drops a restore saved by Glide's own mode switch (virtual display off).

## Display changes

Glide re-evaluates the virtual display 0.5 s after a burst of display changes (monitor plugged or
unplugged, lid opened or closed), or 1.8 s when no physical display is online and no virtual
display exists yet (`headlessCreateDelay`: the lid just closed), so a brief transition creates
nothing:

- **The last physical display went away** while a viewer is connected (lid closed, monitor
  unplugged): a virtual display is created for the session. If a physical display is back by the
  time the creation finishes, the new display is discarded.
- **A physical display came back** (monitor plugged in, lid opened): with `"stream"`, the virtual
  display is removed, also while a viewer uses it; the session re-captures the physical display.
  With `"extend"`, a connected viewer keeps it; an idle per-session display is removed and an idle
  always-on one is hidden behind the new main monitor.
- **A monitor in the arrangement went offline** (the idle display was hidden behind it, or a
  legacy mirror): Glide forgets it without a display-configuration transaction on the offline
  display (one would fail the whole transaction), and restores its saved mode once it is back.
- **A mirror involving the virtual display appears** (macOS can bring the built-in panel back in
  its mirror set when the lid opens): Glide ends it and restores the monitor's mode. While a viewer
  streams the virtual display, Glide also ends a mirror of the virtual display onto a physical
  one. It never adopts a mirror.
- **Changes while the display is being created** are recorded and handled once the creation
  finishes, with the displays online then. An always-on display with `"stream"` that was being
  created headless when a monitor was plugged in is removed, not left on standby.
- If hiding the idle display behind the monitor is refused, Glide leaves it extended and retries
  the hide after 2, 5 and 15 s, then at the next display change.

## How it fits in

- `GlideCore/VirtualDisplayPolicy.swift` holds the pure logic, which `glide-selftest` unit-tests:
  - `VirtualDisplayConfig`: host.json and the refresh-rate choice.
  - `VirtualDisplayPlan`: the mode for a viewer, the 6K creation limits, and the "monitor already
    matches" check.
  - `VirtualDisplayLifecycle`: create, resume, standby and destroy; what a finished creation
    sets up (decided by the phase when it finishes, not when it started); display changes, and
    those that arrive during a creation; "stream" with a physical display online (`wanted`, also
    re-checked when a creation finishes); the display-change settle delay; when connecting
    viewers may be answered (`mayAnswer`: no creation or resume in flight); the standby retry.
  - `VirtualDisplayTopology`: extend or alone (never a mirror).
  - `VirtualDisplayLayout`: the arrangement, and `reconcile` for displays that went offline and
    for any mirror involving the virtual display.
  - `ModeRestore` and `DisplaySettings`: which display a saved mode belongs to (by identity),
    whether a mirror may save one, the restore match (size and refresh rate), what a manual mode
    change does (`manualChange`), when a monitor is held by a mirror, and the exit wait.
  - `MirrorSettle`: monitors that just stopped mirroring (macOS settling vs. manual changes).
  - `DisplayModeInfo.parseListing`: the child read-back.
- `CGlideVirtualDisplay` is a small Objective-C target that wraps the private classes (see "API
  surface").
- `glide-host/VirtualDisplay.swift` (`VirtualDisplayManager`) creates, resizes, arranges and
  removes the display, and reads its mode back.
- `ActiveDisplay` prefers the virtual display while it is online. Everything that already follows
  `ActiveDisplay` therefore follows it: capture, input mapping, cursor scale, the multi-monitor
  list and `DisplayModeController`.
- `DisplayModeController` hands the policy for the virtual display to `VirtualDisplayManager`. On a
  physical display it switches the mode only for an explicit Crisp, Retina or Smooth
  (`DisplayModePolicy.switchesPhysicalDisplay`) and restores it afterwards. It still restores a
  monitor left mirroring by 0.8.2 or earlier, and never restores a mode on a monitor while it
  mirrors.

Sequence on connect:

1. The viewer authenticates. The session wakes the displays and keeps them awake.
2. `DisplayModeController.sessionBegan` calls `VirtualDisplayManager.sessionBegan(viewerHz:)` with
   ClientHello's `max_fps`.
3. Glide decides whether to use the virtual display at all: not with `"stream"` and a physical
   display online, and not if the main monitor already matches the viewer exactly.
4. If a pending mode restore exists, the physical display gets its own mode back first.
5. The display is created (or the kept one is reused). Glide waits until it is online, then reads
   its mode back.
6. The streaming arrangement is set up: alone, or (`"extend"`) beside the monitors, made main if
   `makeMain`.
7. `ActiveDisplay.current()` returns it, and capture starts.

A kept (idle, hidden) display is resumed the same way: out of its idle hiding, sized for the
viewer, its planned mode published to capture at once, the mode read back, then a
screen-parameters notification so capture uses it. The viewer is answered only once that is done;
a display change in the meantime doesn't answer it early.

A viewer that connects while the display is still being created (an always-on display right after
launch, for example after Restart or a launchd relaunch with the viewer reconnecting) waits for
that creation, which sets up the streaming arrangement because a viewer is connected when it
finishes; it never hides the display under a session. Every wait answers: if the display is removed,
re-created or re-planned meanwhile, the session is told what is known now, and
`DisplayModeController` starts the session anyway after 16 s. An older plan's read-back never
re-applies its settings after a newer plan.

If anything fails, the error is logged and shown in the menu, and Glide serves the physical
display.

On a `ViewSize` change or a preference change, Glide re-applies the display's settings with the new
single mode. It doesn't destroy the display, then reads the mode back. It only re-creates the
display when the viewer outgrows the creation limits.

## API surface

The private classes live in `CoreGraphics.framework`. The runtime metadata on macOS 27.3 (read with
`class_copyMethodList`, without creating anything) matches what open-source users declare:

```objc
@interface CGVirtualDisplayDescriptor : NSObject
@property unsigned int vendorID, productID, serialNumber;   // older: serialNum
@property(retain) NSString *name;
@property CGSize sizeInMillimeters;
@property unsigned int maxPixelsWide, maxPixelsHigh;
@property CGPoint redPrimary, greenPrimary, bluePrimary, whitePoint;
@property(retain) dispatch_queue_t queue;                  // also -setDispatchQueue:
@property(copy) void (^terminationHandler)(id, id);
@end

@interface CGVirtualDisplayMode : NSObject
- (instancetype)initWithWidth:(unsigned)w height:(unsigned)h refreshRate:(double)hz;
- (instancetype)initWithWidth:(unsigned)w height:(unsigned)h refreshRate:(double)hz transferFunction:(unsigned)tf;
@property(readonly) unsigned width, height; @property(readonly) double refreshRate;
@end

@interface CGVirtualDisplaySettings : NSObject
@property(retain) NSArray<CGVirtualDisplayMode *> *modes;
@property unsigned int hiDPI;                               // 0 or 1
@property unsigned int rotation;                            // + refreshDeadline, isReference
@end

@interface CGVirtualDisplay : NSObject
- (instancetype)initWithDescriptor:(CGVirtualDisplayDescriptor *)d;   // nil if refused
- (BOOL)applySettings:(CGVirtualDisplaySettings *)s;
@property(readonly) CGDirectDisplayID displayID;
@end
```

Glide does not declare these as `@interface`s. That would link the `_OBJC_CLASS_$_…` symbols, and
dyld would then refuse to launch the host on a macOS that drops them. Instead, `GLDVirtualDisplay.m`:

- declares the selectors in protocols;
- gets the classes with `NSClassFromString`;
- checks every selector with `instancesRespondToSelector:` (`+unavailableReason` explains a
  mismatch);
- wraps each call in `@try`/`@catch`.

`nm` on the built `glide-host` shows no `CGVirtualDisplay` symbols. The target is plain Objective-C
with ARC, so it builds with the Command Line Tools and doesn't need Xcode or private SDK headers.

The descriptor uses a fixed, non-zero identity: vendor `0x676C`, product `0x7664`, serial `1`
(`2` while a leftover holds `1`), and the name "Glide Virtual Display". Chromium's test utility
notes that macOS 14 wants a non-zero vendor ID and a serial number. A stable identity is one
"monitor" to macOS, so it remembers settings between sessions and stores one ICC profile for it in
`/Library/ColorSync/Profiles/Displays`.

## macOS versions and risks

- **Versions.** The classes ship in CoreGraphics and back Sidecar and AirPlay-to-Mac style
  displays. Open-source projects use them on macOS 11 to 26: DeskPad, force-hidpi (macOS 14+),
  go-macos/virtualdisplay, and Chromium's display tests. Glide requires macOS 14. On macOS 27.3,
  all four classes and every selector Glide uses are present, and the self-test passes.
- **It is private API.** It can change or disappear in any macOS update, and an App Store build
  could not use it (Glide is not on the App Store). Glide checks it at runtime and falls back to
  the physical display.
- **Physical displays are left alone.** Glide no longer mirrors them (mirroring made macOS change
  the monitor's mode for the session), and Automatic never switches their mode.

## Permissions

Creating a virtual display needs no TCC permission and no entitlement in a non-sandboxed app. Glide
Host is not sandboxed. Capturing it needs Screen Recording, which Glide already has. Input
injection into it uses the existing Accessibility grant: `CGEvent` positions are global
coordinates, and `InputInjector` maps onto `CGDisplayBounds` of the captured display.

## ScreenCaptureKit

A virtual display is a real display to the window server. It appears in
`SCShareableContent.displays` (the self-test checks this in the creating process), and
`SCContentFilter(display:…)` captures it like any monitor. A just-created display can take a moment
to appear in ScreenCaptureKit, so `VideoPipeline` retries for up to 3 s rather than capturing
another display. The capture size comes from `ActiveDisplay.mode(of:)`, the mode Glide read back,
so a HiDPI virtual display is captured at its full backing resolution.

## Self-test

```sh
cd mac && swift build -c release   # add --build-system native with Command Line Tools only
.build/release/glide-host --virtual-display-selftest            # 4K viewer, 60 Hz
.build/release/glide-host --virtual-display-selftest --viewer 2560x1440 --hz 120
```

It takes about 30 s. A worker child creates the displays exactly as the host does, and the parent
observes from outside. It prints `ok`/`FAIL` for:

- creation with Glide's identity and 6K limits;
- each mode (Retina, Crisp, Smooth, a smaller viewer, Retina again): the host's read-back matches
  the plan, and a fresh process reports the same mode;
- ScreenCaptureKit visibility in the creating process;
- mirroring with a stand-in virtual monitor (mirror, swap, unmirror), and the virtual display's own
  settings coming back after it;
- every physical display unchanged before, during and after the test;
- removal on release;
- **nothing lingering after the worker exits.** The worker leaves one display unreleased on
  purpose, like a crash. If something lingers, the test says so, wakes the displays, and reports
  whether that removed it.

The test keeps the displays awake while it runs, because removal is deferred while every display
sleeps. It never captures or listens.

On the owner's Mac (macOS 27.3, M3 Pro, OMEN 32 OLED, lid closed), both
`--viewer 2560x1440 --hz 120` and `--viewer 3840x2160 --hz 60` pass every check. The stand-in's
first settings were ignored once and fixed by the re-apply. In one run macOS restored the
stand-in's persisted mode instead of its previous one, which the test reports as info.

## Backing out

- Untick **Use a Virtual Display Sized to the Viewer**, or set `"enabled": false`. A display in use
  is removed at once, and Glide streams the physical display.
- If a "Glide Virtual Display" ever lingers (only after a host exit while every display slept),
  wake the displays: move the mouse, or run `caffeinate -u -t 2`. Otherwise it goes at logout or
  reboot.
- Arrangement changes are `.forSession` and end at logout. A monitor mode Glide changed (an
  explicit Crisp/Retina/Smooth, or a mirror left by 0.8.2 or earlier) is restored on disconnect, on
  Quit, Restart and termination signals, and at the next host start after a crash.

### Checking the restore in the log

For a mirror left by 0.8.2 or earlier, the host log (the LaunchAgent's log file, else
`~/Library/Logs/glide-host.log`) shows:

```
virtual display: display 2 no longer mirrors it
display: display 2 settled to 3840x2160 @ 165 Hz after the mirror ended (macOS, not a manual change)
display: restored 3840x2160 @ 165 Hz on display 2 (mirror ended)
```

The last line ends in `(already in that mode; mirror ended)` when macOS already put the mode back,
and the `settled` line is missing if macOS made no change. On Quit or `SIGTERM`:

```
display: quit: restoring the displays before exiting
display: waiting 1.5 s for display 2 to settle after the mirror before restoring 3840x2160
display: restored 3840x2160 @ 165 Hz on display 2 (quit)
```

A mode saved before a mirror is never followed by `dropping pending restore`.

## References

- DeskPad (Stengo/DeskPad): descriptor, `hiDPI = 1`, mode list, `CGDisplayStream` capture.
- force-hidpi (sammcj/force-hidpi): a single mode with `hiDPI = 1` and 2x limits renders at 2x;
  mirroring a physical display of a virtual one; the 120 Hz cost.
- go-macos/virtualdisplay: modes not reported to the creating process, asynchronous removal,
  identity and ICC-profile notes. Its "a mode switch pins the display" did not reproduce on
  macOS 27.3; removal deferred during display sleep did.
- Chromium `ui/display/mac/test/virtual_display_util_mac.mm`: a unique serial number and a non-zero
  vendor ID on macOS 14.
