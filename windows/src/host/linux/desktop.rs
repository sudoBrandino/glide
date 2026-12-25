//! Which of the desktops' ways Glide uses here, chosen by what the desktop offers, not by its name:
//! the capture protocol (Hyprland), KDE's own interfaces, GNOME's, or the portal, which asks somebody
//! at the computer (docs/design/LINUX_DESKTOPS.md).

use super::bus::Bus;
use super::{gnome, kde, portal};
use crate::host::log;
use crate::linux::replaced;
use std::sync::Mutex;
use wayland_client::globals::GlobalList;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    /// `ext-image-copy-capture`, a virtual keyboard and a virtual pointer.
    Protocols,
    Kde,
    Gnome,
    Portal,
}

/// The way that works here. Err = none, with what to tell the user.
pub fn way() -> Result<Way, String> {
    let r = find();
    // Once per change, not once per connection.
    static LAST: Mutex<Option<String>> = Mutex::new(None);
    let text = match &r {
        Ok((Way::Protocols, _)) => None,
        Ok((w, None)) => Some(format!("desktop: {}", name(*w))),
        Ok((w, Some(why))) => Some(format!("desktop: {why}. Using {}", name(*w))),
        Err(e) => Some(format!("desktop: {e}")),
    };
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(t) = text.as_ref().filter(|_| *last != text) {
        log(t);
    }
    *last = text;
    r.map(|(w, _)| w)
}

/// What the person at this computer should know about its desktop before relying on Glide, in whole
/// sentences. Nothing when no desktop is in sight (over SSH).
pub fn notes() -> Option<String> {
    if ["WAYLAND_DISPLAY", "DISPLAY"].iter().all(|v| std::env::var_os(v).is_none()) {
        return None;
    }
    note(find(), super::lock::gnome_locks_by_itself)
}

fn note(way: Result<(Way, Option<String>), String>, gnome_locks: impl FnOnce() -> bool) -> Option<String> {
    match way {
        Err(e) => Some(format!("Paired computers can't see this one: {e}.")),
        Ok((Way::Portal, why)) => {
            let asks = "The desktop asks here, at this computer, before another one may see and control it. Somebody has to be here the first time, and sometimes later.";
            Some(why.map_or(asks.into(), |w| format!("{asks} The reason: {w}.")))
        }
        Ok((Way::Gnome, _)) if gnome_locks() => Some(
            "GNOME ends the connection when this computer locks, and allows no new one until somebody unlocks it here. To reach it while nobody is there, turn off the automatic lock in GNOME's Settings, under Privacy & Security. Then anybody near this computer can use it."
                .into(),
        ),
        Ok(_) => None,
    }
}

fn name(w: Way) -> &'static str {
    match w {
        Way::Protocols => "the desktop's Wayland protocols",
        Way::Kde => "KDE's own screen sharing",
        Way::Gnome => "GNOME's own screen sharing",
        Way::Portal => "the desktop's portal, which asks at this computer the first time",
    }
}

/// The way, and why it isn't the desktop's own.
fn find() -> Result<(Way, Option<String>), String> {
    let (_conn, globals, ..) = super::wl::Desktop::open().map_err(|e| x11().unwrap_or(e))?;
    if protocols(&globals) {
        return Ok((Way::Protocols, None));
    }
    let bus = Bus::session();
    let own = match kde::usable(&globals) {
        Some(r) => Some(r.map(|()| Way::Kde)),
        None => bus.as_ref().ok().and_then(gnome::usable).map(|r| r.map(|()| Way::Gnome)),
    };
    // As if the desktop had no way of its own.
    let own = own.filter(|_| crate::util::test_hook("GLIDE_TEST_PORTAL").is_none());
    // Nobody is asked for the few seconds until the host starts again.
    choose(own, !replaced::is_shut_out() && bus.is_ok_and(|b| portal::usable(&b)))
}

fn choose(own: Option<Result<Way, String>>, portal: bool) -> Result<(Way, Option<String>), String> {
    match own {
        Some(Ok(w)) => Ok((w, None)),
        Some(Err(why)) if portal => Ok((Way::Portal, Some(why))),
        Some(Err(why)) => Err(why),
        None if portal => Ok((Way::Portal, None)),
        None => Err("this desktop doesn't let programs show and control the screen. Glide works with GNOME, KDE Plasma 6 and Hyprland".into()),
    }
}

fn protocols(globals: &GlobalList) -> bool {
    const ALL: [&str; 4] = ["ext_image_copy_capture_manager_v1", "ext_output_image_capture_source_manager_v1", "zwp_virtual_keyboard_manager_v1", "zwlr_virtual_pointer_manager_v1"];
    globals.contents().with_list(|l| ALL.iter().all(|n| l.iter().any(|g| g.interface == *n)))
}

/// There is a desktop, but an X11 one.
fn x11() -> Option<String> {
    let is = std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_some();
    is.then(|| "Glide can't show an X11 desktop. Choose the Wayland session when you log in".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_a_desktop_does_not_do() {
        assert_eq!(note(Ok((Way::Kde, None)), || true), None);
        assert_eq!(note(Ok((Way::Protocols, None)), || true), None);
        assert_eq!(note(Ok((Way::Gnome, None)), || false), None);
        assert!(note(Ok((Way::Portal, Some("KDE says no".into()))), || true).unwrap().ends_with("KDE says no."));
        assert!(note(Ok((Way::Gnome, None)), || true).unwrap().contains("automatic lock"));
        assert!(note(Err("GNOME 3 is too old".into()), || false).unwrap().ends_with("GNOME 3 is too old."));
    }

    #[test]
    fn the_portal_is_the_second_choice() {
        let no = || Some(Err("KDE says no".to_string()));
        assert_eq!(choose(Some(Ok(Way::Kde)), true), Ok((Way::Kde, None)));
        assert_eq!(choose(no(), true), Ok((Way::Portal, Some("KDE says no".into()))));
        assert_eq!(choose(no(), false), Err("KDE says no".into()));
        assert_eq!(choose(None, true), Ok((Way::Portal, None)));
        assert!(choose(None, false).unwrap_err().contains("Hyprland"));
    }
}
