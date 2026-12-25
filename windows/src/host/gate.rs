//! Some desktops ask the person at the computer before anything is shared (Linux' portal). Until they
//! have allowed it, and as soon as that is over, nothing goes in or out of a session. Every message
//! passes here: what the viewer sends in `session::receive`, what goes to it in `net::Sender`. Closed,
//! only the messages named below get through, so what isn't named, like anything a later version adds,
//! waits for the answer as well.

use super::stream::Action;
use crate::cloud::perms::Flow;
use crate::cloud::{Direction, Permissions, SecurityKeyGrant};
use crate::protocol::*;
use std::sync::Arc;

const WATCH: Permissions = Permissions { control: false, clipboard: Direction::Both, files: Direction::Both, audio: true, security_keys: SecurityKeyGrant { webauthn: false, ctap: false, agents: false, smartcard: false } };

/// What somebody at this computer has allowed so far.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Allows {
    /// Also when it can't be told.
    Nothing,
    /// As in a session that is view only (`Permissions::effective`).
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
        self.0.is_none() || only_the_session(a) || self.permits(Flow::FromViewer, pt)
    }

    /// A message to the viewer.
    pub fn lets_out(&self, pt: &[u8]) -> bool {
        self.0.is_none() || says_nothing(pt) || self.permits(Flow::FromHost, pt)
    }

    fn permits(&self, flow: Flow, pt: &[u8]) -> bool {
        match self.allows() {
            Allows::Nothing => false,
            Allows::ToWatch => WATCH.allows(flow, pt),
            Allows::Everything => true,
        }
    }
}

/// It is about the connection and the picture's form, or only ends something.
fn only_the_session(a: &Action) -> bool {
    match a {
        Action::Pong { .. } | Action::ViewSize { .. } | Action::RequestKeyframe | Action::SelectDisplay(_) | Action::SetMode { .. } | Action::Udp(_) | Action::Ignore(_) => true,
        Action::AudioEnable(_) | Action::ClipboardSwitch(_) => true,
        Action::Input(ev) => ev.only_releases(),
        Action::Clipboard(_, privacy) => *privacy == ClipboardPrivacy::Clear,
        Action::File(m) => matches!(m, FileMsg::Cancel { .. }) || matches!(m, FileMsg::Answer { status, .. } if *status != 0),
        Action::Pad(m) => matches!(m, crate::pads::PadMsg::Detach { .. }),
        Action::DisplayPreference(_) => false,
    }
}

/// It tells nothing of what is on this computer, or only that something is over or declined.
fn says_nothing(pt: &[u8]) -> bool {
    use crate::udp::wire;
    let Some(&ty) = pt.first() else { return false };
    match ty {
        MSG_SERVER_HELLO | MSG_HOST_TYPE | MSG_VIDEO_CONFIG | MSG_DISPLAY_INFO | MSG_DISPLAY_LIST | MSG_DISPLAY_CHANGED | MSG_PONG | MSG_HOST_STATE => true,
        MSG_INPUT_CAPS | MSG_CLIPBOARD_CAPS | MSG_AUDIO_CONFIG | MSG_FILE_CAPS | MSG_PAD_CAPS | MSG_PAD_RESULT => true,
        wire::OFFER | wire::CLOSE | wire::PATH => true,
        MSG_CLIPBOARD => matches!(HostMsg::decode_slice(pt), Ok(HostMsg::ClipboardWithPrivacy(_, ClipboardPrivacy::Clear))),
        MSG_FILE_CANCEL => true,
        MSG_FILE_PULL_RESULT => pt.get(1).is_some_and(|s| *s != 0),
        MSG_FILE_ANSWER | MSG_FILE_CLIP_LISTING => pt.get(5).is_some_and(|s| *s != 0),
        MSG_FILE_CLIP => pt.get(5..9) == Some(&[0; 4][..]),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every type there is, and those there will be. (Declines and ends get out too: `session`'s tests.)
    #[test]
    fn closed_only_a_few_messages_get_out() {
        let gate = Gate::new(|| Allows::Nothing);
        let out: Vec<u8> = (0..=255).filter(|ty| gate.lets_out(&[*ty, 0, 1, 0, 0, 0, 1, 0, 0, 0])).collect();
        assert_eq!(out, [0x02, 0x03, 0x05, 0x06, 0x07, 0x31, 0x44, 0x46, 0x47, 0x51, 0x60, 0x70, 0x76, 0xB0, 0xB2, 0xB3, 0xD8, 0xDD]);
        assert!((0..=255).all(|ty| Gate::default().lets_out(&[ty])), "nobody is asked here");
        assert!(!gate.lets_out(&[]));
    }

    /// What replaced a secret stays here, but the viewer still loses the secret.
    #[test]
    fn a_secret_is_still_cleared() {
        let gate = Gate::new(|| Allows::Nothing);
        let m = |text: Option<&str>, p| HostMsg::ClipboardWithPrivacy(ClipboardData { seq: 1, text: text.map(Into::into), png: None }, p).encode();
        assert!(gate.lets_out(&m(None, ClipboardPrivacy::Clear)));
        assert!(!gate.lets_out(&m(Some("a"), ClipboardPrivacy::Ordinary)) && !gate.lets_out(&m(Some("a"), ClipboardPrivacy::Concealed)));
    }
}
