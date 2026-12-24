//! PlayStation controllers as they are on the wire (HID): Windows has no driver that makes game
//! controllers of them. The layouts are those of Linux' hid-playstation driver.

use super::{button, PadState};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Model {
    DualShock4,
    /// Also the DualSense Edge.
    DualSense,
}

/// What a controller is, by the path that Windows gives its device; and whether it is connected over Bluetooth.
pub fn model(path: &str) -> Option<(Model, bool)> {
    let path = path.to_ascii_lowercase();
    // The Bluetooth service for input devices is part of the path.
    let bluetooth = path.contains("{00001124-");
    let (vendor, product) = if bluetooth { ("vid&0002054c", "pid&") } else { ("vid_054c", "pid_") };
    let id = path.contains(vendor).then(|| path.split(product).nth(1)?.get(..4)).flatten()?;
    match id {
        "05c4" | "09cc" | "0ba0" => Some((Model::DualShock4, bluetooth)),
        "0ce6" | "0df2" => Some((Model::DualSense, bluetooth)),
        _ => None,
    }
}

/// 0..=255 with its middle between 127 and 128.
fn stick(v: u8) -> i16 {
    match v {
        127 | 128 => 0,
        v => (i32::from(v) * 257 - 32768) as i16,
    }
}

/// The state in a report as it came from the controller. None: it is about something else.
pub fn state(model: Model, bluetooth: bool, report: &[u8]) -> Option<PadState> {
    // Over Bluetooth both start with a short report, until some program asks for more.
    let (base, short) = match (model, bluetooth, report.first()?) {
        (Model::DualShock4, _, 0x01) => (1, true),
        (Model::DualShock4, true, 0x11) => (3, true),
        (Model::DualSense, false, 0x01) => (1, false),
        (Model::DualSense, true, 0x01) => (1, true),
        (Model::DualSense, true, 0x31) => (2, false),
        _ => return None,
    };
    let r = report.get(base..base + if short { 9 } else { 10 })?;
    let (buttons, triggers) = if short { ([r[4], r[5], r[6]], [r[7], r[8]]) } else { ([r[7], r[8], r[9]], [r[4], r[5]]) };
    const HAT: [u32; 8] = {
        use button::*;
        [UP, UP | RIGHT, RIGHT, RIGHT | DOWN, DOWN, DOWN | LEFT, LEFT, LEFT | UP]
    };
    let mut all = HAT.get(usize::from(buttons[0] & 15)).copied().unwrap_or(0);
    let mut add = |byte: u8, of: &[(u8, u32)]| all |= of.iter().filter(|(bit, _)| byte & bit != 0).fold(0, |a, (_, b)| a | b);
    add(buttons[0], &[(0x10, button::WEST), (0x20, button::SOUTH), (0x40, button::EAST), (0x80, button::NORTH)]);
    // 4 and 8 are the triggers, which have their own values.
    add(buttons[1], &[(0x01, button::LEFT_SHOULDER), (0x02, button::RIGHT_SHOULDER), (0x10, button::BACK), (0x20, button::START), (0x40, button::LEFT_STICK), (0x80, button::RIGHT_STICK)]);
    add(buttons[2], &[(0x01, button::GUIDE), (0x02, button::TOUCHPAD)]);
    if model == Model::DualSense && !short {
        // Microphone; the Edge's paddles, left and right, and its two small buttons below.
        add(buttons[2], &[(0x04, button::SHARE), (0x80, button::PADDLE_1), (0x40, button::PADDLE_1 << 1), (0x20, button::PADDLE_1 << 2), (0x10, button::PADDLE_1 << 3)]);
    }
    let trigger = |v: u8| u16::from(v) * 257;
    Some(PadState { buttons: all, left_trigger: trigger(triggers[0]), right_trigger: trigger(triggers[1]), left_x: stick(r[0]), left_y: stick(r[1]), right_x: stick(r[2]), right_y: stick(r[3]) })
}

/// The report that sets the motors, over USB. Over Bluetooth one would switch the controller to its long
/// reports, which other programs on this computer may not expect.
pub fn motors(model: Model, strong: u16, weak: u16) -> Vec<u8> {
    let (strong, weak) = ((strong >> 8) as u8, (weak >> 8) as u8);
    match model {
        // Only the motors are valid in it.
        Model::DualShock4 => vec![0x05, 0x01, 0, 0, weak, strong],
        // "Compatible vibration", and that the motors are meant and not the sound.
        Model::DualSense => vec![0x02, 0x03, 0, weak, strong],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_by_their_path() {
        assert_eq!(model(r"\\?\HID#VID_054C&PID_0CE6&MI_03#8&1b&0&0000#{4d1e55b2}"), Some((Model::DualSense, false)));
        assert_eq!(model(r"\\?\hid#{00001124-0000-1000-8000-00805f9b34fb}_vid&0002054c_pid&09cc#9&1&0#{4d1e55b2}"), Some((Model::DualShock4, true)));
        for other in [r"\\?\hid#vid_054c&pid_0268#7", r"\\?\hid#vid_045e&pid_0ce6#7", "", "vid_054c&pid_"] {
            assert_eq!(model(other), None, "{other}");
        }
    }

    #[test]
    fn reports() {
        let want = PadState { buttons: button::SOUTH | button::RIGHT | button::DOWN | button::START | button::GUIDE, left_trigger: 65535, right_trigger: 0, left_x: -32768, left_y: 32767, right_x: 0, right_y: 0 };
        let short = [0, 255, 128, 127, 0x23, 0x24, 0x01, 255, 0];
        let long = [0, 255, 128, 127, 255, 0, 77, 0x23, 0x24, 0x01];
        let with = |head: &[u8], body: &[u8]| [head, body, &[0; 40]].concat();
        for (m, bt, r) in [
            (Model::DualShock4, false, with(&[1], &short)),
            (Model::DualShock4, true, with(&[0x11, 0xc0, 0], &short)),
            (Model::DualSense, true, with(&[1], &short)),
            (Model::DualSense, false, with(&[1], &long)),
            (Model::DualSense, true, with(&[0x31, 1], &long)),
        ] {
            assert_eq!(state(m, bt, &r), Some(want), "{m:?} {bt}");
        }
        // Nothing pressed: 8 is "no direction".
        assert_eq!(state(Model::DualSense, false, &with(&[1], &[128, 128, 128, 128, 0, 0, 0, 8, 0, 0])), Some(PadState::default()));
        let edge = state(Model::DualSense, false, &with(&[1], &[128, 128, 128, 128, 0, 0, 0, 8, 0, 0x84])).unwrap();
        assert_eq!(edge.buttons, button::SHARE | button::PADDLE_1);
        for r in [&[][..], &[1, 0, 0], &[9; 64]] {
            assert_eq!(state(Model::DualSense, false, r), None);
        }
        assert_eq!(motors(Model::DualSense, 0xffff, 0x8000), [2, 3, 0, 0x80, 0xff]);
        assert_eq!(motors(Model::DualShock4, 0xffff, 0x8000), [5, 1, 0, 0, 0x80, 0xff]);
    }
}
