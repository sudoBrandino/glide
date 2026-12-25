//! Some desktops ask the person at the computer before anything is shared (Linux' portal). Until they
//! have allowed it, and as soon as that is over, nothing goes in or out of a session. Every message
//! passes here: what the viewer sends in `session::receive`, what goes to it in `net::Sender`. Closed,
//! only the messages named below get through, so what isn't named, like anything a later version adds,
//! waits for the answer as well.

use super::stream::{Action, StreamAction};
use crate::audio::wire::*;
use crate::cloud::perms::Flow;
use crate::cloud::{Direction, Permissions, SecurityKeyGrant};
use crate::power::{PowerCaps, PRIVACY_NOT_ALLOWED, STATUS_NOT_ALLOWED};
use crate::protocol::*;
use crate::streams;
use std::sync::Arc;

/// Files are more than what is seen.
const WATCH: Permissions = Permissions { control: false, clipboard: Direction::Both, files: Direction::Off, audio: true, security_keys: SecurityKeyGrant { webauthn: false, ctap: false, agents: false, smartcard: false } };

/// The messages of secure screens (§10), with those that are reserved. They are about the whole computer:
/// never in an envelope (§13).
const SECURE_SCREENS: std::ops::RangeInclusive<u8> = 0xC0..=0xCF;

/// What somebody at this computer has allowed so far.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Allows {
    /// Also when it can't be told.
    Nothing,
    /// As in a session that is view only (`Permissions::effective`), and no files.
    ToWatch,
    Everything,
}

impl Allows {
    pub fn describe(self) -> &'static str {
        match self {
            Allows::Nothing => "nothing, so nothing goes in or out",
            Allows::ToWatch => "to watch",
            Allows::Everything => "to watch and control",
        }
    }
}

/// None = nobody is asked here. Quick; from any thread.
#[derive(Clone, Default)]
pub struct Gate(Option<Arc<dyn Fn() -> Allows + Send + Sync>>);

impl Gate {
    pub fn new(ask: impl Fn() -> Allows + Send + Sync + 'static) -> Gate {
        Gate(Some(Arc::new(ask)))
    }

    pub fn allows(&self) -> Allows {
        self.0.as_ref().map_or(Allows::Everything, |ask| ask())
    }

    /// A message from the viewer, and what it was read as.
    pub fn lets_in(&self, pt: &[u8], a: &Action) -> bool {
        // Before the question: a Ping never waits for it.
        self.0.is_none() || only_the_session(a) || itself(pt, streams::From::Viewer).is_some_and(|pt| self.permits(Flow::FromViewer, pt))
    }

    /// A message from the viewer for the broker of secure screens (§10). Those can control: only with
    /// everything allowed. Also false for every other message.
    pub fn lets_in_secure(&self, pt: &[u8]) -> bool {
        is_secure(pt) && self.allows() == Allows::Everything
    }

    /// The same for what was let in and had to wait since then.
    pub fn still_lets_in(&self, a: &Action) -> bool {
        self.allows() == Allows::Everything || only_the_session(a)
    }

    /// A message to the viewer.
    pub fn lets_out(&self, pt: &[u8]) -> bool {
        self.0.is_none() || itself(pt, streams::From::Host).is_some_and(|pt| says_nothing(pt) || self.permits(Flow::FromHost, pt))
    }

    fn permits(&self, flow: Flow, pt: &[u8]) -> bool {
        match self.allows() {
            Allows::Nothing => false,
            Allows::ToWatch => !is_secure(pt) && WATCH.allows(flow, pt) && (flow == Flow::FromViewer || seen_or_heard(pt)),
            Allows::Everything => true,
        }
    }
}

fn is_secure(pt: &[u8]) -> bool {
    pt.first().is_some_and(|ty| SECURE_SCREENS.contains(ty))
}

/// The message that counts: for one about a further display (§13) what is in the envelope. None = that
/// can't be in one.
fn itself(pt: &[u8], from: streams::From) -> Option<&[u8]> {
    if pt.first() != Some(&streams::DATA) {
        return Some(pt);
    }
    match streams::Msg::decode(pt, from) {
        Some(streams::Msg::Data { inner, .. }) => Some(inner),
        _ => None,
    }
}

/// It is about the connection and the picture's form, or only ends something.
fn only_the_session(a: &Action) -> bool {
    match a {
        Action::Pong { .. } | Action::ViewSize { .. } | Action::RequestKeyframe | Action::SelectDisplay(_) | Action::SetMode { .. } | Action::Udp(_) | Action::Ignore(_) => true,
        Action::AudioEnable(_) | Action::ClipboardSwitch(_) | Action::ClipboardTakes(_) => true,
        Action::Input(ev) => ev.only_releases(),
        Action::Clipboard(_, privacy) => *privacy == ClipboardPrivacy::Clear,
        Action::File(m) => matches!(m, FileMsg::Cancel { .. }) || matches!(m, FileMsg::Answer { status, .. } if *status != 0),
        Action::Pad(m) => matches!(m, crate::pads::PadMsg::Detach { .. }),
        // As `SelectDisplay`: the pictures wait.
        Action::Stream(StreamAction::Open { .. } | StreamAction::Close(_) | StreamAction::Focus(_)) => true,
        Action::Stream(StreamAction::Data(_, a)) => only_the_session(a),
        // The computer's own screens show the desktop again.
        Action::Privacy(on) => !on,
        Action::Power(_) => false,
        // Hearing this computer is like seeing it (as `AudioEnable`). The viewer's microphone (§14) needs
        // everything; turning it off always works.
        Action::Sound(SoundMsg::Codec { .. }) => true,
        Action::Sound(SoundMsg::MicConfig(c)) => c.codec == AUDIO_CODEC_OFF,
        Action::Sound(SoundMsg::MicFrame { .. } | SoundMsg::Caps { .. } | SoundMsg::MicState { .. }) => false,
        Action::DisplayPreference(_) | Action::Folder(_) | Action::AwayServer(_) | Action::UpdateHost => false,
    }
}

/// What somebody who may only watch gets. Named too, for the same reason.
fn seen_or_heard(pt: &[u8]) -> bool {
    matches!(pt.first(), Some(&(MSG_SHARP_LAYER_CONFIG | MSG_VIDEO_FRAME..=MSG_CURSOR_SHAPE_REF | MSG_CLIPBOARD | MSG_AUDIO_FRAME | MSG_FRAME_TIMING)))
}

/// It tells nothing of what is on this computer, or only that something is over or declined.
fn says_nothing(pt: &[u8]) -> bool {
    use crate::udp::wire;
    let Some(&ty) = pt.first() else { return false };
    match ty {
        MSG_SERVER_HELLO | MSG_HOST_TYPE | MSG_VIDEO_CONFIG | MSG_DISPLAY_INFO | MSG_DISPLAY_LIST | MSG_DISPLAY_CHANGED | MSG_PONG | MSG_HOST_STATE => true,
        MSG_INPUT_CAPS | MSG_CLIPBOARD_CAPS | MSG_AUDIO_CONFIG | MSG_FILE_CAPS | MSG_PAD_CAPS | MSG_PAD_RESULT => true,
        wire::OFFER | wire::CLOSE | wire::PATH => true,
        streams::CAPS | streams::STATE => true,
        MSG_CLIPBOARD => matches!(HostMsg::decode_slice(pt), Ok(HostMsg::ClipboardWithPrivacy(_, ClipboardPrivacy::Clear))),
        MSG_FILE_CANCEL => true,
        MSG_FILE_PULL_RESULT => pt.get(1).is_some_and(|s| *s != 0),
        MSG_FILE_ANSWER | MSG_FILE_CLIP_LISTING | MSG_FILE_RESUME_AT | MSG_FILES_RESULT => pt.get(5).is_some_and(|s| *s != 0),
        MSG_FOLDER_LISTING => matches!(HostMsg::decode_slice(pt), Ok(HostMsg::Folder(FolderMsg::Listing { status, entries, .. })) if status != 0 && entries.is_empty()),
        // Nothing is offered now, or allowed. What is offered names the network cards.
        MSG_POWER_CAPS => matches!(HostMsg::decode_slice(pt), Ok(HostMsg::PowerCaps(c)) if c == PowerCaps::default()),
        MSG_POWER_RESULT => pt.get(2) == Some(&STATUS_NOT_ALLOWED),
        MSG_PRIVACY_STATE => pt.get(1..3) == Some(&[0, PRIVACY_NOT_ALLOWED][..]),
        // How sound can travel. That a microphone can be used is said only with everything allowed, …
        MSG_SOUND_CAPS => matches!(HostMsg::decode_slice(pt), Ok(HostMsg::Sound(SoundMsg::Caps { flags })) if flags & !SOUND_CAPS_OPUS == 0),
        // … as is that one is on, or that somebody here turned it off.
        MSG_MIC_STATE => pt.get(1) == Some(&MIC_OFF) && pt.get(2).is_some_and(|why| *why != MIC_WHY_HOST),
        // Only a viewer sends these.
        MSG_AUDIO_CODEC | MSG_MIC_CONFIG | MSG_MIC_FRAME => false,
        MSG_FILE_CLIP => pt.get(5..9) == Some(&[0; 4][..]),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::stream::dispatch;

    /// Every type there is, and those there will be. (Declines and ends get out too: `session`'s tests.)
    #[test]
    fn closed_only_a_few_messages_get_out() {
        let gate = Gate::new(|| Allows::Nothing);
        let out: Vec<u8> = (0..=255).filter(|ty| gate.lets_out(&[*ty, 0, 1, 0, 0, 0, 1, 0, 0, 0])).collect();
        assert_eq!(out, [0x02, 0x03, 0x05, 0x06, 0x07, 0x31, 0x44, 0x46, 0x47, 0x51, 0x60, 0x70, 0x76, 0xB0, 0xB2, 0xB3, 0xD2, 0xD8, 0xDD, 0xE4, 0xE8, 0xEB]);
        let watch = Gate::new(|| Allows::ToWatch);
        let more: Vec<u8> = (0..=255).filter(|ty| watch.lets_out(&[*ty, 0, 1, 0, 0, 0, 1, 0, 0, 0]) && !out.contains(ty)).collect();
        assert_eq!(more, [0x04, 0x40, 0x41, 0x42, 0x43, 0x50, 0x61, 0x81]);
        assert!((0..=255).all(|ty| Gate::default().lets_out(&[ty])), "nobody is asked here");
        assert!(!gate.lets_out(&[]));
    }

    /// A message about a further display gets through exactly when the same one about the main display does,
    /// and only those that may be in an envelope at all.
    #[test]
    fn a_wrapped_message_counts_like_a_plain_one() {
        let mut samples = crate::streams::tests::samples();
        samples.extend([ClientMsg::RequestKeyframe, ClientMsg::ViewSize { view_w: 100, view_h: 100 }].map(|m| m.encode()));
        for allows in [Allows::Nothing, Allows::ToWatch, Allows::Everything] {
            let gate = Gate::new(move || allows);
            let mut out = vec![];
            for ty in 0..=255u8 {
                let m = [ty, 0, 1, 0, 0, 0, 1, 0, 0, 0];
                let w = streams::wrap(1, &m);
                let may = streams::Msg::decode(&w, streams::From::Host).is_some();
                assert_eq!(gate.lets_out(&w), may && gate.lets_out(&m), "{allows:?} {ty:#x}");
                assert!(!gate.lets_out(&streams::wrap(1, &w)) && !gate.lets_out(&streams::wrap(0, &m)), "{ty:#x}");
                if gate.lets_out(&w) {
                    out.push(ty);
                }
            }
            let quiet = [0x03, 0xB0, 0xB2];
            assert_eq!(out, if allows == Allows::Nothing { quiet.to_vec() } else { vec![0x03, 0x04, 0x40, 0x41, 0xB0, 0xB2] }, "{allows:?}");

            let mut moves = 0;
            for m in &samples {
                let (Ok(a), Ok(wa)) = (dispatch(m), dispatch(&streams::wrap(1, m))) else { continue };
                assert_eq!(gate.lets_in(&streams::wrap(1, m), &wa), gate.lets_in(m, &a), "{allows:?} {a:?}");
                moves += u32::from(matches!(a, Action::Input(_)) && !gate.lets_in(m, &a));
            }
            assert_eq!(moves > 0, allows != Allows::Everything, "a pointer move needs everything");
        }
        // The meeting point (§3.9) and updates (§3.11): only with everything allowed, and never in an envelope.
        let away = crate::protocol::AwayServer::None;
        let app = HostMsg::HostApp { updates: Updates::Itself, version: "1.2.3".into() };
        let state = HostMsg::UpdateState { step: UpdateStep::Looking, percent: 0, version: String::new() };
        let (viewer, host) = (streams::From::Viewer, streams::From::Host);
        for (pt, from) in [(ClientMsg::AwayServer(away.clone()).encode(), viewer), (HostMsg::AwayServer(away).encode(), host), (ClientMsg::UpdateHost.encode(), viewer), (app.encode(), host), (state.encode(), host)] {
            for allows in [Allows::Nothing, Allows::ToWatch, Allows::Everything] {
                let gate = Gate::new(move || allows);
                let passes = if from == viewer { gate.lets_in(&pt, &dispatch(&pt).unwrap()) } else { gate.lets_out(&pt) };
                assert_eq!(passes, allows == Allows::Everything, "{allows:?} {pt:?}");
            }
            let w = streams::wrap(1, &pt);
            assert!(streams::Msg::decode(&w, from).is_none() && !Gate::new(|| Allows::Everything).lets_out(&w));
        }
        for m in [[0xEC].as_slice(), &[0xEC, 1], &[0xEC, 16, 0x03]] {
            assert!(!Gate::new(|| Allows::Everything).lets_out(m), "{m:?}");
        }
    }

    /// Typed text (§3.6) is control like the keys, and never comes in an envelope.
    #[test]
    fn typed_text_needs_everything_and_no_envelope() {
        let pt = ClientMsg::Text(InputText::new("a".into()).unwrap()).encode();
        let a = dispatch(&pt).unwrap();
        for allows in [Allows::Nothing, Allows::ToWatch, Allows::Everything] {
            assert_eq!(Gate::new(move || allows).lets_in(&pt, &a), allows == Allows::Everything, "{allows:?}");
        }
        for stream in 0..=streams::MAX_STREAM {
            let w = streams::wrap(stream, &pt);
            assert!(streams::Msg::decode(&w, streams::From::Viewer).is_none() && dispatch(&w).is_err(), "{stream}");
        }
    }

    /// As the test above: secure screens (§10) need everything allowed, and never come in an envelope.
    #[test]
    fn secure_screens_need_everything_and_no_envelope() {
        for ty in 0..=255u8 {
            let m = [ty, 1, 0, 0, 0, 1];
            let secure = (0xC0..=0xCF).contains(&ty);
            assert_eq!(Gate::default().lets_in_secure(&m), secure, "{ty:#x}");
            for allows in [Allows::Nothing, Allows::ToWatch, Allows::Everything] {
                let gate = Gate::new(move || allows);
                assert_eq!(gate.lets_in_secure(&m), secure && allows == Allows::Everything, "{allows:?} {ty:#x}");
                assert!(!secure || gate.lets_out(&m) == (allows == Allows::Everything), "{allows:?} {ty:#x}");
                for stream in 0..=streams::MAX_STREAM {
                    let w = streams::wrap(stream, &m);
                    assert!(!gate.lets_in_secure(&w), "{allows:?} {ty:#x} {stream}");
                    assert!(!secure || !gate.lets_out(&w), "{allows:?} {ty:#x} {stream}");
                }
            }
            for from in [streams::From::Host, streams::From::Viewer] {
                assert!(!secure || streams::Msg::decode(&streams::wrap(1, &m), from).is_none(), "{ty:#x} {from:?}");
            }
        }
        assert!(!Gate::default().lets_in_secure(&[]));
        // What goes to the broker by its type.
        assert!(!crate::secure::outer::is_outer(streams::DATA));
    }

    /// §12: only with everything allowed, and never in an envelope. Showing the desktop again always works.
    #[test]
    fn power_commands_need_everything() {
        use crate::power::{Card, CARD_WIRED, WAKE_ON};
        let offer = PowerCaps { actions: 1, cards: vec![Card { mac: [2, 0, 0, 0, 0, 1], kind: CARD_WIRED, wake: WAKE_ON, ip: [192, 168, 1, 50].into() }], ..Default::default() };
        for allows in [Allows::Nothing, Allows::ToWatch, Allows::Everything] {
            let (gate, all) = (Gate::new(move || allows), allows == Allows::Everything);
            let (off, on) = (ClientMsg::PrivacySwitch { on: 0 }, ClientMsg::PrivacySwitch { on: 1 });
            for (m, passes) in (0..=6).map(|action| (ClientMsg::PowerCommand { action }, all)).chain([(on, all), (off, true)]) {
                let pt = m.encode();
                assert_eq!(gate.lets_in(&pt, &dispatch(&pt).unwrap()), passes, "{allows:?} {m:?}");
                let w = streams::wrap(1, &pt);
                assert!(streams::Msg::decode(&w, streams::From::Viewer).is_none());
                assert!(!dispatch(&w).is_ok_and(|a| matches!(a, Action::Power(_) | Action::Privacy(_) | Action::Stream(_))), "{m:?}");
            }
            let mut out = vec![(HostMsg::PowerCaps(PowerCaps::default()), true), (HostMsg::PowerCaps(offer.clone()), all)];
            for flags in 1..=255 {
                out.push((HostMsg::PowerCaps(PowerCaps { privacy: flags, ..Default::default() }), all));
                out.push((HostMsg::PowerCaps(PowerCaps { flags, ..Default::default() }), all));
            }
            for n in 0..=20 {
                out.push((HostMsg::PowerResult { action: 1, status: n }, all || n == STATUS_NOT_ALLOWED));
                out.push((HostMsg::PrivacyState { on: false, reason: n }, all || n == PRIVACY_NOT_ALLOWED));
                out.push((HostMsg::PrivacyState { on: true, reason: n }, all));
            }
            for (m, passes) in out {
                let pt = m.encode();
                assert_eq!(gate.lets_out(&pt), passes, "{allows:?} {m:?}");
                assert!(!gate.lets_out(&streams::wrap(1, &pt)), "{m:?}");
            }
        }
    }

    /// §14: only with everything allowed, and never in an envelope: there is one sound per session. Off always works.
    #[test]
    fn a_microphone_needs_everything() {
        let config = |codec| ClientMsg::Sound(SoundMsg::MicConfig(AudioConfig { codec, sample_rate: 48_000, channels: 1, frame_samples: 960 }));
        let frame = ClientMsg::Sound(SoundMsg::MicFrame { seq: 1, capture_time_us: 1, data: vec![1, 2, 3] });
        let codec = ClientMsg::Sound(SoundMsg::Codec { codec: AUDIO_CODEC_OPUS });
        for allows in [Allows::Nothing, Allows::ToWatch, Allows::Everything] {
            let (gate, all) = (Gate::new(move || allows), allows == Allows::Everything);
            for (m, passes) in [(codec.clone(), true), (config(AUDIO_CODEC_OFF), true), (config(AUDIO_CODEC_OPUS), all), (config(9), all), (frame.clone(), all)] {
                let (pt, a) = (m.encode(), dispatch(&m.encode()).unwrap());
                assert_eq!((gate.lets_in(&pt, &a), gate.still_lets_in(&a)), (passes, passes), "{allows:?} {m:?}");
                let w = streams::wrap(1, &pt);
                assert!(streams::Msg::decode(&w, streams::From::Viewer).is_none());
                assert!(!dispatch(&w).is_ok_and(|a| matches!(a, Action::Sound(_) | Action::Stream(_))), "{m:?}");
            }
            let mut out: Vec<(SoundMsg, bool)> = (0..32).map(|bit| 1 << bit).chain([0, 3, u32::MAX]).map(|flags| (SoundMsg::Caps { flags }, all || flags & !SOUND_CAPS_OPUS == 0)).collect();
            for why in 0..=5 {
                out.push((SoundMsg::MicState { state: MIC_OFF, why }, all || why != MIC_WHY_HOST));
                out.extend([MIC_ON, MIC_RECORDING, 3].map(|state| (SoundMsg::MicState { state, why }, all)));
            }
            for (m, passes) in out {
                let pt = HostMsg::Sound(m.clone()).encode();
                assert_eq!(gate.lets_out(&pt), passes, "{allows:?} {m:?}");
                assert!(!gate.lets_out(&streams::wrap(1, &pt)) && (all || !gate.lets_out(&pt[..1])), "{m:?}");
            }
            for ty in [MSG_AUDIO_CODEC, MSG_MIC_CONFIG, MSG_MIC_FRAME] {
                assert_eq!(gate.lets_out(&[ty, 0, 0, 0]), all, "{ty:#x}");
            }
        }
    }

    #[test]
    fn files_need_more_than_the_permission_to_watch() {
        use crate::protocol::{FileMsg, FolderMsg};
        let (closed, watch) = (Gate::new(|| Allows::Nothing), Gate::new(|| Allows::ToWatch));
        // (Only a viewer sends a FilePull.)
        for ty in (0x70..=0x7F).chain(0xF0..=0xFF).filter(|t| *t != MSG_FILE_PULL) {
            for status in [0, 1] {
                let m = [ty, 0, 0, 0, 1, status, 0, 0, 0, 0];
                assert_eq!(watch.lets_out(&m), closed.lets_out(&m), "{ty:#x} {status}");
            }
        }
        let folder = |m: FolderMsg| (ClientMsg::Folder(m.clone()).encode(), Action::Folder(m));
        let file = |m: FileMsg| (ClientMsg::File(m.clone()).encode(), Action::File(m));
        for (pt, a) in [folder(FolderMsg::Open { request: 1, folder: 0, flags: 0 }), folder(FolderMsg::Put { request: 1, folder: 1, transfer: 1 }), file(FileMsg::Clip { clip: 1, items: 1 }), file(FileMsg::Pull)] {
            assert!(!closed.lets_in(&pt, &a) && !watch.lets_in(&pt, &a) && Gate::new(|| Allows::Everything).lets_in(&pt, &a), "{a:?}");
        }
        // Declined, but with a name in it.
        let named = crate::protocol::FolderEntry { id: 1, kind: crate::protocol::FolderKind::File, size: 1, mtime_ms: 0, name: "a".into() };
        let listing = |entries| HostMsg::Folder(FolderMsg::Listing { request: 1, status: 2, detail: String::new(), more: false, entries }).encode();
        assert!(!closed.lets_out(&listing(vec![named])) && closed.lets_out(&listing(vec![])));
    }

    /// What replaced a secret stays here, but the viewer still loses the secret.
    #[test]
    fn a_secret_is_still_cleared() {
        let gate = Gate::new(|| Allows::Nothing);
        let m = |text: Option<&str>, p| HostMsg::ClipboardWithPrivacy(ClipboardData { seq: 1, text: text.map(Into::into), ..Default::default() }, p).encode();
        assert!(gate.lets_out(&m(None, ClipboardPrivacy::Clear)));
        assert!(!gate.lets_out(&m(Some("a"), ClipboardPrivacy::Ordinary)) && !gate.lets_out(&m(Some("a"), ClipboardPrivacy::Concealed)));
    }
}
