//! The keyboard: which key the other computer gets, and repeating held keys. Wayland leaves repeating
//! to the program and only says how fast.

use crate::hid::{HID_LCTRL, HID_LGUI, HID_NUMLOCK};
use crate::hotkeys::Action;
use crate::input::{lock_bits, KeyCtx, KeyOutcome, KeyRouter, HID_CAPSLOCK};
use crate::protocol::{ClientMsg, HostType, INPUT_CAPS_CONSUMER, INPUT_CAPS_LOCKS};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// A key as the desktop reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    /// Linux key code: the position.
    pub code: u32,
    /// What it means here with the current layout and Num Lock (XKB key symbol).
    pub sym: u32,
    /// Held, it repeats (letters do, Shift doesn't).
    pub repeats: bool,
}

const SYM_CAPS_LOCK: u32 = 0xFFE5;
const SYM_NUM_LOCK: u32 = 0xFF7F;

/// HID usage of a Linux key code: `host::evdev`'s table the other way round.
pub fn evdev_to_hid(code: u32) -> Option<u16> {
    static TABLE: OnceLock<[u16; 256]> = OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut t = [0; 256];
        // Backwards: of two usages for one key, the first is the usual one.
        for usage in (0x04..=0xE7u16).rev() {
            if let Some(code) = crate::host::evdev::hid_to_evdev(usage) {
                t[code as usize] = usage;
            }
        }
        t
    });
    table.get(code as usize).copied().filter(|&u| u != 0)
}

/// Keypad keys while Num Lock is off: the usage of what they do then. A Mac has no Num Lock, so it
/// has to be told. `Some(0)` = nothing (the 5).
fn keypad_nav(sym: u32) -> Option<u16> {
    // KP_Home, Left, Up, Right, Down, Prior, Next, End, Begin, Insert, Delete.
    const NAV: [u16; 11] = [0x4A, 0x50, 0x52, 0x4F, 0x51, 0x4B, 0x4E, 0x4D, 0, 0x49, 0x4C];
    sym.checked_sub(0xFF95).and_then(|i| NAV.get(i as usize)).copied()
}

/// Modifier key remapped in XKB (for example `altwin:swap_alt_win`, `ctrl:swap_lalt_lctl`,
/// `ctrl:swapcaps`). Keeps left/right distinction and maps `Meta_L`/`Meta_R` (Shift+Alt on US XKB)
/// back to Alt; other symbols such as `ISO_Level3_Shift` (AltGr) fall back to the physical key.
fn modifier_sym(sym: u32) -> Option<u16> {
    Some(match sym {
        0xFFE1 => 0xE1,          // Shift_L
        0xFFE2 => 0xE5,          // Shift_R
        0xFFE3 => HID_LCTRL,     // Control_L
        0xFFE4 => 0xE4,          // Control_R
        0xFFE9 | 0xFFE7 => 0xE2, // Alt_L, Meta_L
        0xFFEA | 0xFFE8 => 0xE6, // Alt_R, Meta_R
        0xFFEB => HID_LGUI,      // Super_L
        0xFFEC => 0xE7,          // Super_R
        SYM_CAPS_LOCK => HID_CAPSLOCK,
        _ => return None,
    })
}

/// Caps Lock with another job here: the usage of that job. `Some(0)` = nothing. Sent as itself it
/// would switch capitals on a Mac or PC. Another Linux computer may have given it the same job
/// (Omarchy: Compose with Shift), so it gets the key.
fn other_caps(sym: u32, host: Option<HostType>) -> Option<u16> {
    Some(match sym {
        SYM_CAPS_LOCK => return None,
        0xFFE3 | 0xFFE4 => HID_LCTRL,
        0xFFEB | 0xFFEC => HID_LGUI,
        0xFF1B => 0x29, // Escape
        0xFF08 => 0x2A, // Backspace
        _ if host == Some(HostType::Linux) => return None,
        _ => 0,
    })
}

/// Media keys that only the consumer page has.
fn consumer(code: u32) -> Option<u16> {
    Some(match code {
        163 => 0xB5, // next
        164 => 0xCD, // play/pause
        165 => 0xB6, // previous
        166 => 0xB7, // stop
        _ => return None,
    })
}

/// What a key does.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Nothing,
    Send(ClientMsg),
    Do(Action),
    Volume(Volume),
}

/// The volume keys act here, where the sound plays, as in the Windows viewer. While Glide has the
/// desktop's shortcuts, it has to turn the volume itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Volume {
    Up,
    Down,
    Mute,
}

fn volume(code: u32) -> Option<Volume> {
    Some(match code {
        113 => Volume::Mute,
        114 => Volume::Down,
        115 => Volume::Up,
        _ => return None,
    })
}

pub struct Keyboard {
    router: KeyRouter,
    ctrl_as_cmd: bool,
    /// What the host says it is (§3.8). None = it doesn't say, or not yet.
    host: Option<HostType>,
    /// Keys go to the other computer (Ctrl+Alt+Shift+K turns it off and on).
    pub captured: bool,
    /// The host's §3.6 InputCaps.
    pub host_caps: u32,
    locks: u8,
    focused: bool,
    /// Keys per second and the wait before the first one, as the desktop is set.
    pub rate: u32,
    pub delay: Duration,
    repeating: Option<(Key, Instant)>,
}

impl Keyboard {
    /// `ctrl_as_cmd`: the user's choice for Macs. No other system has a Command key.
    pub fn new(ctrl_as_cmd: bool) -> Keyboard {
        Keyboard {
            router: KeyRouter::default(),
            ctrl_as_cmd,
            host: None,
            captured: true,
            host_caps: 0,
            locks: 0,
            focused: false,
            rate: 25,
            delay: Duration::from_millis(600),
            repeating: None,
        }
    }

    pub fn on_key(&mut self, key: Key, down: bool, now: Instant) -> Outcome {
        let out = self.route(key, down);
        if !down {
            // Another key let go of doesn't stop the one that repeats.
            self.repeating.take_if(|(k, _)| k.code == key.code);
        } else if key.repeats && self.rate > 0 && matches!(out, Outcome::Send(_) | Outcome::Volume(Volume::Up | Volume::Down)) {
            self.repeating = Some((key, now + self.delay));
        } else if key.repeats {
            self.repeating = None;
        }
        out
    }

    fn route(&mut self, key: Key, down: bool) -> Outcome {
        if let Some(usage) = consumer(key.code) {
            let send = self.captured && self.host_caps & INPUT_CAPS_CONSUMER != 0;
            return if send { Outcome::Send(ClientMsg::ConsumerKey { usage, down }) } else { Outcome::Nothing };
        }
        if let Some(v) = volume(key.code) {
            return if down { Outcome::Volume(v) } else { Outcome::Nothing };
        }
        let Some(usage) = evdev_to_hid(key.code) else { return Outcome::Nothing };
        // Pressed before the keys were let go of, or in Glide's menu: nobody waits for this release.
        if !down && !self.router.holds(key.code as u16) {
            return Outcome::Nothing;
        }
        let means = if usage == HID_CAPSLOCK {
            other_caps(key.sym, self.host)
        } else if (HID_LCTRL..=0xE7).contains(&usage) {
            modifier_sym(key.sym)
        } else {
            keypad_nav(key.sym)
        };
        let resolved = means.unwrap_or(usage);
        // A lock key that locks here is told as a state. One with another job is a key like any other.
        let is_lock = (resolved == HID_CAPSLOCK && key.sym == SYM_CAPS_LOCK) || (usage == HID_NUMLOCK && key.sym == SYM_NUM_LOCK);
        let ctx = KeyCtx { forwarding: self.captured, ctrl_as_cmd: self.ctrl_as_cmd && HostType::is_mac(self.host), locks_local: is_lock && self.host_caps & INPUT_CAPS_LOCKS != 0 };
        match self.router.on_key(key.code as u16, resolved, down, ctx) {
            KeyOutcome::Hotkey(a) => Outcome::Do(a),
            KeyOutcome::Send(hid_usage) => Outcome::Send(ClientMsg::Key { hid_usage, down }),
            KeyOutcome::Swallow | KeyOutcome::Local => Outcome::Nothing,
        }
    }

    /// The held key's next repeat, once it is due: another "down".
    pub fn repeat(&mut self, now: Instant) -> Outcome {
        let Some((key, due)) = self.repeating.filter(|(_, due)| now >= *due) else { return Outcome::Nothing };
        // After a pause (a busy computer) it goes on from now, without catching up.
        self.repeating = Some((key, now.max(due + Duration::from_secs(1) / self.rate.max(1))));
        let out = self.route(key, true);
        if !matches!(out, Outcome::Send(_) | Outcome::Volume(_)) {
            self.repeating = None;
        }
        out
    }

    /// How long until `repeat` has something.
    pub fn repeat_in(&self, now: Instant) -> Option<Duration> {
        self.repeating.map(|(_, due)| due.saturating_duration_since(now))
    }

    /// The window got or lost the keyboard. The other computer lets go of every key when it is lost:
    /// their releases go elsewhere.
    pub fn on_focus(&mut self, focused: bool) -> Option<ClientMsg> {
        self.focused = focused;
        if focused {
            return self.lock_state();
        }
        self.let_go()
    }

    /// The user's choice for Macs changed. Held keys were sent the old way: they are let go of first.
    pub fn set_ctrl_as_cmd(&mut self, on: bool) -> Option<ClientMsg> {
        self.ctrl_as_cmd = on;
        self.let_go()
    }

    pub fn ctrl_as_cmd(&self) -> bool {
        self.ctrl_as_cmd
    }

    /// Ctrl, Shift, Alt or Super is held.
    pub fn modifier_held(&self) -> bool {
        self.router.down.iter().any(|&usage| (HID_LCTRL..=0xE7).contains(&usage))
    }

    /// A key is held, on the other computer or here.
    pub fn holds(&self) -> bool {
        !self.router.down.is_empty() || self.repeating.is_some()
    }

    /// Hands the keyboard back to this computer, or takes it again.
    pub fn toggle_capture(&mut self) -> Option<ClientMsg> {
        self.captured = !self.captured;
        if self.captured {
            return self.lock_state();
        }
        self.let_go()
    }

    fn let_go(&mut self) -> Option<ClientMsg> {
        self.router.reset();
        self.repeating = None;
        Some(ClientMsg::ReleaseAll)
    }

    /// The host says what it is. Held keys were sent as they are on a Mac: they are let go of first.
    pub fn on_host(&mut self, host: HostType) -> Option<ClientMsg> {
        let changes = self.ctrl_as_cmd && HostType::is_mac(self.host) != HostType::is_mac(Some(host));
        self.host = Some(host);
        if changes && !self.router.down.is_empty() { self.let_go() } else { None }
    }

    pub fn on_locks(&mut self, caps: bool, num: bool, scroll: bool) -> Option<ClientMsg> {
        let now = lock_bits(caps, num, scroll);
        (std::mem::replace(&mut self.locks, now) != now).then(|| self.lock_state()).flatten()
    }

    /// After a key with another job here was sent as Caps Lock: where that computer has the usual
    /// Caps Lock, its state is put right again.
    pub fn after_key(&self, key: Key, down: bool) -> Option<ClientMsg> {
        let sent_as_itself = !down && evdev_to_hid(key.code) == Some(HID_CAPSLOCK) && key.sym != SYM_CAPS_LOCK && other_caps(key.sym, self.host).is_none();
        sent_as_itself.then(|| self.lock_state()).flatten()
    }

    /// For a host that takes it, when it may have missed a change.
    pub fn lock_state(&self) -> Option<ClientMsg> {
        (self.focused && self.captured && self.host_caps & INPUT_CAPS_LOCKS != 0).then_some(ClientMsg::LockState { locks: self.locks })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{LOCK_CAPS, LOCK_NUM};

    fn key(code: u32) -> Key {
        Key { code, sym: 0x61, repeats: true }
    }
    fn modifier(code: u32) -> Key {
        let sym = match code {
            29 => 0xFFE3,  // Control_L
            97 => 0xFFE4,  // Control_R
            42 => 0xFFE1,  // Shift_L
            54 => 0xFFE2,  // Shift_R
            56 => 0xFFE9,  // Alt_L
            100 => 0xFFEA, // Alt_R
            125 => 0xFFEB, // Super_L
            126 => 0xFFEC, // Super_R
            _ => 0,
        };
        Key { code, sym, repeats: false }
    }
    fn sent(usage: u16, down: bool) -> Outcome {
        Outcome::Send(ClientMsg::Key { hid_usage: usage, down })
    }

    #[test]
    fn positions_there_and_back() {
        for usage in (0x04..=0xE7).filter(|&u| u != 0x32) {
            if let Some(code) = crate::host::evdev::hid_to_evdev(usage) {
                assert_eq!(evdev_to_hid(code), Some(usage), "key {code}");
            }
        }
        assert_eq!(evdev_to_hid(43), Some(0x31), "the backslash key, not its ISO twin");
        assert_eq!(evdev_to_hid(116), None, "Power stays here");
        assert_eq!((evdev_to_hid(0), evdev_to_hid(0x110), evdev_to_hid(u32::MAX)), (None, None, None));
    }

    #[test]
    fn control_becomes_command() {
        let (mut k, t) = (Keyboard::new(true), Instant::now());
        assert_eq!(k.on_key(modifier(29), true, t), sent(HID_LGUI, true));
        assert_eq!(k.on_key(key(46), true, t), sent(0x06, true)); // C
        k.on_key(key(46), false, t);
        assert_eq!(k.on_key(modifier(29), false, t), sent(HID_LGUI, false));
        // Only if the user wants it, and only on a Mac or a host that doesn't say what it is.
        use HostType::*;
        for (host, mac) in [(None, true), (Some(Mac), true), (Some(Windows), false), (Some(Linux), false), (Some(Unknown), false)] {
            for wanted in [true, false] {
                let mut k = Keyboard::new(wanted);
                k.host = host;
                let (ctrl, logo) = if wanted && mac { (HID_LGUI, HID_LCTRL) } else { (HID_LCTRL, HID_LGUI) };
                assert_eq!(k.on_key(modifier(29), true, t), sent(ctrl, true), "{host:?} {wanted}");
                assert_eq!(k.on_key(modifier(125), true, t), sent(logo, true), "{host:?} {wanted}");
            }
        }
        // The host says it while Ctrl is held: Command doesn't stay down there.
        let mut k = Keyboard::new(true);
        assert_eq!(k.on_host(Mac), None);
        assert_eq!(k.on_key(modifier(29), true, t), sent(HID_LGUI, true));
        assert_eq!(k.on_host(Mac), None);
        assert_eq!(k.on_host(Linux), Some(ClientMsg::ReleaseAll));
        k.on_key(modifier(29), false, t);
        assert_eq!(k.on_key(modifier(29), true, t), sent(HID_LCTRL, true));
    }

    #[test]
    fn held_keys_repeat_at_the_desktops_pace() {
        let (mut k, t) = (Keyboard::new(true), Instant::now());
        let ms = Duration::from_millis;
        (k.rate, k.delay) = (20, ms(400));
        let a = || sent(0x04, true);
        k.on_key(key(30), true, t);
        assert_eq!((k.repeat(t + ms(399)), k.repeat_in(t + ms(399))), (Outcome::Nothing, Some(ms(1))));
        assert_eq!(k.repeat(t + ms(400)), a());
        assert_eq!(k.repeat(t + ms(449)), Outcome::Nothing);
        assert_eq!(k.repeat(t + ms(450)), a());
        // After a pause: one, not all that were missed.
        assert_eq!((k.repeat(t + ms(2000)), k.repeat(t + ms(2000))), (a(), a()));
        assert_eq!(k.repeat(t + ms(2001)), Outcome::Nothing);
        // Shift pressed on top changes nothing, and neither does letting go of it.
        k.on_key(modifier(42), true, t);
        k.on_key(modifier(42), false, t);
        assert!(k.repeat_in(t).is_some());
        // The newest key repeats; letting go of the older one doesn't stop it.
        k.on_key(key(48), true, t);
        k.on_key(key(30), false, t);
        assert_eq!(k.repeat(t + ms(400)), sent(0x05, true));
        k.on_key(key(48), false, t);
        assert_eq!(k.repeat_in(t), None);
        // Turned off on this desktop.
        k.rate = 0;
        k.on_key(key(30), true, t);
        assert_eq!(k.repeat_in(t), None);
    }

    #[test]
    fn losing_the_keyboard_lets_go_of_everything() {
        let (mut k, t) = (Keyboard::new(true), Instant::now());
        assert_eq!(k.on_focus(true), None);
        assert!(!k.holds());
        k.on_key(key(30), true, t);
        assert!(k.holds());
        assert_eq!(k.on_focus(false), Some(ClientMsg::ReleaseAll));
        assert_eq!(k.repeat_in(t), None);
        assert!(!k.holds());
    }

    #[test]
    fn the_way_out_always_works() {
        let (mut k, t) = (Keyboard::new(true), Instant::now());
        let chord = |k: &mut Keyboard| {
            for m in [29, 56, 42] {
                k.on_key(modifier(m), true, t);
            }
            let r = k.on_key(key(37), true, t); // K
            for c in [37, 42, 56, 29] {
                k.on_key(key(c), false, t);
            }
            r
        };
        assert_eq!(chord(&mut k), Outcome::Do(Action::ToggleKeyboardCapture));
        assert_eq!(k.repeat_in(t), None, "a shortcut of Glide's doesn't repeat");
        assert_eq!(k.toggle_capture(), Some(ClientMsg::ReleaseAll));
        assert_eq!(k.on_key(key(30), true, t), Outcome::Nothing);
        assert_eq!(k.repeat_in(t), None);
        k.on_key(key(30), false, t);
        // The same keys bring it back.
        assert_eq!(chord(&mut k), Outcome::Do(Action::ToggleKeyboardCapture));
        k.toggle_capture();
        assert_eq!(k.on_key(key(30), true, t), sent(0x04, true));
    }

    #[test]
    fn lock_keys() {
        let (mut k, t) = (Keyboard::new(true), Instant::now());
        let caps = Key { code: 58, sym: SYM_CAPS_LOCK, repeats: false };
        // An older host gets the key itself.
        assert_eq!(k.on_key(caps, true, t), sent(HID_CAPSLOCK, true));
        k.on_key(caps, false, t);
        assert_eq!(k.on_locks(true, false, false), None);
        // A newer one the state: at first, when it changes, and after the window had lost the keyboard.
        k.host_caps = INPUT_CAPS_LOCKS;
        assert_eq!(k.lock_state(), None, "not our keyboard");
        assert_eq!(k.on_focus(true), Some(ClientMsg::LockState { locks: LOCK_CAPS }));
        assert_eq!(k.on_key(caps, true, t), Outcome::Nothing);
        assert_eq!(k.on_locks(true, true, false), Some(ClientMsg::LockState { locks: LOCK_CAPS | LOCK_NUM }));
        assert_eq!(k.on_locks(true, true, false), None);
        k.on_key(caps, false, t);
        // With another job: Omarchy's Compose (with Shift), Escape, Control.
        for (sym, mac, linux) in [(0xFF20, None, Some(HID_CAPSLOCK)), (0xFF1B, Some(0x29), Some(0x29)), (0xFFE3, Some(HID_LGUI), Some(HID_LCTRL))] {
            for (host, usage) in [(HostType::Mac, mac), (HostType::Linux, linux)] {
                let mut k = Keyboard::new(true);
                k.host = Some(host);
                k.host_caps = INPUT_CAPS_LOCKS;
                let expected = usage.map_or(Outcome::Nothing, |u| sent(u, true));
                let key = Key { sym, ..caps };
                assert_eq!(k.on_key(key, true, t), expected, "{sym:x} {host:?}");
                k.on_focus(true);
                let itself = usage == Some(HID_CAPSLOCK);
                assert_eq!((k.after_key(key, true), k.after_key(key, false).is_some(), k.after_key(caps, false)), (None, itself, None));
            }
        }
    }

    #[test]
    fn a_release_without_its_press_stays_here() {
        let (mut k, t) = (Keyboard::new(false), Instant::now());
        k.on_focus(true);
        assert_eq!(k.on_key(key(1), false, t), Outcome::Nothing, "Escape closed the menu");
        assert_eq!(k.on_key(key(30), true, t), sent(0x04, true));
        assert_eq!(k.on_focus(false), Some(ClientMsg::ReleaseAll));
        k.on_focus(true);
        assert_eq!(k.on_key(key(30), false, t), Outcome::Nothing, "the other computer let go of it already");
        assert_eq!(k.on_key(key(30), true, t), sent(0x04, true));
        assert_eq!(k.on_key(key(30), false, t), sent(0x04, false));
    }

    #[test]
    fn keypad_without_num_lock() {
        let (mut k, t) = (Keyboard::new(true), Instant::now());
        let seven = |sym| Key { code: 71, sym, repeats: true };
        assert_eq!(k.on_key(seven(0xFF95), true, t), sent(0x4A, true), "Home");
        // Num Lock turned on in between: what went down comes up.
        assert_eq!(k.on_key(seven(0xFFB7), false, t), sent(0x4A, false));
        assert_eq!(k.on_key(seven(0xFFB7), true, t), sent(0x5F, true), "7");
        assert_eq!(k.on_key(Key { code: 76, sym: 0xFF9D, repeats: true }, true, t), Outcome::Nothing, "the 5 does nothing");
        assert_eq!((keypad_nav(0xFF94), keypad_nav(0xFF9F), keypad_nav(0xFFA0)), (None, Some(0x4C), None));
    }

    #[test]
    fn volume_keys_act_here_and_repeat() {
        let (mut k, t) = (Keyboard::new(true), Instant::now());
        let key = |code| Key { code, sym: 0x1008_FF13, repeats: true };
        assert_eq!(k.on_key(key(115), true, t), Outcome::Volume(Volume::Up));
        assert_eq!(k.repeat(t + k.delay), Outcome::Volume(Volume::Up));
        assert_eq!((k.on_key(key(115), false, t), k.repeat_in(t)), (Outcome::Nothing, None));
        assert_eq!(k.on_key(key(113), true, t), Outcome::Volume(Volume::Mute));
        assert_eq!(k.repeat_in(t), None, "mute doesn't flutter");
    }

    #[test]
    fn media_keys() {
        let (mut k, t) = (Keyboard::new(true), Instant::now());
        let play = Key { code: 164, sym: 0x1008_FF14, repeats: false };
        assert_eq!(k.on_key(play, true, t), Outcome::Nothing);
        k.host_caps = INPUT_CAPS_CONSUMER;
        assert_eq!(k.on_key(play, true, t), Outcome::Send(ClientMsg::ConsumerKey { usage: 0xCD, down: true }));
        k.captured = false;
        assert_eq!(k.on_key(play, true, t), Outcome::Nothing);
    }

    #[test]
    fn xkb_remapped_modifiers_follow_their_symbol() {
        let (mut k, t) = (Keyboard::new(false), Instant::now());
        k.host = Some(HostType::Mac);
        // altwin:swap_alt_win: physical Left Alt (56) emits Super_L, physical Left Super (125) emits Alt_L.
        let alt_as_super = Key { code: 56, sym: 0xFFEB, repeats: false };
        let super_as_alt = Key { code: 125, sym: 0xFFE9, repeats: false };
        assert_eq!(k.on_key(alt_as_super, true, t), sent(HID_LGUI, true));
        assert_eq!(k.on_key(alt_as_super, false, t), sent(HID_LGUI, false));
        assert_eq!(k.on_key(super_as_alt, true, t), sent(0xE2, true));
        assert_eq!(k.on_key(super_as_alt, false, t), sent(0xE2, false));

        // Shift+Alt on US XKB produces Meta_L (0xFFE7) / Meta_R (0xFFE8) -> still Alt.
        let meta_l = Key { code: 56, sym: 0xFFE7, repeats: false };
        assert_eq!(k.on_key(meta_l, true, t), sent(0xE2, true));
        assert_eq!(k.on_key(meta_l, false, t), sent(0xE2, false));

        // Right Alt as AltGr (ISO_Level3_Shift, 0xFE03) or missing xkb (0) keeps physical Right Alt.
        for sym in [0xFE03, 0] {
            let ralt = Key { code: 100, sym, repeats: false };
            assert_eq!(k.on_key(ralt, true, t), sent(0xE6, true), "{sym:x}");
            assert_eq!(k.on_key(ralt, false, t), sent(0xE6, false), "{sym:x}");
        }

        // ctrl:swapcaps: physical Left Ctrl (29) mapped to Caps_Lock acts as a lock key.
        k.host_caps = INPUT_CAPS_LOCKS;
        let ctrl_as_caps = Key { code: 29, sym: SYM_CAPS_LOCK, repeats: false };
        assert_eq!(k.on_key(ctrl_as_caps, true, t), Outcome::Nothing, "synced via LockState");
        assert_eq!(k.on_key(ctrl_as_caps, false, t), Outcome::Nothing);
        k.host_caps = 0;
        assert_eq!(k.on_key(ctrl_as_caps, true, t), sent(HID_CAPSLOCK, true));
        assert_eq!(k.on_key(ctrl_as_caps, false, t), sent(HID_CAPSLOCK, false));
    }
}
