//! Glide message encoding/decoding (docs/PROTOCOL.md §2.4 auth phase, §3). Platform independent.
//!
//! A message plaintext is `u8 message_type || payload`, all integers little-endian.

use std::fmt;

use crate::pads::PadMsg;
use crate::pointer::{self, Contact, PenState};

pub const PROTOCOL_VERSION: u16 = 2;
pub const DEFAULT_PORT: u16 = 7420;

// codec_caps bits
pub const CAP_HEVC_420: u32 = 1 << 0;
pub const CAP_HEVC_444: u32 = 1 << 1;
pub const CAP_H264_420: u32 = 1 << 2;
/// Bits 8+ are non-video features. Clipboard sync (§5).
pub const CAP_CLIPBOARD: u32 = 1 << 8;
/// Clipboard privacy metadata: concealed items and guarded clears (§5, step 4).
pub const CAP_CLIPBOARD_PRIVACY: u32 = 1 << 16;
/// `ClipboardCaps.formats` bit: the host accepted `CAP_CLIPBOARD_PRIVACY`.
pub const CLIP_CAPS_PRIVACY: u32 = 1 << 2;
/// Viewer plays PCM s16le audio (§3.2).
pub const CAP_AUDIO_PCM: u32 = 1 << 9;
/// Viewer plays Opus too (§3.2).
pub const CAP_AUDIO_OPUS: u32 = 1 << 10;
/// File transfer in both directions (§6).
pub const CAP_FILES: u32 = 1 << 11;
/// Display selection: DisplayList / DisplayChanged / SelectDisplay (PROTOCOL.md §3.5).
pub const CAP_DISPLAYS: u32 = 1 << 13;
/// Input extensions (§3.6): the viewer understands InputCaps and sends Scroll/MouseDelta/KeyExtra.
pub const CAP_INPUT_EXT: u32 = 1 << 12;

/// Security-key forwarding (§7): the viewer understands SkCaps and the channel messages
/// (`crate::seckey`). Set only when a kind is usable (`seckey::viewer_caps`: config
/// `security_keys` on, and in a Glide Cloud session the grant).
pub const CAP_SECURITY_KEYS: u32 = 1 << 17;
/// USB redirection (§8): the viewer understands UsbCaps and the device messages (`crate::usb`).
/// Set only with config `usb_redirection` on, outside Glide Cloud sessions (`usb::viewer_caps`).
pub const CAP_USB: u32 = 1 << 18;
/// Encrypted UDP video with TCP fallback (§9).
pub const CAP_UDP_VIDEO: u32 = 1 << 19;
/// Pasting files copied on the host (§6.7). Means nothing without `CAP_CLIPBOARD` and `CAP_FILES`.
pub const CAP_FILE_CLIP: u32 = 1 << 20;
/// The viewer understands `HostState` (§3.7).
pub const CAP_HOST_STATE: u32 = 1 << 21;
/// The viewer announces files copied on its computer, to paste on the host (§6.8). Means nothing
/// without `CAP_CLIPBOARD` and `CAP_FILES`.
pub const CAP_VIEWER_FILE_CLIP: u32 = 1 << 22;
/// The viewer sends `ClipboardSwitch` (§5). Where a negotiation asks for `CAP_CLIPBOARD`, this does too;
/// `CAP_CLIPBOARD` then says whether sync starts on.
pub const CAP_CLIPBOARD_SWITCH: u32 = 1 << 24;
/// Power commands, waking and the privacy screen (§12).
pub const CAP_POWER: u32 = 1 << 25;
/// Game controllers (§11): the viewer understands `PadCaps` and lends its controllers.
pub const CAP_GAMEPADS: u32 = 1 << 26;
/// Touch and pen (§3.10): the viewer sends them to a host whose `InputCaps` has their bits.
pub const CAP_POINTER_INPUT: u32 = 1 << 28;
/// The viewer could send a microphone (§14).
pub const CAP_MICROPHONE: u32 = 1 << 27;

/// ClientHello bits 14–15 describe the viewer keyboard geometry when known.
pub const CAP_KEYBOARD_ANSI: u32 = 1 << 14;
pub const CAP_KEYBOARD_ISO: u32 = 2 << 14;
pub const CAP_KEYBOARD_JIS: u32 = 3 << 14;

// Client -> Host message types
pub const MSG_CLIENT_HELLO: u8 = 0x01;
pub const MSG_MOUSE_MOVE: u8 = 0x10;
pub const MSG_MOUSE_BUTTON: u8 = 0x11;
pub const MSG_MOUSE_WHEEL: u8 = 0x12;
pub const MSG_KEY: u8 = 0x13;
pub const MSG_RELEASE_ALL: u8 = 0x14;
pub const MSG_VIEW_SIZE: u8 = 0x15;
/// Viewer → host: Mac display-mode preference for this session (v1.3).
pub const MSG_SET_DISPLAY_PREFERENCE: u8 = 0x16;
/// Stream a given Mac display (§3.5).
pub const MSG_SELECT_DISPLAY: u8 = 0x1A;
/// Input extensions (§3.6), viewer → host; only after the host's InputCaps.
pub const MSG_SCROLL: u8 = 0x17;
pub const MSG_MOUSE_DELTA: u8 = 0x18;
pub const MSG_KEY_EXTRA: u8 = 0x19;
/// Touch and pen (§3.10), encoded and decoded by `crate::pointer`.
pub const MSG_TOUCH: u8 = 0x1B;
pub const MSG_PEN: u8 = 0x1C;
pub const MSG_REQUEST_KEYFRAME: u8 = 0x20;
pub const MSG_SET_MODE: u8 = 0x21;
pub const MSG_PING: u8 = 0x30;
pub const MSG_CLIPBOARD: u8 = 0x50;
pub const MSG_AUDIO_ENABLE: u8 = 0x62;
/// Pairing: the user confirmed (1) / rejected (0) the code (§2.4). 0x08–0x0F: auth phase.
pub const MSG_PAIR_CONFIRM: u8 = 0x0A;
/// Latency instrumentation (§3.4), client -> host.
pub const MSG_LATENCY_ENABLE: u8 = 0x80;
pub const MSG_LATENCY_REPORT: u8 = 0x82;

// Host -> Client message types
pub const MSG_SERVER_HELLO: u8 = 0x02;
pub const MSG_VIDEO_CONFIG: u8 = 0x03;
pub const MSG_SHARP_LAYER_CONFIG: u8 = 0x04;
/// Auth phase (§2.4): `u8 code` (AUTH_*).
pub const MSG_AUTH_RESULT: u8 = 0x08;
/// Pairing: the host's 32-byte pairing nonce (opens the commitment from msg2).
pub const MSG_PAIR_REVEAL: u8 = 0x09;

// AuthResult codes (§2.4)
pub const AUTH_OK: u8 = 0;
pub const AUTH_UNKNOWN_VIEWER: u8 = 1;
pub const AUTH_PAIRING_CLOSED: u8 = 2;
pub const AUTH_DECLINED: u8 = 3;
pub const AUTH_TIMEOUT: u8 = 4;
pub const AUTH_BUSY: u8 = 5;
/// Host → viewer: current display preference + mode (v1.3).
pub const MSG_DISPLAY_INFO: u8 = 0x05;
/// The Mac's displays (§3.5, caps bit 13).
pub const MSG_DISPLAY_LIST: u8 = 0x06;
/// The streamed display changed, or a SelectDisplay was answered (§3.5).
pub const MSG_DISPLAY_CHANGED: u8 = 0x07;
/// DisplayList entry flags.
pub const DISPLAY_FLAG_MAIN: u8 = 1 << 0;
pub const DISPLAY_FLAG_BUILTIN: u8 = 1 << 1;
pub const DISPLAY_FLAG_HIDPI: u8 = 1 << 2;
/// What SelectDisplay(0) streams.
pub const DISPLAY_FLAG_DEFAULT: u8 = 1 << 3;
/// DisplayChanged reasons.
pub const DISPLAY_REASON_SELECTED: u8 = 0;
pub const DISPLAY_REASON_UNAVAILABLE: u8 = 1;
pub const DISPLAY_REASON_FALLBACK: u8 = 2;
pub const DISPLAY_REASON_RESTORED: u8 = 3;
pub const DISPLAY_REASON_HOST: u8 = 4;
pub const DISPLAY_REASON_DEFAULT: u8 = 5;

/// Mac display-mode preferences (SetDisplayPreference / DisplayInfo `u8 preference`).
pub const DISPLAY_PREF_AUTOMATIC: u8 = 0;
pub const DISPLAY_PREF_CRISP: u8 = 1;
pub const DISPLAY_PREF_SMOOTH: u8 = 2;
pub const DISPLAY_PREF_RETINA: u8 = 3;
/// Never change the display mode ("Don't change").
pub const DISPLAY_PREF_MANUAL: u8 = 4;
pub const MSG_PONG: u8 = 0x31;
pub const MSG_VIDEO_FRAME: u8 = 0x40;
pub const MSG_CURSOR_POS: u8 = 0x41;
pub const MSG_CURSOR_SHAPE: u8 = 0x42;
pub const MSG_CURSOR_SHAPE_REF: u8 = 0x43;
/// Host → viewer (§3.6): `u32 flags` (INPUT_CAPS_*), only to viewers with CAP_INPUT_EXT.
pub const MSG_INPUT_CAPS: u8 = 0x44;
/// Host → viewer (§3.6): not all of a typed text was seen where it went. Only after the viewer's Text.
pub const MSG_TEXT_MISSING: u8 = 0x45;
/// Host → viewer (§3.7): `u8 screen` (HOST_SCREEN_*), `u8 access` (HOST_ACCESS_*), only to viewers
/// with CAP_HOST_STATE.
pub const MSG_HOST_STATE: u8 = 0x46;
pub const HOST_SCREEN_DESKTOP: u8 = 0;
pub const HOST_SCREEN_ADMIN_PROMPT: u8 = 1;
pub const HOST_SCREEN_LOCK: u8 = 2;
pub const HOST_SCREEN_PROTECTED: u8 = 3;
pub const HOST_SCREEN_OTHER_SESSION: u8 = 4;
/// `HostState.access`: the stream shows the screen; the viewer's input reaches it.
pub const HOST_ACCESS_SHOWN: u8 = 1;
pub const HOST_ACCESS_INPUT: u8 = 2;
/// Only with the desktop: the host said before what its screen shows, and can't tell any more.
pub const HOST_ACCESS_UNSURE: u8 = 1 << 2;
/// Host → viewer (§3.8): `u8 type` (`HostType`), to every viewer.
pub const MSG_HOST_TYPE: u8 = 0x47;

/// Host → viewer (§3.11): `u8 how` ([`Updates`]), `str version`.
pub const MSG_HOST_APP: u8 = 0x49;
/// Viewer → host (§3.11): install the newest Glide on yourself. Only after `HostApp`.
pub const MSG_UPDATE_HOST: u8 = 0x49;
/// Host → viewer (§3.11): `u8 state` ([`UpdateStep`]), `u8 percent`, `str version`.
pub const MSG_UPDATE_STATE: u8 = 0x4A;

/// Who updates a computer's Glide (§3.11).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Updates {
    /// Glide, also when a viewer asks.
    Itself = 1,
    Homebrew = 2,
    Store = 3,
    Organization = 4,
    Packages = 5,
    ByHand = 6,
    /// Glide, but not when a viewer asks.
    NotFromViewers = 7,
}

impl Updates {
    pub fn from_wire(v: u8) -> Updates {
        use Updates::*;
        [Itself, Homebrew, Store, Organization, Packages, NotFromViewers].into_iter().find(|u| *u as u8 == v).unwrap_or(ByHand)
    }
}

/// How an update of the host goes (§3.11).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateStep {
    Looking,
    Downloading,
    Restarting,
    /// Nothing newer exists.
    Current,
    /// Couldn't find out.
    Unchecked,
    BadDownload,
    InUse,
    Refused,
    NoRoom,
    /// The last update went back to the old version.
    WentBack,
    /// A step or an end without an update that this version doesn't know.
    OtherStep,
    OtherEnd,
}

impl UpdateStep {
    const WIRE: [(UpdateStep, u8); 10] = [
        (UpdateStep::Looking, 1),
        (UpdateStep::Downloading, 2),
        (UpdateStep::Restarting, 3),
        (UpdateStep::Current, 4),
        (UpdateStep::Unchecked, 16),
        (UpdateStep::BadDownload, 17),
        (UpdateStep::InUse, 18),
        (UpdateStep::Refused, 19),
        (UpdateStep::NoRoom, 20),
        (UpdateStep::WentBack, 21),
    ];

    pub fn from_wire(v: u8) -> UpdateStep {
        Self::WIRE.iter().find(|(_, w)| *w == v).map_or(if v < 16 { UpdateStep::OtherStep } else { UpdateStep::OtherEnd }, |(s, _)| *s)
    }

    pub fn wire(self) -> u8 {
        match self {
            UpdateStep::OtherStep => 15,
            UpdateStep::OtherEnd => 255,
            s => Self::WIRE.iter().find(|(w, _)| *w == s).map_or(255, |(_, w)| *w),
        }
    }

    /// Over, without an update.
    pub fn failed(self) -> bool {
        self.wire() >= 16
    }
}

/// What kind of computer the host is (§3.8): for wording and for choosing what to offer. What it can
/// do is told by its capability messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostType {
    /// Not said, or a type this version doesn't know: "computer", with nothing specific to a system.
    Unknown,
    Mac,
    Windows,
    Linux,
}

impl HostType {
    pub fn from_wire(v: u8) -> HostType {
        match v {
            1 => HostType::Mac,
            2 => HostType::Windows,
            3 => HostType::Linux,
            _ => HostType::Unknown,
        }
    }
    pub fn wire(self) -> u8 {
        self as u8
    }
    /// Offer what only a Mac has. Hosts before 0.9.6 don't say what they are (`None`): they keep
    /// what they always had.
    pub fn is_mac(host: Option<HostType>) -> bool {
        matches!(host, None | Some(HostType::Mac))
    }
    /// Its name in the config (`PinnedHost::system`), as for a saved computer's `platform`.
    pub fn id(self) -> Option<&'static str> {
        match self {
            HostType::Mac => Some("mac"),
            HostType::Windows => Some("windows"),
            HostType::Linux => Some("linux"),
            HostType::Unknown => None,
        }
    }
    /// The host in a sentence of the Windows viewer, where "the PC" could be this one.
    pub fn the(host: Option<HostType>) -> &'static str {
        match host {
            None | Some(HostType::Mac) => "the Mac",
            Some(HostType::Windows) => "the other PC",
            Some(HostType::Linux | HostType::Unknown) => "the other computer",
        }
    }
}

/// Both directions (§3.9): `u8 state`, and with state 1 `str link`.
pub const MSG_AWAY_SERVER: u8 = 0x48;
/// Longest link that is read.
const MAX_AWAY_LINK: usize = 512;

/// The meeting point where the sender can be reached from anywhere (§3.9, docs/AWAY_PROTOCOL.md).
#[derive(Clone, PartialEq, Eq)]
pub enum AwayServer {
    None,
    /// Its link, not checked yet.
    At(String),
    /// Its user turned this off.
    Off,
}

/// Without the link, which holds an access key.
impl std::fmt::Debug for AwayServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            AwayServer::None => "AwayServer::None",
            AwayServer::At(_) => "AwayServer::At(…)",
            AwayServer::Off => "AwayServer::Off",
        })
    }
}

impl AwayServer {
    fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new(MSG_AWAY_SERVER);
        match self {
            AwayServer::None => w.u8(0),
            AwayServer::At(link) => w.u8(1).str(link),
            AwayServer::Off => w.u8(2),
        };
        w.finish()
    }
    /// None = a state this version doesn't know, or a link that is none: ignored.
    fn read(r: &mut Reader) -> Option<AwayServer> {
        match r.u8().ok()? {
            0 => Some(AwayServer::None),
            1 => r.str().ok().filter(|l| l.len() <= MAX_AWAY_LINK).map(AwayServer::At),
            2 => Some(AwayServer::Off),
            _ => None,
        }
    }
}

pub const MSG_CLIPBOARD_CAPS: u8 = 0x51;
pub const MSG_CLIPBOARD_SWITCH: u8 = 0x52;
pub const MSG_CLIPBOARD_TAKES: u8 = 0x53;
// Power, wake and privacy screen (§12): PowerCommand and PrivacySwitch come from the viewer.
pub const MSG_POWER_CAPS: u8 = 0xD0;
pub const MSG_POWER_COMMAND: u8 = 0xD1;
pub const MSG_POWER_RESULT: u8 = 0xD2;
pub const MSG_PRIVACY_SWITCH: u8 = 0xD3;
pub const MSG_PRIVACY_STATE: u8 = 0xD4;
/// Per-frame host pipeline timestamps (§3.4), host -> client.
pub const MSG_FRAME_TIMING: u8 = 0x81;

// Clipboard (§5)
pub const CLIP_FORMAT_TEXT: u8 = 1;
pub const CLIP_FORMAT_PNG: u8 = 2;
/// An HTML fragment and an RTF document (§5.1), next to the text.
pub const CLIP_FORMAT_HTML: u8 = 4;
pub const CLIP_FORMAT_RTF: u8 = 5;
/// `ClipboardCaps.formats` and `ClipboardTakes.formats` bits.
pub const CLIP_CAPS_TEXT: u32 = 1 << 0;
pub const CLIP_CAPS_PNG: u32 = 1 << 1;
/// The host follows `ClipboardSwitch`.
pub const CLIP_CAPS_SWITCH: u32 = 1 << 3;
pub const CLIP_CAPS_HTML: u32 = 1 << 4;
pub const CLIP_CAPS_RTF: u32 = 1 << 5;
/// Formatted text (§5.1). Who takes any of it also takes a picture next to a text.
pub const CLIP_CAPS_FORMATTED: u32 = CLIP_CAPS_HTML | CLIP_CAPS_RTF;
/// Max total item payload of one Clipboard message (CLIPBOARD_MAX).
pub const CLIPBOARD_MAX_BYTES: usize = 16 << 20;
pub const MSG_AUDIO_CONFIG: u8 = 0x60;
pub const MSG_AUDIO_FRAME: u8 = 0x61;

// File transfer (§6): 0x70-0x7F, both directions unless noted.
/// H→C only.
pub const MSG_FILE_CAPS: u8 = 0x70;
pub const MSG_FILE_OFFER: u8 = 0x71;
pub const MSG_FILE_ANSWER: u8 = 0x72;
pub const MSG_FILE_CHUNK: u8 = 0x73;
pub const MSG_FILE_END: u8 = 0x74;
pub const MSG_FILE_ACK: u8 = 0x75;
pub const MSG_FILE_CANCEL: u8 = 0x76;
pub const MSG_FILE_DONE: u8 = 0x77;
/// C→H only.
pub const MSG_FILE_PULL: u8 = 0x78;
/// H→C only.
pub const MSG_FILE_PULL_RESULT: u8 = 0x79;
/// H→C only (§6.7): the host's clipboard holds copied files.
pub const MSG_FILE_CLIP: u8 = 0x7A;
/// C→H only (§6.7).
pub const MSG_FILE_CLIP_LIST: u8 = 0x7B;
/// H→C only (§6.7).
pub const MSG_FILE_CLIP_LISTING: u8 = 0x7C;
/// C→H only (§6.7).
pub const MSG_FILE_CLIP_FETCH: u8 = 0x7D;
/// C→H only (§6.9).
pub const MSG_FILE_RESUME: u8 = 0x7E;
/// H→C only (§6.9).
pub const MSG_FILE_RESUME_AT: u8 = 0x7F;
/// Largest FileChunk payload.
pub const FILE_CHUNK_MAX: usize = 256 << 10;
/// A sender keeps at most this many chunk bytes unacknowledged (FileAck); protocol maximum.
pub const FILE_WINDOW: u64 = 1 << 20;
/// The window Glide's senders actually use: ≤ 512 KiB of file data sits ahead of an input event
/// or video frame anywhere in the pipe (~4 ms at 1 Gbit/s), still > the LAN bandwidth-delay product.
pub const FILE_SEND_WINDOW: u64 = 512 << 10;
/// FileCaps.flags: the host accepts files from the viewer.
pub const FILE_CAPS_RECEIVE: u32 = 1 << 0;
/// FileCaps.flags: the host can send files (menu, FilePull).
pub const FILE_CAPS_SEND: u32 = 1 << 1;
/// FileCaps.flags: the host announces copied files (§6.7).
pub const FILE_CAPS_CLIP: u32 = 1 << 2;
/// FileCaps.flags: the host can paste the viewer's copied files (§6.8).
pub const FILE_CAPS_PASTE: u32 = 1 << 3;
/// FileCaps.flags: the host goes on with a transfer after a lost connection (§6.9).
pub const FILE_CAPS_RESUME: u32 = 1 << 4;
/// FileCaps.flags: the viewer may look through the host's files (§15).
pub const FILE_CAPS_FOLDERS: u32 = 1 << 5;
/// FileCaps.flags: the host goes on with pastes of copied files after a lost connection (§6.9, v1.28).
pub const FILE_CAPS_PASTE_RESUME: u32 = 1 << 6;

// Looking through files (§15): 0xF0-0xF6.
/// C→H only.
pub const MSG_FOLDER_OPEN: u8 = 0xF0;
/// H→C only.
pub const MSG_FOLDER_LISTING: u8 = 0xF1;
/// C→H only.
pub const MSG_FILES_GET: u8 = 0xF2;
/// H→C only.
pub const MSG_FILES_RESULT: u8 = 0xF3;
/// C→H only.
pub const MSG_FILES_PUT: u8 = 0xF4;
/// C→H only.
pub const MSG_FOLDER_NEW: u8 = 0xF5;
/// C→H only, in the place of ClientHello.
pub const MSG_FILES_HELLO: u8 = 0xF6;
/// FolderOpen.folder: the places to start from.
pub const FOLDER_START: u32 = 0;
/// FolderOpen.flags: hidden files too.
pub const FOLDER_HIDDEN: u8 = 1 << 0;

/// Host-chosen transfer ids have bit 31 set; viewer ids are 1..=0x7FFF_FFFF.
pub const FILE_HOST_ID_BIT: u32 = 0x8000_0000;
/// Fetches of copied files (§6.7) have bits 31 and 30 set. The viewer picks these ids, the host sends the data.
pub const FILE_FETCH_ID_BITS: u32 = 0xC000_0000;
/// The same the other way round (§6.8): bit 30 without bit 31. The host picks these ids.
pub const FILE_HOST_FETCH_ID_BIT: u32 = 0x4000_0000;

// Security keys (§7): 0x90-0x95, encoded and decoded by `crate::seckey::SkMsg`.
/// H→C only.
pub const MSG_SK_CAPS: u8 = 0x90;
/// C→H only.
pub const MSG_SK_ENABLE: u8 = 0x91;
/// H→C only.
pub const MSG_SK_OPEN: u8 = 0x92;
pub const MSG_SK_DATA: u8 = 0x93;
pub const MSG_SK_ACK: u8 = 0x94;
pub const MSG_SK_CLOSE: u8 = 0x95;

// USB redirection (§8): 0xA0-0xA4, encoded and decoded by `crate::usb::UsbMsg`.
/// H→C only.
pub const MSG_USB_CAPS: u8 = 0xA0;
/// C→H only.
pub const MSG_USB_ATTACH: u8 = 0xA1;
pub const MSG_USB_DATA: u8 = 0xA2;
pub const MSG_USB_ACK: u8 = 0xA3;
pub const MSG_USB_DETACH: u8 = 0xA4;

// Game controllers (§11): 0xD8-0xDD, encoded and decoded by `crate::pads::PadMsg`.
/// H→C only.
pub const MSG_PAD_CAPS: u8 = 0xD8;
/// C→H only.
pub const MSG_PAD_ATTACH: u8 = 0xD9;
/// C→H only.
pub const MSG_PAD_STATE: u8 = 0xDA;
/// C→H only.
pub const MSG_PAD_DETACH: u8 = 0xDB;
/// H→C only.
pub const MSG_PAD_RUMBLE: u8 = 0xDC;
/// H→C only.
pub const MSG_PAD_RESULT: u8 = 0xDD;

// AudioConfig codecs
pub const AUDIO_CODEC_OFF: u8 = 0;
pub const AUDIO_CODEC_PCM_S16: u8 = 1;
pub const AUDIO_CODEC_OPUS: u8 = 2;

// Input extensions (§3.6)
/// InputCaps flags: which messages the host accepts.
pub const INPUT_CAPS_SCROLL: u32 = 1 << 0;
pub const INPUT_CAPS_RELATIVE: u32 = 1 << 1;
pub const INPUT_CAPS_LOCKS: u32 = 1 << 2;
pub const INPUT_CAPS_CONSUMER: u32 = 1 << 3;
pub const INPUT_CAPS_TEXT: u32 = 1 << 4;
/// §3.10, only to viewers with `CAP_POINTER_INPUT`.
pub const INPUT_CAPS_TOUCH: u32 = 1 << 5;
pub const INPUT_CAPS_PEN: u32 = 1 << 6;
/// Scroll flags bit0: touchpad / high-resolution wheel.
pub const SCROLL_PRECISE: u8 = 1;
/// KeyExtra kinds.
pub const KEY_EXTRA_LOCKS: u8 = 0;
pub const KEY_EXTRA_CONSUMER: u8 = 1;
pub const KEY_EXTRA_TEXT: u8 = 2;
/// LockState bits.
pub const LOCK_CAPS: u8 = 1;
pub const LOCK_NUM: u8 = 2;
pub const LOCK_SCROLL: u8 = 4;

pub const MOUSE_LEFT: u8 = 0;
pub const MOUSE_RIGHT: u8 = 1;
pub const MOUSE_MIDDLE: u8 = 2;
pub const MOUSE_BACK: u8 = 3;
pub const MOUSE_FORWARD: u8 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Fast = 0,
    Sharp = 1,
    /// 4:2:0 base layer while changing + 4:4:4 refinement layer at rest (§3.1).
    Hybrid = 2,
}

impl Mode {
    pub fn from_u8(v: u8) -> Mode {
        match v {
            1 => Mode::Sharp,
            2 => Mode::Hybrid,
            _ => Mode::Fast,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Mode::Fast => "fast",
            Mode::Sharp => "sharp",
            Mode::Hybrid => "hybrid",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Hevc,
    H264,
    Unknown(u8),
}

impl Codec {
    pub fn from_u8(v: u8) -> Codec {
        match v {
            1 => Codec::Hevc,
            2 => Codec::H264,
            x => Codec::Unknown(x),
        }
    }
    pub fn to_u8(self) -> u8 {
        match self {
            Codec::Hevc => 1,
            Codec::H264 => 2,
            Codec::Unknown(x) => x,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Codec::Hevc => "HEVC",
            Codec::H264 => "H.264",
            Codec::Unknown(_) => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoConfig {
    pub width: u16,
    pub height: u16,
    pub codec: Codec,
    /// 0 = 4:2:0, 1 = 4:4:4
    pub chroma: u8,
    /// 0 = BT.709 limited
    pub color: u8,
    pub scale: f32,
}

impl VideoConfig {
    pub fn chroma_name(&self) -> &'static str {
        if self.chroma == 1 { "4:4:4" } else { "4:2:0" }
    }
}

/// One clipboard snapshot (§5): `u32 seq`, `u8 count`, count × (`u8 format`, `u32 len`, bytes).
/// All present items are alternative representations of the same content.
#[derive(Clone, PartialEq, Default)]
pub struct ClipboardData {
    pub seq: u32,
    /// UTF-8 with LF line endings.
    pub text: Option<String>,
    /// A complete PNG file.
    pub png: Option<Vec<u8>>,
    /// §5.1: an HTML fragment, only next to `text`. As it came: `clipboard::take_formatted` cleans it.
    pub html: Option<String>,
    /// §5.1: an RTF document, only next to `text`. The same goes for it.
    pub rtf: Option<Vec<u8>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClipboardPrivacy {
    #[default]
    Ordinary = 0,
    Concealed = 1,
    Clear = 2,
}

impl ClipboardData {
    pub fn is_empty(&self) -> bool {
        self.text.is_none() && self.png.is_none()
    }
    /// Sum of item payload lengths (what CLIPBOARD_MAX_BYTES applies to).
    pub fn payload_len(&self) -> usize {
        self.items().iter().map(|(_, b)| b.len()).sum()
    }
    fn items(&self) -> Vec<(u8, &[u8])> {
        [
            (CLIP_FORMAT_TEXT, self.text.as_ref().map(|t| t.as_bytes())),
            (CLIP_FORMAT_PNG, self.png.as_deref()),
            (CLIP_FORMAT_HTML, self.html.as_ref().map(|h| h.as_bytes())),
            (CLIP_FORMAT_RTF, self.rtf.as_deref()),
        ]
        .into_iter()
        .filter_map(|(f, b)| Some((f, b?)))
        .collect()
    }
    /// Size/format summary for logs (never the content: it may be a password).
    pub fn describe(&self) -> String {
        let name = |f| match f {
            CLIP_FORMAT_TEXT => "text",
            CLIP_FORMAT_PNG => "png",
            CLIP_FORMAT_HTML => "html",
            _ => "rtf",
        };
        let mut parts: Vec<String> = self.items().iter().map(|(f, b)| format!("{} {} bytes", name(*f), b.len())).collect();
        if parts.is_empty() {
            parts.push("empty".into());
        }
        format!("{} (seq {})", parts.join(" + "), self.seq)
    }
    fn write(&self, w: &mut Writer, privacy: ClipboardPrivacy) {
        let items = self.items();
        w.u32(self.seq).u8(items.len() as u8 + (privacy != ClipboardPrivacy::Ordinary) as u8);
        for (format, b) in items {
            w.u8(format).u32(b.len() as u32).bytes(b);
        }
        if privacy != ClipboardPrivacy::Ordinary {
            w.u8(3).u32(1).u8(privacy as u8);
        }
    }
    fn read(r: &mut Reader) -> Result<(ClipboardData, ClipboardPrivacy), DecodeError> {
        let mut privacy = ClipboardPrivacy::Ordinary;
        let mut c = ClipboardData { seq: r.u32()?, ..Default::default() };
        let n = r.u8()?;
        for _ in 0..n {
            let fmt = r.u8()?;
            let len = r.u32()? as usize;
            let b = r.take(len)?;
            match fmt {
                3 => privacy = match (privacy, b) {
                    (ClipboardPrivacy::Ordinary, [1]) => ClipboardPrivacy::Concealed,
                    (ClipboardPrivacy::Ordinary, [2]) if n == 1 => ClipboardPrivacy::Clear,
                    _ => return Err(DecodeError::BadLength(MSG_CLIPBOARD)),
                },
                // Invalid UTF-8 is replaced, not fatal (§5).
                CLIP_FORMAT_TEXT if c.text.is_none() => c.text = Some(String::from_utf8_lossy(b).into_owned()),
                CLIP_FORMAT_PNG if c.png.is_none() => c.png = Some(b.to_vec()),
                CLIP_FORMAT_HTML if c.html.is_none() => c.html = Some(String::from_utf8_lossy(b).into_owned()),
                CLIP_FORMAT_RTF if c.rtf.is_none() => c.rtf = Some(b.to_vec()),
                _ => {} // unknown format or duplicate: skip
            }
        }
        Ok((c, privacy))
    }
}

impl fmt::Debug for ClipboardData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ClipboardData({})", self.describe())
    }
}

/// `AudioConfig` (0x60, §3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioConfig {
    /// AUDIO_CODEC_* (0 = host has no audio).
    pub codec: u8,
    pub sample_rate: u32,
    pub channels: u8,
    /// Nominal samples per channel per AudioFrame (informational).
    pub frame_samples: u16,
}

/// One file of a FileOffer (§6). `path` is '/'-separated and relative; receivers sanitize it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    pub path: String,
    pub size: u64,
    /// Modification time, ms since the Unix epoch (0 = unknown).
    pub mtime_ms: i64,
}

/// File-transfer messages (§6), carried by both `ClientMsg::File` and `HostMsg::File`.
#[derive(Clone, PartialEq, Eq)]
pub enum FileMsg {
    /// 0x70, H→C: `flags` = FILE_CAPS_* bits.
    Caps { flags: u32, max_total_bytes: u64, max_files: u32 },
    /// 0x71: `total_bytes` = sum of the sizes.
    Offer { id: u32, total_bytes: u64, files: Vec<FileEntry> },
    /// 0x72: `status` 0 = accepted, else a decline reason (`files::status`).
    Answer { id: u32, status: u8, detail: String },
    /// 0x73: 1..=FILE_CHUNK_MAX bytes of file `index` at `offset`.
    Chunk { id: u32, index: u32, offset: u64, data: Vec<u8> },
    /// 0x74: file `index` is complete; SHA-256 of its content.
    End { id: u32, index: u32, sha256: [u8; 32] },
    /// 0x75: receiver has written `bytes` bytes of this transfer so far (flow control).
    Ack { id: u32, bytes: u64 },
    /// 0x76: either side gives up on transfer `id`.
    Cancel { id: u32, reason: u8, detail: String },
    /// 0x77: receiver verified and saved all `files` files.
    Done { id: u32, files: u32 },
    /// 0x78, C→H: send the files on the Mac's pasteboard.
    Pull,
    /// 0x79, H→C: answer to Pull (0 = an offer follows).
    PullResult { status: u8, detail: String },
    /// 0x7A, H→C: the host's clipboard holds `items` copied files and folders (0 = no longer).
    Clip { clip: u32, items: u32 },
    /// 0x7B, C→H: which files are those?
    ClipList { clip: u32 },
    /// 0x7C, H→C: answer to ClipList; `files` is empty unless `status` is 0.
    ClipListing { clip: u32, status: u8, detail: String, total_bytes: u64, files: Vec<FileEntry> },
    /// 0x7D, C→H: send the listed files from index `first` on, as transfer `id`. The first one from byte `offset` on,
    /// which only a paste that goes on after a lost connection asks for (§6.9).
    ClipFetch { id: u32, clip: u32, first: u32, offset: u64 },
    /// 0x7E, C→H: go on with transfer `id`, whose offer has this SHA-256 (`FileMsg::fingerprint`). Or with the pastes
    /// of a list of copied files: `id` is then the clip's number with the bits of a fetch, and the hash is the list's.
    /// `index` and `offset`: what the viewer has of a transfer it receives, 0 for one it sends.
    Resume { id: u32, offer: [u8; 32], index: u32, offset: u64 },
    /// 0x7F, H→C: answer to Resume; with `status` 0 the data goes on at `offset` of file `index`.
    ResumeAt { id: u32, status: u8, detail: String, index: u32, offset: u64 },
}

impl fmt::Debug for FileMsg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // What a log may hold (PRIVACY.md): no contents and no names, which a detail can have too.
            FileMsg::Chunk { id, index, offset, data } => {
                write!(f, "Chunk {{ id: {id:#x}, index: {index}, offset: {offset}, len: {} }}", data.len())
            }
            FileMsg::Caps { flags, max_total_bytes, max_files } => {
                write!(f, "Caps {{ flags: {flags:#x}, max_total_bytes: {max_total_bytes}, max_files: {max_files} }}")
            }
            FileMsg::Offer { id, total_bytes, files } => write!(f, "Offer {{ id: {id:#x}, total_bytes: {total_bytes}, files: {} }}", files.len()),
            FileMsg::Answer { id, status, .. } => write!(f, "Answer {{ id: {id:#x}, status: {status} }}"),
            FileMsg::End { id, index, .. } => write!(f, "End {{ id: {id:#x}, index: {index} }}"),
            FileMsg::Ack { id, bytes } => write!(f, "Ack {{ id: {id:#x}, bytes: {bytes} }}"),
            FileMsg::Cancel { id, reason, .. } => write!(f, "Cancel {{ id: {id:#x}, reason: {reason} }}"),
            FileMsg::Done { id, files } => write!(f, "Done {{ id: {id:#x}, files: {files} }}"),
            FileMsg::Pull => write!(f, "Pull"),
            FileMsg::PullResult { status, .. } => write!(f, "PullResult {{ status: {status} }}"),
            FileMsg::Clip { clip, items } => write!(f, "Clip {{ clip: {clip}, items: {items} }}"),
            FileMsg::ClipList { clip } => write!(f, "ClipList {{ clip: {clip} }}"),
            FileMsg::ClipListing { clip, status, total_bytes, files, .. } => {
                write!(f, "ClipListing {{ clip: {clip}, status: {status}, total_bytes: {total_bytes}, files: {} }}", files.len())
            }
            FileMsg::ClipFetch { id, clip, first, offset } => write!(f, "ClipFetch {{ id: {id:#x}, clip: {clip}, first: {first}, offset: {offset} }}"),
            FileMsg::Resume { id, index, offset, .. } => write!(f, "Resume {{ id: {id:#x}, index: {index}, offset: {offset} }}"),
            FileMsg::ResumeAt { id, status, index, offset, .. } => {
                write!(f, "ResumeAt {{ id: {id:#x}, status: {status}, index: {index}, offset: {offset} }}")
            }
        }
    }
}

impl FileMsg {
    pub fn is_file_type(t: u8) -> bool {
        (MSG_FILE_CAPS..=MSG_FILE_RESUME_AT).contains(&t)
    }

    /// What `Resume` names an offer by: the SHA-256 of its message.
    pub fn fingerprint(&self) -> [u8; 32] {
        use sha2::Digest;
        sha2::Sha256::digest(self.encode()).into()
    }

    pub fn encode(&self) -> Vec<u8> {
        match self {
            FileMsg::Caps { flags, max_total_bytes, max_files } => {
                Writer::new(MSG_FILE_CAPS).u32(*flags).u64(*max_total_bytes).u32(*max_files).finish()
            }
            FileMsg::Offer { id, total_bytes, files } => {
                let mut w = Writer::new(MSG_FILE_OFFER);
                w.u32(*id).u64(*total_bytes);
                write_entries(&mut w, files);
                w.finish()
            }
            FileMsg::Answer { id, status, detail } => Writer::new(MSG_FILE_ANSWER).u32(*id).u8(*status).str(detail).finish(),
            FileMsg::Chunk { id, index, offset, data } => {
                let mut w = Writer::new(MSG_FILE_CHUNK);
                w.buf.reserve(data.len() + 16);
                w.u32(*id).u32(*index).u64(*offset).bytes(data).finish()
            }
            FileMsg::End { id, index, sha256 } => Writer::new(MSG_FILE_END).u32(*id).u32(*index).bytes(sha256).finish(),
            FileMsg::Ack { id, bytes } => Writer::new(MSG_FILE_ACK).u32(*id).u64(*bytes).finish(),
            FileMsg::Cancel { id, reason, detail } => Writer::new(MSG_FILE_CANCEL).u32(*id).u8(*reason).str(detail).finish(),
            FileMsg::Done { id, files } => Writer::new(MSG_FILE_DONE).u32(*id).u32(*files).finish(),
            FileMsg::Pull => vec![MSG_FILE_PULL],
            FileMsg::PullResult { status, detail } => Writer::new(MSG_FILE_PULL_RESULT).u8(*status).str(detail).finish(),
            FileMsg::Clip { clip, items } => Writer::new(MSG_FILE_CLIP).u32(*clip).u32(*items).finish(),
            FileMsg::ClipList { clip } => Writer::new(MSG_FILE_CLIP_LIST).u32(*clip).finish(),
            FileMsg::ClipListing { clip, status, detail, total_bytes, files } => {
                let mut w = Writer::new(MSG_FILE_CLIP_LISTING);
                w.u32(*clip).u8(*status).str(detail).u64(*total_bytes);
                write_entries(&mut w, files);
                w.finish()
            }
            FileMsg::ClipFetch { id, clip, first, offset } => {
                let mut w = Writer::new(MSG_FILE_CLIP_FETCH);
                w.u32(*id).u32(*clip).u32(*first);
                if *offset != 0 {
                    w.u64(*offset);
                }
                w.finish()
            }
            FileMsg::Resume { id, offer, index, offset } => Writer::new(MSG_FILE_RESUME).u32(*id).bytes(offer).u32(*index).u64(*offset).finish(),
            FileMsg::ResumeAt { id, status, detail, index, offset } => {
                Writer::new(MSG_FILE_RESUME_AT).u32(*id).u8(*status).str(detail).u32(*index).u64(*offset).finish()
            }
        }
    }

    /// Decode a file message (type byte `t` already read). Strings are decoded lossily: a bad
    /// name must not be a fatal protocol error (receivers sanitize/refuse it instead).
    fn read(t: u8, r: &mut Reader) -> Result<FileMsg, DecodeError> {
        Ok(match t {
            MSG_FILE_CAPS => FileMsg::Caps { flags: r.u32()?, max_total_bytes: r.u64()?, max_files: r.u32()? },
            MSG_FILE_OFFER => {
                let id = r.u32()?;
                let total_bytes = r.u64()?;
                FileMsg::Offer { id, total_bytes, files: read_entries(t, r)? }
            }
            MSG_FILE_ANSWER => FileMsg::Answer { id: r.u32()?, status: r.u8()?, detail: r.str_lossy()? },
            MSG_FILE_CHUNK => FileMsg::Chunk { id: r.u32()?, index: r.u32()?, offset: r.u64()?, data: r.rest().to_vec() },
            MSG_FILE_END => {
                let id = r.u32()?;
                let index = r.u32()?;
                let sha256: [u8; 32] = r.take(32)?.try_into().unwrap();
                FileMsg::End { id, index, sha256 }
            }
            MSG_FILE_ACK => FileMsg::Ack { id: r.u32()?, bytes: r.u64()? },
            MSG_FILE_CANCEL => FileMsg::Cancel { id: r.u32()?, reason: r.u8()?, detail: r.str_lossy()? },
            MSG_FILE_DONE => FileMsg::Done { id: r.u32()?, files: r.u32()? },
            MSG_FILE_PULL => FileMsg::Pull,
            MSG_FILE_PULL_RESULT => FileMsg::PullResult { status: r.u8()?, detail: r.str_lossy()? },
            MSG_FILE_CLIP => FileMsg::Clip { clip: r.u32()?, items: r.u32()? },
            MSG_FILE_CLIP_LIST => FileMsg::ClipList { clip: r.u32()? },
            MSG_FILE_CLIP_LISTING => {
                let (clip, status, detail) = (r.u32()?, r.u8()?, r.str_lossy()?);
                let total_bytes = r.u64()?;
                FileMsg::ClipListing { clip, status, detail, total_bytes, files: read_entries(t, r)? }
            }
            MSG_FILE_CLIP_FETCH => FileMsg::ClipFetch { id: r.u32()?, clip: r.u32()?, first: r.u32()?, offset: if r.remaining() == 0 { 0 } else { r.u64()? } },
            MSG_FILE_RESUME => FileMsg::Resume { id: r.u32()?, offer: r.take(32)?.try_into().unwrap(), index: r.u32()?, offset: r.u64()? },
            MSG_FILE_RESUME_AT => FileMsg::ResumeAt { id: r.u32()?, status: r.u8()?, detail: r.str_lossy()?, index: r.u32()?, offset: r.u64()? },
            _ => return Err(DecodeError::BadLength(t)),
        })
    }
}

/// `u32 count` and the entries of a FileOffer or FileClipListing.
fn write_entries(w: &mut Writer, files: &[FileEntry]) {
    w.u32(files.len() as u32);
    for f in files {
        w.str(&f.path).u64(f.size).u64(f.mtime_ms as u64);
    }
}

fn read_entries(t: u8, r: &mut Reader) -> Result<Vec<FileEntry>, DecodeError> {
    let n = r.u32()? as usize;
    // Each entry is at least 18 bytes: don't trust `n` for the allocation.
    if n > r.remaining() / 18 {
        return Err(DecodeError::BadLength(t));
    }
    let mut files = Vec::with_capacity(n);
    for _ in 0..n {
        let path = r.str_lossy()?;
        files.push(FileEntry { path, size: r.u64()?, mtime_ms: r.u64()? as i64 });
    }
    Ok(files)
}

/// What a `FolderEntry` is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderKind {
    Folder,
    File,
    LinkToFolder,
    LinkToFile,
    /// Shown, but nothing can be done with it. Also every kind of a later version.
    Other,
    /// One of the places to start from.
    Start,
}

impl FolderKind {
    fn code(self) -> u8 {
        self as u8
    }

    fn from_code(c: u8) -> FolderKind {
        match c {
            0 => FolderKind::Folder,
            1 => FolderKind::File,
            2 => FolderKind::LinkToFolder,
            3 => FolderKind::LinkToFile,
            5 => FolderKind::Start,
            _ => FolderKind::Other,
        }
    }
}

/// One thing in a folder of the host (§15). `id` is the host's number for it, on this connection only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderEntry {
    pub id: u32,
    pub kind: FolderKind,
    pub size: u64,
    /// Modification time, ms since the Unix epoch (0 = unknown).
    pub mtime_ms: i64,
    /// For showing only: the viewer never sends it back.
    pub name: String,
}

/// Messages for looking through the host's files (§15). `request` is the viewer's number for its question, which
/// the answers repeat.
#[derive(Clone, PartialEq, Eq)]
pub enum FolderMsg {
    /// 0xF0, C→H: what is in `folder` (`FOLDER_START`: the places to start from)?
    Open { request: u32, folder: u32, flags: u8 },
    /// 0xF1, H→C: a part of the answer. The last one has `more` false.
    Listing { request: u32, status: u8, detail: String, more: bool, entries: Vec<FolderEntry> },
    /// 0xF2, C→H: send these files and folders.
    Get { request: u32, ids: Vec<u32> },
    /// 0xF3, H→C: the answer to Get (`id`: the transfer that follows), Put and New (`id`: the new folder).
    Result { request: u32, status: u8, detail: String, id: u32 },
    /// 0xF4, C→H: the FileOffer with the id `transfer`, which follows, goes into `folder`.
    Put { request: u32, folder: u32, transfer: u32 },
    /// 0xF5, C→H: make a folder in `folder`.
    New { request: u32, folder: u32, name: String },
}

impl fmt::Debug for FolderMsg {
    /// What a log may hold (PRIVACY.md): no names, which a detail can have too.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FolderMsg::Open { request, folder, flags } => write!(f, "FolderOpen {{ request: {request}, folder: {folder}, flags: {flags:#x} }}"),
            FolderMsg::Listing { request, status, more, entries, .. } => {
                write!(f, "FolderListing {{ request: {request}, status: {status}, more: {more}, entries: {} }}", entries.len())
            }
            FolderMsg::Get { request, ids } => write!(f, "FilesGet {{ request: {request}, ids: {} }}", ids.len()),
            FolderMsg::Result { request, status, id, .. } => write!(f, "FilesResult {{ request: {request}, status: {status}, id: {id:#x} }}"),
            FolderMsg::Put { request, folder, transfer } => write!(f, "FilesPut {{ request: {request}, folder: {folder}, transfer: {transfer:#x} }}"),
            FolderMsg::New { request, folder, .. } => write!(f, "FolderNew {{ request: {request}, folder: {folder} }}"),
        }
    }
}

impl FolderMsg {
    pub fn is_folder_type(t: u8) -> bool {
        (MSG_FOLDER_OPEN..=MSG_FOLDER_NEW).contains(&t)
    }

    pub fn encode(&self) -> Vec<u8> {
        match self {
            FolderMsg::Open { request, folder, flags } => Writer::new(MSG_FOLDER_OPEN).u32(*request).u32(*folder).u8(*flags).finish(),
            FolderMsg::Listing { request, status, detail, more, entries } => {
                let n = entries.len().min(u16::MAX as usize);
                let mut w = Writer::new(MSG_FOLDER_LISTING);
                w.u32(*request).u8(*status).str(detail).u8((*more).into()).u16(n as u16);
                for e in &entries[..n] {
                    w.u32(e.id).u8(e.kind.code()).u64(e.size).u64(e.mtime_ms as u64).str(&e.name);
                }
                w.finish()
            }
            FolderMsg::Get { request, ids } => {
                let n = ids.len().min(u16::MAX as usize);
                let mut w = Writer::new(MSG_FILES_GET);
                w.u32(*request).u16(n as u16);
                for id in &ids[..n] {
                    w.u32(*id);
                }
                w.finish()
            }
            FolderMsg::Result { request, status, detail, id } => Writer::new(MSG_FILES_RESULT).u32(*request).u8(*status).str(detail).u32(*id).finish(),
            FolderMsg::Put { request, folder, transfer } => Writer::new(MSG_FILES_PUT).u32(*request).u32(*folder).u32(*transfer).finish(),
            FolderMsg::New { request, folder, name } => Writer::new(MSG_FOLDER_NEW).u32(*request).u32(*folder).str(name).finish(),
        }
    }

    /// The type byte `t` is already read.
    fn read(t: u8, r: &mut Reader) -> Result<FolderMsg, DecodeError> {
        Ok(match t {
            MSG_FOLDER_OPEN => FolderMsg::Open { request: r.u32()?, folder: r.u32()?, flags: r.u8()? },
            MSG_FOLDER_LISTING => {
                let (request, status, detail, more) = (r.u32()?, r.u8()?, r.str_lossy()?, r.u8()? != 0);
                let n = r.u16()? as usize;
                // Each entry is at least 23 bytes: don't trust `n` for the allocation.
                if n > r.remaining() / 23 {
                    return Err(DecodeError::BadLength(t));
                }
                let mut entries = Vec::with_capacity(n);
                for _ in 0..n {
                    let (id, kind, size, mtime_ms) = (r.u32()?, FolderKind::from_code(r.u8()?), r.u64()?, r.u64()? as i64);
                    entries.push(FolderEntry { id, kind, size, mtime_ms, name: r.str_lossy()? });
                }
                FolderMsg::Listing { request, status, detail, more, entries }
            }
            MSG_FILES_GET => {
                let request = r.u32()?;
                let n = r.u16()? as usize;
                if n > r.remaining() / 4 {
                    return Err(DecodeError::BadLength(t));
                }
                FolderMsg::Get { request, ids: (0..n).map(|_| r.u32()).collect::<Result<_, _>>()? }
            }
            MSG_FILES_RESULT => FolderMsg::Result { request: r.u32()?, status: r.u8()?, detail: r.str_lossy()?, id: r.u32()? },
            MSG_FILES_PUT => FolderMsg::Put { request: r.u32()?, folder: r.u32()?, transfer: r.u32()? },
            MSG_FOLDER_NEW => FolderMsg::New { request: r.u32()?, folder: r.u32()?, name: r.str_lossy()? },
            _ => return Err(DecodeError::BadLength(t)),
        })
    }
}

/// "Unknown" marker for `FrameTiming` / `LatencyReport` fields.
pub const TIMING_UNKNOWN: u32 = u32::MAX;

/// `FrameTiming` (0x81, §3.4): host-side timestamps of one `VideoFrame`, as µs offsets after
/// `capture_us` (host monotonic clock); `TIMING_UNKNOWN` = not measured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FrameTiming {
    pub frame_id: u32,
    /// Same as the frame's `capture_time_us` (ScreenCaptureKit PTS).
    pub capture_us: u64,
    /// The frame's `VideoFrame` flags.
    pub flags: u8,
    /// Capture callback ran on the host.
    pub callback: u32,
    /// Handed to the encoder.
    pub submit: u32,
    /// Encoder output callback.
    pub encoded: u32,
    /// Queued on TCP (record sealed, `send` called) or entered the UDP pacer.
    pub enqueued: u32,
    /// TCP send completion or the first send of the last UDP fragment.
    pub sent: u32,
}

impl FrameTiming {
    /// Absolute host time of a stage offset, if known.
    pub fn at(&self, d: u32) -> Option<u64> {
        // Host-supplied: an absurd capture time is "unknown", not an overflow.
        (d != TIMING_UNKNOWN).then(|| self.capture_us.checked_add(d as u64)).flatten()
    }
}

/// `LatencyReport` (0x82, §3.4): the viewer's p50 breakdown over its last window, in µs
/// (`TIMING_UNKNOWN` = not measured). Informational: the host logs it and shows the total.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LatencyReport {
    pub samples: u16,
    /// bit0: `total_us` ends at scan-out (else at the Present call); bit1: ground truth valid.
    pub flags: u8,
    pub host_us: u32,
    pub network_us: u32,
    pub queue_us: u32,
    pub decode_us: u32,
    pub render_us: u32,
    pub scanout_us: u32,
    pub total_us: u32,
    /// Glass-to-glass ground truth from the test pattern (latency test mode).
    pub ground_truth_us: u32,
}

/// The screen the viewer's window is on, in physical pixels, and its scale in percent (§3.3).
/// 0 = unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ViewerScreen {
    pub w: u16,
    pub h: u16,
    pub scale: u16,
}

impl ViewerScreen {
    /// What is out of its limits counts as unknown.
    pub fn known(w: u16, h: u16, scale: u16) -> ViewerScreen {
        let (w, h) = if (320..=16384).contains(&w) && (200..=16384).contains(&h) { (w, h) } else { (0, 0) };
        ViewerScreen { w, h, scale: if (50..=500).contains(&scale) { scale } else { 0 } }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ClientMsg {
    ClientHello {
        version: u16,
        codec_caps: u32,
        view_w: u16,
        view_h: u16,
        mode: u8,
        max_fps: u8,
        client_name: String,
    },
    MouseMove { x: f32, y: f32 },
    MouseButton { button: u8, down: bool },
    MouseWheel { dx: f32, dy: f32 },
    Key { hid_usage: u16, down: bool },
    ReleaseAll,
    /// Physical pixel size of the monitor the viewer presents on (sent when it changes).
    ViewSize { view_w: u16, view_h: u16 },
    /// The same with the screen the viewer's window is on (§3.3).
    ViewSizeOnScreen { view_w: u16, view_h: u16, screen: ViewerScreen },
    RequestKeyframe,
    SetMode { mode: u8, bitrate_kbps: u32, max_fps: u8 },
    Ping { client_time_us: u64 },
    Clipboard(ClipboardData),
    ClipboardWithPrivacy(ClipboardData, ClipboardPrivacy),
    /// Start (true) / stop (false, muted) audio.
    AudioEnable { enabled: bool },
    /// Clipboard sync on (1) or off (0) for this session (§5); other values mean nothing.
    ClipboardSwitch { on: u8 },
    /// What this viewer takes, as CLIP_CAPS_* (§5.1).
    ClipboardTakes { formats: u32 },
    /// Pairing: the user compared the codes (§2.4).
    PairConfirm { matched: bool },
    /// File transfer (§6).
    File(FileMsg),
    /// Looking through the host's files (§15).
    Folder(FolderMsg),
    /// In the place of `ClientHello`: only the host's files, without the screen (§15).
    FilesHello { version: u16, flags: u32, client_name: String },
    /// Ask the host for `FrameTiming` messages (§3.4). `flags` bit0 = enabled.
    LatencyEnable { flags: u8 },
    LatencyReport(LatencyReport),
    /// Mac display-mode preference for this session (`DISPLAY_PREF_*`).
    SetDisplayPreference { mode: u8 },
    /// Stream Mac display `display_id` (0 = the host's default), §3.5.
    SelectDisplay { display_id: u32 },
    UpdateHost,
    /// §3.6: scroll in notches (like MouseWheel) with its source (`SCROLL_PRECISE`).
    Scroll { flags: u8, dx: f32, dy: f32 },
    /// Security keys (§7): `SkEnable`, `SkData`, `SkAck`, `SkClose`.
    Sk(crate::seckey::SkMsg),
    /// USB redirection (§8): `UsbAttach`, `UsbData`, `UsbAck`, `UsbDetach`.
    Usb(crate::usb::UsbMsg),
    /// Choice of codec (§3.2) and microphone (§14).
    Sound(crate::audio::wire::SoundMsg),
    /// §3.6: relative motion in device counts (pointer-lock mode).
    MouseDelta { dx: i16, dy: i16 },
    /// §3.6 KeyExtra kind 0: lock-key state (`LOCK_*` bits).
    LockState { locks: u8 },
    /// §3.6 KeyExtra kind 1: HID Consumer page usage (media keys).
    ConsumerKey { usage: u16, down: bool },
    /// §12.2: `power::Action` as a number.
    PowerCommand { action: u8 },
    /// §12.4: the privacy screen on (1) or off (0); other values mean nothing.
    PrivacySwitch { on: u8 },
    /// §3.9: the viewer's meeting point, for a host that said it has none.
    AwayServer(AwayServer),
    /// §3.6 KeyExtra kind 2: typed text.
    Text(InputText),
    /// §3.10: the fingers that changed.
    Touch(Vec<Contact>),
    /// §3.10: the pen's whole state.
    Pen(PenState),
    /// Game controllers (§11): `PadAttach`, `PadState`, `PadDetach`.
    Pad(PadMsg),
    /// Every display at once (§13): opens or closes a stream, or says which one is in use.
    Stream(crate::streams::Msg<'static>),
    /// §13: a message about an extra stream.
    OnStream(u8, Box<ClientMsg>),
}

/// The text of a `KeyExtra` Text (§3.6): 1 to 256 bytes that may be typed on a host. Like keys, it is never
/// logged: `Debug` doesn't show it.
#[derive(Clone, PartialEq, Eq)]
pub struct InputText(String);

impl InputText {
    pub const MAX_BYTES: usize = 256;

    /// None: empty, too long, or it holds a character that isn't text.
    pub fn new(s: String) -> Option<InputText> {
        (!s.is_empty() && s.len() <= Self::MAX_BYTES && s.chars().all(Self::allows)).then_some(InputText(s))
    }

    /// Not text: control characters (Enter, Tab, Backspace and Esc are keys), line and paragraph separators, and
    /// the private characters from U+F700, which macOS uses for arrow and function keys.
    pub fn allows(c: char) -> bool {
        !c.is_control() && !matches!(c, '\u{2028}' | '\u{2029}' | '\u{F700}'..='\u{F8FF}')
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for InputText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("text")
    }
}

/// One Mac display from DisplayList (§3.5). `id` is volatile (this connection only).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MacDisplay {
    pub id: u32,
    pub flags: u8,
    /// Top-left in global points (main display at 0,0; y grows downwards).
    pub x: i32,
    pub y: i32,
    /// Current mode in points and backing pixels.
    pub width: u16,
    pub height: u16,
    pub pixel_width: u16,
    pub pixel_height: u16,
    /// 1/100 Hz, 0 = unknown.
    pub refresh: u16,
    pub vendor: u32,
    pub model: u32,
    pub serial: u32,
    pub name: String,
}

impl MacDisplay {
    fn write(&self, w: &mut Writer) {
        w.u32(self.id).u8(self.flags).u32(self.x as u32).u32(self.y as u32);
        w.u16(self.width).u16(self.height).u16(self.pixel_width).u16(self.pixel_height).u16(self.refresh);
        w.u32(self.vendor).u32(self.model).u32(self.serial).str(&self.name);
    }
    fn read(r: &mut Reader) -> Result<MacDisplay, DecodeError> {
        Ok(MacDisplay {
            id: r.u32()?,
            flags: r.u8()?,
            x: r.u32()? as i32,
            y: r.u32()? as i32,
            width: r.u16()?,
            height: r.u16()?,
            pixel_width: r.u16()?,
            pixel_height: r.u16()?,
            refresh: r.u16()?,
            vendor: r.u32()?,
            model: r.u32()?,
            serial: r.u32()?,
            name: r.str_lossy()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum HostMsg {
    /// Auth phase result (§2.4); nonzero = rejected, the host closes the connection.
    AuthResult { code: u8 },
    /// Pairing: the host's nonce n_h (§2.4).
    PairReveal { nonce: [u8; 32] },
    ServerHello { version: u16, host_name: String, config: VideoConfig },
    VideoConfig(VideoConfig),
    Pong { client_time_us: u64, host_time_us: u64 },
    /// Refinement-layer configuration (hybrid mode).
    SharpLayerConfig(VideoConfig),
    /// `rects` is `Some` iff flags bit3 is set; `data` is the Annex-B payload only.
    VideoFrame { frame_id: u32, capture_time_us: u64, flags: u8, rects: Option<Vec<Rect>>, data: Vec<u8> },
    CursorPos { x: f32, y: f32, visible: bool },
    CursorShape { shape_id: u32, w: u16, h: u16, hot_x: u16, hot_y: u16, bgra: Vec<u8> },
    CursorShapeRef { shape_id: u32 },
    Clipboard(ClipboardData),
    ClipboardWithPrivacy(ClipboardData, ClipboardPrivacy),
    /// Host accepts clipboard sync (§5): `formats` = CLIP_CAPS_* bits, `max_bytes` payload limit.
    ClipboardCaps { formats: u32, max_bytes: u32 },
    AudioConfig(AudioConfig),
    /// `data`: interleaved s16le PCM (codec 1) or an Opus packet (2); `capture_time_us` is the first sample's host time.
    AudioFrame { seq: u32, capture_time_us: u64, data: Vec<u8> },
    /// File transfer (§6).
    File(FileMsg),
    /// Looking through the host's files (§15).
    Folder(FolderMsg),
    FrameTiming(FrameTiming),
    /// Current Mac display preference (`DISPLAY_PREF_*`) and mode ("looks like" size in points,
    /// `hidpi` = Retina backing). Sent after ServerHello and whenever either changes.
    DisplayInfo { preference: u8, mode_w: u16, mode_h: u16, hidpi: bool },
    /// The Mac's displays in list order (§3.5); `selected` 0 = following the host's default.
    DisplayList { streamed: u32, selected: u32, displays: Vec<MacDisplay> },
    /// `reason` = `DISPLAY_REASON_*`.
    DisplayChanged { display_id: u32, reason: u8, requested: u32 },
    /// §3.6: the input-extension messages this host accepts (`INPUT_CAPS_*`).
    InputCaps { flags: u32 },
    /// §3.6: a character of the viewer's text wasn't seen in the field, or the rest of it wasn't typed.
    TextMissing,
    /// §3.7: what the host's screen shows (`HOST_SCREEN_*`) and what the viewer can do with it
    /// (`HOST_ACCESS_*`).
    HostState { screen: u8, access: u8 },
    /// §3.8: what kind of computer the host is. The first message after ServerHello, for every viewer.
    HostType(HostType),
    /// §3.9: where this host can be reached from anywhere.
    AwayServer(AwayServer),
    HostApp {
        updates: Updates,
        version: String,
    },
    UpdateState {
        step: UpdateStep,
        percent: u8,
        version: String,
    },
    /// Security keys (§7): `SkCaps`, `SkOpen`, `SkData`, `SkAck`, `SkClose`. A §7 message too
    /// short for its fields decodes as `Unknown` (dropped, the session stays up, §7.7).
    Sk(crate::seckey::SkMsg),
    /// USB redirection (§8): `UsbCaps`, `UsbData`, `UsbAck`, `UsbDetach`. A §8 message too short
    /// for its fields decodes as `Unknown` (dropped, the session stays up, §8.6).
    Usb(crate::usb::UsbMsg),
    /// §12.1: what the host offers.
    PowerCaps(crate::power::PowerCaps),
    /// §12.2: the answer to a PowerCommand.
    PowerResult { action: u8, status: u8 },
    /// §12.4.
    PrivacyState { on: bool, reason: u8 },
    /// Game controllers (§11): `PadCaps`, `PadRumble`, `PadResult`. A malformed one decodes as `Unknown`.
    Pad(PadMsg),
    /// Choice of codec (§3.2) and microphone (§14).
    Sound(crate::audio::wire::SoundMsg),
    /// Unknown message type: ignored for forward compatibility.
    Unknown { msg_type: u8 },
}

pub const FRAME_FLAG_KEYFRAME: u8 = 1;
/// Re-encode of unchanged content for quality; capture_time_us is the original capture.
pub const FRAME_FLAG_REFRESH: u8 = 2;
/// Sharp (refinement) layer: decode with the second decoder; standalone 4:4:4 IDR.
pub const FRAME_FLAG_SHARP: u8 = 4;
/// Payload starts with `u16 n` + n × (u16 x, y, w, h) update rectangles.
pub const FRAME_FLAG_RECTS: u8 = 8;

/// Update rectangle in encoded pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

impl Rect {
    /// Clamp to a `fw x fh` frame; None if empty afterwards.
    pub fn clamped(self, fw: u32, fh: u32) -> Option<(u32, u32, u32, u32)> {
        let x0 = (self.x as u32).min(fw);
        let y0 = (self.y as u32).min(fh);
        let x1 = (self.x as u32 + self.w as u32).min(fw);
        let y1 = (self.y as u32 + self.h as u32).min(fh);
        (x1 > x0 && y1 > y0).then_some((x0, y0, x1 - x0, y1 - y0))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    Empty,
    Truncated(u8),
    BadUtf8,
    BadLength(u8),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DecodeError::Empty => write!(f, "empty message"),
            DecodeError::Truncated(t) => write!(f, "truncated message type 0x{t:02x}"),
            DecodeError::BadUtf8 => write!(f, "invalid UTF-8 string"),
            DecodeError::BadLength(t) => write!(f, "bad length for message type 0x{t:02x}"),
        }
    }
}

impl std::error::Error for DecodeError {}

// ---------------------------------------------------------------- writer

#[derive(Default)]
pub struct Writer {
    pub buf: Vec<u8>,
}

impl Writer {
    pub fn new(msg_type: u8) -> Writer {
        Writer { buf: vec![msg_type] }
    }
    pub fn u8(&mut self, v: u8) -> &mut Self {
        self.buf.push(v);
        self
    }
    pub fn u16(&mut self, v: u16) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn u64(&mut self, v: u64) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn f32(&mut self, v: f32) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn str(&mut self, s: &str) -> &mut Self {
        let b = s.as_bytes();
        let n = b.len().min(u16::MAX as usize);
        self.u16(n as u16);
        self.buf.extend_from_slice(&b[..n]);
        self
    }
    pub fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.buf.extend_from_slice(b);
        self
    }
    pub fn finish(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.buf)
    }
}

// ---------------------------------------------------------------- reader

pub struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    t: u8,
}

impl<'a> Reader<'a> {
    pub fn new(t: u8, data: &'a [u8]) -> Self {
        Reader { data, pos: 0, t }
    }
    pub fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        if self.data.len() - self.pos < n {
            return Err(DecodeError::Truncated(self.t));
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
    pub fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }
    pub fn u16(&mut self) -> Result<u16, DecodeError> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    pub fn u32(&mut self) -> Result<u32, DecodeError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    pub fn u64(&mut self) -> Result<u64, DecodeError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    pub fn f32(&mut self) -> Result<f32, DecodeError> {
        Ok(f32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    pub fn str(&mut self) -> Result<String, DecodeError> {
        let n = self.u16()? as usize;
        let b = self.take(n)?;
        String::from_utf8(b.to_vec()).map_err(|_| DecodeError::BadUtf8)
    }
    /// `str` with invalid UTF-8 replaced (U+FFFD) instead of failing.
    pub fn str_lossy(&mut self) -> Result<String, DecodeError> {
        let n = self.u16()? as usize;
        Ok(String::from_utf8_lossy(self.take(n)?).into_owned())
    }
    pub fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }
    pub fn rest(&mut self) -> &'a [u8] {
        let s = &self.data[self.pos..];
        self.pos = self.data.len();
        s
    }
    pub fn pos(&self) -> usize {
        self.pos
    }
}

fn read_video_config(r: &mut Reader) -> Result<VideoConfig, DecodeError> {
    Ok(VideoConfig {
        width: r.u16()?,
        height: r.u16()?,
        codec: Codec::from_u8(r.u8()?),
        chroma: r.u8()?,
        color: r.u8()?,
        scale: r.f32()?,
    })
}

fn write_video_config(w: &mut Writer, c: &VideoConfig) {
    w.u16(c.width).u16(c.height).u8(c.codec.to_u8()).u8(c.chroma).u8(c.color).f32(c.scale);
}

impl ClientMsg {
    /// Itself on the main stream (0), else in that stream's envelope (§13).
    pub fn on(self, stream: u8) -> ClientMsg {
        if stream == 0 { self } else { ClientMsg::OnStream(stream, Box::new(self)) }
    }

    /// A pointer position, on whichever display.
    pub fn is_mouse_move(&self) -> bool {
        match self {
            ClientMsg::MouseMove { .. } => true,
            ClientMsg::OnStream(_, m) => m.is_mouse_move(),
            _ => false,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        match self {
            ClientMsg::ClientHello { version, codec_caps, view_w, view_h, mode, max_fps, client_name } => Writer::new(MSG_CLIENT_HELLO)
                .u16(*version)
                .u32(*codec_caps)
                .u16(*view_w)
                .u16(*view_h)
                .u8(*mode)
                .u8(*max_fps)
                .str(client_name)
                .finish(),
            ClientMsg::MouseMove { x, y } => Writer::new(MSG_MOUSE_MOVE).f32(*x).f32(*y).finish(),
            ClientMsg::MouseButton { button, down } => Writer::new(MSG_MOUSE_BUTTON).u8(*button).u8(*down as u8).finish(),
            ClientMsg::MouseWheel { dx, dy } => Writer::new(MSG_MOUSE_WHEEL).f32(*dx).f32(*dy).finish(),
            ClientMsg::Key { hid_usage, down } => Writer::new(MSG_KEY).u16(*hid_usage).u8(*down as u8).finish(),
            ClientMsg::ReleaseAll => vec![MSG_RELEASE_ALL],
            ClientMsg::ViewSize { view_w, view_h } => Writer::new(MSG_VIEW_SIZE).u16(*view_w).u16(*view_h).finish(),
            ClientMsg::ViewSizeOnScreen { view_w, view_h, screen: s } => Writer::new(MSG_VIEW_SIZE).u16(*view_w).u16(*view_h).u16(s.w).u16(s.h).u16(s.scale).finish(),
            ClientMsg::RequestKeyframe => vec![MSG_REQUEST_KEYFRAME],
            ClientMsg::SetMode { mode, bitrate_kbps, max_fps } => Writer::new(MSG_SET_MODE).u8(*mode).u32(*bitrate_kbps).u8(*max_fps).finish(),
            ClientMsg::Ping { client_time_us } => Writer::new(MSG_PING).u64(*client_time_us).finish(),
            ClientMsg::Clipboard(c) | ClientMsg::ClipboardWithPrivacy(c, _) => {
                let mut w = Writer::new(MSG_CLIPBOARD);
                w.buf.reserve(c.payload_len() + 16);
                let privacy = match self { ClientMsg::ClipboardWithPrivacy(_, p) => *p, _ => ClipboardPrivacy::Ordinary };
                c.write(&mut w, privacy);
                w.finish()
            }
            ClientMsg::AwayServer(a) => a.encode(),
            ClientMsg::ClipboardSwitch { on } => Writer::new(MSG_CLIPBOARD_SWITCH).u8(*on).finish(),
            ClientMsg::ClipboardTakes { formats } => Writer::new(MSG_CLIPBOARD_TAKES).u32(*formats).finish(),
            ClientMsg::PowerCommand { action } => vec![MSG_POWER_COMMAND, *action],
            ClientMsg::PrivacySwitch { on } => vec![MSG_PRIVACY_SWITCH, *on],
            ClientMsg::AudioEnable { enabled } => Writer::new(MSG_AUDIO_ENABLE).u8(*enabled as u8).finish(),
            ClientMsg::PairConfirm { matched } => Writer::new(MSG_PAIR_CONFIRM).u8(*matched as u8).finish(),
            ClientMsg::File(m) => m.encode(),
            ClientMsg::Folder(m) => m.encode(),
            ClientMsg::FilesHello { version, flags, client_name } => Writer::new(MSG_FILES_HELLO).u16(*version).u32(*flags).str(client_name).finish(),
            ClientMsg::LatencyEnable { flags } => Writer::new(MSG_LATENCY_ENABLE).u8(*flags).finish(),
            ClientMsg::LatencyReport(r) => Writer::new(MSG_LATENCY_REPORT)
                .u16(r.samples)
                .u8(r.flags)
                .u32(r.host_us)
                .u32(r.network_us)
                .u32(r.queue_us)
                .u32(r.decode_us)
                .u32(r.render_us)
                .u32(r.scanout_us)
                .u32(r.total_us)
                .u32(r.ground_truth_us)
                .finish(),
            ClientMsg::SetDisplayPreference { mode } => Writer::new(MSG_SET_DISPLAY_PREFERENCE).u8(*mode).finish(),
            ClientMsg::SelectDisplay { display_id } => Writer::new(MSG_SELECT_DISPLAY).u32(*display_id).finish(),
            ClientMsg::UpdateHost => vec![MSG_UPDATE_HOST],
            ClientMsg::Sk(m) => m.encode(),
            ClientMsg::Usb(m) => m.encode(),
            ClientMsg::Sound(m) => m.encode(),
            ClientMsg::Scroll { flags, dx, dy } => Writer::new(MSG_SCROLL).u8(*flags).f32(*dx).f32(*dy).finish(),
            ClientMsg::MouseDelta { dx, dy } => Writer::new(MSG_MOUSE_DELTA).u16(*dx as u16).u16(*dy as u16).finish(),
            ClientMsg::LockState { locks } => Writer::new(MSG_KEY_EXTRA).u8(KEY_EXTRA_LOCKS).u8(*locks).finish(),
            ClientMsg::ConsumerKey { usage, down } => Writer::new(MSG_KEY_EXTRA).u8(KEY_EXTRA_CONSUMER).u16(*usage).u8(*down as u8).finish(),
            ClientMsg::Text(t) => Writer::new(MSG_KEY_EXTRA).u8(KEY_EXTRA_TEXT).str(t.as_str()).finish(),
            ClientMsg::Touch(contacts) => pointer::encode_touch(contacts),
            ClientMsg::Pen(p) => pointer::encode_pen(p),
            ClientMsg::Pad(m) => m.encode(),
            ClientMsg::Stream(m) => m.encode(),
            ClientMsg::OnStream(stream, m) => crate::streams::wrap(*stream, &m.encode()),
        }
    }

    /// Decode (used by tests / tooling; the host is the real consumer).
    pub fn decode(buf: &[u8]) -> Result<ClientMsg, DecodeError> {
        let (&t, body) = buf.split_first().ok_or(DecodeError::Empty)?;
        let mut r = Reader::new(t, body);
        Ok(match t {
            MSG_CLIENT_HELLO => ClientMsg::ClientHello {
                version: r.u16()?,
                codec_caps: r.u32()?,
                view_w: r.u16()?,
                view_h: r.u16()?,
                mode: r.u8()?,
                max_fps: r.u8()?,
                client_name: r.str()?,
            },
            MSG_MOUSE_MOVE => ClientMsg::MouseMove { x: r.f32()?, y: r.f32()? },
            MSG_MOUSE_BUTTON => ClientMsg::MouseButton { button: r.u8()?, down: r.u8()? != 0 },
            MSG_MOUSE_WHEEL => ClientMsg::MouseWheel { dx: r.f32()?, dy: r.f32()? },
            MSG_KEY => ClientMsg::Key { hid_usage: r.u16()?, down: r.u8()? != 0 },
            MSG_RELEASE_ALL => ClientMsg::ReleaseAll,
            MSG_VIEW_SIZE => {
                let (view_w, view_h) = (r.u16()?, r.u16()?);
                if r.remaining() == 0 {
                    ClientMsg::ViewSize { view_w, view_h }
                } else {
                    ClientMsg::ViewSizeOnScreen { view_w, view_h, screen: ViewerScreen::known(r.u16()?, r.u16()?, r.u16()?) }
                }
            }
            MSG_REQUEST_KEYFRAME => ClientMsg::RequestKeyframe,
            MSG_SET_MODE => ClientMsg::SetMode { mode: r.u8()?, bitrate_kbps: r.u32()?, max_fps: r.u8()? },
            MSG_PING => ClientMsg::Ping { client_time_us: r.u64()? },
            MSG_CLIPBOARD => match ClipboardData::read(&mut r)? {
                (c, ClipboardPrivacy::Ordinary) => ClientMsg::Clipboard(c),
                (c, p) => ClientMsg::ClipboardWithPrivacy(c, p),
            },
            MSG_CLIPBOARD_SWITCH => ClientMsg::ClipboardSwitch { on: r.u8()? },
            MSG_CLIPBOARD_TAKES => ClientMsg::ClipboardTakes { formats: r.u32()? },
            MSG_POWER_COMMAND => ClientMsg::PowerCommand { action: r.u8()? },
            MSG_PRIVACY_SWITCH => ClientMsg::PrivacySwitch { on: r.u8()? },
            t @ MSG_AWAY_SERVER => AwayServer::read(&mut r).map(ClientMsg::AwayServer).ok_or(DecodeError::BadLength(t))?, // unknown state: a host ignores it
            MSG_AUDIO_ENABLE => ClientMsg::AudioEnable { enabled: r.u8()? != 0 },
            MSG_PAIR_CONFIRM => match body {
                [0] => ClientMsg::PairConfirm { matched: false },
                [1] => ClientMsg::PairConfirm { matched: true },
                _ => return Err(DecodeError::BadLength(t)),
            },
            t if FileMsg::is_file_type(t) => ClientMsg::File(FileMsg::read(t, &mut r)?),
            t if FolderMsg::is_folder_type(t) => ClientMsg::Folder(FolderMsg::read(t, &mut r)?),
            MSG_FILES_HELLO => ClientMsg::FilesHello { version: r.u16()?, flags: r.u32()?, client_name: r.str()? },
            MSG_LATENCY_ENABLE => ClientMsg::LatencyEnable { flags: r.u8()? },
            MSG_LATENCY_REPORT => ClientMsg::LatencyReport(LatencyReport {
                samples: r.u16()?,
                flags: r.u8()?,
                host_us: r.u32()?,
                network_us: r.u32()?,
                queue_us: r.u32()?,
                decode_us: r.u32()?,
                render_us: r.u32()?,
                scanout_us: r.u32()?,
                total_us: r.u32()?,
                ground_truth_us: r.u32()?,
            }),
            MSG_SET_DISPLAY_PREFERENCE => ClientMsg::SetDisplayPreference { mode: r.u8()? },
            MSG_SELECT_DISPLAY => ClientMsg::SelectDisplay { display_id: r.u32()? },
            MSG_UPDATE_HOST => ClientMsg::UpdateHost,
            MSG_SCROLL => ClientMsg::Scroll { flags: r.u8()?, dx: r.f32()?, dy: r.f32()? },
            MSG_MOUSE_DELTA => ClientMsg::MouseDelta { dx: r.u16()? as i16, dy: r.u16()? as i16 },
            MSG_KEY_EXTRA => match r.u8()? {
                KEY_EXTRA_LOCKS => ClientMsg::LockState { locks: r.u8()? },
                KEY_EXTRA_CONSUMER => ClientMsg::ConsumerKey { usage: r.u16()?, down: r.u8()? != 0 },
                KEY_EXTRA_TEXT => ClientMsg::Text(InputText::new(r.str()?).ok_or(DecodeError::BadLength(t))?),
                _ => return Err(DecodeError::BadLength(t)), // unknown kind: a host ignores it
            },
            t if crate::seckey::SkMsg::is_sk_type(t) => ClientMsg::Sk(crate::seckey::SkMsg::decode(buf)?),
            t if crate::usb::UsbMsg::is_usb_type(t) => ClientMsg::Usb(crate::usb::UsbMsg::decode(buf)?),
            MSG_TOUCH => ClientMsg::Touch(pointer::decode_touch(body)?),
            MSG_PEN => ClientMsg::Pen(pointer::decode_pen(body)?),
            t if PadMsg::is_pad_type(t) => ClientMsg::Pad(PadMsg::decode(buf)?),
            t if crate::audio::wire::SoundMsg::from_viewer(t) => ClientMsg::Sound(crate::audio::wire::SoundMsg::read(t, &mut r)?),
            _ => return Err(DecodeError::BadLength(t)),
        })
    }
}

impl HostMsg {
    /// Decode a host->client plaintext (type byte + payload) from a borrowed slice: the receive
    /// thread decrypts in place into one reused buffer, so only payload-carrying messages
    /// (video, audio, file data) copy their payload out, once.
    pub fn decode_slice(buf: &[u8]) -> Result<HostMsg, DecodeError> {
        let (&t, body) = buf.split_first().ok_or(DecodeError::Empty)?;
        let mut r = Reader::new(t, body);
        let msg = match t {
            crate::identity_proof::PROOF if crate::identity_proof::ENABLED => return Err(DecodeError::BadLength(t)),
            MSG_AUTH_RESULT => match body {
                [code @ AUTH_OK..=AUTH_BUSY] => HostMsg::AuthResult { code: *code },
                _ => return Err(DecodeError::BadLength(t)),
            },
            MSG_PAIR_REVEAL => HostMsg::PairReveal { nonce: body.try_into().map_err(|_| DecodeError::BadLength(t))? },
            MSG_SERVER_HELLO => {
                let version = r.u16()?;
                let host_name = r.str()?;
                let config = read_video_config(&mut r)?;
                HostMsg::ServerHello { version, host_name, config }
            }
            MSG_VIDEO_CONFIG => HostMsg::VideoConfig(read_video_config(&mut r)?),
            MSG_SHARP_LAYER_CONFIG => HostMsg::SharpLayerConfig(read_video_config(&mut r)?),
            MSG_PONG => HostMsg::Pong { client_time_us: r.u64()?, host_time_us: r.u64()? },
            MSG_VIDEO_FRAME => {
                let frame_id = r.u32()?;
                let capture_time_us = r.u64()?;
                let flags = r.u8()?;
                let rects = if flags & FRAME_FLAG_RECTS != 0 {
                    let n = r.u16()? as usize;
                    let mut v = Vec::with_capacity(n.min(r.remaining() / 8)); // don't trust n for the allocation
                    for _ in 0..n {
                        v.push(Rect { x: r.u16()?, y: r.u16()?, w: r.u16()?, h: r.u16()? });
                    }
                    Some(v)
                } else {
                    None
                };
                HostMsg::VideoFrame { frame_id, capture_time_us, flags, rects, data: r.rest().to_vec() }
            }
            MSG_CURSOR_POS => HostMsg::CursorPos { x: r.f32()?, y: r.f32()?, visible: r.u8()? != 0 },
            MSG_CURSOR_SHAPE => {
                let shape_id = r.u32()?;
                let w = r.u16()?;
                let h = r.u16()?;
                let hot_x = r.u16()?;
                let hot_y = r.u16()?;
                // checked: `usize` is 32 bits on 32-bit targets (65535² × 4 overflows it).
                let n = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4)).ok_or(DecodeError::BadLength(t))?;
                let rest = r.rest();
                if rest.len() < n {
                    return Err(DecodeError::BadLength(t));
                }
                HostMsg::CursorShape { shape_id, w, h, hot_x, hot_y, bgra: rest[..n].to_vec() }
            }
            MSG_CURSOR_SHAPE_REF => HostMsg::CursorShapeRef { shape_id: r.u32()? },
            MSG_CLIPBOARD => match ClipboardData::read(&mut r)? {
                (c, ClipboardPrivacy::Ordinary) => HostMsg::Clipboard(c),
                (c, p) => HostMsg::ClipboardWithPrivacy(c, p),
            },
            MSG_CLIPBOARD_CAPS => HostMsg::ClipboardCaps { formats: r.u32()?, max_bytes: r.u32()? },
            MSG_AUDIO_CONFIG => HostMsg::AudioConfig(AudioConfig {
                codec: r.u8()?,
                sample_rate: r.u32()?,
                channels: r.u8()?,
                frame_samples: r.u16()?,
            }),
            MSG_AUDIO_FRAME => HostMsg::AudioFrame { seq: r.u32()?, capture_time_us: r.u64()?, data: r.rest().to_vec() },
            t if FileMsg::is_file_type(t) => HostMsg::File(FileMsg::read(t, &mut r)?),
            t if FolderMsg::is_folder_type(t) => HostMsg::Folder(FolderMsg::read(t, &mut r)?),
            MSG_FRAME_TIMING => HostMsg::FrameTiming(FrameTiming {
                frame_id: r.u32()?,
                capture_us: r.u64()?,
                flags: r.u8()?,
                callback: r.u32()?,
                submit: r.u32()?,
                encoded: r.u32()?,
                enqueued: r.u32()?,
                sent: r.u32()?,
            }),
            MSG_DISPLAY_INFO => {
                HostMsg::DisplayInfo { preference: r.u8()?, mode_w: r.u16()?, mode_h: r.u16()?, hidpi: r.u8()? != 0 }
            }
            MSG_DISPLAY_LIST => {
                let (streamed, selected, n) = (r.u32()?, r.u32()?, r.u8()?);
                let displays = (0..n).map(|_| MacDisplay::read(&mut r)).collect::<Result<Vec<_>, _>>()?;
                HostMsg::DisplayList { streamed, selected, displays }
            }
            MSG_DISPLAY_CHANGED => HostMsg::DisplayChanged { display_id: r.u32()?, reason: r.u8()?, requested: r.u32()? },
            MSG_INPUT_CAPS => HostMsg::InputCaps { flags: r.u32()? },
            MSG_TEXT_MISSING => HostMsg::TextMissing,
            MSG_HOST_STATE => HostMsg::HostState { screen: r.u8()?, access: r.u8()? },
            MSG_HOST_TYPE => HostMsg::HostType(HostType::from_wire(r.u8()?)),
            MSG_POWER_CAPS => HostMsg::PowerCaps(crate::power::PowerCaps::read(&mut r)?),
            MSG_POWER_RESULT => HostMsg::PowerResult { action: r.u8()?, status: r.u8()? },
            MSG_PRIVACY_STATE => HostMsg::PrivacyState { on: r.u8()? != 0, reason: r.u8()? },
            t @ MSG_AWAY_SERVER => AwayServer::read(&mut r).map_or(HostMsg::Unknown { msg_type: t }, HostMsg::AwayServer),
            MSG_HOST_APP => HostMsg::HostApp { updates: Updates::from_wire(r.u8()?), version: r.str()? },
            MSG_UPDATE_STATE => HostMsg::UpdateState { step: UpdateStep::from_wire(r.u8()?), percent: r.u8()?.min(100), version: r.str()? },
            t if crate::seckey::SkMsg::is_sk_type(t) => match crate::seckey::SkMsg::decode(buf) {
                Ok(m) => HostMsg::Sk(m),
                Err(_) => HostMsg::Unknown { msg_type: t }, // malformed: dropped (§7.7)
            },
            t if crate::audio::wire::SoundMsg::from_host(t) => HostMsg::Sound(crate::audio::wire::SoundMsg::read(t, &mut r)?),
            t if crate::usb::UsbMsg::is_usb_type(t) => match crate::usb::UsbMsg::decode(buf) {
                Ok(m) => HostMsg::Usb(m),
                Err(_) => HostMsg::Unknown { msg_type: t }, // malformed: dropped (§8.6)
            },
            t if PadMsg::is_pad_type(t) => PadMsg::decode(buf).map_or(HostMsg::Unknown { msg_type: t }, HostMsg::Pad),
            other => HostMsg::Unknown { msg_type: other },
        };
        Ok(msg)
    }

    /// `decode_slice` for an owned plaintext (tests and tooling).
    pub fn decode(buf: Vec<u8>) -> Result<HostMsg, DecodeError> {
        Self::decode_slice(&buf)
    }

    /// Encode (the Windows host, tests and loopback tooling).
    pub fn encode(&self) -> Vec<u8> {
        match self {
            HostMsg::AuthResult { code } => vec![MSG_AUTH_RESULT, *code],
            HostMsg::PairReveal { nonce } => {
                let mut v = vec![MSG_PAIR_REVEAL];
                v.extend_from_slice(nonce);
                v
            }
            HostMsg::ServerHello { version, host_name, config } => {
                let mut w = Writer::new(MSG_SERVER_HELLO);
                w.u16(*version).str(host_name);
                write_video_config(&mut w, config);
                w.finish()
            }
            HostMsg::VideoConfig(c) => {
                let mut w = Writer::new(MSG_VIDEO_CONFIG);
                write_video_config(&mut w, c);
                w.finish()
            }
            HostMsg::Pong { client_time_us, host_time_us } => Writer::new(MSG_PONG).u64(*client_time_us).u64(*host_time_us).finish(),
            HostMsg::SharpLayerConfig(c) => {
                let mut w = Writer::new(MSG_SHARP_LAYER_CONFIG);
                write_video_config(&mut w, c);
                w.finish()
            }
            HostMsg::VideoFrame { frame_id, capture_time_us, flags, rects, data } => {
                let mut w = Writer::new(MSG_VIDEO_FRAME);
                // Sized up front: the frame is copied once, with no growth reallocations.
                w.buf.reserve(13 + rects.as_ref().map_or(0, |rs| 2 + 8 * rs.len()) + data.len());
                w.u32(*frame_id).u64(*capture_time_us);
                match rects {
                    Some(rs) => {
                        w.u8(*flags | FRAME_FLAG_RECTS).u16(rs.len() as u16);
                        for r in rs {
                            w.u16(r.x).u16(r.y).u16(r.w).u16(r.h);
                        }
                    }
                    None => {
                        w.u8(*flags & !FRAME_FLAG_RECTS);
                    }
                }
                w.bytes(data).finish()
            }
            HostMsg::CursorPos { x, y, visible } => Writer::new(MSG_CURSOR_POS).f32(*x).f32(*y).u8(*visible as u8).finish(),
            HostMsg::CursorShape { shape_id, w, h, hot_x, hot_y, bgra } => {
                let mut wr = Writer::new(MSG_CURSOR_SHAPE);
                wr.buf.reserve(12 + bgra.len());
                wr.u32(*shape_id).u16(*w).u16(*h).u16(*hot_x).u16(*hot_y).bytes(bgra).finish()
            }
            HostMsg::CursorShapeRef { shape_id } => Writer::new(MSG_CURSOR_SHAPE_REF).u32(*shape_id).finish(),
            HostMsg::Clipboard(c) | HostMsg::ClipboardWithPrivacy(c, _) => {
                let mut w = Writer::new(MSG_CLIPBOARD);
                w.buf.reserve(c.payload_len() + 16);
                let privacy = match self { HostMsg::ClipboardWithPrivacy(_, p) => *p, _ => ClipboardPrivacy::Ordinary };
                c.write(&mut w, privacy);
                w.finish()
            }
            HostMsg::ClipboardCaps { formats, max_bytes } => Writer::new(MSG_CLIPBOARD_CAPS).u32(*formats).u32(*max_bytes).finish(),
            HostMsg::AudioConfig(c) => {
                Writer::new(MSG_AUDIO_CONFIG).u8(c.codec).u32(c.sample_rate).u8(c.channels).u16(c.frame_samples).finish()
            }
            HostMsg::AudioFrame { seq, capture_time_us, data } => {
                let mut w = Writer::new(MSG_AUDIO_FRAME);
                w.buf.reserve(12 + data.len());
                w.u32(*seq).u64(*capture_time_us).bytes(data).finish()
            }
            HostMsg::File(m) => m.encode(),
            HostMsg::Folder(m) => m.encode(),
            HostMsg::FrameTiming(t) => Writer::new(MSG_FRAME_TIMING)
                .u32(t.frame_id)
                .u64(t.capture_us)
                .u8(t.flags)
                .u32(t.callback)
                .u32(t.submit)
                .u32(t.encoded)
                .u32(t.enqueued)
                .u32(t.sent)
                .finish(),
            HostMsg::DisplayInfo { preference, mode_w, mode_h, hidpi } => {
                Writer::new(MSG_DISPLAY_INFO).u8(*preference).u16(*mode_w).u16(*mode_h).u8(*hidpi as u8).finish()
            }
            HostMsg::DisplayList { streamed, selected, displays } => {
                let mut w = Writer::new(MSG_DISPLAY_LIST);
                let list = &displays[..displays.len().min(255)];
                w.u32(*streamed).u32(*selected).u8(list.len() as u8);
                for d in list {
                    d.write(&mut w);
                }
                w.finish()
            }
            HostMsg::DisplayChanged { display_id, reason, requested } => {
                Writer::new(MSG_DISPLAY_CHANGED).u32(*display_id).u8(*reason).u32(*requested).finish()
            }
            HostMsg::InputCaps { flags } => Writer::new(MSG_INPUT_CAPS).u32(*flags).finish(),
            HostMsg::TextMissing => vec![MSG_TEXT_MISSING],
            HostMsg::HostState { screen, access } => vec![MSG_HOST_STATE, *screen, *access],
            HostMsg::HostType(t) => vec![MSG_HOST_TYPE, t.wire()],
            HostMsg::AwayServer(a) => a.encode(),
            HostMsg::HostApp { updates, version } => Writer::new(MSG_HOST_APP).u8(*updates as u8).str(version).finish(),
            HostMsg::UpdateState { step, percent, version } => Writer::new(MSG_UPDATE_STATE).u8(step.wire()).u8(*percent).str(version).finish(),
            HostMsg::Sk(m) => m.encode(),
            HostMsg::Usb(m) => m.encode(),
            HostMsg::PowerCaps(c) => c.encode(),
            HostMsg::PowerResult { action, status } => vec![MSG_POWER_RESULT, *action, *status],
            HostMsg::PrivacyState { on, reason } => vec![MSG_PRIVACY_STATE, u8::from(*on), *reason],
            HostMsg::Pad(m) => m.encode(),
            HostMsg::Sound(m) => m.encode(),
            HostMsg::Unknown { msg_type } => vec![*msg_type],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_hello_matches_vector_plaintext() {
        // From docs/test-vectors.json records[0].plaintext
        let m = ClientMsg::ClientHello {
            version: 1,
            codec_caps: 0b111,
            view_w: 3840,
            view_h: 2160,
            mode: 0,
            max_fps: 60,
            client_name: "test-client".into(),
        };
        assert_eq!(crate::util::hex(&m.encode()), "01010007000000000f7008003c0b00746573742d636c69656e74");
        assert_eq!(ClientMsg::decode(&m.encode()).unwrap(), m);
    }

    #[test]
    fn mouse_move_matches_vector_plaintext() {
        let m = ClientMsg::MouseMove { x: 0.25, y: 0.75 };
        assert_eq!(crate::util::hex(&m.encode()), "100000803e0000403f");
    }

    #[test]
    fn server_hello_decodes_vector_plaintext() {
        let pt = crate::util::unhex("0201000900746573742d686f7374000aa00501000000000040");
        let m = HostMsg::decode(pt.clone()).unwrap();
        assert_eq!(
            m,
            HostMsg::ServerHello {
                version: 1,
                host_name: "test-host".into(),
                config: VideoConfig { width: 2560, height: 1440, codec: Codec::Hevc, chroma: 0, color: 0, scale: 2.0 }
            }
        );
        assert_eq!(m.encode(), pt);
    }

    #[test]
    fn auth_phase_messages() {
        assert_eq!(HostMsg::AuthResult { code: AUTH_UNKNOWN_VIEWER }.encode(), vec![0x08, 0x01]);
        assert_eq!(HostMsg::decode(vec![0x08, 0x03]).unwrap(), HostMsg::AuthResult { code: AUTH_DECLINED });
        let r = HostMsg::PairReveal { nonce: [9; 32] };
        assert_eq!(r.encode().len(), 33);
        assert_eq!(HostMsg::decode(r.encode()).unwrap(), r);
        assert!(HostMsg::decode(vec![0x09, 1, 2]).is_err());
        assert_eq!(ClientMsg::PairConfirm { matched: true }.encode(), vec![0x0A, 0x01]);
        assert_eq!(ClientMsg::decode(&[0x0A, 0x00]).unwrap(), ClientMsg::PairConfirm { matched: false });
    }

    #[test]
    fn auth_phase_requires_exact_payloads() {
        for flag in 0..=u8::MAX {
            let confirm = ClientMsg::decode(&[MSG_PAIR_CONFIRM, flag]);
            assert_eq!(confirm.ok(), (flag <= 1).then_some(ClientMsg::PairConfirm { matched: flag == 1 }));
            let result = HostMsg::decode_slice(&[MSG_AUTH_RESULT, flag]);
            assert_eq!(result.ok(), (flag <= AUTH_BUSY).then_some(HostMsg::AuthResult { code: flag }));
        }
        for bad in [&[MSG_PAIR_CONFIRM][..], &[MSG_PAIR_CONFIRM, 1, 0]] {
            assert!(ClientMsg::decode(bad).is_err());
        }
        for bad in [&[MSG_AUTH_RESULT][..], &[MSG_AUTH_RESULT, AUTH_OK, 0], &[MSG_PAIR_REVEAL; 32], &[MSG_PAIR_REVEAL; 34]] {
            assert!(HostMsg::decode_slice(bad).is_err());
        }
    }

    #[test]
    fn video_frame_roundtrip() {
        let m = HostMsg::VideoFrame { frame_id: 7, capture_time_us: 123456789, flags: 1, rects: None, data: vec![0, 0, 0, 1, 0x40, 1, 2, 3] };
        let enc = m.encode();
        assert_eq!(enc.len(), 1 + 4 + 8 + 1 + 8);
        assert_eq!(HostMsg::decode(enc).unwrap(), m);
    }

    #[test]
    fn all_client_msgs_roundtrip() {
        let msgs = vec![
            ClientMsg::MouseButton { button: MOUSE_FORWARD, down: true },
            ClientMsg::MouseWheel { dx: -0.5, dy: 1.0 },
            ClientMsg::Key { hid_usage: 0xE3, down: false },
            ClientMsg::ReleaseAll,
            ClientMsg::RequestKeyframe,
            ClientMsg::SetMode { mode: 1, bitrate_kbps: 50000, max_fps: 120 },
            ClientMsg::Ping { client_time_us: u64::MAX - 3 },
            ClientMsg::Clipboard(ClipboardData { seq: 3, text: Some("héllo\nwörld".into()), ..Default::default() }),
            ClientMsg::Clipboard(ClipboardData { seq: 4, text: None, png: Some(vec![0x89, b'P', b'N', b'G']), ..Default::default() }),
            ClientMsg::Clipboard(ClipboardData { seq: u32::MAX, text: Some(String::new()), png: Some(vec![1]), ..Default::default() }),
            ClientMsg::Clipboard(ClipboardData::default()),
        ];
        for m in msgs {
            assert_eq!(ClientMsg::decode(&m.encode()).unwrap(), m);
        }
        assert_eq!(ClientMsg::Key { hid_usage: 0x04, down: true }.encode(), vec![0x13, 0x04, 0x00, 0x01]);
    }

    #[test]
    fn host_msgs_roundtrip_and_truncation() {
        let msgs = vec![
            HostMsg::VideoConfig(VideoConfig { width: 1920, height: 1080, codec: Codec::H264, chroma: 0, color: 0, scale: 1.0 }),
            HostMsg::Pong { client_time_us: 1, host_time_us: 2 },
            HostMsg::CursorPos { x: 0.5, y: 0.1, visible: true },
            HostMsg::CursorShape { shape_id: 9, w: 2, h: 1, hot_x: 0, hot_y: 0, bgra: vec![1, 2, 3, 4, 5, 6, 7, 8] },
            HostMsg::CursorShapeRef { shape_id: 9 },
        ];
        for m in msgs {
            let enc = m.encode();
            assert_eq!(HostMsg::decode(enc.clone()).unwrap(), m);
            if enc.len() > 1 {
                assert!(HostMsg::decode(enc[..enc.len() - 1].to_vec()).is_err());
            }
        }
        assert_eq!(HostMsg::decode(vec![0x9E, 1, 2]).unwrap(), HostMsg::Unknown { msg_type: 0x9E });
        assert!(HostMsg::decode(vec![]).is_err());
    }

    /// §7 messages travel as `HostMsg::Sk` / `ClientMsg::Sk`; a truncated one from the host is
    /// dropped without ending the session (§7.7 "Malformed").
    #[test]
    fn security_key_messages() {
        use crate::seckey::SkMsg;
        let open = SkMsg::Open { channel: 1, kind: 1, label: "ssh".into() };
        assert_eq!(HostMsg::decode(open.encode()).unwrap(), HostMsg::Sk(open.clone()));
        assert_eq!(HostMsg::Sk(open.clone()).encode(), open.encode());
        assert_eq!(HostMsg::decode(vec![MSG_SK_OPEN, 1, 0]).unwrap(), HostMsg::Unknown { msg_type: MSG_SK_OPEN });
        assert_eq!(HostMsg::decode(vec![MSG_SK_CAPS]).unwrap(), HostMsg::Unknown { msg_type: MSG_SK_CAPS });
        let ack = SkMsg::Ack { channel: 2, bytes: 5 };
        assert_eq!(ClientMsg::decode(&ClientMsg::Sk(ack.clone()).encode()).unwrap(), ClientMsg::Sk(ack));
        assert!(ClientMsg::decode(&[MSG_SK_ENABLE, 2]).is_err());
    }

    /// §8 messages travel as `HostMsg::Usb` / `ClientMsg::Usb`; a truncated one from the host is
    /// dropped without ending the session (§8.6 "Malformed").
    #[test]
    fn usb_messages() {
        use crate::usb::UsbMsg;
        let caps = UsbMsg::Caps { speeds: 14, max_devices: 8, categories: 5 };
        assert_eq!(HostMsg::decode(caps.encode()).unwrap(), HostMsg::Usb(caps.clone()));
        assert_eq!(HostMsg::Usb(caps.clone()).encode(), caps.encode());
        assert_eq!(HostMsg::decode(vec![MSG_USB_CAPS, 14, 0]).unwrap(), HostMsg::Unknown { msg_type: MSG_USB_CAPS });
        assert_eq!(HostMsg::decode(vec![MSG_USB_DETACH, 1, 0, 0, 0]).unwrap(), HostMsg::Unknown { msg_type: MSG_USB_DETACH });
        assert_eq!(HostMsg::decode(vec![0xA5, 1]).unwrap(), HostMsg::Unknown { msg_type: 0xA5 });
        let ack = UsbMsg::Ack { device: 2, bytes: 5 };
        assert_eq!(ClientMsg::decode(&ClientMsg::Usb(ack.clone()).encode()).unwrap(), ClientMsg::Usb(ack));
        assert!(ClientMsg::decode(&[MSG_USB_ACK, 2]).is_err());
    }

    #[test]
    fn video_frame_with_rects() {
        // Hand-built wire bytes: flags = refresh|rects, 2 rects, then 4 bytes of Annex-B.
        let mut raw = vec![MSG_VIDEO_FRAME];
        raw.extend_from_slice(&5u32.to_le_bytes());
        raw.extend_from_slice(&99u64.to_le_bytes());
        raw.push(FRAME_FLAG_RECTS | FRAME_FLAG_REFRESH);
        raw.extend_from_slice(&2u16.to_le_bytes());
        for v in [16u16, 32, 64, 48, 3824, 2144, 32, 32] {
            raw.extend_from_slice(&v.to_le_bytes());
        }
        raw.extend_from_slice(&[0, 0, 0, 1]);
        let m = HostMsg::decode(raw.clone()).unwrap();
        let HostMsg::VideoFrame { frame_id, capture_time_us, flags, rects, data } = &m else { panic!() };
        assert_eq!((*frame_id, *capture_time_us, *flags), (5, 99, FRAME_FLAG_RECTS | FRAME_FLAG_REFRESH));
        let rs = rects.as_ref().unwrap();
        assert_eq!(rs, &vec![Rect { x: 16, y: 32, w: 64, h: 48 }, Rect { x: 3824, y: 2144, w: 32, h: 32 }]);
        assert_eq!(data, &vec![0, 0, 0, 1]);
        assert_eq!(m.encode(), raw);
        // clamping to a 3840x2160 frame
        assert_eq!(rs[1].clamped(3840, 2160), Some((3824, 2144, 16, 16)));
        assert_eq!(Rect { x: 4000, y: 0, w: 10, h: 10 }.clamped(3840, 2160), None);
        // zero rects is valid (empty update)
        let mut raw0 = raw[..14].to_vec();
        raw0.extend_from_slice(&0u16.to_le_bytes());
        raw0.extend_from_slice(&[9, 9]);
        let HostMsg::VideoFrame { rects, data, .. } = HostMsg::decode(raw0).unwrap() else { panic!() };
        assert_eq!((rects, data), (Some(vec![]), vec![9, 9]));
        // truncated rect table
        assert!(HostMsg::decode(raw[..14 + 2 + 6].to_vec()).is_err());
        // no rects flag: payload untouched
        let mut raw2 = raw[..13].to_vec();
        raw2.push(FRAME_FLAG_KEYFRAME | FRAME_FLAG_SHARP);
        raw2.extend_from_slice(&[0, 0, 0, 1, 0x40]);
        let HostMsg::VideoFrame { rects, data, flags, .. } = HostMsg::decode(raw2).unwrap() else { panic!() };
        assert_eq!((rects, data, flags), (None, vec![0, 0, 0, 1, 0x40], 5));
    }

    #[test]
    fn sharp_layer_config_roundtrip() {
        let c = VideoConfig { width: 3840, height: 2160, codec: Codec::Hevc, chroma: 1, color: 0, scale: 1.5 };
        let m = HostMsg::SharpLayerConfig(c);
        let enc = m.encode();
        assert_eq!(enc[0], 0x04);
        assert_eq!(HostMsg::decode(enc).unwrap(), m);
        assert_eq!(Mode::from_u8(2), Mode::Hybrid);
    }

    #[test]
    fn latency_messages_match_reference_bytes() {
        // docs/PROTOCOL.md §3.4 reference encodings (mac glide-selftest and mock_host check the same bytes).
        let ft_hex = "810700000040420f000000000001dc0500004006000048260000ac26000074270000";
        let ft = HostMsg::FrameTiming(FrameTiming {
            frame_id: 7,
            capture_us: 1_000_000,
            flags: 1,
            callback: 1500,
            submit: 1600,
            encoded: 9800,
            enqueued: 9900,
            sent: 10100,
        });
        assert_eq!(crate::util::hex(&ft.encode()), ft_hex);
        assert_eq!(HostMsg::decode(crate::util::unhex(ft_hex)).unwrap(), ft);
        assert!(HostMsg::decode(crate::util::unhex(&ft_hex[..ft_hex.len() - 2])).is_err());
        if let HostMsg::FrameTiming(t) = ft {
            assert_eq!(t.at(t.encoded), Some(1_009_800));
            assert_eq!(t.at(TIMING_UNKNOWN), None);
        }
        assert_eq!(ClientMsg::LatencyEnable { flags: 1 }.encode(), vec![0x80, 0x01]);
        let lr_hex = "82780001f82a0000b00400002c0100000807000090010000f41a000060540000ffffffff";
        let lr = ClientMsg::LatencyReport(LatencyReport {
            samples: 120,
            flags: 1,
            host_us: 11000,
            network_us: 1200,
            queue_us: 300,
            decode_us: 1800,
            render_us: 400,
            scanout_us: 6900,
            total_us: 21600,
            ground_truth_us: TIMING_UNKNOWN,
        });
        assert_eq!(crate::util::hex(&lr.encode()), lr_hex);
        assert_eq!(ClientMsg::decode(&crate::util::unhex(lr_hex)).unwrap(), lr);
        assert_eq!(ClientMsg::decode(&[0x80, 0x01]).unwrap(), ClientMsg::LatencyEnable { flags: 1 });
    }

    #[test]
    fn audio_messages_match_reference_bytes() {
        // docs/PROTOCOL.md §3.2 reference encodings (mac glide-selftest checks the same bytes).
        let cfg = HostMsg::AudioConfig(AudioConfig { codec: AUDIO_CODEC_PCM_S16, sample_rate: 48000, channels: 2, frame_samples: 480 });
        assert_eq!(crate::util::hex(&cfg.encode()), "600180bb000002e001");
        assert_eq!(HostMsg::decode(crate::util::unhex("600180bb000002e001")).unwrap(), cfg);
        let frame_hex = "610700000040420f00000000000100ffffff7f0080";
        let m = HostMsg::decode(crate::util::unhex(frame_hex)).unwrap();
        assert_eq!(m, HostMsg::AudioFrame { seq: 7, capture_time_us: 1_000_000, data: crate::util::unhex("0100ffffff7f0080") });
        assert_eq!(crate::util::hex(&m.encode()), frame_hex);
        assert_eq!(ClientMsg::AudioEnable { enabled: false }.encode(), vec![0x62, 0x00]);
        assert_eq!(ClientMsg::decode(&[0x62, 0x01]).unwrap(), ClientMsg::AudioEnable { enabled: true });
        assert!(ClientMsg::decode(&[0x62]).is_err());
        // truncated headers are errors; an empty payload is a valid (empty) frame
        assert!(HostMsg::decode(crate::util::unhex("600180bb000002e0")).is_err());
        assert!(HostMsg::decode(crate::util::unhex("610700000040420f000000")).is_err());
        assert_eq!(
            HostMsg::decode(crate::util::unhex("610700000040420f0000000000")).unwrap(),
            HostMsg::AudioFrame { seq: 7, capture_time_us: 1_000_000, data: vec![] }
        );
        assert_eq!(CAP_AUDIO_PCM, 0x200);
    }

    #[test]
    fn display_messages_match_reference_bytes() {
        // docs/PROTOCOL.md §3.3 reference encodings (mac glide-selftest checks the same bytes).
        let set = ClientMsg::SetDisplayPreference { mode: DISPLAY_PREF_RETINA };
        assert_eq!(crate::util::hex(&set.encode()), "1603");
        assert_eq!(ClientMsg::decode(&[0x16, 0x03]).unwrap(), set);
        assert!(ClientMsg::decode(&[0x16]).is_err());
        let info = HostMsg::DisplayInfo { preference: DISPLAY_PREF_AUTOMATIC, mode_w: 1920, mode_h: 1080, hidpi: true };
        assert_eq!(crate::util::hex(&info.encode()), "05008007380401");
        assert_eq!(HostMsg::decode(crate::util::unhex("05008007380401")).unwrap(), info);
        assert_eq!(
            HostMsg::decode(crate::util::unhex("0504000a400600")).unwrap(),
            HostMsg::DisplayInfo { preference: DISPLAY_PREF_MANUAL, mode_w: 2560, mode_h: 1600, hidpi: false }
        );
        assert!(HostMsg::decode(crate::util::unhex("050080073804")).is_err());
    }

    #[test]
    fn view_size_encoding() {
        // 0x15 ViewSize { u16 view_w, u16 view_h }, little-endian: 3072x1728 (DSR 1.44x of 2560x1440)
        let m = ClientMsg::ViewSize { view_w: 3072, view_h: 1728 };
        assert_eq!(m.encode(), vec![0x15, 0x00, 0x0C, 0xC0, 0x06]);
        assert_eq!(ClientMsg::decode(&m.encode()).unwrap(), m);
        assert!(ClientMsg::decode(&[0x15, 0x00, 0x0C, 0xC0]).is_err());
        // With the viewer's screen (§3.3).
        let doc: serde_json::Value = serde_json::from_str(include_str!("../../docs/display-vectors.json")).unwrap();
        for v in doc["view_sizes"].as_array().unwrap() {
            let bytes = crate::util::unhex(v["hex"].as_str().unwrap());
            let n = |v: &serde_json::Value| v.as_u64().unwrap() as u16;
            let (view_w, view_h) = (n(&v["view"][0]), n(&v["view"][1]));
            let want = match &v["screen"] {
                serde_json::Value::Null => ClientMsg::ViewSize { view_w, view_h },
                s => ClientMsg::ViewSizeOnScreen { view_w, view_h, screen: ViewerScreen { w: n(&s[0]), h: n(&s[1]), scale: n(&s[2]) } },
            };
            assert_eq!(ClientMsg::decode(&bytes).unwrap(), want, "{}", v["name"]);
            assert_eq!(ClientMsg::decode(&want.encode()).unwrap(), want);
        }
        for bad in doc["view_sizes_malformed"].as_array().unwrap() {
            assert!(ClientMsg::decode(&crate::util::unhex(bad.as_str().unwrap())).is_err(), "{bad}");
        }
    }

    #[test]
    fn clipboard_reference_bytes() {
        // PROTOCOL.md §5 (also checked by glide-selftest and mock_host.py --selftest).
        let c = ClipboardData { seq: 1, text: Some("hi\n".into()), ..Default::default() };
        let want = crate::util::unhex("500100000001010300000068690a");
        assert_eq!(ClientMsg::Clipboard(c.clone()).encode(), want);
        assert_eq!(HostMsg::Clipboard(c.clone()).encode(), want);
        assert_eq!(HostMsg::decode(want.clone()).unwrap(), HostMsg::Clipboard(c.clone()));
        assert_eq!(ClientMsg::decode(&want).unwrap(), ClientMsg::Clipboard(c));
        let caps = HostMsg::ClipboardCaps { formats: CLIP_CAPS_TEXT | CLIP_CAPS_PNG, max_bytes: CLIPBOARD_MAX_BYTES as u32 };
        assert_eq!(crate::util::hex(&caps.encode()), "510300000000000001");
        assert_eq!(HostMsg::decode(caps.encode()).unwrap(), caps);
        assert_eq!(CAP_CLIPBOARD, 0x100);
        // The switch (v1.16).
        for (on, bytes) in [(0, [0x52, 0]), (1, [0x52, 1])] {
            assert_eq!(ClientMsg::ClipboardSwitch { on }.encode(), bytes);
            assert_eq!(ClientMsg::decode(&bytes).unwrap(), ClientMsg::ClipboardSwitch { on });
        }
        let with_switch = HostMsg::ClipboardCaps { formats: CLIP_CAPS_TEXT | CLIP_CAPS_PNG | CLIP_CAPS_PRIVACY | CLIP_CAPS_SWITCH, max_bytes: CLIPBOARD_MAX_BYTES as u32 };
        assert_eq!(with_switch.encode(), [0x51, 0x0f, 0, 0, 0, 0, 0, 0, 1]);
        assert_eq!(CAP_CLIPBOARD_SWITCH, 0x100_0000);
    }

    /// Formatted text (v1.27, §5.1; also checked by glide-selftest).
    #[test]
    fn formatted_clipboard_vectors() {
        let v: serde_json::Value = serde_json::from_str(include_str!("../../docs/clipboard-vectors.json")).unwrap();
        let bytes = |key: &str| crate::util::unhex(v[key].as_str().unwrap());
        let formats = CLIP_CAPS_TEXT | CLIP_CAPS_PNG | CLIP_CAPS_PRIVACY | CLIP_CAPS_SWITCH | CLIP_CAPS_FORMATTED;
        assert_eq!(HostMsg::ClipboardCaps { formats, max_bytes: CLIPBOARD_MAX_BYTES as u32 }.encode(), bytes("caps"));
        let takes = ClientMsg::ClipboardTakes { formats: CLIP_CAPS_TEXT | CLIP_CAPS_PNG | CLIP_CAPS_FORMATTED };
        assert_eq!(takes.encode(), bytes("takes"));
        assert_eq!(ClientMsg::decode(&bytes("takes")).unwrap(), takes);
        let c = ClipboardData { seq: 1, text: Some("hi".into()), png: Some(b"\x89PNG".to_vec()), html: Some("<b>hi</b>".into()), rtf: Some(b"{\\rtf1 \\b hi}".to_vec()) };
        assert_eq!(ClientMsg::Clipboard(c.clone()).encode(), bytes("formatted"));
        assert_eq!(HostMsg::decode(bytes("formatted")).unwrap(), HostMsg::Clipboard(c.clone()));
        assert_eq!(c.payload_len(), 2 + 4 + 9 + 13);
        assert!(!c.describe().contains("hi"), "{}", c.describe());
    }

    #[test]
    fn clipboard_privacy_vectors() {
        let v: serde_json::Value = serde_json::from_str(include_str!("../../docs/clipboard-privacy-vectors.json")).unwrap();
        let bytes = |key: &str| crate::util::unhex(v[key].as_str().unwrap());
        let hello = ClientMsg::ClientHello { version: 2, codec_caps: CAP_KEYBOARD_ISO | CAP_CLIPBOARD_PRIVACY | CAP_CLIPBOARD,
            view_w: 1, view_h: 1, mode: 0, max_fps: 60, client_name: String::new() };
        assert_eq!(hello.encode(), bytes("helloISO"));
        let caps = HostMsg::ClipboardCaps { formats: CLIP_CAPS_TEXT | CLIP_CAPS_PNG | CLIP_CAPS_PRIVACY, max_bytes: CLIPBOARD_MAX_BYTES as u32 };
        assert_eq!(caps.encode(), bytes("caps"));
        for (name, seq, text, privacy) in [("concealed", 1, Some("hi".into()), ClipboardPrivacy::Concealed), ("clear", 2, None, ClipboardPrivacy::Clear)] {
            let data = ClipboardData { seq, text, ..Default::default() };
            let client = ClientMsg::ClipboardWithPrivacy(data.clone(), privacy);
            let host = HostMsg::ClipboardWithPrivacy(data, privacy);
            assert_eq!(client.encode(), bytes(name));
            assert_eq!(host.encode(), bytes(name));
            assert_eq!(ClientMsg::decode(&host.encode()).unwrap(), client);
            assert_eq!(HostMsg::decode(client.encode()).unwrap(), host);
        }
    }

    /// A malformed privacy item makes the whole message malformed (§5 step 4): never applied.
    #[test]
    fn malformed_clipboard_privacy_is_rejected() {
        for (name, hex) in [
            ("wrong length", "50010000000103020000000101"),
            ("empty value", "5001000000010300000000"),
            ("value 0", "500100000001030100000000"),
            ("value 3", "500100000001030100000003"),
            ("duplicate", "500100000002030100000001030100000001"),
            ("clear next to text", "50010000000201020000006869030100000002"),
            ("concealed then clear", "500100000002030100000001030100000002"),
        ] {
            let raw = crate::util::unhex(hex);
            assert!(ClientMsg::decode(&raw).is_err(), "client: {name}");
            assert!(HostMsg::decode(raw.clone()).is_err(), "host: {name}");
        }
        // Control: the well-formed shapes decode.
        for hex in ["500100000001030100000001", "500200000001030100000002"] {
            let raw = crate::util::unhex(hex);
            assert!(ClientMsg::decode(&raw).is_ok() && HostMsg::decode(raw.clone()).is_ok(), "{hex}");
        }
    }

    /// docs/input-vectors.json (§3.6; also checked by glide-selftest and mock_host.py --selftest).
    #[test]
    fn input_messages_match_reference_bytes() {
        let v: serde_json::Value = serde_json::from_str(include_str!("../../docs/input-vectors.json")).unwrap();
        let msgs = v["messages"].as_array().unwrap();
        let get = |name: &str| {
            let m = msgs.iter().find(|m| m["name"] == name).unwrap_or_else(|| panic!("no vector {name}"));
            crate::util::unhex(m["hex"].as_str().unwrap())
        };
        let caps = HostMsg::InputCaps { flags: INPUT_CAPS_SCROLL | INPUT_CAPS_RELATIVE | INPUT_CAPS_LOCKS | INPUT_CAPS_CONSUMER | INPUT_CAPS_TEXT };
        assert_eq!(caps.encode(), get("InputCaps"));
        assert_eq!(HostMsg::decode(get("InputCaps")).unwrap(), caps);
        assert_eq!(HostMsg::TextMissing.encode(), get("TextMissing"));
        assert_eq!(HostMsg::decode(get("TextMissing")).unwrap(), HostMsg::TextMissing);
        let cases = [
            ("ScrollPrecise", ClientMsg::Scroll { flags: SCROLL_PRECISE, dx: 0.0, dy: 0.25 }),
            ("ScrollDiscrete", ClientMsg::Scroll { flags: 0, dx: -1.0, dy: 0.0 }),
            ("MouseDelta", ClientMsg::MouseDelta { dx: 5, dy: -3 }),
            ("LockState", ClientMsg::LockState { locks: LOCK_CAPS }),
            ("ConsumerKey", ClientMsg::ConsumerKey { usage: 0xCD, down: true }),
            ("Text", ClientMsg::Text(InputText::new("ßé字👩\u{200D}💻".into()).unwrap())),
        ];
        assert_eq!(cases.len() + 2, msgs.len(), "one case per reference message");
        for (name, m) in cases {
            let want = get(name);
            assert_eq!(m.encode(), want, "{name}");
            assert_eq!(ClientMsg::decode(&want).unwrap(), m, "{name}");
            for n in 1..want.len() {
                assert!(ClientMsg::decode(&want[..n]).is_err(), "{name} truncated to {n}");
            }
        }
        assert_eq!(CAP_INPUT_EXT, 0x1000);
    }

    /// docs/pad-vectors.json (§3.10, §11; also checked by glide-selftest and mock_host.py --selftest).
    #[test]
    fn touch_pen_and_pad_messages_match_reference_bytes() {
        use crate::pads::{button, PadKind, PadState};
        use crate::pointer::{Phase, PEN_BARREL, PEN_ERASER, PEN_IN_RANGE, PEN_NO_ROTATION, PEN_TOUCHES};
        let v: serde_json::Value = serde_json::from_str(include_str!("../../docs/pad-vectors.json")).unwrap();
        let hex = |m: &serde_json::Value| crate::util::unhex(m["hex"].as_str().unwrap());
        let finger = |id, phase, x, y, pressure| Contact { id, phase, x, y, pressure };
        let pen = |flags, x, y, pressure, tilt_x, tilt_y, rotation| PenState { flags, x, y, pressure, tilt_x, tilt_y, rotation };
        let state = PadState { buttons: button::SOUTH | button::UP, right_trigger: 65535, left_x: -32768, left_y: 32767, ..Default::default() };
        let right = PadState { buttons: button::GUIDE | button::TOUCHPAD, left_trigger: 1, right_x: -1, right_y: 256, ..Default::default() };
        let c = |m| (Some(m), None);
        let h = |m| (None, Some(m));
        let cases: Vec<(&str, (Option<ClientMsg>, Option<HostMsg>))> = vec![
            ("InputCapsTouchPen", h(HostMsg::InputCaps { flags: INPUT_CAPS_TOUCH | INPUT_CAPS_PEN })),
            ("TouchDown", c(ClientMsg::Touch(vec![finger(1, Phase::Down, 0.5, 0.25, 0)]))),
            ("TouchTwoFingers", c(ClientMsg::Touch(vec![finger(1, Phase::Moved, 0.5, 0.5, 0x8000), finger(7, Phase::Up, 1.0, 0.0, 0)]))),
            ("TouchCancelled", c(ClientMsg::Touch(vec![finger(255, Phase::Cancelled, 0.0, 0.0, 0)]))),
            ("PenTouches", c(ClientMsg::Pen(pen(PEN_IN_RANGE | PEN_TOUCHES, 0.5, 0.5, 0x8000, 30, -10, PEN_NO_ROTATION)))),
            ("PenHoversWithBarrel", c(ClientMsg::Pen(pen(PEN_IN_RANGE | PEN_BARREL, 0.25, 0.75, 0, 0, 0, 90)))),
            ("PenEraser", c(ClientMsg::Pen(pen(PEN_IN_RANGE | PEN_TOUCHES | PEN_ERASER, 0.25, 0.75, 65535, -90, 90, 359)))),
            ("PenGone", c(ClientMsg::Pen(PenState::GONE))),
            ("PadCaps", h(HostMsg::Pad(PadMsg::Caps { status: 0, max_pads: 4, features: 1 }))),
            ("PadCapsMissing", h(HostMsg::Pad(PadMsg::Caps { status: 2, max_pads: 0, features: 0 }))),
            ("PadAttach", c(ClientMsg::Pad(PadMsg::Attach { pad: 0, kind: PadKind::Xbox, features: 1 }))),
            ("PadState", c(ClientMsg::Pad(PadMsg::State { pad: 0, state }))),
            ("PadStateRightStick", c(ClientMsg::Pad(PadMsg::State { pad: 15, state: right }))),
            ("PadDetach", c(ClientMsg::Pad(PadMsg::Detach { pad: 0 }))),
            ("PadRumble", h(HostMsg::Pad(PadMsg::Rumble { pad: 0, strong: 65535, weak: 0x8000 }))),
            ("PadResult", h(HostMsg::Pad(PadMsg::Result { pad: 0, result: 0 }))),
        ];
        let msgs = v["messages"].as_array().unwrap();
        assert_eq!(cases.iter().map(|c| c.0).collect::<Vec<_>>(), msgs.iter().map(|m| m["name"].as_str().unwrap()).collect::<Vec<_>>());
        for ((name, (client, host)), m) in cases.into_iter().zip(msgs) {
            let want = hex(m);
            if let Some(m) = client {
                assert_eq!(m.encode(), want, "{name}");
                assert_eq!(ClientMsg::decode(&want).unwrap(), m, "{name}");
                assert!((1..want.len()).all(|n| ClientMsg::decode(&want[..n]).is_err()), "{name} truncated");
            }
            if let Some(m) = host {
                assert_eq!(m.encode(), want, "{name}");
                assert_eq!(HostMsg::decode(want).unwrap(), m, "{name}");
            }
        }
        for m in v["malformed"].as_array().unwrap() {
            assert!(ClientMsg::decode(&hex(m)).is_err(), "{}", m["name"]);
        }
        assert_eq!(HostMsg::decode(vec![MSG_PAD_RUMBLE, 0]).unwrap(), HostMsg::Unknown { msg_type: MSG_PAD_RUMBLE });
        assert_eq!((CAP_GAMEPADS, CAP_POINTER_INPUT), (0x0400_0000, 0x1000_0000));
    }

    #[test]
    fn typed_text_is_only_text() {
        let decode = |b: &[u8]| ClientMsg::decode(&[&[MSG_KEY_EXTRA, KEY_EXTRA_TEXT], &(b.len() as u16).to_le_bytes()[..], b].concat());
        assert!(decode(&[b'a'; 256]).is_ok());
        let bad: [&[u8]; 12] =
            [b"", &[b'a'; 257], b"a\n", b"\t", b"\x1b", b"\x7f", "\u{85}".as_bytes(), "\u{2028}".as_bytes(), "\u{F700}".as_bytes(), b"\xc3", b"\xff", b"\xc0\x80"];
        for b in bad {
            assert!(decode(b).is_err(), "{b:?}");
        }
        // Neither an error nor a log line says what was typed.
        let said = format!("{:?} {}", decode(b"secret").unwrap(), decode(b"secret\n").unwrap_err());
        assert!(!said.contains("secret"), "{said}");
    }

    /// docs/file-transfer-vectors.json "messages" (also checked by glide-selftest and mock_host.py).
    pub(crate) fn file_vector(name: &str) -> Vec<u8> {
        let v: serde_json::Value = serde_json::from_str(include_str!("../../docs/file-transfer-vectors.json")).unwrap();
        let m = v["messages"].as_array().unwrap().iter().find(|m| m["name"] == name).unwrap_or_else(|| panic!("no vector {name}"));
        crate::util::unhex(m["hex"].as_str().unwrap())
    }

    /// §15, from the same file.
    #[test]
    fn folder_messages_match_reference_bytes() {
        let entry = |id, kind, size, mtime_ms, name: &str| FolderEntry { id, kind, size, mtime_ms, name: name.into() };
        let cases = [
            ("FolderOpenStart", FolderMsg::Open { request: 1, folder: FOLDER_START, flags: 0 }),
            ("FolderOpenHidden", FolderMsg::Open { request: 2, folder: 17, flags: FOLDER_HIDDEN }),
            (
                "FolderListing",
                FolderMsg::Listing {
                    request: 2,
                    status: 0,
                    detail: String::new(),
                    more: true,
                    entries: vec![
                        entry(18, FolderKind::Folder, 0, 1_700_000_000_123, "Photos"),
                        entry(19, FolderKind::File, 5, -1, "a \u{fc}.txt"),
                        entry(20, FolderKind::LinkToFolder, 0, 0, "l"),
                        entry(21, FolderKind::LinkToFile, 9, 0, "m"),
                        entry(22, FolderKind::Other, 0, 0, "pipe"),
                        entry(23, FolderKind::Start, 0, 0, "Documents"),
                    ],
                },
            ),
            ("FolderListingRefused", FolderMsg::Listing { request: 3, status: 13, detail: "no access".into(), more: false, entries: vec![] }),
            ("FilesGet", FolderMsg::Get { request: 4, ids: vec![18, 19] }),
            ("FilesResult", FolderMsg::Result { request: 4, status: 0, detail: String::new(), id: 0x8000_0002 }),
            ("FilesResultRefused", FolderMsg::Result { request: 0, status: 1, detail: "off".into(), id: 0 }),
            ("FilesPut", FolderMsg::Put { request: 5, folder: 18, transfer: 3 }),
            ("FolderNew", FolderMsg::New { request: 6, folder: 18, name: "New folder".into() }),
        ];
        for (name, m) in cases {
            let want = file_vector(name);
            assert_eq!(m.encode(), want, "{name}");
            assert_eq!(ClientMsg::decode(&want).unwrap(), ClientMsg::Folder(m.clone()), "{name}");
            assert_eq!(HostMsg::decode(want.clone()).unwrap(), HostMsg::Folder(m.clone()), "{name}");
            for n in 1..want.len() {
                assert!(HostMsg::decode(want[..n].to_vec()).is_err(), "{name}: {n} bytes of it");
            }
            let log = format!("{m:?}");
            assert!(!log.contains("Photos") && !log.contains("New folder") && !log.contains("no access"), "{log}");
        }
        let hello = ClientMsg::FilesHello { version: 2, flags: 0, client_name: "PC".into() };
        assert_eq!(hello.encode(), file_vector("FilesHello"));
        assert_eq!(ClientMsg::decode(&file_vector("FilesHello")).unwrap(), hello);
        // A kind of a later version is shown and can't be used.
        let mut later = file_vector("FolderListing");
        let at = later.windows(5).position(|w| w == [23, 0, 0, 0, 5]).unwrap();
        later[at + 4] = 200;
        let HostMsg::Folder(FolderMsg::Listing { entries, .. }) = HostMsg::decode(later).unwrap() else { panic!() };
        assert_eq!(entries[5].kind, FolderKind::Other);
    }

    #[test]
    fn file_messages_match_reference_bytes() {
        use sha2::Digest;
        let sha: [u8; 32] = sha2::Sha256::digest(b"hello").into();
        let cases = [
            ("FileCaps", FileMsg::Caps { flags: FILE_CAPS_RECEIVE | FILE_CAPS_SEND, max_total_bytes: 8 << 30, max_files: 10000 }),
            (
                "FileOffer",
                FileMsg::Offer {
                    id: 1,
                    total_bytes: 5,
                    files: vec![
                        FileEntry { path: "Photos/a.jpg".into(), size: 5, mtime_ms: 1_700_000_000_123 },
                        FileEntry { path: "b.txt".into(), size: 0, mtime_ms: -1 },
                    ],
                },
            ),
            ("FileAnswer", FileMsg::Answer { id: 1, status: 0, detail: String::new() }),
            ("FileAnswerDecline", FileMsg::Answer { id: 0x8000_0002, status: 2, detail: "max 1 GiB".into() }),
            ("FileChunk", FileMsg::Chunk { id: 1, index: 0, offset: 0, data: b"hello".to_vec() }),
            ("FileEnd", FileMsg::End { id: 1, index: 0, sha256: sha }),
            ("FileAck", FileMsg::Ack { id: 1, bytes: 5 }),
            ("FileCancel", FileMsg::Cancel { id: 0x8000_0001, reason: 7, detail: "user".into() }),
            ("FileDone", FileMsg::Done { id: 1, files: 2 }),
            ("FilePull", FileMsg::Pull),
            ("FilePullResult", FileMsg::PullResult { status: 11, detail: "no files".into() }),
            (
                "FileCapsClip",
                FileMsg::Caps { flags: FILE_CAPS_RECEIVE | FILE_CAPS_SEND | FILE_CAPS_CLIP, max_total_bytes: 8 << 30, max_files: 10000 },
            ),
            ("FileClip", FileMsg::Clip { clip: 7, items: 2 }),
            ("FileClipGone", FileMsg::Clip { clip: 8, items: 0 }),
            ("FileClipList", FileMsg::ClipList { clip: 7 }),
            (
                "FileClipListing",
                FileMsg::ClipListing {
                    clip: 7,
                    status: 0,
                    detail: "skipped 1 link".into(),
                    total_bytes: 5,
                    files: vec![
                        FileEntry { path: "Photos/a.jpg".into(), size: 5, mtime_ms: 1_700_000_000_123 },
                        FileEntry { path: "b.txt".into(), size: 0, mtime_ms: -1 },
                    ],
                },
            ),
            ("FileClipListingFailed", FileMsg::ClipListing { clip: 7, status: 11, detail: "gone".into(), total_bytes: 0, files: vec![] }),
            ("FileClipFetch", FileMsg::ClipFetch { id: 0xC000_0001, clip: 7, first: 1, offset: 0 }),
            ("FileClipFetchFrom", FileMsg::ClipFetch { id: 0xC000_0002, clip: 7, first: 1, offset: 262_144 }),
            ("FileCapsPasteResume", FileMsg::Caps { flags: 0x5F, max_total_bytes: 8 << 30, max_files: 10_000 }),
            ("FileResumePaste", FileMsg::Resume { id: 0xC000_0007, offer: sha, index: 0, offset: 0 }),
            ("FileResumeAtPaste", FileMsg::ResumeAt { id: 0xC000_0007, status: 11, detail: String::new(), index: 0, offset: 0 }),
            ("FileResume", FileMsg::Resume { id: 0x8000_0001, offer: sha, index: 1, offset: 262_144 }),
            ("FileResumeAt", FileMsg::ResumeAt { id: 0x8000_0001, status: 0, detail: String::new(), index: 1, offset: 262_144 }),
            ("FileResumeAtLater", FileMsg::ResumeAt { id: 1, status: 12, detail: "locked".into(), index: 0, offset: 0 }),
        ];
        for (name, m) in cases {
            let want = file_vector(name);
            assert_eq!(m.encode(), want, "{name}");
            assert_eq!(ClientMsg::File(m.clone()).encode(), want, "{name}");
            assert_eq!(ClientMsg::decode(&want).unwrap(), ClientMsg::File(m.clone()), "{name}");
            assert_eq!(HostMsg::decode(want.clone()).unwrap(), HostMsg::File(m.clone()), "{name}");
            assert_eq!(HostMsg::File(m).encode(), want, "{name}");
            // Every strict prefix fails, except where the tail is a variable-length payload.
            for n in 1..want.len() {
                let r = HostMsg::decode(want[..n].to_vec());
                // Without its `offset` it is a whole message too.
                if name == "FileChunk" && n >= 17 || name == "FileClipFetchFrom" && n == 13 {
                    assert!(r.is_ok());
                } else {
                    assert!(r.is_err(), "{name} prefix {n} decoded as {r:?}");
                }
            }
        }
        assert_eq!(CAP_FILES, 0x800);
        assert_eq!(CAP_FILE_CLIP, 0x10_0000);
    }

    #[test]
    fn file_offer_decoding_is_robust() {
        // A huge declared count with no entries must not allocate or panic.
        let mut raw = vec![MSG_FILE_OFFER];
        raw.extend_from_slice(&1u32.to_le_bytes());
        raw.extend_from_slice(&0u64.to_le_bytes());
        raw.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(HostMsg::decode(raw).is_err());
        // Invalid UTF-8 in a path is replaced, not fatal (the receiver then sanitizes it).
        let mut raw = vec![MSG_FILE_OFFER];
        raw.extend_from_slice(&7u32.to_le_bytes());
        raw.extend_from_slice(&1u64.to_le_bytes());
        raw.extend_from_slice(&1u32.to_le_bytes());
        raw.extend_from_slice(&[2, 0, 0xFF, b'a']);
        raw.extend_from_slice(&1u64.to_le_bytes());
        raw.extend_from_slice(&0u64.to_le_bytes());
        let HostMsg::File(FileMsg::Offer { files, .. }) = HostMsg::decode(raw).unwrap() else { panic!() };
        assert_eq!(files[0].path, "\u{FFFD}a");
        // Chunk payloads are not printed by Debug.
        let dbg = format!("{:?}", FileMsg::Chunk { id: 1, index: 2, offset: 3, data: b"secret".to_vec() });
        assert!(!dbg.contains("secret") && dbg.contains("len: 6"));
    }

    #[test]
    fn clipboard_decoding_rules() {
        // Unknown format skipped, duplicate text ignored (first wins), png kept.
        let mut raw = vec![MSG_CLIPBOARD, 2, 0, 0, 0, 4];
        raw.extend_from_slice(&[9, 2, 0, 0, 0, 0xAA, 0xBB]);
        raw.extend_from_slice(&[1, 2, 0, 0, 0, b'o', b'k']);
        raw.extend_from_slice(&[1, 1, 0, 0, 0, b'x']);
        raw.extend_from_slice(&[2, 2, 0, 0, 0, 0xFF, 0xC0]);
        let want = ClipboardData { seq: 2, text: Some("ok".into()), png: Some(vec![0xFF, 0xC0]), ..Default::default() };
        assert_eq!(HostMsg::decode(raw.clone()).unwrap(), HostMsg::Clipboard(want.clone()));
        assert_eq!(ClientMsg::decode(&raw).unwrap(), ClientMsg::Clipboard(want));
        // Invalid UTF-8 is replaced, not an error.
        let bad = vec![MSG_CLIPBOARD, 1, 0, 0, 0, 1, 1, 2, 0, 0, 0, 0xFF, b'A'];
        let HostMsg::Clipboard(c) = HostMsg::decode(bad).unwrap() else { panic!() };
        assert_eq!(c.text.as_deref(), Some("\u{FFFD}A"));
        // Every truncation is an error; a length past the end too.
        let enc = HostMsg::Clipboard(ClipboardData { seq: 5, text: Some("abc".into()), png: Some(vec![1, 2]), ..Default::default() }).encode();
        for n in 1..enc.len() {
            assert!(HostMsg::decode(enc[..n].to_vec()).is_err(), "prefix {n}");
        }
        assert!(HostMsg::decode(vec![MSG_CLIPBOARD, 1, 0, 0, 0, 1, 1, 0xFF, 0xFF, 0xFF, 0xFF, 0]).is_err());
        // Text larger than the u16 `str` limit.
        let big = ClipboardData { seq: 1, text: Some("y".repeat(200_000)), ..Default::default() };
        assert_eq!(big.payload_len(), 200_000);
        assert_eq!(HostMsg::decode(HostMsg::Clipboard(big.clone()).encode()).unwrap(), HostMsg::Clipboard(big));
        // Debug never prints content.
        let dbg = format!("{:?}", ClipboardData { seq: 1, text: Some("hunter2".into()), ..Default::default() });
        assert!(!dbg.contains("hunter2") && dbg.contains("text 7 bytes"));
    }

    /// §3.11, with the messages of docs/update-vectors.json.
    #[test]
    fn update_messages() {
        let v: serde_json::Value = serde_json::from_str(include_str!("../../docs/update-vectors.json")).unwrap();
        let mut n = 0;
        for m in v["messages"].as_array().unwrap() {
            let (name, b) = (m["name"].as_str().unwrap(), crate::util::unhex(m["hex"].as_str().unwrap()));
            let state = |step, percent, version: &str| HostMsg::UpdateState { step, percent, version: version.into() };
            let want = match name {
                "UpdateHost" => {
                    assert_eq!(ClientMsg::UpdateHost.encode(), b);
                    assert!(matches!(ClientMsg::decode(&b), Ok(ClientMsg::UpdateHost)));
                    n += 1;
                    continue;
                }
                "HostAppItself" => HostMsg::HostApp { updates: Updates::Itself, version: "1.2.3".into() },
                "HostAppStore" => HostMsg::HostApp { updates: Updates::Store, version: "1.0.0-rc.1".into() },
                "UpdateStateLooking" => state(UpdateStep::Looking, 0, ""),
                "UpdateStateDownloading" => state(UpdateStep::Downloading, 40, "1.3.0"),
                "UpdateStateInUse" => state(UpdateStep::InUse, 0, "1.3.0"),
                other => panic!("{other}"),
            };
            let got = HostMsg::decode(b.clone()).unwrap();
            assert_eq!(got, want, "{name}");
            assert_eq!(got.encode(), b, "{name}");
            for cut in 1..b.len() {
                assert!(HostMsg::decode(b[..cut].to_vec()).is_err(), "{name} cut at {cut}");
            }
            n += 1;
        }
        assert_eq!(n, 6);
        // What a later version may add.
        for (byte, how) in [(1, Updates::Itself), (6, Updates::ByHand), (7, Updates::NotFromViewers), (0, Updates::ByHand), (200, Updates::ByHand)] {
            assert_eq!(Updates::from_wire(byte), how);
        }
        assert_eq!((UpdateStep::from_wire(9), UpdateStep::from_wire(99)), (UpdateStep::OtherStep, UpdateStep::OtherEnd));
        assert!(!UpdateStep::OtherStep.failed() && UpdateStep::OtherEnd.failed() && !UpdateStep::Current.failed());
        assert_eq!(HostMsg::decode([&[MSG_UPDATE_STATE, 2, 255, 0, 0][..], b"later"].concat()).unwrap(), HostMsg::UpdateState { step: UpdateStep::Downloading, percent: 100, version: String::new() });
    }
}
