//! Input injection logic without Win32: HID usage → Windows scancode (the inverse of `crate::hid`),
//! held key/button tracking (released on ReleaseAll and on disconnect), wheel accumulation and the
//! absolute mouse mapping onto the captured output. `host::win::inject` turns these into
//! SendInput calls.

use crate::hid::{scancode_to_hid, EXT, HID_CAPSLOCK, HID_NUMLOCK, HID_PAUSE, HID_PRINTSCREEN};
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

/// Windows wheel units per notch.
pub const WHEEL_DELTA: f32 = 120.0;

/// How to inject one key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyCode {
    /// Set-1 scancode; `EXT` (0xE000) set = E0-prefixed (KEYEVENTF_EXTENDEDKEY).
    Scan(u16),
    /// Virtual-key code (keys without a usable scancode: Pause, Num Lock, IME keys);
    /// `extended` = KEYEVENTF_EXTENDEDKEY.
    Vk { vk: u16, extended: bool },
}

pub const VK_PAUSE: u16 = 0x13;
pub const VK_NUMLOCK: u16 = 0x90;
pub const VK_HANGUL: u16 = 0x15;
pub const VK_HANJA: u16 = 0x19;

/// USB HID Keyboard page usage → how to inject it on Windows. None = not injected (unknown,
/// or deliberately dropped like Power).
pub fn hid_to_key(usage: u16) -> Option<KeyCode> {
    match usage {
        // Scancode 0x45 is Pause/Num Lock depending on E0/E1 prefixes: use VKs.
        HID_PAUSE => return Some(KeyCode::Vk { vk: VK_PAUSE, extended: false }),
        HID_NUMLOCK => return Some(KeyCode::Vk { vk: VK_NUMLOCK, extended: true }),
        0x90 => return Some(KeyCode::Vk { vk: VK_HANGUL, extended: false }), // LANG1
        0x91 => return Some(KeyCode::Vk { vk: VK_HANJA, extended: false }),  // LANG2
        HID_PRINTSCREEN => return Some(KeyCode::Scan(0xE037)),               // not SysRq (0x54, Alt+PrintScreen)
        0x32 => return Some(KeyCode::Scan(0x2B)),                            // Non-US # (ISO) = same key as backslash
        0x66 => return None,                                                 // Power: never let a viewer power off the PC
        _ => {}
    }
    reverse_table().get(usage as usize).copied().flatten().map(KeyCode::Scan)
}

/// usage → scancode built from `crate::hid::scancode_to_hid` (non-extended scancodes win over
/// E0 ones, e.g. Right Shift 0x36 over 0xE036).
fn reverse_table() -> &'static [Option<u16>] {
    static T: std::sync::OnceLock<Vec<Option<u16>>> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        let mut t = vec![None; 256];
        for sc in (0u16..=0x7F).chain(EXT..=EXT | 0xFF) {
            if let Some(u) = scancode_to_hid(sc) {
                if (u as usize) < t.len() && t[u as usize].is_none() {
                    t[u as usize] = Some(sc);
                }
            }
        }
        t
    })
}

/// Media keys (USB HID Consumer page, PROTOCOL.md §3.6) → virtual key. Windows has none for the
/// screen's brightness.
pub fn consumer_vk(usage: u16) -> Option<u16> {
    Some(match usage {
        0xCD => 0xB3, // VK_MEDIA_PLAY_PAUSE
        0xB5 => 0xB0, // VK_MEDIA_NEXT_TRACK
        0xB6 => 0xB1, // VK_MEDIA_PREV_TRACK
        0xB7 => 0xB2, // VK_MEDIA_STOP
        0xE2 => 0xAD, // VK_VOLUME_MUTE
        0xE9 => 0xAF, // VK_VOLUME_UP
        0xEA => 0xAE, // VK_VOLUME_DOWN
        _ => return None,
    })
}

/// One lock key of this computer while a viewer's `LockState` (§3.6) decides about it.
#[derive(Debug, Clone)]
struct LockKey {
    /// `protocol::LOCK_*`.
    bit: u8,
    usage: u16,
    /// The state to reach, until the key is seen there.
    goal: Option<bool>,
    /// The session is over: the next look decides whether to put the key back.
    ending: bool,
    /// The state before the first change here, and the state it has unless somebody at this
    /// computer switches it.
    before: Option<(bool, bool)>,
    /// Where the last press leads, until the key's state was read after it.
    pressed: Option<bool>,
    /// Presses towards `goal`, the last one's time, and the window that was in front then (None: the
    /// press was refused).
    tries: u8,
    last: Option<(Instant, Option<isize>)>,
}

/// Makes Caps Lock and Num Lock follow the viewer, and puts them back after the session, except for
/// a key that somebody at this computer switched in the meantime. (Num Lock left on turns part of
/// some laptops' letters into digits.) Not Scroll Lock: viewers send it as an ordinary key.
///
/// The caller reads the real state, while that is possible, and presses what `step` says. A press
/// can have no effect, for example because a program has remapped the key. It is tried again only
/// once another window is in front, and only `TRIES` times in all.
#[derive(Debug, Clone)]
pub struct LockKeys([LockKey; 2]);

impl Default for LockKeys {
    fn default() -> LockKeys {
        use crate::protocol::{LOCK_CAPS, LOCK_NUM};
        LockKeys([(LOCK_CAPS, HID_CAPSLOCK), (LOCK_NUM, HID_NUMLOCK)].map(|(bit, usage)| LockKey { bit, usage, goal: None, ending: false, before: None, pressed: None, tries: 0, last: None }))
    }
}

impl LockKeys {
    /// How long a press may take to show in the key's state.
    const SETTLE: Duration = Duration::from_millis(250);
    const TRIES: u8 = 5;

    /// The viewer's lock keys are now `locks`.
    pub fn follow(&mut self, locks: u8) {
        for k in &mut self.0 {
            k.aim(Some(locks & k.bit != 0));
        }
    }

    /// Whether there may be something to press: only then is `step` needed.
    pub fn busy(&self) -> bool {
        self.0.iter().any(|k| k.goal.is_some() || k.ending)
    }

    /// The keys to press now, by HID usage. `now`: the real state; `window`: the one in front.
    pub fn step(&mut self, now: u8, window: isize, t: Instant) -> Vec<u16> {
        self.step_some(|_| true, now, window, t)
    }

    /// `step` while the PC is locked and its lock screen shows the clock: Num Lock waits until the PC
    /// is unlocked, because pressing it there opens the password screen, and Windows Hello could then
    /// unlock the PC. Caps Lock leaves the clock up, and has to be right for the password.
    pub fn step_locked(&mut self, now: u8, window: isize, t: Instant) -> Vec<u16> {
        self.step_some(|usage| usage == HID_CAPSLOCK, now, window, t)
    }

    fn step_some(&mut self, press: impl Fn(u16) -> bool, now: u8, window: isize, t: Instant) -> Vec<u16> {
        self.0.iter_mut().filter(|k| press(k.usage)).filter_map(|k| k.step(now & k.bit != 0, window, t).then_some(k.usage)).collect()
    }

    /// The press of `usage` was refused (the secure desktop has the input): it doesn't count, and is
    /// tried again whatever the window.
    pub fn refused(&mut self, usage: u16) {
        for k in self.0.iter_mut().filter(|k| k.usage == usage) {
            k.tries = k.tries.saturating_sub(1);
            k.pressed = None;
            k.last = k.last.map(|(t, _)| (t, None));
        }
    }

    /// How long until the last press must show.
    pub fn settling(&self, t: Instant) -> Duration {
        self.0.iter().filter(|k| k.pressed.is_some()).filter_map(|k| k.last).map(|(at, _)| (at + Self::SETTLE).saturating_duration_since(t)).max().unwrap_or_default()
    }

    /// The session is over: from here on `step` puts the keys back.
    pub fn restore(&mut self) {
        for k in &mut self.0 {
            k.ending = k.before.is_some();
            k.aim(None);
        }
    }

    /// A new session begins before the keys could be put back: it takes that over for its own end.
    pub fn resume(&mut self) {
        for k in &mut self.0 {
            k.ending = false;
            k.aim(None);
        }
    }
}

impl LockKey {
    /// A new goal. A press may still be on its way.
    fn aim(&mut self, goal: Option<bool>) {
        (self.goal, self.tries, self.last) = (goal, 0, self.last.map(|(t, _)| (t, None)));
    }

    /// The key's state was read, long enough after the last press: whether that press did it.
    fn look(&mut self, on: bool) {
        if let (Some(p), Some((_, expected))) = (self.pressed.take(), &mut self.before) {
            if p == on {
                *expected = on;
            }
        }
    }

    fn step(&mut self, on: bool, window: isize, t: Instant) -> bool {
        if self.last.is_some_and(|(at, _)| t < at + LockKeys::SETTLE) {
            return false;
        }
        self.look(on);
        if std::mem::take(&mut self.ending) {
            self.aim(self.before.and_then(|(before, expected)| (on == expected && on != before).then_some(before)));
        }
        let Some(goal) = self.goal else { return false };
        if goal == on || self.tries >= LockKeys::TRIES {
            self.aim(None);
            return false;
        }
        if self.last.is_some_and(|(_, w)| w == Some(window)) {
            return false;
        }
        if self.before.is_none_or(|(_, expected)| expected != on) {
            self.before = Some((on, on)); // the first change, or somebody here switched it since
        }
        self.pressed = Some(goal);
        self.tries += 1;
        self.last = Some((t, Some(window)));
        true
    }
}

/// Mouse buttons as on the wire (0 L, 1 R, 2 M, 3 back, 4 forward).
pub const MAX_BUTTON: u8 = 4;

/// Keys and buttons currently held down by the viewer, so they can all be released (ReleaseAll,
/// disconnect) and nothing stays stuck on the PC. A key or button leaves the set only once its
/// release was actually injected: a release SendInput refused (secure desktop, UIPI) stays
/// `pending` and is retried (`pending`) when injection works again.
#[derive(Debug, Default)]
pub struct Held {
    keys: BTreeSet<u16>,
    buttons: BTreeSet<u8>,
    /// Released by the viewer (or ReleaseAll), but the release couldn't be injected yet.
    pending_keys: BTreeSet<u16>,
    pending_buttons: BTreeSet<u8>,
}

/// USB HID usages of Ctrl, Shift, Alt and Super.
pub const MODIFIERS: std::ops::RangeInclusive<u16> = 0xE0..=0xE7;

/// A release to inject.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Release {
    Key(u16),
    Button(u8),
}

impl Held {
    /// Records a key event; returns whether to inject it (false = an up of a key that isn't
    /// held). An up only becomes final with `released`.
    pub fn key(&mut self, usage: u16, down: bool) -> bool {
        if down {
            self.pending_keys.remove(&usage); // held again on purpose: not a stuck release any more
            self.keys.insert(usage);
            true
        } else {
            self.keys.contains(&usage)
        }
    }
    /// Records a button event; returns whether to inject it (false = a duplicate down, or an up of
    /// a button not held). An up only becomes final with `released`.
    pub fn button(&mut self, b: u8, down: bool) -> bool {
        if down {
            self.pending_buttons.remove(&b);
            self.buttons.insert(b)
        } else {
            self.buttons.contains(&b)
        }
    }
    pub fn holds(&self, r: Release) -> bool {
        match r {
            Release::Key(k) => self.keys.contains(&k),
            Release::Button(b) => self.buttons.contains(&b),
        }
    }
    /// The result of injecting release `r`: done (forgotten) or pending (retried later).
    pub fn released(&mut self, r: Release, injected: bool) {
        match (r, injected) {
            (Release::Key(k), true) => {
                self.keys.remove(&k);
                self.pending_keys.remove(&k);
            }
            (Release::Button(b), true) => {
                self.buttons.remove(&b);
                self.pending_buttons.remove(&b);
            }
            (Release::Key(k), false) => {
                self.pending_keys.insert(k);
            }
            (Release::Button(b), false) => {
                self.pending_buttons.insert(b);
            }
        }
    }
    /// Everything held, to release (ReleaseAll): buttons first, so a modifier still applies to the
    /// button-up (a Ctrl-drag stays a copy).
    pub fn all(&self) -> Vec<Release> {
        self.buttons.iter().map(|&b| Release::Button(b)).chain(self.keys.iter().map(|&k| Release::Key(k))).collect()
    }
    /// The held keys that type or act by themselves, for a viewer that has fallen silent: no
    /// modifiers and no mouse buttons, because a drag would end in the wrong place. If the viewer
    /// comes back with such a key still held, its own repeat presses it again.
    pub fn typing(&self) -> Vec<Release> {
        self.keys.iter().filter(|k| !MODIFIERS.contains(k) && !self.pending_keys.contains(k)).map(|&k| Release::Key(k)).collect()
    }
    /// Releases that couldn't be injected yet, buttons first.
    pub fn pending(&self) -> Vec<Release> {
        self.pending_buttons.iter().map(|&b| Release::Button(b)).chain(self.pending_keys.iter().map(|&k| Release::Key(k))).collect()
    }
    /// Takes over releases still pending from an earlier session: held and pending here, so they
    /// are retried (and a new press of the same key or button cancels the retry).
    pub fn adopt(&mut self, releases: &[Release]) {
        for &r in releases {
            match r {
                Release::Key(k) => {
                    self.keys.insert(k);
                    self.pending_keys.insert(k);
                }
                Release::Button(b) => {
                    self.buttons.insert(b);
                    self.pending_buttons.insert(b);
                }
            }
        }
    }
    /// Removes the pending releases (held, but their release refused) and returns them, buttons
    /// first: another owner (the host-level retry) takes them over.
    pub fn take_pending(&mut self) -> Vec<Release> {
        let p = self.pending();
        for &b in &self.pending_buttons {
            self.buttons.remove(&b);
        }
        for &k in &self.pending_keys {
            self.keys.remove(&k);
        }
        self.pending_buttons.clear();
        self.pending_keys.clear();
        p
    }
    pub fn has_pending(&self) -> bool {
        !self.pending_keys.is_empty() || !self.pending_buttons.is_empty()
    }
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty() && self.buttons.is_empty()
    }
}

/// Who has a Windows PC's input, as far as `SaverGate` needs to know.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Front {
    /// The normal desktop of a PC that isn't locked.
    Desktop,
    ScreenSaver,
    /// The lock screen, its clock, an administrator prompt, or something unknown.
    Other,
}

/// Keeps the viewer's input from a screen saver, and says when to end the saver. From the first
/// input that Windows refuses because of one, nothing gets past here until the normal desktop is
/// back. If the saver asked for a password, that is after somebody signed in.
#[derive(Debug, Default)]
pub struct SaverGate {
    closed: bool,
    tries: u32,
    last: Option<Instant>,
}

impl SaverGate {
    /// A saver that is still there after this long is told once more.
    pub const AGAIN: Duration = Duration::from_secs(5);

    pub fn closed(&self) -> bool {
        self.closed
    }
    /// The viewer used the mouse or keyboard, and `front` has the input. Some = end the screen
    /// saver now, for this many times.
    pub fn used(&mut self, front: Front, now: Instant) -> Option<u32> {
        if front != Front::ScreenSaver {
            return None;
        }
        self.closed = true;
        if self.last.is_some_and(|t| now.duration_since(t) < Self::AGAIN) {
            return None;
        }
        self.last = Some(now);
        self.tries += 1;
        Some(self.tries)
    }
    /// Opens again once the desktop is back; whether it did just now.
    pub fn look(&mut self, front: Front) -> bool {
        let back = self.closed && front == Front::Desktop;
        if back {
            *self = SaverGate::default();
        }
        back
    }
}

/// Releases still pending after their session ended, retried by a host-level thread. Each entry
/// has its own deadline, so releases a later session hands over get their full retry time even
/// when an earlier session's are about to be given up.
#[derive(Debug, Default)]
pub struct Leftover {
    entries: Vec<(Release, Instant)>,
}

impl Leftover {
    pub const fn new() -> Leftover {
        Leftover { entries: Vec::new() }
    }
    /// Hands over `releases`, each retried until `now + keep`; one already queued keeps the later
    /// deadline.
    pub fn add(&mut self, releases: &[Release], now: Instant, keep: Duration) {
        let until = now + keep;
        for &r in releases {
            match self.entries.iter_mut().find(|(e, _)| *e == r) {
                Some((_, t)) => *t = (*t).max(until),
                None => self.entries.push((r, until)),
            }
        }
    }
    /// Everything queued, oldest first (to try now).
    pub fn pending(&self) -> Vec<Release> {
        self.entries.iter().map(|&(r, _)| r).collect()
    }
    /// A new session takes them all over.
    pub fn take(&mut self) -> Vec<Release> {
        std::mem::take(&mut self.entries).into_iter().map(|(r, _)| r).collect()
    }
    /// After an attempt: forgets `done` (injected, or nothing to inject), then gives up on what is
    /// past its deadline and returns those.
    pub fn settle(&mut self, done: &[Release], now: Instant) -> Vec<Release> {
        self.entries.retain(|(r, _)| !done.contains(r));
        let mut expired = Vec::new();
        self.entries.retain(|&(r, t)| {
            let keep = now < t;
            if !keep {
                expired.push(r);
            }
            keep
        });
        expired
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// For the log: "left button, 2 keys". Never which keys: they were typed by someone.
pub fn describe(releases: &[Release]) -> String {
    const BUTTONS: [&str; 5] = ["left button", "right button", "middle button", "back button", "forward button"];
    let button = |r: &Release| match *r {
        Release::Button(b) => Some(BUTTONS.get(b as usize).map_or_else(|| format!("button {b}"), |s| s.to_string())),
        Release::Key(_) => None,
    };
    let mut all: Vec<String> = releases.iter().filter_map(button).collect();
    match releases.len() - all.len() {
        0 => {}
        1 => all.push("1 key".into()),
        n => all.push(format!("{n} keys")),
    }
    all.join(", ")
}

/// Accumulates fractional wheel notches; emits whole Windows wheel units (1/120 notch).
#[derive(Debug, Default, Clone, Copy)]
pub struct WheelAccumulator {
    rest: f32,
}

impl WheelAccumulator {
    /// Adds `notches`; returns the wheel delta to inject now (0 = nothing yet).
    pub fn add(&mut self, notches: f32) -> i32 {
        self.rest += notches * WHEEL_DELTA;
        let whole = self.rest.trunc();
        self.rest -= whole;
        whole as i32
    }
    pub fn reset(&mut self) {
        self.rest = 0.0;
    }
}

/// A rectangle in virtual-desktop pixels (left/top inclusive, right/bottom exclusive).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PxRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl PxRect {
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
}

/// The pixel under normalized (`x`, `y`) on `out` (edges span the display, §3), clamped inside.
pub fn to_pixel(x: f32, y: f32, out: PxRect) -> (i32, i32) {
    let px = out.left as f64 + (x.clamp(0.0, 1.0) as f64) * out.width() as f64;
    let py = out.top as f64 + (y.clamp(0.0, 1.0) as f64) * out.height() as f64;
    // max(): an empty (or inverted) rectangle maps everything to its corner instead of panicking.
    ((px.floor() as i32).clamp(out.left, (out.right - 1).max(out.left)), (py.floor() as i32).clamp(out.top, (out.bottom - 1).max(out.top)))
}

/// The nearest pixel of `out` if (`px`, `py`) is outside it.
pub fn back_inside(px: i32, py: i32, out: PxRect) -> Option<(i32, i32)> {
    let p = (px.clamp(out.left, (out.right - 1).max(out.left)), py.clamp(out.top, (out.bottom - 1).max(out.top)));
    (p != (px, py)).then_some(p)
}

/// SendInput absolute coordinates (0..=65535 over the virtual desktop, with
/// MOUSEEVENTF_VIRTUALDESK) for pixel (`px`, `py`).
pub fn to_absolute(px: i32, py: i32, vdesk: PxRect) -> (i32, i32) {
    let map = |p: i32, lo: i32, len: i32| -> i32 {
        if len <= 1 {
            return 0;
        }
        // The pixel's center; Windows maps `a` back to pixel `a * len / 65536`.
        let v = ((2 * (p - lo) as i64 + 1) * 65536) / (2 * len as i64);
        v.clamp(0, 65535) as i32
    };
    (map(px, vdesk.left, vdesk.width()), map(py, vdesk.top, vdesk.height()))
}

/// Inverse of `to_absolute` as Windows applies it (for tests).
pub fn from_absolute(ax: i32, ay: i32, vdesk: PxRect) -> (i32, i32) {
    (vdesk.left + ((ax as i64 * vdesk.width() as i64) >> 16) as i32, vdesk.top + ((ay as i64 * vdesk.height() as i64) >> 16) as i32)
}

/// Cursor position normalized over `out`, and whether it is on that output.
pub fn normalize(px: i32, py: i32, out: PxRect) -> (f32, f32, bool) {
    let w = out.width().max(1) as f32;
    let h = out.height().max(1) as f32;
    let inside = px >= out.left && px < out.right && py >= out.top && py < out.bottom;
    (((px - out.left) as f32 + 0.5) / w, ((py - out.top) as f32 + 0.5) / h, inside)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hid::{HID_LCTRL, HID_LGUI, HID_RALT, HID_RCTRL, HID_RSHIFT};

    /// A keyboard with its lock keys, and the window in front.
    struct Pc {
        locks: u8,
        window: isize,
        /// Presses have no effect: the window in front swallows them.
        swallows: bool,
        /// The secure desktop is up: presses are refused.
        secure: bool,
        /// The PC is locked, and the lock screen's clock is up.
        clock: bool,
        presses: usize,
        t: Instant,
    }

    impl Pc {
        fn new(locks: u8) -> Pc {
            Pc { locks, window: 1, swallows: false, secure: false, clock: false, presses: 0, t: Instant::now() }
        }

        /// One input event (or one round of the thread after the session), a second after the last.
        fn step(&mut self, k: &mut LockKeys) {
            self.t += Duration::from_secs(1);
            let press = if self.clock { k.step_locked(self.locks, self.window, self.t) } else { k.step(self.locks, self.window, self.t) };
            for usage in press {
                assert!(!self.clock || usage != HID_NUMLOCK, "opens the password screen");
                assert!(hid_to_key(usage).is_some());
                self.presses += 1;
                if self.secure {
                    k.refused(usage);
                } else if !self.swallows {
                    self.locks ^= if usage == HID_CAPSLOCK { LOCK_CAPS } else { LOCK_NUM };
                }
            }
        }

        fn end(&mut self, k: &mut LockKeys) {
            self.t += k.settling(self.t);
            k.restore();
            for _ in 0..3 {
                self.step(k);
            }
        }
    }

    use crate::protocol::{LOCK_CAPS, LOCK_NUM, LOCK_SCROLL};

    #[test]
    fn lock_keys_follow_the_viewer_and_are_put_back() {
        let (mut pc, mut k) = (Pc::new(LOCK_CAPS), LockKeys::default());
        assert!(!k.busy());
        k.follow(LOCK_NUM | LOCK_SCROLL);
        pc.step(&mut k);
        assert_eq!((pc.locks, pc.presses), (LOCK_NUM, 2), "Scroll Lock is sent as a key");
        // The viewer's own Caps Lock, twice; the PC's state from before the session still counts.
        for locks in [LOCK_NUM | LOCK_CAPS, LOCK_NUM] {
            k.follow(locks);
            pc.step(&mut k);
            assert_eq!(pc.locks, locks);
        }
        pc.step(&mut k);
        assert!(!k.busy());
        pc.end(&mut k);
        assert_eq!(pc.locks, LOCK_CAPS);
        assert!(!k.busy());
        // Nothing to change: nothing pressed, nothing put back.
        let (mut pc, mut k) = (Pc::new(LOCK_NUM), LockKeys::default());
        k.follow(LOCK_NUM);
        pc.step(&mut k);
        pc.end(&mut k);
        assert_eq!((pc.locks, pc.presses), (LOCK_NUM, 0));
    }

    #[test]
    fn a_session_that_drops_right_after_a_press_puts_it_back() {
        let (pc, mut k) = (Pc::new(0), LockKeys::default());
        k.follow(LOCK_NUM);
        assert_eq!(k.step(0, 1, pc.t), [HID_NUMLOCK]);
        assert_eq!(k.step(0, 2, pc.t + Duration::from_millis(5)), [0u16; 0], "not seen yet: no second press");
        assert_eq!(k.settling(pc.t + Duration::from_millis(50)), Duration::from_millis(200));
        k.restore();
        assert_eq!(k.step(LOCK_NUM, 1, pc.t + Duration::from_millis(250)), [HID_NUMLOCK]);
    }

    #[test]
    fn a_viewer_that_switches_twice_quickly_isnt_taken_for_somebody_at_the_pc() {
        let (pc, mut k) = (Pc::new(0), LockKeys::default());
        let at = |ms| pc.t + Duration::from_millis(ms);
        k.follow(LOCK_CAPS);
        assert_eq!(k.step(0, 1, at(0)), [HID_CAPSLOCK]);
        k.follow(0);
        assert_eq!(k.step(LOCK_CAPS, 1, at(100)), [0u16; 0], "the first press may still be on its way");
        assert_eq!(k.step(LOCK_CAPS, 1, at(300)), [HID_CAPSLOCK]);
        k.follow(LOCK_CAPS);
        assert_eq!(k.step(0, 1, at(600)), [HID_CAPSLOCK]);
        k.restore();
        assert_eq!(k.step(LOCK_CAPS, 1, at(900)), [HID_CAPSLOCK]);
        assert_eq!(k.step(0, 1, at(1200)), [0u16; 0]);
        assert!(!k.busy());
    }

    #[test]
    fn a_lock_key_switched_at_the_pc_stays() {
        let (mut pc, mut k) = (Pc::new(0), LockKeys::default());
        k.follow(LOCK_NUM | LOCK_CAPS);
        pc.step(&mut k);
        pc.step(&mut k);
        pc.locks ^= LOCK_NUM; // by somebody there
        pc.end(&mut k);
        assert_eq!(pc.locks, 0, "Num Lock stays off, Caps Lock goes back off");
        // The viewer had it on and off again, somebody there switched it on, and the viewer off:
        // back to what they had chosen.
        let (mut pc, mut k) = (Pc::new(0), LockKeys::default());
        for locks in [LOCK_NUM, 0] {
            k.follow(locks);
            pc.step(&mut k);
            pc.step(&mut k);
        }
        pc.locks = LOCK_NUM;
        k.follow(0);
        pc.step(&mut k);
        assert_eq!(pc.locks, 0);
        pc.end(&mut k);
        assert_eq!(pc.locks, LOCK_NUM);
    }

    #[test]
    fn a_session_that_ends_at_the_clock_leaves_num_lock_until_the_pc_is_unlocked() {
        let (mut pc, mut k) = (Pc::new(0), LockKeys::default());
        k.follow(LOCK_CAPS | LOCK_NUM);
        pc.step(&mut k);
        (pc.clock, pc.window) = (true, 2);
        pc.end(&mut k);
        assert_eq!(pc.locks, LOCK_NUM);
        // The password screen, the clock again, and back at the desktop.
        for secure in [true, false] {
            pc.secure = secure;
            for _ in 0..100 {
                pc.step(&mut k);
            }
            assert!(k.busy() && pc.locks == LOCK_NUM);
        }
        (pc.clock, pc.window) = (false, 1);
        pc.step(&mut k);
        pc.step(&mut k);
        assert_eq!((pc.locks, pc.presses, k.busy()), (0, 4, false));
    }

    #[test]
    fn a_session_that_ends_on_the_lock_screen_puts_the_keys_back_later() {
        let (mut pc, mut k) = (Pc::new(0), LockKeys::default());
        k.follow(LOCK_NUM);
        pc.step(&mut k);
        pc.secure = true;
        pc.end(&mut k);
        for _ in 0..1000 {
            pc.step(&mut k);
        }
        assert!(k.busy() && pc.locks == LOCK_NUM);
        // A session in between leaves them to its own end.
        let mut next = k.clone();
        next.resume();
        assert!(!next.busy());
        pc.secure = false;
        pc.step(&mut k);
        assert_eq!(pc.locks, 0);
        pc.locks = LOCK_NUM;
        pc.end(&mut next);
        assert_eq!(pc.locks, 0);
    }

    #[test]
    fn a_swallowed_lock_key_is_tried_again_but_not_in_a_loop() {
        let (mut pc, mut k) = (Pc::new(0), LockKeys::default());
        pc.swallows = true;
        k.follow(LOCK_NUM);
        for _ in 0..10 {
            pc.step(&mut k);
        }
        assert_eq!(pc.presses, 1, "the same window would swallow it again");
        // Ending now changes nothing: the key never moved.
        let mut ended = k.clone();
        ended.restore();
        assert!(ended.step(pc.locks, 2, pc.t + Duration::from_secs(1)).is_empty() && !ended.busy());
        (pc.swallows, pc.window) = (false, 2);
        pc.step(&mut k);
        assert_eq!((pc.locks, pc.presses), (LOCK_NUM, 2));
        // A key that is remapped never gets there.
        let (mut pc, mut k) = (Pc::new(0), LockKeys::default());
        pc.swallows = true;
        k.follow(LOCK_CAPS);
        for w in 0..100 {
            pc.window = w;
            pc.step(&mut k);
        }
        assert_eq!(pc.presses, 5);
        assert!(!k.busy());
        // Put back by a swallowed press, then in front of another window.
        let (mut pc, mut k) = (Pc::new(0), LockKeys::default());
        k.follow(LOCK_NUM);
        pc.step(&mut k);
        pc.swallows = true;
        pc.end(&mut k);
        assert!(k.busy());
        (pc.swallows, pc.window) = (false, 3);
        pc.step(&mut k);
        assert_eq!(pc.locks, 0);
    }

    #[test]
    fn media_keys() {
        assert_eq!(consumer_vk(0xCD), Some(0xB3));
        assert_eq!([0xB5, 0xB6, 0xB7].map(consumer_vk), [Some(0xB0), Some(0xB1), Some(0xB2)]);
        assert_eq!([0x6F, 0x70, 0].map(consumer_vk), [None; 3]);
    }

    #[test]
    fn a_relative_mouse_stays_on_the_streamed_display() {
        let out = PxRect { left: -1920, top: 0, right: 0, bottom: 1080 };
        assert_eq!(back_inside(-1920, 1079, out), None);
        assert_eq!(back_inside(0, 500, out), Some((-1, 500)));
        assert_eq!(back_inside(-2000, 1080, out), Some((-1920, 1079)));
    }

    #[test]
    fn hid_reverse_mapping_round_trips() {
        // Every forward-mapped scancode's usage maps back to a scancode with the same usage.
        for sc in (0u16..=0x7F).chain(EXT..=EXT | 0xFF) {
            if let Some(u) = scancode_to_hid(sc) {
                match hid_to_key(u) {
                    Some(KeyCode::Scan(back)) => assert_eq!(scancode_to_hid(back), Some(u), "usage {u:#x}"),
                    Some(KeyCode::Vk { .. }) => {}
                    None => assert_eq!(u, 0x66, "only Power is dropped"),
                }
            }
        }
        assert_eq!(hid_to_key(0x04), Some(KeyCode::Scan(0x1E))); // A
        assert_eq!(hid_to_key(0x28), Some(KeyCode::Scan(0x1C))); // Enter
        assert_eq!(hid_to_key(0x58), Some(KeyCode::Scan(0xE01C))); // KP Enter
        assert_eq!(hid_to_key(0x4F), Some(KeyCode::Scan(0xE04D))); // Right arrow
        assert_eq!(hid_to_key(0x5E), Some(KeyCode::Scan(0x4D))); // KP 6
        assert_eq!(hid_to_key(HID_LCTRL), Some(KeyCode::Scan(0x1D)));
        assert_eq!(hid_to_key(HID_RCTRL), Some(KeyCode::Scan(0xE01D)));
        assert_eq!(hid_to_key(HID_RALT), Some(KeyCode::Scan(0xE038)));
        assert_eq!(hid_to_key(HID_LGUI), Some(KeyCode::Scan(0xE05B)));
        assert_eq!(hid_to_key(HID_RSHIFT), Some(KeyCode::Scan(0x36)), "non-extended wins");
        assert_eq!(hid_to_key(0x46), Some(KeyCode::Scan(0xE037))); // PrintScreen
        assert_eq!(hid_to_key(0x7F), Some(KeyCode::Scan(0xE020))); // Mute
        assert_eq!(hid_to_key(0x80), Some(KeyCode::Scan(0xE030))); // Volume up
        assert_eq!(hid_to_key(0x64), Some(KeyCode::Scan(0x56))); // ISO key
        assert_eq!(hid_to_key(0x32), Some(KeyCode::Scan(0x2B)));
        assert_eq!(hid_to_key(0x73), Some(KeyCode::Scan(0x76))); // F24
        assert_eq!(hid_to_key(HID_PAUSE), Some(KeyCode::Vk { vk: VK_PAUSE, extended: false }));
        assert_eq!(hid_to_key(HID_NUMLOCK), Some(KeyCode::Vk { vk: VK_NUMLOCK, extended: true }));
        assert_eq!(hid_to_key(0x66), None);
        assert_eq!(hid_to_key(0x00), None);
        assert_eq!(hid_to_key(0xFFFF), None);
    }

    #[test]
    fn held_tracking() {
        let mut h = Held::default();
        assert!(h.key(0x04, true));
        assert!(h.key(0x04, true), "autorepeat is passed on");
        assert!(h.key(0xE1, true));
        assert!(!h.key(0x05, false), "up without down is dropped");
        assert!(h.key(0x04, false));
        h.released(Release::Key(0x04), true);
        assert!(!h.key(0x04, false), "released");
        assert!(h.button(0, true));
        assert!(!h.button(0, true));
        assert!(h.button(4, true));
        assert_eq!(h.all(), vec![Release::Button(0), Release::Button(4), Release::Key(0xE1)], "buttons before keys");
        for r in h.all() {
            h.released(r, true);
        }
        assert!(h.is_empty() && !h.has_pending());
        assert!(!h.button(0, false));
    }

    #[test]
    fn only_keys_that_type_are_let_go_early() {
        let mut h = Held::default();
        for k in [0xE1, 0x04, 0x05] {
            h.key(k, true);
        }
        h.button(0, true);
        h.released(Release::Key(0x05), false);
        assert_eq!(h.typing(), [Release::Key(0x04)], "Shift and the button stay, and a refused release isn't tried again here");
    }

    #[test]
    fn refused_release_stays_held_and_pending() {
        let mut h = Held::default();
        h.key(0xE0, true);
        h.button(0, true);
        // Key-up refused (secure desktop): still held, retried later.
        assert!(h.key(0xE0, false));
        h.released(Release::Key(0xE0), false);
        assert!(!h.is_empty());
        assert_eq!(h.pending(), vec![Release::Key(0xE0)]);
        // ReleaseAll where only the first release (the button) got through.
        let all = h.all();
        assert_eq!(all, vec![Release::Button(0), Release::Key(0xE0)]);
        h.released(all[0], true);
        h.released(all[1], false);
        assert_eq!(h.pending(), vec![Release::Key(0xE0)]);
        // Injection works again: the retry clears it.
        h.released(Release::Key(0xE0), true);
        assert!(h.is_empty() && !h.has_pending());
        // Pressed again before the retry: held on purpose, no longer pending.
        h.key(0x04, true);
        h.released(Release::Key(0x04), false);
        h.key(0x04, true);
        assert!(!h.has_pending());
    }

    #[test]
    fn adopted_releases_are_held_and_pending() {
        let mut h = Held::default();
        h.adopt(&[Release::Key(0xE1), Release::Button(0), Release::Key(0x04)]);
        assert_eq!(h.pending(), vec![Release::Button(0), Release::Key(0x04), Release::Key(0xE1)]);
        assert_eq!(describe(&h.pending()), "left button, 2 keys", "the log never says which keys");
        // The new viewer presses one of them: held on purpose, no longer a stuck release.
        h.key(0xE1, true);
        assert_eq!(h.pending(), vec![Release::Button(0), Release::Key(0x04)]);
        assert!(h.key(0xE1, false), "its up is injected as usual");
        h.released(Release::Button(0), true);
        h.released(Release::Key(0x04), true);
        h.released(Release::Key(0xE1), true);
        assert!(h.is_empty() && !h.has_pending());
        assert_eq!(describe(&[Release::Button(7), Release::Key(0x04)]), "button 7, 1 key");
    }

    #[test]
    fn take_pending_hands_over_only_refused_releases() {
        let mut h = Held::default();
        h.key(0xE0, true);
        h.key(0x04, true);
        h.button(1, true);
        h.released(Release::Key(0xE0), false);
        h.released(Release::Button(1), false);
        assert_eq!(h.take_pending(), vec![Release::Button(1), Release::Key(0xE0)]);
        assert!(!h.has_pending());
        assert_eq!(h.all(), vec![Release::Key(0x04)], "keys whose release wasn't tried stay held");
        assert!(h.take_pending().is_empty());
    }

    #[test]
    fn leftover_entries_expire_on_their_own_deadline() {
        let keep = Duration::from_secs(600);
        let t0 = Instant::now();
        let mut l = Leftover::default();
        l.add(&[Release::Key(0xE0), Release::Button(0)], t0, keep);
        // A second session ends just before the first one's releases run out.
        let t1 = t0 + Duration::from_secs(599);
        l.add(&[Release::Key(0xE1)], t1, keep);
        assert_eq!(l.pending(), vec![Release::Key(0xE0), Release::Button(0), Release::Key(0xE1)]);
        assert!(l.settle(&[], t1).is_empty());
        // The left button got through; the first session's key runs out, the second's doesn't.
        let expired = l.settle(&[Release::Button(0)], t0 + keep + Duration::from_secs(1));
        assert_eq!(expired, vec![Release::Key(0xE0)]);
        assert_eq!(l.pending(), vec![Release::Key(0xE1)]);
        assert!(l.settle(&[], t1 + keep - Duration::from_millis(1)).is_empty());
        assert_eq!(l.settle(&[], t1 + keep), vec![Release::Key(0xE1)]);
        assert!(l.is_empty());
    }

    #[test]
    fn leftover_handed_over_again_gets_the_later_deadline() {
        let keep = Duration::from_secs(600);
        let t0 = Instant::now();
        let mut l = Leftover::default();
        l.add(&[Release::Key(0xE0)], t0, keep);
        l.add(&[Release::Key(0xE0)], t0 + Duration::from_secs(300), keep);
        assert_eq!(l.pending(), vec![Release::Key(0xE0)], "no duplicate");
        assert!(l.settle(&[], t0 + keep).is_empty());
        // An older deadline never shortens it.
        l.add(&[Release::Key(0xE0)], t0, keep);
        assert!(l.settle(&[], t0 + keep + Duration::from_secs(299)).is_empty());
        assert_eq!(l.settle(&[], t0 + keep + Duration::from_secs(300)), vec![Release::Key(0xE0)]);
        // A new session takes everything over.
        l.add(&[Release::Button(0), Release::Key(0x04)], t0, keep);
        assert_eq!(l.take(), vec![Release::Button(0), Release::Key(0x04)]);
        assert!(l.is_empty());
    }

    #[test]
    fn to_pixel_survives_an_empty_output() {
        let empty = PxRect { left: 10, top: 20, right: 10, bottom: 20 };
        assert_eq!(to_pixel(0.5, 0.5, empty), (10, 20));
        let inverted = PxRect { left: 10, top: 20, right: 5, bottom: 0 };
        assert_eq!(to_pixel(1.0, 1.0, inverted), (10, 20));
        assert_eq!(to_pixel(f32::NAN, 0.0, inverted), (10, 20));
    }

    #[test]
    fn wheel_accumulates_fractions() {
        let mut w = WheelAccumulator::default();
        assert_eq!(w.add(1.0), 120);
        assert_eq!(w.add(-2.0), -240);
        let mut sum = 0;
        for _ in 0..10 {
            sum += w.add(0.0041); // 0.492 units each
        }
        assert_eq!(sum, 4);
        w.reset();
        assert_eq!(w.add(0.001), 0);
        w.reset();
        assert_eq!(w.add(0.5), 60);
    }

    #[test]
    fn absolute_mapping_hits_the_intended_pixel() {
        // Two monitors: primary 2560x1440 at 0,0; second 1920x1080 at -1920,200.
        let vdesk = PxRect { left: -1920, top: 0, right: 2560, bottom: 1440 };
        let primary = PxRect { left: 0, top: 0, right: 2560, bottom: 1440 };
        let second = PxRect { left: -1920, top: 200, right: 0, bottom: 1280 };
        for out in [primary, second] {
            for &(x, y) in &[(0.0f32, 0.0f32), (1.0, 1.0), (0.5, 0.5), (0.123, 0.987), (-5.0, 7.0)] {
                let (px, py) = to_pixel(x, y, out);
                assert!(px >= out.left && px < out.right && py >= out.top && py < out.bottom);
                let (ax, ay) = to_absolute(px, py, vdesk);
                assert!((0..=65535).contains(&ax) && (0..=65535).contains(&ay));
                assert_eq!(from_absolute(ax, ay, vdesk), (px, py), "{x},{y} on {out:?}");
            }
        }
        assert_eq!(to_pixel(0.0, 0.0, primary), (0, 0));
        assert_eq!(to_pixel(1.0, 1.0, primary), (2559, 1439));
        // Viewers send pixel centers: (px + 0.5) / w maps back to px.
        assert_eq!(to_pixel(100.5 / 2560.0, 7.5 / 1440.0, primary), (100, 7));
    }

    #[test]
    fn cursor_normalization() {
        let out = PxRect { left: 100, top: 0, right: 300, bottom: 100 };
        assert_eq!(normalize(100, 0, out), (0.5 / 200.0, 0.5 / 100.0, true));
        assert!(!normalize(300, 50, out).2);
        assert!(!normalize(99, 50, out).2);
        let (x, y, _) = normalize(199, 49, out);
        assert_eq!(to_pixel(x, y, out), (199, 49));
    }

    #[test]
    fn a_screen_saver_gets_one_key_and_then_another_after_a_while() {
        let (mut g, t) = (SaverGate::default(), Instant::now());
        let ms = Duration::from_millis;
        assert_eq!((g.used(Front::Desktop, t), g.used(Front::Other, t)), (None, None));
        assert!(!g.closed(), "input refused by anything else is none of its business");
        assert_eq!(g.used(Front::ScreenSaver, t), Some(1));
        assert!(g.closed());
        assert_eq!(g.used(Front::ScreenSaver, t + ms(10)), None);
        assert_eq!(g.used(Front::ScreenSaver, t + ms(4990)), None);
        assert_eq!(g.used(Front::ScreenSaver, t + ms(5000)), Some(2), "it is still there");
        assert_eq!(g.used(Front::ScreenSaver, t + ms(5010)), None);
        assert!(!g.look(Front::ScreenSaver));
        assert!(g.look(Front::Desktop));
        assert!(!g.closed() && !g.look(Front::Desktop));
        assert_eq!(g.used(Front::ScreenSaver, t + ms(5020)), Some(1), "the next one gets its own");
    }

    #[test]
    fn a_screen_saver_with_a_password_keeps_input_away_until_somebody_signed_in() {
        let (mut g, t) = (SaverGate::default(), Instant::now());
        assert_eq!(g.used(Front::ScreenSaver, t), Some(1));
        assert!(!g.look(Front::Other), "the lock screen");
        assert_eq!(g.used(Front::Other, t + SaverGate::AGAIN), None, "and it gets no key");
        assert!(g.closed());
        assert!(g.look(Front::Desktop));
    }
}
