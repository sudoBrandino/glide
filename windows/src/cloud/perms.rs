//! Session permission enforcement (docs/ENTERPRISE.md §6.3), on the plaintext of Glide records
//! (`u8 type ‖ payload`, PROTOCOL.md §2.1) so it applies at the transport choke points: what the
//! viewer sends and what it accepts, what the host sends and what it accepts.
//!
//! - `control: false`: no input messages (0x10–0x14, 0x17–0x19, 0x1B–0x1C), no game controllers
//!   (0xD8–0xDD, except taking one away) and nothing the viewer pushes: clipboard and file data toward the
//!   host are refused too (`effective`).
//! - `clipboard` / `files`: the data's direction (`to_host` = viewer → host). File messages
//!   (0x71–0x77) belong to a transfer whose id says who sends the data (PROTOCOL.md §6.2: the
//!   host's ids have bit 31 set), so every message of a forbidden transfer is refused, whichever
//!   way it travels — except declines (`FileAnswer` with a nonzero status) and `FileCancel`,
//!   which only ever stop a transfer.
//! - Pasting copied files (PROTOCOL.md §6.7, §6.8, 0x7A–0x7D) uses the clipboard *and* sends files:
//!   both `clipboard` and `files` must allow the direction, to the viewer for files copied on the host
//!   and to the host for files copied on the viewer. The side with the files announces and lists, the
//!   other one asks. "No longer there" and a failed listing always pass.
//! - `audio`: AudioConfig / AudioFrame (host → viewer), and the viewer's `AudioEnable(true)` and
//!   `AudioCodec`.
//! - Microphone (PROTOCOL.md §14, 0xE2–0xE4): never.
//! - View only also stops `SetDisplayPreference` (§6.7: the host never changes its display mode
//!   for a view-only viewer; `ViewSize`, which only scales the stream, still flows).
//! - `security_keys` (PROTOCOL.md §7, 0x90–0x95): nothing unless the grant allows some kind, and
//!   never in view only. `SkCaps` / `SkOpen` only from the host and only for granted kinds,
//!   `SkEnable` only from the viewer; channel data, acks and closes need some granted kind (a
//!   close always passes: it only stops a channel). Which channel is which kind is the channel
//!   owner's check.
//! - Power commands and the privacy screen (PROTOCOL.md §12.5, 0xD0–0xD4) need `control`.
//! - Every display at once (PROTOCOL.md §13): seeing is always allowed; a pointer move for an extra
//!   display needs control like any other, and an envelope with anything else than what a display
//!   needs is refused.
//! - USB redirection (PROTOCOL.md §8.6, 0xA0–0xA4): grants carry no `usb` object yet (it comes
//!   with the `session.usb` audit events, USB_REDIRECTION.md §8 phase U3), and a missing one
//!   allows nothing: only `UsbDetach` and a withdrawing `UsbCaps` (`speeds` 0) pass, and only in
//!   their own direction.
//! - Updating the host (PROTOCOL.md §3.11, 0x49, 0x4A): never, the organization does that.

use super::api::{Direction, Permissions};
use crate::audio::wire::{MSG_AUDIO_CODEC, MSG_MIC_CONFIG, MSG_MIC_STATE, MSG_SOUND_CAPS, SOUND_CAPS_OPUS};
use crate::protocol::*;

/// Which way a record travels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    /// Viewer → host (`ClientMsg`).
    FromViewer,
    /// Host → viewer (`HostMsg`).
    FromHost,
}

impl Permissions {
    /// The rules as enforced: view only also stops everything the viewer would push.
    pub fn effective(self) -> Permissions {
        if self.control {
            return self;
        }
        Permissions {
            control: false,
            clipboard: Direction::from_flags(false, self.clipboard.to_viewer()),
            files: Direction::from_flags(false, self.files.to_viewer()),
            audio: self.audio,
            security_keys: Default::default(),
        }
    }

    /// May files copied on the host (PROTOCOL.md §6.7) or on the viewer (§6.8) be pasted on the other
    /// side?
    fn file_clip(self, copied_on: Flow) -> bool {
        match copied_on {
            Flow::FromHost => self.clipboard.to_viewer() && self.files.to_viewer(),
            Flow::FromViewer => self.clipboard.to_host() && self.files.to_host(),
        }
    }

    /// May files copied on the viewer's computer be pasted on the host (§6.8)?
    pub fn allows_copied_files_to_host(self) -> bool {
        self.effective().file_clip(Flow::FromViewer)
    }

    /// May files copied on the host be pasted on the viewer's computer (§6.7)?
    pub fn allows_copied_files_to_viewer(self) -> bool {
        self.effective().file_clip(Flow::FromHost)
    }

    /// May the viewer look through the host's files (§15)?
    pub fn folders(self) -> bool {
        let p = self.effective();
        p.control && p.files != Direction::Off
    }

    /// One line for prompts and status: what the session allows, from the host's point of view.
    pub fn describe(self) -> String {
        let p = self.effective();
        let dir = |d: Direction| match d {
            Direction::Both => "both ways",
            Direction::ToHost => "to this computer only",
            Direction::ToViewer => "from this computer only",
            Direction::Off => "off",
        };
        format!(
            "{}; clipboard {}; file transfer {}; sound {}",
            if p.control { "can use the keyboard and mouse" } else { "view only" },
            dir(p.clipboard),
            dir(p.files),
            if p.audio { "on" } else { "off" }
        )
    }

    /// Codec caps the viewer advertises in ClientHello for this session (features the session
    /// doesn't allow at all are not negotiated). Clipboard privacy (bit 16) and its switch (bit 24)
    /// go with clipboard (bit 8).
    pub fn filter_caps(self, caps: u32) -> u32 {
        let p = self.effective();
        let mut c = caps;
        if p.clipboard == Direction::Off {
            c &= !(CAP_CLIPBOARD | CAP_CLIPBOARD_PRIVACY | CAP_CLIPBOARD_SWITCH);
        }
        if p.files == Direction::Off {
            c &= !CAP_FILES;
        }
        if !p.file_clip(Flow::FromHost) {
            c &= !CAP_FILE_CLIP;
        }
        if !p.file_clip(Flow::FromViewer) {
            c &= !CAP_VIEWER_FILE_CLIP;
        }
        if !p.control {
            c &= !(CAP_GAMEPADS | CAP_POINTER_INPUT | CAP_POWER);
        }
        if !p.audio {
            c &= !(CAP_AUDIO_PCM | CAP_AUDIO_OPUS);
        }
        c &= !CAP_MICROPHONE;
        // Bit 17 only for a granted kind this build implements (PROTOCOL.md §7.2 step 1); the
        // viewer's own switch was applied before (seckey::viewer_caps).
        if crate::seckey::implemented(p.security_keys.kinds()) == 0 {
            c &= !CAP_SECURITY_KEYS;
        }
        c
    }

    /// May a record with plaintext `pt` travel this way in this session?
    pub fn allows(self, flow: Flow, pt: &[u8]) -> bool {
        let p = self.effective();
        let Some(&ty) = pt.first() else { return false };
        let viewer = flow == Flow::FromViewer;
        if crate::streams::is_ours(pt) {
            // What an envelope carries (PROTOCOL.md §13) counts as if it came alone.
            use crate::streams::{From, Msg};
            return match Msg::decode(pt, if viewer { From::Viewer } else { From::Host }) {
                Some(Msg::Data { inner, .. }) => self.allows(flow, inner),
                m => m.is_some(),
            };
        }
        match ty {
            MSG_MOUSE_MOVE | MSG_MOUSE_BUTTON | MSG_MOUSE_WHEEL | MSG_KEY | MSG_RELEASE_ALL | MSG_SCROLL | MSG_MOUSE_DELTA | MSG_KEY_EXTRA | MSG_TOUCH | MSG_PEN if viewer => {
                // ReleaseAll lets nothing new happen; it is always fine.
                p.control || ty == MSG_RELEASE_ALL
            }
            MSG_PAD_DETACH => viewer,
            MSG_PAD_ATTACH | MSG_PAD_STATE => viewer && p.control,
            MSG_PAD_CAPS | MSG_PAD_RUMBLE | MSG_PAD_RESULT => !viewer && p.control,
            // View only: the viewer never asks the host to change its display mode (§6.7); the
            // host still scales to the viewer's size (ViewSize is fine).
            MSG_SET_DISPLAY_PREFERENCE if viewer => p.control,
            MSG_POWER_COMMAND | MSG_PRIVACY_SWITCH => viewer && p.control,
            MSG_POWER_CAPS | MSG_POWER_RESULT | MSG_PRIVACY_STATE => !viewer && p.control,
            // No audio: the viewer never asks for it (turning it off is always fine).
            // Also from a view-only viewer: it only concerns what that viewer gets.
            MSG_CLIPBOARD_SWITCH | MSG_CLIPBOARD_TAKES => viewer && p.clipboard != Direction::Off,
            MSG_AUDIO_ENABLE if viewer => p.audio || pt.get(1) == Some(&0),
            MSG_CLIPBOARD => {
                if viewer {
                    p.clipboard.to_host()
                } else {
                    p.clipboard.to_viewer()
                }
            }
            // Capabilities go host → viewer only: a viewer sending them is tampering.
            MSG_CLIPBOARD_CAPS | MSG_FILE_CAPS if viewer => false,
            MSG_CLIPBOARD_CAPS if !viewer => p.clipboard != Direction::Off,
            MSG_AUDIO_CONFIG | MSG_AUDIO_FRAME if !viewer => p.audio,
            MSG_AUDIO_CODEC => viewer && p.audio,
            MSG_SOUND_CAPS => !viewer && p.audio && pt.get(1..5).is_some_and(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) & !SOUND_CAPS_OPUS == 0),
            MSG_MIC_CONFIG..=MSG_MIC_STATE => false,
            MSG_FILE_CAPS if !viewer => p.files != Direction::Off,
            MSG_FILE_OFFER..=MSG_FILE_DONE => {
                if pt.len() < 5 {
                    return false;
                }
                let id = u32::from_le_bytes([pt[1], pt[2], pt[3], pt[4]]);
                if ty == MSG_FILE_CANCEL || (ty == MSG_FILE_ANSWER && pt.get(5).is_some_and(|&s| s != 0)) {
                    return true;
                }
                if id & FILE_HOST_ID_BIT != 0 {
                    p.files.to_viewer()
                } else {
                    p.files.to_host()
                }
            }
            // Only the viewer asks, only the host answers (§6.9). The host can always say no.
            MSG_FILE_RESUME | MSG_FILE_RESUME_AT => {
                let Some(id) = pt.get(1..5) else { return false };
                let id = u32::from_le_bytes([id[0], id[1], id[2], id[3]]);
                let granted = match id & FILE_FETCH_ID_BITS {
                    // A list of copied files is judged like asking for it.
                    FILE_FETCH_ID_BITS => p.file_clip(Flow::FromHost),
                    FILE_HOST_FETCH_ID_BIT => p.file_clip(Flow::FromViewer),
                    FILE_HOST_ID_BIT => p.files.to_viewer(),
                    _ => p.files.to_host(),
                };
                viewer == (ty == MSG_FILE_RESUME) && (granted || (!viewer && pt.get(5).is_some_and(|&s| s != 0)))
            }
            MSG_FILE_PULL if viewer => p.files.to_viewer(),
            MSG_FILE_CLIP => p.file_clip(flow) || pt.get(5..9) == Some(&[0, 0, 0, 0][..]),
            MSG_FILE_CLIP_LISTING => p.file_clip(flow) || pt.get(5).is_some_and(|&s| s != 0),
            // Asking is for the files of the other side.
            MSG_FILE_CLIP_LIST | MSG_FILE_CLIP_FETCH => p.file_clip(if viewer { Flow::FromHost } else { Flow::FromViewer }),
            // Looking through files (§15) needs control, and files in the direction it is about. The host can
            // always say no.
            MSG_FILES_HELLO | MSG_FOLDER_OPEN => viewer && p.folders(),
            MSG_FILES_GET => viewer && p.folders() && p.files.to_viewer(),
            MSG_FILES_PUT | MSG_FOLDER_NEW => viewer && p.folders() && p.files.to_host(),
            MSG_FOLDER_LISTING => !viewer && p.folders(),
            MSG_FILES_RESULT => !viewer && (p.folders() || pt.get(5).is_some_and(|&s| s != 0)),
            MSG_SK_CAPS..=MSG_SK_CLOSE => {
                let granted = p.security_keys.kinds();
                match ty {
                    MSG_SK_CAPS | MSG_SK_OPEN if viewer => false,
                    MSG_SK_ENABLE if !viewer => false,
                    // Asking for nothing (turning everything off) is always fine.
                    MSG_SK_ENABLE => granted != 0 || pt.get(1..5) == Some(&[0, 0, 0, 0][..]),
                    MSG_SK_OPEN => pt.get(5).is_some_and(|&k| granted & crate::seckey::kind_bit(k) != 0),
                    // An offer may name granted kinds only; SkCaps{0} (withdraw) always passes.
                    MSG_SK_CAPS => pt.get(1..5).is_some_and(|b| {
                        u32::from_le_bytes([b[0], b[1], b[2], b[3]]) & !granted == 0
                    }),
                    MSG_SK_CLOSE => true,
                    _ => granted != 0,
                }
            }
            // Nothing is granted (§8.6): a detach only stops a device; a withdrawal only stops the feature.
            MSG_USB_DETACH => true,
            MSG_USB_CAPS => !viewer && pt.get(1..5) == Some(&[0, 0, 0, 0][..]),
            MSG_USB_ATTACH..=MSG_USB_ACK => false,
            // The two aren't paired.
            MSG_AWAY_SERVER => false,
            // The organization decides about updates, not whoever connects (PROTOCOL.md §3.11).
            MSG_UPDATE_HOST | MSG_UPDATE_STATE => false,
            MSG_FILE_PULL_RESULT if !viewer => p.files.to_viewer() || pt.get(1).is_some_and(|&s| s != 0),
            _ => true,
        }
    }
}

/// A filter closure for `net::Sender::set_filter` / the receive paths.
pub type PlainFilter = std::sync::Arc<dyn Fn(&[u8]) -> bool + Send + Sync>;

pub fn filter(perms: Permissions, flow: Flow) -> PlainFilter {
    std::sync::Arc::new(move |pt: &[u8]| perms.allows(flow, pt))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{ClientMsg, ClipboardData, FileMsg, FolderMsg, HostMsg};

    fn p(control: bool, clipboard: Direction, files: Direction, audio: bool) -> Permissions {
        Permissions { control, clipboard, files, audio, security_keys: Default::default() }
    }

    fn clip() -> ClipboardData {
        ClipboardData { seq: 1, text: Some("hi".into()), ..Default::default() }
    }

    fn offer(id: u32) -> FileMsg {
        FileMsg::Offer { id, total_bytes: 1, files: vec![crate::protocol::FileEntry { path: "a".into(), size: 1, mtime_ms: 0 }] }
    }

    #[test]
    fn view_only_drops_input_and_pushes() {
        let full = p(true, Direction::Both, Direction::Both, true);
        let view = p(false, Direction::Both, Direction::Both, true);
        let key = ClientMsg::Key { hid_usage: 4, down: true }.encode();
        let mv = ClientMsg::MouseMove { x: 0.5, y: 0.5 }.encode();
        let scroll = ClientMsg::Scroll { flags: 0, dx: 0.0, dy: 1.0 }.encode();
        assert!(full.allows(Flow::FromViewer, &key) && full.allows(Flow::FromViewer, &mv));
        for m in [&key, &mv, &scroll] {
            assert!(!view.allows(Flow::FromViewer, m));
        }
        assert!(view.allows(Flow::FromViewer, &ClientMsg::ReleaseAll.encode()));
        // Viewer pushes are refused, host → viewer data still flows.
        assert!(!view.allows(Flow::FromViewer, &ClientMsg::Clipboard(clip()).encode()));
        assert!(view.allows(Flow::FromHost, &HostMsg::Clipboard(clip()).encode()));
        assert!(!view.allows(Flow::FromViewer, &ClientMsg::File(offer(1)).encode()));
        assert!(view.allows(Flow::FromViewer, &ClientMsg::File(FileMsg::Ack { id: FILE_HOST_ID_BIT | 1, bytes: 1 }).encode()));
        assert_eq!(view.effective().files, Direction::ToViewer);
        // Video control and pings are always fine (the host scales to the viewer's size).
        for m in [ClientMsg::Ping { client_time_us: 1 }, ClientMsg::RequestKeyframe, ClientMsg::ViewSize { view_w: 100, view_h: 100 }] {
            assert!(view.allows(Flow::FromViewer, &m.encode()));
        }
        // Every display at once: looking is allowed, and an envelope doesn't get anything past the check.
        use crate::streams::{wrap, From, Msg};
        for m in [Msg::Open { stream: 1, display: 7, view_w: 100, view_h: 100 }, Msg::Close { stream: 1 }, Msg::Focus { stream: 1 }] {
            assert!(view.allows(Flow::FromViewer, &m.encode()), "{m:?}");
            assert!(!view.allows(Flow::FromHost, &m.encode()), "{m:?}");
        }
        for m in [ClientMsg::RequestKeyframe, ClientMsg::ViewSize { view_w: 100, view_h: 100 }] {
            assert!(view.allows(Flow::FromViewer, &wrap(1, &m.encode())));
        }
        for m in [&mv, &ClientMsg::Pen(crate::pointer::PenState::GONE).encode(), &ClientMsg::Touch(vec![crate::pointer::Contact { id: 1, phase: crate::pointer::Phase::Down, x: 0.5, y: 0.5, pressure: 0 }]).encode()] {
            assert!(full.allows(Flow::FromViewer, &wrap(1, m)) && !view.allows(Flow::FromViewer, &wrap(1, m)));
            assert!(!full.allows(Flow::FromHost, &wrap(1, m)));
        }
        for m in [&key, &scroll, &wrap(2, &mv), &ClientMsg::Clipboard(clip()).encode(), &ClientMsg::File(offer(1)).encode()] {
            assert!(!full.allows(Flow::FromViewer, &wrap(1, m)));
            assert!(Msg::decode(&wrap(1, m), From::Viewer).is_none());
        }
        // ...but view only never changes the host's display mode.
        let pref = ClientMsg::SetDisplayPreference { mode: DISPLAY_PREF_RETINA }.encode();
        assert!(!view.allows(Flow::FromViewer, &pref));
        assert!(full.allows(Flow::FromViewer, &pref));
        // Capabilities only ever come from the host.
        for ty in [crate::protocol::MSG_CLIPBOARD_CAPS, crate::protocol::MSG_FILE_CAPS] {
            let m = [ty, 3, 0, 0, 0, 0, 0, 0, 1];
            assert!(!full.allows(Flow::FromViewer, &m), "{ty:#x}");
            assert!(full.allows(Flow::FromHost, &m), "{ty:#x}");
        }
    }

    #[test]
    fn controllers_touch_and_pen_need_control() {
        use crate::pads::{PadKind, PadMsg};
        use crate::pointer::{Contact, PenState, Phase};
        let full = p(true, Direction::Off, Direction::Off, false);
        let view = p(false, Direction::Both, Direction::Both, true);
        let from_viewer = [
            ClientMsg::Touch(vec![Contact { id: 0, phase: Phase::Down, x: 0.5, y: 0.5, pressure: 0 }]),
            ClientMsg::Pen(PenState::GONE),
            ClientMsg::Pad(PadMsg::Attach { pad: 0, kind: PadKind::Xbox, features: 0 }),
            ClientMsg::Pad(PadMsg::State { pad: 0, state: Default::default() }),
        ];
        for m in from_viewer {
            assert!(full.allows(Flow::FromViewer, &m.encode()) && !view.allows(Flow::FromViewer, &m.encode()), "{m:?}");
        }
        for m in [PadMsg::Caps { status: 0, max_pads: 4, features: 1 }, PadMsg::Rumble { pad: 0, strong: 1, weak: 1 }, PadMsg::Result { pad: 0, result: 0 }] {
            let m = HostMsg::Pad(m).encode();
            assert!(full.allows(Flow::FromHost, &m) && !view.allows(Flow::FromHost, &m), "{m:?}");
            assert!(!full.allows(Flow::FromViewer, &m), "only a host says that: {m:?}");
        }
        assert!(view.allows(Flow::FromViewer, &ClientMsg::Pad(PadMsg::Detach { pad: 0 }).encode()), "it only ends something");
        let caps = CAP_GAMEPADS | CAP_POINTER_INPUT | CAP_INPUT_EXT;
        assert_eq!((full.filter_caps(caps), view.filter_caps(caps)), (caps, CAP_INPUT_EXT));
    }

    #[test]
    fn clipboard_directions_both_sides() {
        let to_host = p(true, Direction::ToHost, Direction::Off, false);
        assert!(to_host.allows(Flow::FromViewer, &ClientMsg::Clipboard(clip()).encode()));
        assert!(!to_host.allows(Flow::FromHost, &HostMsg::Clipboard(clip()).encode()));
        let to_viewer = p(true, Direction::ToViewer, Direction::Off, false);
        assert!(!to_viewer.allows(Flow::FromViewer, &ClientMsg::Clipboard(clip()).encode()));
        assert!(to_viewer.allows(Flow::FromHost, &HostMsg::Clipboard(clip()).encode()));
        let off = p(true, Direction::Off, Direction::Off, false);
        assert!(!off.allows(Flow::FromHost, &HostMsg::ClipboardCaps { formats: 3, max_bytes: 100 }.encode()));
        assert!(to_viewer.allows(Flow::FromHost, &HostMsg::ClipboardCaps { formats: 3, max_bytes: 100 }.encode()));
    }

    #[test]
    fn file_directions_follow_the_transfer_id() {
        let to_host = p(true, Direction::Off, Direction::ToHost, false);
        let viewer_id = 7;
        let host_id = FILE_HOST_ID_BIT | 7;
        let c = |m: FileMsg| ClientMsg::File(m).encode();
        let h = |m: FileMsg| HostMsg::File(m).encode();
        // The viewer's own transfer: its offer/chunks go out, the host's answer/acks come back.
        assert!(to_host.allows(Flow::FromViewer, &c(offer(viewer_id))));
        assert!(to_host.allows(Flow::FromViewer, &c(FileMsg::Chunk { id: viewer_id, index: 0, offset: 0, data: vec![1] })));
        assert!(to_host.allows(Flow::FromHost, &h(FileMsg::Answer { id: viewer_id, status: 0, detail: String::new() })));
        assert!(to_host.allows(Flow::FromHost, &h(FileMsg::Ack { id: viewer_id, bytes: 1 })));
        assert!(to_host.allows(Flow::FromHost, &h(FileMsg::Done { id: viewer_id, files: 1 })));
        // A host transfer is refused in both directions...
        assert!(!to_host.allows(Flow::FromHost, &h(offer(host_id))));
        assert!(!to_host.allows(Flow::FromHost, &h(FileMsg::Chunk { id: host_id, index: 0, offset: 0, data: vec![1] })));
        assert!(!to_host.allows(Flow::FromViewer, &c(FileMsg::Answer { id: host_id, status: 0, detail: String::new() })));
        assert!(!to_host.allows(Flow::FromViewer, &c(FileMsg::Pull)));
        // ...except a decline or a cancel.
        assert!(to_host.allows(Flow::FromViewer, &c(FileMsg::Answer { id: host_id, status: 1, detail: "no".into() })));
        assert!(to_host.allows(Flow::FromViewer, &c(FileMsg::Cancel { id: host_id, reason: 7, detail: String::new() })));
        // A modified host offering with a viewer-range id is still judged by the id.
        let to_viewer = p(true, Direction::Off, Direction::ToViewer, false);
        assert!(!to_viewer.allows(Flow::FromHost, &h(offer(viewer_id))));
        assert!(to_viewer.allows(Flow::FromHost, &h(offer(host_id))));
        assert!(to_viewer.allows(Flow::FromViewer, &c(FileMsg::Pull)));
        assert!(to_viewer.allows(Flow::FromHost, &h(FileMsg::PullResult { status: 0, detail: String::new() })));
        assert!(to_host.allows(Flow::FromHost, &h(FileMsg::PullResult { status: 11, detail: String::new() })));
        assert!(!to_host.allows(Flow::FromHost, &h(FileMsg::PullResult { status: 0, detail: String::new() })));
        // Going on after a lost connection is judged like the transfer itself (§6.9).
        let resume = |id| FileMsg::Resume { id, offer: [1; 32], index: 0, offset: 0 };
        let at = |id, status| FileMsg::ResumeAt { id, status, detail: String::new(), index: 0, offset: 0 };
        for (s, yes, no) in [(&to_host, viewer_id, host_id), (&to_viewer, host_id, viewer_id)] {
            assert!(s.allows(Flow::FromViewer, &c(resume(yes))) && s.allows(Flow::FromHost, &h(at(yes, 0))));
            assert!(!s.allows(Flow::FromViewer, &c(resume(no))) && !s.allows(Flow::FromHost, &h(at(no, 0))));
            assert!(s.allows(Flow::FromHost, &h(at(no, 1))), "the host can always say no");
            assert!(!s.allows(Flow::FromHost, &h(resume(yes))) && !s.allows(Flow::FromViewer, &c(at(yes, 0))), "the wrong side");
        }
        assert!(!to_host.allows(Flow::FromViewer, &[MSG_FILE_RESUME, 1, 0]), "truncated");
        // Off: not even FileCaps; truncated messages are refused.
        let off = p(true, Direction::Off, Direction::Off, false);
        assert!(!off.allows(Flow::FromHost, &h(FileMsg::Caps { flags: 3, max_total_bytes: 1, max_files: 1 })));
        assert!(!to_host.allows(Flow::FromViewer, &[MSG_FILE_CHUNK, 1, 0]));
        assert!(!to_host.allows(Flow::FromViewer, &[]));
    }

    #[test]
    fn copied_files_need_clipboard_and_files_to_the_viewer() {
        let c = |m: FileMsg| ClientMsg::File(m).encode();
        let h = |m: FileMsg| HostMsg::File(m).encode();
        let clip = |items| h(FileMsg::Clip { clip: 1, items });
        let listing = |status| h(FileMsg::ClipListing { clip: 1, status, detail: String::new(), total_bytes: 0, files: vec![] });
        let list = c(FileMsg::ClipList { clip: 1 });
        let fetch = c(FileMsg::ClipFetch { id: FILE_FETCH_ID_BITS | 1, clip: 1, first: 0, offset: 0 });
        let caps = CAP_CLIPBOARD | CAP_FILES | CAP_FILE_CLIP;
        for (clipboard, files, ok) in [
            (Direction::Both, Direction::Both, true),
            (Direction::ToViewer, Direction::ToViewer, true),
            (Direction::ToHost, Direction::Both, false),
            (Direction::Both, Direction::ToHost, false),
            (Direction::Off, Direction::Both, false),
            (Direction::Both, Direction::Off, false),
        ] {
            for control in [true, false] {
                let s = p(control, clipboard, files, false);
                let what = format!("control {control}, clipboard {clipboard:?}, files {files:?}");
                assert_eq!(s.allows(Flow::FromHost, &clip(2)), ok, "{what}");
                assert_eq!(s.allows(Flow::FromHost, &listing(0)), ok, "{what}");
                assert_eq!(s.allows(Flow::FromViewer, &list), ok, "{what}");
                assert_eq!(s.allows(Flow::FromViewer, &fetch), ok, "{what}");
                // Going on with a paste (§6.9).
                let id = FILE_FETCH_ID_BITS | 1;
                let at = |status| h(FileMsg::ResumeAt { id, status, detail: String::new(), index: 0, offset: 0 });
                assert_eq!(s.allows(Flow::FromViewer, &c(FileMsg::ClipFetch { id, clip: 1, first: 0, offset: 5 })), ok, "{what}");
                assert_eq!(s.allows(Flow::FromViewer, &c(FileMsg::Resume { id, offer: [1; 32], index: 0, offset: 0 })), ok, "{what}");
                assert_eq!(s.allows(Flow::FromHost, &at(0)), ok, "{what}");
                assert!(s.allows(Flow::FromHost, &at(11)), "{what}: the host can always say no");
                assert_eq!(s.filter_caps(caps) & CAP_FILE_CLIP != 0, ok, "{what}");
                assert!(s.allows(Flow::FromHost, &clip(0)) && s.allows(Flow::FromHost, &listing(11)), "{what}: nothing is given away");
                // The data of a fetch is judged like the host's own transfers.
                let chunk = h(FileMsg::Chunk { id: FILE_FETCH_ID_BITS | 1, index: 0, offset: 0, data: vec![1] });
                assert_eq!(s.allows(Flow::FromHost, &chunk), files.to_viewer(), "{what}");
            }
        }
        assert!(!p(true, Direction::Off, Direction::Off, false).allows(Flow::FromHost, &[MSG_FILE_CLIP, 1, 0]), "truncated");
    }

    #[test]
    fn the_viewers_copied_files_need_control_and_both_to_the_host() {
        let c = |m: FileMsg| ClientMsg::File(m).encode();
        let h = |m: FileMsg| HostMsg::File(m).encode();
        let clip = |items| c(FileMsg::Clip { clip: 1, items });
        let listing = |status| c(FileMsg::ClipListing { clip: 1, status, detail: String::new(), total_bytes: 0, files: vec![] });
        let id = FILE_HOST_FETCH_ID_BIT | 1;
        let (list, fetch) = (h(FileMsg::ClipList { clip: 1 }), h(FileMsg::ClipFetch { id, clip: 1, first: 0, offset: 0 }));
        for (control, clipboard, files, ok) in [
            (true, Direction::Both, Direction::Both, true),
            (true, Direction::ToHost, Direction::ToHost, true),
            (true, Direction::ToViewer, Direction::Both, false),
            (true, Direction::Both, Direction::ToViewer, false),
            (true, Direction::Off, Direction::Both, false),
            (true, Direction::Both, Direction::Off, false),
            (false, Direction::Both, Direction::Both, false),
        ] {
            let s = p(control, clipboard, files, false);
            let what = format!("control {control}, clipboard {clipboard:?}, files {files:?}");
            assert_eq!(s.allows(Flow::FromViewer, &clip(2)), ok, "{what}");
            assert_eq!(s.allows(Flow::FromViewer, &listing(0)), ok, "{what}");
            assert_eq!(s.allows(Flow::FromHost, &list), ok, "{what}");
            assert_eq!(s.allows(Flow::FromHost, &fetch), ok, "{what}");
            let at = |status| h(FileMsg::ResumeAt { id, status, detail: String::new(), index: 0, offset: 0 });
            assert_eq!(s.allows(Flow::FromHost, &h(FileMsg::ClipFetch { id, clip: 1, first: 0, offset: 5 })), ok, "{what}");
            assert_eq!(s.allows(Flow::FromViewer, &c(FileMsg::Resume { id, offer: [1; 32], index: 0, offset: 0 })), ok, "{what}");
            assert_eq!(s.allows(Flow::FromHost, &at(0)), ok, "{what}");
            assert!(s.allows(Flow::FromHost, &at(11)), "{what}: the host can always say no");
            assert_eq!(s.filter_caps(CAP_CLIPBOARD | CAP_FILES | CAP_VIEWER_FILE_CLIP) & CAP_VIEWER_FILE_CLIP != 0, ok, "{what}");
            assert!(s.allows(Flow::FromViewer, &clip(0)) && s.allows(Flow::FromViewer, &listing(11)), "{what}: nothing is given away");
            let chunk = c(FileMsg::Chunk { id, index: 0, offset: 0, data: vec![1] });
            assert_eq!(s.allows(Flow::FromViewer, &chunk), control && files.to_host(), "{what}");
        }
    }

    #[test]
    fn looking_through_files_needs_control_and_the_direction() {
        let result = |status| HostMsg::Folder(FolderMsg::Result { request: 1, status, detail: String::new(), id: 0 }).encode();
        let listing = HostMsg::Folder(FolderMsg::Listing { request: 1, status: 0, detail: String::new(), more: false, entries: vec![] }).encode();
        for control in [true, false] {
            for files in [Direction::Off, Direction::ToHost, Direction::ToViewer, Direction::Both] {
                let (s, what) = (p(control, Direction::Both, files, true), format!("control {control}, files {files:?}"));
                let any = control && files != Direction::Off;
                let c = |m: FolderMsg| s.allows(Flow::FromViewer, &ClientMsg::Folder(m).encode());
                assert_eq!(s.folders(), any, "{what}");
                assert_eq!(s.allows(Flow::FromViewer, &ClientMsg::FilesHello { version: 2, flags: 0, client_name: "v".into() }.encode()), any, "{what}");
                assert_eq!(c(FolderMsg::Open { request: 1, folder: 0, flags: 0 }), any, "{what}");
                assert_eq!(c(FolderMsg::Get { request: 1, ids: vec![1] }), control && files.to_viewer(), "{what}");
                assert_eq!(c(FolderMsg::Put { request: 1, folder: 1, transfer: 1 }), control && files.to_host(), "{what}");
                assert_eq!(c(FolderMsg::New { request: 1, folder: 1, name: "n".into() }), control && files.to_host(), "{what}");
                assert_eq!(s.allows(Flow::FromHost, &listing), any, "{what}");
                assert_eq!(s.allows(Flow::FromHost, &result(0)), any, "{what}");
                assert!(s.allows(Flow::FromHost, &result(1)), "{what}: the host can always say no");
                // Each side sends only its own.
                assert!(!s.allows(Flow::FromViewer, &listing) && !s.allows(Flow::FromViewer, &result(1)), "{what}");
                assert!(!s.allows(Flow::FromHost, &ClientMsg::Folder(FolderMsg::Open { request: 1, folder: 0, flags: 0 }).encode()), "{what}");
            }
        }
    }

    #[test]
    fn audio_and_caps() {
        let no_audio = p(true, Direction::Both, Direction::Both, false);
        assert!(!no_audio.allows(Flow::FromHost, &[MSG_AUDIO_FRAME, 0, 0]));
        assert!(!no_audio.allows(Flow::FromHost, &[MSG_AUDIO_CONFIG]));
        assert!(no_audio.allows(Flow::FromViewer, &ClientMsg::AudioEnable { enabled: false }.encode()));
        assert!(!no_audio.allows(Flow::FromViewer, &ClientMsg::AudioEnable { enabled: true }.encode()), "audio: false → no AudioEnable(true)");
        assert!(!no_audio.allows(Flow::FromViewer, &[MSG_AUDIO_ENABLE]), "truncated");
        let with_audio = p(false, Direction::Off, Direction::Off, true);
        assert!(with_audio.allows(Flow::FromViewer, &ClientMsg::AudioEnable { enabled: true }.encode()));
        let all = CAP_HEVC_420 | CAP_CLIPBOARD | CAP_FILES | CAP_AUDIO_PCM | CAP_DISPLAYS;
        assert_eq!(no_audio.filter_caps(all), all & !CAP_AUDIO_PCM);
        assert_eq!(Permissions::default().filter_caps(all), CAP_HEVC_420 | CAP_DISPLAYS);
        // View only with to_viewer clipboard keeps the clipboard cap (host → viewer still allowed).
        assert_eq!(p(false, Direction::ToHost, Direction::Both, true).filter_caps(all), all & !CAP_CLIPBOARD);
        let switch = [crate::protocol::MSG_CLIPBOARD_SWITCH, 1];
        for (clipboard, ok) in [(Direction::Off, false), (Direction::ToHost, false), (Direction::ToViewer, true), (Direction::Both, true)] {
            let view = p(false, clipboard, Direction::Both, true);
            assert_eq!(view.filter_caps(all | CAP_CLIPBOARD_SWITCH), if ok { all | CAP_CLIPBOARD_SWITCH } else { all & !CAP_CLIPBOARD }, "{clipboard:?}");
            assert_eq!(view.allows(Flow::FromViewer, &switch), ok, "{clipboard:?}");
            assert!(!view.allows(Flow::FromHost, &switch));
            let takes = ClientMsg::ClipboardTakes { formats: !0 }.encode();
            assert_eq!(view.allows(Flow::FromViewer, &takes), ok, "{clipboard:?}");
            assert!(!view.allows(Flow::FromHost, &takes));
        }
        let priv_ = all | CAP_CLIPBOARD_PRIVACY;
        assert_eq!(p(false, Direction::ToHost, Direction::Both, true).filter_caps(priv_), all & !CAP_CLIPBOARD, "privacy goes with clipboard");
        assert_eq!(p(true, Direction::Both, Direction::Both, true).filter_caps(priv_), priv_, "kept with clipboard");
        assert_eq!(
            p(false, Direction::Both, Direction::ToHost, true).describe(),
            "view only; clipboard from this computer only; file transfer off; sound on"
        );
        assert_eq!(p(true, Direction::Both, Direction::ToHost, false).describe(), "can use the keyboard and mouse; clipboard both ways; file transfer to this computer only; sound off");
    }

    #[test]
    fn power_needs_control() {
        let ask = [ClientMsg::PowerCommand { action: 3 }.encode(), ClientMsg::PrivacySwitch { on: 1 }.encode()];
        let tell = [HostMsg::PowerCaps(Default::default()).encode(), HostMsg::PowerResult { action: 3, status: 0 }.encode(), HostMsg::PrivacyState { on: true, reason: 0 }.encode()];
        for control in [true, false] {
            let s = p(control, Direction::Both, Direction::Both, true);
            assert_eq!(s.filter_caps(CAP_POWER | CAP_DISPLAYS), if control { CAP_POWER | CAP_DISPLAYS } else { CAP_DISPLAYS });
            for m in &ask {
                assert_eq!(s.allows(Flow::FromViewer, m), control);
                assert!(!s.allows(Flow::FromHost, m));
            }
            for m in &tell {
                assert_eq!(s.allows(Flow::FromHost, m), control);
                assert!(!s.allows(Flow::FromViewer, m));
            }
        }
    }

    /// PROTOCOL.md §3.11: an organization updates its computers, whatever else is allowed.
    #[test]
    fn nothing_about_updates() {
        use crate::protocol::{UpdateStep, Updates};
        let all = Permissions { control: true, clipboard: Direction::Both, files: Direction::Both, audio: true, security_keys: Default::default() };
        let app = HostMsg::HostApp { updates: Updates::Itself, version: "1.2.3".into() }.encode();
        let state = HostMsg::UpdateState { step: UpdateStep::Looking, percent: 0, version: String::new() }.encode();
        for (flow, pt) in [(Flow::FromViewer, ClientMsg::UpdateHost.encode()), (Flow::FromHost, app), (Flow::FromHost, state)] {
            assert!(!all.allows(flow, &pt), "{pt:?}");
        }
    }

    #[test]
    fn a_codec_with_sound_and_never_a_microphone() {
        use crate::audio::wire::{SoundMsg, SOUND_CAPS_MICROPHONE};
        let codec = ClientMsg::Sound(SoundMsg::Codec { codec: 2 }).encode();
        let caps = |flags| HostMsg::Sound(SoundMsg::Caps { flags }).encode();
        for audio in [true, false] {
            let s = p(true, Direction::Both, Direction::Both, audio);
            assert_eq!((s.allows(Flow::FromViewer, &codec), s.allows(Flow::FromHost, &caps(SOUND_CAPS_OPUS))), (audio, audio));
            assert!(!s.allows(Flow::FromHost, &caps(SOUND_CAPS_OPUS | SOUND_CAPS_MICROPHONE)) && !s.allows(Flow::FromHost, &caps(1)[..3]));
            assert!(!s.allows(Flow::FromHost, &codec) && !s.allows(Flow::FromViewer, &caps(1)));
            for ty in MSG_MIC_CONFIG..=MSG_MIC_STATE {
                assert!(!s.allows(Flow::FromViewer, &[ty; 9]) && !s.allows(Flow::FromHost, &[ty; 9]), "{ty:#x}");
            }
            assert_eq!(s.filter_caps(CAP_MICROPHONE | CAP_AUDIO_OPUS), if audio { CAP_AUDIO_OPUS } else { 0 });
        }
    }

    #[test]
    fn usb_default_deny() {
        use crate::usb::{UsbDeviceInfo, UsbMsg, USB_DETACHED, USB_SPEEDS_V1};
        let full: Permissions = serde_json::from_str(r#"{"control":true,"clipboard":"both","files":"both","audio":true,"security_keys":{"agents":true}}"#).unwrap();
        let caps = UsbMsg::Caps { speeds: USB_SPEEDS_V1, max_devices: 8, categories: 5 }.encode();
        let withdraw = UsbMsg::Caps { speeds: 0, max_devices: 0, categories: 0 }.encode();
        let attach = UsbMsg::Attach { device: 1, info: UsbDeviceInfo::default() }.encode();
        let data = UsbMsg::Data { device: 1, data: vec![0; 48] }.encode();
        let ack = UsbMsg::Ack { device: 1, bytes: 48 }.encode();
        let detach = UsbMsg::Detach { device: 1, reason: USB_DETACHED, detail: String::new() }.encode();
        for flow in [Flow::FromHost, Flow::FromViewer] {
            for m in [&caps, &attach, &data, &ack] {
                assert!(!full.allows(flow, m), "{flow:?} {:#x}", m[0]);
            }
            assert!(full.allows(flow, &detach), "{flow:?} detach");
        }
        assert!(full.allows(Flow::FromHost, &withdraw) && !full.allows(Flow::FromViewer, &withdraw));
        assert!(!full.allows(Flow::FromHost, &withdraw[..3]), "truncated");
        assert_eq!(full.filter_caps(CAP_USB | CAP_FILES) & CAP_USB, CAP_USB, "the bit itself is the viewer's (usb::viewer_caps clears it)");
    }

    #[test]
    fn security_keys_default_deny() {
        use crate::cloud::SecurityKeyGrant;
        use crate::seckey::{SkMsg, SK_CLOSE_CLOSED, SK_KIND_CTAP, SK_KIND_SSH_AGENT};
        let full = p(true, Direction::Both, Direction::Both, true);
        let agents = Permissions { security_keys: SecurityKeyGrant { agents: true, ..Default::default() }, ..full };
        let view = Permissions { control: false, ..agents };
        let caps = SkMsg::Caps { kinds: 2 }.encode();
        let enable = SkMsg::Enable { kinds: 2 }.encode();
        let off = SkMsg::Enable { kinds: 0 }.encode();
        let open_agent = SkMsg::Open { channel: 1, kind: SK_KIND_SSH_AGENT, label: String::new() }.encode();
        let open_ctap = SkMsg::Open { channel: 2, kind: SK_KIND_CTAP, label: String::new() }.encode();
        let data = SkMsg::Data { channel: 1, data: vec![0, 0, 0, 1, 11] }.encode();
        let ack = SkMsg::Ack { channel: 1, bytes: 5 }.encode();
        let close = SkMsg::Close { channel: 1, reason: SK_CLOSE_CLOSED, detail: String::new() }.encode();
        // A grant without security_keys (every existing one) and view only: nothing but closes
        // and turning it off.
        for none in [full, view] {
            assert!(!none.allows(Flow::FromHost, &caps) && !none.allows(Flow::FromHost, &open_agent));
            assert!(!none.allows(Flow::FromViewer, &enable) && none.allows(Flow::FromViewer, &off));
            for f in [Flow::FromHost, Flow::FromViewer] {
                assert!(!none.allows(f, &data) && !none.allows(f, &ack) && none.allows(f, &close));
            }
            assert_eq!(none.filter_caps(CAP_HEVC_420 | CAP_SECURITY_KEYS), CAP_HEVC_420);
        }
        assert_eq!(view.effective().security_keys, SecurityKeyGrant::default(), "view only forces it off");
        // Granted: the right directions, granted kinds only.
        assert!(agents.allows(Flow::FromHost, &caps) && !agents.allows(Flow::FromViewer, &caps));
        let wider = SkMsg::Caps { kinds: 0x0e }.encode();
        let withdraw = SkMsg::Caps { kinds: 0 }.encode();
        assert!(!agents.allows(Flow::FromHost, &wider), "an offer beyond the grant");
        assert!(agents.allows(Flow::FromHost, &withdraw), "withdrawing always passes");
        assert!(!agents.allows(Flow::FromHost, &caps[..4]), "truncated SkCaps");
        assert!(agents.allows(Flow::FromViewer, &enable) && !agents.allows(Flow::FromHost, &enable));
        assert!(agents.allows(Flow::FromHost, &open_agent) && !agents.allows(Flow::FromViewer, &open_agent));
        assert!(!agents.allows(Flow::FromHost, &open_ctap), "kind not granted");
        assert!(!agents.allows(Flow::FromHost, &open_agent[..5]), "truncated SkOpen");
        assert!(!agents.allows(Flow::FromHost, &[MSG_SK_OPEN, 1, 0, 0, 0, 200]), "out-of-range kind");
        for f in [Flow::FromHost, Flow::FromViewer] {
            assert!(agents.allows(f, &data) && agents.allows(f, &ack) && agents.allows(f, &close));
        }
        // Granted but not implemented in this build: no bit (PROTOCOL.md §7.2 step 1).
        let bit = if crate::seckey::implemented(agents.security_keys.kinds()) != 0 { CAP_SECURITY_KEYS } else { 0 };
        assert_eq!(agents.filter_caps(CAP_HEVC_420 | CAP_SECURITY_KEYS), CAP_HEVC_420 | bit);
    }
}
