//! What this PC can decode, and what to do when a decoder stops working. Platform independent and
//! unit-tested; `win::decoders` does the trying and `win::app` the decoding.
//!
//! Every PC decodes H.264: on the graphics card, or on the processor. HEVC needs a graphics card
//! that does it and, on most PCs, Microsoft's "HEVC Video Extensions". Glide finds out by decoding
//! short clips. That takes a moment, so the answer is kept (`decoders.json`) until the graphics
//! driver, the add-on, Windows or Glide changes. If a clip fails although the graphics card says that
//! it can do it, it may just have been a bad moment: that answer counts only until the next start.

use crate::protocol::{Codec, CAP_H264_420, CAP_HEVC_420, CAP_HEVC_444};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const FILE: &str = "decoders.json";
/// Without a graphics card that decodes, pictures wider than this take too long.
pub const PROCESSOR_WIDTH: u32 = 1920;
/// Microsoft's add-on in the Store.
pub const ADDON_LINK: &str = "ms-windows-store://pdp/?ProductId=9NMZLZ57R3T7";

/// What works on this PC.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    /// The graphics card decodes H.264. Otherwise the processor does.
    pub h264_card: bool,
    /// The graphics card decodes HEVC 4:2:0. On the processor it is slower than H.264, so that
    /// doesn't count.
    pub hevc: bool,
    /// And 4:4:4, for text in full color.
    pub hevc444: bool,
    /// The graphics card could decode HEVC, but Windows has no decoder for it: the add-on is missing.
    pub addon_missing: bool,
}

impl Found {
    /// The codecs for `ClientHello.codec_caps`. H.264 always: it is what hosts fall back to.
    pub fn caps(self) -> u32 {
        CAP_H264_420 | if self.hevc { CAP_HEVC_420 } else { 0 } | if self.sharp() { CAP_HEVC_444 } else { 0 }
    }

    /// Hybrid and Sharp work.
    pub fn sharp(self) -> bool {
        self.hevc && self.hevc444
    }

    /// Whatever the host sends, the processor has to decode it.
    pub fn on_processor(self) -> bool {
        !self.hevc && !self.h264_card
    }
}

/// The clips that are tried.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clip {
    H264,
    Hevc,
    Hevc444,
}

/// What Windows and the driver of the graphics card say they can do. None: they gave no answer.
#[derive(Clone, Copy, Debug)]
pub struct Says {
    /// Windows has a decoder for HEVC: the add-on is there.
    pub addon: bool,
    pub h264: Option<bool>,
    pub hevc: Option<bool>,
    pub hevc444: Option<bool>,
}

/// What came of trying.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tried {
    pub found: Found,
    /// Whatever is missing can't work on this PC. Otherwise a clip failed that should have worked:
    /// a game may have had the graphics card, or its driver was just starting.
    pub sure: bool,
}

/// Tries the clips with `plays`. One that fails gets a second chance, unless it can't work here.
pub fn try_out(says: Says, mut plays: impl FnMut(Clip) -> bool) -> Tried {
    let mut sure = true;
    let mut works = |clip, can: Option<bool>| {
        let cant = can == Some(false);
        let ok = plays(clip) || (!cant && plays(clip));
        sure &= ok || cant;
        ok
    };
    let h264_card = works(Clip::H264, says.h264);
    let hevc = says.addon && works(Clip::Hevc, says.hevc);
    let hevc444 = hevc && works(Clip::Hevc444, says.hevc444);
    Tried { found: Found { h264_card, hevc, hevc444, addon_missing: !says.addon && says.hevc == Some(true) }, sure }
}

/// The parts of `Found` that can fail in a session although their clips decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    H264Card,
    Hevc,
    Hevc444,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Trouble {
    /// Sessions in a row in which it stopped working.
    failed: u32,
    /// The last of them, in seconds since 1970.
    last: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Kept {
    /// The drivers, add-ons and versions it was found with.
    computer: String,
    found: Found,
    #[serde(default)]
    sure: bool,
    /// When, in seconds since 1970.
    #[serde(default)]
    when: u64,
    /// By `Part`.
    #[serde(default)]
    trouble: [Trouble; 3],
}

/// How long an answer counts in which something is missing for sure.
const DOUBT: Duration = Duration::from_secs(7 * 24 * 3600);
/// So many sessions in a row without a working picture: it isn't chance.
pub const HOPELESS: u32 = 2;
/// Then it gets one more session after this long.
const PAUSE: Duration = Duration::from_secs(24 * 3600);

impl Kept {
    /// Nothing better will come of trying again now.
    fn counts(&self, now: SystemTime) -> bool {
        self.found.sharp() || (self.sure && within(self.when, DOUBT, now))
    }

    /// What was found, without what keeps failing in sessions.
    fn usable(&self, now: SystemTime) -> Found {
        let fine = |p: Part| {
            let t = self.trouble[p as usize];
            t.failed < HOPELESS || !within(t.last, PAUSE, now)
        };
        let f = self.found;
        Found { h264_card: f.h264_card && fine(Part::H264Card), hevc: f.hevc && fine(Part::Hevc), hevc444: f.hevc444 && fine(Part::Hevc444), ..f }
    }
}

fn seconds(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// `then` is less than `d` ago. A time to come isn't: the clock was wrong, and trying again is cheap.
fn within(then: u64, d: Duration, now: SystemTime) -> bool {
    seconds(now).checked_sub(then).is_some_and(|ago| ago < d.as_secs())
}

fn read(dir: Option<&Path>) -> Option<Kept> {
    serde_json::from_slice(&std::fs::read(dir?.join(FILE)).ok()?).ok()
}

/// Losing it costs a moment at the next start, so errors don't matter.
fn write(dir: Option<&Path>, k: &Kept) {
    let Some(dir) = dir else { return };
    let tmp = dir.join(format!("{FILE}.{}.tmp", std::process::id()));
    let done = serde_json::to_vec(k).map_err(std::io::Error::from).and_then(|b| std::fs::write(&tmp, b)).and_then(|()| std::fs::rename(&tmp, dir.join(FILE)));
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Answer {
    pub found: Found,
    /// It was tested now, not known from before.
    pub new: bool,
    /// Something failed that should work: test again soon.
    pub doubt: bool,
}

/// What was found on this `computer` before, else what `test` finds now. `test` gives None if it
/// couldn't try anything, which is no answer to keep.
pub fn known_or(dir: Option<&Path>, computer: &str, now: SystemTime, test: impl FnOnce() -> Option<Tried>) -> Answer {
    let before = read(dir).filter(|k| k.computer == computer);
    if let Some(k) = before.as_ref().filter(|k| k.counts(now)) {
        return Answer { found: k.usable(now), new: false, doubt: false };
    }
    let Some(t) = test() else {
        return Answer { found: before.map(|k| k.usable(now)).unwrap_or_default(), new: true, doubt: true };
    };
    let k = Kept { computer: computer.into(), found: t.found, sure: t.sure, when: seconds(now), trouble: before.map(|k| k.trouble).unwrap_or_default() };
    write(dir, &k);
    Answer { found: k.usable(now), new: true, doubt: !k.counts(now) }
}

/// What is known about this `computer` without trying anything.
pub fn known(dir: Option<&Path>, computer: &str, now: SystemTime) -> Option<Found> {
    read(dir).filter(|k| k.computer == computer).map(|k| k.usable(now))
}

/// How a part of it did in a session: well (`failures` is 0), or not. After `HOPELESS` failures in a
/// row this PC doesn't use it for a day, so that not every session starts with a picture that fails.
pub fn went(dir: Option<&Path>, part: Part, failures: u32, now: SystemTime) {
    let Some(mut k) = read(dir) else { return };
    let t = &mut k.trouble[part as usize];
    if failures == 0 && t.failed == 0 {
        return;
    }
    *t = Trouble { failed: if failures == 0 { 0 } else { t.failed.saturating_add(failures) }, last: seconds(now) };
    write(dir, &k);
}

/// What to do about a decoder that failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    /// The same again: one error can come from the stream.
    Again,
    /// H.264 on the processor.
    Processor,
    /// HEVC without 4:4:4.
    Fast,
    /// Ask the host for H.264.
    H264,
}

impl Next {
    /// What it does without.
    pub fn gives_up(self) -> Option<Part> {
        match self {
            Next::Again => None,
            Next::Processor => Some(Part::H264Card),
            Next::Fast => Some(Part::Hevc444),
            Next::H264 => Some(Part::Hevc),
        }
    }
}

/// How a decoder failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// The graphics device is gone (a driver update or crash), and everything on it with it.
    Device,
    /// It couldn't be made.
    Making,
    /// It took the video and gave an error, or nothing.
    Decoding,
}

/// Watches the base decoder. The clips decoded, but a real stream can still be too much for it: a
/// bigger picture, or a driver that gives up later.
#[derive(Debug, Default)]
pub struct Watch {
    failed: Option<Instant>,
    /// Units given to a new decoder that has shown nothing yet, and since when.
    silent: Option<(u32, Instant)>,
    /// It went on like that for too long.
    mute: bool,
    shown: u32,
    /// The graphics device was replaced, or the PC woke up.
    disturbed: Option<Instant>,
    woke: Option<Instant>,
    /// What was given to a decoder last: its codec, whether the graphics card decodes it, and when.
    fed: Option<(Codec, bool, Instant)>,
    /// The graphics device was lost while the card decoded this.
    crashes: Vec<(Codec, Instant)>,
}

impl Watch {
    /// A second failure this soon after a new start is the decoder's fault.
    const SOON: Duration = Duration::from_secs(10);
    /// A graphics driver that has just come back may need this long until it decodes again.
    const SETTLES: Duration = Duration::from_secs(10);
    /// So many lost devices in this time, all with the same codec: it crashes the driver.
    const CRASHES: usize = 3;
    const CRASHES_IN: Duration = Duration::from_secs(120);
    /// Windows takes a few seconds to notice that the graphics card hangs.
    const HANGS: Duration = Duration::from_secs(5);
    /// A decoder may keep a picture or two back at first, but not this many for this long.
    const SILENT_UNITS: u32 = 10;
    const SILENT_FOR: Duration = Duration::from_secs(1);
    /// Pictures: about ten seconds of motion.
    const PROVEN: u32 = 600;

    /// A new decoder.
    pub fn start(&mut self) {
        (self.silent, self.mute, self.shown) = (None, false, 0);
    }

    /// It took a unit; `picture`: and gave a picture. True: it takes everything and shows nothing.
    pub fn took(&mut self, picture: bool, now: Instant) -> bool {
        self.shown = self.shown.saturating_add(picture as u32);
        if self.shown > 0 {
            return false;
        }
        let (n, since) = self.silent.get_or_insert((0, now));
        *n += 1;
        self.mute = *n >= Self::SILENT_UNITS && now.saturating_duration_since(*since) >= Self::SILENT_FOR;
        self.mute
    }

    /// True once for each decoder, when it has shown enough to say that it works.
    pub fn proven(&mut self) -> bool {
        let now = self.shown == Self::PROVEN;
        self.shown += now as u32;
        now
    }

    /// The graphics device was replaced, or the PC woke up: failures that follow don't count.
    pub fn disturbed(&mut self, at: Instant) {
        self.disturbed = self.disturbed.max(Some(at));
    }

    /// The PC woke up. Devices lost around that time say nothing about the codec.
    pub fn woke(&mut self, at: Instant) {
        self.disturbed(at);
        self.woke = Some(at);
        self.crashes.retain(|&(_, t)| t > at || at.duration_since(t) >= Self::SETTLES);
    }

    /// A decoder is about to get a picture. `card`: the graphics card decodes it.
    pub fn feeds(&mut self, codec: Codec, card: bool, now: Instant) {
        self.fed = Some((codec, card, now));
    }

    /// The graphics device was lost. Once is a driver update or a game. Again and again with the same
    /// codec, it is the codec, and the whole screen goes dark each time: do without it.
    pub fn device_lost(&mut self, now: Instant) -> Next {
        let ago = |t: Instant| now.saturating_duration_since(t);
        let Some((codec, card, fed)) = self.fed.take() else { return Next::Again };
        if !card || ago(fed) > Self::HANGS || self.woke.is_some_and(|t| ago(t) < Self::SETTLES) {
            return Next::Again;
        }
        self.crashes.retain(|&(c, t)| c == codec && ago(t) < Self::CRASHES_IN);
        self.crashes.push((codec, now));
        if self.crashes.len() < Self::CRASHES {
            return Next::Again;
        }
        self.crashes.clear();
        if codec == Codec::H264 { Next::Processor } else { Next::H264 }
    }

    /// It failed. `full`: 4:4:4. `card`: H.264 is decoded on the graphics card. One that couldn't be
    /// made, or never showed anything, gets no second chance: on a still screen it would take long to
    /// fail again.
    pub fn failed(&mut self, (codec, full): (Codec, bool), card: bool, fault: Fault, now: Instant) -> Next {
        if fault == Fault::Device || self.disturbed.is_some_and(|t| now.saturating_duration_since(t) < Self::SETTLES) {
            return Next::Again;
        }
        let again = self.failed.replace(now).is_some_and(|t| now.saturating_duration_since(t) < Self::SOON);
        if fault == Fault::Decoding && !again && !self.mute {
            return Next::Again;
        }
        let next = match codec {
            Codec::H264 if card => Next::Processor,
            Codec::H264 => return Next::Again,
            _ if full => Next::Fast,
            _ => Next::H264,
        };
        self.failed = None;
        next
    }
}

/// What each window shows now, when there is one for every display (docs/PROTOCOL.md §13). What works in
/// one of them works on this PC: another that fails at the same has no room left on the graphics card,
/// and the session doesn't give it up for that.
#[derive(Debug, Default)]
pub struct Showing(Vec<(isize, (Codec, bool), Instant)>);

impl Showing {
    pub const fn none() -> Showing {
        Showing(Vec::new())
    }

    /// `window` shows this kind from `now` on, or nothing any more.
    pub fn set(&mut self, window: isize, kind: Option<(Codec, bool)>, now: Instant) {
        self.0.retain(|s| s.0 != window);
        self.0.extend(kind.map(|k| (window, k, now)));
    }

    /// `next`, unless another window shows this kind. Where decoders fail only later, it has to have
    /// gone well for a while.
    pub fn unless_elsewhere(&self, window: isize, kind: (Codec, bool), fault: Fault, next: Next, now: Instant) -> Next {
        let long = if fault == Fault::Decoding { Watch::SOON } else { Duration::ZERO };
        let works = self.0.iter().any(|&(w, k, since)| w != window && k == kind && now.saturating_duration_since(since) >= long);
        if works { Next::Again } else { next }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("glide-decoding-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    const ALL: Found = Found { h264_card: true, hevc: true, hevc444: true, addon_missing: false };

    #[test]
    fn it_claims_what_works_and_always_h264() {
        assert_eq!(Found::default().caps(), CAP_H264_420);
        assert_eq!(ALL.caps(), CAP_H264_420 | CAP_HEVC_420 | CAP_HEVC_444);
        assert_eq!(Found { hevc444: false, ..ALL }.caps(), CAP_H264_420 | CAP_HEVC_420);
        assert_eq!(Found { hevc: false, ..ALL }.caps(), CAP_H264_420, "no 4:4:4 without 4:2:0");
        assert!(Found::default().on_processor() && !ALL.on_processor());
    }

    const POOR: Found = Found { h264_card: true, hevc: false, hevc444: false, addon_missing: false };
    const T: SystemTime = UNIX_EPOCH;

    fn day(n: f64) -> SystemTime {
        T + Duration::from_secs_f64((20_000.0 + n) * 24.0 * 3600.0)
    }

    fn sure(found: Found) -> Option<Tried> {
        Some(Tried { found, sure: true })
    }

    fn unsure(found: Found) -> Option<Tried> {
        Some(Tried { found, sure: false })
    }

    fn never() -> Option<Tried> {
        panic!("tested again")
    }

    #[test]
    fn a_clip_that_fails_once_is_tried_again() {
        let all = Says { addon: true, h264: Some(true), hevc: Some(true), hevc444: Some(true) };
        // How often each clip fails before it plays.
        let run = |says, fails: [u32; 3]| {
            let mut tries = [0; 3];
            let t = try_out(says, |c| {
                tries[c as usize] += 1;
                tries[c as usize] > fails[c as usize]
            });
            (t.found, t.sure, tries)
        };
        assert_eq!(run(all, [0, 0, 0]), (ALL, true, [1, 1, 1]));
        assert_eq!(run(all, [1, 1, 1]), (ALL, true, [2, 2, 2]), "a bad moment");
        assert_eq!(run(all, [0, 2, 0]), (POOR, false, [1, 2, 0]), "it should work, so this isn't sure");
        assert_eq!(run(all, [0, 0, 2]), (Found { hevc444: false, ..ALL }, false, [1, 1, 2]));
        assert_eq!(run(Says { hevc: None, ..all }, [0, 9, 0]), (POOR, false, [1, 2, 0]), "the driver gave no answer");
        // What the card can't do, or Windows has no decoder for, is missing for sure.
        assert_eq!(run(Says { hevc444: Some(false), ..all }, [0, 0, 9]), (Found { hevc444: false, ..ALL }, true, [1, 1, 1]));
        assert_eq!(run(Says { hevc: Some(false), ..all }, [0, 9, 0]), (POOR, true, [1, 1, 0]));
        assert_eq!(run(Says { addon: false, ..all }, [0, 0, 0]), (Found { addon_missing: true, ..POOR }, true, [1, 0, 0]));
        let nothing = Says { addon: false, h264: Some(false), hevc: Some(false), hevc444: Some(false) };
        assert_eq!(run(nothing, [9, 9, 9]), (Found::default(), true, [1, 0, 0]));
        assert_eq!(run(Says { hevc: Some(false), ..all }, [0, 0, 0]), (ALL, true, [1, 1, 1]), "what plays, works");
    }

    #[test]
    fn it_tests_once_and_again_when_something_changed() {
        let d = dir("once");
        let ask = |pc: &str, test: fn() -> Option<Tried>| known_or(Some(&d), pc, day(0.0), test);
        let answer = |found, new, doubt| Answer { found, new, doubt };
        assert_eq!(ask("driver 1", || None), answer(Found::default(), true, true), "nothing could be tried");
        assert_eq!(ask("driver 1", || sure(ALL)), answer(ALL, true, false));
        assert_eq!(ask("driver 1", never), answer(ALL, false, false));
        assert_eq!(ask("driver 2", || sure(Found::default())), answer(Found::default(), true, false));
        assert_eq!(ask("driver 2", never), answer(Found::default(), false, false));
        std::fs::write(d.join(FILE), b"{\"computer\":").unwrap();
        assert_eq!(ask("driver 2", || sure(ALL)), answer(ALL, true, false), "a broken file is no answer");
        assert_eq!(known(Some(&d), "driver 2", day(0.0)), Some(ALL));
        assert_eq!(known(Some(&d), "driver 3", day(0.0)), None);
        assert_eq!(known_or(None, "driver 2", day(0.0), || sure(ALL)), answer(ALL, true, false));
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1, "nothing left behind");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_bad_moment_counts_only_until_the_next_start() {
        let d = dir("moment");
        let ask = |at: f64, test: fn() -> Option<Tried>| known_or(Some(&d), "pc", day(at), test);
        // Clips failed that should have worked: good for this start, tried again at the next.
        assert_eq!(ask(0.0, || unsure(POOR)), Answer { found: POOR, new: true, doubt: true });
        assert_eq!(ask(0.001, || None), Answer { found: POOR, new: true, doubt: true }, "better than nothing");
        assert_eq!(ask(0.002, || unsure(POOR)), Answer { found: POOR, new: true, doubt: true });
        assert_eq!(ask(0.003, || unsure(ALL)), Answer { found: ALL, new: true, doubt: false });
        assert_eq!(ask(800.0, never).found, ALL, "nothing to gain");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn what_a_pc_cannot_do_is_tried_again_after_a_week() {
        let d = dir("week");
        let ask = |at: f64, test: fn() -> Option<Tried>| known_or(Some(&d), "pc", day(at), test);
        ask(0.0, || sure(POOR));
        assert_eq!(ask(6.9, never), Answer { found: POOR, new: false, doubt: false });
        assert!(ask(7.1, || sure(POOR)).new);
        assert_eq!(ask(14.0, never).found, POOR, "a week from the last time");
        assert_eq!(ask(3.0, || sure(ALL)).found, ALL, "the clock was wrong");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn what_keeps_failing_in_sessions_rests_for_a_day() {
        let d = dir("failing");
        let now = |at: f64| known_or(Some(&d), "pc", day(at), never).found;
        let went = |part, failures, at: f64| went(Some(&d), part, failures, day(at));
        known_or(Some(&d), "pc", day(0.0), || sure(ALL));
        went(Part::Hevc, 1, 0.1);
        assert_eq!(now(0.1), ALL, "once can be chance");
        went(Part::Hevc, 0, 0.2);
        went(Part::Hevc, 1, 0.3);
        assert_eq!(now(0.3), ALL);
        went(Part::Hevc, 1, 0.4);
        assert_eq!(now(0.4).caps(), CAP_H264_420);
        assert_eq!(known(Some(&d), "pc", day(1.3)), Some(Found { hevc: false, ..ALL }));
        // After a day one session tries it. If that fails too, it rests for another day.
        assert_eq!(now(1.5), ALL);
        went(Part::Hevc, 1, 1.5);
        assert_eq!(now(2.4).caps(), CAP_H264_420);
        assert_eq!(now(2.6), ALL);
        went(Part::Hevc, 0, 2.6);
        went(Part::Hevc, 1, 2.7);
        assert_eq!(now(2.7), ALL, "it had worked again");
        // The others alike, each by itself.
        went(Part::Hevc444, HOPELESS, 3.0);
        assert_eq!(now(3.1), Found { hevc444: false, ..ALL });
        went(Part::H264Card, HOPELESS, 3.0);
        assert_eq!(now(3.1), Found { hevc444: false, h264_card: false, ..ALL });
        assert_eq!(known_or(Some(&d), "pc with a new driver", day(3.1), || sure(ALL)).found, ALL);
        super::went(None, Part::Hevc, 1, day(0.0));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_driver_restart_is_not_a_broken_decoder() {
        let t = Instant::now();
        let s = Duration::from_secs;
        let hevc = (Codec::Hevc, false);
        let mut w = Watch::default();
        // The device is gone: whatever fails on it says nothing about the decoder, however often.
        assert!((0..5).all(|i| w.failed(hevc, true, Fault::Device, t + s(i)) == Next::Again));
        assert_eq!(w.failed(hevc, true, Fault::Decoding, t + s(5)), Next::Again, "the first that counts");
        // A new device: the driver may still be starting.
        let mut w = Watch::default();
        w.disturbed(t);
        w.disturbed(t - s(1));
        assert!((0..10).all(|i| w.failed(hevc, true, Fault::Making, t + s(i)) == Next::Again));
        assert!((0..10).all(|i| w.failed((Codec::H264, false), true, Fault::Decoding, t + s(i)) == Next::Again));
        assert_eq!(w.failed(hevc, true, Fault::Decoding, t + s(11)), Next::Again, "those before didn't count");
        assert_eq!(w.failed(hevc, true, Fault::Decoding, t + s(12)), Next::H264);
        w.disturbed(t + s(20));
        assert_eq!(w.failed(hevc, true, Fault::Making, t + s(29)), Next::Again);
        assert_eq!(w.failed(hevc, true, Fault::Making, t + s(30)), Next::H264);
    }

    #[test]
    fn a_codec_that_keeps_crashing_the_driver_gives_way() {
        let t = Instant::now();
        let s = Duration::from_secs;
        // Decodes `codec` from `at` on; a second later the device is lost.
        let crash = |w: &mut Watch, codec, at| {
            w.feeds(codec, true, t + s(at));
            w.device_lost(t + s(at + 1))
        };
        let mut w = Watch::default();
        assert_eq!([0, 30, 60].map(|at| crash(&mut w, Codec::Hevc, at)), [Next::Again, Next::Again, Next::H264]);
        assert_eq!([70, 80, 90].map(|at| crash(&mut w, Codec::H264, at)), [Next::Again, Next::Again, Next::Processor]);
        // Rebuilding the device in between, as always, doesn't hide it.
        let mut w = Watch::default();
        let rebuilt = [0, 5, 10].map(|at| {
            let next = crash(&mut w, Codec::Hevc, at);
            w.disturbed(t + s(at + 2));
            next
        });
        assert_eq!(rebuilt, [Next::Again, Next::Again, Next::H264]);
        // Too rare, or not the same codec.
        let mut w = Watch::default();
        assert!([0, 70, 140, 210].iter().all(|&at| crash(&mut w, Codec::Hevc, at) == Next::Again));
        let mut w = Watch::default();
        assert!([Codec::Hevc, Codec::Hevc, Codec::H264, Codec::Hevc].iter().zip([0, 5, 10, 15]).all(|(&c, at)| crash(&mut w, c, at) == Next::Again));
        // Nothing was being decoded, or not on the card.
        let mut w = Watch::default();
        w.feeds(Codec::Hevc, true, t);
        assert!((6..20).all(|i| w.device_lost(t + s(i)) == Next::Again));
        for i in 20..30 {
            w.feeds(Codec::H264, false, t + s(i));
            assert_eq!(w.device_lost(t + s(i)), Next::Again);
        }
        // Around waking up: before Glide hears of it, and after.
        let mut w = Watch::default();
        assert_eq!(crash(&mut w, Codec::Hevc, 0), Next::Again);
        assert_eq!(crash(&mut w, Codec::Hevc, 38), Next::Again);
        w.woke(t + s(40));
        assert_eq!(crash(&mut w, Codec::Hevc, 41), Next::Again);
        assert_eq!(crash(&mut w, Codec::Hevc, 60), Next::Again, "the second that counts");
        assert_eq!(crash(&mut w, Codec::Hevc, 70), Next::H264);
    }

    #[test]
    fn a_failing_decoder_gives_way() {
        let t = Instant::now();
        let s = Duration::from_secs;
        let mut w = Watch::default();
        assert_eq!(w.failed((Codec::Hevc, false), true, Fault::Decoding, t), Next::Again);
        assert_eq!(w.failed((Codec::Hevc, false), true, Fault::Decoding, t + s(60)), Next::Again, "long after the first");
        assert_eq!(w.failed((Codec::Hevc, false), true, Fault::Decoding, t + s(61)), Next::H264);
        assert_eq!(w.failed((Codec::H264, false), true, Fault::Decoding, t + s(62)), Next::Again, "a new decoder starts afresh");
        assert_eq!(w.failed((Codec::H264, false), true, Fault::Decoding, t + s(63)), Next::Processor);
        // Nothing is left after the processor: it goes on trying.
        assert_eq!(w.failed((Codec::H264, false), false, Fault::Decoding, t + s(64)), Next::Again);
        assert_eq!(w.failed((Codec::H264, false), false, Fault::Decoding, t + s(65)), Next::Again);
        // 4:4:4 first gives way to 4:2:0.
        let mut w = Watch::default();
        assert_eq!(w.failed((Codec::Hevc, true), true, Fault::Making, t), Next::Fast);
        // One that can't even be made doesn't get a second chance.
        let mut w = Watch::default();
        assert_eq!(w.failed((Codec::Hevc, false), false, Fault::Making, t), Next::H264);
        assert_eq!(w.failed((Codec::H264, false), true, Fault::Making, t), Next::Processor);
        assert_eq!(w.failed((Codec::H264, false), false, Fault::Making, t), Next::Again);
    }

    #[test]
    fn what_works_in_another_window_is_not_given_up() {
        let t = Instant::now();
        let s = Duration::from_secs;
        let (fast, sharp, h264) = ((Codec::Hevc, false), (Codec::Hevc, true), (Codec::H264, false));
        let mut w = Showing::none();
        assert_eq!(w.unless_elsewhere(1, fast, Fault::Making, Next::H264, t), Next::H264, "the only window");
        w.set(1, Some(fast), t);
        assert_eq!(w.unless_elsewhere(1, fast, Fault::Making, Next::H264, t + s(60)), Next::H264, "it worked here, not elsewhere");
        assert_eq!(w.unless_elsewhere(2, fast, Fault::Making, Next::H264, t), Next::Again, "no room for one more");
        assert_eq!(w.unless_elsewhere(2, sharp, Fault::Making, Next::Fast, t), Next::Fast, "another kind");
        assert_eq!(w.unless_elsewhere(2, h264, Fault::Making, Next::Processor, t), Next::Processor);
        // Both have just begun, and one fails already: the other may be about to.
        assert_eq!(w.unless_elsewhere(2, fast, Fault::Decoding, Next::H264, t + s(3)), Next::H264);
        assert_eq!(w.unless_elsewhere(2, fast, Fault::Decoding, Next::H264, t + s(10)), Next::Again);
        w.set(1, None, t + s(11));
        assert_eq!(w.unless_elsewhere(2, fast, Fault::Making, Next::H264, t + s(11)), Next::H264);
    }

    #[test]
    fn a_decoder_that_shows_nothing_is_noticed() {
        let t = Instant::now();
        let ms = Duration::from_millis;
        let mut w = Watch::default();
        // A little delay at the start is normal, and so are pauses later.
        assert!(!w.took(false, t) && !w.took(false, t + ms(16)) && !w.took(true, t + ms(33)));
        assert!((1..100).all(|i| !w.took(false, t + ms(100 * i))));
        // `proven` once, however long it runs.
        assert_eq!((0..2000).filter(|_| { w.took(true, t); w.proven() }).count(), 1);
        w.start();
        assert!((0..9).all(|i| !w.took(false, t + ms(500 * i))), "few pictures, long apart");
        assert!(w.took(false, t + ms(5000)));
        assert_eq!(w.failed((Codec::Hevc, false), true, Fault::Decoding, t + ms(5000)), Next::H264, "no second chance");
        w.start();
        assert!((0..60).all(|i| !w.took(false, t + ms(i))), "many at once");
        assert!(w.took(false, t + ms(1000)));
    }
}
