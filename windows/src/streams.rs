//! Every display at once (docs/PROTOCOL.md §13): the messages, and the two rules that every viewer
//! follows alike: where a drag goes that leaves its window (`cross`), and which monitor each display
//! gets in full screen (`arrange`). The reference is `tools/glide_streams.py`.

use crate::protocol::{MacDisplay, Reader, Writer};
use crate::udp::wire;

/// The viewer can show several displays at once. Means nothing without `CAP_DISPLAYS`.
pub const CAP_STREAMS: u32 = 1 << 29;
pub const CAPS: u8 = 0xE8;
const OPEN: u8 = 0xE9;
const CLOSE: u8 = 0xEA;
pub const STATE: u8 = 0xEB;
pub const DATA: u8 = 0xEC;
const FOCUS: u8 = 0xED;
const VERSION: u8 = 1;
/// The highest stream number. 0 is the main stream.
pub const MAX_STREAM: u8 = 15;

/// Why a stream closed.
pub const REASON_ASKED: u8 = 0;
pub const REASON_NO_DISPLAY: u8 = 1;
pub const REASON_TAKEN: u8 = 2;
pub const REASON_FULL: u8 = 3;
pub const REASON_FAILED: u8 = 4;

/// Whose messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum From {
    Host,
    Viewer,
}

/// What a `StreamData` may carry. Everything else is dropped, so nothing gets past a check by being
/// wrapped.
fn may_carry(from: From, inner: u8) -> bool {
    use crate::protocol::*;
    match from {
        From::Host => matches!(inner, MSG_VIDEO_CONFIG | MSG_SHARP_LAYER_CONFIG | MSG_VIDEO_FRAME | MSG_CURSOR_POS | wire::OFFER | wire::PATH),
        From::Viewer => matches!(inner, MSG_MOUSE_MOVE | MSG_TOUCH | MSG_PEN | MSG_VIEW_SIZE | MSG_REQUEST_KEYFRAME | wire::ANSWER | wire::CLOSE),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Msg<'a> {
    /// The host sends this many extra streams at most.
    Caps { max: u8 },
    /// Stream 0 goes on (`display` 0), or an extra stream starts.
    Open { stream: u8, display: u32, view_w: u16, view_h: u16 },
    /// An extra stream ends, or stream 0 pauses.
    Close { stream: u8 },
    State { stream: u8, open: bool, display: u32, reason: u8 },
    /// A message about an extra stream.
    Data { stream: u8, inner: &'a [u8] },
    /// The display the user works on.
    Focus { stream: u8 },
}

/// One of this section's types, valid or not.
pub fn is_ours(pt: &[u8]) -> bool {
    matches!(pt.first(), Some(0xE8..=0xEF))
}

/// The type and the stream of the message that a `StreamData` carries, whether it may or not.
pub fn inner(pt: &[u8]) -> Option<(u8, &[u8])> {
    match pt {
        [DATA, stream, inner @ ..] => Some((*stream, inner)),
        _ => None,
    }
}

pub fn wrap(stream: u8, inner: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(2 + inner.len());
    m.extend([DATA, stream]);
    m.extend(inner);
    m
}

impl<'a> Msg<'a> {
    pub fn encode(&self) -> Vec<u8> {
        match *self {
            Msg::Caps { max } => vec![CAPS, VERSION, max],
            Msg::Open { stream, display, view_w, view_h } => Writer::new(OPEN).u8(stream).u32(display).u16(view_w).u16(view_h).finish(),
            Msg::Close { stream } => vec![CLOSE, stream],
            Msg::State { stream, open, display, reason } => Writer::new(STATE).u8(stream).u8(open as u8).u32(display).u8(reason).finish(),
            Msg::Data { stream, inner } => wrap(stream, inner),
            Msg::Focus { stream } => vec![FOCUS, stream],
        }
    }

    /// None = to be dropped.
    pub fn decode(pt: &'a [u8], from: From) -> Option<Msg<'a>> {
        let (&t, body) = pt.split_first()?;
        let mut r = Reader::new(t, body);
        let host = from == From::Host;
        let msg = match t {
            CAPS if host => {
                let (version, max) = (r.u8().ok()?, r.u8().ok()?);
                if version != VERSION || max == 0 || max > MAX_STREAM {
                    return None;
                }
                Msg::Caps { max }
            }
            STATE if host => {
                let (stream, open) = (r.u8().ok()?, r.u8().ok()?);
                if open > 1 {
                    return None;
                }
                Msg::State { stream, open: open == 1, display: r.u32().ok()?, reason: r.u8().ok()? }
            }
            OPEN if !host => Msg::Open { stream: r.u8().ok()?, display: r.u32().ok()?, view_w: r.u16().ok()?, view_h: r.u16().ok()? },
            CLOSE if !host => Msg::Close { stream: r.u8().ok()? },
            FOCUS if !host => Msg::Focus { stream: r.u8().ok()? },
            DATA => {
                let (stream, inner) = (r.u8().ok()?, r.rest());
                if stream == 0 || !may_carry(from, *inner.first()?) {
                    return None;
                }
                Msg::Data { stream, inner }
            }
            _ => return None,
        };
        let stream = match msg {
            Msg::Caps { .. } => 0,
            Msg::Open { stream, .. } | Msg::Close { stream } | Msg::State { stream, .. } | Msg::Data { stream, .. } | Msg::Focus { stream } => stream,
        };
        (r.rest().is_empty() && stream <= MAX_STREAM).then_some(msg)
    }
}

/// Where the pointer is after leaving the window of display `from`, at `x`, `y` normalized over that
/// display: on the display beside it on the other computer's desk, if that has a stream.
pub fn cross(displays: &[MacDisplay], shown: impl Fn(u32) -> bool, from: u32, x: f64, y: f64) -> (u32, f64, f64) {
    if (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y) {
        return (from, x, y);
    }
    let place = |d: &MacDisplay| (f64::from(d.x), f64::from(d.y), f64::from(d.width), f64::from(d.height));
    if let Some(d) = displays.iter().find(|d| d.id == from) {
        let (dx, dy, w, h) = place(d);
        let (px, py) = (dx + x * w, dy + y * h);
        for d in displays.iter().filter(|d| shown(d.id)) {
            let (dx, dy, w, h) = place(d);
            if dx <= px && px < dx + w && dy <= py && py < dy + h {
                return (d.id, (px - dx) / w, (py - dy) / h);
            }
        }
    }
    (from, x.clamp(0.0, 1.0), y.clamp(0.0, 1.0))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn of(d: &MacDisplay) -> Rect {
        Rect { x: d.x, y: d.y, w: d.width.into(), h: d.height.into() }
    }
}

/// Only so many displays and monitors are arranged.
const MAX_ARRANGED: usize = 8;
/// What a tall display on a wide monitor costs, or the other way round.
const TURNED: i64 = 300;

fn places(rects: &[Rect]) -> Vec<(i64, i64, bool)> {
    let edge = |f: fn(&Rect) -> i64| rects.iter().map(f).fold((i64::MAX, i64::MIN), |(a, b), v| (a.min(v), b.max(v)));
    let (x0, y0) = (edge(|r| r.x.into()).0, edge(|r| r.y.into()).0);
    let w = edge(|r| i64::from(r.x) + i64::from(r.w)).1 - x0;
    let h = edge(|r| i64::from(r.y) + i64::from(r.h)).1 - y0;
    let s = w.max(h).max(1);
    let at = |from: i32, len: i32, start: i64, all: i64| (2 * (i64::from(from) - start) + i64::from(len) + s - all) * 500 / s;
    rects.iter().map(|r| (at(r.x, r.w, x0, w), at(r.y, r.h, y0, h), r.h > r.w)).collect()
}

fn cost(displays: &[Rect], monitors: &[Rect], got: &[Option<usize>]) -> i64 {
    let (d, m): (Vec<Rect>, Vec<Rect>) = displays.iter().zip(got).filter_map(|(d, g)| Some((*d, monitors[(*g)?]))).unzip();
    places(&d).iter().zip(places(&m)).map(|(a, b)| (a.0 - b.0).abs() + (a.1 - b.1).abs() + if a.2 != b.2 { TURNED } else { 0 }).sum()
}

/// For full screen: the monitor for each display, so that neighbours stay neighbours. None = there
/// aren't enough monitors. `monitors` begins with the one where the user asked for it.
pub fn arrange(displays: &[Rect], monitors: &[Rect]) -> Vec<Option<usize>> {
    let (n, m) = (displays.len().min(MAX_ARRANGED), monitors.len().min(MAX_ARRANGED));
    let mut best = (i64::MAX, vec![None; displays.len()]);
    if n > 0 && m > 0 {
        // In the order of the tie rule: among equals the first one found stays.
        try_all(&displays[..n], &monitors[..m], &mut Vec::new(), n - n.min(m), &mut best);
        best.1.resize(displays.len(), None);
    }
    best.1
}

fn try_all(displays: &[Rect], monitors: &[Rect], got: &mut Vec<Option<usize>>, spare: usize, best: &mut (i64, Vec<Option<usize>>)) {
    if got.len() == displays.len() {
        let c = cost(displays, monitors, got);
        if c < best.0 {
            *best = (c, got.clone());
        }
        return;
    }
    for k in 0..monitors.len() {
        if !got.contains(&Some(k)) {
            got.push(Some(k));
            try_all(displays, monitors, got, spare, best);
            got.pop();
        }
    }
    if spare > 0 {
        got.push(None);
        try_all(displays, monitors, got, spare - 1, best);
        got.pop();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::Value;

    pub fn vectors() -> Value {
        serde_json::from_str(include_str!("../../docs/stream-vectors.json")).unwrap()
    }

    fn list(v: &Value) -> &[Value] {
        v.as_array().unwrap()
    }

    fn hex(v: &Value) -> Vec<u8> {
        let s = v.as_str().unwrap();
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    /// What a viewer sends about a further display: one of each message that may be in an envelope.
    pub fn samples() -> Vec<Vec<u8>> {
        list(&vectors()["messages"]).iter().filter(|m| from(m) == From::Viewer).filter_map(|m| m["fields"].get("inner").map(hex)).collect()
    }

    fn from(v: &Value) -> From {
        if v["from_host"].as_bool().unwrap() { From::Host } else { From::Viewer }
    }

    #[test]
    fn messages_match_the_reference() {
        let v = vectors();
        for m in list(&v["messages"]) {
            let b = hex(&m["hex"]);
            let f = |k: &str| m["fields"][k].as_u64().unwrap_or_else(|| panic!("{k} in {m}")) as u32;
            let got = Msg::decode(&b, from(m)).unwrap_or_else(|| panic!("{m}"));
            let data = m["fields"].get("inner").map(hex).unwrap_or_default();
            let want = match m["name"].as_str().unwrap() {
                "StreamCaps" => Msg::Caps { max: f("max_streams") as u8 },
                "StreamOpen" => Msg::Open { stream: f("stream") as u8, display: f("display_id"), view_w: f("view_w") as u16, view_h: f("view_h") as u16 },
                "StreamClose" => Msg::Close { stream: f("stream") as u8 },
                "StreamState" => Msg::State { stream: f("stream") as u8, open: f("open") == 1, display: f("display_id"), reason: f("reason") as u8 },
                "StreamFocus" => Msg::Focus { stream: f("stream") as u8 },
                "StreamData" => Msg::Data { stream: f("stream") as u8, inner: &data },
                n => panic!("{n}"),
            };
            assert_eq!(got, want);
            assert_eq!(got.encode(), b);
            assert!(is_ours(&b));
            let other = if from(m) == From::Host { From::Viewer } else { From::Host };
            assert_eq!(Msg::decode(&b, other), None, "from the wrong side: {m}");
        }
        for m in list(&v["bad_messages"]) {
            assert_eq!(Msg::decode(&hex(&m["hex"]), from(m)), None, "{m}");
        }
        assert_eq!(1u64 << v["constants"]["cap_bit"].as_u64().unwrap(), u64::from(CAP_STREAMS));
    }

    #[test]
    fn an_envelope_carries_only_what_a_display_needs() {
        let v = vectors();
        for (side, key) in [(From::Host, "from_host"), (From::Viewer, "from_viewer")] {
            let allowed: Vec<u8> = list(&v["constants"][key]).iter().map(|t| t.as_u64().unwrap() as u8).collect();
            for t in 0..=255u8 {
                for len in [0, 1, 8, 73] {
                    let m = wrap(3, &[&[t][..], &vec![1; len]].concat());
                    assert_eq!(Msg::decode(&m, side).is_some(), allowed.contains(&t), "{side:?} {t:#x}");
                }
            }
        }
    }

    #[test]
    fn a_drag_crosses_as_on_the_real_desk() {
        let v = vectors();
        let desk: Vec<MacDisplay> = list(&v["desk"])
            .iter()
            .map(|d| {
                let n = |i: usize| d[i].as_i64().unwrap();
                MacDisplay { id: n(0) as u32, x: n(1) as i32, y: n(2) as i32, width: n(3) as u16, height: n(4) as u16, ..Default::default() }
            })
            .collect();
        for c in list(&v["cross"]) {
            let shown: Vec<u64> = list(&c["shown"]).iter().map(|i| i.as_u64().unwrap()).collect();
            let f = |k: &str| c[k].as_f64().unwrap();
            let (to, x, y) = cross(&desk, |id| shown.contains(&id.into()), f("from") as u32, f("x"), f("y"));
            assert_eq!(to, f("to") as u32, "{c}");
            assert!((x - f("to_x")).abs() < 1e-9 && (y - f("to_y")).abs() < 1e-9, "{c}: {x} {y}");
        }
    }

    #[test]
    fn full_screen_keeps_neighbours_together() {
        let v = vectors();
        let rects = |v: &Value| -> Vec<Rect> {
            let n = |r: &Value, i: usize| r[i].as_i64().unwrap() as i32;
            list(v).iter().map(|r| Rect { x: n(r, 0), y: n(r, 1), w: n(r, 2), h: n(r, 3) }).collect()
        };
        for a in list(&v["arrange"]) {
            let want: Vec<Option<usize>> = list(&a["expect"]).iter().map(|k| k.as_u64().map(|k| k as usize)).collect();
            assert_eq!(arrange(&rects(&a["displays"]), &rects(&a["monitors"])), want, "{a}");
        }
        let wild = [Rect { x: i32::MIN, y: i32::MAX, w: i32::MAX, h: 0 }, Rect { x: i32::MAX, y: i32::MIN, w: 0, h: i32::MAX }];
        assert_eq!(arrange(&wild, &wild), [Some(0), Some(1)]);
    }
}
