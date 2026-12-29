//! What the helper sees on the desktop with the prompt or the lock screen, and the numbers it gives to the
//! windows there (docs/PROTOCOL.md §10.4, docs/design/SECURE_DESKTOP.md, "Who checks what"). Without Windows
//! calls: `win::helper` asks Windows.
//!
//! The helper runs as SYSTEM in the session at the PC's screen, only while a secure screen is up. It is the only
//! part that can see which window is in front there.

use super::pipe_b::Tick;
use super::wire::Why;

/// The desktop's own window can be gone for a moment when one prompt follows another. Only after this long
/// without `Winlogon` is it over. In ms.
pub const AWAY: Tick = 1000;

/// One window of one process. Windows uses its numbers again, so the time the process began is part of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    pub id: u64,
    pub pid: u32,
    pub began: u64,
}

/// A process: its number, and when it began.
pub type Process = (u32, u64);

/// The display that a window is on, in the desktop's pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Display {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Which of Windows' programs a window belongs to: by its file in System32, never by a name alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Program {
    /// `consent.exe`
    Prompt = 1,
    /// `LogonUI.exe`
    Lock = 2,
    /// `Utilman.exe`
    AccessibilityMenu = 3,
}

/// One look at the desktop.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Look {
    /// The desktop that gets the input is `Winlogon`; false: `Default`, the normal one, where also the clock is. None: any
    /// other, for example a screen saver's, or Windows doesn't say. Then a field with letters can be behind it.
    pub winlogon: Option<bool>,
    /// It is `Screen-saver`. Any program can make one with that name.
    pub saver: bool,
    /// Every visible window there. None as the program: any other.
    pub windows: Vec<(Window, Option<Program>)>,
    /// The one that gets the keys, and where it is.
    pub front: Option<(Window, Display)>,
}

/// What the helper makes of it, for the service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    /// Nobody knows. Never the desktop.
    Unknown,
    /// Neither the desktop with prompts and the lock screen nor the normal one has the input: the set-up
    /// window's, or one that any program made. Or Windows doesn't say. Never the desktop.
    Other,
    /// A screen saver's desktop has the input. A key ends that, and says nothing about what is behind it.
    Saver,
    /// The normal desktop has had the input for `for_ms`.
    Elsewhere { for_ms: u32 },
    /// Something on that desktop keeps picture and input away.
    Blocked(Why),
    /// Only this program has windows there, and it gets the input. `prompt` is the number of its window.
    Open { program: Program, pid: u32, prompt: u64 },
}

impl View {
    /// The process of the prompt in front, if there is one.
    pub fn prompt_pid(self) -> Option<u32> {
        match self {
            View::Open { program: Program::Prompt, pid, .. } => Some(pid),
            _ => None,
        }
    }
}

/// What the numbers are for: a new one each time any of it changes.
type Shown = (Window, Display, Program);

impl Look {
    /// Nothing but the name of the desktop with the input is known.
    pub fn at(desktop: &str) -> Self {
        Look { winlogon: is_winlogon(desktop), saver: desktop.eq_ignore_ascii_case("Screen-saver"), ..Look::default() }
    }

    /// For what somebody at the PC presses: if Windows doesn't say which desktop it is, it can be this one. A key that
    /// ends a screen saver goes to the saver.
    pub fn may_be_here(&self) -> bool {
        self.winlogon != Some(false) && !self.saver
    }
}

/// `Look::winlogon`, by the name of the desktop with the input.
fn is_winlogon(desktop: &str) -> Option<bool> {
    match desktop {
        d if d.eq_ignore_ascii_case("Winlogon") => Some(true),
        d if d.eq_ignore_ascii_case("Default") => Some(false),
        _ => None,
    }
}

pub struct Helper<R> {
    random: R,
    shown: Option<(Shown, u64)>,
    /// When the normal desktop got the input.
    away: Option<Tick>,
}

impl<R: FnMut() -> u64> Helper<R> {
    /// `random` gives numbers that nobody can guess.
    pub fn new(random: R) -> Self {
        Helper { random, shown: None, away: None }
    }

    pub fn look(&mut self, l: &Look, now: Tick) -> View {
        if l.winlogon != Some(false) {
            self.away = None;
        }
        let shown = match l.winlogon {
            None if l.saver => Err(View::Saver),
            None => Err(View::Other),
            Some(false) => Err(View::Elsewhere { for_ms: now.saturating_sub(*self.away.get_or_insert(now)).min(u32::MAX.into()) as u32 }),
            Some(true) => one_program(l),
        };
        let shown = match shown {
            Ok(s) => s,
            Err(v) => {
                // Whatever comes to the front next gets a new number, also if it is the same window again.
                self.shown = None;
                return v;
            }
        };
        let prompt = match self.shown {
            Some((s, n)) if s == shown => n,
            _ => {
                // 0 means "no window".
                let n = loop {
                    let n = (self.random)();
                    if n != 0 {
                        break n;
                    }
                };
                self.shown = Some((shown, n));
                n
            }
        };
        View::Open { program: shown.2, pid: shown.0.pid, prompt }
    }

    /// The program that the window in front belongs to.
    pub fn process(&self) -> Option<Process> {
        self.shown.map(|((w, _, _), _)| (w.pid, w.began))
    }

    /// The number of the window in front, and its display.
    pub fn prompt(&self) -> Option<(u64, Display)> {
        self.shown.map(|((_, d, _), n)| (n, d))
    }
}

/// A picture of the display would show every window on it, so one other window is enough to stop.
fn one_program(l: &Look) -> Result<Shown, View> {
    if l.windows.iter().any(|(_, p)| p.is_none()) {
        return Err(View::Blocked(Why::OtherWindow));
    }
    if l.windows.iter().any(|(_, p)| *p == Some(Program::AccessibilityMenu)) {
        return Err(View::Blocked(Why::AccessibilityMenu));
    }
    // Still being drawn, or nothing has the keys just now.
    let Some((front, display)) = l.front else { return Err(View::Unknown) };
    let Some((_, Some(program))) = l.windows.iter().find(|(w, _)| w.id == front.id && *w == front) else { return Err(View::Unknown) };
    if l.windows.iter().any(|(w, p)| (w.pid, w.began, *p) != (front.pid, front.began, Some(*program))) {
        // Both of Windows' programs at once: which of them the person means isn't clear.
        return Err(View::Blocked(Why::OtherWindow));
    }
    if display.width < 2 || display.height < 2 {
        return Err(View::Unknown);
    }
    Ok((front, display, *program))
}

/// The size of the picture for a display: even, and no larger than §10.4 allows.
pub fn picture_size(width: u32, height: u32) -> (u16, u16) {
    let (w, h) = (u64::from(width), u64::from(height));
    // The smaller of the two factors, as a fraction, and never larger than 1.
    let (num, den) = if w <= 3840 && h <= 2160 {
        (1, 1)
    } else if w * 2160 >= h * 3840 {
        (3840, w)
    } else {
        (2160, h)
    };
    let side = |n: u64| ((n * num / den) & !1).max(2) as u16;
    (side(w), side(h))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const FULL: Display = Display { x: 0, y: 0, width: 1920, height: 1080 };

    fn window(id: u64, pid: u32) -> Window {
        Window { id, pid, began: 7 }
    }
    fn up(program: Program) -> Look {
        let w = window(1, 100);
        Look { windows: vec![(w, Some(program)), (window(2, 100), Some(program))], front: Some((w, FULL)), ..Look::at("Winlogon") }
    }
    fn helper() -> Helper<impl FnMut() -> u64> {
        let mut n = 0;
        Helper::new(move || {
            n += 1;
            // Also what must not come out.
            if n % 2 == 1 { 0 } else { n }
        })
    }
    fn number(v: View) -> u64 {
        match v {
            View::Open { prompt, .. } => prompt,
            v => panic!("{v:?}"),
        }
    }

    #[test]
    fn a_window_keeps_its_number_while_it_is_in_front() {
        let (mut h, l) = (helper(), up(Program::Lock));
        let first = h.look(&l, 0);
        assert!(matches!(first, View::Open { program: Program::Lock, pid: 100, prompt } if prompt != 0));
        assert_eq!(h.look(&l, 1), first);
        let mut seen = vec![number(first)];
        let moved = Display { x: 1920, ..FULL };
        let w = window(1, 100);
        for (what, l) in [
            ("another window", Look { front: Some((window(2, 100), FULL)), ..l.clone() }),
            ("back again", l.clone()),
            ("another display", Look { front: Some((w, moved)), ..l.clone() }),
            ("another size", Look { front: Some((w, Display { width: 1280, ..FULL })), ..l.clone() }),
            ("the same numbers, a new process", {
                let w = Window { began: 8, ..w };
                Look { windows: vec![(w, Some(Program::Lock))], front: Some((w, FULL)), ..l.clone() }
            }),
        ] {
            let n = number(h.look(&l, 2));
            assert!(n != 0 && !seen.contains(&n), "{what}");
            assert_eq!(h.prompt().map(|p| p.0), Some(n));
            seen.push(n);
        }
    }

    /// Nothing that was on its way for the old number may count when the same window comes back.
    #[test]
    fn a_window_that_was_away_gets_a_new_number() {
        let l = up(Program::Lock);
        for gap in [
            Look { winlogon: None, ..l.clone() },
            Look { winlogon: Some(false), ..l.clone() },
            Look { front: None, ..l.clone() },
            Look { windows: vec![], ..l.clone() },
            Look { windows: [l.windows.clone(), vec![(window(9, 5), None)]].concat(), ..l.clone() },
        ] {
            let mut h = helper();
            let before = number(h.look(&l, 0));
            assert!(!matches!(h.look(&gap, 1), View::Open { .. }), "{gap:?}");
            assert_eq!(h.prompt(), None);
            assert_ne!(number(h.look(&l, 2)), before, "{gap:?}");
        }
    }

    /// Behind any other desktop, such as a screen saver's, the lock screen's field can still have letters.
    #[test]
    fn only_the_normal_desktop_is_elsewhere() {
        for (name, view) in [("Default", View::Elsewhere { for_ms: 0 }), ("default", View::Elsewhere { for_ms: 0 }), ("Screen-saver", View::Saver), ("Winlogon2", View::Other), ("", View::Other)] {
            assert_eq!(helper().look(&Look::at(name), 1), view, "{name}");
        }
        assert_eq!(is_winlogon("WinLogon"), Some(true));
        assert_eq!(["Winlogon", "Winlogon2", "", "Default", "Screen-saver"].map(|d| Look::at(d).may_be_here()), [true, true, true, false, false]);
    }

    #[test]
    fn any_other_window_stops_it() {
        let l = up(Program::Lock);
        let with = |p| Look { windows: [l.windows.clone(), vec![(window(9, 5), p)]].concat(), ..l.clone() };
        for (what, l, view) in [
            ("a program that nobody knows", with(None), View::Blocked(Why::OtherWindow)),
            ("the accessibility menu", with(Some(Program::AccessibilityMenu)), View::Blocked(Why::AccessibilityMenu)),
            ("a prompt and the lock screen", with(Some(Program::Prompt)), View::Blocked(Why::OtherWindow)),
            ("a second process of the same program", with(Some(Program::Lock)), View::Blocked(Why::OtherWindow)),
            ("both", Look { windows: vec![(window(8, 4), Some(Program::AccessibilityMenu)), (window(9, 5), None)], ..l.clone() }, View::Blocked(Why::OtherWindow)),
            ("in front, but not in the list", Look { front: Some((window(3, 100), FULL)), ..l.clone() }, View::Unknown),
            ("no size", Look { front: Some((window(1, 100), Display::default())), ..l.clone() }, View::Unknown),
            ("nothing there yet", Look { winlogon: Some(true), ..Look::default() }, View::Unknown),
            ("Windows doesn't say", Look::default(), View::Other),
        ] {
            assert_eq!(helper().look(&l, 0), view, "{what}");
        }
    }

    #[test]
    fn it_says_for_how_long_another_desktop_has_the_input() {
        let (mut h, away) = (helper(), Look { winlogon: Some(false), ..Look::default() });
        assert_eq!(h.look(&away, 5000), View::Elsewhere { for_ms: 0 });
        assert_eq!(h.look(&away, 5900), View::Elsewhere { for_ms: 900 });
        // Not knowing for a moment starts it again.
        h.look(&Look::default(), 6000);
        assert_eq!(h.look(&away, 7000), View::Elsewhere { for_ms: 0 });
    }

    #[test]
    fn pictures_are_even_and_not_too_large() {
        for (display, picture) in [
            ((1920, 1080), (1920, 1080)),
            ((1367, 769), (1366, 768)),
            ((3840, 2160), (3840, 2160)),
            ((5120, 2880), (3840, 2160)),
            ((5120, 1440), (3840, 1080)),
            ((2160, 3840), (1214, 2160)),
            ((3, 90_000), (2, 2160)),
            ((u32::MAX, u32::MAX), (2160, 2160)),
        ] {
            assert_eq!(picture_size(display.0, display.1), picture, "{display:?}");
        }
    }
}
