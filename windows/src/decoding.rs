//! What this PC can decode, and what to do when a decoder stops working. Platform independent and
//! unit-tested; `win::decoders` does the trying and `win::app` the decoding.
//!
//! Every PC decodes H.264: on the graphics card, or on the processor. HEVC needs a graphics card
//! that does it and, on most PCs, Microsoft's "HEVC Video Extensions". Glide finds out by decoding
//! short clips. That takes a moment, so the answer is kept (`decoders.json`) until the graphics
//! driver, the add-on, Windows or Glide changes. An answer with something missing is tried again after
//! a week, as it may have been a bad moment.

use crate::protocol::{Codec, CAP_H264_420, CAP_HEVC_420, CAP_HEVC_444};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::{Duration, Instant};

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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Kept {
    /// The drivers, add-ons and versions it was found with.
    computer: String,
    found: Found,
    /// Sessions in a row in which HEVC stopped working although the clips decode.
    #[serde(default)]
    failed: u32,
}

/// How long an answer counts in which something doesn't work.
const DOUBT: Duration = Duration::from_secs(7 * 24 * 3600);
/// So many sessions in a row without a working HEVC picture: it isn't chance.
const HOPELESS: u32 = 2;

fn read(dir: &Path) -> Option<Kept> {
    serde_json::from_slice(&std::fs::read(dir.join(FILE)).ok()?).ok()
}

/// Losing it costs a moment at the next start, so errors don't matter.
fn write(dir: &Path, k: &Kept) {
    let tmp = dir.join(format!("{FILE}.{}.tmp", std::process::id()));
    let done = serde_json::to_vec(k).map_err(std::io::Error::from).and_then(|b| std::fs::write(&tmp, b)).and_then(|()| std::fs::rename(&tmp, dir.join(FILE)));
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// How long ago the answer was written. A clock that was set back doesn't make it old.
fn age(dir: &Path) -> Duration {
    std::fs::metadata(dir.join(FILE)).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).unwrap_or_default()
}

/// What was found on this `computer` before, else what `test` finds now. True: it was tested now.
/// `test` gives None if it couldn't try anything, which is no answer to keep.
pub fn known_or(dir: Option<&Path>, computer: &str, test: impl FnOnce() -> Option<Found>) -> (Found, bool) {
    let counts = |d: &Path, k: &Kept| k.computer == computer && (k.found.sharp() || age(d) < DOUBT);
    if let Some(k) = dir.and_then(|d| read(d).filter(|k| counts(d, k))) {
        return (k.found, false);
    }
    let Some(found) = test() else { return (Found::default(), true) };
    if let Some(d) = dir {
        write(d, &Kept { computer: computer.into(), found, failed: 0 });
    }
    (found, true)
}

/// How HEVC went in a session. After `HOPELESS` failures in a row this PC doesn't claim it any more,
/// so that sessions don't start with a picture that fails.
pub fn hevc_went(dir: Option<&Path>, well: bool) {
    let Some((d, mut k)) = dir.and_then(|d| Some((d, read(d)?))) else { return };
    if well && k.failed == 0 {
        return;
    }
    k.failed = if well { 0 } else { k.failed + 1 };
    if k.failed >= HOPELESS {
        (k.found.hevc, k.found.hevc444) = (false, false);
    }
    write(d, &k);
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
}

impl Watch {
    /// A second failure this soon after a new start is the decoder's fault.
    const SOON: Duration = Duration::from_secs(10);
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

    /// It failed while decoding, or (`!opened`) couldn't be made at all. `full`: 4:4:4. `card`: H.264
    /// is decoded on the graphics card. One that couldn't be made, or never showed anything, gets no
    /// second chance: on a still screen it would take long to fail again.
    pub fn failed(&mut self, (codec, full): (Codec, bool), card: bool, opened: bool, now: Instant) -> Next {
        let again = self.failed.replace(now).is_some_and(|t| now.saturating_duration_since(t) < Self::SOON);
        if opened && !again && !self.mute {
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

    #[test]
    fn it_tests_once_and_again_when_something_changed() {
        let d = dir("once");
        let never = || -> Option<Found> { panic!("tested again") };
        assert_eq!(known_or(Some(&d), "driver 1", || None), (Found::default(), true), "nothing could be tried");
        assert_eq!(known_or(Some(&d), "driver 1", || Some(ALL)), (ALL, true));
        assert_eq!(known_or(Some(&d), "driver 1", never), (ALL, false));
        assert_eq!(known_or(Some(&d), "driver 2", || Some(Found::default())), (Found::default(), true));
        assert_eq!(known_or(Some(&d), "driver 2", never), (Found::default(), false));
        std::fs::write(d.join(FILE), b"{\"computer\":").unwrap();
        assert_eq!(known_or(Some(&d), "driver 2", || Some(ALL)), (ALL, true), "a broken file is no answer");
        assert_eq!(known_or(None, "driver 2", || Some(ALL)), (ALL, true));
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1, "nothing left behind");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_poor_answer_is_tried_again_after_a_week() {
        let d = dir("week");
        let days = |n: u64| {
            let f = std::fs::File::options().write(true).open(d.join(FILE)).unwrap();
            f.set_modified(std::time::SystemTime::now() - Duration::from_secs(n * 24 * 3600)).unwrap();
        };
        let poor = Found { h264_card: true, ..Found::default() };
        known_or(Some(&d), "pc", || Some(poor));
        days(6);
        assert_eq!(known_or(Some(&d), "pc", || Some(ALL)), (poor, false));
        days(8);
        assert_eq!(known_or(Some(&d), "pc", || Some(ALL)), (ALL, true));
        days(800);
        assert_eq!(known_or(Some(&d), "pc", || Some(poor)), (ALL, false), "nothing to gain");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn hevc_that_keeps_failing_is_not_claimed_again() {
        let d = dir("failing");
        let now = || known_or(Some(&d), "pc", || panic!("tested again")).0;
        known_or(Some(&d), "pc", || Some(ALL));
        hevc_went(Some(&d), false);
        assert_eq!(now(), ALL, "once can be chance");
        hevc_went(Some(&d), true);
        hevc_went(Some(&d), false);
        assert_eq!(now(), ALL);
        hevc_went(Some(&d), false);
        assert_eq!(now().caps(), CAP_H264_420);
        assert_eq!(known_or(Some(&d), "pc with a new driver", || Some(ALL)).0, ALL);
        hevc_went(None, false);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_failing_decoder_gives_way() {
        let t = Instant::now();
        let s = Duration::from_secs;
        let mut w = Watch::default();
        assert_eq!(w.failed((Codec::Hevc, false), true, true, t), Next::Again);
        assert_eq!(w.failed((Codec::Hevc, false), true, true, t + s(60)), Next::Again, "long after the first");
        assert_eq!(w.failed((Codec::Hevc, false), true, true, t + s(61)), Next::H264);
        assert_eq!(w.failed((Codec::H264, false), true, true, t + s(62)), Next::Again, "a new decoder starts afresh");
        assert_eq!(w.failed((Codec::H264, false), true, true, t + s(63)), Next::Processor);
        // Nothing is left after the processor: it goes on trying.
        assert_eq!(w.failed((Codec::H264, false), false, true, t + s(64)), Next::Again);
        assert_eq!(w.failed((Codec::H264, false), false, true, t + s(65)), Next::Again);
        // 4:4:4 first gives way to 4:2:0.
        let mut w = Watch::default();
        assert_eq!(w.failed((Codec::Hevc, true), true, false, t), Next::Fast);
        // One that can't even be made doesn't get a second chance.
        let mut w = Watch::default();
        assert_eq!(w.failed((Codec::Hevc, false), false, false, t), Next::H264);
        assert_eq!(w.failed((Codec::H264, false), true, false, t), Next::Processor);
        assert_eq!(w.failed((Codec::H264, false), false, false, t), Next::Again);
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
        assert_eq!(w.failed((Codec::Hevc, false), true, true, t + ms(5000)), Next::H264, "no second chance");
        w.start();
        assert!((0..60).all(|i| !w.took(false, t + ms(i))), "many at once");
        assert!(w.took(false, t + ms(1000)));
    }
}
