//! A part of the window that is Glide's own while it is open, above the picture: a question
//! ([`super::ask`]) or the menu ([`super::menu`]). It gets the window's events, and draws itself with
//! `ui` when something about it changed.

use super::keys::Key;
use super::picture::{pixels, SCALE_ONE};
use super::window::Event;
use crate::ui::session::Picture;
use crate::ui::surface::{Input, Surface};
use crate::ui::theme::DARK;
use egui::{pos2, vec2, Modifiers, MouseWheelSource, MouseWheelUnit, PointerButton, Pos2, TouchPhase, Ui};
use std::time::{Duration, Instant};

/// The least time between two pictures of it.
const FRAME: Duration = Duration::from_millis(16);
/// How far a notch of the wheel moves what is in it.
const NOTCH: f32 = 48.0;

/// What a pane shows.
pub trait Content {
    /// In logical units, as far as it is known: once it was drawn.
    fn size(&self) -> (f32, f32);
    fn ui(&mut self, ui: &mut Ui);
}

pub struct Pane {
    surface: Surface,
    events: Vec<egui::Event>,
    /// When to draw it next. None = when something happens.
    pub due: Option<Instant>,
    pointer: Pos2,
}

/// The keys that do something in it, by what they mean in the current layout.
fn key(sym: u32) -> Option<(egui::Key, Modifiers)> {
    use egui::Key as K;
    let plain = match sym {
        0xFE20 => return Some((K::Tab, Modifiers::SHIFT)), // what Shift makes of Tab
        0xFF08 => K::Backspace,
        0xFF09 => K::Tab,
        0xFF0D | 0xFF8D => K::Enter,
        0xFF1B => K::Escape,
        0x20 => K::Space,
        0xFF50 => K::Home,
        0xFF51 => K::ArrowLeft,
        0xFF52 => K::ArrowUp,
        0xFF53 => K::ArrowRight,
        0xFF54 => K::ArrowDown,
        0xFF57 => K::End,
        _ => return None,
    };
    Some((plain, Modifiers::NONE))
}

impl Pane {
    pub fn new(now: Instant) -> Pane {
        Pane { surface: Surface::see_through(DARK), events: Vec::new(), due: Some(now), pointer: Pos2::ZERO }
    }

    /// `corner`: where it is in the window.
    pub fn on_event(&mut self, e: Event, corner: (i32, i32), now: Instant) {
        self.due = Some(now);
        match e {
            Event::Focus(on) => self.events.push(egui::Event::WindowFocused(on)),
            Event::Key(Key { sym, .. }, pressed) => {
                if let Some((key, modifiers)) = key(sym) {
                    self.events.push(egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers });
                } else if let Some(c) = xkbcommon::xkb::Keysym::new(sym).key_char().filter(|c| pressed && !c.is_control()) {
                    self.events.push(egui::Event::Text(c.into()));
                }
            }
            Event::Pointer(Some((x, y))) => {
                self.pointer = pos2((x - corner.0 as f64) as f32, (y - corner.1 as f64) as f32);
                self.events.push(egui::Event::PointerMoved(self.pointer));
            }
            Event::Pointer(None) => self.events.push(egui::Event::PointerGone),
            Event::Button(0, pressed) => {
                self.events.push(egui::Event::PointerButton { pos: self.pointer, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
            }
            Event::Wheel(_, y) => self.scroll(y as f32 / 120.0 * NOTCH),
            Event::Swipe(_, y) => self.scroll(y as f32),
            _ => {}
        }
    }

    fn scroll(&mut self, y: f32) {
        self.events.push(egui::Event::MouseWheel { unit: MouseWheelUnit::Point, delta: vec2(0.0, y), phase: TouchPhase::Move, source: MouseWheelSource::Unknown, modifiers: Modifiers::NONE });
    }

    /// How long until it has to be drawn again.
    pub fn due_in(&self, now: Instant) -> Option<Duration> {
        self.due.map(|d| d.saturating_duration_since(now))
    }

    /// Draws it if it is time, at most as large as `room` (logical units). None: it looks as before.
    pub fn draw(&mut self, content: &mut impl Content, room: (i32, i32), scale: u32, focused: bool, now: Instant) -> Option<Picture> {
        if self.due.is_none_or(|d| now < d) {
            return None;
        }
        self.due = None;
        let mut changed = None;
        // How large it has to be is only known once it was drawn.
        for _ in 0..3 {
            let size = content.size();
            let fit = |v: f32, most: i32| (v.ceil() as i32).clamp(1, most.max(1));
            let (w, h) = pixels((fit(size.0, room.0), fit(size.1, room.1)), scale);
            let input = Input { width: w as usize, height: h as usize, scale: scale as f32 / SCALE_ONE as f32, focused, events: std::mem::take(&mut self.events) };
            let out = self.surface.frame(input, |ui| content.ui(ui));
            if !out.changed.is_empty() {
                changed = Some((w, h));
            }
            self.due = out.repaint.map(|d| now + d.max(FRAME));
            if content.size() == size {
                break;
            }
        }
        changed.map(|(w, h)| Picture { pixels: self.surface.pixels().to_vec(), w, h, inner: [0, 0, w, h] })
    }
}
