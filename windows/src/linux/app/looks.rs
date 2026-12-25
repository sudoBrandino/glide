//! Whether the desktop is dark, how large its text is and whether things may move: from the settings
//! GNOME introduced and Omarchy, Hyprland setups and most others keep too.

use crate::ui::theme::{Palette, DARK, LIGHT};
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};

const PLACE: &str = "org.gnome.desktop.interface";

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Looks {
    pub dark: bool,
    pub text: f32,
    pub motion: bool,
}

/// A desktop that says nothing: Glide's own look.
impl Default for Looks {
    fn default() -> Looks {
        Looks { dark: true, text: 1.0, motion: true }
    }
}

impl Looks {
    pub fn palette(&self) -> Palette {
        if self.dark { DARK } else { LIGHT }
    }

    /// One setting, as gsettings writes it. False: it isn't one of these, or is as before.
    fn set(&mut self, name: &str, value: &str) -> bool {
        let before = *self;
        match name {
            // 'default' is the light one everywhere but in GNOME's name for it.
            "color-scheme" => self.dark = value.contains("dark"),
            "text-scaling-factor" => self.text = value.parse().map_or(1.0, |t: f32| t.clamp(0.8, 2.0)),
            "enable-animations" => self.motion = value != "false",
            _ => {}
        }
        *self != before
    }

    /// The desktop's settings now.
    pub fn now() -> Looks {
        let mut l = Looks::default();
        if let Ok(out) = settings(&["list-recursively", PLACE]).stdout(Stdio::piped()).output() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let mut words = line.splitn(3, ' ').skip(1);
                if let (Some(name), Some(value)) = (words.next(), words.next()) {
                    l.set(name, value);
                }
            }
        }
        l
    }
}

fn settings(args: &[&str]) -> Command {
    let mut c = Command::new("gsettings");
    c.args(args).stdin(Stdio::null()).stderr(Stdio::null());
    c
}

/// Tells `changed` about every change until it is dropped.
pub struct Watch(Option<Child>);

impl Watch {
    pub fn start(mut looks: Looks, changed: impl Fn(Looks) + Send + 'static) -> Watch {
        let mut child = settings(&["monitor", PLACE]).stdout(Stdio::piped()).spawn().ok();
        if let Some(out) = child.as_mut().and_then(|c| c.stdout.take()) {
            std::thread::spawn(move || {
                for line in BufReader::new(out).lines().map_while(Result::ok) {
                    if line.split_once(": ").is_some_and(|(name, value)| looks.set(name, value)) {
                        changed(looks);
                    }
                }
            });
        }
        Watch(child)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        if let Some(c) = &mut self.0 {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_desktop_says() {
        let mut l = Looks::default();
        assert!(!l.set("color-scheme", "'prefer-dark'"), "as before");
        assert!(l.set("color-scheme", "'prefer-light'") && !l.dark);
        assert!(l.set("text-scaling-factor", "1.25") && l.text == 1.25);
        assert!(l.set("text-scaling-factor", "9.0") && l.text == 2.0);
        assert!(l.set("enable-animations", "false") && !l.motion);
        assert!(!l.set("cursor-size", "24"));
    }
}
