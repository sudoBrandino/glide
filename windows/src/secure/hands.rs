//! What the helper does with input from the viewer (docs/PROTOCOL.md §10.5): which of it counts, and what it becomes.
//! Without Windows calls: `win::hands` asks Windows and sends the events.

use super::helper::{Look, Process, Program};
use super::pipe_b::Tick;
use super::wire::{Button, Input, MOD_ALT, MOD_ALTGR, MOD_CTRL, MOD_SHIFT};
use crate::hid::HID_CAPSLOCK;
use crate::host::input::{hid_to_key, KeyCode};

/// Input that is this old when its turn comes is dropped. It waited behind something that hung. In ms.
pub const LATE: Tick = 1000;
/// Windows shows the new state of Caps Lock only a moment after the key was pressed. In ms.
const SETTLE: Tick = 250;
/// An accessibility menu that opens so soon after input was opened by it. In ms.
const MENU: Tick = 2000;

/// USB usages of the modifiers. The Windows keys are never pressed here, only released.
const MODIFIERS: std::ops::RangeInclusive<u16> = 0xE0..=0xE7;
const ENTER: [u16; 2] = [0x28, 0x58];
const ESCAPE: u16 = 0x29;
const BACKSPACE: u16 = 0x2A;
const TAB: u16 = 0x2B;
const SPACE: u16 = 0x2C;
const F10: u16 = 0x43;
const HOME: u16 = 0x4A;
const END: u16 = 0x4D;
/// More than the lock screen has places for the keyboard. Server 2025 has six.
const STOPS: usize = 16;
/// So often the field is tried, one look after the other. After that only once in so many looks.
const TRIES: u32 = 20;
/// So long after they last pressed something, somebody at the PC may still be typing a password. In ms.
const THEIRS: Tick = 60_000;
/// Windows' clock for the last input may be so much later than the end of the call that sent it. In ms.
const OURS: u32 = 40;
/// What somebody presses in the first moments of a lock screen or a prompt brought it up: the keys of Windows+L come up
/// again, and a viewer's mouse still moves on the desktop. In ms.
const COMES_UP: Tick = 3_000;
/// But it can be the start of a password too. Whoever types one presses the next key sooner than this. In ms.
const NEXT_KEY: Tick = 2_000;

/// One event for Windows. All those of one input go out in one call, so nothing gets between them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Key(KeyCode, bool),
    /// 0 to 65535 across the display.
    Move(u16, u16),
    Button(Button, bool),
    Wheel(i16),
}

/// What Windows says right before the input would go out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Now {
    pub at: Tick,
    /// The number of the window that would get it. None: no window that may have any.
    pub prompt: Option<u64>,
    /// The program that it belongs to. None also means that Glide doesn't know.
    pub program: Option<Process>,
    /// When that one began, on the same clock; 0 if nobody knows. And whether it is the lock screen's.
    pub began: Tick,
    pub lock: bool,
    /// For a click or the wheel: the window under that point belongs to the same program.
    pub hits: bool,
    /// The line on the screen names this viewer: whoever sits at the PC can see who types.
    pub line: bool,
    pub caps: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Do {
    /// Nothing. The viewer knows that input was dropped, or hears it soon.
    Nothing,
    /// Tell the viewer. Everything after it is dropped as well, until `seen`.
    Drop,
    Send(Vec<Event>),
}

/// Why letters stay in the field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Left {
    SomebodyIsThere = 1,
    DidntWork = 2,
}

/// Tells whether somebody at the PC pressed something, without reading any key: Windows says when the last input was, but
/// not from whom. Times are its 32-bit milliseconds.
#[derive(Debug)]
pub struct AtThePc {
    input: u32,
    pointer: (i32, i32),
    /// The end of the last call that sent input from here.
    sent: Option<u32>,
}

impl AtThePc {
    pub fn new(input: u32, pointer: (i32, i32)) -> AtThePc {
        AtThePc { input, pointer, sent: None }
    }

    /// Input went out from here. `began` and `at`: right before and after the call. `shown`: the time of the last input
    /// as Windows says it after that. It can still be an older one. The later it comes then, the more it looks like
    /// somebody's at the PC. That's the safe side: the next viewer waits.
    pub fn sent(&mut self, began: u32, at: u32, shown: u32) {
        self.sent = Some(at);
        if is_new(began, shown) {
            self.input = shown;
        }
    }

    /// To be asked at every look, and before input is sent. A mouse that only moves doesn't count: a bump of the table is
    /// enough for that.
    pub fn pressed(&mut self, input: u32, pointer: (i32, i32)) -> bool {
        let changed = input != self.input && pointer == self.pointer;
        (self.input, self.pointer) = (input, pointer);
        changed && self.sent.is_none_or(|t| input.wrapping_sub(t) as i32 > OURS as i32)
    }
}

/// Whether Windows' time of the last input is one from after the start of a call that sent some.
pub fn is_new(began: u32, shown: u32) -> bool {
    shown.wrapping_sub(began) as i32 >= 0
}

/// When the last input was, on the helper's clock. `input`: as Windows says it, the lower half of that clock. If that lies
/// ahead, or weeks back: now.
pub fn last_input(now: Tick, input: u32) -> Tick {
    now.saturating_sub((now as u32).wrapping_sub(input).cast_signed().max(0) as Tick)
}

/// What somebody at the PC may have left in a field, and in which program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Theirs {
    /// Pressed in its first moments (`COMES_UP`), and nothing after that: most likely what brought it up.
    AtFirst(Process),
    /// They were typing. The inner None: whichever is in front.
    Typed(Option<Process>),
}

impl Theirs {
    fn can_be_in(self, program: Option<Process>) -> bool {
        match self {
            Theirs::AtFirst(p) => Some(p) == program,
            Theirs::Typed(p) => p.is_none() || p == program,
        }
    }
}

#[derive(Debug, Default)]
pub struct Hands {
    /// The window that the service lets input go to; 0: none.
    open: u64,
    dropping: bool,
    /// The window that has had input: before the first, all modifiers are released.
    ready: u64,
    /// This program switched Caps Lock off, and has to switch it on again.
    caps: bool,
    /// The last time that it was pressed here, and the state it has since.
    pressed: Option<(Tick, bool)>,
    /// The program with text in a field that no Enter has sent off yet. Not the window's number: that is a new one after
    /// something was open above it. And whether something else may have the focus there since: then an Enter can have
    /// done anything.
    typed: Option<Process>,
    /// Windows took the keys that clear the field. `typed` stays until the field was drawn again: if somebody at the PC
    /// presses something before that, it starts anew.
    emptied: bool,
    /// The program where the keys can have been led away from the field, or something can have been put there without them.
    moved: Option<Process>,
    /// An earlier helper left something, and nobody knows in which program: it counts for the first one in front.
    left_over: bool,
    /// So many places forward from the field, by the viewer's own Tabs. 0 also if nobody knows.
    tabs: i32,
    /// The next `clear` goes round all buttons.
    round: bool,
    /// So often `clear` has tried it, and whether the last one gave keys for that.
    tries: u32,
    asked: bool,
    left: Option<Left>,
    /// When somebody at the PC last pressed something that no Enter from away has sent off.
    here: Option<Tick>,
    /// They may have typed there, and nothing says that it is gone. An Enter from away doesn't either, so this stays after it.
    theirs: Option<Theirs>,
    /// The last input from before this helper looked. The first program in front tells whether that can be in a field.
    before: Option<Tick>,
    /// When the program in front began, by the first look at it. Each look reckons it from the PC's clock, and that can be
    /// put right in between.
    began: Option<(Process, Tick)>,
    /// The normal desktop had the input then, and since that nobody has typed: Windows makes the field anew.
    gone: Option<Tick>,
    /// The last input: on the helper's clock, and as Windows writes the time a process began.
    last: Option<(Tick, u64)>,
}

impl Hands {
    /// The service allows input to this window, and no other.
    pub fn open(&mut self, prompt: u64) {
        self.open = prompt;
    }

    /// Windows didn't take all of it.
    pub fn failed(&mut self) {
        self.dropping = true;
    }

    /// The viewer knows that input was dropped, or it is a new one.
    pub fn seen(&mut self) {
        self.dropping = false;
    }

    /// `at`: when the broker passed it on. `down`: whether this key is down now. `clock`: as in `last`.
    pub fn input(&mut self, prompt: u64, at: Tick, input: Input, now: &Now, clock: u64, down: impl Fn(u16) -> bool) -> Do {
        if self.dropping {
            return Do::Nothing;
        }
        let right = prompt != 0 && prompt == self.open && now.prompt == Some(prompt);
        let hits = now.hits || matches!(input, Input::KeyPress { .. } | Input::Pointer { .. });
        // Ctrl+Alt+Del is the service's. If it comes here, something is wrong.
        if !right || !now.line || !hits || now.at.saturating_sub(at) > LATE || input == Input::SecureAttention {
            self.dropping = true;
            return Do::Drop;
        }
        let mut events = vec![];
        if self.ready != prompt {
            // Someone may hold one from before: a held Alt turns a "y" into Alt+Y.
            events.extend(MODIFIERS.filter(|m| down(*m)).filter_map(hid_to_key).map(|k| Event::Key(k, false)));
            self.ready = prompt;
        }
        match input {
            Input::KeyPress { usage, modifiers } => {
                let Some(key) = key(usage) else { return Do::Nothing };
                // Alt with a letter can be the short way to a button. With AltGr it is another letter, but all other keys go
                // out with Ctrl and Alt then.
                let text_plain = modifiers & (MOD_ALT | MOD_CTRL) == 0;
                let key_plain = text_plain && modifiers & MOD_ALTGR == 0;
                self.round = false;
                if text(usage) {
                    // The first letter goes to where the keys are now, so what led there doesn't matter: the field to clear is that
                    // one. But letters that are there already, a viewer's or somebody's at the PC, can be in another one.
                    let theirs = self.theirs.is_some_and(|t| t.can_be_in(now.program));
                    let others = theirs || self.typed == now.program;
                    if !others || !self.has_moved(now.program) {
                        self.moved = None;
                    }
                    if !text_plain || usage == SPACE && !key_plain {
                        self.moved = now.program;
                    }
                    self.tabs = if self.moved.is_some() { self.tabs } else { 0 };
                    (self.typed, self.emptied) = (now.program, false);
                } else if ENTER.contains(&usage) {
                    if !key_plain {
                        // AltGr+Enter can submit a password on Server 2025. Count the try in Guesses,
                        // but keep clearing the field in case the key did something else.
                        self.moved = now.program;
                    } else if modifiers == 0 && !self.has_moved(now.program) {
                        // It takes everything in the field, whoever typed it. But if somebody at the PC did, they can have gone
                        // on to the eye, and then it only shows theirs. So the next one doesn't wait, but `theirs` stays, and the
                        // field is cleared. Enter on the eye beside the field only shows what is in it. With Shift it may do
                        // nothing.
                        (self.typed, self.here) = (None, None);
                    }
                } else {
                    if !matches!(usage, HOME | END) || !key_plain {
                        self.moved = now.program;
                    }
                    if usage == TAB && key_plain {
                        self.tabs += if modifiers & MOD_SHIFT == 0 { 1 } else { -1 };
                    }
                    if usage == F10 && modifiers & MOD_SHIFT != 0 {
                        // The menu of the field. Its *Paste* writes there.
                        (self.typed, self.emptied) = (now.program, false);
                    }
                }
                if ENTER.contains(&usage) {
                    // It can be the last one that this desktop gets.
                    events.extend(self.caps_back(now));
                } else {
                    // The viewer has worked its own Caps Lock into Shift.
                    events.extend(self.caps_off(now));
                }
                // On a keyboard without AltGr, the right Alt key alone would be Alt, and press a button where nobody expects it
                // (`guesses::short_way`). With Ctrl it is the same as before on all others.
                let modifiers = if modifiers & MOD_ALTGR != 0 { modifiers | MOD_CTRL } else { modifiers };
                let held: Vec<KeyCode> = [(MOD_CTRL, 0xE0), (MOD_SHIFT, 0xE1), (MOD_ALT, 0xE2), (MOD_ALTGR, 0xE6)].into_iter().filter(|(m, _)| modifiers & m != 0).filter_map(|(_, u)| hid_to_key(u)).collect();
                events.extend(held.iter().map(|k| Event::Key(*k, true)));
                events.extend([Event::Key(key, true), Event::Key(key, false)]);
                events.extend(held.iter().rev().map(|k| Event::Key(*k, false)));
            }
            Input::Pointer { x, y } => events.push(Event::Move(x, y)),
            Input::Click { x, y, button } => {
                (self.moved, self.round, self.tabs) = (now.program, false, 0);
                if button == Button::Right {
                    // As with Shift+F10.
                    (self.typed, self.emptied) = (now.program, false);
                }
                events.extend(self.caps_back(now));
                events.extend([Event::Move(x, y), Event::Button(button, true), Event::Button(button, false)]);
            }
            Input::Wheel { x, y, dy } => events.extend([Event::Move(x, y), Event::Wheel(dy)]),
            Input::SecureAttention => {}
        }
        (self.last, self.gone) = (Some((now.at, clock)), None);
        Do::Send(events)
    }

    /// Somebody at the PC pressed a key or a button on this desktop, with this program in front. It can have taken the
    /// focus elsewhere. If no viewer has typed anything, it still can be the start of a password: the next one waits.
    pub fn pressed_here(&mut self, at: Tick, program: Option<Process>) {
        (self.here, self.theirs) = (self.here.max(Some(at)), Some(Theirs::Typed(program)));
        self.moved = self.typed.or(self.moved);
        (self.emptied, self.gone) = (false, None);
        self.tabs = 0;
    }

    /// The normal desktop has the input, by a look that began at `at`: the PC was unlocked, a prompt has ended, or the clock
    /// is back. Whatever was in the field has gone with it.
    pub fn elsewhere(&mut self, at: Tick) {
        self.gone = Some(at);
        // Pressed while no program was in front, such as the Enter that unlocks the PC. Otherwise it would count for the
        // next lock screen. If the one from before comes back, its beginning tells.
        if self.theirs == Some(Theirs::Typed(None)) {
            self.theirs = None;
            self.before = self.before.max(self.here.take()).or(Some(0));
        }
    }

    /// The helper ends. Whether something is still in the field, and until when it has watched for somebody at the PC.
    /// `watched`: that time by its last look.
    pub fn last_word(&self, watched: Tick) -> (bool, Tick) {
        match self.gone {
            // Still to be judged, and nothing came after it: the next helper does that.
            None if self.typed.is_none() && self.theirs.is_none() && !self.left_over => match self.before {
                Some(last) => (false, last.saturating_sub(1)),
                None => (false, watched),
            },
            // The PC can be locked again already. The next helper asks for what was pressed since then.
            // What was pressed before can still be to be judged: it asks for that as well.
            Some(at) if self.more_to_clear() => (false, self.before.map_or(at, |last| at.min(last.saturating_sub(1)))),
            _ => (self.more_to_clear(), watched),
        }
    }

    fn has_moved(&self, program: Option<Process>) -> bool {
        self.moved.is_some() && self.moved == program
    }

    fn somebody(&self, at: Tick) -> bool {
        self.here.is_some_and(|t| at.saturating_sub(t) < THEIRS)
    }

    /// The viewer goes, or another one comes. What it typed last must not stay for whoever is next: half a password in
    /// the field, or all of it with an eye beside it that shows it. Only in the program that got it, while that is in
    /// front. By keys that are the same on every keyboard layout, unlike Ctrl+A, and that press no button.
    ///
    /// If something else may have the focus, the field can be anywhere among the buttons. Then there is Escape as well,
    /// which says no to a prompt and closes what is open over the lock screen. On the lock screen, the next call goes
    /// round all buttons and does the same at each. It ends where it began, or in the field if only the viewer's own Tabs
    /// led away from it: otherwise the next one's Enter would press some other button. In a list of accounts these keys move
    /// the focus, and another account is only chosen with Enter or Space.
    ///
    /// Nothing happens while somebody uses the PC's own keyboard: the letters in the field can be theirs.
    ///
    /// `cleared` has to follow, and then the next call after a new look, as long as there is `more_to_clear`. After that
    /// the field has to be drawn again (`secure::redraw`), and then comes `empty`.
    pub fn clear(&mut self, now: &Now, down: impl Fn(u16) -> bool) -> Vec<Event> {
        let mut events = vec![];
        self.asked = false;
        if self.left_over && now.program.is_some() {
            (self.typed, self.moved, self.left_over, self.emptied) = (now.program, now.program, false, false);
        }
        if let (Some(last), Some(program)) = (self.before, now.program) {
            let (_, began) = *self.began.insert(self.began.filter(|b| b.0 == program).unwrap_or((program, now.began)));
            let at_first = last <= began.saturating_add(COMES_UP) && (now.lock || last >= began);
            if at_first && now.at.saturating_sub(last) < NEXT_KEY {
                // If they press another key by then, they are typing a password, and it waits for them.
                if self.typed == now.program {
                    // The viewer's letters are still there, and they don't go now either.
                    self.gone = None;
                }
                return self.caps_back(now);
            }
            self.before = None;
            if last > began.saturating_add(COMES_UP) {
                self.pressed_here(last, now.program);
            } else if now.lock || last >= began {
                // Not worth a minute, but what is there goes before the first picture. On the lock screen always: after
                // the PC's clock was set back it looks newer than it is. Not with Escape, which can bring its clock back:
                // this comes for nearly everyone who locks the PC and goes to the Mac.
                // Only what came after it is somebody who goes on.
                self.here = self.here.filter(|t| *t > last);
                let typing = self.here.is_some() || matches!(self.theirs, Some(t @ Theirs::Typed(_)) if t.can_be_in(now.program));
                self.theirs = Some(if typing { Theirs::Typed(now.program) } else { Theirs::AtFirst(program) });
                if now.lock {
                    (self.moved, self.round) = (now.program, true);
                }
            }
        }
        if let Some(program) = now.program {
            let theirs = self.theirs.filter(|t| t.can_be_in(now.program));
            if self.typed != Some(program) && (self.typed.is_some() || theirs.is_none()) {
                // It has ended, and the field with it.
                self.empty();
            }
            self.theirs = theirs;
            if !self.has_moved(now.program) {
                (self.moved, self.tabs) = (None, 0);
            }
            // The PC can have been unlocked in between, with a prompt in front now. Its Tabs would lead to Yes there.
            self.round &= now.lock;
            if self.typed.is_some() || theirs.is_some() {
                // It is the same field after all.
                self.gone = None;
            }
            if (self.typed.is_some() || theirs.is_some()) && !self.emptied && !self.somebody(now.at) {
                self.tries = self.tries.saturating_add(1);
                // It goes on, but not at every look.
                self.asked = self.tries <= TRIES || self.tries.is_multiple_of(TRIES);
                let typing = matches!(theirs, Some(Theirs::Typed(_)));
                if typing {
                    // Whatever comes to the front after this, theirs was here.
                    self.theirs = Some(Theirs::Typed(now.program));
                }
                // Whoever was there can have gone on to a button, or from the password to the name. If they were typing, a prompt
                // is refused for that too, a minute after they left it, or without that wait if a viewer's Enter came since:
                // otherwise the next viewer could look at it.
                if typing || now.lock && self.typed.is_none() {
                    self.moved = now.program;
                }
            }
        }
        if self.asked {
            events.extend(MODIFIERS.filter(|m| down(*m)).flat_map(|m| keys(&[(m, false)])));
            if self.round {
                // The eye beside the field goes with the letters. So the field comes first, and then the way back is as long.
                let (forth, back) = (keys(&[(TAB, true), (TAB, false)]), keys(&[(0xE1, true), (TAB, true), (TAB, false), (0xE1, false)]));
                let own = if self.tabs > 0 { &back } else { &forth };
                events.extend(own.repeat(self.tabs.unsigned_abs().min(STOPS as u32) as usize));
                events.extend(keys(EMPTY));
                events.extend([back, keys(EMPTY)].concat().repeat(STOPS));
                events.extend(forth.repeat(STOPS));
            } else {
                events.extend(keys(EMPTY));
                if self.moved.is_some() {
                    events.extend(keys(&[(ESCAPE, true), (ESCAPE, false)]));
                }
            }
        }
        events.extend(self.caps_back(now));
        events
    }

    /// Whether Windows took all that `clear` gave, and whether that was on the lock screen.
    pub fn cleared(&mut self, taken: bool, lock: bool) {
        if !std::mem::take(&mut self.asked) || !taken {
            return;
        }
        if self.moved.is_none() || self.round {
            let typed = self.typed;
            self.empty();
            (self.typed, self.emptied) = (typed, true);
        } else {
            // A prompt gets Escape again until it has gone.
            self.round = lock;
        }
    }

    pub fn more_to_clear(&self) -> bool {
        self.typed.is_some() && !self.emptied || self.left_over || self.theirs.is_some() || self.before.is_some()
    }

    /// The helper before this one couldn't clear the field, or ended without a word. Whoever sat at the PC then may still be
    /// typing, and this one hasn't seen them. `last`: the last input of anybody there, as Windows says. The minute counts
    /// from that, not from the start of this helper: otherwise a viewer whose connection drops every minute never gets a
    /// picture.
    pub fn left_over(&mut self, last: Tick) {
        self.empty();
        (self.left_over, self.here, self.gone) = (true, Some(last), None);
        // The one before has written it to the event log.
        self.left = Some(Left::SomebodyIsThere);
    }

    /// The helper before this one left nothing, or there was none. But nobody has watched since: `last`, the last input there
    /// as Windows says, can be somebody's at the PC who is typing now. If the prompt came later than that, it can't be in
    /// there.
    pub fn nobody_watched(&mut self, last: Tick) {
        self.empty();
        (self.before, self.gone) = (Some(last), None);
    }

    /// After `clear`: why something is still in the field, if that is worth a line in the event log. Each reason once.
    /// `ends`: there will be no further try.
    pub fn left(&mut self, at: Tick, ends: bool) -> Option<Left> {
        self.typed.filter(|_| !self.emptied)?;
        let why = if self.somebody(at) {
            Left::SomebodyIsThere
        } else if ends || self.tries >= TRIES {
            Left::DidntWork
        } else {
            return None;
        };
        (self.left.replace(why) != Some(why)).then_some(why)
    }

    /// Nothing of a viewer is in the field any more, and the screen shows that. Or Windows has made the field anew.
    pub fn empty(&mut self) {
        (self.typed, self.emptied, self.moved, self.left_over, self.round, self.tabs, self.tries, self.left) = (None, false, None, false, false, 0, 0, None);
        (self.theirs, self.before) = (None, None);
    }

    /// The input is over, but the desktop is still there: puts Caps Lock back.
    pub fn rest(&mut self, now: &Now) -> Vec<Event> {
        if self.open != 0 && now.prompt == Some(self.open) && !self.dropping { vec![] } else { self.caps_back(now) }
    }

    fn caps_is_on(&self, now: &Now) -> bool {
        self.pressed.filter(|(t, _)| now.at.saturating_sub(*t) < SETTLE).map_or(now.caps, |(_, on)| on)
    }

    fn press_caps(&mut self, now: &Now, on: bool) -> Vec<Event> {
        self.pressed = Some((now.at, on));
        hid_to_key(HID_CAPSLOCK).map(|k| [Event::Key(k, true), Event::Key(k, false)]).into_iter().flatten().collect()
    }

    fn caps_off(&mut self, now: &Now) -> Vec<Event> {
        if !self.caps_is_on(now) {
            return vec![];
        }
        self.caps = true;
        self.press_caps(now, false)
    }

    fn caps_back(&mut self, now: &Now) -> Vec<Event> {
        // On already: somebody at the PC did it.
        if !std::mem::take(&mut self.caps) || self.caps_is_on(now) { vec![] } else { self.press_caps(now, true) }
    }

    /// The windows of an accessibility menu that the last input opened, to be closed: it keeps the picture and all
    /// further input away. One that was there before is someone's at the PC. Once for each input.
    pub fn menu(&mut self, look: &Look, at: Tick) -> Vec<u64> {
        let Some((_, clock)) = self.last.filter(|(t, _)| at.saturating_sub(*t) <= MENU) else { return vec![] };
        let all: Vec<u64> = look.windows.iter().filter(|(w, p)| *p == Some(Program::AccessibilityMenu) && w.began > clock).map(|(w, _)| w.id).collect();
        if !all.is_empty() {
            self.last = None;
        }
        all
    }
}

/// Empties the field that has the focus.
const EMPTY: &[(u16, bool)] = &[(END, true), (END, false), (0xE1, true), (HOME, true), (HOME, false), (0xE1, false), (BACKSPACE, true), (BACKSPACE, false)];

fn keys(all: &[(u16, bool)]) -> Vec<Event> {
    all.iter().filter_map(|(usage, down)| Some(Event::Key(hid_to_key(*usage)?, *down))).collect()
}

/// Whether this key writes into a field, or takes something out of it. Everything else can lead away from it.
fn text(usage: u16) -> bool {
    !ENTER.contains(&usage) && !matches!(usage, ESCAPE | TAB | 0x3A..=0x52 | 0x65..=0x84) || usage == 0x4C
}

/// Windows took only these events of a list: what ends the keys and buttons that are down after them.
pub fn undo(taken: &[Event]) -> Vec<Event> {
    let mut down = vec![];
    for e in taken {
        match *e {
            Event::Key(k, true) => down.push(Event::Key(k, false)),
            Event::Button(b, true) => down.push(Event::Button(b, false)),
            Event::Key(_, false) | Event::Button(_, false) => down.retain(|d| d != e),
            Event::Move(..) | Event::Wheel(_) => {}
        }
    }
    down.reverse();
    down
}

/// The keypad's digits don't depend on Num Lock here: as keys of their own.
fn key(usage: u16) -> Option<KeyCode> {
    let vk = |vk| Some(KeyCode::Vk { vk, extended: false });
    match usage {
        0x59..=0x61 => vk(0x61 + usage - 0x59),
        0x62 => vk(0x60),
        0x63 => vk(0x6E),
        _ => hid_to_key(usage),
    }
}

#[cfg(test)]
mod tests {
    use super::super::helper::Window;
    use super::super::wire::key_allowed;
    use super::*;

    const T: Tick = 100_000;
    const A: Input = Input::KeyPress { usage: 0x04, modifiers: 0 };
    const ENTER_KEY: Input = Input::KeyPress { usage: 0x28, modifiers: 0 };

    fn hands() -> Hands {
        let mut h = Hands::default();
        h.open(7);
        h
    }
    fn now(at: Tick) -> Now {
        Now { at, prompt: Some(7), program: Some((70, 1)), began: 0, lock: true, hits: true, line: true, caps: false }
    }
    fn press(usage: u16) -> Vec<Event> {
        let k = hid_to_key(usage).unwrap();
        vec![Event::Key(k, true), Event::Key(k, false)]
    }
    fn send(h: &mut Hands, input: Input, now: Now) -> Do {
        h.input(7, now.at, input, &now, 0, |_| false)
    }

    #[test]
    fn only_the_window_that_the_viewer_saw_gets_it() {
        for (what, prompt, open, n) in [
            ("another number", 8, 7, now(T)),
            ("another window is in front", 7, 7, Now { prompt: Some(8), ..now(T) }),
            ("none is", 7, 7, Now { prompt: None, ..now(T) }),
            ("the service doesn't allow it", 7, 0, now(T)),
            ("no number", 0, 0, Now { prompt: Some(0), ..now(T) }),
            ("too late", 7, 7, now(T + LATE + 1)),
            ("nobody at the PC can see who types", 7, 7, Now { line: false, ..now(T) }),
        ] {
            let mut h = hands();
            h.open(open);
            assert_eq!(h.input(prompt, T, A, &n, 0, |_| false), Do::Drop, "{what}");
            h.open(7);
            assert_eq!(send(&mut h, A, now(T)), Do::Nothing, "{what}: nothing behind a missing letter");
            h.seen();
            assert_eq!(send(&mut h, A, now(T)), Do::Send(press(0x04)), "{what}");
        }
        assert_eq!(send(&mut hands(), Input::SecureAttention, now(T)), Do::Drop);
    }

    #[test]
    fn nothing_goes_out_without_the_line_on_the_screen() {
        let unnamed = Now { line: false, ..now(T) };
        let at = |i| send(&mut hands(), i, unnamed);
        for i in [A, Input::Pointer { x: 1, y: 2 }, Input::Click { x: 1, y: 2, button: Button::Left }, Input::Wheel { x: 1, y: 2, dy: 120 }] {
            assert_eq!(at(i), Do::Drop, "{i:?}");
        }
    }

    #[test]
    fn a_click_needs_the_window_under_the_pointer() {
        let miss = Now { hits: false, ..now(T) };
        let click = Input::Click { x: 1, y: 2, button: Button::Right };
        for i in [click, Input::Wheel { x: 1, y: 2, dy: -120 }] {
            assert_eq!(send(&mut hands(), i, miss), Do::Drop);
        }
        assert_eq!(send(&mut hands(), Input::Pointer { x: 1, y: 2 }, miss), Do::Send(vec![Event::Move(1, 2)]));
        assert_eq!(send(&mut hands(), click, now(T)), Do::Send(vec![Event::Move(1, 2), Event::Button(Button::Right, true), Event::Button(Button::Right, false)]));
        assert_eq!(send(&mut hands(), Input::Wheel { x: 1, y: 2, dy: -120 }, now(T)), Do::Send(vec![Event::Move(1, 2), Event::Wheel(-120)]));
    }

    #[test]
    fn a_key_goes_out_with_its_modifiers_and_nothing_stays_down() {
        for usage in (0..=0xFF).filter(|u| key_allowed(*u)) {
            for modifiers in 0..16 {
                let Do::Send(all) = send(&mut hands(), Input::KeyPress { usage, modifiers }, now(T)) else { panic!("{usage:#x}") };
                let mut down = vec![];
                for e in &all {
                    match e {
                        Event::Key(k, true) => down.push(*k),
                        Event::Key(k, false) => assert_eq!(down.pop(), Some(*k), "{usage:#x} {modifiers}"),
                        e => panic!("{e:?}"),
                    }
                }
                assert!(down.is_empty());
                // AltGr never goes alone.
                let held = if modifiers & MOD_ALTGR != 0 { modifiers | MOD_CTRL } else { modifiers };
                assert_eq!(all.len(), 2 + 2 * held.count_ones() as usize);
                for never in [0xE3, 0xE7, 0x46, 0x47, 0x53, 0x39, 0x65] {
                    assert!(hid_to_key(never).is_none_or(|k| !all.contains(&Event::Key(k, true))), "{usage:#x}");
                }
            }
        }
        // Digits, whatever Num Lock says.
        assert_eq!([0x59, 0x61, 0x62, 0x63].map(|u| key(u).unwrap()), [0x61, 0x69, 0x60, 0x6E].map(|vk| KeyCode::Vk { vk, extended: false }));
    }

    #[test]
    fn modifiers_from_before_are_released_for_each_window() {
        let mut h = hands();
        let alt = |u| u == 0xE2 || u == 0xE3;
        let up = |u| Event::Key(hid_to_key(u).unwrap(), false);
        let first = [vec![up(0xE2), up(0xE3)], press(0x04)].concat();
        assert_eq!(h.input(7, T, A, &now(T), 0, alt), Do::Send(first.clone()));
        assert_eq!(h.input(7, T, A, &now(T), 0, alt), Do::Send(press(0x04)), "someone at the PC may press them again");
        h.open(8);
        assert_eq!(h.input(8, T, A, &Now { prompt: Some(8), ..now(T) }, 0, alt), Do::Send(first));
    }

    #[test]
    fn caps_lock_is_off_while_typing_and_back_before_enter() {
        let caps = || press(HID_CAPSLOCK);
        let on = |t| Now { caps: true, ..now(t) };
        let mut h = hands();
        assert_eq!(send(&mut h, A, on(T)), Do::Send([caps(), press(0x04)].concat()));
        // Windows still gives the old state, and later the new one.
        assert_eq!(send(&mut h, A, on(T + SETTLE - 1)), Do::Send(press(0x04)));
        assert_eq!(send(&mut h, A, now(T + SETTLE)), Do::Send(press(0x04)));
        assert_eq!(send(&mut h, ENTER_KEY, now(T + SETTLE)), Do::Send([caps(), press(0x28)].concat()));
        // A wrong password: again.
        assert_eq!(send(&mut h, A, now(T + SETTLE + 1)), Do::Send([caps(), press(0x04)].concat()));
        // The window goes: back once.
        assert_eq!(h.rest(&now(T + 9000)), []);
        assert_eq!(h.rest(&Now { prompt: None, ..now(T + 9000) }), caps());
        assert_eq!(h.rest(&Now { prompt: None, ..now(T + 9999) }), []);
        // Off all the time: never touched. Switched on at the PC meanwhile: it stays on.
        let mut h = hands();
        for i in [A, ENTER_KEY] {
            assert_eq!(send(&mut h, i, now(T)).clone(), Do::Send(press(if i == A { 0x04 } else { 0x28 })));
        }
        send(&mut h, A, on(T));
        assert_eq!(send(&mut h, ENTER_KEY, on(T + SETTLE)), Do::Send(press(0x28)));
        // After a drop the person has to look again: until then the key is as it was.
        send(&mut h, A, on(T + 5000));
        h.input(9, T + 6000, A, &now(T + 6000), 0, |_| false);
        assert_eq!(h.rest(&now(T + 6000)), caps());
    }

    #[test]
    fn what_was_typed_is_cleared_in_its_own_window() {
        let shift = |down| Event::Key(hid_to_key(0xE1).unwrap(), down);
        let cleared = || [press(END), vec![shift(true)], press(HOME), vec![shift(false)], press(BACKSPACE)].concat();
        let with = |usage, modifiers| Input::KeyPress { usage, modifiers };
        let key = |usage| with(usage, 0);
        let click = Input::Click { x: 1, y: 2, button: Button::Left };
        let (right, menu) = (Input::Click { x: 1, y: 2, button: Button::Right }, Input::KeyPress { usage: F10, modifiers: MOD_SHIFT });
        let up = |_| false;
        let typed = |inputs: &[Input]| {
            let mut h = hands();
            inputs.iter().for_each(|i| drop(send(&mut h, *i, now(T))));
            h
        };
        let clear = |h: &mut Hands, now: &Now| {
            let events = h.clear(now, up);
            h.cleared(true, true);
            events
        };
        let mut h = typed(&[A]);
        assert_eq!(clear(&mut h, &now(T)), cleared());
        assert_eq!((h.more_to_clear(), clear(&mut h, &now(T)), h.left(T, true)), (false, vec![], None), "once");
        for (what, inputs, program, more) in [
            ("nothing was typed", vec![click, key(TAB)], Some((70, 1)), false),
            ("Enter took it", vec![A, ENTER_KEY], Some((70, 1)), false),
            ("another program", vec![A], Some((71, 1)), false),
            ("one with the same number, later", vec![A], Some((70, 2)), false),
            ("the desktop, or something above it", vec![A], None, true),
        ] {
            let mut h = typed(&inputs);
            assert_eq!((clear(&mut h, &Now { program, ..now(T) }), h.more_to_clear()), (vec![], more), "{what}");
            // Its window has another number after that.
            assert_eq!(clear(&mut h, &Now { prompt: Some(8), ..now(T) }), if more { cleared() } else { vec![] }, "{what}");
        }
        // The focus can be elsewhere: on the eye, on another field, on another account.
        for (what, inputs, away) in [
            ("Tab", vec![A, key(TAB)], true),
            ("a click", vec![A, click], true),
            ("an arrow", vec![A, key(0x51)], true),
            ("and typed on there", vec![A, key(TAB), A], true),
            ("Enter on the eye", vec![A, key(TAB), ENTER_KEY], true),
            ("Alt and a letter", vec![A, Input::KeyPress { usage: 0x05, modifiers: MOD_ALT }], true),
            ("Ctrl and Tab", vec![A, Input::KeyPress { usage: TAB, modifiers: MOD_CTRL }], true),
            ("after Tab and Enter", vec![A, key(TAB), ENTER_KEY, A], true),
            ("other letters", vec![A, Input::KeyPress { usage: 0x05, modifiers: MOD_ALTGR | MOD_SHIFT }], false),
            // An "@" on a German keyboard.
            ("a letter with AltGr", vec![with(0x14, MOD_ALTGR)], false),
            ("and an Enter behind it", vec![with(0x14, MOD_ALTGR), ENTER_KEY, A], false),
            // These send nothing off, so the letters are still there.
            ("AltGr and Enter", vec![A, with(0x28, MOD_ALTGR)], true),
            ("AltGr and the other Enter", vec![A, with(0x58, MOD_ALTGR | MOD_SHIFT)], true),
            ("Ctrl and Enter", vec![A, with(0x28, MOD_CTRL)], true),
            ("Alt and Enter", vec![A, with(0x28, MOD_ALT)], true),
            ("Shift and Enter", vec![A, with(0x28, MOD_SHIFT)], false),
            ("Shift and the other Enter", vec![A, with(0x58, MOD_SHIFT)], false),
            ("AltGr and Space", vec![A, with(SPACE, MOD_ALTGR)], true),
            ("Space alone, or with Shift", vec![A, key(SPACE), with(SPACE, MOD_SHIFT)], false),
            ("AltGr and Tab", vec![A, with(TAB, MOD_ALTGR)], true),
            ("AltGr and Home", vec![A, with(HOME, MOD_ALTGR)], true),
            ("AltGr and End", vec![A, with(END, MOD_ALTGR)], true),
            ("in the field", vec![A, key(HOME), A, key(END), key(BACKSPACE), key(0x4C)], false),
            ("before it was typed", vec![key(TAB), click, A], false),
            ("after an Enter in the field", vec![key(TAB), A, ENTER_KEY, A], false),
            // Something can have been pasted, where the keys were before or anywhere else.
            ("the menu of the field", vec![right], true),
            ("the menu by its keys", vec![menu], true),
            ("after the menu, with letters", vec![right, A], true),
        ] {
            let mut h = typed(&inputs);
            assert_eq!(clear(&mut h, &now(T)), if away { [cleared(), press(ESCAPE)].concat() } else { cleared() }, "{what}");
            assert_eq!(h.more_to_clear(), away, "{what}");
            assert_eq!((clear(&mut h, &now(T)).is_empty(), h.more_to_clear()), (!away, false), "{what}");
        }
        // Escape was enough: the prompt has gone.
        let mut h = typed(&[A, click]);
        clear(&mut h, &now(T));
        assert_eq!(clear(&mut h, &Now { program: None, ..now(T) }), []);
        assert_eq!((clear(&mut h, &Now { program: Some((71, 1)), ..now(T) }), h.more_to_clear()), (vec![], false));
        // Another viewer types before the round: its letters have to be cleared from the start again.
        let mut h = typed(&[A, click]);
        clear(&mut h, &now(T));
        send(&mut h, A, now(T));
        assert_eq!(clear(&mut h, &now(T)), [cleared(), press(ESCAPE)].concat());
        // Also after the service has taken the window away, after a drop, and with a key held at the PC.
        let mut h = typed(&[A]);
        h.open(0);
        assert_eq!(send(&mut h, A, now(T)), Do::Drop);
        assert_eq!(h.clear(&now(T), |u| u == 0xE1), [vec![shift(false)], cleared()].concat());
        // Caps Lock comes back too, wherever the field is.
        for (program, first) in [(Some((70, 1)), cleared()), (Some((71, 1)), vec![])] {
            let mut h = hands();
            send(&mut h, A, Now { caps: true, ..now(T) });
            assert_eq!(h.clear(&Now { program, ..now(T + SETTLE) }, up), [first, press(HID_CAPSLOCK)].concat());
        }
    }

    /// A person answers a prompt, and nobody else. The keys that clear its field never say yes, and no only if letters can be
    /// anywhere among its buttons: those of a viewer, or of somebody at the PC who has left it for a minute.
    #[test]
    fn clearing_says_yes_to_no_prompt_and_no_only_for_letters_that_can_be_anywhere() {
        let at = |t| Now { lock: false, began: 1, ..now(t) };
        let shift = |down| Event::Key(hid_to_key(0xE1).unwrap(), down);
        let field = [press(END), vec![shift(true)], press(HOME), vec![shift(false)], press(BACKSPACE)].concat();
        let no = [field.clone(), press(ESCAPE)].concat();
        let key = |usage| Input::KeyPress { usage, modifiers: 0 };
        let (tab, click) = (key(TAB), Input::Click { x: 1, y: 2, button: Button::Left });
        let here = |h: &mut Hands| h.pressed_here(T, Some((70, 1)));
        let nothing = |_: &mut Hands| {};
        type There = fn(&mut Hands);
        let there: There = here;
        let nobody: There = nothing;
        for (what, inputs, then, keys, again) in [
            ("nobody has touched it", vec![], nobody, vec![], false),
            ("a viewer went from button to button", vec![tab, click, key(0x4F)], nobody, vec![], false),
            ("letters in the field", vec![A], nobody, field.clone(), false),
            ("sent off", vec![A, ENTER_KEY], nobody, vec![], false),
            ("letters, and then Tab", vec![A, tab], nobody, no.clone(), true),
            ("letters, and then a click", vec![A, click], nobody, no.clone(), true),
            ("letters, and then the short way to a button", vec![A, Input::KeyPress { usage: 0x1C, modifiers: MOD_ALT }], nobody, no.clone(), true),
            ("the menu of the field", vec![Input::Click { x: 1, y: 2, button: Button::Right }, click], nobody, no.clone(), true),
            ("the menu by its keys", vec![Input::KeyPress { usage: F10, modifiers: MOD_SHIFT }], nobody, no.clone(), true),
            // They can have gone on from the password to the name, or to the eye.
            ("somebody at the PC types, and leaves it", vec![], there, no.clone(), true),
            ("they go on where a viewer has typed", vec![A], there, no.clone(), true),
            // Where the viewer left the focus, nobody knows. It can be a button, and their letters in no field at all.
            ("they go on where a viewer has pressed Tab", vec![tab], there, no.clone(), true),
        ] {
            let mut h = hands();
            inputs.iter().for_each(|i| assert!(matches!(send(&mut h, *i, at(T)), Do::Send(_)), "{what}"));
            then(&mut h);
            let mut clear = |t| {
                let e = h.clear(&at(t), |_| false);
                h.cleared(true, false);
                e
            };
            if then as usize == there as usize {
                assert_eq!(clear(T + THEIRS - 1), [], "{what}: not under their hands");
            }
            assert_eq!(clear(T + THEIRS), keys, "{what}");
            // Until it has gone. Never the round, whose Tabs lead to Yes.
            assert_eq!(clear(T + THEIRS), if again { keys } else { vec![] }, "{what}");
        }
        // What an earlier helper left: nobody knows where the focus is. Also there not under anybody's hands.
        let mut h = hands();
        h.left_over(T);
        assert_eq!((h.clear(&at(T + THEIRS - 1), |_| false), h.more_to_clear()), (vec![], true));
        assert_eq!(h.clear(&at(T + THEIRS), |_| false), no);
        // What nobody watched. From before the prompt it can't be in there, and from its first moments it isn't worth a no.
        for (last, keys, waits) in [(T - 1, vec![], false), (T + COMES_UP, field.clone(), false), (T + COMES_UP + 1, no.clone(), true)] {
            let mut h = hands();
            h.nobody_watched(last);
            let n = |t| Now { began: T, ..at(t) };
            assert_eq!(h.clear(&n(last + NEXT_KEY), |_| false), if waits { vec![] } else { keys.clone() }, "{last}");
            if waits {
                assert_eq!(h.clear(&n(last + THEIRS), |_| false), keys, "{last}");
            }
        }
    }

    /// A viewer goes to a button, and somebody at the PC types. The viewer's next letter says nothing about where theirs are.
    #[test]
    fn letters_of_a_viewer_dont_hide_where_somebody_at_the_pc_has_typed() {
        const P: Option<Process> = Some((70, 1));
        let tab = Input::KeyPress { usage: TAB, modifiers: 0 };
        for lock in [true, false] {
            let at = |t| Now { lock, ..now(t) };
            // Its Enter can only have pressed that button, so nobody's letters are gone.
            let mut h = hands();
            send(&mut h, tab, at(T));
            h.pressed_here(T, P);
            for i in [A, ENTER_KEY] {
                send(&mut h, i, at(T));
            }
            assert_eq!((h.clear(&at(T + THEIRS - 1), |_| false), h.more_to_clear()), (vec![], true), "{lock}");
            assert_eq!(h.clear(&at(T + THEIRS), |_| false), [keys(EMPTY), press(ESCAPE)].concat(), "{lock}");
            // Alone, it types where the keys are, wherever that is. The same after a prompt that has gone, whoever used that.
            for before in [P, Some((69, 1))] {
                let mut h = hands();
                send(&mut h, tab, Now { program: before, ..at(T) });
                if before != P {
                    h.pressed_here(T, before);
                }
                send(&mut h, A, at(T));
                assert_eq!(h.clear(&at(T + THEIRS), |_| false), keys(EMPTY), "{lock} {before:?}");
            }
            // Nor does a Tab in a program that has gone count for what somebody types in this one, until they leave it.
            let mut h = hands();
            send(&mut h, tab, Now { program: Some((69, 1)), ..at(T) });
            h.pressed_here(T, P);
            for i in [A, ENTER_KEY] {
                send(&mut h, i, at(T));
            }
            assert!(!h.clear(&at(T), |_| false).is_empty(), "{lock}: sent off with that Enter");
        }
    }

    /// Only plain Enter lets us assume the field is empty. AltGr also sends Ctrl and Alt.
    #[test]
    fn an_enter_with_a_modifier_takes_nobodys_letters() {
        const P: Option<Process> = Some((70, 1));
        for lock in [true, false] {
            let at = |t| Now { lock, ..now(t) };
            for usage in ENTER {
                for modifiers in 1..16 {
                    let enter = Input::KeyPress { usage, modifiers };
                    let mut h = hands();
                    for i in [A, enter] {
                        send(&mut h, i, at(T));
                    }
                    let moved = modifiers != MOD_SHIFT;
                    assert_eq!((h.typed, h.moved), (P, P.filter(|_| moved)), "{lock} {usage:#x} {modifiers}");
                    assert!(!h.clear(&at(T), |_| false).is_empty());
                    // Somebody at the PC is typing: the next viewer still waits.
                    let mut h = hands();
                    h.pressed_here(T, P);
                    send(&mut h, enter, at(T));
                    assert_eq!((h.clear(&at(T + THEIRS - 1), |_| false), h.more_to_clear()), (vec![], true), "{lock} {usage:#x} {modifiers}");
                }
            }
            // Nor does it count as a way from the field that Shift+Tab leads back.
            let mut h = hands();
            for modifiers in [0, MOD_ALTGR, MOD_ALTGR | MOD_SHIFT, MOD_CTRL] {
                send(&mut h, Input::KeyPress { usage: TAB, modifiers }, at(T));
            }
            assert_eq!(h.tabs, 1, "{lock}");
        }
    }

    /// They type a password at a prompt and go on to the eye. A viewer's Enter then only shows it: the next viewer mustn't see that.
    #[test]
    fn an_enter_of_a_viewer_doesnt_hide_that_somebody_at_the_pc_has_typed() {
        const P: Option<Process> = Some((70, 1));
        let refused = [keys(EMPTY), press(ESCAPE)].concat();
        for lock in [true, false] {
            let at = |t| Now { lock, began: T, ..now(t) };
            for inputs in [vec![ENTER_KEY], vec![ENTER_KEY, A], vec![A, ENTER_KEY], vec![A, ENTER_KEY, A]] {
                let mut h = hands();
                h.pressed_here(T, P);
                inputs.iter().for_each(|i| drop(send(&mut h, *i, at(T))));
                // The viewer goes. Nobody waits for that minute.
                assert_eq!(h.clear(&at(T), |_| false), refused, "{lock} {inputs:?}");
                h.cleared(true, lock);
                assert!(h.more_to_clear(), "{lock} {inputs:?}");
                let events = h.clear(&at(T), |_| false);
                h.cleared(true, lock);
                if lock {
                    assert!(events.contains(&Event::Key(hid_to_key(TAB).unwrap(), true)) && !h.more_to_clear(), "{inputs:?}: the round");
                } else {
                    assert_eq!((events, h.more_to_clear()), (refused.clone(), true), "{inputs:?}: until it has gone");
                }
            }
        }
        // What only brought the prompt up still isn't worth a no, also with a viewer's keys behind it.
        let at = |t| Now { lock: false, began: T, ..now(t) };
        for inputs in [vec![], vec![ENTER_KEY], vec![A], vec![A, ENTER_KEY, A]] {
            let mut h = hands();
            h.nobody_watched(T + COMES_UP);
            assert_eq!(h.clear(&at(T + COMES_UP + NEXT_KEY), |_| false), keys(EMPTY));
            assert_eq!(h.theirs, Some(Theirs::AtFirst((70, 1))));
            // Windows didn't take those.
            h.cleared(false, false);
            inputs.iter().for_each(|i| drop(send(&mut h, *i, at(T + 9000))));
            assert_eq!(h.clear(&at(T + 9000), |_| false), keys(EMPTY), "{inputs:?}");
            h.cleared(true, false);
            assert!(!h.more_to_clear(), "{inputs:?}");
        }
        // They go on after those first moments, and a viewer's Enter comes before it was looked at.
        let mut h = hands();
        h.nobody_watched(T + 2500);
        assert_eq!(h.clear(&at(T + 2600), |_| false), []);
        h.pressed_here(T + 2650, P);
        send(&mut h, ENTER_KEY, at(T + 2700));
        assert_eq!(h.clear(&at(T + 2500 + NEXT_KEY), |_| false), refused);
    }

    /// Somebody pressed something while no window was in front, and it was cleared on the lock screen. Then the PC is unlocked, and
    /// a prompt is there: the round of the lock screen isn't for that one.
    #[test]
    fn a_prompt_never_gets_the_round_of_the_lock_screen() {
        for (what, program) in [("another program", (71, 1)), ("whatever says so", (70, 1))] {
            let mut h = hands();
            h.pressed_here(T, None);
            assert_eq!(h.clear(&now(T + THEIRS), |_| false), [keys(EMPTY), press(ESCAPE)].concat());
            h.cleared(true, true);
            assert!(h.round && h.more_to_clear());
            let events = h.clear(&Now { program: Some(program), lock: false, ..now(T + THEIRS) }, |_| false);
            assert!(!events.contains(&Event::Key(hid_to_key(TAB).unwrap(), true)), "{what}");
            assert_eq!(events.is_empty(), program.0 == 71, "{what}: what was pressed belongs to the lock screen now");
        }
    }

    /// Windows shows the next prompt as soon as the first one is answered.
    #[test]
    fn the_next_prompt_gets_nothing_of_the_one_before() {
        let first = Now { lock: false, ..now(T) };
        let next = Now { prompt: Some(8), program: Some((71, 1)), ..first };
        let yes = Input::KeyPress { usage: 0x1C, modifiers: MOD_ALT };
        // On its way as the first one goes: by the number of the first, which the service still has, or has not any more.
        for open in [7, 8] {
            let mut h = hands();
            h.open(open);
            assert_eq!(h.input(7, T, yes, &next, 0, |_| false), Do::Drop, "{open}");
            h.open(8);
            for i in [yes, ENTER_KEY, A] {
                assert_eq!(h.input(8, T, i, &next, 0, |_| false), Do::Nothing, "nothing behind it either");
            }
        }
        // A key that is still held from the first one doesn't make a "y" the answer to the next.
        let mut h = hands();
        send(&mut h, yes, first);
        h.open(8);
        let Do::Send(e) = h.input(8, T, Input::KeyPress { usage: 0x1C, modifiers: 0 }, &next, 0, |u| u == 0xE2) else { panic!() };
        assert_eq!(e, [vec![Event::Key(hid_to_key(0xE2).unwrap(), false)], press(0x1C)].concat());
        // Letters in the first one, and the focus anywhere: the no for it doesn't go to the next.
        let mut h = hands();
        for i in [A, Input::KeyPress { usage: TAB, modifiers: 0 }] {
            send(&mut h, i, first);
        }
        assert!(!h.clear(&first, |_| false).is_empty());
        h.cleared(true, false);
        assert_eq!((h.clear(&next, |_| false), h.more_to_clear()), (vec![], false));
    }

    /// A lock screen, as far as the keys for clearing matter: the field is 0, and the eye is there only while it has text.
    struct Screen {
        /// The places without the eye, and where that is.
        stops: usize,
        eye: usize,
        focus: usize,
        text: usize,
        shift: bool,
        all: bool,
    }

    impl Screen {
        fn places(&self) -> Vec<usize> {
            // The eye is place 99.
            let mut p: Vec<usize> = (0..self.stops).collect();
            if self.text > 0 {
                p.insert(self.eye, 99);
            }
            p
        }
        fn take(&mut self, events: &[Event]) {
            for e in events {
                let Event::Key(k, down) = *e else { panic!("{e:?}") };
                let is = |usage| hid_to_key(usage) == Some(k);
                if is(0xE1) {
                    self.shift = down;
                } else if down && is(TAB) {
                    let p = self.places();
                    let at = p.iter().position(|x| *x == self.focus).unwrap();
                    self.focus = p[(at + if self.shift { p.len() - 1 } else { 1 }) % p.len()];
                    self.all = false;
                } else if down && self.focus == 0 {
                    if is(HOME) {
                        self.all = self.shift;
                    } else if is(BACKSPACE) && self.all {
                        self.text = 0;
                    } else if is(4) {
                        self.text += 1;
                    }
                }
            }
        }
    }

    #[test]
    fn afterwards_the_field_is_empty_and_has_the_focus() {
        let tab = |back: bool| Input::KeyPress { usage: TAB, modifiers: if back { MOD_SHIFT } else { 0 } };
        for stops in 2..=STOPS {
            for eye in [1, stops] {
                for own in -9i32..=9 {
                    let mut h = hands();
                    let mut s = Screen { stops, eye, focus: 0, text: 0, shift: false, all: false };
                    for i in [A, A].into_iter().chain(vec![tab(own < 0); own.unsigned_abs() as usize]) {
                        let Do::Send(e) = send(&mut h, i, now(T)) else { panic!() };
                        s.take(&e);
                    }
                    while h.more_to_clear() {
                        let events = h.clear(&now(T), |_| false);
                        s.take(&events);
                        h.cleared(true, true);
                    }
                    assert_eq!(s.text, 0, "{own} of {stops}, eye {eye}");
                    // After more than one lap it can end beside the field.
                    assert!(s.focus == 0 || own.unsigned_abs() as usize > stops, "{own} of {stops}, eye {eye}");
                    // Somebody at the PC was in the field, or anywhere: then it is empty at least.
                    let focus = own.unsigned_abs() as usize % stops;
                    let mut s = Screen { stops, eye, focus, text: 5, shift: false, all: false };
                    let mut h = hands();
                    send(&mut h, A, now(T));
                    h.pressed_here(T, Some((70, 1)));
                    while h.more_to_clear() {
                        let events = h.clear(&now(T + THEIRS), |_| false);
                        s.take(&events);
                        h.cleared(true, true);
                    }
                    assert_eq!(s.text, 0, "{own} of {stops}, eye {eye}");
                    assert!(focus != 0 || s.focus == 0, "{own} of {stops}, eye {eye}");
                }
            }
        }
    }

    /// Whatever has the focus, no button is pressed, and it doesn't wait for the focus to be anywhere.
    #[test]
    fn clearing_presses_nothing_and_ends() {
        let click = Input::Click { x: 1, y: 2, button: Button::Left };
        let tab = Input::KeyPress { usage: TAB, modifiers: 0 };
        let allowed = [END, HOME, BACKSPACE, TAB, ESCAPE, 0xE1].map(|u| hid_to_key(u).unwrap());
        // How many of 100 looks try it, and whether that is the end of it.
        for (inputs, lock, taken, tries, done) in [
            (vec![A], true, true, 1, true),
            (vec![A], false, true, 1, true),
            (vec![A, click], true, true, 2, true),
            (vec![A, tab, A], true, true, 2, true),
            // A prompt that Escape doesn't close, for example another page of it. It never gets the round.
            (vec![A, tab, A], false, true, TRIES + 4, false),
            // Windows takes nothing.
            (vec![A], true, false, TRIES + 4, false),
        ] {
            let what = format!("{inputs:?} {lock} {taken}");
            let mut h = hands();
            inputs.iter().for_each(|i| drop(send(&mut h, *i, now(T))));
            let (mut tried, mut left) = (0, vec![]);
            for _ in 0..100 {
                let events = h.clear(&now(T), |_| false);
                assert!(events.iter().all(|e| matches!(e, Event::Key(k, _) if allowed.contains(k))), "{events:?}");
                assert!(lock || !events.contains(&Event::Key(hid_to_key(TAB).unwrap(), true)), "only Escape for a prompt");
                tried += u32::from(!events.is_empty());
                h.cleared(taken, lock);
                left.extend(h.left(T, false));
            }
            assert_eq!((tried, !h.more_to_clear()), (tries, done), "{what}");
            assert_eq!(left, if done { vec![] } else { vec![Left::DidntWork] }, "{what}");
            // The prompt goes at last.
            h.clear(&Now { program: Some((71, 1)), ..now(T) }, |_| false);
            assert_eq!((h.more_to_clear(), h.left(T, true)), (false, None), "{what}");
        }
    }

    #[test]
    fn letters_of_somebody_at_the_pc_stay() {
        let clear = |h: &mut Hands, at| {
            let events = h.clear(&now(at), |_| false);
            h.cleared(true, true);
            events
        };
        // Before the viewer's first letter, between, after the last one, and between two steps.
        for when in 0..4 {
            let mut h = hands();
            for n in 0..3 {
                if when == n {
                    h.pressed_here(T, Some((70, 1)));
                }
                if n < 2 {
                    send(&mut h, A, now(T));
                }
            }
            if when == 3 {
                send(&mut h, Input::KeyPress { usage: TAB, modifiers: 0 }, now(T));
                assert_ne!(clear(&mut h, T), []);
                h.pressed_here(T, Some((70, 1)));
            }
            // The next viewer has to wait. As long as somebody goes on, and a minute more.
            assert_eq!((clear(&mut h, T), h.more_to_clear()), (vec![], true), "{when}");
            assert_eq!((h.left(T, false), h.left(T, true)), (Some(Left::SomebodyIsThere), None), "{when}: once");
            h.pressed_here(T + THEIRS, Some((70, 1)));
            assert_eq!((clear(&mut h, T + 2 * THEIRS - 1), h.more_to_clear()), (vec![], true), "{when}");
            // Then nobody is typing any more. They may have left the field, so it goes round.
            assert_ne!(clear(&mut h, T + 2 * THEIRS), [], "{when}");
            assert!(h.round || when == 3);
            clear(&mut h, T + 2 * THEIRS);
            assert_eq!((h.more_to_clear(), h.left(T + 2 * THEIRS, true)), (false, None), "{when}");
        }
        // Caps Lock comes back all the same.
        let mut h = hands();
        send(&mut h, A, Now { caps: true, ..now(T) });
        h.pressed_here(T + SETTLE, Some((70, 1)));
        assert_eq!(clear(&mut h, T + SETTLE), press(HID_CAPSLOCK));
        // Sent off with the viewer's Enter: those letters are gone.
        let mut h = hands();
        h.pressed_here(T, Some((70, 1)));
        for i in [A, ENTER_KEY, A] {
            send(&mut h, i, now(T));
        }
        // Or it only pressed the eye that they had gone on to. So nobody waits, but it goes round.
        assert_eq!((clear(&mut h, T), h.more_to_clear()), ([keys(EMPTY), press(ESCAPE)].concat(), true));
        assert_ne!(clear(&mut h, T), []);
        assert!(!h.more_to_clear());
    }

    #[test]
    fn keys_that_clear_count_only_once_the_field_was_drawn_again() {
        let cleared = || {
            let mut h = hands();
            send(&mut h, A, now(T));
            assert_eq!(h.clear(&now(T), |_| false), keys(EMPTY));
            h.cleared(true, true);
            assert_eq!((h.more_to_clear(), h.left(T, true)), (false, None));
            h
        };
        // Until then somebody at the PC can type something of their own there.
        let mut h = cleared();
        h.pressed_here(T + 100, Some((70, 1)));
        assert_eq!((h.clear(&now(T + 100), |_| false), h.more_to_clear()), (vec![], true));
        assert_ne!(h.clear(&now(T + 100 + THEIRS), |_| false), []);
        // After it too: the next viewer could look at theirs.
        let mut h = cleared();
        h.empty();
        h.pressed_here(T + 1000, Some((70, 1)));
        assert_eq!((h.clear(&now(T + 1000), |_| false), h.more_to_clear()), (vec![], true));
        assert_eq!(h.left(T + 1000, true), None, "no computer has typed anything");
    }

    #[test]
    fn the_next_viewer_waits_for_somebody_at_the_pc_also_if_no_viewer_has_typed() {
        const P: Option<Process> = Some((70, 1));
        // What one step gives, and whether something can still be there after it.
        let step = |h: &mut Hands, at, lock| {
            let events = h.clear(&Now { lock, ..now(at) }, |_| false);
            h.cleared(true, lock);
            (!events.is_empty(), events.contains(&Event::Key(hid_to_key(ESCAPE).unwrap(), true)), h.more_to_clear())
        };
        for lock in [true, false] {
            let mut h = hands();
            h.pressed_here(T, P);
            assert_eq!(step(&mut h, T + THEIRS - 1, lock), (false, false, true), "{lock}");
            // What they left there goes, on the lock screen from the whole of it. A prompt is refused, until it has gone.
            assert_eq!(step(&mut h, T + THEIRS, lock), (true, true, true));
            assert_eq!(step(&mut h, T + THEIRS, lock), (true, !lock, !lock));
        }
        // The field that they were in has gone.
        let mut h = hands();
        h.pressed_here(T, Some((71, 1)));
        assert_eq!(step(&mut h, T, true), (false, false, false));
        // Nobody knows which one it was.
        let mut h = hands();
        h.pressed_here(T, None);
        assert_eq!(step(&mut h, T, true), (false, false, true));
        // The viewer before typed into another one.
        let mut h = hands();
        send(&mut h, A, Now { program: Some((71, 1)), ..now(T) });
        h.pressed_here(T, P);
        assert_eq!(step(&mut h, T, true), (false, false, true));
        // A viewer's Enter sent it off, or only pressed the eye that they had gone on to: nobody waits, but it goes, and a prompt
        // is refused.
        for lock in [true, false] {
            let mut h = hands();
            h.pressed_here(T, P);
            send(&mut h, ENTER_KEY, now(T));
            assert_eq!(step(&mut h, T, lock), (true, true, true));
            assert_eq!(step(&mut h, T, lock), (true, !lock, !lock));
        }
    }

    #[test]
    fn what_a_new_helper_hasnt_seen_counts_as_somebody_at_the_pc() {
        // The lock screen came up at T.
        let at = |at| Now { began: T, ..now(at) };
        let start = |last| {
            let mut h = hands();
            h.nobody_watched(last);
            assert!(h.more_to_clear(), "not before it knows what is in front");
            assert_eq!((h.clear(&Now { program: None, ..at(T) }, |_| false), h.more_to_clear()), (vec![], true));
            h
        };
        for (what, last, start_at, waits) in [
            ("long before", 5, T + 4000, 0),
            ("Windows+L", T + COMES_UP, T + COMES_UP + NEXT_KEY, 0),
            ("somebody is typing", T + COMES_UP + 1, T + 4000, COMES_UP + 1 + THEIRS - 4000),
            ("half a minute ago", T + 20_000, T + 50_000, 30_000),
            ("they have gone", T + 20_000, T + 200_000, 0),
        ] {
            let mut h = start(last);
            for t in [start_at, start_at + waits.saturating_sub(1)].into_iter().filter(|_| waits > 0) {
                assert_eq!((h.clear(&at(t), |_| false), h.more_to_clear()), (vec![], true), "{what}");
            }
            // Theirs doesn't stay there for the viewer, however long ago it was. Also what seems to be from before the lock
            // screen: the PC's clock can have been set back since it came up.
            let events = h.clear(&at(start_at + waits), |_| false);
            assert!(!events.is_empty(), "{what}");
            h.cleared(true, true);
            assert_eq!(h.more_to_clear(), waits > 0 || last > T + COMES_UP, "{what}: without a wait it is one step");
            assert_eq!(events.contains(&Event::Key(hid_to_key(ESCAPE).unwrap(), true)), last > T + COMES_UP, "{what}");
            // At a prompt only what can be in there. With Escape if somebody was typing, but not for its first moments.
            let mut h = start(last);
            let typing = last > T + COMES_UP;
            let events = h.clear(&Now { lock: false, ..at(start_at + waits) }, |_| false);
            assert_eq!(events, if last < T { vec![] } else if typing { [keys(EMPTY), press(ESCAPE)].concat() } else { keys(EMPTY) }, "{what}");
            h.cleared(true, false);
            assert_eq!(h.more_to_clear(), typing, "{what}");
        }
        // Somebody can begin with a password in those first seconds. Glide waits for them.
        for lock in [true, false] {
            let at = |t| Now { lock, ..at(t) };
            let mut h = start(T + 2500);
            for t in [T + 2600, T + 2500 + NEXT_KEY - 1] {
                assert_eq!((h.clear(&at(t), |_| false), h.more_to_clear()), (vec![], true), "it can be a password");
            }
            // The helper ends before it knows: the next one asks again, and nobody waits a minute for that.
            assert_eq!(h.last_word(T + 2700), (false, T + 2499));
            let mut other = start(T + 2500);
            assert_ne!(other.clear(&at(T + 2500 + NEXT_KEY), |_| false), [], "nobody goes on");
            h.pressed_here(T + 2650, Some((70, 1)));
            assert_eq!(h.last_word(T + 2700), (true, T + 2700));
            for t in [T + 2700, T + 2500 + NEXT_KEY, T + 2650 + THEIRS - 1] {
                assert_eq!((h.clear(&at(t), |_| false), h.more_to_clear()), (vec![], true), "it is one");
            }
            assert_ne!(h.clear(&at(T + 2650 + THEIRS), |_| false), []);
        }
        // The PC's clock is put right while it waits for their next key. The lock screen is as old as before.
        for (last, began, later, waits) in [(T + 2500, T, T - 60_000, false), (T + 5000, T, T + 60_000, true), (T + 2500, T, T + 60_000, false)] {
            let mut h = start(last);
            let at = |t, began| Now { began, ..at(t) };
            assert_eq!(h.clear(&at(last + 100, began), |_| false), []);
            assert_eq!(h.clear(&at(last + NEXT_KEY, later), |_| false).is_empty(), waits, "{began} {later}");
            // That was about this lock screen, and says nothing about the next one.
            let mut h = start(last);
            assert_eq!(h.clear(&at(last + 100, began), |_| false), []);
            let next = Now { program: Some((72, 1)), ..at(last + NEXT_KEY, last - COMES_UP - 1) };
            assert_eq!(h.clear(&next, |_| false), [], "it is older, so somebody types there");
        }
        // What somebody typed at an earlier prompt doesn't make the first moments of this one worth a no.
        let mut h = hands();
        h.pressed_here(T - 5000, Some((69, 1)));
        h.nobody_watched(T + 100);
        assert_eq!(h.clear(&Now { lock: false, ..at(T + 100 + NEXT_KEY) }, |_| false), keys(EMPTY));
        // They go on.
        let mut h = start(T + 5000);
        assert_eq!(h.clear(&at(T + 6000), |_| false), []);
        h.pressed_here(T + 30_000, Some((70, 1)));
        assert_eq!(h.clear(&at(T + 30_000 + THEIRS - 1), |_| false), []);
        assert_ne!(h.clear(&at(T + 30_000 + THEIRS), |_| false), []);
        // Nobody knows when it came up.
        let mut h = start(T);
        assert_eq!((h.clear(&now(T + 1), |_| false), h.more_to_clear()), (vec![], true));
    }

    /// Seen on Server 2025: somebody at the PC unlocks it and locks it again at once. The next viewer waited for a minute.
    #[test]
    fn whoever_unlocked_the_pc_keeps_nobody_waiting_at_the_next_lock_screen() {
        const OLD: Option<Process> = Some((70, 1));
        // It came up at T + 600.
        let new = |at| Now { program: Some((71, 2)), began: T + 600, ..now(at) };
        // Their Enter counts for the lock screen, or for none: that can have gone already when the helper looks.
        for program in [OLD, None] {
            let unlocked = || {
                let mut h = hands();
                h.pressed_here(T, program);
                assert_eq!(h.last_word(T + 9), (true, T + 9), "still locked");
                h.elsewhere(T + 100);
                h
            };
            // The helper ends: on the normal desktop, or when the new lock screen has no window yet.
            let mut h = unlocked();
            // The Enter is asked for once more if no program was in front: that costs two seconds at most, and no minute.
            let since = if program.is_some() { T + 100 } else { T - 1 };
            assert_eq!(h.last_word(T + 101), (false, since));
            assert_eq!(h.clear(&Now { program: None, ..new(T + 700) }, |_| false), []);
            h.cleared(true, false);
            assert_eq!(h.last_word(T + 700), (false, since), "the next one asks for what came after that");
            // It goes on with another viewer.
            assert_eq!(h.clear(&new(T + NEXT_KEY), |_| false).is_empty(), program.is_some(), "at most the keys, and no minute");
            h.cleared(true, true);
            assert_eq!(h.last_word(T + NEXT_KEY), (false, T + NEXT_KEY));
            // They type there as well.
            for here in [new(0).program, None] {
                let mut h = unlocked();
                h.pressed_here(T + 5000, here);
                assert_eq!((h.clear(&new(T + 5100), |_| false), h.last_word(T + 5100)), (vec![], (true, T + 5100)), "{here:?}");
            }
            // It was only the clock, and the same lock screen comes back: as if it had never been away.
            let mut h = unlocked();
            assert_eq!((h.clear(&now(T + 5000), |_| false), h.last_word(T + 5000)), (vec![], (true, T + 5000)));
            assert_ne!(h.clear(&now(T + THEIRS), |_| false), []);
        }
        // The same lock screen comes back while it still waits for their next key. Nothing in the field is forgotten then.
        for viewer in [false, true] {
            let mut h = hands();
            if viewer {
                send(&mut h, A, now(T - 50));
            }
            h.pressed_here(T, None);
            h.elsewhere(T + 100);
            let back = Now { began: T - 500, ..now(T + 700) };
            assert_eq!(h.clear(&back, |_| false), []);
            assert_eq!(h.last_word(T + 700), if viewer { (true, T + 700) } else { (false, T - 1) }, "{viewer}");
            assert_ne!(h.clear(&Now { at: T + THEIRS, ..back }, |_| false), [], "{viewer}");
        }
        // What a viewer typed after that, and what an earlier helper left, are not from before.
        let mut h = hands();
        h.elsewhere(T);
        send(&mut h, A, now(T + 1));
        assert_eq!(h.last_word(T + 2), (true, T + 2));
        for (order, word) in [(Hands::left_over as fn(&mut Hands, Tick), (true, T + 3)), (Hands::nobody_watched, (false, T + 1))] {
            let mut h = hands();
            h.elsewhere(T);
            order(&mut h, T + 2);
            assert_eq!(h.last_word(T + 3), word);
        }
    }

    #[test]
    fn the_quiet_minute_counts_from_the_last_input() {
        // Five helpers one after the other, each only for 20 seconds: the viewer's connection drops all the time.
        let sent: Vec<bool> = (0..5).map(|n| T + n * 20_000).map(|start| {
            let mut h = hands();
            h.left_over(last_input(start, T as u32));
            (0..20).any(|s| !h.clear(&now(start + s * 1000), |_| false).is_empty())
        }).collect();
        assert_eq!(sent, [false, false, false, true, true]);
        // Windows counts the helper's own keys as well. The one that sends them needs two looks for it and is done then: its
        // last word is that nothing is left. Until that minute is over, none has sent any, whatever the viewer before did.
        let mut h = hands();
        h.left_over(last_input(T + THEIRS, T as u32));
        for more in [true, false] {
            assert_ne!(h.clear(&now(T + THEIRS), |_| false), []);
            h.cleared(true, true);
            assert_eq!(h.more_to_clear(), more);
        }
        // Windows has only the lower half of the clock.
        let day = u64::from(u32::MAX);
        for (now, input, last) in [(5000, 4000, 4000), (day + 1001, u32::MAX, day), (day + 1001, 900, day + 901), (5000, 5003, 5000), (5000, 0, 0)] {
            assert_eq!(last_input(now, input), last, "{now} {input}");
        }
    }

    #[test]
    fn who_pressed_something() {
        let at = (5, 5);
        let mut p = AtThePc::new(1000, at);
        assert!(!p.pressed(1000, at), "nothing new");
        assert!(p.pressed(1016, at), "a key here");
        assert!(!p.pressed(1016, at), "once");
        assert!(!p.pressed(1050, (6, 5)), "the mouse moves");
        p.sent(1990, 2000, 1990);
        assert!(!p.pressed(1990, at) && !p.pressed(2000 + OURS, at), "from away");
        assert!(p.pressed(2001 + OURS, at), "a key here, later");
        // On a very busy PC the time isn't there yet after the call. What comes long after it can be somebody's.
        p.sent(2190, 2200, 2041);
        assert!(!p.pressed(2200 + OURS, at) && p.pressed(2201 + 2 * OURS, at), "from away, then a key here");
        for later in [1 + OURS, 5 * OURS, 900] {
            p.sent(5000, 5000, 4000);
            assert!(p.pressed(5000 + later, at), "{later}: nobody knows, so it counts as one here");
        }
        p.sent(6000, 6000, 5900);
        assert!(!p.pressed(6001, (6, 5)) && !p.pressed(6002, at), "from away, with the pointer");
        assert!(p.pressed(6003 + OURS, at), "a key here");
        // Two in the same moment: there is no other time to wait for, so the next one is a key here.
        for _ in 0..2 {
            p.sent(6550, 6550, 6550);
        }
        assert!(!p.pressed(6550, at) && p.pressed(6650, at));
        // Windows' clock starts again after 49 days.
        let mut p = AtThePc::new(u32::MAX - 100, at);
        p.sent(u32::MAX - 7, u32::MAX - 5, u32::MAX - 100);
        assert!(!p.pressed(10, at) && p.pressed(500, at));
        p.sent(600, 600, 500);
        assert!(p.pressed(601 + OURS, at), "too late for Glide's");
    }

    #[test]
    fn nothing_stays_down_when_windows_takes_only_a_part() {
        let all = match send(&mut hands(), Input::KeyPress { usage: 0x04, modifiers: MOD_CTRL | MOD_SHIFT }, now(T)) {
            Do::Send(all) => [all, vec![Event::Move(1, 2), Event::Button(Button::Left, true), Event::Button(Button::Left, false)]].concat(),
            d => panic!("{d:?}"),
        };
        for n in 0..=all.len() {
            let mut down = vec![];
            for e in all[..n].iter().chain(&undo(&all[..n])) {
                match *e {
                    Event::Key(k, true) => down.push(format!("{k:?}")),
                    Event::Key(k, false) => assert_eq!(down.pop(), Some(format!("{k:?}")), "{n}"),
                    Event::Button(b, true) => down.push(format!("{b:?}")),
                    Event::Button(b, false) => assert_eq!(down.pop(), Some(format!("{b:?}")), "{n}"),
                    _ => {}
                }
            }
            assert!(down.is_empty(), "{n}: {down:?}");
        }
        assert!(undo(&all).is_empty());
    }

    #[test]
    fn a_menu_that_the_viewer_opened_is_closed() {
        let window = |id, began, p| (Window { id, pid: id as u32, began }, p);
        let menu = Some(Program::AccessibilityMenu);
        let look = |began| Look { winlogon: Some(true), windows: vec![window(1, 5, Some(Program::Lock)), window(2, began, menu), window(3, began, menu)], ..Look::default() };
        let mut h = hands();
        assert!(h.menu(&look(600), T).is_empty(), "no input at all");
        h.input(7, T, A, &now(T), 500, |_| false);
        assert!(h.menu(&look(400), T).is_empty(), "it was there before");
        assert!(h.menu(&look(600), T + MENU + 1).is_empty(), "too long ago");
        assert_eq!(h.menu(&look(600), T + MENU), [2, 3]);
        assert!(h.menu(&look(600), T + MENU).is_empty(), "once");
    }
}
