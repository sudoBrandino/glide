//! Which display a session streams, and what the viewer is told about it (PROTOCOL.md §3.5), host
//! side and platform independent: a host lists its displays and captures the one this picks. The
//! same rules as the Mac host's (`DisplaySelection`, `Session.selectDisplay`).
//!
//! The host calls `select` for SelectDisplay and `refresh` with a fresh list now and then, and starts
//! its capture again on `target` when `needs_switch`. It calls `captured` right after the VideoConfig
//! of every capture (re)start, or `give_up` when the display asked for can't be captured. What they
//! return is to be sent, in order.

use crate::displays::DisplayIdentity;
use crate::protocol::{
    HostMsg, MacDisplay, DISPLAY_FLAG_DEFAULT, DISPLAY_FLAG_MAIN, DISPLAY_REASON_DEFAULT, DISPLAY_REASON_FALLBACK, DISPLAY_REASON_RESTORED,
    DISPLAY_REASON_SELECTED, DISPLAY_REASON_UNAVAILABLE,
};

/// Most displays a list has (§3.5).
const LIST_MAX: usize = 32;

pub struct SessionDisplays {
    /// The viewer has caps bit 13; without it nothing is sent.
    enabled: bool,
    displays: Vec<MacDisplay>,
    /// The viewer's choice, by identity: it survives the display going away and coming back.
    selection: Option<DisplayIdentity>,
    /// Displays that were connected next to the selected one, so none of them is it: a monitor of the
    /// same model must not be taken for the selected one that was unplugged.
    not_selected: Vec<u32>,
    /// The display being captured; None before the first capture.
    streamed: Option<u32>,
    /// The viewer closed the window that shows it, and others are open (§13).
    paused: bool,
    /// A SelectDisplay waiting for its capture.
    requested: Option<Request>,
    /// This display couldn't be captured. Stay on the working one until the list or choice changes.
    unobtainable: Option<u32>,
    /// The last list sent.
    sent: Option<(u32, u32, Vec<MacDisplay>)>,
}

struct Request {
    id: u32,
    /// The selection before it, for when it fails.
    before: (Option<DisplayIdentity>, Vec<u32>),
    failed: bool,
}

impl SessionDisplays {
    pub fn new(enabled: bool, displays: Vec<MacDisplay>) -> SessionDisplays {
        SessionDisplays { enabled, displays: ordered(displays), selection: None, not_selected: vec![], streamed: None, paused: false, requested: None, unobtainable: None, sent: None }
    }

    /// The displays changed (plugged, unplugged, rearranged, another mode). The caller then checks
    /// `target`.
    pub fn refresh(&mut self, displays: Vec<MacDisplay>) -> Vec<HostMsg> {
        let displays = ordered(displays);
        if displays != self.displays {
            self.displays = displays;
            self.unobtainable = None;
            if self.requested.as_ref().is_some_and(|r| !r.failed && r.id != 0) && self.selected_now().is_none() {
                // It disappeared during setup. Resolve the previous choice before starting capture.
                self.reject_request();
            } else {
                self.note_others();
            }
        }
        // Not while a switch is under way: the list then comes with the new capture.
        if self.paused || self.requested.is_none() && self.streamed.is_some() && self.streamed == self.target() {
            self.list()
        } else {
            vec![]
        }
    }

    /// Prefer the selection, then the primary. Keep a working stream if the switch failed.
    pub fn target(&self) -> Option<u32> {
        let wanted = self.selected_now().or_else(|| self.default_display());
        if wanted.is_some() && wanted == self.unobtainable {
            return self.streamed.or(wanted);
        }
        wanted
    }

    /// The selected display's id, while it is there.
    fn selected_now(&self) -> Option<u32> {
        let s = self.selection.as_ref()?;
        if self.displays.iter().any(|d| self.not_selected.contains(&d.id)) {
            let others: Vec<MacDisplay> = self.displays.iter().filter(|d| !self.not_selected.contains(&d.id)).cloned().collect();
            return s.find(&others);
        }
        s.find(&self.displays)
    }

    /// The selected display is there: everything else in the list isn't it.
    fn note_others(&mut self) {
        if let Some(id) = self.selected_now() {
            self.not_selected = self.displays.iter().map(|d| d.id).filter(|&d| d != id).collect();
        }
    }

    pub fn all(&self) -> &[MacDisplay] {
        &self.displays
    }

    /// Nothing is captured until `go_on`.
    pub fn pause(&mut self) -> Vec<HostMsg> {
        self.streamed = None;
        self.paused = true;
        self.list()
    }

    pub fn go_on(&mut self) {
        self.paused = false;
    }

    /// The display being captured.
    pub fn streamed(&self) -> Option<u32> {
        self.streamed
    }

    /// Another display than the captured one is to be streamed.
    pub fn needs_switch(&self) -> bool {
        let t = self.target();
        self.streamed.is_some() && t.is_some() && t != self.streamed
    }

    /// A SelectDisplay waits for its capture, or an automatic switch can still be rolled back.
    pub fn switching(&self) -> bool {
        self.requested.as_ref().is_some_and(|r| !r.failed)
            || self.needs_switch() && self.displays.iter().any(|d| Some(d.id) == self.streamed)
    }

    /// The display asked for can't be captured: back to what was selected before. The viewer hears
    /// about it with the next capture.
    pub fn give_up(&mut self) {
        if !self.reject_request() {
            // A new primary or a returning monitor may be listed before DXGI can capture it.
            // Keep the selection so a later layout change can restore it.
            self.unobtainable = self.target();
        }
    }

    fn reject_request(&mut self) -> bool {
        let Some(r) = self.requested.as_mut().filter(|r| !r.failed) else { return false };
        r.failed = true;
        (self.selection, self.not_selected) = std::mem::take(&mut r.before);
        self.note_others();
        true
    }

    /// SelectDisplay(`id`), 0 = the default. The answer comes now unless `target` changed; then it
    /// comes with the new capture.
    pub fn select(&mut self, id: u32) -> Vec<HostMsg> {
        if !self.enabled {
            return vec![];
        }
        let found = self.displays.iter().find(|d| d.id == id).map(DisplayIdentity::of);
        if id != 0 && found.is_none() {
            return self.changed(DISPLAY_REASON_UNAVAILABLE, id);
        }
        let before = (std::mem::replace(&mut self.selection, found), std::mem::take(&mut self.not_selected));
        self.not_selected = if id == 0 { vec![] } else { self.displays.iter().map(|d| d.id).filter(|&d| d != id).collect() };
        self.unobtainable = None;
        if self.streamed.is_none() || self.target() != self.streamed {
            // Asked again before the first request's capture: that one's fallback still holds.
            let before = match self.requested.take() {
                Some(r) if !r.failed => r.before,
                _ => before,
            };
            self.requested = Some(Request { id, before, failed: false });
            return vec![];
        }
        self.requested = None;
        let mut out = self.list();
        out.extend(self.changed(DISPLAY_REASON_SELECTED, id));
        out
    }

    /// Capture (re)started on `id`; its VideoConfig has been sent.
    pub fn captured(&mut self, id: u32) -> Vec<HostMsg> {
        let asked = self.requested.as_ref().is_some_and(|r| !r.failed && r.id != 0);
        if self.target() != Some(id) || asked && self.selected_now() != Some(id) {
            // It went away in between, or can't be captured.
            self.reject_request();
            self.unobtainable = self.target().filter(|&t| t != id);
        }
        let before = self.streamed.replace(id);
        let requested = self.requested.take();
        let mut out = self.list();
        // The first capture needs no explanation, unless the viewer had already asked for a display.
        if (before == Some(id) || before.is_none()) && requested.is_none() {
            return out;
        }
        let wanted = self.selected_now();
        let (reason, requested) = match (requested, &self.selection) {
            (Some(r), _) if r.failed => (DISPLAY_REASON_UNAVAILABLE, r.id),
            (Some(r), _) => (DISPLAY_REASON_SELECTED, r.id),
            (None, None) => (DISPLAY_REASON_DEFAULT, 0),
            (None, Some(_)) if wanted == Some(id) => (DISPLAY_REASON_RESTORED, id),
            (None, Some(s)) => (DISPLAY_REASON_FALLBACK, s.id),
        };
        out.extend(self.changed(reason, requested));
        out
    }

    fn default_display(&self) -> Option<u32> {
        self.displays.iter().find(|d| d.flags & DISPLAY_FLAG_MAIN != 0).or(self.displays.first()).map(|d| d.id)
    }

    fn changed(&self, reason: u8, requested: u32) -> Vec<HostMsg> {
        if !self.enabled {
            return vec![];
        }
        vec![HostMsg::DisplayChanged { display_id: self.streamed.or_else(|| self.target()).unwrap_or(0), reason, requested }]
    }

    /// DisplayList, if it says something new.
    fn list(&mut self) -> Vec<HostMsg> {
        let (true, Some(streamed)) = (self.enabled, self.streamed.or(self.paused.then_some(0))) else { return vec![] };
        // The selection's current id; while it is away, its last one.
        let now = self.selected_now();
        if let (Some(s), Some(id)) = (&mut self.selection, now) {
            s.id = id;
        }
        let selected = self.selection.as_ref().map_or(0, |s| s.id);
        let default = self.default_display();
        let mut displays = self.displays.clone();
        for d in &mut displays {
            d.flags = d.flags & !DISPLAY_FLAG_DEFAULT | if Some(d.id) == default { DISPLAY_FLAG_DEFAULT } else { 0 };
        }
        let now = (streamed, selected, displays);
        if self.sent.as_ref() == Some(&now) {
            return vec![];
        }
        self.sent = Some(now.clone());
        vec![HostMsg::DisplayList { streamed, selected, displays: now.2 }]
    }
}

/// An id for the display the system calls `path` (unique per display): the same one every time, never
/// 0 and not in `taken`.
pub fn stable_id(path: &str, taken: &[u32]) -> u32 {
    // FNV-1a.
    let mut id = path.bytes().fold(0x811C_9DC5u32, |h, b| (h ^ b.to_ascii_lowercase() as u32).wrapping_mul(0x0100_0193));
    while id == 0 || taken.contains(&id) {
        id = id.wrapping_add(1);
    }
    id
}

/// Tells displays apart that share vendor, model and name (two of the same monitor), given each with
/// the path the system knows it by: "DELL U2720Q (1)" and "(2)". Numbered by path, not by place on
/// the desktop, so a number stays with its connector while the same monitors are connected.
pub fn distinct_names(displays: &mut [(MacDisplay, String)]) {
    let key = |d: &MacDisplay| (d.vendor, d.model, d.name.clone());
    let all: Vec<_> = displays.iter().map(|(d, path)| (key(d), path.to_ascii_lowercase())).collect();
    for (i, (d, _)) in displays.iter_mut().enumerate() {
        let (mine, path) = &all[i];
        let twins = all.iter().filter(|(k, _)| k == mine).count();
        if twins > 1 {
            let n = 1 + all.iter().filter(|(k, p)| k == mine && p < path).count();
            d.name = format!("{} ({n})", if d.name.is_empty() { "Display" } else { &d.name });
        }
    }
}

/// List order: left to right (§3.5).
fn ordered(mut displays: Vec<MacDisplay>) -> Vec<MacDisplay> {
    displays.sort_by_key(|d| (d.x, d.y, d.id));
    displays.truncate(LIST_MAX);
    displays
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display(id: u32, x: i32, serial: u32) -> MacDisplay {
        let flags = if x == 0 { DISPLAY_FLAG_MAIN } else { 0 };
        MacDisplay { id, flags, x, width: 1920, height: 1080, vendor: 7, model: 9, serial, name: format!("Screen {serial}"), ..Default::default() }
    }

    fn two() -> Vec<MacDisplay> {
        vec![display(2, 1920, 22), display(1, 0, 11)]
    }

    /// (kind, ids): a list as (streamed, selected), a change as (display, reason, requested).
    fn short(m: &[HostMsg]) -> Vec<String> {
        m.iter()
            .map(|m| match m {
                HostMsg::DisplayList { streamed, selected, displays } => {
                    format!("list {streamed} {selected} {:?}", displays.iter().map(|d| d.id).collect::<Vec<_>>())
                }
                HostMsg::DisplayChanged { display_id, reason, requested } => format!("changed {display_id} {reason} {requested}"),
                m => format!("{m:?}"),
            })
            .collect()
    }

    fn started() -> SessionDisplays {
        let mut s = SessionDisplays::new(true, two());
        assert_eq!(s.target(), Some(1), "the main display");
        assert_eq!(short(&s.captured(1)), ["list 1 0 [1, 2]"], "left to right, no DisplayChanged");
        s
    }

    #[test]
    fn selecting_switches_then_answers() {
        let mut s = started();
        assert!(s.select(2).is_empty(), "answered with the new capture");
        assert_eq!(s.target(), Some(2));
        assert_eq!(short(&s.captured(2)), ["list 2 2 [1, 2]", "changed 2 0 2"]);
        // The streamed one again: at once, nothing new to list.
        assert_eq!(short(&s.select(2)), ["changed 2 0 2"]);
        // Back to automatic.
        assert!(s.select(0).is_empty());
        assert_eq!(short(&s.captured(1)), ["list 1 0 [1, 2]", "changed 1 0 0"]);
        // The default's own display, chosen: only the selection changed.
        assert_eq!(short(&s.select(1)), ["list 1 1 [1, 2]", "changed 1 0 1"]);
    }

    #[test]
    fn unknown_displays_change_nothing() {
        let mut s = started();
        assert_eq!(short(&s.select(9)), ["changed 1 1 9"]);
        assert_eq!(s.target(), Some(1));
    }

    #[test]
    fn a_failed_switch_puts_the_previous_choice_back() {
        let mut s = started();
        s.select(1);
        // Listed, but its capture doesn't start.
        assert!(s.select(2).is_empty() && s.needs_switch() && s.switching());
        s.give_up();
        assert_eq!((s.target(), s.switching()), (Some(1), false));
        assert_eq!(short(&s.captured(1)), ["changed 1 1 2"]);
        // Capture showed another display than asked for.
        s.select(2);
        assert_eq!(short(&s.captured(1)), ["changed 1 1 2"]);
        assert!(!s.needs_switch());
    }

    #[test]
    fn a_requested_display_that_goes_away_first_is_unavailable() {
        let mut s = started();
        s.select(2);
        s.refresh(vec![display(1, 0, 11)]);
        assert_eq!(s.target(), Some(1));
        assert_eq!(short(&s.captured(1)), ["list 1 0 [1]", "changed 1 1 2"]);
    }

    #[test]
    fn unplug_during_a_switch_returns_to_the_previous_non_primary() {
        let mut s = started();
        s.select(2);
        s.captured(2);
        let mut three = two();
        three.push(display(3, -1920, 33));
        s.refresh(three);
        s.select(3);
        assert!(s.refresh(two()).is_empty());
        assert_eq!(s.target(), Some(2));
        assert_eq!(short(&s.captured(2)), ["list 2 2 [1, 2]", "changed 2 1 3"]);
    }

    #[test]
    fn a_display_that_cannot_be_captured_is_not_tried_forever() {
        let mut s = started();
        let mut d = two();
        d[0].flags = DISPLAY_FLAG_MAIN;
        d[1].flags = 0;
        s.refresh(d.clone());
        assert!(s.needs_switch());
        s.captured(1);
        assert!(!s.needs_switch(), "the same displays");
        s.refresh(d.clone());
        assert!(!s.needs_switch());
        d[0].width = 2560;
        s.refresh(d);
        assert!(s.needs_switch(), "something changed: worth another try");
    }

    #[test]
    fn falls_back_and_returns_under_a_new_id() {
        let mut s = started();
        s.select(2);
        s.captured(2);
        assert!(s.refresh(vec![display(1, 0, 11)]).is_empty(), "comes with the new capture");
        assert_eq!(s.target(), Some(1));
        assert_eq!(short(&s.captured(1)), ["list 1 2 [1]", "changed 1 2 2"]);
        // Plugged in again: the same monitor, another id.
        s.refresh(vec![display(1, 0, 11), display(5, 1920, 22)]);
        assert_eq!(s.target(), Some(5));
        assert_eq!(short(&s.captured(5)), ["list 5 5 [1, 5]", "changed 5 3 5"]);
    }

    #[test]
    fn a_failed_restore_keeps_the_working_display_and_can_be_retried() {
        let mut s = started();
        s.select(2);
        s.captured(2);
        s.refresh(vec![display(1, 0, 11)]);
        assert!(!s.switching(), "the unplugged monitor isn't a usable fallback");
        s.captured(1);
        s.refresh(two());
        assert!(s.switching());
        s.give_up();
        assert_eq!(s.target(), Some(1));
        assert_eq!(short(&s.captured(1)), ["list 1 2 [1, 2]"]);
        assert!(s.refresh(two()).is_empty());
        assert!(!s.needs_switch());
        let mut changed = two();
        changed[0].y = -120;
        s.refresh(changed);
        assert_eq!(s.target(), Some(2));
        assert_eq!(short(&s.captured(2)), ["list 2 2 [1, 2]", "changed 2 3 2"]);
    }

    #[test]
    fn a_failed_pick_does_not_turn_a_missing_twin_into_its_sibling() {
        let mut s = SessionDisplays::new(true, twins(false, (1, 2)));
        s.captured(1);
        s.select(2);
        s.captured(2);
        let mut list = twins(false, (1, 2));
        list[1] = display(3, 3840, 33);
        s.refresh(list);
        s.captured(1);
        s.select(3);
        s.give_up();
        assert_eq!(short(&s.captured(1)), ["changed 1 1 3"]);
        s.refresh(twins(false, (1, 7)));
        assert_eq!(s.target(), Some(7));
    }

    #[test]
    fn a_new_main_display_is_reported_without_a_selection() {
        let mut s = started();
        let mut d = two();
        d[0].flags = DISPLAY_FLAG_MAIN;
        d[1].flags = 0;
        assert!(s.refresh(d).is_empty());
        assert_eq!(s.target(), Some(2));
        assert_eq!(short(&s.captured(2)), ["list 2 0 [1, 2]", "changed 2 5 0"]);
    }

    #[test]
    fn lists_are_sent_only_when_they_change() {
        let mut s = started();
        assert!(s.refresh(two()).is_empty());
        assert!(s.captured(1).is_empty(), "a capture restart on the same display");
        let mut d = two();
        d[0].width = 2560;
        assert_eq!(short(&s.refresh(d)), ["list 1 0 [1, 2]"]);
        let Some((_, _, list)) = &s.sent else { panic!() };
        assert_eq!(list.iter().map(|d| d.flags & DISPLAY_FLAG_DEFAULT != 0).collect::<Vec<_>>(), [true, false]);
    }

    /// Two of the same monitor, as the Windows host lists them: no serial number. `swapped`: the
    /// right one was moved to the left in the display settings.
    fn twins(swapped: bool, ids: (u32, u32)) -> Vec<MacDisplay> {
        let d = |id, x| MacDisplay { id, x, vendor: 4268, model: 17000, name: "DELL U2720Q".into(), width: 3840, height: 2160, ..Default::default() };
        let (a, b) = if swapped { (3840, 0) } else { (0, 3840) };
        let mut v = vec![(d(ids.0, a), "\\\\?\\DISPLAY#DELA0EC#uid4352".to_string()), (d(ids.1, b), "\\\\?\\DISPLAY#DELA0EC#uid4353".to_string())];
        if swapped {
            v.reverse(); // Windows lists them in no particular order
        }
        distinct_names(&mut v);
        ordered(v.into_iter().map(|(d, _)| d).collect())
    }

    #[test]
    fn identical_monitors_are_told_apart_after_reconnecting() {
        let names = |l: &[MacDisplay]| l.iter().map(|d| (d.id, d.name.clone())).collect::<Vec<_>>();
        let first = twins(false, (1, 2));
        assert_eq!(names(&first), [(1, "DELL U2720Q (1)".into()), (2, "DELL U2720Q (2)".into())]);
        assert_eq!(names(&twins(true, (1, 2))), [(2, "DELL U2720Q (2)".into()), (1, "DELL U2720Q (1)".into())], "the number stays with its connector");

        for swapped in [false, true] {
            // Another connection, and other ids: only the name tells them apart then.
            let again = twins(swapped, (11, 12));
            assert_eq!(DisplayIdentity::of(&first[0]).find(&again), Some(11), "swapped: {swapped}");
            assert_eq!(DisplayIdentity::of(&first[1]).find(&again), Some(12), "swapped: {swapped}");
        }
        // Other displays keep their names, also one of the same name from another maker.
        let mut v: Vec<_> = twins(false, (1, 2)).into_iter().chain(two()).map(|d| (d, String::new())).collect();
        let before = v.clone();
        distinct_names(&mut v);
        assert_eq!(v, before);
    }

    #[test]
    fn an_unplugged_twin_is_not_taken_for_the_other() {
        let mut s = SessionDisplays::new(true, twins(false, (1, 2)));
        s.captured(1);
        s.select(2);
        s.captured(2);
        // Alone, the other one is just "DELL U2720Q".
        let mut left = twins(false, (1, 2));
        left.truncate(1);
        left[0].name = "DELL U2720Q".into();
        s.refresh(left);
        assert_eq!(short(&s.captured(1)), ["list 1 2 [1]", "changed 1 2 2"], "went away, not came back");
        // On another connector, so under another id.
        s.refresh(twins(false, (1, 7)));
        assert_eq!(s.target(), Some(7));
        assert_eq!(short(&s.captured(7)), ["list 7 7 [1, 7]", "changed 7 3 7"]);
    }

    #[test]
    fn ids_are_stable_and_distinct() {
        let a = stable_id("\\\\?\\DISPLAY#DEL4268#5&1&0&UID4352", &[]);
        assert_eq!(a, stable_id("\\\\?\\display#del4268#5&1&0&uid4352", &[]));
        assert_ne!(a, stable_id("\\\\?\\DISPLAY#DEL4268#5&1&0&UID4353", &[]));
        assert_eq!(stable_id("x", &[stable_id("x", &[])]), stable_id("x", &[]) + 1);
    }

    #[test]
    fn viewers_without_the_capability_hear_nothing() {
        let mut s = SessionDisplays::new(false, two());
        assert!(s.captured(1).is_empty() && s.select(2).is_empty() && s.refresh(vec![display(1, 0, 11)]).is_empty());
        assert_eq!(s.target(), Some(1));
        // The main display can still change under it.
        s.refresh(vec![]);
        assert_eq!(s.target(), None);
    }
}
