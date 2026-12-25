//! What is typed in Glide's own window, as `ui` wants it: this computer's layout with its dead keys and
//! Compose, the keys that do something, and repeating held ones. (In a session's window the other
//! computer does all that.)

use egui::{Event, Key, Modifiers};
use std::ffi::OsString;
use std::time::{Duration, Instant};
use xkbcommon::xkb::{self, compose};

/// What a key press means.
#[derive(Debug, PartialEq)]
pub enum Typed {
    Event(Event),
    /// The clipboard's text is wanted.
    Paste,
}

pub struct Typing {
    ctx: xkb::Context,
    state: Option<xkb::State>,
    compose: Option<compose::State>,
    /// Keys per second, and the wait before the first one.
    pub rate: u32,
    pub delay: Duration,
    held: Option<(u32, Instant)>,
}

/// The language whose dead keys and Compose sequences count, as every program finds it.
fn locale() -> OsString {
    let set = |n| std::env::var_os(n).filter(|v| !v.is_empty());
    set("LC_ALL").or_else(|| set("LC_CTYPE")).or_else(|| set("LANG")).unwrap_or_else(|| "C.UTF-8".into())
}

/// The keys that do something, by their symbol.
fn key(sym: u32) -> Option<Key> {
    Some(match sym {
        0x20 => Key::Space,
        0xFE20 | 0xFF09 => Key::Tab,
        0xFF08 => Key::Backspace,
        0xFF0D | 0xFF8D => Key::Enter,
        0xFF1B => Key::Escape,
        0xFF50 | 0xFF95 => Key::Home,
        0xFF51 | 0xFF96 => Key::ArrowLeft,
        0xFF52 | 0xFF97 => Key::ArrowUp,
        0xFF53 | 0xFF98 => Key::ArrowRight,
        0xFF54 | 0xFF99 => Key::ArrowDown,
        0xFF55 | 0xFF9A => Key::PageUp,
        0xFF56 | 0xFF9B => Key::PageDown,
        0xFF57 | 0xFF9C => Key::End,
        0xFF63 | 0xFF9E => Key::Insert,
        0xFF67 => Key::Menu,
        0xFF9F | 0xFFFF => Key::Delete,
        0xFFBE..=0xFFC9 => Key::from_name(&format!("F{}", sym - 0xFFBD))?,
        _ => Key::from_name(char::from(letter(sym)?).encode_utf8(&mut [0; 4]))?,
    })
}

/// A to Z or 0 to 9.
fn letter(sym: u32) -> Option<u8> {
    u8::try_from(sym).ok().filter(u8::is_ascii_alphanumeric).map(|c| c.to_ascii_uppercase())
}

impl Typing {
    pub fn new() -> Typing {
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let table = [locale(), "en_US.UTF-8".into()].iter().find_map(|l| compose::Table::new_from_locale(&ctx, l, compose::COMPILE_NO_FLAGS).ok());
        Typing { compose: table.map(|t| compose::State::new(&t, compose::STATE_NO_FLAGS)), ctx, state: None, rate: 25, delay: Duration::from_millis(600), held: None }
    }

    /// The desktop's layouts, from a file of `size` bytes.
    pub fn keymap(&mut self, fd: std::os::fd::OwnedFd, size: usize) {
        // SAFETY: the desktop's file of that size, which is only read.
        let map = unsafe { xkb::Keymap::new_from_fd(&self.ctx, fd, size, xkb::KEYMAP_FORMAT_TEXT_V1, xkb::KEYMAP_COMPILE_NO_FLAGS) };
        self.state = map.ok().flatten().map(|m| xkb::State::new(&m));
    }

    pub fn locks(&mut self, (down, latched, locked): (u32, u32, u32), layout: u32) {
        if let Some(s) = &mut self.state {
            s.update_mask(down, latched, locked, 0, 0, layout);
        }
    }

    pub fn modifiers(&self) -> Modifiers {
        let on = |n: &str| self.state.as_ref().is_some_and(|s| s.mod_name_is_active(n, xkb::STATE_MODS_EFFECTIVE));
        let ctrl = on(xkb::MOD_NAME_CTRL);
        Modifiers { alt: on(xkb::MOD_NAME_ALT), ctrl, shift: on(xkb::MOD_NAME_SHIFT), mac_cmd: false, command: ctrl }
    }

    /// The window lost the keyboard: nothing is held and nothing half typed any more.
    pub fn reset(&mut self) {
        self.held = None;
        if let Some(c) = &mut self.compose {
            c.reset();
        }
    }

    /// The symbol of the key `code` (Linux'). With Ctrl or Alt it stands for a letter on layouts without
    /// Latin ones too, as on other desktops: the first layout that has one says which.
    fn symbol(&self, code: u32, shortcut: bool) -> u32 {
        let Some(s) = &self.state else { return 0 };
        let code = xkb::Keycode::new(code.saturating_add(8));
        let sym = s.key_get_one_sym(code).raw();
        if !shortcut || sym < 0x80 || key(sym).is_some() {
            return sym;
        }
        let map = s.get_keymap();
        let latin = (0..map.num_layouts_for_key(code)).find_map(|l| map.key_get_syms_by_level(code, l, 0).first().map(|s| s.raw()).filter(|&s| letter(s).is_some()));
        latin.unwrap_or(sym)
    }

    pub fn release(&mut self, code: u32) -> Vec<Typed> {
        self.held.take_if(|h| h.0 == code);
        let modifiers = self.modifiers();
        let key = key(self.symbol(code, modifiers.ctrl || modifiers.alt));
        key.map(|key| Typed::Event(Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers })).into_iter().collect()
    }

    pub fn press(&mut self, code: u32, now: Instant) -> Vec<Typed> {
        let repeats = self.state.as_ref().is_some_and(|s| s.get_keymap().key_repeats(xkb::Keycode::new(code.saturating_add(8))));
        if repeats {
            self.held = (self.rate > 0).then_some((code, now + self.delay));
        }
        self.down(code, false)
    }

    /// How long until the held key counts again.
    pub fn due_in(&self, now: Instant) -> Option<Duration> {
        self.held.map(|h| h.1.saturating_duration_since(now))
    }

    pub fn repeat(&mut self, now: Instant) -> Vec<Typed> {
        let Some((code, _)) = self.held.filter(|h| h.1 <= now) else { return Vec::new() };
        // From now on, not from when it was due: a window that was busy doesn't catch up.
        self.held = Some((code, now + Duration::from_secs(1) / self.rate.max(1)));
        self.down(code, true)
    }

    fn down(&mut self, code: u32, repeat: bool) -> Vec<Typed> {
        let m = self.modifiers();
        let shortcut = m.ctrl || m.alt;
        let sym = self.symbol(code, shortcut);
        let key = key(sym);
        let edit = match key {
            Some(Key::C | Key::Insert) if m.ctrl && !m.shift => Some(Typed::Event(Event::Copy)),
            Some(Key::X) if m.ctrl => Some(Typed::Event(Event::Cut)),
            Some(Key::Delete) if m.shift => Some(Typed::Event(Event::Cut)),
            Some(Key::V) if m.ctrl => Some(Typed::Paste),
            Some(Key::Insert) if m.shift => Some(Typed::Paste),
            _ => None,
        };
        if let Some(e) = edit {
            return vec![e];
        }
        let text = if shortcut || self.logo() { None } else { self.text(code, sym) };
        // While something is being composed, its keys are part of it.
        if text == Some(None) {
            return Vec::new();
        }
        let press = key.map(|key| Typed::Event(Event::Key { key, physical_key: None, pressed: true, repeat, modifiers: m }));
        press.into_iter().chain(text.flatten().map(|t| Typed::Event(Event::Text(t)))).collect()
    }

    fn logo(&self) -> bool {
        self.state.as_ref().is_some_and(|s| s.mod_name_is_active(xkb::MOD_NAME_LOGO, xkb::STATE_MODS_EFFECTIVE))
    }

    /// The text it types. `Some(None)`: it was taken by a dead key's or Compose's sequence.
    fn text(&mut self, code: u32, sym: u32) -> Option<Option<String>> {
        let plain = |t: String| (!t.is_empty() && !t.chars().any(char::is_control)).then_some(Some(t));
        if let Some(c) = &mut self.compose {
            if c.feed(xkb::Keysym::new(sym)) == compose::FeedResult::Accepted {
                match c.status() {
                    compose::Status::Composing => return Some(None),
                    compose::Status::Cancelled => {
                        c.reset();
                        return Some(None);
                    }
                    compose::Status::Composed => {
                        let t = c.utf8().unwrap_or_default();
                        c.reset();
                        return Some(plain(t).flatten());
                    }
                    compose::Status::Nothing => {}
                }
            }
        }
        plain(self.state.as_ref()?.key_get_utf8(xkb::Keycode::new(code.saturating_add(8))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT_SHIFT: u32 = 42;
    const LEFT_CTRL: u32 = 29;
    const RIGHT_ALT: u32 = 100;

    /// With a layout and Compose rules of its own, and the keys that are down.
    fn typing(layout: &str) -> Typing {
        let mut t = Typing::new();
        let map = xkb::Keymap::new_from_names(&t.ctx, "", "", layout, "", None, xkb::KEYMAP_COMPILE_NO_FLAGS).unwrap();
        t.state = Some(xkb::State::new(&map));
        let rules = "<dead_acute> <e> : \"é\" eacute\n<dead_acute> <space> : \"'\" apostrophe\n";
        let table = compose::Table::new_from_buffer(&t.ctx, rules, "C.UTF-8", compose::FORMAT_TEXT_V1, compose::COMPILE_NO_FLAGS).unwrap();
        t.compose = Some(compose::State::new(&table, compose::STATE_NO_FLAGS));
        t
    }

    impl Typing {
        fn hold(&mut self, code: u32, down: bool) {
            let d = if down { xkb::KeyDirection::Down } else { xkb::KeyDirection::Up };
            self.state.as_mut().unwrap().update_key(xkb::Keycode::new(code + 8), d);
        }
        fn types(&mut self, code: u32) -> String {
            let all = self.press(code, Instant::now());
            self.release(code);
            all.into_iter().filter_map(|t| if let Typed::Event(Event::Text(t)) = t { Some(t) } else { None }).collect()
        }
    }

    fn pressed(all: &[Typed]) -> Option<Key> {
        all.iter().find_map(|t| if let Typed::Event(Event::Key { key, pressed: true, .. }) = t { Some(*key) } else { None })
    }

    #[test]
    fn letters_come_from_the_layout() {
        assert_eq!(typing("us").types(21), "y");
        let mut de = typing("de");
        assert_eq!((de.types(21), de.types(39)), ("z".into(), "ö".into()));
        de.hold(LEFT_SHIFT, true);
        assert_eq!(de.types(39), "Ö");
        de.hold(LEFT_SHIFT, false);
        // AltGr types characters; it is no Alt.
        de.hold(RIGHT_ALT, true);
        assert_eq!((de.types(16), de.modifiers().alt), ("@".into(), false));
        assert_eq!(typing("us").types(28), "", "Enter is a key, not text");
    }

    #[test]
    fn dead_keys_and_what_cancels_them() {
        let mut de = typing("de");
        assert_eq!(de.press(13, Instant::now()), vec![], "´ alone types nothing");
        let e = de.press(18, Instant::now());
        assert_eq!(e.last(), Some(&Typed::Event(Event::Text("é".into()))));
        assert_eq!((de.types(13), de.types(57)), (String::new(), "'".into()));
        // Not a pair: nothing is typed, and the next letter counts again.
        assert_eq!((de.types(13), de.types(45), de.types(45)), (String::new(), String::new(), "x".into()));
        // Another window took the keyboard in between.
        de.types(13);
        de.reset();
        assert_eq!(de.types(18), "e");
    }

    #[test]
    fn shortcuts() {
        let mut us = typing("us");
        us.hold(LEFT_CTRL, true);
        assert_eq!(us.press(46, Instant::now()), vec![Typed::Event(Event::Copy)]);
        assert_eq!(us.press(47, Instant::now()), vec![Typed::Paste]);
        let f = us.press(33, Instant::now());
        assert_eq!((pressed(&f), f.len()), (Some(Key::F), 1), "a key and no text");
        // On a layout without Latin letters they are where the other layout has them.
        let mut ru = typing("ru,us");
        assert_eq!(ru.types(46), "с");
        ru.hold(LEFT_CTRL, true);
        assert_eq!(ru.press(46, Instant::now()), vec![Typed::Event(Event::Copy)]);
        let mut fr = typing("fr");
        fr.hold(LEFT_CTRL, true);
        assert_eq!(pressed(&fr.press(16, Instant::now())), Some(Key::A), "where A is on this layout");
    }

    #[test]
    fn held_keys_repeat() {
        let mut us = typing("us");
        let t = Instant::now();
        us.press(30, t);
        assert_eq!(us.repeat(t + Duration::from_millis(599)), vec![]);
        let again = us.repeat(t + Duration::from_millis(600));
        assert!(matches!(again[..], [Typed::Event(Event::Key { key: Key::A, repeat: true, .. }), Typed::Event(Event::Text(_))]), "{again:?}");
        assert_eq!(us.due_in(t + Duration::from_millis(600)), Some(Duration::from_millis(40)));
        // Shift doesn't, and doesn't end it. Letting go of the key does.
        us.press(LEFT_SHIFT, t);
        assert!(us.due_in(t).is_some());
        us.release(LEFT_SHIFT);
        assert!(us.due_in(t).is_some());
        us.release(30);
        assert_eq!(us.due_in(t), None);
    }
}
