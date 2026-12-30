//! Viewer-local hotkeys. They are matched on *physical* keys (HID usages before the
//! Ctrl→Cmd remap) and never forwarded to the host.
//!
//! All letter hotkeys use Ctrl+Alt+Shift (= Cmd+Option+Shift on the Mac side after the remap),
//! a combination macOS apps essentially never bind, so they don't shadow Mac shortcuts.

use crate::hid::{HID_LALT, HID_LCTRL, HID_LGUI, HID_LSHIFT, HID_RALT, HID_RCTRL, HID_RGUI, HID_RSHIFT};
use crate::protocol::Mode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Action {
    // Named variants only (no hand-numbered discriminants): the u8 value is just a WPARAM round
    // trip inside one binary, and `from_u8` is derived from `TABLE`. New actions add a line here
    // and a `TABLE` row.
    ToggleHud = 1,
    CycleMode,
    ToggleFullscreen,
    ToggleKeyboardCapture,
    RequestKeyframe,
    Reconnect,
    ToggleMute,
    OpenMenu,
    /// Latency test mode: read the host's test pattern back (docs/LATENCY.md).
    LatencyTest,
    PullFiles,
    CancelFiles,
    /// Stream the Mac display to the right / left of the current one (PROTOCOL.md §3.5).
    NextDisplay,
    PrevDisplay,
    /// Relative mouse ("pointer lock") for games and 3D apps (PROTOCOL.md §3.6).
    ToggleRelativeMouse,
}

impl Action {
    /// Inverse of `action as u8` (every action has a `TABLE` row).
    pub fn from_u8(v: u8) -> Option<Action> {
        TABLE.iter().map(|t| t.1).find(|a| *a as u8 == v)
    }
    /// For hints in Settings that refer to a particular action.
    pub(crate) fn accelerator(self) -> String {
        let binding = TABLE.iter().find(|t| t.1 == self).expect("every action has a hotkey");
        accelerator(binding.0)
    }

    /// Name used by the `GLIDE_TEST_ACTIONS` test hook.
    pub fn from_name(s: &str) -> Option<Action> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "hud" | "h" => Action::ToggleHud,
            "mode" | "m" => Action::CycleMode,
            "fullscreen" | "f" => Action::ToggleFullscreen,
            "keyboard" | "k" => Action::ToggleKeyboardCapture,
            "keyframe" | "r" => Action::RequestKeyframe,
            "reconnect" | "d" => Action::Reconnect,
            "mute" | "a" => Action::ToggleMute,
            "menu" | "space" => Action::OpenMenu,
            "pullfiles" | "v" => Action::PullFiles,
            "cancelfiles" | "x" => Action::CancelFiles,
            "latency" | "l" => Action::LatencyTest,
            "nextdisplay" | "right" => Action::NextDisplay,
            "prevdisplay" | "left" => Action::PrevDisplay,
            "relative" | "g" => Action::ToggleRelativeMouse,
            _ => return None,
        })
    }
}

/// HID usages of the hotkey letters.
pub const KEY_A: u16 = 0x04;
pub const KEY_D: u16 = 0x07;
pub const KEY_F: u16 = 0x09;
pub const KEY_G: u16 = 0x0A;
pub const KEY_H: u16 = 0x0B;
pub const KEY_K: u16 = 0x0E;
pub const KEY_L: u16 = 0x0F;
pub const KEY_M: u16 = 0x10;
pub const KEY_R: u16 = 0x15;
pub const KEY_SPACE: u16 = 0x2C;
pub const KEY_V: u16 = 0x19;
pub const KEY_X: u16 = 0x1B;
pub const KEY_ENTER: u16 = 0x28;
pub const KEY_F11: u16 = 0x44;
pub const KEY_RIGHT: u16 = 0x4F;
pub const KEY_LEFT: u16 = 0x50;

/// Physical key, action and explanation for both Settings and command-line help.
/// All of these use Ctrl+Alt+Shift. The two other fullscreen keys are matched separately.
pub const TABLE: &[(u16, Action, &str)] = &[
    (KEY_SPACE, Action::OpenMenu, "Open the Glide menu"),
    (KEY_F, Action::ToggleFullscreen, "Enter or leave full screen (also F11 or Alt+Enter)"),
    (KEY_K, Action::ToggleKeyboardCapture, "Switch which computer gets the keyboard"),
    (KEY_A, Action::ToggleMute, "Mute or unmute sound"),
    (KEY_H, Action::ToggleHud, "Show or hide connection details"),
    (KEY_M, Action::CycleMode, "Switch between Fast, Hybrid and Sharp"),
    (KEY_R, Action::RequestKeyframe, "Refresh a blurry picture"),
    (KEY_LEFT, Action::PrevDisplay, "Show the previous display"),
    (KEY_RIGHT, Action::NextDisplay, "Show the next display"),
    (KEY_V, Action::PullFiles, "Receive files copied on the other computer"),
    (KEY_X, Action::CancelFiles, "Cancel the file transfer"),
    (KEY_D, Action::Reconnect, "Disconnect and reconnect"),
    (KEY_G, Action::ToggleRelativeMouse, "Lock or release the pointer for games and 3D apps"),
    (KEY_L, Action::LatencyTest, "Start or stop the latency test"),
];

/// Read the key from the same HID usage the viewer matches. Letter usages are consecutive.
pub(crate) fn accelerator(usage: u16) -> String {
    let mut keys = String::from("Ctrl+Alt+Shift+");
    match usage {
        KEY_SPACE => keys.push_str("Space"),
        KEY_LEFT => keys.push('←'),
        KEY_RIGHT => keys.push('→'),
        KEY_A..=0x1D => keys.push(char::from(b'A' + (usage - KEY_A) as u8)),
        _ => unreachable!("missing hotkey label for {usage}"),
    }
    keys
}

pub fn help() -> String {
    TABLE.iter().map(|&(usage, action, about)| {
        let detail = match action {
            Action::RequestKeyframe => " (request a keyframe)",
            Action::LatencyTest => " (run glide-probe --pattern-only on the other computer)",
            _ => "",
        };
        format!("  {}  {about}{detail}", accelerator(usage))
    }).collect::<Vec<_>>().join("\n")
}

/// Physical modifier state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
}

impl Mods {
    pub fn from_held(held: impl IntoIterator<Item = u16>) -> Mods {
        let mut m = Mods::default();
        for u in held {
            match u {
                HID_LCTRL | HID_RCTRL => m.ctrl = true,
                HID_LALT | HID_RALT => m.alt = true,
                HID_LSHIFT | HID_RSHIFT => m.shift = true,
                HID_LGUI | HID_RGUI => m.win = true,
                _ => {}
            }
        }
        m
    }
}

/// The local action for a key-down of `usage` with modifiers `m` held, if any.
pub fn match_hotkey(m: Mods, usage: u16) -> Option<Action> {
    if usage == KEY_F11 && !m.ctrl && !m.alt && !m.win {
        return Some(Action::ToggleFullscreen);
    }
    if usage == KEY_ENTER && m.alt && !m.ctrl && !m.win {
        return Some(Action::ToggleFullscreen);
    }
    if m.ctrl && m.alt && m.shift && !m.win {
        return TABLE.iter().find(|t| t.0 == usage).map(|t| t.1);
    }
    None
}

/// Next mode for Ctrl+Alt+Shift+M: fast → hybrid → sharp → fast. Without HEVC 4:4:4 decode
/// only fast is possible.
pub fn next_mode(cur: Mode, has444: bool) -> Mode {
    if !has444 {
        return Mode::Fast;
    }
    match cur {
        Mode::Fast => Mode::Hybrid,
        Mode::Hybrid => Mode::Sharp,
        Mode::Sharp => Mode::Fast,
    }
}

pub fn mode_label(m: Mode) -> &'static str {
    match m {
        Mode::Fast => "Fast (favor responsiveness)",
        Mode::Hybrid => "Hybrid (sharpen text at rest)",
        Mode::Sharp => "Sharp (full color detail)",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAS: Mods = Mods { ctrl: true, alt: true, shift: true, win: false };

    #[test]
    fn letter_hotkeys_need_ctrl_alt_shift() {
        assert_eq!(match_hotkey(CAS, KEY_H), Some(Action::ToggleHud));
        assert_eq!(match_hotkey(CAS, KEY_M), Some(Action::CycleMode));
        assert_eq!(match_hotkey(CAS, KEY_F), Some(Action::ToggleFullscreen));
        assert_eq!(match_hotkey(CAS, KEY_K), Some(Action::ToggleKeyboardCapture));
        assert_eq!(match_hotkey(CAS, KEY_R), Some(Action::RequestKeyframe));
        assert_eq!(match_hotkey(CAS, KEY_D), Some(Action::Reconnect));
        assert_eq!(match_hotkey(CAS, KEY_A), Some(Action::ToggleMute));
        assert_eq!(match_hotkey(CAS, KEY_SPACE), Some(Action::OpenMenu));
        assert_eq!(match_hotkey(Mods { ctrl: true, ..Default::default() }, KEY_SPACE), None, "Cmd+Space goes to the Mac");
        assert_eq!(match_hotkey(CAS, KEY_V), Some(Action::PullFiles));
        assert_eq!(match_hotkey(CAS, KEY_X), Some(Action::CancelFiles));
        assert_eq!(match_hotkey(Mods { ctrl: true, ..Default::default() }, KEY_V), None, "Ctrl+V (Cmd+V) still pastes on the Mac");
        assert_eq!(match_hotkey(CAS, 0x05 /* B */), None);
        assert_eq!(match_hotkey(CAS, KEY_RIGHT), Some(Action::NextDisplay));
        assert_eq!(match_hotkey(CAS, KEY_LEFT), Some(Action::PrevDisplay));
        assert_eq!(match_hotkey(Mods { ctrl: true, alt: true, ..Default::default() }, KEY_RIGHT), None, "Cmd+Opt+→ goes to the Mac");
        assert_eq!(match_hotkey(Mods { ctrl: true, shift: true, ..Default::default() }, KEY_LEFT), None, "Cmd+Shift+← selects text on the Mac");
        assert_eq!(match_hotkey(Mods::default(), KEY_RIGHT), None);
        // missing any modifier → forwarded to the host as usual (e.g. Cmd+Shift+H, Cmd+Opt+H)
        for m in [
            Mods { ctrl: false, ..CAS },
            Mods { alt: false, ..CAS },
            Mods { shift: false, ..CAS },
            Mods { win: true, ..CAS },
            Mods::default(),
        ] {
            assert_eq!(match_hotkey(m, KEY_H), None, "{m:?}");
        }
    }

    #[test]
    fn fullscreen_keys() {
        assert_eq!(match_hotkey(Mods::default(), KEY_F11), Some(Action::ToggleFullscreen));
        assert_eq!(match_hotkey(Mods { shift: true, ..Default::default() }, KEY_F11), Some(Action::ToggleFullscreen));
        assert_eq!(match_hotkey(Mods { ctrl: true, ..Default::default() }, KEY_F11), None, "Cmd+F11 goes to the Mac");
        assert_eq!(match_hotkey(Mods { alt: true, ..Default::default() }, KEY_ENTER), Some(Action::ToggleFullscreen));
        assert_eq!(match_hotkey(Mods::default(), KEY_ENTER), None);
        assert_eq!(match_hotkey(Mods { alt: true, ctrl: true, ..Default::default() }, KEY_ENTER), None);
    }

    #[test]
    fn advertised_shortcuts_match_the_menu_and_run_once_before_remapping() {
        use crate::input::{KeyCtx, KeyOutcome, KeyRouter};
        use crate::menu_model::{build, system_items, to_text, MenuState};

        let state = MenuState { connected: true, files_on: true, displays: Some(Default::default()), ..Default::default() };
        let menu = to_text(&build(&state)) + &to_text(&system_items(&state));
        let help = help();
        for &(usage, action, about) in TABLE {
            let keys = accelerator(usage);
            assert_eq!(action.accelerator(), keys);
            let key = keys.strip_prefix("Ctrl+Alt+Shift+").unwrap();
            let name = match key {
                "←" => "left",
                "→" => "right",
                _ => key,
            };
            assert_eq!(Action::from_name(name), Some(action), "{keys}");
            assert!(menu.contains(&keys), "{keys}");
            assert!(help.contains(&format!("{keys}  {about}")));

            let mut router = KeyRouter::default();
            let ctx = KeyCtx { forwarding: true, ctrl_as_cmd: true, locks_local: false };
            for m in [HID_LCTRL, HID_RALT, HID_RSHIFT] {
                router.on_key(m, m, true, ctx);
            }
            assert_eq!(router.on_key(usage, usage, true, ctx), KeyOutcome::Hotkey(action));
            assert_eq!(router.on_key(usage, usage, true, ctx), KeyOutcome::Swallow);
            assert_eq!(router.on_key(usage, usage, false, ctx), KeyOutcome::Swallow);
        }
    }

    #[test]
    fn mods_from_physical_keys() {
        let m = Mods::from_held([HID_RCTRL, HID_LALT, HID_RSHIFT, 0x04]);
        assert_eq!(m, CAS);
        assert_eq!(Mods::from_held([HID_LGUI]), Mods { win: true, ..Default::default() });
    }

    #[test]
    fn mode_cycle() {
        assert_eq!(next_mode(Mode::Fast, true), Mode::Hybrid);
        assert_eq!(next_mode(Mode::Hybrid, true), Mode::Sharp);
        assert_eq!(next_mode(Mode::Sharp, true), Mode::Fast);
        assert_eq!(next_mode(Mode::Fast, false), Mode::Fast);
        assert_eq!(next_mode(Mode::Sharp, false), Mode::Fast);
    }

    #[test]
    fn action_codes_roundtrip() {
        for t in TABLE {
            assert_eq!(Action::from_u8(t.1 as u8), Some(t.1));
        }
        assert_eq!(Action::from_u8(0), None);
        assert_eq!(Action::from_name("Mode"), Some(Action::CycleMode));
        assert_eq!(Action::from_name("x"), Some(Action::CancelFiles));
        assert_eq!(Action::from_name("pullfiles"), Some(Action::PullFiles));
        assert_eq!(Action::from_name("nope"), None);
        assert!(help().lines().count() == TABLE.len());
        assert_eq!(Action::from_name("right"), Some(Action::NextDisplay));
        // every hotkey key is bound once
        let mut keys: Vec<u16> = TABLE.iter().map(|t| t.0).collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), TABLE.len(), "duplicate hotkey");
    }
}
