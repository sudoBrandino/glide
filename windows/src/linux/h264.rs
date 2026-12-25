//! H.264, which every session needs. Not every system's FFmpeg has it, for its patents: Fedora's own
//! makes and shows it with OpenH264, a package of its own with an empty stand-in. So it is tried.

use super::decode;
use crate::host::linux::encode;

/// Why this computer's screen can't be sent to others, and what to do about it. None = it can.
pub fn cant_send() -> Option<String> {
    let e = encode::works().err()?;
    crate::viewer_log!("no H.264 encoder: {e}");
    Some(format!("Glide can’t send this computer’s screen: its FFmpeg can’t make H.264 video. {}", here()))
}

/// The same for showing another computer's. Only without a graphics card that decodes.
pub fn cant_show() -> Option<String> {
    let e = decode::works().err()?;
    crate::viewer_log!("no H.264 decoder: {e}");
    Some(format!("Glide can’t show other computers: this computer’s FFmpeg can’t play H.264 video. {}", here()))
}

fn here() -> &'static str {
    advice(&std::fs::read_to_string("/etc/os-release").unwrap_or_default())
}

/// `system`: what /etc/os-release says. A program goes on with the library it started with.
fn advice(system: &str) -> &'static str {
    let value = |k: &str| system.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix('=')).unwrap_or_default().trim_matches('"');
    if value("ID") == "fedora" || value("ID_LIKE").split(' ').any(|s| s == "fedora") {
        "Run this in a terminal, then sign out and in again: sudo dnf install openh264"
    } else {
        "Install your system’s FFmpeg with H.264, then sign out and in again."
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_advice_fits_the_system() {
        assert!(advice("NAME=\"Fedora Linux\"\nID=fedora\nVERSION_ID=45\n").contains("dnf install"));
        assert!(advice("ID=\"nobara\"\nID_LIKE=\"rhel centos fedora\"\n").contains("dnf install"));
        for other in ["ID=ubuntu\nID_LIKE=debian\n", "ID=arch\nVARIANT_ID=fedora\n", ""] {
            assert!(!advice(other).contains("dnf"), "{other}");
        }
    }
}
