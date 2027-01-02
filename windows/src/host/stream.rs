//! After authentication: decoding and validating viewer messages (docs/PROTOCOL.md §3) into
//! actions for the platform pipeline, the one-session-at-a-time slot, and the `--test-mode`
//! session (ServerHello + Pong only, no capture or input; runs on any OS).

use super::auth::Authed;
use crate::crypto::{CryptoError, Opener, Sealer, MAX_RECORD, MIN_RECORD};
use crate::net::Sender;
use crate::pads::PadMsg;
use crate::pointer::{Contact, PenState};
use crate::protocol::{ClientMsg, Codec, HostMsg, VideoConfig};
use std::io::Read;
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// Input from the viewer, validated.
#[derive(Debug, Clone, PartialEq)]
pub enum InputEvent {
    /// Normalized, clamped to 0..=1.
    MouseMove {
        x: f32,
        y: f32,
    },
    MouseButton {
        button: u8,
        down: bool,
    },
    /// Notches, `dy > 0` = up, `dx > 0` = right. `precise`: from a touchpad or another continuous
    /// source, not a notched wheel.
    Wheel {
        dx: f32,
        dy: f32,
        precise: bool,
    },
    /// Relative motion in device counts, `dy > 0` = down (§3.6).
    MouseDelta {
        dx: i16,
        dy: i16,
    },
    /// The viewer's lock keys (`protocol::LOCK_*`, §3.6).
    Locks(u8),
    /// A media key, by its Consumer page usage (§3.6).
    Consumer {
        usage: u16,
        down: bool,
    },
    Key {
        usage: u16,
        down: bool,
    },
    /// Typed text, whatever the keyboard layout here (§3.6). Not while Ctrl, Alt or Windows is held.
    Text(crate::protocol::InputText),
    /// Fingers that changed (§3.10), as `ClientMsg::decode` checked them.
    Touch(Vec<Contact>),
    Pen(PenState),
    ReleaseAll,
}

impl InputEvent {
    /// Lets go of something and does nothing else.
    pub fn only_releases(&self) -> bool {
        match self {
            InputEvent::ReleaseAll | InputEvent::Key { down: false, .. } | InputEvent::MouseButton { down: false, .. } => true,
            InputEvent::Touch(contacts) => contacts.iter().all(|c| c.phase.ends()),
            InputEvent::Pen(p) => !p.in_range(),
            _ => false,
        }
    }
}

/// What the session should do with one viewer message.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Input(InputEvent),
    /// Clamped view size (`video::clamp_view`).
    ViewSize {
        w: u32,
        h: u32,
        /// The screen it is on, if the viewer says so (§3.3).
        screen: Option<super::fit::ViewerScreen>,
    },
    /// What the viewer chose for the display (§3.3).
    DisplayPreference(u8),
    RequestKeyframe,
    /// 0 = the default display (§3.5).
    SelectDisplay(u32),
    SetMode {
        mode: u8,
        bitrate_kbps: u32,
        max_fps: u8,
    },
    Pong {
        client_time_us: u64,
    },
    /// Only from a viewer that got `ClipboardCaps`; otherwise it is ignored.
    Clipboard(crate::protocol::ClipboardData, crate::protocol::ClipboardPrivacy),
    AudioEnable(bool),
    /// Which codec the viewer wants, or about its microphone (§14).
    Sound(crate::audio::wire::SoundMsg),
    /// Clipboard sync on or off (§5).
    ClipboardSwitch(bool),
    /// Which formats of a copy the viewer takes, as CLIP_CAPS_* (§5.1).
    ClipboardTakes(u32),
    /// §12.2: the action's number.
    Power(u8),
    /// The privacy screen on or off (§12.4).
    Privacy(bool),
    /// Only from a viewer that got `FileCaps`; otherwise it is ignored.
    File(crate::protocol::FileMsg),
    /// About a game controller (§11); only from a viewer that was told it can, otherwise it is ignored.
    Pad(PadMsg),
    /// The file window (§15); only from a viewer whose `FileCaps` had bit 5.
    Folder(crate::protocol::FolderMsg),
    /// About the UDP path (§9); only from a viewer that was offered one, otherwise it is ignored.
    Udp(super::udp::FromViewer),
    /// The viewer's meeting point (§3.9).
    AwayServer(crate::protocol::AwayServer),
    /// Every display at once (§13); only from a viewer that got `StreamCaps`, otherwise it is ignored.
    Stream(StreamAction),
    /// Update this computer's Glide (§3.11). Never in a managed session.
    UpdateHost,
    /// Valid but unused here (not negotiated or not implemented); logged at most once per type.
    Ignore(&'static str),
}

#[derive(Debug, Clone, PartialEq)]
pub enum StreamAction {
    /// `view_w` as in `ViewSize`; None = the display's own size.
    Open { stream: u8, display: u32, view_w: Option<u32> },
    Close(u8),
    /// The user works on this one.
    Focus(u8),
    /// For one of the extra streams: a pointer move, `ViewSize`, `RequestKeyframe` or `Udp`.
    Data(u8, Box<Action>),
}

/// Decodes one plaintext from an authenticated viewer. Err = malformed or invalid input: the
/// host logs and drops it and the session continues (§3).
pub fn dispatch(pt: &[u8]) -> Result<Action, String> {
    if let Some(m) = super::udp::FromViewer::decode(pt) {
        return m.map(Action::Udp);
    }
    if crate::streams::is_ours(pt) {
        use crate::streams::{From, Msg};
        return Ok(Action::Stream(match Msg::decode(pt, From::Viewer) {
            Some(Msg::Open { stream, display, view_w, view_h }) => StreamAction::Open { stream, display, view_w: super::video::clamp_view(view_w, view_h).map(|v| v.0) },
            Some(Msg::Close { stream }) => StreamAction::Close(stream),
            Some(Msg::Focus { stream }) => StreamAction::Focus(stream),
            Some(Msg::Data { stream, inner }) => StreamAction::Data(stream, Box::new(dispatch(inner)?)),
            _ => return Err("a message about a stream that doesn't parse or isn't allowed there".into()),
        }));
    }
    let m = ClientMsg::decode(pt).map_err(|e| e.to_string())?;
    let finite = |v: f32, max: f32| v.is_finite() && v.abs() <= max;
    let wheel = |dx: f32, dy: f32, precise: bool| {
        if finite(dx, 10000.0) && finite(dy, 10000.0) {
            Ok(Action::Input(InputEvent::Wheel { dx, dy, precise }))
        } else {
            Err(format!("scroll out of range ({dx}, {dy})"))
        }
    };
    Ok(match m {
        ClientMsg::MouseMove { x, y } => {
            if !finite(x, 1000.0) || !finite(y, 1000.0) {
                return Err(format!("MouseMove out of range ({x}, {y})"));
            }
            Action::Input(InputEvent::MouseMove { x: x.clamp(0.0, 1.0), y: y.clamp(0.0, 1.0) })
        }
        ClientMsg::MouseWheel { dx, dy } => {
            // Only the deltas tell the source here (§3.6): a notched wheel sends whole notches.
            wheel(dx, dy, dx.fract() != 0.0 || dy.fract() != 0.0)?
        }
        ClientMsg::Scroll { flags, dx, dy } => wheel(dx, dy, flags & crate::protocol::SCROLL_PRECISE != 0)?,
        ClientMsg::MouseDelta { dx, dy } => Action::Input(InputEvent::MouseDelta { dx, dy }),
        ClientMsg::LockState { locks } => Action::Input(InputEvent::Locks(locks)),
        ClientMsg::ConsumerKey { usage, down } => Action::Input(InputEvent::Consumer { usage, down }),
        ClientMsg::Text(t) => Action::Input(InputEvent::Text(t)),
        ClientMsg::MouseButton { button, down } => {
            if button > super::input::MAX_BUTTON {
                return Err(format!("unknown mouse button {button}"));
            }
            Action::Input(InputEvent::MouseButton { button, down })
        }
        ClientMsg::Key { hid_usage, down } => Action::Input(InputEvent::Key { usage: hid_usage, down }),
        ClientMsg::ReleaseAll => Action::Input(InputEvent::ReleaseAll),
        ClientMsg::ViewSize { view_w, view_h } => view_size(view_w, view_h, None)?,
        ClientMsg::ViewSizeOnScreen { view_w, view_h, screen } => view_size(view_w, view_h, super::fit::ViewerScreen::from_viewer(screen))?,
        ClientMsg::RequestKeyframe => Action::RequestKeyframe,
        ClientMsg::SetMode { mode, bitrate_kbps, max_fps } => Action::SetMode { mode, bitrate_kbps, max_fps },
        ClientMsg::Ping { client_time_us } => Action::Pong { client_time_us },
        ClientMsg::ClientHello { .. } => Action::Ignore("ClientHello (again)"),
        ClientMsg::PairConfirm { .. } => Action::Ignore("PairConfirm after auth"),
        ClientMsg::Clipboard(d) => Action::Clipboard(d, crate::protocol::ClipboardPrivacy::Ordinary),
        ClientMsg::ClipboardWithPrivacy(d, p) => Action::Clipboard(d, p),
        ClientMsg::AudioEnable { enabled } => Action::AudioEnable(enabled),
        ClientMsg::ClipboardSwitch { on: on @ (0 | 1) } => Action::ClipboardSwitch(on == 1),
        ClientMsg::ClipboardTakes { formats } => Action::ClipboardTakes(formats),
        ClientMsg::ClipboardSwitch { .. } => Action::Ignore("ClipboardSwitch with an unknown value"),
        ClientMsg::PowerCommand { action } => Action::Power(action),
        ClientMsg::PrivacySwitch { on: on @ (0 | 1) } => Action::Privacy(on == 1),
        ClientMsg::PrivacySwitch { .. } => Action::Ignore("PrivacySwitch with an unknown value"),
        ClientMsg::Sound(m) => Action::Sound(m),
        ClientMsg::File(m) => Action::File(m),
        ClientMsg::AwayServer(m) => Action::AwayServer(m),
        ClientMsg::Folder(m) => Action::Folder(m),
        ClientMsg::FilesHello { .. } => Action::Ignore("FilesHello after the hello"),
        ClientMsg::LatencyEnable { .. } => Action::Ignore("LatencyEnable"),
        ClientMsg::LatencyReport(_) => Action::Ignore("LatencyReport"),
        ClientMsg::SetDisplayPreference { mode } if super::fit::is_pref(mode) => Action::DisplayPreference(mode),
        ClientMsg::SetDisplayPreference { .. } => Action::Ignore("SetDisplayPreference with an unknown value"),
        ClientMsg::SelectDisplay { display_id } => Action::SelectDisplay(display_id),
        ClientMsg::UpdateHost => Action::UpdateHost,
        ClientMsg::Sk(_) => Action::Ignore("security keys (this host offers none, PROTOCOL.md §7.7)"),
        ClientMsg::Touch(contacts) => Action::Input(InputEvent::Touch(contacts)),
        ClientMsg::Pen(p) => Action::Input(InputEvent::Pen(p)),
        ClientMsg::Pad(PadMsg::Caps { .. } | PadMsg::Rumble { .. } | PadMsg::Result { .. }) => Action::Ignore("a controller message that only hosts send"),
        ClientMsg::Pad(m) => Action::Pad(m),
        ClientMsg::Usb(_) => Action::Ignore("USB redirection (this host offers none, PROTOCOL.md §8.6)"),
        ClientMsg::Stream(_) | ClientMsg::OnStream(..) => Action::Ignore("a stream's message (read above)"),
    })
}

fn view_size(w: u16, h: u16, screen: Option<super::fit::ViewerScreen>) -> Result<Action, String> {
    let (w, h) = super::video::clamp_view(w, h).ok_or_else(|| format!("ViewSize {w}x{h}"))?;
    Ok(Action::ViewSize { w, h, screen })
}

/// `dispatch` within a managed session's permissions (docs/ENTERPRISE.md §6.3): what the session
/// doesn't allow — input when `control` is false, clipboard or file data toward the host — is
/// dropped here, whatever the viewer sends. `perms` None = a LAN session (no restrictions).
pub fn dispatch_permitted(pt: &[u8], perms: Option<&crate::cloud::Permissions>) -> Result<Action, String> {
    if let Some(p) = perms {
        if !p.allows(crate::cloud::perms::Flow::FromViewer, pt) {
            use crate::protocol::*;
            return Ok(Action::Ignore(match pt.first().copied() {
                Some(MSG_CLIPBOARD | MSG_CLIPBOARD_SWITCH | MSG_CLIPBOARD_TAKES) => "clipboard (not allowed in this session)",
                Some(MSG_FILE_CAPS..=MSG_FILE_RESUME_AT) => "file transfer (not allowed in this session)",
                Some(MSG_FOLDER_OPEN..=MSG_FILES_HELLO) => "looking through files (not allowed in this session)",
                Some(MSG_SET_DISPLAY_PREFERENCE) => "SetDisplayPreference (view-only session)",
                Some(MSG_POWER_COMMAND | MSG_PRIVACY_SWITCH) => "power commands (view-only session)",
                Some(MSG_PAD_CAPS..=MSG_PAD_RESULT) => "game controllers (view-only session)",
                Some(MSG_UPDATE_HOST) => "UpdateHost (managed session)",
                Some(MSG_AUDIO_ENABLE) => "AudioEnable (no audio in this session)",
                Some(crate::audio::wire::MSG_AUDIO_CODEC) => "AudioCodec (no audio in this session)",
                Some(crate::audio::wire::MSG_MIC_CONFIG..=crate::audio::wire::MSG_MIC_STATE) => "microphone (not allowed in this session)",
                _ => "input (view-only session)",
            }));
        }
    }
    dispatch(pt)
}

/// A shared, thread-safe writer for an authenticated session (record counter shared by video,
/// cursor and Pong).
pub fn sender(stream: &TcpStream, sealer: Sealer) -> std::io::Result<Sender> {
    stream.set_write_timeout(Some(crate::net::WRITE_TIMEOUT))?;
    let w = stream.try_clone()?;
    let closer = stream.try_clone()?;
    Ok(Sender::with_writer(Box::new(w), Some(closer), sealer))
}

/// Reads records from a socket that has a read timeout (so the caller can poll a stop flag)
/// without losing framing: bytes of a partly received length prefix or body are kept across
/// timeouts, and only complete records are decrypted.
pub struct RecordReader {
    buf: Vec<u8>,
    filled: usize,
    /// When the last bytes came, of whatever message, or when it started to wait for the first.
    heard: std::time::Instant,
}

impl Default for RecordReader {
    fn default() -> RecordReader {
        RecordReader { buf: Vec::new(), filled: 0, heard: std::time::Instant::now() }
    }
}

impl RecordReader {
    /// How long nothing at all has come. A message still on its way over a slow line isn't silence.
    pub fn silent_for(&self) -> Duration {
        self.heard.elapsed()
    }

    /// The next record's plaintext; `Ok(None)` when the read timed out (state kept, call again).
    pub fn poll<R: Read>(&mut self, r: &mut R, opener: &mut Opener) -> Result<Option<Vec<u8>>, CryptoError> {
        self.poll_with_proofs(r, opener, crate::identity_proof::ENABLED)
    }

    fn poll_with_proofs(&mut self, r: &mut impl Read, opener: &mut Opener, proofs: bool) -> Result<Option<Vec<u8>>, CryptoError> {
        loop {
            let want = if self.filled < 4 {
                4
            } else {
                let n = u32::from_le_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]]) as usize;
                if !(MIN_RECORD..=MAX_RECORD).contains(&n) {
                    return Err(CryptoError::BadRecordLength(n));
                }
                4 + n
            };
            if want > 4 && self.filled == want {
                self.filled = 0;
                let pt = opener.open(&self.buf[4..want]);
                if self.buf.len() > 1 << 20 {
                    self.buf = Vec::new(); // don't keep a huge buffer after one large record
                }
                let pt = pt?;
                if proofs && pt.first() == Some(&crate::identity_proof::PROOF) {
                    return Err(CryptoError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, "late identity proof")));
                }
                return Ok(Some(pt));
            }
            if self.buf.len() < want {
                self.buf.resize(want, 0);
            }
            match r.read(&mut self.buf[self.filled..want]) {
                Ok(0) => return Err(CryptoError::Io(std::io::ErrorKind::UnexpectedEof.into())),
                Ok(k) => {
                    self.filled += k;
                    self.heard = std::time::Instant::now();
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => return Ok(None),
                Err(e) => return Err(CryptoError::Io(e)),
            }
        }
    }
}

/// One streaming session at a time: a newly authenticated LAN viewer replaces the current LAN
/// session (like the Mac host). `enter` stops the previous session and waits until it has
/// released capture and input.
///
/// A managed (Glide Cloud) session is never replaced and never replaces: the cloud agent
/// reserves the slot when the person at the PC accepts (`reserve_managed`, refused while any
/// session holds it), keeps it through the relay wait and the session (`enter_managed`), and
/// releases it at the end (`release_managed`). Meanwhile LAN viewers are refused (`enter` gives
/// `None`, `managed_busy` is true), so "busy" means the same thing on both paths.
#[derive(Default)]
pub struct SessionSlot {
    /// File transfers that wait for their viewer to come back (§6.9).
    pub kept: crate::files::kept::Kept,
    /// The same for the connections that are only for files (§15.1). Apart, as each sort numbers its own transfers.
    pub files_kept: crate::files::kept::Kept,
    state: Mutex<SlotState>,
    freed: Condvar,
}

#[derive(Default)]
struct SlotState {
    /// The idle host committed to an installer handover. Admit no more sessions.
    retiring: bool,
    current: Option<(u64, Arc<AtomicBool>)>,
    /// `current` is a managed session.
    holder_managed: bool,
    /// A managed session was accepted and owns the slot until `release_managed`.
    reserved: bool,
    /// The last session that a newer one replaced.
    replaced: Option<u64>,
    /// Connections for files only. They take nothing from the one that has the screen.
    files: Vec<FilesSession>,
    /// The newest one of each viewer that waits for an earlier one to leave.
    door: std::collections::HashMap<[u8; 32], u64>,
}

struct FilesSession {
    id: u64,
    viewer: [u8; 32],
    stop: Arc<AtomicBool>,
    replaced: bool,
    /// Why it was ended here, for its viewer.
    ended: Option<&'static str>,
    /// Is a transfer running?
    moving: Box<dyn Fn() -> bool + Send>,
    /// Whose it is, once it shows files.
    name: Option<String>,
}

const ENDED_BY_PERSON: &str = "it was ended on that computer";
const ENDED_BY_MANAGED: &str = "somebody from the organization connected to that computer";

/// Connections for files only, one for each viewer.
const FILES_SESSIONS_MAX: usize = 4;

impl SlotState {
    fn managed_busy(&self) -> bool {
        self.reserved || (self.current.is_some() && self.holder_managed)
    }

    /// No managed session can start: somebody has the screen, or copies files without it. A connection for files
    /// that only is open doesn't count.
    fn taken(&self) -> bool {
        self.current.is_some() || self.reserved || self.files.iter().any(|f| (f.moving)())
    }
}

impl SessionSlot {
    /// Takes the slot for LAN session `id`; returns its stop flag, or `None` while a managed
    /// session holds or has reserved the slot. Stops a LAN session holding the slot and waits
    /// (at most `wait` in all) until it called `leave`. Replacements are serialized: when several
    /// wait at once, each one that finds another (newer) holder stops that one too, so after a
    /// timeout the slot is only ever taken from a session whose stop flag is set.
    pub fn enter(&self, id: u64, wait: Duration) -> Option<Arc<AtomicBool>> {
        let deadline = std::time::Instant::now() + wait;
        let mut g = self.state.lock().unwrap();
        loop {
            if g.retiring || g.managed_busy() {
                return None;
            }
            let Some((old, stop)) = g.current.clone() else { break };
            if !stop.load(Ordering::SeqCst) {
                g.replaced = Some(old); // before it can see that it has to stop
                stop.store(true, Ordering::SeqCst);
                super::log(&format!("session {id} replaces session {old}"));
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                super::log(&format!("session {old} didn't stop in time; session {id} takes over"));
                break;
            }
            g = self.freed.wait_timeout_while(g, deadline - now, |s| s.current.as_ref().is_some_and(|(c, _)| *c == old)).unwrap().0;
        }
        let stop = Arc::new(AtomicBool::new(false));
        g.current = Some((id, stop.clone()));
        g.holder_managed = false;
        Some(stop)
    }

    /// Session `id` had to stop only because a newer one took the slot.
    pub fn was_replaced(&self, id: u64) -> bool {
        let g = self.state.lock().unwrap();
        g.replaced == Some(id) || g.files.iter().any(|f| f.id == id && f.replaced)
    }

    /// A place for connection `id` of `viewer` that is only for files. It ends an earlier one of the same viewer and
    /// waits at most `wait` for that. None: that one is still there, or a newer one is there or waits; there are too many; or a
    /// managed session has this computer.
    pub fn enter_files(&self, id: u64, viewer: [u8; 32], wait: Duration) -> Option<Arc<AtomicBool>> {
        let deadline = std::time::Instant::now() + wait;
        let mut g = self.state.lock().unwrap();
        if g.door.get(&viewer).is_some_and(|newest| *newest > id) {
            return None;
        }
        if g.door.insert(viewer, id).is_some() {
            self.freed.notify_all(); // that one gives up
        }
        // Again after each wait: one viewer never has two places.
        let free = loop {
            if g.door.get(&viewer) != Some(&id) {
                return None;
            }
            let (mut there, mut newer) = (false, false);
            for f in g.files.iter_mut().filter(|f| f.viewer == viewer) {
                if f.id > id {
                    newer = true;
                    break;
                }
                f.replaced |= !f.stop.swap(true, Ordering::SeqCst);
                there = true;
            }
            if newer || !there {
                break !newer;
            }
            // What it had to go on with later is there once it has left.
            let Some(left) = deadline.checked_duration_since(std::time::Instant::now()).filter(|d| !d.is_zero()) else { break false };
            g = self.freed.wait_timeout(g, left).unwrap().0;
        };
        g.door.remove(&viewer);
        if !free {
            return None;
        }
        let stop = Arc::new(AtomicBool::new(false));
        if g.retiring || g.managed_busy() || g.files.len() >= FILES_SESSIONS_MAX {
            return None;
        }
        g.files.push(FilesSession { id, viewer, stop: stop.clone(), replaced: false, ended: None, moving: Box::new(|| false), name: None });
        Some(stop)
    }

    /// Connection `id` shows the files here to `name`.
    pub fn show_files(&self, id: u64, name: &str) {
        if let Some(f) = self.state.lock().unwrap().files.iter_mut().find(|f| f.id == id) {
            f.name = Some(name.into());
        }
    }

    /// How to tell whether connection `id`, which is only for files, is copying some.
    pub fn files_moving(&self, id: u64, moving: Box<dyn Fn() -> bool + Send>) {
        if let Some(f) = self.state.lock().unwrap().files.iter_mut().find(|f| f.id == id) {
            f.moving = moving;
        }
    }

    /// Files are copied on a connection that is only for them.
    pub fn copies_files(&self) -> bool {
        self.state.lock().unwrap().files.iter().any(|f| (f.moving)())
    }

    /// Who has the files here open, without the screen.
    pub fn files_open(&self) -> Vec<(u64, String)> {
        self.state.lock().unwrap().files.iter().filter(|f| !f.stop.load(Ordering::SeqCst)).filter_map(|f| Some((f.id, f.name.clone()?))).collect()
    }

    /// The person here ends connection `id`, which is only for files.
    pub fn end_files(&self, id: u64) {
        if let Some(f) = self.state.lock().unwrap().files.iter_mut().find(|f| f.id == id) {
            f.ended.get_or_insert(ENDED_BY_PERSON); // before it can see that it has to stop
            f.stop.store(true, Ordering::SeqCst);
        }
    }

    /// Why connection `id`, which is only for files, was ended here.
    pub fn was_ended(&self, id: u64) -> Option<&'static str> {
        self.state.lock().unwrap().files.iter().find(|f| f.id == id)?.ended
    }

    /// Somebody has the screen, or a managed session is about to.
    pub fn screen_busy(&self) -> bool {
        let g = self.state.lock().unwrap();
        g.current.is_some() || g.reserved
    }

    /// The cloud agent accepted a managed session: reserve the slot for it. False (nothing
    /// changes) while any session holds the slot, another managed session has it reserved, or files are
    /// copied without the screen. It ends the connections for files that are only open.
    pub fn reserve_managed(&self) -> bool {
        let mut g = self.state.lock().unwrap();
        if g.retiring || g.taken() {
            return false;
        }
        for f in &mut g.files {
            f.ended.get_or_insert(ENDED_BY_MANAGED);
            f.stop.store(true, Ordering::SeqCst);
        }
        g.reserved = true;
        true
    }

    /// The managed session is over (or never started): LAN viewers may connect again.
    pub fn release_managed(&self) {
        self.state.lock().unwrap().reserved = false;
    }

    /// Takes the reserved slot for managed session `id`. `None` if the slot isn't free (it only
    /// is after `reserve_managed`, which LAN sessions respect).
    pub fn enter_managed(&self, id: u64) -> Option<Arc<AtomicBool>> {
        let mut g = self.state.lock().unwrap();
        if g.retiring || g.current.is_some() {
            return None;
        }
        let stop = Arc::new(AtomicBool::new(false));
        g.current = Some((id, stop.clone()));
        g.holder_managed = true;
        Some(stop)
    }

    /// A session holds the slot, a managed session has reserved it, or files are copied without the screen.
    pub fn busy(&self) -> bool {
        self.state.lock().unwrap().taken()
    }

    /// A restart of the host would disturb somebody: one who is connected in any way, or whose transfer waits for them.
    /// `blind`: whoever has the screen gets no picture, and has one again after a restart.
    pub fn in_use(&self, blind: bool) -> bool {
        let g = self.state.lock().unwrap();
        if blind {
            return g.reserved || g.files.iter().any(|f| (f.moving)());
        }
        let here = g.taken() || !g.files.is_empty() || !g.door.is_empty();
        drop(g);
        here || self.kept.any() || self.files_kept.any()
    }

    /// Close admissions before checking holds outside the slot lock. Session
    /// teardown runs before SlotLease::drop calls leave, but a transfer worker
    /// may still be saving a reconnect after the bounded wait in SessionFiles.
    #[cfg(any(windows, test))]
    pub fn retire_if_idle(&self, other_busy: impl FnOnce() -> bool) -> bool {
        {
            let mut g = self.state.lock().unwrap();
            if g.retiring || g.current.is_some() || g.reserved || !g.files.is_empty() || !g.door.is_empty() {
                return false;
            }
            g.retiring = true;
        }
        if self.kept.holds_handover() || self.files_kept.holds_handover() || other_busy() {
            self.state.lock().unwrap().retiring = false;
            return false;
        }
        true
    }

    /// A managed session holds or has reserved the slot: LAN viewers are refused (busy).
    pub fn managed_busy(&self) -> bool {
        self.state.lock().unwrap().managed_busy()
    }

    pub fn leave(&self, id: u64) {
        let mut g = self.state.lock().unwrap();
        if g.current.as_ref().is_some_and(|(c, _)| *c == id) {
            g.current = None;
            g.holder_managed = false;
        }
        g.files.retain(|f| f.id != id);
        self.freed.notify_all();
    }

    /// Stops the current session (if any) without taking the slot, and those for files. No file transfer goes on after
    /// it.
    pub fn stop_current(&self) {
        self.kept.forget(None);
        self.files_kept.forget(None);
        let g = self.state.lock().unwrap();
        for s in g.current.iter().map(|c| &c.1).chain(g.files.iter().map(|f| &f.stop)) {
            s.store(true, Ordering::SeqCst);
        }
    }
}

/// An action's name without its contents, which can say what somebody types.
fn kind_of(a: &Action) -> String {
    format!("{a:?}").chars().take_while(char::is_ascii_alphanumeric).collect()
}

/// `--test-mode`: ServerHello with a placeholder config, then Pong for Ping until the viewer
/// leaves. Never captures the screen or injects input.
pub fn run_test_session(a: Authed, host_name: &str, stop: Arc<AtomicBool>) {
    let Authed { stream, sealer, mut opener, conn_id, grant, .. } = a;
    let perms = grant.map(|g| g.permissions);
    let Ok(tx) = sender(&stream, sealer) else { return };
    if let Some(p) = perms {
        tx.set_filter(crate::cloud::perms::filter(p, crate::cloud::perms::Flow::FromHost));
    }
    // Nobody is asked, so nothing is allowed.
    tx.set_gate(super::gate::Gate::new(|| super::gate::Allows::Nothing));
    let cfg = VideoConfig { width: 640, height: 360, codec: Codec::H264, chroma: 0, color: 0, scale: 1.0 };
    if tx
        .send_plaintext(&HostMsg::ServerHello { version: crate::protocol::PROTOCOL_VERSION, host_name: host_name.into(), config: cfg }.encode())
        .is_err()
    {
        return;
    }
    super::log(&format!("session {conn_id}: TEST MODE: sent ServerHello only"));
    let mut r = &stream;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let mut reader = RecordReader::default();
    let mut ignored = std::collections::HashSet::new();
    while !stop.load(Ordering::SeqCst) {
        let pt = match reader.poll(&mut r, &mut opener) {
            Ok(Some(pt)) => pt,
            Ok(None) => continue,
            Err(e) => {
                super::log(&format!("session {conn_id}: closed: {e}"));
                break;
            }
        };
        match dispatch_permitted(&pt, perms.as_ref()) {
            Ok(Action::Pong { client_time_us }) => {
                let _ = tx.send_plaintext(&HostMsg::Pong { client_time_us, host_time_us: crate::util::now_us() }.encode());
            }
            Ok(a) => {
                let what = kind_of(&a);
                if ignored.insert(what.clone()) {
                    super::log(&format!("session {conn_id}: TEST MODE: ignoring {what}"));
                }
            }
            Err(e) => super::log(&format!("session {conn_id}: dropped message: {e}")),
        }
    }
    tx.shutdown();
    let _ = (&stream).read(&mut [0u8; 1]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{ClientMsg, FileMsg};
    use std::time::Instant;

    fn d(m: ClientMsg) -> Result<Action, String> {
        dispatch(&m.encode())
    }

    #[test]
    fn an_ignored_action_is_named_without_what_was_typed() {
        assert_eq!(kind_of(&d(ClientMsg::Key { hid_usage: 0x04, down: true }).unwrap()), "Input");
        assert_eq!(kind_of(&d(ClientMsg::RequestKeyframe).unwrap()), "RequestKeyframe");
    }

    #[test]
    fn mac_window_matching_is_never_a_pc_display_preference() {
        let doc: serde_json::Value =
            serde_json::from_str(include_str!("../../../docs/display-vectors.json")).unwrap();
        let bytes = |name: &str| crate::util::unhex(doc["window_match"][name].as_str().unwrap());
        for name in ["physical", "virtual", "restore"] {
            assert!(matches!(dispatch(&bytes(name)), Ok(Action::Ignore(_))));
        }
        assert_eq!(
            HostMsg::decode(bytes("matched")).unwrap(),
            HostMsg::Unknown { msg_type: 0x4B }
        );
    }

    #[test]
    fn view_only_session_drops_input_on_the_host() {
        use crate::cloud::{Direction, Permissions};
        let view = Permissions { control: false, clipboard: Direction::Both, files: Direction::Both, audio: true, ..Default::default() };
        let key = ClientMsg::Key { hid_usage: 4, down: true }.encode();
        assert_eq!(dispatch_permitted(&key, Some(&view)), Ok(Action::Ignore("input (view-only session)")));
        for p in [&view, &crate::cloud::Permissions { control: true, ..view }] {
            assert_eq!(dispatch_permitted(&ClientMsg::UpdateHost.encode(), Some(p)), Ok(Action::Ignore("UpdateHost (managed session)")));
        }
        assert_eq!(dispatch_permitted(&ClientMsg::UpdateHost.encode(), None), Ok(Action::UpdateHost));
        assert_eq!(dispatch_permitted(&key, None), Ok(Action::Input(InputEvent::Key { usage: 4, down: true })));
        let full = Permissions { control: true, ..view };
        assert_eq!(dispatch_permitted(&key, Some(&full)), Ok(Action::Input(InputEvent::Key { usage: 4, down: true })));
        // Pings, view size and keyframe requests still work in a view-only session.
        assert_eq!(dispatch_permitted(&ClientMsg::Ping { client_time_us: 7 }.encode(), Some(&view)), Ok(Action::Pong { client_time_us: 7 }));
        assert_eq!(dispatch_permitted(&ClientMsg::RequestKeyframe.encode(), Some(&view)), Ok(Action::RequestKeyframe));
        assert_eq!(dispatch_permitted(&ClientMsg::ReleaseAll.encode(), Some(&view)), Ok(Action::Input(InputEvent::ReleaseAll)));
        // View only (§6.7): the viewer's size still scales the stream, but its display-mode
        // request never reaches the display code. (Nor does the session use the viewer's screen
        // for the display then: `fit` is only there with control.)
        assert_eq!(dispatch_permitted(&ClientMsg::ViewSize { view_w: 1920, view_h: 1080 }.encode(), Some(&view)), Ok(Action::ViewSize { w: 1920, h: 1080, screen: None }));
        let pref = ClientMsg::SetDisplayPreference { mode: 1 }.encode();
        assert_eq!(dispatch_permitted(&pref, Some(&view)), Ok(Action::Ignore("SetDisplayPreference (view-only session)")));
        assert_eq!(dispatch_permitted(&pref, Some(&full)), Ok(Action::DisplayPreference(1)));
        assert!(matches!(dispatch_permitted(&ClientMsg::SetDisplayPreference { mode: 9 }.encode(), None), Ok(Action::Ignore(_))));
        let no_audio = Permissions { audio: false, ..full };
        assert_eq!(dispatch_permitted(&ClientMsg::AudioEnable { enabled: true }.encode(), Some(&no_audio)), Ok(Action::Ignore("AudioEnable (no audio in this session)")));
        // Clipboard / files toward the host are refused before they are even decoded.
        let clip = ClientMsg::Clipboard(crate::protocol::ClipboardData { seq: 1, text: Some("x".into()), ..Default::default() }).encode();
        assert_eq!(dispatch_permitted(&clip, Some(&view)), Ok(Action::Ignore("clipboard (not allowed in this session)")));
        let offer = ClientMsg::File(FileMsg::Offer { id: 1, total_bytes: 0, files: vec![] }).encode();
        let no_files = Permissions { files: Direction::Off, ..full };
        assert_eq!(dispatch_permitted(&offer, Some(&no_files)), Ok(Action::Ignore("file transfer (not allowed in this session)")), "files off");
    }

    #[test]
    fn input_validation() {
        assert_eq!(d(ClientMsg::MouseMove { x: 0.5, y: 2.0 }), Ok(Action::Input(InputEvent::MouseMove { x: 0.5, y: 1.0 })));
        assert_eq!(d(ClientMsg::MouseMove { x: -999.0, y: 0.0 }), Ok(Action::Input(InputEvent::MouseMove { x: 0.0, y: 0.0 })));
        assert!(d(ClientMsg::MouseMove { x: f32::NAN, y: 0.0 }).is_err());
        assert!(d(ClientMsg::MouseMove { x: 0.0, y: f32::INFINITY }).is_err());
        assert!(d(ClientMsg::MouseMove { x: 1000.5, y: 0.0 }).is_err());
        assert_eq!(d(ClientMsg::MouseWheel { dx: 0.0, dy: -3.5 }), Ok(Action::Input(InputEvent::Wheel { dx: 0.0, dy: -3.5, precise: true })));
        assert!(d(ClientMsg::MouseWheel { dx: f32::NEG_INFINITY, dy: 0.0 }).is_err());
        assert!(d(ClientMsg::MouseWheel { dx: 0.0, dy: 10001.0 }).is_err());
        assert_eq!(d(ClientMsg::MouseButton { button: 4, down: true }), Ok(Action::Input(InputEvent::MouseButton { button: 4, down: true })));
        assert!(d(ClientMsg::MouseButton { button: 5, down: true }).is_err());
        assert_eq!(d(ClientMsg::Key { hid_usage: 0x04, down: false }), Ok(Action::Input(InputEvent::Key { usage: 0x04, down: false })));
        assert_eq!(d(ClientMsg::ReleaseAll), Ok(Action::Input(InputEvent::ReleaseAll)));
        assert_eq!(d(ClientMsg::ViewSize { view_w: 1920, view_h: 1080 }), Ok(Action::ViewSize { w: 1920, h: 1080, screen: None }));
        assert_eq!(d(ClientMsg::ViewSize { view_w: 1, view_h: 1 }), Ok(Action::ViewSize { w: 320, h: 200, screen: None }));
        let on = |w, h, scale| d(ClientMsg::ViewSizeOnScreen { view_w: 640, view_h: 360, screen: crate::protocol::ViewerScreen { w, h, scale } });
        let screen = |w, h, scale| Some(crate::host::fit::ViewerScreen { w, h, scale });
        assert_eq!(on(3024, 1964, 200), Ok(Action::ViewSize { w: 640, h: 360, screen: screen(3024, 1964, Some(240)) }));
        assert_eq!(on(3024, 1964, 0), Ok(Action::ViewSize { w: 640, h: 360, screen: screen(3024, 1964, None) }));
        assert_eq!(on(1, 1964, 200), Ok(Action::ViewSize { w: 640, h: 360, screen: None }));
        assert!(d(ClientMsg::ViewSize { view_w: 0, view_h: 1080 }).is_err());
        assert_eq!(d(ClientMsg::RequestKeyframe), Ok(Action::RequestKeyframe));
        assert_eq!(
            d(ClientMsg::SetMode { mode: 0, bitrate_kbps: 5000, max_fps: 30 }),
            Ok(Action::SetMode { mode: 0, bitrate_kbps: 5000, max_fps: 30 })
        );
        assert_eq!(d(ClientMsg::Ping { client_time_us: 77 }), Ok(Action::Pong { client_time_us: 77 }));
        assert_eq!(d(ClientMsg::File(FileMsg::Pull)), Ok(Action::File(FileMsg::Pull)));
        let wheel = |dy, precise| Ok(Action::Input(InputEvent::Wheel { dx: 0.0, dy, precise }));
        assert_eq!(d(ClientMsg::Scroll { flags: 1, dx: 0.0, dy: 1.0 }), wheel(1.0, true));
        assert_eq!(d(ClientMsg::Scroll { flags: 0, dx: 0.0, dy: 0.5 }), wheel(0.5, false));
        assert_eq!(d(ClientMsg::MouseWheel { dx: 0.0, dy: 2.0 }), wheel(2.0, false));
        assert_eq!(d(ClientMsg::MouseWheel { dx: 0.0, dy: 0.25 }), wheel(0.25, true));
        assert!(d(ClientMsg::Scroll { flags: 1, dx: f32::NAN, dy: 0.0 }).is_err());
        assert_eq!(d(ClientMsg::MouseDelta { dx: -5, dy: 3 }), Ok(Action::Input(InputEvent::MouseDelta { dx: -5, dy: 3 })));
        assert_eq!(d(ClientMsg::LockState { locks: 3 }), Ok(Action::Input(InputEvent::Locks(3))));
        assert_eq!(d(ClientMsg::ConsumerKey { usage: 0xCD, down: true }), Ok(Action::Input(InputEvent::Consumer { usage: 0xCD, down: true })));
        assert!(dispatch(&[]).is_err());
        assert!(dispatch(&[0xEE]).is_err(), "unknown type: dropped, not fatal");
        assert!(dispatch(&[0x10, 0, 0]).is_err(), "truncated");
    }

    /// Wire bytes of the messages this host decodes and encodes (§3 reference layouts).
    #[test]
    fn host_direction_wire_bytes() {
        use crate::util::hex;
        // MouseMove {0.25, 0.75} as in docs/test-vectors.json.
        assert_eq!(dispatch(&[0x10, 0, 0, 0x80, 0x3e, 0, 0, 0x40, 0x3f]), Ok(Action::Input(InputEvent::MouseMove { x: 0.25, y: 0.75 })));
        assert_eq!(dispatch(&[0x13, 0x04, 0x00, 0x01]), Ok(Action::Input(InputEvent::Key { usage: 4, down: true })));
        assert_eq!(dispatch(&[0x0a, 0x01]), Ok(Action::Ignore("PairConfirm after auth")));
        assert_eq!(hex(&HostMsg::AuthResult { code: 1 }.encode()), "0801");
        assert_eq!(hex(&HostMsg::Pong { client_time_us: 1, host_time_us: 2 }.encode()), "3101000000000000000200000000000000");
        assert_eq!(hex(&HostMsg::CursorPos { x: 0.5, y: 1.0, visible: true }.encode()), "410000003f0000803f01");
        assert_eq!(hex(&HostMsg::CursorShapeRef { shape_id: 7 }.encode()), "4307000000");
        assert_eq!(
            hex(&HostMsg::CursorShape { shape_id: 1, w: 1, h: 1, hot_x: 0, hot_y: 0, bgra: vec![1, 2, 3, 4] }.encode()),
            "4201000000010001000000000001020304"
        );
        let vf = HostMsg::VideoFrame { frame_id: 2, capture_time_us: 3, flags: 1, rects: None, data: vec![0, 0, 0, 1, 0x65] };
        assert_eq!(hex(&vf.encode()), "40020000000300000000000000010000000165");
    }

    #[test]
    fn handover_never_evicts_a_session_or_admits_one_after_the_check() {
        let slot = SessionSlot::default();
        let screen = slot.enter(1, Duration::ZERO).unwrap();
        assert!(!slot.retire_if_idle(|| false));
        assert!(!screen.load(Ordering::SeqCst));
        slot.leave(1);
        let files = slot.enter_files(2, [1; 32], Duration::ZERO).unwrap();
        assert!(!slot.retire_if_idle(|| false));
        assert!(!files.load(Ordering::SeqCst));
        slot.leave(2);
        assert!(slot.reserve_managed());
        assert!(!slot.retire_if_idle(|| false));
        slot.release_managed();
        assert!(slot.retire_if_idle(|| false));
        assert!(slot.enter(3, Duration::ZERO).is_none());
        assert!(slot.enter_files(4, [1; 32], Duration::ZERO).is_none());
        assert!(!slot.reserve_managed());
        assert!(slot.enter_managed(5).is_none());
    }

    #[test]
    fn handover_reopens_admissions_when_a_hold_appears() {
        let slot = SessionSlot::default();
        assert!(!slot.retire_if_idle(|| {
            assert!(slot.enter(1, Duration::ZERO).is_none());
            assert!(!slot.reserve_managed());
            true
        }));
        assert!(slot.enter(2, Duration::ZERO).is_some());
        let worker = slot.kept.worker();
        slot.leave(2);
        assert!(!slot.retire_if_idle(|| false));
        drop(worker);
        assert!(slot.enter_files(3, [1; 32], Duration::ZERO).is_some());
        let worker = slot.files_kept.worker();
        slot.leave(3);
        assert!(!slot.retire_if_idle(|| false));
        drop(worker);
        assert!(slot.reserve_managed());
        slot.release_managed();
        assert!(slot.retire_if_idle(|| false));
    }

    #[test]
    fn slot_replaces_previous_session() {
        let slot = Arc::new(SessionSlot::default());
        let s1 = slot.enter(1, Duration::from_secs(5)).unwrap();
        let slot2 = slot.clone();
        let s1c = s1.clone();
        let h = std::thread::spawn(move || {
            while !s1c.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(Duration::from_millis(50));
            slot2.leave(1);
        });
        let t = Instant::now();
        let s2 = slot.enter(2, Duration::from_secs(5)).unwrap();
        assert!(s1.load(Ordering::SeqCst));
        assert!(!s2.load(Ordering::SeqCst));
        assert!(t.elapsed() >= Duration::from_millis(40));
        h.join().unwrap();
        slot.leave(1); // stale: no effect
        slot.stop_current();
        assert!(s2.load(Ordering::SeqCst));
        slot.leave(2);
        let s3 = slot.enter(3, Duration::from_millis(10)).unwrap();
        assert!(!s3.load(Ordering::SeqCst));
    }

    /// A managed session is never replaced and never replaces (docs/ENTERPRISE.md §6.7 "busy").
    #[test]
    fn managed_sessions_and_lan_sessions_never_replace_each_other() {
        let slot = SessionSlot::default();
        // A LAN session holds the slot: the managed session can't reserve it.
        let lan = slot.enter(1, Duration::from_millis(10)).unwrap();
        assert!(slot.busy() && !slot.managed_busy());
        assert!(!slot.reserve_managed());
        assert!(slot.enter_managed(2).is_none());
        assert!(!lan.load(Ordering::SeqCst), "the LAN session keeps running");
        slot.leave(1);
        // Reserved (accepted, waiting for the relay): LAN viewers are refused, nothing stops.
        assert!(slot.reserve_managed());
        assert!(!slot.reserve_managed(), "one managed session at a time");
        assert!(slot.busy() && slot.managed_busy());
        assert!(slot.enter(3, Duration::from_millis(10)).is_none());
        let m = slot.enter_managed(4).unwrap();
        // Running: still refused, and the managed session isn't stopped by a LAN login.
        assert!(slot.enter(5, Duration::from_millis(10)).is_none());
        assert!(!m.load(Ordering::SeqCst));
        assert!(slot.busy() && slot.managed_busy());
        // Over: the slot is free again for LAN viewers.
        slot.leave(4);
        assert!(slot.managed_busy(), "until the agent releases the reservation");
        slot.release_managed();
        assert!(!slot.busy() && !slot.managed_busy());
        assert!(slot.enter(6, Duration::from_millis(10)).is_some());
    }

    /// A LAN viewer waiting to replace a LAN session doesn't take the slot from a managed
    /// session that reserved it once the old session left.
    #[test]
    fn waiting_lan_viewer_yields_to_a_reservation() {
        let slot = Arc::new(SessionSlot::default());
        let s1 = slot.enter(1, Duration::from_secs(1)).unwrap();
        let (slot2, s1c) = (slot.clone(), s1.clone());
        let h = std::thread::spawn(move || {
            while !s1c.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
            // Session 1 leaves and, before the waiting viewer wakes, the cloud reserves.
            let mut g = slot2.state.lock().unwrap();
            g.current = None;
            g.reserved = true;
            slot2.freed.notify_all();
        });
        assert!(slot.enter(2, Duration::from_secs(2)).is_none());
        h.join().unwrap();
        assert!(slot.managed_busy());
    }

    /// Two sessions replace the current one at the same time: the slot ends with exactly one
    /// live (not stopped) session, and it is the one holding the slot.
    #[test]
    fn concurrent_replacements_leave_one_live_session() {
        let slot = Arc::new(SessionSlot::default());
        // A session leaves the slot 50 ms after it is told to stop.
        let run = |slot: Arc<SessionSlot>, id: u64, stop: Arc<AtomicBool>| {
            std::thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                std::thread::sleep(Duration::from_millis(50));
                slot.leave(id);
            })
        };
        let s1 = slot.enter(1, Duration::from_secs(1)).unwrap();
        let mut threads = vec![run(slot.clone(), 1, s1)];
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let entering: Vec<_> = [2u64, 3]
            .into_iter()
            .map(|id| {
                let (slot, barrier) = (slot.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    (id, slot.enter(id, Duration::from_millis(600)).unwrap())
                })
            })
            .collect();
        let entered: Vec<(u64, Arc<AtomicBool>)> = entering.into_iter().map(|h| h.join().unwrap()).collect();
        let live: Vec<u64> = entered.iter().filter(|(_, s)| !s.load(Ordering::SeqCst)).map(|(id, _)| *id).collect();
        let current = slot.state.lock().unwrap().current.as_ref().map(|(id, _)| *id);
        assert_eq!(live.len(), 1, "live sessions {live:?}, slot holder {current:?}");
        assert_eq!(current, Some(live[0]));
        for (id, s) in entered {
            threads.push(run(slot.clone(), id, s));
        }
        slot.stop_current();
        for t in threads {
            t.join().unwrap();
        }
        assert!(slot.state.lock().unwrap().current.is_none());
    }

    /// A host that starts again after an update asks this first.
    #[test]
    fn whoever_is_connected_uses_it() {
        let slot = SessionSlot::default();
        assert!(!slot.in_use(false));
        slot.enter(1, Duration::ZERO).unwrap();
        assert!(slot.in_use(false) && !slot.in_use(true), "without a picture there is nothing to disturb");
        slot.leave(1);
        assert!(!slot.in_use(false));
        slot.enter_files(2, [2; 32], Duration::ZERO).unwrap();
        assert!(slot.in_use(false) && !slot.busy(), "files are open, and nothing is copied");
        slot.leave(2);
        assert!(!slot.in_use(false));
        assert!(slot.reserve_managed() && slot.in_use(false) && slot.in_use(true));
        slot.release_managed();
        assert!(!slot.in_use(false));
    }

    /// Connections for files leave the screen alone: one for each viewer, four in all, and all end with a stop.
    #[test]
    fn files_have_places_of_their_own() {
        let (slot, wait, now) = (SessionSlot::default(), Duration::from_secs(5), Duration::ZERO);
        let on = |s: &Arc<AtomicBool>| !s.load(Ordering::SeqCst);
        let screen = slot.enter(1, wait).unwrap();
        let files: Vec<_> = (0..4u8).map(|i| slot.enter_files(10 + i as u64, [i; 32], wait).unwrap()).collect();
        assert!(on(&screen) && files.iter().all(on));
        assert!(slot.enter_files(20, [9; 32], now).is_none(), "a fifth viewer");
        let screen2 = {
            slot.leave(1);
            slot.enter(2, wait).unwrap()
        };
        assert!(on(&screen2) && files.iter().all(on), "a new screen session ends none of them");
        // The same viewer again.
        std::thread::scope(|t| {
            t.spawn(|| {
                while on(&files[0]) {
                    std::thread::yield_now();
                }
                assert!(slot.was_replaced(10));
                slot.leave(10);
            });
            assert!(on(&slot.enter_files(30, [0; 32], wait).unwrap()));
        });
        assert!(files[1..].iter().all(on) && !slot.was_replaced(11) && on(&screen2));
        // One that doesn't leave keeps its place, and the viewer gets no second one.
        assert!(slot.enter_files(31, [0; 32], now).is_none() && slot.enter_files(29, [0; 32], now).is_none());
        // Who shows files is known, and one of them can be ended.
        assert!(slot.files_open().is_empty());
        slot.show_files(11, "Mac");
        slot.show_files(12, "PC");
        assert_eq!(slot.files_open(), [(11, "Mac".to_string()), (12, "PC".to_string())]);
        slot.end_files(11);
        assert!(!on(&files[1]) && on(&files[2]) && on(&screen2));
        assert!(slot.was_ended(11) == Some(ENDED_BY_PERSON) && !slot.was_replaced(11) && slot.was_ended(12).is_none());
        assert_eq!(slot.files_open(), [(12, "PC".to_string())]);
        // A managed session waits for no window that is only open, but for what is copied.
        slot.leave(2);
        let copies = Arc::new(AtomicBool::new(true));
        slot.files_moving(12, Box::new({ let c = copies.clone(); move || c.load(Ordering::SeqCst) }));
        assert!(slot.busy() && slot.copies_files() && !slot.reserve_managed() && on(&files[2]) && on(&files[3]));
        copies.store(false, Ordering::SeqCst);
        assert!(!slot.busy() && !slot.copies_files() && on(&files[2]), "asking ends nothing");
        assert!(slot.reserve_managed() && !on(&files[2]) && !on(&files[3]));
        assert_eq!((slot.was_ended(12), slot.was_ended(11)), (Some(ENDED_BY_MANAGED), Some(ENDED_BY_PERSON)));
        for id in [11, 12, 13, 30] {
            slot.leave(id);
        }
        assert!(slot.enter_files(40, [1; 32], now).is_none());
        slot.release_managed();
        let last = slot.enter_files(41, [1; 32], now).unwrap();
        slot.stop_current();
        assert!(!on(&last) && !slot.was_replaced(41));
    }

    /// One viewer that connects many times at once has one place, and the others can still come in.
    #[test]
    fn a_viewer_never_has_two_places_for_files() {
        let slot = SessionSlot::default();
        let on = |s: &Arc<AtomicBool>| !s.load(Ordering::SeqCst);
        let first = slot.enter_files(1, [1; 32], Duration::ZERO).unwrap();
        let got = Mutex::new(Vec::new());
        std::thread::scope(|t| {
            for id in 2..10 {
                let (slot, got) = (&slot, &got);
                t.spawn(move || {
                    let r = slot.enter_files(id, [1; 32], Duration::from_secs(20));
                    if let Some(stop) = r {
                        got.lock().unwrap().push((id, stop.clone()));
                        while on(&stop) && id != 9 {
                            std::thread::sleep(Duration::from_millis(1));
                        }
                        if id != 9 {
                            slot.leave(id);
                        }
                    }
                });
            }
            // The newest waits, the others gave up for it.
            let until = std::time::Instant::now() + Duration::from_secs(20);
            while slot.state.lock().unwrap().door.get(&[1; 32]) != Some(&9) {
                assert!(std::time::Instant::now() < until);
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(!on(&first) && got.lock().unwrap().is_empty());
            assert!(slot.enter_files(8, [1; 32], Duration::from_secs(20)).is_none(), "an earlier one doesn't wait");
            slot.leave(1);
        });
        assert_eq!(got.lock().unwrap().iter().filter(|(_, s)| on(s)).map(|(id, _)| *id).collect::<Vec<_>>(), [9]);
        assert!(slot.state.lock().unwrap().files.len() == 1 && slot.state.lock().unwrap().door.is_empty());
        assert!(slot.enter_files(20, [2; 32], Duration::ZERO).is_some());
    }

    /// A reader that returns the script's chunks in order (`Err` = that error kind).
    struct Script(std::collections::VecDeque<Result<Vec<u8>, std::io::ErrorKind>>);
    impl Read for Script {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            match self.0.pop_front() {
                None => Ok(0),
                Some(Err(k)) => Err(k.into()),
                Some(Ok(mut c)) => {
                    let n = c.len().min(out.len());
                    out[..n].copy_from_slice(&c[..n]);
                    if n < c.len() {
                        self.0.push_front(Ok(c.split_off(n)));
                    }
                    Ok(n)
                }
            }
        }
    }

    #[test]
    fn streaming_rejects_a_late_proof_only_when_enabled() {
        let key = crate::handshake::random32();
        let mut sealer = Sealer::new(&key);
        let mut proof = vec![0; 2 + crate::mldsa::PUBLIC + crate::mldsa::SIGNATURE];
        proof[0] = crate::identity_proof::PROOF;
        let wire = sealer.seal(&proof);
        let read = |enabled| RecordReader::default().poll_with_proofs(&mut wire.as_slice(), &mut Opener::new(&key), enabled);
        assert_eq!(read(false).unwrap(), Some(proof));
        assert!(matches!(read(true), Err(CryptoError::Io(e)) if e.kind() == std::io::ErrorKind::InvalidData));
    }

    /// Read timeouts in the middle of a length prefix or a body don't lose framing.
    #[test]
    fn record_reader_keeps_framing_across_timeouts() {
        let key = crate::handshake::random32(); // any key: the test is about framing
        let mut sealer = Sealer::new(&key);
        let msgs: Vec<Vec<u8>> = vec![b"one".to_vec(), vec![0xAB; 3000], b"three".to_vec()];
        let wire: Vec<u8> = msgs.iter().flat_map(|m| sealer.seal(m)).collect();
        // 1–3 byte chunks with a timeout (and an EINTR) after every chunk.
        let mut script = std::collections::VecDeque::new();
        let mut i = 0;
        let mut n = 1;
        while i < wire.len() {
            let end = (i + n).min(wire.len());
            script.push_back(Ok(wire[i..end].to_vec()));
            script.push_back(Err(if n == 2 { std::io::ErrorKind::Interrupted } else { std::io::ErrorKind::TimedOut }));
            script.push_back(Err(std::io::ErrorKind::WouldBlock));
            i = end;
            n = n % 3 + 1;
        }
        let mut r = Script(script);
        let mut opener = Opener::new(&key);
        let mut reader = RecordReader::default();
        let mut got = Vec::new();
        let mut timeouts = 0;
        loop {
            match reader.poll(&mut r, &mut opener) {
                Ok(Some(pt)) => got.push(pt),
                Ok(None) => timeouts += 1,
                Err(CryptoError::Io(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
                Err(e) => panic!("{e}"),
            }
        }
        assert_eq!(got, msgs);
        assert!(timeouts > 100);
        // A bad length prefix is an error, not a hang.
        let mut r = Script(vec![Ok(vec![1, 0]), Err(std::io::ErrorKind::TimedOut), Ok(vec![0, 0])].into());
        let mut reader = RecordReader::default();
        assert!(matches!(reader.poll(&mut r, &mut opener), Ok(None)));
        assert!(matches!(reader.poll(&mut r, &mut opener), Err(CryptoError::BadRecordLength(1))));
    }
}
