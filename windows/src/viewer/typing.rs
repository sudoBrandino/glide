//! "Type the clipboard" (docs/PROTOCOL.md §3.6): this computer's text, typed on the other one as if by hand, for
//! fields that take no paste. What is typed, what the person is asked first, how fast it goes, and what
//! ends it. The Mac's counterpart: `ClipboardTyping`.

use super::power::Question;
use crate::protocol::{ClientMsg, HostType, InputText};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// More is a job for pasting or for a file.
pub const MAX_CHARS: usize = 5000;
/// So many characters go at once, and then nothing for `PACE`: about 400 a second. Programs keep up, and what
/// is still on its way when somebody stops it is little.
const PIECE: usize = 20;
const PACE: Duration = Duration::from_millis(50);
/// A PC types one UTF-16 unit after another (`host::typist`) and needs a little less than this for each.
const PC_UNIT: Duration = Duration::from_millis(22);
/// After the menu or the question the session's window has the keyboard again within this time, or nothing is typed.
const START: Duration = Duration::from_secs(1);
/// After so long without an event, what is held was let go of somewhere else.
const HELD: Duration = Duration::from_secs(5);
const RETURN: u16 = 0x28;
const TAB: u16 = 0x2B;

pub const STARTED: &str = "Typing the clipboard. Any key or click stops it";
pub const STOPPED: &str = "Stopped typing. The rest of the clipboard wasn’t typed";
/// The other computer didn't see all of it arrive.
pub const MISSING: &str = "Some of the typed text may be missing. Compare it with the original";

#[derive(Clone, PartialEq, Eq)]
enum Step {
    Text(InputText),
    Key(u16),
}

impl Step {
    /// How long the other computer has for it.
    fn time(&self, host: Option<HostType>) -> Duration {
        let units = match self {
            Step::Text(t) => t.as_str().encode_utf16().count() as u32,
            Step::Key(_) => 1,
        };
        if matches!(host, Some(HostType::Mac | HostType::Linux)) { PACE } else { PACE.max(PC_UNIT * units) }
    }
}

/// What will be typed, settled when it was chosen. Never logged, like everything that is typed.
#[derive(Clone, PartialEq, Eq)]
pub struct Text {
    steps: VecDeque<Step>,
    breaks: usize,
    tabs: usize,
}

impl std::fmt::Debug for Text {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Text")
    }
}

/// A new character surely begins with `b`.
fn begins(a: char, b: char) -> bool {
    a != '\u{200D}' && matches!(b, '\0'..='\u{2FF}' | '\u{370}'..='\u{482}' | '\u{48A}'..='\u{590}' | '\u{3041}'..='\u{3096}' | '\u{30A0}'..='\u{A4CF}' | '\u{AC00}'..='\u{D7A3}')
}

/// `b` belongs to the character before it.
fn joins(a: char, b: char) -> bool {
    let flag = |c| matches!(c, '\u{1F1E6}'..='\u{1F1FF}');
    a == '\u{200D}'
        || flag(a) && flag(b)
        || matches!(b, '\u{200D}' | '\u{300}'..='\u{36F}' | '\u{1AB0}'..='\u{1AFF}' | '\u{1DC0}'..='\u{1DFF}' | '\u{20D0}'..='\u{20FF}' | '\u{FE00}'..='\u{FE0F}' | '\u{FE20}'..='\u{FE2F}' | '\u{1F3FB}'..='\u{1F3FF}' | '\u{E0020}'..='\u{E007F}')
}

/// Pieces of a line, which has only characters that `InputText` allows.
fn pieces(line: &str) -> Vec<InputText> {
    let (mut out, mut piece, mut chars) = (vec![], String::new(), 0);
    let mut cut = 0; // where a character begins, for a piece that gets too long
    let mut last = '\0';
    for c in line.chars() {
        if chars >= PIECE && begins(last, c) {
            out.push(std::mem::take(&mut piece));
            (chars, cut) = (0, 0);
        }
        if !piece.is_empty() && !joins(last, c) {
            cut = piece.len();
        }
        if piece.len() + c.len_utf8() > InputText::MAX_BYTES {
            let rest = piece.split_off(if cut == 0 { piece.len() } else { cut });
            chars = rest.chars().count();
            out.push(std::mem::replace(&mut piece, rest));
            cut = 0;
        }
        piece.push(c);
        chars += 1;
        last = c;
    }
    out.push(piece);
    out.into_iter().filter_map(InputText::new).collect()
}

impl Text {
    /// Err: nothing is typed, and the person is told why. A line break at the end is left out: whoever wants
    /// Return there can press it.
    pub fn new(clipboard: &str) -> Result<Text, String> {
        let s = clipboard.replace("\r\n", "\n");
        let s: String = s
            .chars()
            .map(|c| if matches!(c, '\r' | '\u{B}' | '\u{85}' | '\u{2028}' | '\u{2029}') { '\n' } else { c })
            .filter(|c| matches!(c, '\n' | '\t') || InputText::allows(*c))
            .collect();
        let s = s.trim_end_matches('\n');
        if s.is_empty() {
            return Err("There is no text on the clipboard".into());
        }
        let n = s.chars().count();
        if n > MAX_CHARS {
            return Err(format!("The clipboard has {n} characters. That is too much to type: {MAX_CHARS} is the most"));
        }
        let mut t = Text { steps: VecDeque::new(), breaks: 0, tabs: 0 };
        for (i, line) in s.split('\n').enumerate() {
            if i > 0 {
                t.steps.push_back(Step::Key(RETURN));
                t.breaks += 1;
            }
            for (i, part) in line.split('\t').enumerate() {
                if i > 0 {
                    t.steps.push_back(Step::Key(TAB));
                    t.tabs += 1;
                }
                t.steps.extend(pieces(part).into_iter().map(Step::Text));
            }
        }
        Ok(t)
    }

    /// How long it is, for a managed session's audit.
    pub fn bytes(&self) -> usize {
        self.steps.iter().map(|s| if let Step::Text(t) = s { t.as_str().len() } else { 1 }).sum()
    }

    /// Before keys are pressed that do more than type. None: it is only text.
    pub fn question(&self, host: &str) -> Option<Question> {
        let count = |n: usize, one: &str| match n {
            0 => None,
            1 => Some(format!("1 {one}")),
            _ => Some(format!("{n} {one}s")),
        };
        let has: Vec<_> = [count(self.breaks, "line break"), count(self.tabs, "tab")].into_iter().flatten().collect();
        let keys = match (self.breaks, self.tabs) {
            (0, 0) => return None,
            (_, 0) => "Return for each. That can send a message or run a command.",
            (0, _) => "Tab for each. That can go on to another field.",
            _ => "Return and Tab for them. That can send a message, run a command or go on to another field.",
        };
        let text = format!("It has {}. Glide presses {keys}\n\nAny key or click stops it.", has.join(" and "));
        Some(Question { title: format!("Type the clipboard on “{host}”?"), text, yes: "Type it", danger: false })
    }
}

/// How things are now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Now {
    /// The session's window that has the keyboard, with nothing of Glide's own open in it.
    pub window: Option<isize>,
    /// The other computer takes typed text, shows its desktop, and this session may control it.
    pub takes: bool,
    /// Which connection there is.
    pub connection: Option<u64>,
    pub host: Option<HostType>,
}

#[derive(Debug, Default, PartialEq)]
pub enum Next {
    /// Nothing is due.
    #[default]
    Wait,
    Send(Vec<ClientMsg>),
    /// It ended before the end of the text. The person is told, and the other computer gets `ReleaseAll`: it stops
    /// what it has of it.
    Stopped,
}

/// What a key or a button does while something is typed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Press {
    /// What it always does.
    Passes,
    /// Nothing: it only stopped the typing, or is held since then.
    Swallowed,
    /// The same, and it is as with `Next::Stopped`.
    Stops,
}

struct Run {
    text: VecDeque<Step>,
    window: isize,
    connection: u64,
    due: Instant,
    /// Until then the window may still be about to get the keyboard. None: typing has begun.
    starts: Option<Instant>,
}

/// The one text that is being typed, if any.
#[derive(Default)]
pub struct Typing {
    run: Option<Run>,
    /// What stopped it, and what was pressed since then, until all of it is let go of: so Ctrl+C types no "c".
    held: Vec<u32>,
    held_at: Option<Instant>,
    /// Some of it may be missing: said when it is over, so that nobody has to watch for it.
    missed: bool,
}

impl Typing {
    /// `connection`: the one it was chosen for.
    pub fn start(&mut self, text: Text, window: isize, connection: u64, now: Instant) {
        self.missed = false;
        self.run = Some(Run { text: text.steps, window, connection, due: now, starts: Some(now + START) });
    }

    pub fn is_on(&self) -> bool {
        self.run.is_some()
    }

    /// True: there was something left to type.
    pub fn stop(&mut self) -> bool {
        self.missed = false; // that the rest is missing is said anyway
        self.run.take().is_some()
    }

    /// The other computer didn't see all of a typed text arrive. True: say so now (`MISSING`).
    pub fn missed(&mut self) -> bool {
        self.missed = true;
        self.over_with_gaps()
    }

    /// Asked after `step`. True once: it is over, and `MISSING` has to be said.
    pub fn over_with_gaps(&mut self) -> bool {
        !self.is_on() && std::mem::take(&mut self.missed)
    }

    /// How long until `step` has something.
    pub fn due_in(&self, now: Instant) -> Option<Duration> {
        self.run.as_ref().map(|r| r.due.saturating_duration_since(now))
    }

    pub fn step(&mut self, here: Now, now: Instant) -> Next {
        let Some(r) = &mut self.run else { return Next::Wait };
        if here.connection != Some(r.connection) {
            self.stop();
            return Next::Wait; // the window says already that the connection is lost
        }
        if here.window != Some(r.window) || !here.takes {
            if r.starts.is_some_and(|t| now < t) {
                r.due = now + PACE;
                return Next::Wait;
            }
            self.stop();
            return Next::Stopped;
        }
        if now < r.due {
            return Next::Wait;
        }
        // Nothing may be held there: with Ctrl, text would be a shortcut.
        let mut out = if r.starts.take().is_some() { vec![ClientMsg::ReleaseAll] } else { vec![] };
        let next = r.text.pop_front();
        // From now on, not from when it was due: a pause isn't caught up on.
        r.due = now + next.as_ref().map_or(PACE, |s| s.time(here.host));
        match next {
            Some(Step::Text(t)) => out.push(ClientMsg::Text(t)),
            Some(Step::Key(hid_usage)) => out.extend([true, false].map(|down| ClientMsg::Key { hid_usage, down })),
            None => {}
        }
        if r.text.is_empty() {
            self.run = None;
        }
        Next::Send(out)
    }

    /// A key or a button of this computer (`what`: any number for it), before it does anything else.
    pub fn press(&mut self, what: u32, down: bool, now: Instant) -> Press {
        if self.held_at.replace(now).is_some_and(|t| now.saturating_duration_since(t) > HELD) {
            self.held.clear();
        }
        if !down {
            let held = self.held.len();
            self.held.retain(|w| *w != what);
            return if self.held.len() < held { Press::Swallowed } else { Press::Passes };
        }
        let stops = self.stop();
        if !stops && self.held.is_empty() {
            return Press::Passes;
        }
        if !self.held.contains(&what) {
            self.held.push(what);
        }
        if stops { Press::Stops } else { Press::Swallowed }
    }

    /// The keyboard went elsewhere: so do the releases of what is held.
    pub fn forget_held(&mut self) {
        self.held.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HERE: Now = Now { window: Some(7), takes: true, connection: Some(3), host: Some(HostType::Mac) };

    /// "ab|⏎|c": what is typed, with the keys.
    fn typed(s: &str) -> Vec<String> {
        steps(&Text::new(s).unwrap())
    }

    fn steps(t: &Text) -> Vec<String> {
        t.steps
            .iter()
            .map(|s| match s {
                Step::Text(t) => t.as_str().into(),
                Step::Key(RETURN) => "⏎".into(),
                Step::Key(_) => "⇥".into(),
            })
            .collect()
    }

    fn all(t: &mut Typing, mut now: Instant) -> Vec<ClientMsg> {
        let mut out = vec![];
        while t.is_on() {
            if let Next::Send(m) = t.step(HERE, now) {
                out.extend(m);
            }
            now += PACE;
        }
        out
    }

    #[test]
    fn what_is_typed() {
        assert_eq!(typed("abc"), ["abc"]);
        assert_eq!(typed("a\r\nb\rc\u{2028}d\u{B}e"), ["a", "⏎", "b", "⏎", "c", "⏎", "d", "⏎", "e"]);
        assert_eq!(typed("\n\ta\t\tb\n\n"), ["⏎", "⇥", "a", "⇥", "⇥", "b"], "no Return at the end");
        assert_eq!(typed("a\0\u{1B}[31m\u{F700}b"), ["a[31mb"], "no control characters");
        for nothing in ["", "\r\n\n", "\0\u{7F}"] {
            assert_eq!(Text::new(nothing), Err("There is no text on the clipboard".into()));
        }
        assert!(Text::new(&"é".repeat(MAX_CHARS)).is_ok() && Text::new(&("x".repeat(MAX_CHARS) + "\n")).is_ok());
        assert_eq!(Text::new(&"é".repeat(MAX_CHARS + 1)).unwrap_err(), "The clipboard has 5001 characters. That is too much to type: 5000 is the most");
    }

    #[test]
    fn in_small_pieces_that_keep_characters_whole() {
        assert_eq!(typed(&"0123456789".repeat(5)).iter().map(String::len).collect::<Vec<_>>(), [20, 20, 10]);
        for one in ["👩\u{200D}💻", "👍🏽", "🇩🇪", "e\u{301}", "字", "नि", "각"] {
            let s = one.repeat(60);
            let all = typed(&s);
            assert_eq!(all.concat(), s);
            assert!(all.iter().all(|p| p.len() <= InputText::MAX_BYTES), "{one}");
            if one != "नि" && one != "🇩🇪" {
                assert!(all.iter().all(|p| p.starts_with(one)), "{one}: {all:?}");
            }
        }
        let endless = format!("a{}", "\u{301}".repeat(400));
        assert_eq!(typed(&endless).concat(), endless);
    }

    #[test]
    fn asks_only_before_keys() {
        let q = |s: &str| Text::new(s).unwrap().question("STUDIO");
        assert_eq!(q("only text\n"), None);
        let one = q("a\nb").unwrap();
        assert_eq!((one.title.as_str(), one.yes), ("Type the clipboard on “STUDIO”?", "Type it"));
        assert_eq!(one.text, "It has 1 line break. Glide presses Return for each. That can send a message or run a command.\n\nAny key or click stops it.");
        assert!(q("a\tb\tc").unwrap().text.starts_with("It has 2 tabs. Glide presses Tab for each. That can go on"));
        assert!(q("a\tb\nc\nd").unwrap().text.starts_with("It has 2 line breaks and 1 tab. Glide presses Return and Tab for them."));
    }

    #[test]
    fn types_with_pauses() {
        let (mut t, now) = (Typing::default(), Instant::now());
        t.start(Text::new(&("x".repeat(25) + "\ny")).unwrap(), 7, 3, now);
        let text = |s: &str| ClientMsg::Text(InputText::new(s.into()).unwrap());
        assert_eq!(t.step(HERE, now), Next::Send(vec![ClientMsg::ReleaseAll, text(&"x".repeat(20))]));
        assert_eq!(t.step(HERE, now + PACE / 2), Next::Wait);
        assert_eq!(t.due_in(now), Some(PACE));
        let later = now + Duration::from_secs(5);
        assert_eq!(t.step(HERE, later), Next::Send(vec![text("xxxxx")]));
        assert_eq!(t.step(HERE, later), Next::Wait, "a pause isn't caught up on");
        let keys = [true, false].map(|down| ClientMsg::Key { hid_usage: RETURN, down });
        assert_eq!(all(&mut t, later + PACE), [&keys[..], &[text("y")]].concat());
        assert_eq!((t.step(HERE, later), t.stop(), t.due_in(later)), (Next::Wait, false, None), "done");
        assert_eq!(t.press(1, true, now), Press::Passes);
    }

    #[test]
    fn a_pc_gets_as_much_time_as_it_needs() {
        for host in [Some(HostType::Windows), Some(HostType::Unknown), None] {
            let (mut t, now) = (Typing::default(), Instant::now());
            t.start(Text::new(&("👋".repeat(20) + "\nab")).unwrap(), 7, 3, now);
            for due in [PC_UNIT * 40, PACE] {
                assert!(matches!(t.step(Now { host, ..HERE }, now), Next::Send(_)));
                assert_eq!(t.due_in(now), Some(due));
                t.run.as_mut().unwrap().due = now;
            }
        }
        assert!(PC_UNIT > crate::host::typist::GAP);
    }

    #[test]
    fn a_key_or_click_stops_it_and_does_nothing_else() {
        let (mut t, now) = (Typing::default(), Instant::now());
        let text = Text::new(&"x".repeat(100)).unwrap();
        t.start(text.clone(), 7, 3, now);
        t.step(HERE, now);
        assert_eq!(t.press(9, false, now), Press::Passes, "the key that chose it in the menu");
        assert!(t.is_on());
        assert_eq!(t.press(0xE0, true, now), Press::Stops);
        assert_eq!(t.step(HERE, now + PACE), Next::Wait);
        assert_eq!((t.press(0xE0, true, now), t.press(6, true, now), t.press(6, false, now)), (Press::Swallowed, Press::Swallowed, Press::Swallowed), "Ctrl+C");
        assert_eq!((t.press(0xE0, false, now), t.press(6, true, now), t.press(6, false, now)), (Press::Swallowed, Press::Passes, Press::Passes));
        // Its release went to another window.
        t.start(text, 7, 3, now);
        assert_eq!(t.press(1, true, now), Press::Stops);
        t.forget_held();
        assert_eq!(t.press(2, true, now), Press::Passes);
        // Or it was lost.
        t.start(Text::new("x").unwrap(), 7, 3, now);
        assert_eq!((t.press(1, true, now), t.press(2, true, now)), (Press::Stops, Press::Swallowed));
        assert_eq!(t.press(2, true, now + HELD * 2), Press::Passes);
    }

    #[test]
    fn ends_with_the_window_the_desktop_and_the_connection() {
        let now = Instant::now();
        let began = |begin: bool| {
            let mut t = Typing::default();
            t.start(Text::new(&"x".repeat(100)).unwrap(), 7, 3, now);
            if begin {
                assert!(matches!(t.step(HERE, now), Next::Send(_)));
            }
            t
        };
        for gone in [Now { window: None, ..HERE }, Now { window: Some(8), ..HERE }, Now { takes: false, ..HERE }] {
            let mut t = began(true);
            assert_eq!((t.step(gone, now), t.is_on()), (Next::Stopped, false), "{gone:?}: at once");
            assert_eq!(t.step(HERE, now + PACE), Next::Wait, "it doesn't go on");
            // Before the first piece the menu or the question may still be closing.
            let mut t = began(false);
            assert_eq!((t.step(gone, now), t.is_on()), (Next::Wait, true));
            assert!(matches!(t.step(HERE, now + PACE), Next::Send(_)));
            let mut t = began(false);
            assert_eq!(t.step(gone, now + START), Next::Stopped);
        }
        for other in [None, Some(4)] {
            for begin in [false, true] {
                let mut t = began(begin);
                assert_eq!((t.step(Now { connection: other, ..HERE }, now + PACE), t.is_on()), (Next::Wait, false));
            }
        }
    }

    #[test]
    fn what_is_missing_is_said_once_when_it_is_over() {
        let (mut t, now) = (Typing::default(), Instant::now());
        let text = Text::new(&"x".repeat(30)).unwrap();
        t.start(text.clone(), 7, 3, now);
        t.step(HERE, now);
        assert!(!t.missed() && !t.over_with_gaps(), "still typing");
        t.step(HERE, now + PACE);
        assert!(!t.is_on() && t.over_with_gaps() && !t.over_with_gaps());
        assert!(t.missed(), "the other computer is behind, or somebody typed on a phone's keyboard");
        t.start(text.clone(), 7, 3, now);
        t.missed();
        t.press(1, true, now);
        assert!(!t.over_with_gaps(), "stopped: that says enough");
        t.start(text, 7, 3, now);
        t.missed();
        t.step(Now { connection: None, ..HERE }, now);
        assert!(!t.over_with_gaps());
    }

    #[test]
    fn the_text_is_never_shown() {
        let t = Text::new("hunter2").unwrap();
        assert_eq!(t.bytes(), 7);
        assert_eq!(format!("{t:?}"), "Text");
        let mut run = Typing::default();
        run.start(t, 7, 3, Instant::now());
        assert!(!format!("{:?}", run.step(HERE, Instant::now())).contains("hunter2"));
    }
}
