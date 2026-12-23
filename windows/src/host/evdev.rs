//! USB HID Keyboard page usage → Linux key code (`linux/input-event-codes.h`), and the wire's mouse
//! buttons → Linux button codes. Wayland's key events use these codes; X keycodes are 8 higher.

/// Linux key code for a HID usage. None = not injected (unknown, or Power, which a viewer must
/// not press).
pub fn hid_to_evdev(usage: u16) -> Option<u32> {
    // A–Z (0x04..=0x1D) and 1–0 (0x1E..=0x27).
    const LETTERS: [u8; 26] = [30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45, 21, 44];
    Some(match usage {
        0x04..=0x1D => LETTERS[usage as usize - 0x04] as u32,
        0x1E..=0x27 => usage as u32 - 0x1E + 2,
        0x28 => 28,                             // Enter
        0x29 => 1,                              // Escape
        0x2A => 14,                             // Backspace
        0x2B => 15,                             // Tab
        0x2C => 57,                             // Space
        0x2D => 12,                             // - _
        0x2E => 13,                             // = +
        0x2F => 26,                             // [ {
        0x30 => 27,                             // ] }
        0x31 | 0x32 => 43,                      // \ | and the ISO # ~ key
        0x33 => 39,                             // ; :
        0x34 => 40,                             // ' "
        0x35 => 41,                             // ` ~
        0x36 => 51,                             // , <
        0x37 => 52,                             // . >
        0x38 => 53,                             // / ?
        0x39 => 58,                             // Caps Lock
        0x3A..=0x43 => usage as u32 - 0x3A + 59, // F1–F10
        0x44 => 87,                             // F11
        0x45 => 88,                             // F12
        0x46 => 99,                             // Print Screen
        0x47 => 70,                             // Scroll Lock
        0x48 => 119,                            // Pause
        0x49 => 110,                            // Insert
        0x4A => 102,                            // Home
        0x4B => 104,                            // Page Up
        0x4C => 111,                            // Delete
        0x4D => 107,                            // End
        0x4E => 109,                            // Page Down
        0x4F => 106,                            // Right
        0x50 => 105,                            // Left
        0x51 => 108,                            // Down
        0x52 => 103,                            // Up
        0x53 => 69,                             // Num Lock
        0x54 => 98,                             // Keypad /
        0x55 => 55,                             // Keypad *
        0x56 => 74,                             // Keypad -
        0x57 => 78,                             // Keypad +
        0x58 => 96,                             // Keypad Enter
        0x59 => 79,                             // Keypad 1
        0x5A => 80,
        0x5B => 81,
        0x5C => 75, // Keypad 4
        0x5D => 76,
        0x5E => 77,
        0x5F => 71, // Keypad 7
        0x60 => 72,
        0x61 => 73,
        0x62 => 82,                               // Keypad 0
        0x63 => 83,                               // Keypad .
        0x64 => 86,                               // ISO key left of Z
        0x65 => 127,                              // Menu
        0x67 => 117,                              // Keypad =
        0x68..=0x73 => usage as u32 - 0x68 + 183, // F13–F24
        0x7F => 113,                              // Mute
        0x80 => 115,                              // Volume Up
        0x81 => 114,                              // Volume Down
        0x85 => 121,                              // Keypad , (Brazil)
        0x87 => 89,                               // Ro
        0x88 => 93,                               // Katakana/Hiragana
        0x89 => 124,                              // Yen
        0x8A => 92,                               // Henkan
        0x8B => 94,                               // Muhenkan
        0x8C => 95,                               // Keypad , (Japan)
        0x90 => 122,                              // Hangul
        0x91 => 123,                              // Hanja
        0xE0 => 29,                               // Left Ctrl
        0xE1 => 42,                               // Left Shift
        0xE2 => 56,                               // Left Alt
        0xE3 => 125,                              // Left Super
        0xE4 => 97,                               // Right Ctrl
        0xE5 => 54,                               // Right Shift
        0xE6 => 100,                              // Right Alt (AltGr)
        0xE7 => 126,                              // Right Super
        _ => return None,
    })
}

/// BTN_LEFT … BTN_EXTRA for a wire button (0 L, 1 R, 2 M, 3 back, 4 forward).
pub fn button_to_evdev(b: u8) -> Option<u32> {
    (b <= super::input::MAX_BUTTON).then(|| 0x110 + b as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::input::hid_to_key;

    /// Every key the Windows host injects has a Linux code, no two keys share one (except the ISO #
    /// key, which is the backslash key), and Power is never injected.
    #[test]
    fn covers_what_windows_covers() {
        let mut seen = std::collections::HashMap::new();
        for u in 0..=0xFFu16 {
            assert!(hid_to_key(u).is_none() || hid_to_evdev(u).is_some(), "usage {u:#x} has no Linux key");
            if let Some(k) = hid_to_evdev(u).filter(|_| u != 0x32) {
                assert_eq!(seen.insert(k, u), None, "key {k} twice");
            }
        }
        assert_eq!(hid_to_evdev(0x66), None);
    }

    /// Set-1 scancodes without a prefix are the Linux codes up to F10 and for most others: a check
    /// of the table against an independent one.
    #[test]
    fn agrees_with_set_1() {
        for u in (0x04..=0x45).filter(|&u| u != 0x32) {
            if let Some(crate::host::input::KeyCode::Scan(sc)) = hid_to_key(u) {
                assert_eq!(hid_to_evdev(u), Some(sc as u32), "usage {u:#x}");
            }
        }
        assert_eq!(hid_to_evdev(0x04), Some(30)); // A
        assert_eq!(hid_to_evdev(0x52), Some(103)); // Up
    }

    #[test]
    fn buttons() {
        assert_eq!((0..=5).map(button_to_evdev).collect::<Vec<_>>(), [Some(0x110), Some(0x111), Some(0x112), Some(0x113), Some(0x114), None]);
    }
}
