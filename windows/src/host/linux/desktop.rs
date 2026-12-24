//! Which of the desktops' ways Glide uses here, chosen by what the desktop offers, not by its name:
//! the capture protocol (Hyprland), KDE's own interfaces, GNOME's, or the portal, which asks somebody
//! at the computer (docs/design/LINUX_DESKTOPS.md).

use super::bus::Bus;
use super::{gnome, kde, portal};
use crate::host::log;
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
    choose(own, bus.is_ok_and(|b| portal::usable(&b)))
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
    fn the_portal_is_the_second_choice() {
        let no = || Some(Err("KDE says no".to_string()));
        assert_eq!(choose(Some(Ok(Way::Kde)), true), Ok((Way::Kde, None)));
        assert_eq!(choose(no(), true), Ok((Way::Portal, Some("KDE says no".into()))));
        assert_eq!(choose(no(), false), Err("KDE says no".into()));
        assert_eq!(choose(None, true), Ok((Way::Portal, None)));
        assert!(choose(None, false).unwrap_err().contains("Hyprland"));
    }
}
