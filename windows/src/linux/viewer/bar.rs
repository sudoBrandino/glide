//! The bar at the window's upper edge: when it shows (`crate::connbar`), and what is under the pointer.
//! The picture's thread draws it.

use crate::connbar::{ConnBar, Rect};
use crate::ui::session::{Bar, Part};
use std::time::Instant;

pub struct TopBar {
    bar: ConnBar,
    pub look: Bar,
    /// The menu is open below it.
    menu: bool,
    /// What is shown now.
    shown: Option<Bar>,
}

impl TopBar {
    pub fn new(pinned: bool) -> TopBar {
        TopBar { bar: ConnBar::new(pinned), look: Bar { label: "Glide — not connected".into(), frameless: true, ..Bar::default() }, menu: false, shown: None }
    }

    /// The pointer is there, in a window `width` wide where the bar is (or would be) at `tab`; all in
    /// logical units. Whether it is on the bar.
    pub fn point(&mut self, at: Option<(f64, f64)>, width: i32, tab: Rect, now: Instant) -> bool {
        let at = at.map(|(x, y)| (x as i32, y as i32));
        self.bar.pointer(at, width, tab, 1.0, now);
        let on = at.filter(|&p| self.bar.hit(p, tab));
        self.look.hover = on.map(|(x, _)| self.look.part_at(tab.w, x - tab.x, 1.0));
        on.is_some()
    }

    /// The left button went down where the pointer is.
    pub fn press(&mut self) -> Option<Part> {
        self.look.down = self.look.hover;
        self.look.down
    }

    /// It came up again: the button it went down on, if it is still there.
    pub fn lift(&mut self) -> Option<Part> {
        self.look.down.take().filter(|&p| self.look.hover == Some(p))
    }

    /// The menu opens below it, or closes.
    pub fn hold(&mut self, menu: bool, now: Instant) {
        (self.menu, self.look.down) = (menu, None);
        if menu {
            self.bar.reveal(now);
            self.bar.hold();
        } else {
            self.bar.release(now);
        }
    }

    /// This computer's microphone is on for the other one, and whether a program listens.
    pub fn microphone(&mut self, sign: Option<bool>) {
        (self.bar.kept, self.look.microphone) = (sign.is_some(), sign);
    }

    pub fn pinned(&self) -> bool {
        self.bar.pinned
    }

    pub fn pin(&mut self, on: bool, now: Instant) {
        self.bar.pinned = on;
        if !on {
            // It goes as always instead of vanishing under the pointer.
            self.bar.reveal(now);
        }
    }

    /// What to show from now on, if that changed. Some(None) = nothing.
    pub fn change(&mut self, now: Instant) -> Option<Option<Bar>> {
        self.bar.tick(now);
        let hover = if self.menu { Some(Part::Menu) } else { self.look.hover };
        let want = self.bar.visible().then(|| Bar { pinned: self.bar.pinned, small: self.bar.small(), hover, ..self.look.clone() });
        if self.shown == want {
            return None;
        }
        self.shown = want.clone();
        Some(want)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const TAB: Rect = Rect { x: 500, y: 0, w: 280, h: 38 };

    #[test]
    fn it_comes_and_goes() {
        let mut b = TopBar::new(false);
        let t = Instant::now();
        assert_eq!(b.change(t), None);
        assert!(!b.point(Some((640.0, 20.0)), 1280, TAB, t), "not there yet");
        assert!(b.point(Some((640.0, 0.5)), 1280, TAB, t));
        assert_eq!(b.change(t).unwrap().unwrap().hover, Some(Part::Menu));
        assert_eq!(b.change(t), None, "told once");
        // Its buttons: pressed and let go of on the same one.
        assert!(b.point(Some((770.0, 20.0)), 1280, TAB, t));
        assert_eq!((b.press(), b.lift()), (Some(Part::Close), Some(Part::Close)));
        b.press();
        b.point(Some((720.0, 20.0)), 1280, TAB, t);
        assert_eq!((b.look.hover, b.lift()), (Some(Part::Fullscreen), None), "moved to another one");
        assert!(!b.point(Some((640.0, 300.0)), 1280, TAB, t));
        assert!(b.change(t + Duration::from_secs(1)).unwrap().is_some());
        assert_eq!(b.change(t + Duration::from_secs(2)), Some(None));
    }

    #[test]
    fn it_stays_with_its_menu_or_pinned() {
        let mut b = TopBar::new(false);
        let t = Instant::now();
        b.hold(true, t);
        let later = t + Duration::from_secs(60);
        b.point(None, 1280, TAB, later);
        assert_eq!(b.change(later).unwrap().unwrap().hover, Some(Part::Menu));
        b.hold(false, later);
        assert!(b.change(later).unwrap().is_some());
        assert_eq!(b.change(later + Duration::from_secs(2)), Some(None));
        b.pin(true, later);
        b.point(None, 1280, TAB, later);
        assert!(b.change(later + Duration::from_secs(99)).unwrap().unwrap().pinned);
    }
}
