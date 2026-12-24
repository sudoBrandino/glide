//! A question or a message in a window of its own: pairing codes, requests that arrive while
//! something else is going on, confirmations, errors.
//!
//! What keeps a stray key or click from allowing something is here, for every system:
//! - the answer that changes nothing has the keyboard, and Escape gives it;
//! - a [`Prompt::guarded`] one takes no other answer before [`Shown::arm`] says so, and the window
//!   around it says so only after it has been in front for a while;
//! - a code that has to be typed is never shown, and "Pair" needs all of it.

use super::icons::{self, Icon};
use super::theme::{Palette, Type, H_CONTROL, R_CARD, R_CONTROL, R_SHEET};
use super::widgets::{self as w, Button, Kind};
use egui::accesskit::Role;
use egui::{pos2, vec2, Align2, Color32, Id, Key, Modifiers, Rect, ScrollArea, Sense, Stroke, StrokeKind, TextEdit, Ui, UiBuilder, WidgetInfo};

pub const WIDTH: f32 = 460.0;
const PAD: f32 = 28.0;
/// Below the title bar.
const TOP: f32 = 36.0;
const FOOT: f32 = H_CONTROL + 24.0 + 20.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mark {
    /// Good to know.
    #[default]
    Info,
    /// Something went wrong, or could.
    Attention,
    /// Two computers get to know each other.
    Pair,
    /// Someone wants to use a key.
    Key,
    Organization,
}

/// The part people look at first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Middle {
    #[default]
    None,
    /// A code to compare: "123 456".
    Code(String),
    /// The digits of a code to type. Never shown.
    Type(String),
    /// A line that changes, such as a countdown.
    Line(String),
}

#[derive(Clone, Debug, Default)]
pub struct Prompt {
    pub heading: String,
    pub text: String,
    pub mark: Mark,
    pub middle: Middle,
    /// Names and what they are: "Key", "3f8a 91c2".
    pub facts: Vec<(String, String)>,
    /// Below everything.
    pub note: String,
    /// What can be answered, the usual answer last.
    pub answers: Vec<(String, Kind)>,
    /// The button that changes nothing: "Cancel".
    pub no: String,
    /// Other answers count only while armed.
    pub guarded: bool,
}

/// A [`Prompt`] on the screen.
#[derive(Default)]
pub struct Shown {
    pub prompt: Prompt,
    floating: bool,
    armed: bool,
    /// What was armed when the last frame was drawn: keys pressed before the buttons changed
    /// don't count for them.
    ready: bool,
    focused: bool,
    typed: String,
    height: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    No,
    /// One of [`Prompt::answers`].
    Yes(usize),
}

fn id(key: &'static str) -> Id {
    Id::unique(("prompt", key))
}

/// The digits of a code as shown or typed ("123 456" → "123456").
pub fn digits(s: &str) -> String {
    s.chars().filter(char::is_ascii_digit).collect()
}

/// Lines such as "Key: 3f8a" as facts, and the other lines as a note.
pub fn facts(lines: &str) -> (Vec<(String, String)>, String) {
    let (mut facts, mut note) = (Vec::new(), Vec::new());
    for l in lines.lines().filter(|l| !l.trim().is_empty()) {
        match l.split_once(": ") {
            Some((name, value)) => facts.push((name.to_string(), value.to_string())),
            None => note.push(l),
        }
    }
    (facts, note.join("\n"))
}

impl Shown {
    pub fn new(prompt: Prompt) -> Shown {
        Shown { prompt, ..Default::default() }
    }

    /// Over a picture instead of in a window of its own: round, with an edge, and without room for a
    /// title bar.
    pub fn floating(prompt: Prompt) -> Shown {
        Shown { floating: true, ..Shown::new(prompt) }
    }

    /// Whether the answers count now. `false` also takes the keyboard back to the safe one.
    pub fn arm(&mut self, on: bool) {
        self.armed = on;
        if !on {
            self.ready = false;
            self.focused = false;
        }
    }

    /// The whole code was typed, or none has to be.
    fn complete(&self) -> bool {
        match &self.prompt.middle {
            Middle::Type(want) => {
                let want = digits(want);
                !want.is_empty() && digits(&self.typed) == want
            }
            _ => true,
        }
    }

    /// How high the window has to be, once it was drawn.
    pub fn height(&self) -> f32 {
        self.height
    }

    /// The tests' answer to "type the code" (`GLIDE_PAIR_CONFIRM`).
    pub fn fill(&mut self) {
        if let Middle::Type(want) = &self.prompt.middle {
            self.typed = digits(want);
        }
    }

    pub fn ui(&mut self, ui: &mut Ui) -> Option<Answer> {
        let c = Palette::of(ui.ctx());
        let win = ui.max_rect();
        let top = if self.floating { PAD } else { TOP };
        if self.floating {
            ui.painter().rect(win, R_SHEET, c.bg, Stroke::new(1.0, c.border_strong), StrokeKind::Inside);
        } else {
            ui.painter().rect_filled(win, 0.0, c.bg);
        }
        let ready = !self.prompt.guarded || (self.armed && self.ready);
        let allowed = ready && self.complete();
        let mut answer = None;

        // What there is to read scrolls when the screen is too low for it; the buttons stay.
        let room = Rect::from_min_max(pos2(win.left(), win.top() + top), pos2(win.right(), win.bottom() - FOOT));
        let mut child = ui.new_child(UiBuilder::new().id_salt("prompt").max_rect(room));
        child.shrink_clip_rect(room);
        let mut typed_enter = false;
        let used = ScrollArea::vertical()
            .id_salt("prompt")
            .auto_shrink(false)
            .show(&mut child, |ui| {
                let r = Rect::from_min_size(ui.cursor().min + vec2(PAD, 0.0), vec2(room.width() - 2.0 * PAD, 0.0));
                let used = self.content(ui, r, &mut typed_enter);
                ui.allocate_rect(Rect::from_min_size(r.min, vec2(r.width(), used)), Sense::hover());
                used
            })
            .inner;
        let height = (top + used + FOOT).ceil();
        if height != self.height {
            self.height = height;
            ui.ctx().request_repaint();
        }

        let mut buttons = vec![(id("no"), Button::new(&self.prompt.no, if self.prompt.answers.is_empty() { Kind::Primary } else { Kind::Secondary }))];
        for (i, (label, kind)) in self.prompt.answers.iter().enumerate() {
            buttons.push((id("yes").with(i), Button::new(label, *kind).enabled(allowed)));
        }
        let b = w::sheet_buttons(ui, pos2(win.right() - PAD, win.bottom() - 24.0 - H_CONTROL), buttons);
        if b[0].clicked() || ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            answer = Some(Answer::No);
        } else if allowed {
            answer = b[1..].iter().position(|b| b.clicked()).map(Answer::Yes);
            if answer.is_none() && typed_enter {
                answer = self.prompt.answers.len().checked_sub(1).map(Answer::Yes);
            }
        }
        // The safe answer has the keyboard, or the field if there is one.
        let start = if matches!(self.prompt.middle, Middle::Type(_)) { id("code") } else { id("no") };
        if !std::mem::replace(&mut self.focused, true) || ui.memory(|m| m.focused()).is_none() {
            ui.memory_mut(|m| m.request_focus(start));
        }
        if self.ready != self.armed {
            self.ready = self.armed;
            ui.ctx().request_repaint();
        }
        ui.ctx().accesskit_node_builder(id("window"), |n| {
            n.set_role(Role::AlertDialog);
            n.set_label(self.prompt.heading.as_str());
        });
        answer
    }

    fn content(&mut self, ui: &mut Ui, r: Rect, enter: &mut bool) -> f32 {
        let c = Palette::of(ui.ctx());
        let (icon, ink) = match self.prompt.mark {
            Mark::Info => (icons::INFO, c.accent),
            Mark::Attention => (icons::INFO, c.warning),
            Mark::Pair => (icons::THIS_COMPUTER, c.accent),
            Mark::Key => (icons::SHIELD, c.accent),
            Mark::Organization => (icons::ORGANIZATION, c.accent),
        };
        let ink = if c.contrast { c.text } else { ink };
        badge(ui, Rect::from_min_size(r.min, vec2(40.0, 40.0)), icon, ink, &c);
        // The headline beside the mark, in its middle if it is one line.
        let x = r.left() + 56.0;
        let width = r.right() - x;
        let high = w::wrapped_height(ui, &self.prompt.heading, Type::Heading, width);
        let y = r.top() + ((40.0 - high) / 2.0).max(0.0);
        w::paragraph(ui, id("heading"), pos2(x, y), &self.prompt.heading, Type::Heading, c.text, width);
        ui.ctx().accesskit_node_builder(id("heading"), |n| {
            n.set_role(Role::Heading);
            n.set_label(self.prompt.heading.as_str());
        });
        let mut y = (y + high + 6.0).max(r.top() + 40.0);
        if !self.prompt.text.is_empty() {
            y += w::paragraph(ui, id("text"), pos2(x, y), &self.prompt.text, Type::Body, c.muted, width);
        }

        match &self.prompt.middle {
            Middle::None => {}
            Middle::Code(code) => {
                let at = Rect::from_min_size(pos2(r.left(), y + 20.0), vec2(r.width(), 84.0));
                ui.painter().rect(at, R_CARD, c.surface, Stroke::new(1.0, if c.contrast { c.text } else { c.border }), StrokeKind::Inside);
                w::text_in(ui.painter(), at.center(), Align2::CENTER_CENTER, code, Type::Code, c.text, at.width() - 32.0);
                // Digit by digit: "one two three", not a large number.
                let spoken = code.chars().filter(|c| !c.is_whitespace()).map(String::from).collect::<Vec<_>>().join(" ");
                ui.interact(at, id("shown"), Sense::hover()).widget_info(|| WidgetInfo::labeled(Role::Label, true, format!("Code: {spoken}")));
                y = at.bottom();
            }
            Middle::Type(_) => {
                let at = Rect::from_min_size(pos2(r.center().x - 116.0, y + 20.0), vec2(232.0, 64.0));
                *enter = code_field(ui, at, &mut self.typed, &c);
                y = at.bottom();
            }
            Middle::Line(line) => {
                y += 16.0;
                y += w::paragraph(ui, id("line"), pos2(x, y), line, Type::Strong, c.text, width);
            }
        }

        if !self.prompt.facts.is_empty() {
            y += 20.0;
            let names = self.prompt.facts.iter().map(|(n, _)| w::line(ui.painter(), n, Type::Caption, c.muted, 160.0).size().x).fold(0.0, f32::max);
            // Beside the text, or below the code, which has the whole width.
            let left = if matches!(self.prompt.middle, Middle::Code(_) | Middle::Type(_)) { r.left() + 2.0 } else { x };
            for (i, (name, value)) in self.prompt.facts.iter().enumerate() {
                w::paragraph(ui, id("name").with(i), pos2(left, y), name, Type::Caption, c.muted, 160.0);
                let at = left + names + 16.0;
                let h = w::paragraph(ui, id("fact").with(i), pos2(at, y), value, Type::Caption, c.text, r.right() - at);
                ui.ctx().accesskit_node_builder(id("fact").with(i), |n| n.set_label(format!("{name}: {value}")));
                y += h.max(18.0) + 6.0;
            }
            y -= 6.0;
        }
        if !self.prompt.note.is_empty() {
            y += 16.0;
            let left = if matches!(self.prompt.middle, Middle::Code(_) | Middle::Type(_)) { r.left() + 2.0 } else { x };
            y += w::paragraph(ui, id("note"), pos2(left, y), &self.prompt.note, Type::Caption, c.muted, r.right() - left);
        }
        y - r.top()
    }
}

fn badge(ui: &Ui, r: Rect, icon: Icon, ink: Color32, c: &Palette) {
    let fill = if c.contrast { c.surface } else { ink.gamma_multiply(if c.dark { 0.18 } else { 0.10 }) };
    ui.painter().rect(r, R_CARD, fill, Stroke::new(if c.contrast { 1.0 } else { 0.0 }, c.text), StrokeKind::Inside);
    let bright = if c.dark && !c.contrast && ink == c.accent { c.accent_hover } else { ink };
    icon.draw(ui.painter(), r.center(), 21.0, bright);
}

/// Where the code is typed. Whether Enter was pressed in it.
fn code_field(ui: &mut Ui, at: Rect, typed: &mut String, c: &Palette) -> bool {
    let me = id("code");
    ui.painter().rect_filled(at, R_CONTROL, c.surface);
    let mut edit = ui.new_child(UiBuilder::new().id_salt("code").max_rect(at.shrink(2.0)));
    let e = TextEdit::singleline(typed)
        .id(me)
        .font(Type::Code.font())
        .text_color(c.text)
        .char_limit(12)
        .margin(egui::Margin::ZERO)
        .min_size(at.shrink(2.0).size())
        .desired_width(at.width() - 4.0)
        .align(Align2::CENTER_CENTER)
        .frame(egui::Frame::NONE)
        .show(&mut edit)
        .response
        .response
        .clone();
    if e.changed() {
        // Six digits, however they were typed or pasted.
        *typed = digits(typed).chars().take(6).collect();
    }
    let enter = (e.has_focus() || e.lost_focus()) && ui.input(|i| i.key_pressed(Key::Enter));
    if e.has_focus() {
        ui.memory_mut(|m| m.set_focus_lock_filter(me, egui::EventFilter { horizontal_arrows: true, vertical_arrows: true, escape: true, tab: false }));
    } else if e.lost_focus() && enter {
        e.request_focus();
    }
    let name = "The code the other computer shows";
    ui.ctx().accesskit_node_builder(me, |n| n.set_label(name));
    let focus = w::ease(ui.ctx(), me.with("focus"), e.has_focus());
    let edge = c.border_strong.lerp_to_gamma(c.accent, focus);
    ui.painter().rect_stroke(at, R_CONTROL, Stroke::new(1.0 + 0.5 * focus, edge), StrokeKind::Inside);
    if focus > 0.0 && !c.contrast {
        ui.painter().rect_stroke(at, R_CONTROL, Stroke::new(3.0, edge.gamma_multiply(0.22 * focus)), StrokeKind::Outside);
    }
    enter
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::caption::{Caption, Part};
    use crate::ui::surface::shot::Window;
    use crate::ui::theme::{DARK, LIGHT};
    use egui::{Event, PointerButton};

    fn typed() -> Prompt {
        Prompt {
            heading: "Let another computer control this PC?".into(),
            text: "The computer at 192.168.1.20 asks for it. If you started pairing there, type the 6-digit code it shows.".into(),
            mark: Mark::Pair,
            middle: Middle::Type("481 205".into()),
            facts: vec![("Computer".into(), "MacBook Pro".into()), ("Its key".into(), "9c1e 02ab 77f3 5d08".into()), ("This PC’s key".into(), "3f8a 91c2 7be0 44d1".into())],
            note: "Once paired, it can see this screen and use the keyboard and mouse.".into(),
            answers: vec![("Pair".into(), Kind::Primary)],
            no: "Cancel".into(),
            guarded: true,
        }
    }

    fn compare() -> Prompt {
        Prompt {
            heading: "Pair this PC with the computer at studio.example.ts.net:7420?".into(),
            text: "Continue only if it shows the same code.".into(),
            middle: Middle::Code("481 205".into()),
            facts: vec![("Its key".into(), "41d7 e6b9 0a3c 88f2".into()), ("This PC’s key".into(), "77aa 10fe c3d9 5b62".into())],
            note: "Confirm there as well. If the codes differ, choose Cancel: something is intercepting the connection.".into(),
            answers: vec![("The codes match".into(), Kind::Primary)],
            ..typed()
        }
    }

    fn message() -> Prompt {
        Prompt { heading: "Glide is already running, but it doesn’t answer".into(), text: "Quit it from the notification area, or end Glide.exe in Task Manager, and start it again.".into(), mark: Mark::Attention, no: "OK".into(), ..Default::default() }
    }

    fn open(p: &mut Shown) -> Window {
        let mut w = Window::new(DARK, (WIDTH, 420.0), 1.0);
        w.settle(|ui| _ = p.ui(ui));
        w
    }

    fn send(w: &mut Window, p: &mut Shown, events: Vec<Event>) -> Option<Answer> {
        let mut out = None;
        w.frame(0.05, events, |ui| out = p.ui(ui).or(out));
        w.frame(0.05, Vec::new(), |ui| out = p.ui(ui).or(out));
        out
    }

    fn key(key: Key) -> Vec<Event> {
        [true, false].map(|pressed| Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE }).to_vec()
    }

    fn click(w: &mut Window, p: &mut Shown, me: Id) -> Option<Answer> {
        let pos = w.place(me).center();
        let b = |pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        send(w, p, vec![Event::PointerMoved(pos)]);
        let down = send(w, p, vec![b(true)]);
        down.or(send(w, p, vec![b(false)]))
    }

    #[test]
    fn pictures() {
        for (name, palette) in [("dark", DARK), ("light", LIGHT)] {
            for scale in if std::env::var_os("GLIDE_UI_SHOTS").is_some() { vec![1.0, 1.5] } else { vec![1.0] } {
                                let long = Prompt {
                    heading: "Attach SanDisk Ultra to Studio Mac?".into(),
                    text: "Studio Mac gets full control of SanDisk Ultra until you detach it or the session ends. It can send the device any command it could send if the device were plugged into the Mac, including ones that change or erase what the device stores.\n\nWhile it is attached, this PC can’t use it.".into(),
                    answers: vec![("Attach".into(), Kind::Primary)],
                    no: "Cancel".into(),
                    ..Default::default()
                };
                let key = Prompt {
                    heading: "Allow an SSH login with your key?".into(),
                    mark: Mark::Key,
                    facts: vec![
                        ("Requested by".into(), "Studio Mac".into()),
                        ("Operation".into(), "SSH login as sam".into()),
                        ("Server".into(), "SHA256:4kXh1mZ0c3v8Jt2pRq7sWb9yLd5nFe6gUa1oTiKxPzM (build.example.com, from known_hosts)".into()),
                        ("Key".into(), "sk-ssh-ed25519@openssh.com SHA256:Vb2nQe8rTy5uIo1pAs4dFg7hJk0lZx3cXv6bNm9qWeR".into()),
                    ],
                    note: "Your security key will also ask for a touch.".into(),
                    answers: vec![("Allow for 5 minutes".into(), Kind::Secondary), ("Allow once".into(), Kind::Primary)],
                    no: "Deny".into(),
                    ..Default::default()
                };
                let quit = Prompt {
                    heading: "Quit Glide?".into(),
                    text: "Other computers can’t control this one until Glide starts again. Open session windows stay open.".into(),
                    answers: vec![("Quit".into(), Kind::Primary)],
                    no: "Cancel".into(),
                    ..Default::default()
                };
                for (what, p) in [("typed", typed()), ("compare", compare()), ("message", message()), ("usb", long), ("key", key), ("quit", quit)] {
                    let mut p = Shown::new(p);
                    p.arm(true);
                    if what == "typed" {
                        p.typed = "4812".into();
                    }
                    let caption = Caption { parts: vec![Part::Close], active: true, ..Default::default() };
                    let mut w = Window::new(palette, (WIDTH, 300.0), scale);
                    w.settle(|ui| _ = p.ui(ui));
                    // As the window does: as high as it has to be.
                    w.size.1 = p.height();
                    w.settle(|ui| {
                        let _ = p.ui(ui);
                        caption.show(ui.ctx());
                    });
                    w.save(&format!("prompt-{what}-{name}-{scale}"));
                }
            }
        }
    }

    #[test]
    fn a_stray_key_allows_nothing() {
        let mut p = Shown::new(compare());
        let mut w = open(&mut p);
        // Not armed: the button does nothing, for the mouse or the keyboard.
        assert_eq!(click(&mut w, &mut p, id("yes").with(0)), None);
        // Return and Space go to Cancel.
        assert_eq!(send(&mut w, &mut p, key(Key::Enter)), Some(Answer::No));
        assert_eq!(send(&mut w, &mut p, key(Key::Escape)), Some(Answer::No));
        p.arm(true);
        assert_eq!(send(&mut w, &mut p, key(Key::Space)), Some(Answer::No), "armed, Cancel still has the keyboard");
        assert_eq!(click(&mut w, &mut p, id("yes").with(0)), Some(Answer::Yes(0)));
        // Someone tabbed to the button; the window went to the back and came forward again.
        w.surface.ctx.memory_mut(|m| m.request_focus(id("yes").with(0)));
        p.arm(false);
        w.settle(|ui| _ = p.ui(ui));
        p.arm(true);
        w.settle(|ui| _ = p.ui(ui));
        assert_eq!(send(&mut w, &mut p, key(Key::Enter)), Some(Answer::No));
    }

    #[test]
    fn what_was_pressed_before_it_was_armed_does_not_count() {
        let mut p = Shown::new(compare());
        let mut w = open(&mut p);
        w.surface.ctx.memory_mut(|m| m.request_focus(id("yes").with(0)));
        p.arm(true);
        let mut out = None;
        w.frame(0.05, key(Key::Enter), |ui| out = p.ui(ui).or(out));
        assert_eq!(out, None);
    }

    #[test]
    fn the_whole_code_has_to_be_typed() {
        let mut p = Shown::new(typed());
        let mut w = open(&mut p);
        p.arm(true);
        w.settle(|ui| _ = p.ui(ui));
        let text = |s: &str| vec![Event::Text(s.into())];
        send(&mut w, &mut p, text("48x1 20"));
        assert_eq!(p.typed, "48120");
        assert_eq!(send(&mut w, &mut p, key(Key::Enter)), None, "Return on half a code does nothing");
        assert_eq!(click(&mut w, &mut p, id("yes").with(0)), None);
        w.surface.ctx.memory_mut(|m| m.request_focus(id("code")));
        send(&mut w, &mut p, vec![]);
        send(&mut w, &mut p, vec![Event::Key { key: Key::End, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
        send(&mut w, &mut p, text("6"));
        assert_eq!(p.typed, "481206");
        assert_eq!(send(&mut w, &mut p, key(Key::Enter)), None, "a wrong one neither pairs nor cancels");
        send(&mut w, &mut p, key(Key::Backspace));
        send(&mut w, &mut p, text("5"));
        assert_eq!(send(&mut w, &mut p, key(Key::Enter)), Some(Answer::Yes(0)));
        // Not while it isn't armed, though.
        p.arm(false);
        assert_eq!(send(&mut w, &mut p, key(Key::Enter)), None);
        // An empty code can't be matched by typing nothing.
        let mut p = Shown::new(Prompt { middle: Middle::Type(String::new()), ..typed() });
        p.arm(true);
        assert!(!p.complete());
    }

    #[test]
    fn a_message_has_one_button() {
        let mut p = Shown::new(message());
        let mut w = open(&mut p);
        assert_eq!(send(&mut w, &mut p, key(Key::Enter)), Some(Answer::No));
        assert_eq!(click(&mut w, &mut p, id("no")), Some(Answer::No));
    }
}
