//! Every display at once (§13), with a viewer that sorts what it gets by stream.

use super::*;
use crate::protocol::{CAP_DISPLAYS, CAP_HOST_STATE, DISPLAY_FLAG_MAIN};
use crate::streams::{wrap, From, Msg, CAP_STREAMS, REASON_ASKED, REASON_FAILED, REASON_FULL, REASON_NO_DISPLAY, REASON_TAKEN};
use crate::viewer::session as viewer;
use std::collections::VecDeque;

/// What the viewer got about a stream, short.
#[derive(Debug, Clone, PartialEq)]
enum Got {
    Open(u32),
    Closed(u8),
    Config(u16),
    /// The sharp layer's (§3.1), and one of its frames.
    SharpConfig(u16),
    Sharp(Vec<u8>),
    /// Capture time, and whether it is a keyframe.
    Frame(u64, bool),
    List { streamed: u32, ids: Vec<u32> },
    Changed(u32, u8),
    /// DisplayInfo: the preference and the width.
    Info(u8, u16),
}

struct Many {
    v: Viewer,
    desk: Fake,
    got: std::collections::BTreeMap<u8, VecDeque<Got>>,
    caps: Option<u8>,
}

const ALL: u32 = CAP_H264_420 | CAP_DISPLAYS | CAP_STREAMS;

/// Three displays of 2560x1440 next to each other, and room for all of them.
fn desk() -> Fake {
    let desk = two_displays();
    let third = MacDisplay { id: 3, x: 5120, ..desk.desk().displays[1].clone() };
    desk.desk().displays.push(third);
    desk.desk().more = Some(More { streams: 7, pixels_per_second: || More::GRAPHICS_CARD });
    desk
}

fn open(stream: u8, display: u32) -> Vec<u8> {
    Msg::Open { stream, display, view_w: 1280, view_h: 720 }.encode()
}

fn close(stream: u8) -> Vec<u8> {
    Msg::Close { stream }.encode()
}

impl Many {
    fn new(desk: &Fake, caps: u32) -> Many {
        Many::with(desk, Viewer::new(desk, caps))
    }

    fn with(desk: &Fake, v: Viewer) -> Many {
        Many { v, desk: desk.clone(), got: Default::default(), caps: None }
    }

    fn send(&mut self, pt: &[u8]) {
        let r = self.v.sealer.seal(pt);
        self.v.s.write_all(&r).unwrap();
    }

    fn take(&mut self) {
        let pt = self.v.opener.read_record(&mut self.v.s, &mut Vec::new()).unwrap().to_vec();
        let (stream, inner) = match Msg::decode(&pt, From::Host) {
            Some(Msg::Data { stream, inner }) => (stream, inner),
            Some(Msg::State { stream, open, display, reason }) => {
                return self.got.entry(stream).or_default().push_back(if open { Got::Open(display) } else { Got::Closed(reason) });
            }
            Some(Msg::Caps { max }) => return self.caps = Some(max),
            _ => (0, &pt[..]),
        };
        let got = match HostMsg::decode(inner.to_vec()).unwrap() {
            HostMsg::ServerHello { config: c, .. } | HostMsg::VideoConfig(c) => Got::Config(c.width),
            HostMsg::SharpLayerConfig(c) => Got::SharpConfig(c.width),
            HostMsg::VideoFrame { flags, data, .. } if flags & FRAME_FLAG_SHARP != 0 => Got::Sharp(data),
            HostMsg::VideoFrame { capture_time_us, flags, .. } => Got::Frame(capture_time_us, flags & FRAME_FLAG_KEYFRAME != 0),
            HostMsg::DisplayList { streamed, displays, .. } => Got::List { streamed, ids: displays.iter().map(|d| d.id).collect() },
            HostMsg::DisplayChanged { display_id, reason, .. } => Got::Changed(display_id, reason),
            HostMsg::DisplayInfo { preference, mode_w, .. } => Got::Info(preference, mode_w),
            _ => return,
        };
        self.got.entry(stream).or_default().push_back(got);
    }

    /// The next thing about this stream.
    fn next(&mut self, stream: u8) -> Got {
        loop {
            if let Some(g) = self.got.entry(stream).or_default().pop_front() {
                return g;
            }
            self.take();
        }
    }

    /// Everything the host sends until it answers a Ping.
    fn settle(&mut self) {
        self.v.send(ClientMsg::Ping { client_time_us: 77 });
        loop {
            let pt = self.v.opener.read_record(&mut self.v.s, &mut Vec::new()).unwrap().to_vec();
            if matches!(HostMsg::decode(pt.clone()), Ok(HostMsg::Pong { .. })) {
                return;
            }
            assert!(!matches!(HostMsg::decode(pt.clone()), Ok(HostMsg::VideoFrame { .. })) && !pt.starts_with(&[crate::streams::DATA]), "a picture");
        }
    }

    /// The main stream runs.
    fn begin(&mut self) -> &mut Many {
        assert!(matches!(self.next(0), Got::Config(1920)));
        assert!(matches!(self.next(0), Got::List { streamed: 1, .. }));
        assert_eq!(self.next(0), Got::Frame(1000, true));
        self
    }

    /// Opens a display and waits for its first picture.
    fn opened(&mut self, stream: u8, display: u32) -> &mut Many {
        self.send(&open(stream, display));
        assert_eq!([self.next(stream), self.next(stream)], [Got::Open(display), Got::Config(1280)]);
        assert!(matches!(self.next(stream), Got::Frame(us, true) if us / 1000 == u64::from(display)));
        self
    }

    fn show(&self, display: u32, us: u64) {
        self.desk.desk().others.get_mut(&display).unwrap().pictures.push(us);
    }

    fn running(&self) -> Vec<u32> {
        self.desk.desk().others.iter().filter(|(_, o)| o.running > 0).map(|(k, _)| *k).collect()
    }

    fn end(mut self) {
        self.v.stop.store(true, Ordering::SeqCst);
        self.v.join();
        assert_eq!(self.running(), [0u32; 0], "a capture outlived the session");
    }
}

/// Somebody at this computer has to allow it first: a further display waits for that like the main one.
#[test]
fn a_further_display_waits_for_the_answer_too() {
    let desk = desk();
    desk.desk().allows = Some(Allows::Nothing);
    let mut v = Many::new(&desk, ALL);
    assert!(matches!((v.next(0), v.next(0)), (Got::Config(1920), Got::List { streamed: 1, .. })));
    v.send(&open(1, 2));
    assert_eq!(v.next(1), Got::Open(2));
    let point = wrap(1, &ClientMsg::MouseMove { x: 0.5, y: 0.5 }.encode());
    for _ in 0..3 {
        v.send(&point);
        thread::sleep(Duration::from_millis(50));
        v.settle();
    }
    assert!(v.running().is_empty() && desk.desk().moved_on.is_empty());

    desk.desk().allows = Some(Allows::ToWatch);
    assert!(matches!((v.next(1), v.next(1)), (Got::Config(1280), Got::Frame(_, true))));
    v.send(&point);
    v.show(2, 9001);
    assert_eq!(v.next(1), Got::Frame(9001, false));
    assert!(desk.desk().moved_on.is_empty(), "only to watch");

    desk.desk().allows = Some(Allows::Everything);
    desk.wait("the answer", |d| d.recovered == 1);
    v.send(&point);
    desk.wait("the pointer", |d| !d.moved_on.is_empty());
    v.end();
}

/// A connection for the file window (§15.1) has no picture, whatever it asks for.
#[test]
fn a_connection_only_for_files_opens_no_stream() {
    let (dir, files) = looks("streams");
    {
        let (all, mut d) = (desk(), files.desk());
        let mut all = all.desk();
        (d.displays, d.others, d.more) = (std::mem::take(&mut all.displays), std::mem::take(&mut all.others), all.more.take());
    }
    let mut v = Viewer::files(&files, FileOptions::default(), Arc::new(Here { shows: AtomicBool::new(true), said: Default::default() }));
    assert!(matches!((v.recv(), v.recv(), v.recv()), (HostMsg::ServerHello { .. }, HostMsg::HostType(_), HostMsg::File(_))));
    let r = v.sealer.seal(&open(1, 2));
    v.s.write_all(&r).unwrap();
    v.join();
    let d = files.desk();
    assert!(d.pipelines == 0 && d.others.values().all(|o| o.running == 0));
    drop(d);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Hybrid mode is one setting, and each display has a sharp layer of its own.
#[test]
fn every_display_gets_sharp() {
    let desk = desk();
    desk.desk().hevc444 = true;
    let mut v = Many::with(&desk, Viewer::in_mode(&desk, ALL | CAP_HEVC_444, 2));
    assert_eq!([v.next(0), v.next(0)], [Got::Config(1920), Got::SharpConfig(1920)]);
    assert!(matches!(v.next(0), Got::List { streamed: 1, .. }));
    assert_eq!(v.next(0), Got::Frame(1000, true));
    desk.wait("the main one asked", |d| d.sharpened == 1);
    desk.desk().sharp.push(Ok(Some(vec![1])));
    assert_eq!(v.next(0), Got::Sharp(vec![1]));
    v.send(&open(1, 2));
    assert_eq!([v.next(1), v.next(1), v.next(1)], [Got::Open(2), Got::Config(1280), Got::SharpConfig(1280)]);
    assert!(matches!(v.next(1), Got::Frame(_, true)));
    desk.wait("the other one asked", |d| d.sharpened == 2);
    desk.desk().sharp.push(Ok(Some(vec![2])));
    assert_eq!(v.next(1), Got::Sharp(vec![2]));
    // Fast mode holds for both.
    v.v.send(ClientMsg::SetMode { mode: 0, bitrate_kbps: 0, max_fps: 0 });
    assert_eq!([v.next(0), v.next(1)], [Got::Config(1920), Got::Config(1280)]);
    assert!(matches!((v.next(0), v.next(1)), (Got::Frame(_, true), Got::Frame(_, true))));
    v.end();
}

#[test]
fn every_display_has_a_stream_of_its_own() {
    let desk = desk();
    let mut v = Many::new(&desk, ALL);
    v.begin();
    assert_eq!(v.caps, Some(7));
    v.opened(1, 2).opened(2, 3);
    // Each picture goes to its own stream, and only there.
    v.show(3, 9001);
    assert_eq!(v.next(2), Got::Frame(9001, false));
    v.show(2, 9002);
    assert_eq!(v.next(1), Got::Frame(9002, false));
    desk.desk().pictures.push(9003);
    assert_eq!(v.next(0), Got::Frame(9003, false));

    // Its size and its keyframes are its own too.
    v.send(&wrap(2, &ClientMsg::RequestKeyframe.encode()));
    assert_eq!(v.next(2), Got::Frame(9001, true));
    v.send(&wrap(1, &ClientMsg::ViewSize { view_w: 640, view_h: 360 }.encode()));
    assert_eq!([v.next(1), v.next(1)], [Got::Config(640), Got::Frame(9002, true)]);

    // One pointer for all of them.
    v.send(&wrap(2, &ClientMsg::MouseMove { x: 0.25, y: 0.5 }.encode()));
    v.send(&wrap(2, &ClientMsg::MouseMove { x: 0.5, y: 0.5 }.encode()));
    v.v.send(ClientMsg::MouseButton { button: 0, down: true });
    desk.wait("the press", |d| d.input == [InputEvent::MouseButton { button: 0, down: true }]);
    assert_eq!(desk.desk().moved_on, [("TEST-3".into(), true, 0.25, 0.5), ("TEST-3".into(), false, 0.5, 0.5)]);
    desk.wait("the pointer's places", |d| d.pointer == (true, vec![(1, "TEST-2".into(), 0.25), (2, "TEST-3".into(), 0.5)]));

    // Closing one leaves the others; its number and its display can be used again.
    v.send(&close(1));
    v.send(&close(1));
    assert_eq!(v.next(1), Got::Closed(REASON_ASKED));
    assert_eq!(v.running(), [3]);
    v.settle();
    v.opened(1, 2);
    v.end();
}

#[test]
fn what_the_host_refuses() {
    let desk = desk();
    desk.desk().more = Some(More { streams: 1, pixels_per_second: || More::GRAPHICS_CARD });
    let mut v = Many::new(&desk, ALL);
    v.begin();
    for (display, reason) in [(1, REASON_TAKEN), (77, REASON_NO_DISPLAY)] {
        v.send(&open(5, display));
        assert_eq!(v.next(5), Got::Closed(reason), "display {display}");
    }
    v.opened(1, 2);
    v.send(&open(1, 3)); // the number is in use: dropped
    for (stream, display, reason) in [(2, 2, REASON_TAKEN), (3, 3, REASON_FULL)] {
        v.send(&open(stream, display));
        assert_eq!(v.next(stream), Got::Closed(reason), "display {display}");
    }
    // Messages for a stream that isn't there, or that may not go in one, change nothing.
    for m in [wrap(9, &ClientMsg::RequestKeyframe.encode()), wrap(1, &ClientMsg::ReleaseAll.encode()), wrap(1, &open(4, 3)), Msg::Focus { stream: 12 }.encode()] {
        v.send(&m);
    }
    v.settle();
    v.end();

    // Two fit, three wouldn't leave each other 15 pictures a second.
    let desk = self::desk();
    desk.desk().more = Some(More { streams: 7, pixels_per_second: || (1920 * 1080 + 1280 * 720) * 15 });
    let mut v = Many::new(&desk, ALL);
    v.begin().opened(1, 2);
    v.send(&open(2, 3));
    assert_eq!(v.next(2), Got::Closed(REASON_FULL));
    v.end();
}

/// Power commands and the privacy screen (§12) are about the whole computer, so never in an envelope.
#[test]
fn no_stream_carries_a_power_command() {
    let _turn = crate::host::power::tests::my_turn();
    let (desk, power) = (desk(), Arc::new(crate::host::power::tests::FakeDesk::default()));
    desk.desk().power = Some(power.clone());
    let mut v = Many::new(&desk, ALL | crate::protocol::CAP_POWER);
    v.begin().opened(1, 2);
    for m in [ClientMsg::PowerCommand { action: 3 }, ClientMsg::PrivacySwitch { on: 1 }, ClientMsg::PrivacySwitch { on: 0 }] {
        v.send(&wrap(1, &m.encode()));
    }
    v.settle();
    thread::sleep(Duration::from_millis(100));
    v.settle();
    v.end();
    assert!(power.done.lock().unwrap().is_empty() && power.hid_nothing_after.lock().unwrap().is_empty());
}

#[test]
fn a_display_that_fails_costs_only_its_window() {
    let desk = desk();
    desk.desk().dead = Some(3);
    let mut v = Many::new(&desk, ALL);
    v.begin().opened(1, 2);
    v.send(&open(2, 3));
    assert_eq!([v.next(2), v.next(2)], [Got::Open(3), Got::Closed(REASON_FAILED)]);
    // Even a bug in the video code.
    desk.desk().others.get_mut(&2).unwrap().broken = true;
    assert_eq!(v.next(1), Got::Closed(REASON_FAILED));
    desk.desk().pictures.push(5000);
    assert_eq!(v.next(0), Got::Frame(5000, false));
    assert!(v.got.values().all(VecDeque::is_empty));
    v.end();
}

#[test]
fn the_main_window_goes_first() {
    use crate::protocol::DISPLAY_REASON_SELECTED;
    let desk = desk();
    let mut v = Many::new(&desk, ALL);
    v.begin().opened(1, 2);
    v.v.send(ClientMsg::SelectDisplay { display_id: 2 });
    assert_eq!(v.next(1), Got::Closed(REASON_TAKEN));
    assert!(v.got[&0].is_empty(), "the other one ends first");
    assert_eq!(v.running(), [0u32; 0]);
    assert_eq!([v.next(0), v.next(0)], [Got::Config(1920), Got::List { streamed: 2, ids: vec![1, 2, 3] }]);
    assert_eq!(v.next(0), Got::Changed(2, DISPLAY_REASON_SELECTED));
    assert!(matches!(v.next(0), Got::Frame(_, true)));
    v.opened(1, 1);
    v.end();
}

#[test]
fn displays_come_and_go() {
    let desk = desk();
    let mut v = Many::new(&desk, ALL);
    v.begin().opened(1, 2).opened(2, 3);
    // The second moved: its capture starts again, for a pointer that lands in the right place.
    desk.desk().displays[2].y = 300;
    assert_eq!(v.next(2), Got::Frame(3002, true));
    assert_eq!(desk.desk().others[&2].started, 1);
    let gone = desk.desk().displays.remove(1);
    assert_eq!(v.next(1), Got::Closed(REASON_NO_DISPLAY));
    // An older list has all three too.
    while v.next(0) != (Got::List { streamed: 1, ids: vec![1, 3] }) {}
    desk.desk().displays.insert(1, gone);
    while v.next(0) != (Got::List { streamed: 1, ids: vec![1, 2, 3] }) {}
    v.opened(1, 2);
    v.end();
}

#[test]
fn the_main_window_can_be_closed_and_opened_again() {
    let desk = desk();
    let mut v = Many::new(&desk, ALL);
    v.begin().opened(1, 2);
    v.send(&close(0));
    v.send(&close(0));
    assert_eq!([v.next(0), v.next(0)], [Got::Closed(REASON_ASKED), Got::List { streamed: 0, ids: vec![1, 2, 3] }]);
    desk.wait("the pointer", |d| !d.pointer.0);
    // Its display is free for another stream meanwhile; the main one takes it back.
    v.opened(2, 1);
    v.show(2, 8000);
    assert_eq!(v.next(1), Got::Frame(8000, false));
    v.send(&open(0, 0));
    v.send(&open(0, 0));
    assert_eq!(v.next(0), Got::Open(1));
    assert_eq!(v.next(2), Got::Closed(REASON_TAKEN));
    assert_eq!([v.next(0), v.next(0)], [Got::Config(1280), Got::List { streamed: 1, ids: vec![1, 2, 3] }]);
    assert!(matches!(v.next(0), Got::Frame(_, true)));
    v.settle();
    v.end();
}

#[test]
fn no_stream_sends_a_picture_of_a_locked_computer() {
    let desk = desk();
    let mut v = Many::new(&desk, ALL | CAP_HOST_STATE);
    v.begin().opened(1, 2).opened(2, 3);
    v.v.send(ClientMsg::Key { hid_usage: 4, down: true });
    desk.wait("the key", |d| d.input.len() == 1);
    desk.desk().screen = Some(Screen::AdminPrompt);
    desk.wait("everything let go", |d| d.input.last() == Some(&InputEvent::ReleaseAll) && d.others.values().all(|o| o.running == 0));
    desk.desk().pictures.push(6000);
    v.send(&wrap(1, &ClientMsg::MouseMove { x: 0.5, y: 0.5 }.encode()));
    v.settle();
    thread::sleep(Duration::from_millis(100));
    v.settle();
    assert_eq!(desk.desk().moved_on, []);
    // All of them go on, with a keyframe.
    desk.desk().screen = None;
    assert_eq!([v.next(1), v.next(2)], [Got::Frame(2002, true), Got::Frame(3002, true)]);
    loop {
        if matches!(v.next(0), Got::Frame(_, true)) {
            break;
        }
    }
    v.end();
}

/// Whichever secure screen it is, and on whichever display: the host itself refuses it.
#[test]
fn a_secure_screen_takes_no_input_on_any_display() {
    let desk = desk();
    let mut v = Many::new(&desk, ALL);
    v.begin().opened(1, 2).opened(2, 3);
    let (at, key) = (ClientMsg::MouseMove { x: 0.5, y: 0.5 }.encode(), |down| ClientMsg::Key { hid_usage: 4, down });
    for s in [Screen::Protected, Screen::AdminPrompt, Screen::LockClock, Screen::Lock] {
        desk.desk().screen = Some(s);
        let n = desk.desk().retries;
        desk.wait("two more looks at the screen", |d| d.retries >= n + 2);
        desk.desk().input.clear();
        v.send(&wrap(1, &at));
        v.send(&wrap(2, &at));
        v.v.send(key(true));
        v.v.send(key(false));
        desk.wait("the release", |d| !d.input.is_empty());
        let d = desk.desk();
        assert_eq!((&d.moved_on[..], &d.input[..]), (&[][..], &[InputEvent::Key { usage: 4, down: false }][..]), "{s:?}");
    }
    desk.desk().screen = None;
    desk.wait("the desktop", |d| d.recovered == 1);
    v.send(&wrap(1, &at));
    v.send(&wrap(2, &at));
    desk.wait("both displays again", |d| d.moved_on.len() == 2);
    v.end();
}

/// Everything about a display that isn't the main one, also with the pointer's display left of it.
#[test]
fn touch_and_pen_on_another_display() {
    use crate::pointer::{Contact, PenState, Phase, PEN_IN_RANGE};
    let desk = desk();
    desk.desk().displays[1].x = -2560;
    let mut v = Many::new(&desk, ALL);
    v.begin();
    let touch = |phase| ClientMsg::Touch(vec![Contact { id: 4, phase, x: 0.5, y: 0.25, pressure: 9 }]);
    let on = |stream: u8, m: &ClientMsg| wrap(stream, &m.encode());
    let hover = PenState { flags: PEN_IN_RANGE, x: 0.75, ..PenState::GONE };
    v.send(&on(1, &touch(Phase::Down))); // nothing there yet
    v.opened(1, 2).opened(2, 3);
    v.send(&on(1, &touch(Phase::Down)));
    v.send(&on(2, &ClientMsg::Pen(hover)));
    v.v.send(touch(Phase::Down));
    desk.wait("the main one's own", |d| d.input.len() == 1);
    let down = |phase| InputEvent::Touch(vec![Contact { id: 4, phase, x: 0.5, y: 0.25, pressure: 9 }]);
    assert_eq!(std::mem::take(&mut desk.desk().pointed_on), [(1, "TEST-2".into(), down(Phase::Down)), (2, "TEST-3".into(), InputEvent::Pen(hover))]);
    assert!(desk.desk().left.is_empty());

    // One display moves, one is unplugged: what is on it ends there, and nowhere else.
    desk.desk().displays[2].y = 300;
    desk.wait("the one that moved", |d| d.left == [2]);
    desk.desk().displays.remove(1);
    assert_eq!(v.next(1), Got::Closed(REASON_NO_DISPLAY));
    desk.wait("the one that is gone", |d| d.left == [2, 1]);
    v.send(&on(1, &touch(Phase::Up)));

    // While the screen takes no input, only the end of a touch gets through.
    desk.desk().screen = Some(Screen::AdminPrompt);
    desk.wait("everything let go", |d| d.input.last() == Some(&InputEvent::ReleaseAll));
    v.send(&on(2, &touch(Phase::Down)));
    v.send(&on(2, &touch(Phase::Up)));
    desk.wait("the end", |d| !d.pointed_on.is_empty());
    assert_eq!(desk.desk().pointed_on, [(2, "TEST-3".into(), down(Phase::Up))]);
    // Closed windows are over as well, also the main one.
    v.send(&close(0));
    desk.wait("the main one", |d| d.left == [2, 1, 0]);
    v.send(&close(2));
    desk.wait("the last one", |d| d.left == [2, 1, 0, 2]);
    v.end();
}

/// The first display is a 4K monitor at 150 % that was fitted to the viewer.
fn fitted() -> (Many, crate::host::fit::switch::tests::Fake) {
    let (desk, monitors) = fitted_desk();
    desk.desk().more = Some(More { streams: 7, pixels_per_second: || More::GRAPHICS_CARD });
    let mut v = Many::new(&desk, ALL);
    v.v.laptop();
    v.until(0, |g| matches!(g, Got::Frame(..)));
    assert_eq!(monitors.pc().monitors[0].mode.w, 1920);
    (v, monitors)
}

impl Many {
    fn until(&mut self, stream: u8, f: impl Fn(&Got) -> bool) {
        while !f(&self.next(stream)) {}
    }
}

#[test]
fn a_fitted_display_gets_its_own_mode_back_first() {
    let (mut v, monitors) = fitted();
    v.send(&open(1, 2));
    assert_eq!(v.next(1), Got::Open(2));
    assert_eq!(monitors.pc().monitors[0].mode.w, 3840, "before the other one is shown");
    v.until(1, |g| matches!(g, Got::Frame(..)));
    // The viewer hears what holds, and can't change it now.
    v.until(0, |g| *g == Got::Info(4, 3840));
    v.v.send(ClientMsg::SetDisplayPreference { mode: 1 });
    v.until(0, |g| *g == Got::Info(4, 3840));
    assert_eq!(monitors.pc().flashes, 2);
    // Both windows closed one after the other and opened again: nothing changes in between.
    v.send(&close(0));
    v.until(0, |g| *g == Got::Closed(REASON_ASKED));
    v.send(&open(0, 0));
    v.until(0, |g| matches!(g, Got::Frame(..)));
    assert_eq!(monitors.pc().flashes, 2);
    // One display again: it fits again.
    v.send(&close(1));
    v.until(0, |g| *g == Got::Info(0, 1920));
    assert_eq!(monitors.pc().flashes, 3);
    v.end();
}

fn width_and_switches(monitors: &crate::host::fit::switch::tests::Fake) -> (u32, u32) {
    let pc = monitors.pc();
    (pc.monitors[0].mode.w, pc.flashes)
}

/// The viewer asks again and again for a display that it can't have. The monitor mustn't switch each time.
#[test]
fn a_refused_display_leaves_the_fitted_one_alone() {
    let (desk, monitors) = fitted_desk();
    desk.desk().more = Some(More { streams: 7, pixels_per_second: || 1 });
    let mut v = Many::new(&desk, ALL);
    v.v.laptop();
    v.until(0, |g| matches!(g, Got::Frame(..)));
    for (display, reason) in [(2, REASON_FULL), (77, REASON_NO_DISPLAY), (1, REASON_TAKEN)] {
        v.send(&open(1, display));
        assert_eq!(v.next(1), Got::Closed(reason));
        v.settle();
        assert_eq!(width_and_switches(&monitors), (1920, 1));
    }
    v.end();
}

#[test]
fn a_display_that_fails_switches_the_fitted_one_once() {
    let (mut v, monitors) = fitted();
    v.desk.desk().dead = Some(2);
    for _ in 0..2 {
        v.send(&open(1, 2));
        v.until(1, |g| *g == Got::Closed(REASON_FAILED));
        assert_eq!(width_and_switches(&monitors), (3840, 2));
    }
    v.end();
}

#[test]
fn the_main_window_closed_before_the_others_open() {
    let (mut v, monitors) = fitted();
    v.send(&close(0));
    v.send(&open(1, 2));
    v.send(&open(2, 1));
    assert_eq!([v.next(1), v.next(2)], [Got::Open(2), Got::Open(1)]);
    assert_eq!(monitors.pc().monitors[0].mode.w, 3840);
    v.end();
}

#[test]
fn a_game_doesnt_keep_the_other_displays_away() {
    let (mut v, monitors) = fitted();
    monitors.pc().game = true;
    v.send(&open(1, 2));
    assert_eq!(v.next(1), Got::Open(2));
    assert_eq!(monitors.pc().monitors[0].mode.w, 1920);
    assert_eq!(monitors.pc().flashes, 1);
    v.end();
}

#[test]
fn only_viewers_that_know_it_get_several() {
    // Without the capability, or on a computer that can't.
    for (caps, more) in [(ALL & !CAP_STREAMS, true), (ALL & !CAP_DISPLAYS, true), (ALL, false)] {
        let desk = desk();
        if !more {
            desk.desk().more = None;
        }
        let mut v = Many::new(&desk, caps);
        while !matches!(v.next(0), Got::Frame(..)) {}
        v.send(&open(1, 2));
        v.send(&close(0));
        v.settle();
        assert_eq!((v.caps, v.running()), (None, vec![]));
        v.end();
    }
    // One display: the offer is there, for when another one is plugged in.
    let desk = desk();
    desk.desk().displays.truncate(1);
    let mut v = Many::new(&desk, ALL);
    v.begin();
    assert_eq!(v.caps, Some(7));
    let more = MacDisplay { id: 2, x: 2560, flags: 0, ..desk.desk().displays[0].clone() };
    assert_eq!(desk.desk().displays[0].flags, DISPLAY_FLAG_MAIN);
    desk.desk().displays.push(more);
    assert_eq!(v.next(0), Got::List { streamed: 1, ids: vec![1, 2] });
    v.opened(1, 2);
    v.end();
}

#[test]
fn a_view_only_session_sees_all_and_touches_none() {
    use crate::cloud::{Direction, Permissions};
    let desk = desk();
    let perms = Permissions { control: false, clipboard: Direction::Off, files: Direction::Off, audio: false, ..Default::default() };
    let mut v = Many::with(&desk, Viewer::with(&desk, ALL, Some(grant(perms)), None));
    v.begin().opened(1, 2);
    v.send(&wrap(1, &ClientMsg::MouseMove { x: 0.5, y: 0.5 }.encode()));
    v.send(&wrap(1, &ClientMsg::RequestKeyframe.encode()));
    assert!(matches!(v.next(1), Got::Frame(_, true)));
    assert_eq!(desk.desk().moved_on, []);
    v.end();
}

#[test]
fn a_viewer_that_leaves_ends_all_of_them() {
    let desk = desk();
    let mut v = Many::new(&desk, ALL);
    v.begin().opened(1, 2).opened(2, 3);
    v.v.s.shutdown(std::net::Shutdown::Both).unwrap();
    v.v.join();
    assert_eq!(v.running(), [0u32; 0]);
    assert!(desk.desk().finished);
}

/// A window's own part, as each platform's viewer has it.
struct Window;

impl crate::net::PairingUi for Window {
    fn confirm(&self, _: &crate::net::PairPrompt) -> bool {
        false
    }
    fn dismiss(&self) {}
}

struct Desktop(Mutex<crate::config::Store>);

impl viewer::Platform for Desktop {
    fn post(&self, _: viewer::Event) {}
    fn store(&self) -> &Mutex<crate::config::Store> {
        &self.0
    }
    fn pairing(&self) -> Arc<dyn crate::net::PairingUi> {
        Arc::new(Window)
    }
    fn keyboard_caps(&self) -> u32 {
        0
    }
    fn clipboard_on(&self) -> bool {
        false
    }
    fn sound(&self) -> Option<Arc<dyn viewer::Sound>> {
        None
    }
    fn connected(&self, _: &crate::net::Connection, _: viewer::SkSetup) -> Arc<dyn viewer::Extras> {
        Arc::new(Window)
    }
}

impl viewer::Extras for Window {
    fn incoming(&self, _: HostMsg) {}
    fn ready(&self) {}
    fn ended(&self, _: bool) {}
}

/// The real viewer's session, up to what its windows are told to draw.
#[test]
fn a_real_viewer_shows_them_all() {
    use crate::render_queue::{RenderQueue, RenderReceiver};
    use crate::viewer::panes::Pane;
    use viewer::{Connector, RenderCmd, Session, Shared, Source, Start, Target};
    let desk = desk();
    let mut v = Viewer::new(&desk, ALL | crate::protocol::CAP_UDP_VIDEO);
    let random = || crate::identity::Identity::generate().public();
    let (sealer, opener) = (std::mem::replace(&mut v.sealer, Sealer::new(&random())), std::mem::replace(&mut v.opener, Opener::new(&random())));
    let conn = crate::net::Connection::after_handshake(v.s.try_clone().unwrap(), sealer, opener);

    let connector = Connector {
        target: Target::Connect("host".into()),
        identity: crate::identity::Identity::generate(),
        pin_target: "host".into(),
        pin_fallback: None,
        hello: ClientMsg::ClientHello { version: 2, codec_caps: 0, view_w: 1920, view_h: 1080, mode: 0, max_fps: 60, client_name: "me".into() },
        prefer_tailscale: false,
        incoming: None,
    };
    let start = Start { host_label: "Host".into(), connect_label: "Host".into(), mode: crate::protocol::Mode::Fast, paused: false, view_override: None };
    let shared = Arc::new(Shared::new(&connector, start));
    viewer::start_input_thread(shared.clone(), || {});
    shared.panes(|p| p.turn(true));
    let (tx, main_rx) = RenderQueue::channel();
    let dir = crate::cloud::store::temp_dir("all-displays");
    let platform = Arc::new(Desktop(Mutex::new(crate::config::Store::open(Some(dir.clone())).0)));
    let s = Session { connector, shared: shared.clone(), tx, platform };
    let session = thread::spawn(move || viewer::run_connection(&s, conn, viewer::SkSetup { usable: 0, usb: false, host_label: "Host".into() }));

    let wait = |what: &str, ok: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(5);
        while !ok() {
            assert!(Instant::now() < end, "{what}");
            thread::sleep(Duration::from_millis(5));
        }
    };
    // The windows open, and only then the host is asked.
    wait("windows for two displays", &|| shared.panes(|p| p.sides().len()) == 2);
    assert!(desk.desk().others.values().all(|o| o.running == 0));
    let sides = shared.panes(|p| p.sides());
    let rx: Vec<RenderReceiver<RenderCmd>> = sides.iter().map(|s| s.receiver().unwrap()).collect();
    for s in &sides {
        *s.feed.view.lock().unwrap() = (1280, 720, 60);
    }
    shared.panes(|_| ());
    wait("a path for each", &|| sides.iter().all(|s| s.feed.stats.udp_video.load(Ordering::SeqCst)) && shared.stats.udp_video.load(Ordering::SeqCst));

    // Each picture comes to its window: the fake encoder writes when it was taken.
    let shown = |rx: &RenderReceiver<RenderCmd>, n: usize| {
        let (mut out, mut config, end) = (Vec::new(), 0, Instant::now() + Duration::from_secs(5));
        while out.len() < n {
            assert!(Instant::now() < end, "{} pictures of {n}", out.len());
            let mut batch = Vec::new();
            rx.recv_batch(&mut batch, Some(Duration::from_millis(20)));
            for c in batch {
                match c {
                    RenderCmd::Config { cfg, .. } => config = cfg.width,
                    RenderCmd::Frame { keyframe, data, .. } => out.push((keyframe, data)),
                    _ => {}
                }
            }
        }
        (config, out)
    };
    for r in &rx {
        let (width, pictures) = shown(r, 1);
        assert_eq!(width, 1280);
        assert!(pictures[0].0, "it starts with a keyframe");
    }
    // One more keyframe can come late: the first one over UDP.
    desk.desk().others.get_mut(&3).unwrap().pictures.push(9001);
    let new = 9001u64.to_be_bytes();
    while shown(&rx[1], 1).1.iter().all(|p| p.1 != new) {}
    for r in [&rx[0], &main_rx] {
        let mut batch = Vec::new();
        r.recv_batch(&mut batch, Some(Duration::from_millis(50)));
        assert!(!batch.iter().any(|c| matches!(c, RenderCmd::Frame { data, .. } if *data == new)), "only to its own window");
    }

    // The pointer goes from one to the next, also during a drag.
    let at = |i: usize| Source { shared: shared.clone(), pane: Pane::Side(sides[i].clone()) };
    shared.send(at(0).pointer(0.5, 0.5).unwrap());
    desk.wait("the pointer", |d| d.moved_on.last().is_some_and(|m| m.0 == "TEST-2" && m.2 == 0.5));
    shared.send(at(0).pointer(1.25, 0.5).unwrap());
    desk.wait("the drag", |d| d.moved_on.last().is_some_and(|m| m.0 == "TEST-3" && m.2 == 0.25));

    // Its window is closed: only that display stops.
    assert!(shared.panes(|p| p.close(&Pane::Side(sides[0].clone()))));
    desk.wait("one less", |d| d.others[&2].running == 0 && d.others[&3].running == 1);
    assert_eq!(at(0).pointer(0.5, 0.5), None);
    assert!(shared.panes(|p| p.close(&Pane::Main)));
    desk.wait("the main one, too", |d| !d.pointer.0);
    shared.quit();
    session.join().unwrap();
    v.join();
    desk.wait("the end", |d| d.others.values().all(|o| o.running == 0));
    let _ = std::fs::remove_dir_all(dir);
}
