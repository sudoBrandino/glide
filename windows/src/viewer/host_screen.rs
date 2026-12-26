//! What the host's screen shows when it isn't the desktop (PROTOCOL.md §3.7, `HostState`): what the
//! viewer says then, and how it holds input back that wouldn't reach that screen. The Mac's
//! counterparts: `HostInputGate`, `HostScreenText`.

use crate::protocol::{
    ClientMsg, HostType, HOST_ACCESS_INPUT, HOST_ACCESS_SHOWN, HOST_SCREEN_ADMIN_PROMPT, HOST_SCREEN_DESKTOP, HOST_SCREEN_LOCK, HOST_SCREEN_OTHER_SESSION,
};
use crate::pads::PadMsg;
use crate::pointer::Phase;
use std::collections::{HashMap, HashSet};

/// The last `HostState` of a connection, with the protocol's rules applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostScreen {
    screen: u8,
    /// The stream shows it.
    pub shown: bool,
    /// Input reaches it.
    pub input: bool,
}

impl Default for HostScreen {
    fn default() -> HostScreen {
        HostScreen::DESKTOP
    }
}

impl HostScreen {
    /// Where every connection starts, and stays with a host that never says anything.
    pub const DESKTOP: HostScreen = HostScreen { screen: HOST_SCREEN_DESKTOP, shown: true, input: true };

    pub fn from_wire(screen: u8, access: u8) -> HostScreen {
        match screen {
            HOST_SCREEN_DESKTOP => HostScreen::DESKTOP,
            HOST_SCREEN_OTHER_SESSION => HostScreen { screen, shown: false, input: false },
            _ => {
                let shown = access & HOST_ACCESS_SHOWN != 0;
                HostScreen { screen, shown, input: shown && access & HOST_ACCESS_INPUT != 0 }
            }
        }
    }

    fn title(self, the: &str) -> String {
        match self.screen {
            HOST_SCREEN_ADMIN_PROMPT => format!("{the} is asking for an administrator's approval"),
            HOST_SCREEN_LOCK => format!("{the} is showing its lock or sign-in screen"),
            HOST_SCREEN_OTHER_SESSION => format!("{the} switched to another user"),
            _ => format!("{the} is showing a protected screen"),
        }
    }

    /// The card over a picture that has stopped. None: the picture is live.
    pub fn card(self, host: Option<HostType>) -> Option<String> {
        if self.shown {
            return None;
        }
        let the = the(host);
        let detail = match self.screen {
            HOST_SCREEN_ADMIN_PROMPT => format!("For now, this prompt can only be answered at {the}. The picture comes back when it closes."),
            HOST_SCREEN_LOCK => format!("For now, it can only be unlocked at {the}. The picture comes back when it is."),
            HOST_SCREEN_OTHER_SESSION => format!("Your account is still signed in, but it isn't the one on the screen. The picture comes back when someone at {the} switches back to it."),
            _ => format!("For now, it can only be used at {the}. The picture comes back when it closes."),
        };
        Some(format!("{}\n{detail}", self.title(&capital(the))))
    }

    /// One line over a live picture that shows something else than the desktop. `control`: this
    /// session may send input at all. None: nothing to say.
    pub fn note(self, host: Option<HostType>, control: bool) -> Option<String> {
        if self == HostScreen::DESKTOP || !self.shown {
            return None;
        }
        let the = the(host);
        let title = self.title(&capital(the));
        match (self.input, self.screen) {
            (false, _) => Some(format!("{title}. It can only be answered at {the}.")),
            // A Windows PC's own lock screen takes no input from away: nothing invites a password there.
            (true, HOST_SCREEN_LOCK) if control && matches!(host, Some(HostType::Mac | HostType::Linux)) => Some(format!("{title}. Unlock it here as you would there.")),
            (true, HOST_SCREEN_LOCK) => Some(format!("{title}.")),
            _ => None,
        }
    }
}

/// Hosts that send `HostState` but not yet what they are (0.9.5) are Windows PCs.
fn the(host: Option<HostType>) -> &'static str {
    HostType::the(host.or(Some(HostType::Windows)))
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Held {
    Key(u16),
    Consumer(u16),
    Button(u8),
}

/// Holds a connection's input back while it doesn't reach the host's screen, so that nothing typed at
/// a stopped picture arrives in another window later. Once input is back, only new presses go
/// through: what was down before is neither pressed again (auto-repeat) nor released on the host,
/// which released everything when the gate closed.
///
/// Sits in the input queue, behind the viewer's own shortcuts: they keep working while it is closed.
#[derive(Debug)]
pub struct InputGate {
    open: bool,
    /// Down on the host.
    held: HashSet<Held>,
    /// Down since before the gate opened: their remaining events are dropped.
    stale: HashSet<Held>,
    /// The lock keys as they were last, for when the gate opens.
    locks: Option<ClientMsg>,
    /// Fingers that are down on the host (§3.10).
    fingers: HashSet<u8>,
    /// The pen has touched since before the gate opened.
    stale_pen: bool,
    pen_touches: bool,
    pads: HashMap<u8, PadButtons>,
}

/// A controller's buttons (§11.4).
#[derive(Debug, Default)]
struct PadButtons {
    down: u32,
    /// Down since before the gate opened: not pressed on the host until they were released.
    stale: u32,
}

impl Default for InputGate {
    fn default() -> InputGate {
        InputGate { open: true, held: HashSet::new(), stale: HashSet::new(), locks: None, fingers: HashSet::new(), stale_pen: false, pen_touches: false, pads: HashMap::new() }
    }
}

impl InputGate {
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// What to send because of it: one `ReleaseAll` when it closes, the lock keys when it opens.
    pub fn set_open(&mut self, open: bool) -> Option<ClientMsg> {
        if open == self.open {
            return None;
        }
        self.open = open;
        if open {
            return self.locks.take();
        }
        self.stale.extend(self.held.drain());
        self.end_contacts();
        Some(ClientMsg::ReleaseAll)
    }

    /// The host let go of the fingers, the pen and the controllers' buttons. They are still held here.
    fn end_contacts(&mut self) {
        self.fingers.clear();
        self.stale_pen = self.pen_touches;
        for p in self.pads.values_mut() {
            p.stale = p.down;
        }
    }

    /// What to send of `m`, if anything.
    pub fn filter(&mut self, m: ClientMsg) -> Option<ClientMsg> {
        match m {
            // About another display: the same. Fingers have their numbers for all windows together.
            ClientMsg::OnStream(stream, m) => self.filter(*m).map(|m| m.on(stream)),
            ClientMsg::Touch(mut contacts) => {
                contacts.retain(|c| match c.phase {
                    Phase::Down => {
                        if self.open {
                            self.fingers.insert(c.id);
                        }
                        self.open
                    }
                    Phase::Moved => self.fingers.contains(&c.id),
                    Phase::Up | Phase::Cancelled => self.fingers.remove(&c.id),
                });
                (!contacts.is_empty()).then_some(ClientMsg::Touch(contacts))
            }
            ClientMsg::Pen(p) => {
                self.pen_touches = p.touches();
                self.stale_pen = self.pen_touches && (self.stale_pen || !self.open);
                (self.open && !self.stale_pen).then_some(ClientMsg::Pen(p))
            }
            ClientMsg::Pad(PadMsg::State { pad, mut state }) => {
                let b = self.pads.entry(pad).or_default();
                b.down = state.buttons;
                b.stale = if self.open { b.stale & state.buttons } else { state.buttons };
                state.buttons &= !b.stale;
                self.open.then_some(ClientMsg::Pad(PadMsg::State { pad, state }))
            }
            ClientMsg::Pad(m @ (PadMsg::Attach { pad, .. } | PadMsg::Detach { pad })) => {
                self.pads.remove(&pad);
                Some(ClientMsg::Pad(m))
            }
            m => self.pass(&m).then_some(m),
        }
    }

    /// `filter` for everything that goes on whole or not at all. What isn't input always does.
    fn pass(&mut self, m: &ClientMsg) -> bool {
        let (what, down) = match *m {
            ClientMsg::Key { hid_usage, down } => (Held::Key(hid_usage), down),
            ClientMsg::ConsumerKey { usage, down } => (Held::Consumer(usage), down),
            ClientMsg::MouseButton { button, down } => (Held::Button(button), down),
            ClientMsg::MouseMove { .. } | ClientMsg::MouseDelta { .. } | ClientMsg::MouseWheel { .. } | ClientMsg::Scroll { .. } | ClientMsg::Text(_) => {
                return self.open;
            }
            ClientMsg::LockState { .. } => {
                if !self.open {
                    self.locks = Some(m.clone());
                }
                return self.open;
            }
            // The window gave up the keyboard and mouse: releases may go unseen from here on, so nothing
            // counts as held any more. While closed the host has released everything already.
            ClientMsg::ReleaseAll => {
                self.held.clear();
                self.stale.clear();
                self.end_contacts();
                return self.open;
            }
            _ => return self.open || !m.is_mouse_move(),
        };
        if !self.open {
            if down { self.stale.insert(what) } else { self.stale.remove(&what) };
            return false;
        }
        // Buttons don't repeat: a press is a new one, even if the old one's release went unseen.
        let new_press = down && matches!(what, Held::Button(_));
        if self.stale.contains(&what) {
            if !down || new_press {
                self.stale.remove(&what);
            }
            if !new_press {
                return false;
            }
        }
        if down { self.held.insert(what) } else { self.held.remove(&what) };
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::HOST_SCREEN_PROTECTED;

    fn key(hid_usage: u16, down: bool) -> ClientMsg {
        ClientMsg::Key { hid_usage, down }
    }
    fn button(down: bool) -> ClientMsg {
        ClientMsg::MouseButton { button: 0, down }
    }

    #[test]
    fn states_a_host_must_not_send() {
        // A normal desktop never locks input out.
        assert_eq!(HostScreen::from_wire(HOST_SCREEN_DESKTOP, 0), HostScreen::DESKTOP);
        // Input to a screen that isn't shown.
        assert!(!HostScreen::from_wire(HOST_SCREEN_LOCK, HOST_ACCESS_INPUT).input);
        // Another session is never seen or controlled.
        let other = HostScreen::from_wire(HOST_SCREEN_OTHER_SESSION, 3);
        assert!(!other.shown && !other.input);
        // Unknown access bits are ignored, an unknown screen is a protected one.
        assert_eq!(HostScreen::from_wire(HOST_SCREEN_LOCK, 0xFF), HostScreen::from_wire(HOST_SCREEN_LOCK, 3));
        assert_eq!(HostScreen::from_wire(99, 0).card(None), HostScreen::from_wire(HOST_SCREEN_PROTECTED, 0).card(None));
    }

    #[test]
    fn a_stopped_picture_has_a_card_and_a_live_one_a_note() {
        let all = [None, Some(HostType::Unknown), Some(HostType::Mac), Some(HostType::Windows), Some(HostType::Linux)];
        for host in all {
            assert_eq!((HostScreen::DESKTOP.card(host), HostScreen::DESKTOP.note(host, true)), (None, None));
            for screen in 1..=4 {
                let s = HostScreen::from_wire(screen, 0);
                let card = s.card(host).unwrap();
                assert_eq!(s.note(host, true), None);
                // The card's headline and what stands below it.
                let shown = crate::ui::session::status(&card);
                assert!(!shown.busy && !shown.head.ends_with('.') && shown.rest.len() == 1, "{card}");
                // Only a Windows computer is called a PC, and never as if it were this one.
                assert_eq!(card.contains("PC"), matches!(host, None | Some(HostType::Windows)), "{card}");
                assert!(!card.to_lowercase().contains("the pc"), "{card}");
            }
        }
        let lock = |access| HostScreen::from_wire(HOST_SCREEN_LOCK, access);
        assert_eq!(lock(3).card(None), None);
        assert_eq!(lock(3).note(Some(HostType::Linux), true).unwrap(), "The other computer is showing its lock or sign-in screen. Unlock it here as you would there.");
        assert_eq!(lock(3).note(Some(HostType::Linux), false).unwrap(), "The other computer is showing its lock or sign-in screen.");
        assert_eq!(lock(3).note(Some(HostType::Windows), true).unwrap(), "The other PC is showing its lock or sign-in screen.");
        assert_eq!(lock(1).note(None, true).unwrap(), "The other PC is showing its lock or sign-in screen. It can only be answered at the other PC.");
        assert_eq!(HostScreen::from_wire(HOST_SCREEN_ADMIN_PROMPT, 3).note(None, true), None);
    }

    #[test]
    fn a_closed_gate_releases_once_and_sends_nothing() {
        let mut g = InputGate::default();
        assert!(g.pass(&key(0xE0, true)));
        assert_eq!(g.set_open(false), Some(ClientMsg::ReleaseAll));
        assert_eq!(g.set_open(false), None);
        let moved = ClientMsg::MouseMove { x: 0.5, y: 0.5 };
        let input = [key(4, true), key(4, false), button(true), button(false), moved, ClientMsg::MouseDelta { dx: 1, dy: 1 }, ClientMsg::MouseWheel { dx: 0.0, dy: 1.0 }, ClientMsg::ConsumerKey { usage: 0xCD, down: true }];
        for m in &input {
            assert!(!g.pass(m), "{m:?}");
        }
        // The keyboard given back, or the menu opened: the host has released everything already.
        assert!(!g.pass(&ClientMsg::ReleaseAll));
        // What isn't input goes on.
        for m in [ClientMsg::Ping { client_time_us: 1 }, ClientMsg::RequestKeyframe, ClientMsg::ViewSize { view_w: 1, view_h: 1 }, ClientMsg::SelectDisplay { display_id: 0 }, ClientMsg::AudioEnable { enabled: false }] {
            assert!(g.pass(&m), "{m:?}");
        }
        assert_eq!(g.set_open(true), None);
        assert!(g.pass(&key(4, true)) && g.pass(&key(4, false)) && g.pass(&ClientMsg::ReleaseAll));
    }

    #[test]
    fn what_was_held_is_neither_pressed_again_nor_released() {
        let mut g = InputGate::default();
        assert!(g.pass(&key(0xE0, true)) && g.pass(&button(true)));
        g.set_open(false);
        assert!(!g.pass(&key(0x28, true))); // Return, pressed at the stopped picture and still down
        g.set_open(true);
        for m in [key(0x28, true), key(0x28, false), key(0xE0, true), key(0xE0, false), button(false)] {
            assert!(!g.pass(&m), "{m:?}");
        }
        for m in [key(0x28, true), key(0x28, false), key(0xE0, true), key(0xE0, false), button(true), button(false)] {
            assert!(g.pass(&m), "{m:?}");
        }
        // A button's release went unseen while the card was up: the next press is a new one.
        g.pass(&button(true));
        g.set_open(false);
        g.set_open(true);
        assert!(g.pass(&button(true)) && g.pass(&button(false)));
    }

    /// Another window took the keyboard while the gate was closed, so a release went unseen.
    #[test]
    fn unseen_releases_jam_no_keys() {
        let mut g = InputGate::default();
        g.pass(&key(4, true));
        g.set_open(false);
        g.pass(&ClientMsg::ReleaseAll);
        g.set_open(true);
        assert!(g.pass(&key(4, true)));
    }

    #[test]
    fn a_finger_and_a_pen_from_before_do_nothing_until_they_come_again() {
        use crate::pointer::{Contact, PenState, PEN_IN_RANGE, PEN_TOUCHES};
        // On the main display and on another one.
        for (close, on) in [(true, 0), (false, 0), (true, 2), (false, 2)] {
            let touch = |list: &[(u8, Phase)]| ClientMsg::Touch(list.iter().map(|&(id, phase)| Contact { id, phase, x: 0.5, y: 0.5, pressure: 0 }).collect()).on(on);
            let pen = |flags| ClientMsg::Pen(PenState { flags, ..PenState::GONE }).on(on);
            let (draws, hovers) = (pen(PEN_IN_RANGE | PEN_TOUCHES), pen(PEN_IN_RANGE));
            let mut g = InputGate::default();
            assert!(g.filter(touch(&[(1, Phase::Down)])).is_some() && g.filter(draws.clone()).is_some());
            if close {
                g.set_open(false);
                assert_eq!(g.filter(touch(&[(1, Phase::Moved), (2, Phase::Down)])), None);
                assert_eq!((g.filter(draws.clone()), g.filter(hovers.clone())), (None, None));
                assert_eq!(g.filter(draws.clone()), None);
                g.set_open(true);
            } else {
                assert!(g.filter(ClientMsg::ReleaseAll).is_some());
            }
            // Neither finger is down on the host. A third one is.
            assert_eq!(g.filter(touch(&[(1, Phase::Moved), (2, Phase::Up), (3, Phase::Down)])), Some(touch(&[(3, Phase::Down)])));
            assert_eq!(g.filter(touch(&[(1, Phase::Up)])), None);
            assert!(g.filter(touch(&[(3, Phase::Up)])).is_some() && g.filter(touch(&[(1, Phase::Down)])).is_some());
            assert_eq!(g.filter(draws.clone()), None);
            assert!(g.filter(hovers.clone()).is_some() && g.filter(draws.clone()).is_some());
        }
    }

    #[test]
    fn other_displays_follow_the_same_rules() {
        use crate::pointer::{Contact, PenState, PEN_IN_RANGE};
        let finger = |id, phase| ClientMsg::Touch(vec![Contact { id, phase, x: 0.5, y: 0.5, pressure: 0 }]);
        let mut g = InputGate::default();
        assert!(g.filter(finger(1, Phase::Down)).is_some() && g.filter(finger(2, Phase::Down).on(3)).is_some());
        g.set_open(false);
        for m in [finger(2, Phase::Moved), finger(4, Phase::Down), ClientMsg::Pen(PenState { flags: PEN_IN_RANGE, ..PenState::GONE }), ClientMsg::MouseMove { x: 0.5, y: 0.5 }] {
            assert_eq!(g.filter(m.on(3)), None);
        }
        // What isn't input goes on, still about its display.
        for m in [ClientMsg::RequestKeyframe.on(3), ClientMsg::ViewSize { view_w: 1, view_h: 1 }.on(3)] {
            assert_eq!(g.filter(m.clone()), Some(m));
        }
        g.set_open(true);
        assert_eq!((g.filter(finger(1, Phase::Moved)), g.filter(finger(2, Phase::Moved).on(3))), (None, None));
        assert_eq!(g.filter(finger(2, Phase::Down).on(3)), Some(finger(2, Phase::Down).on(3)));
    }

    #[test]
    fn a_controllers_buttons_from_before_are_not_pressed_again() {
        use crate::pads::{button::*, PadKind, PadState};
        let state = |buttons, left_x| ClientMsg::Pad(PadMsg::State { pad: 1, state: PadState { buttons, left_x, ..Default::default() } });
        let mut g = InputGate::default();
        assert!(g.filter(state(SOUTH, 0)).is_some());
        g.set_open(false);
        assert_eq!(g.filter(state(SOUTH | EAST, 0)), None);
        let attach = ClientMsg::Pad(PadMsg::Attach { pad: 2, kind: PadKind::Xbox, features: 0 });
        assert_eq!(g.filter(attach.clone()), Some(attach), "plugging in isn't input");
        g.set_open(true);
        // The sticks count at once; the buttons when they are pressed the next time.
        assert_eq!(g.filter(state(SOUTH | EAST | WEST, 900)), Some(state(WEST, 900)));
        assert_eq!(g.filter(state(WEST, 0)), Some(state(WEST, 0)));
        assert_eq!(g.filter(state(SOUTH, 0)), Some(state(SOUTH, 0)));
        g.filter(ClientMsg::ReleaseAll);
        assert_eq!(g.filter(state(SOUTH | NORTH, 0)), Some(state(NORTH, 0)));
    }

    #[test]
    fn the_lock_keys_are_told_when_input_is_back() {
        let mut g = InputGate::default();
        g.set_open(false);
        assert!(!g.pass(&ClientMsg::LockState { locks: 1 }) && !g.pass(&ClientMsg::LockState { locks: 3 }));
        assert_eq!(g.set_open(true), Some(ClientMsg::LockState { locks: 3 }));
        assert!(g.pass(&ClientMsg::LockState { locks: 0 }));
    }
}
