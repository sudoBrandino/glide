//! KDE: KWin's own screen sharing and input (`zkde_screencast_unstable_v1` over PipeWire and
//! `org_kde_kwin_fake_input`). KWin gives them only to programs whose launcher entry names them
//! (`X-KDE-Wayland-Interfaces` in dev.brandino.glide.desktop).

use super::cast::{Cast, CursorFeed};
use super::gnome::streamed;
use super::bus::Bus;
use super::inject::{Devices, Fingers, KeycodeTyper, OnDisplay, NOTCH};
use crate::pointer::Phase;
use super::wl::{wait, wait_until, Desktop, Output, Setup};
use super::Source;
use crate::host::evdev::{button_to_evdev, hid_to_evdev};
use crate::host::session::OutputInfo;
use crate::linux::replaced;
use std::sync::Arc;
use std::time::Duration;
use wayland_client::globals::{GlobalList, GlobalListContents};
use wayland_client::protocol::{wl_callback, wl_registry, wl_shm};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols_plasma::fake_input::client::org_kde_kwin_fake_input::OrgKdeKwinFakeInput;
use wayland_protocols_plasma::screencast::v1::client::{
    zkde_screencast_stream_unstable_v1::{self, ZkdeScreencastStreamUnstableV1},
    zkde_screencast_unstable_v1::{Pointer, ZkdeScreencastUnstableV1},
};

const START: Duration = Duration::from_secs(5);
/// The first version with keys and absolute positions.
const INPUT_VERSION: u32 = 4;

/// Whether KWin offers what Glide needs. None = this isn't KDE.
pub fn usable(globals: &GlobalList) -> Option<Result<(), String>> {
    let version = |name: &str| globals.contents().with_list(|l| l.iter().find(|g| g.interface == name).map(|g| g.version));
    let (cast, input) = (version(ZkdeScreencastUnstableV1::interface().name), version(OrgKdeKwinFakeInput::interface().name));
    match (cast, input) {
        (Some(_), Some(v)) if v >= INPUT_VERSION => Some(Ok(())),
        (Some(_), Some(_)) => Some(Err("this version of KDE Plasma doesn’t support remote keyboard and mouse control".into())),
        _ if version("org_kde_plasma_shell").or(version("kde_output_order_v1")).is_some() => Some(Err(refused(
            "KDE doesn't let Glide show and control the screen, because its launcher entry isn't installed. Install Glide's package, or copy packaging/linux/dev.brandino.glide.desktop to /usr/share/applications and log in again".into(),
        ))),
        _ => None,
    }
}

/// `why` KDE keeps Glide from the screen. Some versions of KWin know a program by its file, and no longer after an
/// update has replaced that.
fn refused(why: String) -> String {
    if replaced::shuts_out() {
        return "Glide was updated, and KDE shows the screen only to the new version. This host starts again with it in a moment".into();
    }
    why
}

#[derive(Default)]
struct State {
    node: Option<u32>,
    ended: Option<String>,
    /// The desktop has done everything asked of it.
    synced: bool,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<ZkdeScreencastStreamUnstableV1, ()> for State {
    fn event(s: &mut Self, _: &ZkdeScreencastStreamUnstableV1, ev: zkde_screencast_stream_unstable_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use zkde_screencast_stream_unstable_v1::Event;
        match ev {
            Event::Created { node } => s.node = Some(node),
            Event::Failed { error } => s.ended = Some(format!("KDE can't share the screen: {error}")),
            Event::Closed => s.ended = Some("KDE ended the screen sharing".into()),
            _ => {}
        }
    }
}
impl Dispatch<wl_callback::WlCallback, ()> for State {
    fn event(s: &mut Self, _: &wl_callback::WlCallback, _: wl_callback::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        s.synced = true;
    }
}
delegate_noop!(State: ZkdeScreencastUnstableV1);
delegate_noop!(State: ignore OrgKdeKwinFakeInput);

pub struct Capture {
    // Before the stream it comes from.
    cast: Cast,
    q: EventQueue<State>,
    state: State,
    stream: ZkdeScreencastStreamUnstableV1,
    conn: Connection,
    output: Output,
}

impl Capture {
    /// `cursor`: hears of the cursor. None = KWin draws it into the picture.
    pub fn new(display: Option<&str>, cursor: Option<Arc<CursorFeed>>) -> Result<Capture, String> {
        let Setup { conn, globals, output, .. } = Setup::new(display)?;
        let mut q = conn.new_event_queue::<State>();
        let qh = q.handle();
        let manager: ZkdeScreencastUnstableV1 = globals.bind(&qh, 1..=4, ()).map_err(|e| {
            let e = format!("KDE doesn't share the screen with Glide ({e})");
            // Without one more display somebody still has a picture.
            if cursor.is_some() { refused(e) } else { e }
        })?;
        let stream = manager.stream_output(&output.proxy, if cursor.is_some() { Pointer::Metadata } else { Pointer::Embedded } as u32, &qh, ());
        let mut state = State::default();
        wait_until(&mut q, &mut state, START, "screen sharing", |s| s.node.is_some() || s.ended.is_some())?;
        let node = match (state.ended.take(), state.node) {
            (None, Some(n)) => n,
            (e, _) => return Err(e.unwrap_or_default()),
        };
        let cast = Cast::start(node, None, cursor.unwrap_or_default())?;
        Ok(Capture { cast, q, state, stream, conn, output })
    }
}

impl Source for Capture {
    fn name(&self) -> &str {
        &self.output.name
    }

    fn info(&self) -> OutputInfo {
        streamed(&self.output, self.cast.size)
    }

    fn format(&self) -> wl_shm::Format {
        self.cast.format
    }

    fn size(&self) -> (u32, u32) {
        self.cast.size
    }

    fn acquire(&mut self, timeout: Duration) -> Result<Option<u64>, String> {
        wait(&mut self.q, &mut self.state, Duration::ZERO, None)?;
        match self.state.ended.take() {
            Some(e) => Err(e),
            None => self.cast.acquire(timeout),
        }
    }

    fn front(&self) -> Option<(&[u8], usize)> {
        self.cast.front().map(|p| (&p.pixels[..], p.stride()))
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stream.close();
        let _ = self.conn.flush();
    }
}

pub struct Input {
    conn: Connection,
    fake: OrgKdeKwinFakeInput,
    q: EventQueue<State>,
    state: State,
    /// Positions count over all displays, whose arrangement can change.
    desktop: (EventQueue<Desktop>, Desktop),
    display: String,
    fingers: Fingers,
    typer: Option<KeycodeTyper>,
    bus: Option<Bus>,
}

impl Input {
    pub fn new(display: &str) -> Result<Input, String> {
        let (conn, globals, dq, d) = Desktop::open()?;
        let q = conn.new_event_queue::<State>();
        let fake: OrgKdeKwinFakeInput = globals.bind(&q.handle(), INPUT_VERSION..=5, ()).map_err(|e| format!("KDE doesn't take input from Glide ({e})"))?;
        fake.authenticate("Glide".into(), "a paired computer controls this one".into());
        let typer = KeycodeTyper::from_desktop().ok();
        let bus = Bus::session().ok();
        let mut i = Input { conn, fake, q, state: State::default(), desktop: (dq, d), display: display.into(), fingers: Fingers::default(), typer, bus };
        i.flush()?;
        Ok(i)
    }

    /// Active keyboard layout index from KWin's `org.kde.keyboard` D-Bus service (0 if unavailable).
    fn active_layout(&self) -> u32 {
        self.bus
            .as_ref()
            .and_then(|b| b.call::<(u32,)>("org.kde.keyboard", "/Layouts", "org.kde.KeyboardLayouts", "getLayout", ()).ok())
            .map_or(0, |(n,)| n)
    }

    /// The display of that name. The main one goes on on another if it is gone.
    fn output(&self, display: &str) -> Option<Output> {
        let d = &self.desktop.1;
        d.outputs.iter().find(|o| o.name == display && o.is_on()).or_else(|| d.main().filter(|_| display == self.display)).cloned()
    }

    fn point(&self, display: &str, x: f32, y: f32) {
        if let Some(o) = self.output(display) {
            let (x, y) = place(&o, x, y);
            self.fake.pointer_motion_absolute(x, y);
        }
    }
}

const KWIN: &str = "org.kde.KWin";
const DEVICES: &str = "/org/kde/KWin/InputDevice";

/// KDE can tie a pen to a display.
pub fn binds() -> bool {
    Bus::session().is_ok_and(|b| b.get::<Vec<String>>(KWIN, DEVICES, "org.kde.KWin.InputDeviceManager", "devicesSysNames").is_ok())
}

/// Ties the device called `name` to a display. False = KDE doesn't have it yet, or it didn't work.
pub fn bind(name: &str, display: &str) -> bool {
    const DEVICE: &str = "org.kde.KWin.InputDevice";
    let Ok(bus) = Bus::session() else { return false };
    let all: Vec<String> = bus.get(KWIN, DEVICES, "org.kde.KWin.InputDeviceManager", "devicesSysNames").unwrap_or_default();
    let mut paths = all.iter().map(|n| format!("{DEVICES}/{n}"));
    let Some(path) = paths.find(|p| bus.get::<String>(KWIN, p, DEVICE, "name").is_ok_and(|n| n == name)) else { return false };
    bus.set(KWIN, &path, DEVICE, "outputName", display.to_string()).is_ok()
}

/// A place on `o` (0 to 1) as KWin counts: over all displays, in logical pixels.
fn place(o: &Output, x: f32, y: f32) -> (f64, f64) {
    let ((left, top), (w, h)) = (o.logical_pos, o.logical_size());
    // The far edge belongs to the next display. The protocol has 1/256 of a pixel.
    let at = |v: f32, from: i32, size: i32| from as f64 + (v.clamp(0.0, 1.0) as f64 * size as f64).min(size as f64 - 1.0 / 128.0).max(0.0);
    (at(x, left, w), at(y, top, h))
}

impl Devices for Input {
    fn key(&mut self, usage: u16, down: bool) {
        if let Some(code) = hid_to_evdev(usage) {
            if let Some(t) = &mut self.typer {
                t.note_key(code, down);
            }
            self.fake.keyboard_key(code, down as u32);
        }
    }

    fn types_text(&self) -> bool {
        self.typer.is_some()
    }

    fn text(&mut self, text: &str) -> bool {
        let Some(mut typer) = self.typer.take() else { return false };
        let layout = self.active_layout();
        let complete = typer.type_text(text, Some(layout), |code, down| self.fake.keyboard_key(code, down as u32));
        self.typer = Some(typer);
        complete
    }

    fn motion(&mut self, x: f32, y: f32) {
        self.point(&self.display, x, y);
    }

    fn motion_on(&mut self, display: &str, _fresh: bool, x: f32, y: f32) {
        self.point(display, x, y);
    }

    fn button(&mut self, b: u8, down: bool) {
        if let Some(code) = button_to_evdev(b) {
            self.fake.button(code, down as u32);
        }
    }

    /// Notches: up and right are positive on the wire, down and right in Wayland. KWin doesn't tell a
    /// wheel from a touchpad here.
    fn wheel(&mut self, dx: f32, dy: f32) {
        for (axis, notches) in [(0, -dy as f64), (1, dx as f64)].into_iter().filter(|a| a.1 != 0.0) {
            self.fake.axis(axis, notches * NOTCH);
        }
    }

    fn touch(&mut self, frame: &[OnDisplay]) {
        for (display, c) in frame {
            let Some(n) = self.fingers.number(c) else { continue };
            let on = self.output(display).map(|o| place(&o, c.x, c.y));
            let Some((x, y)) = on.or(c.phase.ends().then_some((0.0, 0.0))) else { continue };
            match c.phase {
                Phase::Down => self.fake.touch_down(n, x, y),
                Phase::Moved => self.fake.touch_motion(n, x, y),
                // KWin only cancels all at once.
                Phase::Cancelled if self.fingers.none() => self.fake.touch_cancel(),
                Phase::Up | Phase::Cancelled => self.fake.touch_up(n),
            }
        }
        self.fake.touch_frame();
    }

    fn flush(&mut self) -> Result<(), String> {
        let (q, d) = &mut self.desktop;
        wait(q, d, Duration::ZERO, None)?;
        wait(&mut self.q, &mut self.state, Duration::ZERO, None)
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        // What it hasn't read when the connection closes would be lost: the last releases.
        self.conn.display().sync(&self.q.handle(), ());
        let _ = wait_until(&mut self.q, &mut self.state, Duration::from_millis(500), "end of input", |s| s.synced);
    }
}
