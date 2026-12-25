//! A screen that fits the viewer on Hyprland (`host::fit`): an output without a monitor, of exactly the
//! viewer's size, takes the place of the monitor for the length of a session. Its workspaces move
//! there and come back afterwards; the monitor itself isn't touched. A computer without a monitor gets
//! such an output too.
//!
//! On Omarchy each monitor has ten workspaces of its own, and Super+3 is the third of the monitor in
//! use. There the workspaces also get numbers of the output, so that Super+3 still leads to what it did.
//!
//! Viewers know nothing of it: the display picker shows it under the monitor's name and number
//! (`stands_for`).

use super::hyprland;
use super::uses::{Uses, USES};
use super::wl::{connect, wait};
use crate::host::fit::keeper::{note_remote_input, since_remote_input, used_here, Fitter, Undo};
use crate::host::fit::{Choice, Look, Mode, Setting};
use crate::host::log;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The output's name. The privacy screen knows it too: it leaves this one visible.
pub const OUTPUT: &str = "GLIDE";
/// Hyprland's own output while there is no monitor.
pub const NO_MONITOR: &str = "FALLBACK";
/// What the monitor shows meanwhile. It has a name, not a number, so that no shortcut of the viewer's
/// leads there.
const EMPTY: &str = "Glide";
/// What the output shows before the monitor's workspaces are there, and after they left.
const NEW: &str = "Glide new";
/// As many pixels as 4K: enough for every viewer, and little enough to encode.
const MAX_PIXELS: u32 = 3840 * 2160;
/// As many workspaces each monitor has on Omarchy (default/hypr/monitor-workspaces.lua there).
const BLOCK: i64 = 10;
/// Hyprland makes an output, or changes one, within a few hundredths of a second. A busy computer
/// without a graphics card has needed more than one.
const TAKES: Duration = Duration::from_secs(5);
/// The pictures of the output end within a few hundredths of a second, too.
const ENDS: Duration = Duration::from_secs(2);
/// Input this long without a second's pause is somebody sitting there, not a bump against the desk. A
/// single key counts for a second (`idle::AFTER`).
const SITS_THERE: Duration = Duration::from_millis(1300);
/// The viewer's own input can take this long to arrive on a busy computer.
const ARRIVES: Duration = Duration::from_secs(2);

/// The monitor that `OUTPUT` stands for while it is there.
static STANDS_FOR: Mutex<Option<String>> = Mutex::new(None);

pub fn stands_for() -> Option<String> {
    STANDS_FOR.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn set_stands_for(monitor: Option<&str>) {
    *STANDS_FOR.lock().unwrap_or_else(|e| e.into_inner()) = monitor.map(Into::into);
}

/// Hyprland's answers to `hyprctl` requests. None = no answer.
pub trait Hypr: Send {
    fn ask(&mut self, request: &str) -> Option<String>;
    /// Omarchy's list of which monitor has which workspaces. Its bar reads it too.
    fn blocks(&mut self) -> Option<String>;
}

/// This desktop's.
pub struct Socket;

impl Hypr for Socket {
    fn ask(&mut self, request: &str) -> Option<String> {
        hyprland::ask_for(request, TAKES)
    }

    fn blocks(&mut self) -> Option<String> {
        let state = std::env::var_os("XDG_STATE_HOME").map(Into::into).or_else(|| Some(std::path::PathBuf::from(std::env::var_os("HOME")?).join(".local/state")))?;
        std::fs::read_to_string(state.join("omarchy/monitors/workspaces")).ok()
    }
}

/// The first and the last of a monitor's workspaces in `Hypr::blocks`: lines of block, connector and
/// monitor, with tabs between them.
fn block_of(list: &str, output: &str) -> Option<(i64, i64)> {
    let n = list.lines().find_map(|l| {
        let mut f = l.split('\t');
        let n = f.next()?.parse::<i64>().ok()?;
        (f.next()? == output).then_some(n)
    })?;
    (0..10_000).contains(&n).then_some((n * BLOCK + 1, n * BLOCK + BLOCK))
}

/// Tells how long ago this computer's input devices were used, the viewer's included.
type Idle = Box<dyn Fn() -> Option<Duration> + Send>;

pub struct Hyprland<H: Hypr> {
    hypr: H,
    idle: Idle,
    /// Its configuration can be changed while it runs. None = not asked yet.
    able: Option<bool>,
    /// Since when somebody at this computer has been using it.
    since: Option<Instant>,
    /// The monitor that the last output stood for.
    last: Option<String>,
    /// Who takes pictures of the output.
    uses: &'static Uses,
}

impl Hyprland<Socket> {
    /// None on another desktop.
    pub fn here() -> Option<Hyprland<Socket>> {
        hyprland::is_here().then(|| Hyprland::new(Socket, Box::new(watch_input())))
    }
}

/// What `undo` needs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Kept {
    /// None = there was none.
    monitor: Option<String>,
    /// The monitor that had the focus.
    focused: Option<String>,
    to: Option<Setting>,
}

fn kept(v: &Value) -> Option<Kept> {
    serde_json::from_value(v.clone()).ok()
}

#[derive(Debug, Clone, PartialEq)]
struct Monitor {
    name: String,
    /// What stays the same after unplugging it.
    id: String,
    setting: Setting,
    /// Turned by a quarter: its mode's width is the picture's height.
    turned: bool,
    /// Its workspace, as Hyprland's commands take it.
    active: Option<String>,
    focused: bool,
    mirror: bool,
}

/// A workspace the way Hyprland's commands take it: its number, or its name. None = one of the
/// special ones that lie over the others.
fn workspace(v: &Value) -> Option<String> {
    let name = v["name"].as_str()?;
    if name.is_empty() || name.starts_with("special") || v["type"] == "special" {
        return None;
    }
    Some(match v["id"].as_i64().filter(|id| *id > 0) {
        Some(id) => id.to_string(),
        None => format!("name:{name}"),
    })
}

fn monitors(json: &str) -> Option<Vec<Monitor>> {
    let all: Value = serde_json::from_str(json).ok()?;
    let one = |m: &Value| {
        let n = |k: &str| m[k].as_f64().filter(|v| *v > 0.0);
        let text = |k: &str| m[k].as_str().unwrap_or_default();
        let id = [text("make"), text("model"), text("serial")].join(" ");
        Some(Monitor {
            name: m["name"].as_str()?.into(),
            id: if id.trim().is_empty() { text("name").into() } else { id },
            setting: Setting {
                mode: Mode { w: n("width")? as u32, h: n("height")? as u32, mhz: (n("refreshRate").unwrap_or(0.0) * 1000.0).round() as u32 },
                scale: (n("scale").unwrap_or(1.0) * 120.0).round() as u32,
            },
            turned: m["transform"].as_u64().unwrap_or(0) % 2 == 1,
            active: workspace(&m["activeWorkspace"]),
            focused: m["focused"] == true,
            mirror: m["mirrorOf"].as_str().is_some_and(|o| o != "none" && !o.is_empty()),
        })
    };
    Some(all.as_array()?.iter().filter_map(one).collect())
}

/// `s` as a Lua string that means exactly that, whatever is in it.
fn lua(s: &str) -> String {
    let mut out = String::from("\"");
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b" :_-.@".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("\\{b:03}"));
        }
    }
    out + "\""
}

impl<H: Hypr> Hyprland<H> {
    pub fn new(hypr: H, idle: Idle) -> Hyprland<H> {
        Hyprland { hypr, idle, able: None, since: None, last: None, uses: &USES }
    }

    /// Asks for something that is answered with "ok".
    fn tell(&mut self, request: &str) -> Result<(), String> {
        match self.hypr.ask(request) {
            Some(a) if a.trim_start().starts_with("ok") => Ok(()),
            Some(a) => Err(format!("Hyprland: {}", a.lines().next().unwrap_or("no answer"))),
            None => Err("Hyprland doesn't answer".into()),
        }
    }

    fn monitors(&mut self) -> Option<Vec<Monitor>> {
        let mut all = monitors(&self.hypr.ask("j/monitors")?)?;
        all.retain(|m| m.name != NO_MONITOR);
        Some(all)
    }

    fn monitor(&mut self, name: &str) -> Option<Monitor> {
        self.monitors()?.into_iter().find(|m| m.name == name)
    }

    /// The monitor that `device` is or stands for. The session may still name the output just after it went away.
    fn real(&self, device: Option<&str>, all: &[Monitor]) -> Option<String> {
        match device {
            Some(OUTPUT) if all.iter().any(|m| m.name == OUTPUT) => stands_for(),
            Some(OUTPUT) => self.last.clone(),
            d => d.map(Into::into),
        }
    }

    /// It has to be Hyprland 0.55 or newer with its Lua configuration: others have no way to set up an
    /// output while they run that would be the same everywhere.
    fn able(&mut self) -> bool {
        if self.able.is_none() {
            // Does nothing; others answer that they don't know it.
            let answer = self.hypr.ask("eval local _ = 0");
            self.able = answer.as_ref().map(|a| a.trim_start().starts_with("ok"));
            if self.able == Some(false) {
                log("the screen can't be fitted to viewers here: that takes Hyprland with its Lua configuration");
            }
        }
        self.able == Some(true)
    }

    /// Hyprland takes what Glide does with its displays for input. If nobody was here before `f`, that
    /// was nobody either.
    fn unnoticed<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let nobody = !(self.idle)().is_some_and(|i| used_here(i, since_remote_input()));
        // Behind a privacy screen, that would be somebody who takes the computer back.
        let busy = super::curtain::busy();
        let r = f(self);
        drop(busy);
        if nobody {
            note_remote_input();
        }
        r
    }

    fn focus_monitor(&mut self, name: &str) -> Result<(), String> {
        self.tell(&format!("dispatch hl.dsp.focus({{ monitor = {} }})", lua(name)))
    }

    /// `monitor` shows `workspace`, which is made there if there is none. In one request: the mouse gives the focus
    /// back to the monitor it's on as soon as it moves, and the workspace would come up there.
    fn show(&mut self, monitor: &str, workspace: &str) -> Result<(), String> {
        self.tell(&format!("eval hl.dispatch(hl.dsp.focus({{ monitor = {} }})) hl.dispatch(hl.dsp.focus({{ workspace = {} }}))", lua(monitor), lua(workspace)))
    }

    /// The first workspaces of two monitors on Omarchy.
    fn first_ones(&mut self, from: &str, to: &str) -> Option<(i64, i64)> {
        for _ in 0..20 {
            let list = self.hypr.blocks()?;
            let from = block_of(&list, from)?;
            if let Some(to) = block_of(&list, to) {
                return Some((from.0, to.0));
            }
            // It's about to write down the new output.
            std::thread::sleep(Duration::from_millis(50));
        }
        None
    }

    /// Everything on `from` moves to `to`, which then shows what `from` showed.
    fn move_all(&mut self, from: &Monitor, to: &str) -> Result<(), String> {
        let all: Value = serde_json::from_str(&self.hypr.ask("j/workspaces").ok_or("Hyprland doesn't answer")?).map_err(|e| e.to_string())?;
        let ours = [format!("name:{EMPTY}"), format!("name:{NEW}")];
        let list: Vec<String> =
            all.as_array().into_iter().flatten().filter(|w| w["monitor"] == from.name.as_str()).filter(|w| w["windows"] != 0).filter_map(workspace).filter(|w| !ours.contains(w)).collect();
        let mut taken: Vec<i64> = all.as_array().into_iter().flatten().filter_map(|w| w["id"].as_i64()).collect();
        let first = self.first_ones(&from.name, to);
        // The number that workspace has on `to`.
        let number = |w: &str| {
            let (from, to) = first?;
            let n = w.parse::<i64>().ok()?.checked_sub(from).filter(|n| (0..BLOCK).contains(n))?;
            Some((to, to + n))
        };
        // Nobody stays with an empty one of ours when there is something to see.
        let mut shown = from.active.clone().filter(|w| !ours.contains(w)).or_else(|| list.first().cloned());
        // The active one last: until then the others don't come up one after the other.
        let (active, others): (Vec<_>, Vec<_>) = list.into_iter().partition(|w| from.active.as_ref() == Some(w));
        if from.name == OUTPUT {
            // Else an empty one that is shown stays there, and Hyprland fills the place of one that leaves
            // with the lowest free number, which one of them needs. The monitor shows `EMPTY` by now.
            self.show(OUTPUT, &ours[1])?;
        }
        for w in others.iter().chain(&active) {
            if let Err(e) = self.tell(&format!("dispatch hl.dsp.workspace.move({{ workspace = {}, monitor = {} }})", lua(w), lua(to))) {
                log(&format!("workspace {w} didn't move to {to}: {e}"));
                continue;
            }
            let Some((first, same)) = number(w) else { continue };
            // Its own place, or else any that is free.
            let Some(n) = [same].into_iter().chain(first..first + BLOCK).find(|n| !taken.contains(n)) else { continue };
            match self.tell(&format!("dispatch hl.dsp.workspace.change_id({{ workspace = {}, id = {n} }})", lua(w))) {
                Ok(()) => {
                    taken.push(n);
                    if shown.as_ref() == Some(w) {
                        shown = Some(n.to_string());
                    }
                }
                Err(e) => log(&format!("workspace {w} keeps its number: {e}")),
            }
        }
        let Some(w) = shown else { return self.focus_monitor(to) };
        // An empty one doesn't move: this makes it again.
        let w = if active.is_empty() { number(&w).map_or(w, |n| n.1.to_string()) } else { w };
        self.show(to, &w)
    }

    /// Every workspace with its monitor.
    fn places(&mut self) -> Result<Vec<(String, String)>, String> {
        let all: Value = serde_json::from_str(&self.hypr.ask("j/workspaces").ok_or("Hyprland doesn't answer")?).map_err(|e| e.to_string())?;
        Ok(all.as_array().into_iter().flatten().filter_map(|w| Some((workspace(w)?, w["monitor"].as_str()?.to_string()))).collect())
    }

    /// Hyprland remembers what was on an output when it went away, and brings that to the next one of the
    /// same name, from any monitor. `shown` and `places` are from before the output came.
    fn send_back(&mut self, shown: &[Monitor], places: &[(String, String)]) -> Result<(), String> {
        for (w, _) in self.places()?.into_iter().filter(|w| w.1 == OUTPUT) {
            if let Some((_, from)) = places.iter().find(|p| p.0 == w) {
                self.tell(&format!("dispatch hl.dsp.workspace.move({{ workspace = {}, monitor = {} }})", lua(&w), lua(from)))?;
            }
        }
        // Also when Omarchy has brought it back by now: the monitor then shows another one.
        let now = self.monitors().ok_or("Hyprland doesn't answer")?;
        for m in shown {
            if let (Some(w), true) = (&m.active, now.iter().any(|n| n.name == m.name && n.active != m.active)) {
                self.show(&m.name, w)?;
            }
        }
        Ok(())
    }

    /// The monitor shows an empty workspace, and what was on it is on the output.
    fn take(&mut self, monitor: &str) -> Result<(), String> {
        let from = self.monitor(monitor).ok_or("the monitor is gone")?;
        self.show(monitor, &format!("name:{EMPTY}"))?;
        self.move_all(&from, OUTPUT)
    }

    fn rule(&mut self, to: &Setting) -> Result<(), String> {
        let (mode, scale) = (format!("{}x{}@{}", to.mode.w, to.mode.h, to.mode.mhz / 1000), format!("{:.6}", to.scale as f64 / 120.0));
        self.tell(&format!("eval hl.monitor({{ output = {}, mode = {}, position = \"auto-right\", scale = {} }})", lua(OUTPUT), lua(&mode), lua(&scale)))
    }

    /// The output is there, as large as wanted.
    fn is(&mut self, to: &Setting) -> bool {
        self.monitor(OUTPUT).is_some_and(|m| m.setting.mode.same_size(&to.mode) && m.setting.scale.abs_diff(to.scale) <= 1)
    }

    fn wait_for(&mut self, to: &Setting) -> Result<(), String> {
        let end = Instant::now() + TAKES;
        while !self.is(to) {
            if Instant::now() >= end {
                return Err("Hyprland made no output of that size".into());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    fn fit(&mut self, v: &mut Value, to: &Setting) -> Result<(), String> {
        let mut k = kept(v).ok_or("what there was can't be read")?;
        k.to = Some(*to);
        *v = serde_json::to_value(&k).map_err(|e| e.to_string())?;
        self.rule(to)?;
        if self.monitor(OUTPUT).is_some() {
            return self.wait_for(to);
        }
        set_stands_for(k.monitor.as_deref());
        let (shown, places) = (self.monitors().ok_or("Hyprland doesn't answer")?, self.places()?);
        self.tell(&format!("output create headless {OUTPUT}"))?;
        self.wait_for(to)?;
        self.send_back(&shown, &places)?;
        match &k.monitor {
            Some(m) => {
                // Omarchy gives it one with a number, which is needed for those that come.
                self.show(OUTPUT, &format!("name:{NEW}"))?;
                self.take(m)
            }
            None => self.focus_monitor(OUTPUT),
        }
    }

    fn put_back(&mut self, v: &mut Value) -> Undo {
        let Some(k) = kept(v) else { return Undo::Done };
        let Some(all) = self.monitors() else { return Undo::Later("Hyprland doesn't answer".into()) };
        if let Some(out) = all.iter().find(|m| m.name == OUTPUT) {
            // Without the monitor, Hyprland takes another one, or keeps them until there is one.
            if let Some(m) = k.monitor.as_ref().filter(|m| all.iter().any(|a| a.name == **m)) {
                let back = self.move_all(out, m).and_then(|_| match k.focused.as_ref().filter(|f| *f != m && !out.focused) {
                    Some(f) => self.focus_monitor(f),
                    None => Ok(()),
                });
                if let Err(e) = back {
                    log(&format!("not everything is back on the monitor: {e}"));
                }
            }
            // Until it is gone, no new ones begin.
            let _going = match self.uses.end(ENDS) {
                Ok(g) => g,
                Err(e) => return Undo::Later(e),
            };
            // Hyprland reads what comes from all programs in turns. With this answer, it has had what was asked
            // before those pictures ended.
            if self.hypr.ask("j/monitors").is_none() {
                return Undo::Later("Hyprland doesn't answer".into());
            }
            if let Err(e) = self.tell(&format!("output remove {OUTPUT}")) {
                return Undo::Later(e);
            }
        }
        set_stands_for(None);
        self.last = k.monitor;
        Undo::Done
    }
}

impl<H: Hypr> Fitter for Hyprland<H> {
    fn flashes(&self) -> bool {
        false
    }

    fn look(&mut self, device: Option<&str>) -> Option<Look> {
        if !self.able() {
            return None;
        }
        let all = self.monitors()?;
        let device = self.real(device, &all);
        let choice = Choice::Any { max_pixels: MAX_PIXELS };
        let Some(device) = device else { return Some(Look { id: String::new(), now: None, choice }) };
        let m = all.into_iter().find(|m| m.name == device && !m.mirror)?;
        let mut now = m.setting;
        if m.turned {
            (now.mode.w, now.mode.h) = (now.mode.h, now.mode.w);
        }
        Some(Look { id: m.id, now: Some(now), choice })
    }

    fn save(&mut self, device: Option<&str>, _: &Look) -> Result<Value, String> {
        let all = self.monitors().ok_or("Hyprland doesn't answer")?;
        let monitor = self.real(device, &all);
        let focused = all.into_iter().find(|m| m.focused).map(|m| m.name);
        let k = Kept { monitor, focused, to: None };
        serde_json::to_value(k).map_err(|e| e.to_string())
    }

    fn switch(&mut self, v: &mut Value, to: &Setting) -> Result<(), String> {
        self.unnoticed(|h| h.fit(v, to))
    }

    fn undo(&mut self, v: &mut Value) -> Undo {
        self.unnoticed(|h| h.put_back(v))
    }

    fn hold(&mut self, v: &mut Value) {
        let Some(Kept { monitor, to: Some(to), .. }) = kept(v) else { return };
        if self.monitor(OUTPUT).is_none() {
            return;
        }
        let mut r = Ok(());
        // Reading its configuration again (a new theme does that) makes Hyprland forget what it was told.
        if !self.is(&to) {
            let _busy = super::curtain::busy();
            log("Hyprland changed the viewer's screen; setting it up again");
            r = self.rule(&to).and_then(|_| self.wait_for(&to));
        }
        // Rules that tie workspaces to the monitor took one there.
        if let (true, Some(m)) = (r.is_ok(), monitor) {
            if self.monitor(&m).and_then(|m| m.active).is_some_and(|w| w != format!("name:{EMPTY}")) {
                let _busy = super::curtain::busy();
                log("a workspace went to the monitor; bringing it to the viewer's screen");
                r = self.take(&m);
            }
        }
        if let Err(e) = r {
            log(&format!("the viewer's screen couldn't be set up again: {e}"));
        }
    }

    fn ours(&mut self, _: &Value) -> bool {
        self.monitor(OUTPUT).is_some()
    }

    fn adopt(&mut self, v: &Value) {
        set_stands_for(kept(v).and_then(|k| k.monitor).as_deref());
    }

    fn ready(&mut self) -> bool {
        let Some(a) = self.hypr.ask("j/locked") else { return false };
        !serde_json::from_str::<Value>(&a).is_ok_and(|v| v["locked"] == true)
    }

    fn later(&mut self) -> bool {
        super::curtain::listens_soon()
    }

    fn full_screen(&mut self) -> bool {
        let Some(shown) = self.monitors() else { return false };
        let shown: Vec<_> = shown.into_iter().filter(|m| m.name != OUTPUT).filter_map(|m| m.active).collect();
        let Some(clients) = self.hypr.ask("j/clients").and_then(|a| serde_json::from_str::<Value>(&a).ok()) else { return false };
        // 1 = maximized, 2 = full screen.
        clients.as_array().into_iter().flatten().any(|c| c["fullscreen"].as_u64().unwrap_or(0) & 2 != 0 && workspace(&c["workspace"]).is_some_and(|w| shown.contains(&w)))
    }

    fn somebody_here(&mut self, remote: Option<Duration>) -> bool {
        (self.idle)().is_some_and(|i| used_here(i, remote))
    }

    fn wanted_back(&mut self, remote: Option<Duration>) -> bool {
        // Without a monitor nobody can sit in front of it.
        let now = stands_for().is_some() && (self.idle)().is_some_and(|i| i.is_zero() && remote.is_none_or(|r| r > ARRIVES));
        if !now {
            self.since = None;
        }
        now && self.since.get_or_insert_with(Instant::now).elapsed() >= SITS_THERE
    }
}

mod idle {
    //! When this computer's input was last used, from the desktop (`ext-idle-notify-v1`).

    use super::*;
    use wayland_client::globals::{registry_queue_init, GlobalListContents};
    use wayland_client::protocol::{wl_registry, wl_seat};
    use wayland_client::{delegate_noop, Connection, Dispatch, QueueHandle};
    use wayland_protocols::ext::idle_notify::v1::client::{
        ext_idle_notification_v1::{Event, ExtIdleNotificationV1},
        ext_idle_notifier_v1::ExtIdleNotifierV1,
    };

    /// The desktop says so after this long without input.
    const AFTER: Duration = Duration::from_secs(1);

    #[derive(Clone, Copy)]
    enum Used {
        /// The desktop hasn't said.
        Unknown,
        Now,
        /// Last at.
        At(Instant),
    }

    struct Watch(Arc<Mutex<Used>>);

    impl Watch {
        fn set(&self, u: Used) {
            *self.0.lock().unwrap_or_else(|e| e.into_inner()) = u;
        }
    }

    impl Dispatch<ExtIdleNotificationV1, ()> for Watch {
        fn event(s: &mut Self, _: &ExtIdleNotificationV1, ev: Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            match ev {
                Event::Idled => s.set(Used::At(Instant::now().checked_sub(AFTER).unwrap_or_else(Instant::now))),
                Event::Resumed => s.set(Used::Now),
                _ => {}
            }
        }
    }

    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Watch {
        fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
    }

    delegate_noop!(Watch: ignore wl_seat::WlSeat);
    delegate_noop!(Watch: ExtIdleNotifierV1);

    /// Until the desktop is gone.
    fn listen(w: &mut Watch) -> Result<(), String> {
        let conn = connect()?;
        let (globals, mut q) = registry_queue_init::<Watch>(&conn).map_err(|e| e.to_string())?;
        let qh = q.handle();
        let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=7, ()).map_err(|e| e.to_string())?;
        let idle: ExtIdleNotifierV1 = globals.bind(&qh, 1..=2, ()).map_err(|e| e.to_string())?;
        // The second version doesn't mind a film that keeps the screen awake.
        let after = AFTER.as_millis() as u32;
        let _n = if wayland_client::Proxy::version(&idle) >= 2 { idle.get_input_idle_notification(after, &seat, &qh, ()) } else { idle.get_idle_notification(after, &seat, &qh, ()) };
        // Nothing is known about the time before: it counts as used just now.
        w.set(Used::Now);
        loop {
            wait(&mut q, w, Duration::from_secs(3600), None)?;
        }
    }

    pub fn watch_input() -> impl Fn() -> Option<Duration> + Send {
        let used = Arc::new(Mutex::new(Used::Unknown));
        let mut w = Watch(used.clone());
        std::thread::spawn(move || loop {
            // It ends with the desktop, or because that has no such protocol.
            let _ = listen(&mut w);
            w.set(Used::Unknown);
            std::thread::sleep(Duration::from_secs(30));
        });
        move || match *used.lock().unwrap_or_else(|e| e.into_inner()) {
            Used::Unknown => None,
            Used::Now => Some(Duration::ZERO),
            Used::At(t) => Some(t.elapsed()),
        }
    }
}

use idle::watch_input;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Out {
        name: String,
        mode: (u32, u32, u32),
        scale: f64,
        active: String,
    }

    /// As much of Hyprland as a screen that fits needs.
    struct State {
        outputs: Vec<Out>,
        /// Name, output, windows.
        workspaces: Vec<(String, String, u32)>,
        focused: String,
        rule: Option<((u32, u32, u32), f64)>,
        full_screen: Option<String>,
        lua: bool,
        idle: Option<Duration>,
        blocks: Option<String>,
        locked: bool,
        /// What was on the output when it went away.
        remembered: Vec<String>,
        /// The monitor with the mouse, which moves all the time.
        mouse: Option<String>,
    }

    #[derive(Clone)]
    struct Fake(Arc<Mutex<State>>);

    impl Fake {
        /// Two monitors; workspaces 1, 2 (shown) and a named one on the first, 5 on the second.
        fn new() -> Fake {
            let out = |name: &str, active: &str| Out { name: name.into(), mode: (3840, 2160, 144), scale: 1.5, active: active.into() };
            let ws = |n: &str, o: &str| (n.to_string(), o.to_string(), 2);
            Fake(Arc::new(Mutex::new(State {
                outputs: vec![out("DP-1", "2"), out("DP-2", "5")],
                workspaces: vec![ws("1", "DP-1"), ws("2", "DP-1"), ws("name:my \"mail\"", "DP-1"), ws("5", "DP-2"), ws("special:pad", "DP-1")],
                focused: "DP-1".into(),
                rule: None,
                full_screen: None,
                lua: true,
                idle: Some(Duration::from_secs(600)),
                blocks: None,
                locked: false,
                remembered: vec![],
                mouse: None,
            })))
        }

        fn s(&self) -> std::sync::MutexGuard<'_, State> {
            self.0.lock().unwrap()
        }

        fn fitter(&self) -> Hyprland<Fake> {
            let me = self.clone();
            Hyprland::new(self.clone(), Box::new(move || me.s().idle))
        }

        /// Outputs with their size and workspaces, the shown one marked.
        fn seen(&self) -> Vec<String> {
            let s = self.s();
            let list = |o: &Out| {
                let mut w: Vec<_> = s.workspaces.iter().filter(|w| w.1 == o.name).map(|w| format!("{}{}", if w.0 == o.active { "*" } else { "" }, w.0)).collect();
                w.sort();
                format!("{}{} {}x{}: {}", if s.focused == o.name { ">" } else { "" }, o.name, o.mode.0, o.mode.1, w.join(", "))
            };
            s.outputs.iter().map(list).collect()
        }
    }

    impl State {
        /// Workspaces without windows end when nothing shows them.
        fn sweep(&mut self) {
            let shown: Vec<_> = self.outputs.iter().map(|o| o.active.clone()).collect();
            self.workspaces.retain(|w| w.2 > 0 || shown.contains(&w.0));
        }

        /// The lowest number that isn't taken.
        fn fresh(&mut self, output: &str) -> String {
            let n = (1..).map(|n: u32| n.to_string()).find(|n| self.workspaces.iter().all(|w| w.0 != *n)).unwrap();
            self.workspaces.push((n.clone(), output.into(), 0));
            n
        }

        fn show(&mut self, workspace: &str) {
            if !self.workspaces.iter().any(|w| w.0 == workspace) {
                self.workspaces.push((workspace.into(), self.focused.clone(), 0));
            }
            let on = self.workspaces.iter().find(|w| w.0 == workspace).unwrap().1.clone();
            self.outputs.iter_mut().find(|o| o.name == on).unwrap().active = workspace.into();
            self.focused = on;
            self.sweep();
        }

        fn go(&mut self, workspace: &str, to: &str) -> bool {
            let Some(n) = self.workspaces.iter().position(|w| w.0 == workspace) else { return false };
            let from = std::mem::replace(&mut self.workspaces[n].1, to.into());
            if self.outputs.iter().any(|o| o.name == from && o.active == workspace) {
                let next = self.workspaces.iter().find(|w| w.1 == from && !w.0.starts_with("special")).map(|w| w.0.clone());
                let next = next.unwrap_or_else(|| self.fresh(&from));
                self.outputs.iter_mut().find(|o| o.name == from).unwrap().active = next;
            }
            self.sweep();
            true
        }

        fn apply_rule(&mut self) {
            let (mode, scale) = self.rule.unwrap_or(((1920, 1080, 60), 1.0));
            if let Some(o) = self.outputs.iter_mut().find(|o| o.name == OUTPUT) {
                (o.mode, o.scale) = (mode, scale);
            }
        }

        /// What a workspace is in Hyprland's answers.
        fn json(name: &str) -> Value {
            match name.parse::<u32>() {
                Ok(id) => json!({ "id": id, "type": "numbered", "name": name }),
                Err(_) if name.starts_with("special") => json!({ "id": -99, "type": "special", "name": name }),
                Err(_) => json!({ "id": -1337, "type": "named", "name": name.trim_start_matches("name:") }),
            }
        }

        fn answer(&mut self, request: &str) -> Option<String> {
            // The Lua strings in it.
            let mut args: Vec<Vec<u8>> = vec![];
            let mut chars = request.bytes();
            while chars.by_ref().any(|b| b == b'"') {
                let mut s = vec![];
                while let Some(b) = chars.next().filter(|b| *b != b'"') {
                    s.push(if b == b'\\' { chars.by_ref().take(3).fold(0, |n, d| n * 10 + (d - b'0')) } else { b });
                }
                args.push(s);
            }
            let args: Vec<String> = args.into_iter().map(|a| String::from_utf8(a).unwrap()).collect();
            let args: Vec<&str> = args.iter().map(|a| a.as_str()).collect();
            let ok = || Some("ok".to_string());
            match request.split(['(', '{']).next().unwrap().trim() {
                "eval local _ = 0" => Some(if self.lua { "ok" } else { "eval is only supported with the lua config manager" }.into()),
                "j/locked" => Some(json!({ "locked": self.locked }).to_string()),
                "j/monitors" => Some(
                    json!(self
                        .outputs
                        .iter()
                        .map(|o| json!({
                            "name": o.name, "make": "Dell", "model": "U", "serial": o.name, "width": o.mode.0, "height": o.mode.1, "refreshRate": o.mode.2, "scale": o.scale,
                            "transform": 0, "mirrorOf": "none", "focused": self.focused == o.name, "activeWorkspace": State::json(&o.active),
                        }))
                        .collect::<Vec<_>>())
                    .to_string(),
                ),
                "j/workspaces" => {
                    let one = |w: &(String, String, u32)| {
                        let mut v = State::json(&w.0);
                        (v["monitor"], v["windows"]) = (json!(w.1), json!(w.2));
                        v
                    };
                    Some(json!(self.workspaces.iter().map(one).collect::<Vec<_>>()).to_string())
                }
                "j/clients" => Some(json!(self.full_screen.iter().map(|w| json!({ "fullscreen": 2, "workspace": State::json(w) })).collect::<Vec<_>>()).to_string()),
                "eval hl.monitor" => {
                    let ["GLIDE", mode, "auto-right", scale] = args[..] else { panic!("{request}") };
                    let n: Vec<u32> = mode.split(['x', '@']).map(|n| n.parse().unwrap()).collect();
                    self.rule = Some(((n[0], n[1], n[2]), scale.parse().unwrap()));
                    self.apply_rule();
                    ok()
                }
                "output create headless GLIDE" => {
                    let active = match &self.blocks {
                        // Omarchy: the first of its own.
                        Some(_) => {
                            self.workspaces.push(("31".into(), OUTPUT.into(), 0));
                            "31".into()
                        }
                        None => self.fresh(OUTPUT),
                    };
                    self.outputs.push(Out { name: OUTPUT.into(), mode: (0, 0, 0), scale: 1.0, active });
                    self.apply_rule();
                    for w in std::mem::take(&mut self.remembered) {
                        self.go(&w, OUTPUT);
                    }
                    if self.focused.is_empty() {
                        self.focused = OUTPUT.into();
                    }
                    ok()
                }
                "output remove GLIDE" => {
                    let n = self.outputs.iter().position(|o| o.name == OUTPUT).unwrap();
                    self.outputs.remove(n);
                    let backup = self.outputs.first().map_or("?".into(), |o| o.name.clone());
                    self.workspaces.iter_mut().filter(|w| w.1 == OUTPUT).for_each(|w| w.1 = backup.clone());
                    if self.focused == OUTPUT {
                        self.focused = backup;
                    }
                    self.sweep();
                    ok()
                }
                "dispatch hl.dsp.focus" => {
                    assert!(request.contains("monitor ="), "{request}");
                    self.focused = args[0].into();
                    ok()
                }
                "eval hl.dispatch" => {
                    self.focused = args[0].into();
                    self.show(args[1]);
                    ok()
                }
                "dispatch hl.dsp.workspace.move" => Some(if self.go(args[0], args[1]) { "ok" } else { "error: no such workspace" }.into()),
                "dispatch hl.dsp.workspace.change_id" => {
                    let new = request.split("id = ").nth(1).unwrap().trim_end_matches([' ', '}', ')']).to_string();
                    if self.workspaces.iter().any(|w| w.0 == new) {
                        return Some("error: ID is taken".into());
                    }
                    self.workspaces.iter_mut().find(|w| w.0 == args[0]).unwrap().0 = new.clone();
                    self.outputs.iter_mut().filter(|o| o.active == args[0]).for_each(|o| o.active = new.clone());
                    ok()
                }
                _ => panic!("{request}"),
            }
        }
    }

    impl Hypr for Fake {
        fn ask(&mut self, request: &str) -> Option<String> {
            let mut s = self.s();
            if let Some(m) = s.mouse.clone() {
                s.focused = m;
            }
            s.answer(request)
        }
        fn blocks(&mut self) -> Option<String> {
            self.s().blocks.clone()
        }
    }

    const LAPTOP: Setting = Setting { mode: Mode { w: 2560, h: 1600, mhz: 60_000 }, scale: 160 };

    /// `STANDS_FOR` is one for the whole process.
    fn alone() -> std::sync::MutexGuard<'static, ()> {
        static ONE: Mutex<()> = Mutex::new(());
        let g = ONE.lock().unwrap_or_else(|e| e.into_inner());
        set_stands_for(None);
        g
    }

    fn fit(f: &mut Hyprland<Fake>, device: Option<&str>) -> Value {
        let look = f.look(device).unwrap();
        let mut kept = f.save(device, &look).unwrap();
        f.switch(&mut kept, &LAPTOP).unwrap();
        kept
    }

    #[test]
    fn the_desktop_moves_and_comes_back() {
        let _g = alone();
        let hypr = Fake::new();
        let mut f = hypr.fitter();
        let before = hypr.seen();
        let look = f.look(Some("DP-1")).unwrap();
        assert_eq!(look.now, Some(Setting { mode: Mode { w: 3840, h: 2160, mhz: 144_000 }, scale: 180 }));
        let mut kept = fit(&mut f, Some("DP-1"));
        assert_eq!(hypr.seen(), ["DP-1 3840x2160: *name:Glide, special:pad", "DP-2 3840x2160: *5", ">GLIDE 2560x1600: *2, 1, name:my \"mail\""]);
        assert_eq!((stands_for().as_deref(), f.look(Some(OUTPUT)).unwrap()), (Some("DP-1"), look));
        // The viewer opens another workspace and stays there; its screen changes.
        hypr.s().show("7");
        hypr.s().workspaces.iter_mut().find(|w| w.0 == "7").unwrap().2 = 1;
        f.switch(&mut kept, &Setting { scale: 120, ..LAPTOP }).unwrap();
        assert!(f.ours(&kept));
        assert_eq!(hypr.seen()[2], ">GLIDE 2560x1600: *7, 1, 2, name:my \"mail\"");
        assert_eq!(f.undo(&mut kept), Undo::Done);
        assert_eq!(hypr.seen(), [">DP-1 3840x2160: *7, 1, 2, name:my \"mail\", special:pad", &before[1]]);
        assert_eq!(stands_for(), None);
    }

    #[test]
    fn the_other_monitor_keeps_the_focus_it_had() {
        let _g = alone();
        let hypr = Fake::new();
        let mut f = hypr.fitter();
        let before = hypr.seen();
        let mut kept = fit(&mut f, Some("DP-1"));
        assert_eq!(f.undo(&mut kept), Undo::Done);
        assert_eq!(hypr.seen(), before);
        hypr.s().show("5");
        let before = hypr.seen();
        let mut kept = fit(&mut f, Some("DP-1"));
        hypr.s().show("5");
        assert_eq!(f.undo(&mut kept), Undo::Done);
        assert_eq!(hypr.seen(), before);
    }

    #[test]
    fn an_empty_workspace_stays_the_one_that_is_shown() {
        let _g = alone();
        let hypr = Fake::new();
        let mut f = hypr.fitter();
        hypr.s().show("9");
        let before = hypr.seen();
        let mut kept = fit(&mut f, Some("DP-1"));
        assert_eq!(hypr.seen()[2], ">GLIDE 2560x1600: *9, 1, 2, name:my \"mail\"");
        assert_eq!((f.undo(&mut kept), hypr.seen()), (Undo::Done, before));
    }

    #[test]
    fn on_omarchy_the_workspaces_keep_their_place_on_the_monitor() {
        let _g = alone();
        let hypr = Fake::new();
        hypr.s().blocks = Some("0\tDP-1\tDell U 1\n1\tDP-2\tDell U 2\n2\t\tBeamer\n3\tGLIDE\tGLIDE\n".into());
        let mut f = hypr.fitter();
        let before = hypr.seen();
        let mut kept = fit(&mut f, Some("DP-1"));
        assert_eq!(hypr.seen()[2], ">GLIDE 2560x1600: *32, 31, name:my \"mail\"");
        // The viewer opens its ninth. Meanwhile the monitor got a new second one.
        hypr.s().show("39");
        hypr.s().workspaces.iter_mut().find(|w| w.0 == "39").unwrap().2 = 1;
        hypr.s().workspaces.push(("2".into(), "DP-1".into(), 1));
        assert_eq!(f.undo(&mut kept), Undo::Done);
        assert_eq!(hypr.seen()[0], ">DP-1 3840x2160: *9, 1, 2, 3, name:my \"mail\", special:pad");
        assert_eq!(hypr.seen()[1], before[1]);
        // One that is shown and empty.
        hypr.s().show("7");
        let before = hypr.seen();
        let mut kept = fit(&mut f, Some("DP-1"));
        assert!(hypr.seen()[2].contains(": *37, "), "{:?}", hypr.seen());
        assert_eq!((f.undo(&mut kept), hypr.seen()), (Undo::Done, before));
        // Not its list, or a broken one: the numbers stay.
        assert_eq!([block_of("x\n0\n\n-1\tDP-1\ta\n", "DP-1"), block_of("99999999\tDP-1\ta", "DP-1"), block_of("2\tDP-1", "DP-1")], [None, None, Some((21, 30))]);
    }

    #[test]
    fn again_right_after_it_came_back_it_is_the_same_monitor() {
        let _g = alone();
        let hypr = Fake::new();
        let mut f = hypr.fitter();
        let (before, look) = (hypr.seen(), f.look(Some("DP-1")));
        let mut kept = fit(&mut f, Some("DP-1"));
        let fitted = hypr.seen();
        assert_eq!(f.undo(&mut kept), Undo::Done);
        // The session hasn't looked at the displays since.
        assert_eq!(f.look(Some(OUTPUT)), look);
        let mut kept = fit(&mut f, Some(OUTPUT));
        assert_eq!((hypr.seen(), stands_for().as_deref()), (fitted, Some("DP-1")));
        assert_eq!((f.undo(&mut kept), hypr.seen()), (Undo::Done, before));
    }

    /// Hyprland gives the focus to the monitor with the mouse, whenever that moves.
    #[test]
    fn a_moving_mouse_changes_nothing() {
        let _g = alone();
        for on in ["DP-1", "DP-2"] {
            let hypr = Fake::new();
            let mut f = hypr.fitter();
            let shown = || hypr.seen().iter().map(|o| o.trim_start_matches('>').to_string()).collect::<Vec<_>>();
            let before = shown();
            hypr.s().mouse = Some(on.into());
            let mut kept = fit(&mut f, Some("DP-1"));
            assert_eq!(shown(), ["DP-1 3840x2160: *name:Glide, special:pad", "DP-2 3840x2160: *5", "GLIDE 2560x1600: *2, 1, name:my \"mail\""], "{on}");
            assert_eq!((f.undo(&mut kept), shown()), (Undo::Done, before), "{on}");
        }
    }

    #[test]
    fn nobody_is_left_with_an_empty_workspace_of_ours() {
        let _g = alone();
        let hypr = Fake::new();
        let mut f = hypr.fitter();
        let mut kept = fit(&mut f, Some("DP-1"));
        hypr.s().focused = OUTPUT.into();
        hypr.s().show(&format!("name:{NEW}"));
        assert_eq!(f.undo(&mut kept), Undo::Done);
        assert_eq!(hypr.seen()[0], ">DP-1 3840x2160: *1, 2, name:my \"mail\", special:pad");
    }

    #[test]
    fn what_hyprland_brings_to_the_output_by_itself_goes_back() {
        let _g = alone();
        let hypr = Fake::new();
        let mut f = hypr.fitter();
        let before = hypr.seen();
        // Both are shown.
        hypr.s().remembered = vec!["2".into(), "5".into()];
        let mut kept = fit(&mut f, Some("DP-1"));
        assert_eq!(hypr.seen(), ["DP-1 3840x2160: *name:Glide, special:pad", "DP-2 3840x2160: *5", ">GLIDE 2560x1600: *2, 1, name:my \"mail\""]);
        assert_eq!((f.undo(&mut kept), hypr.seen()), (Undo::Done, before));
    }

    #[test]
    fn a_workspace_tied_to_the_monitor_comes_along() {
        let _g = alone();
        let hypr = Fake::new();
        let mut f = hypr.fitter();
        let mut kept = fit(&mut f, Some("DP-1"));
        {
            let mut s = hypr.s();
            s.workspaces.push(("6".into(), "DP-1".into(), 1));
            s.show("6");
        }
        f.hold(&mut kept);
        assert_eq!(hypr.seen(), ["DP-1 3840x2160: *name:Glide, special:pad", "DP-2 3840x2160: *5", ">GLIDE 2560x1600: *6, 1, 2, name:my \"mail\""]);
    }

    #[test]
    fn a_computer_without_a_monitor_gets_a_screen() {
        let _g = alone();
        let hypr = Fake::new();
        (hypr.s().outputs, hypr.s().workspaces, hypr.s().focused) = Default::default();
        let mut f = hypr.fitter();
        assert_eq!(f.look(None).unwrap().now, None);
        let mut kept = fit(&mut f, None);
        assert_eq!(hypr.seen(), [">GLIDE 2560x1600: *1"]);
        assert_eq!((stands_for(), f.look(Some(OUTPUT)).unwrap().now), (None, None));
        hypr.s().idle = Some(Duration::ZERO);
        assert!(!f.wanted_back(None), "nobody sits in front of nothing");
        assert_eq!(f.undo(&mut kept), Undo::Done);
        assert!(hypr.seen().is_empty());
    }

    #[test]
    fn after_a_crash_or_without_the_monitor_it_still_ends() {
        let _g = alone();
        let hypr = Fake::new();
        let before = hypr.seen();
        let mut kept = fit(&mut hypr.fitter(), Some("DP-1"));
        set_stands_for(None);
        let mut f = hypr.fitter();
        f.adopt(&kept);
        assert_eq!(stands_for().as_deref(), Some("DP-1"));
        assert_eq!((f.undo(&mut kept), hypr.seen()), (Undo::Done, before));
        // Hyprland itself started again: there is nothing to end.
        assert_eq!(f.undo(&mut kept), Undo::Done);
        // The monitor was unplugged.
        let mut kept = fit(&mut f, Some("DP-1"));
        hypr.s().outputs.remove(0);
        hypr.s().workspaces.retain(|w| w.1 != "DP-1");
        assert_eq!(f.undo(&mut kept), Undo::Done);
        assert_eq!(hypr.seen(), [">DP-2 3840x2160: *5, 1, 2, name:my \"mail\""]);
    }

    /// Hyprland 0.57 crashes when it is asked for a picture of a display that is gone.
    #[test]
    fn it_stays_until_the_pictures_of_it_end() {
        static USES: Uses = Uses::new();
        let _g = alone();
        let hypr = Fake::new();
        let mut f = hypr.fitter();
        f.uses = &USES;
        let before = hypr.seen();
        let mut kept = fit(&mut f, Some("DP-1"));
        let mine = USES.begin(Some(OUTPUT), || ()).unwrap();
        assert!(matches!(f.undo(&mut kept), Undo::Later(_)));
        assert_eq!(hypr.seen()[0], before[0].replacen("DP-1", ">DP-1", 1).replacen(">>", ">", 1), "whoever sits there has everything back already");
        assert_eq!((hypr.seen().len(), stands_for().as_deref()), (3, Some("DP-1")));
        let there = hypr.clone();
        let ends = std::thread::spawn(move || {
            while !mine.as_ref().unwrap().over() {
                std::thread::sleep(Duration::from_millis(1));
            }
            std::thread::sleep(Duration::from_millis(50));
            assert_eq!(there.seen().len(), 3);
        });
        assert_eq!(f.undo(&mut kept), Undo::Done);
        ends.join().unwrap();
        assert_eq!((hypr.seen(), stands_for()), (before, None));
        assert!(USES.begin(Some(OUTPUT), || ()).is_ok());
    }

    #[test]
    fn a_new_theme_doesnt_change_it() {
        let _g = alone();
        let hypr = Fake::new();
        let mut f = hypr.fitter();
        let mut kept = fit(&mut f, Some("DP-1"));
        let during = hypr.seen();
        // Hyprland reads its configuration again: Glide's rule is gone, and one of the user's takes
        // the workspaces to the monitor.
        {
            let mut s = hypr.s();
            s.rule = None;
            s.apply_rule();
            for w in ["1", "2"] {
                s.go(w, "DP-1");
            }
            s.show("2");
        }
        assert_ne!(hypr.seen(), during);
        f.hold(&mut kept);
        assert_eq!(hypr.seen(), during);
        // Ended by hand: it stays so.
        hypr.s().answer("output remove GLIDE");
        f.hold(&mut kept);
        assert!(!f.ours(&kept));
    }

    #[test]
    fn whoever_sits_down_gets_the_monitor_back() {
        let _g = alone();
        let hypr = Fake::new();
        let mut f = hypr.fitter();
        fit(&mut f, Some("DP-1"));
        let s = Duration::from_secs;
        for (idle, remote, here, back) in [
            (Some(s(600)), None, false, false),
            (Some(s(30)), None, true, false),
            (Some(s(0)), None, true, true),
            // That was the viewer.
            (Some(s(0)), Some(s(0)), false, false),
            (Some(s(30)), Some(s(30)), false, false),
            // That wasn't.
            (Some(s(0)), Some(s(20)), true, true),
            (None, None, false, false),
        ] {
            hypr.s().idle = idle;
            assert!(!f.wanted_back(remote), "one key isn't enough");
            f.since = f.since.and_then(|t| t.checked_sub(SITS_THERE));
            assert_eq!((f.somebody_here(remote), f.wanted_back(remote)), (here, back), "{idle:?} {remote:?}");
        }
        // A pause: from the start.
        hypr.s().idle = Some(s(0));
        f.wanted_back(None);
        hypr.s().idle = Some(s(1));
        f.wanted_back(None);
        assert_eq!(f.since, None);
    }

    #[test]
    fn nothing_happens_while_it_is_locked() {
        let _g = alone();
        let hypr = Fake::new();
        let mut f = hypr.fitter();
        assert!(f.ready());
        hypr.s().locked = true;
        assert!(!f.ready());
    }

    #[test]
    fn full_screen_counts_where_it_can_be_seen() {
        let _g = alone();
        let hypr = Fake::new();
        let mut f = hypr.fitter();
        for (workspace, want) in [(None, false), (Some("2"), true), (Some("1"), false)] {
            hypr.s().full_screen = workspace.map(Into::into);
            assert_eq!(f.full_screen(), want, "{workspace:?}");
        }
    }

    #[test]
    fn older_configurations_are_left_alone() {
        let _g = alone();
        let hypr = Fake::new();
        hypr.s().lua = false;
        assert_eq!(hypr.fitter().look(Some("DP-1")), None);
    }

    #[test]
    fn names_cant_become_commands() {
        assert_eq!(lua("name:a b-1"), "\"name:a b-1\"");
        assert_eq!(lua("\" })\\\nä"), "\"\\034 \\125\\041\\092\\010\\195\\164\"");
    }
}
