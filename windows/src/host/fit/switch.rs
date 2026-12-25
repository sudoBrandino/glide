//! `Fitter` for a computer whose monitors change their mode (Windows). What to put back, and what to
//! leave because somebody changed it in the meantime, is decided here; `Desk` only does it.

use super::keeper::{used_here, Fitter, Undo};
use super::{Choice, Look, Mode, Setting};
use crate::host::log;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

/// Every scale a monitor can have, in 120ths: 100 to 500 %. Which of them there are depends on the mode.
pub const SCALES: [u32; 12] = [120, 150, 180, 210, 240, 270, 300, 360, 420, 480, 540, 600];

/// A connected monitor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Monitor {
    /// The same after unplugging it and after a restart.
    pub id: String,
    /// What the system calls the display it shows now.
    pub device: String,
    pub mode: Mode,
    /// Its place on the desktop.
    pub at: (i32, i32),
    /// In 120ths.
    pub scale: u32,
    pub hdr: bool,
}

/// A program's window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Window {
    /// The handle, and the process it belongs to: handles are used again.
    pub handle: u64,
    pub pid: u32,
    /// Left, top, right, bottom, as it is now.
    pub rect: [i32; 4],
    /// Minimized, maximized or neither, and its place when it's neither, as the system keeps them.
    pub show: u32,
    pub normal: [i32; 4],
}

/// The system's display functions. `device` as in `Monitor`.
pub trait Desk: Send {
    fn monitors(&mut self) -> Vec<Monitor>;
    fn modes(&mut self, device: &str) -> Vec<Mode>;
    /// The scales the monitor can have in its current mode.
    fn scales(&mut self, device: &str) -> Vec<u32>;
    /// For now only: after a restart the monitor has its own mode again.
    fn set_mode(&mut self, device: &str, mode: &Mode) -> Result<(), String>;
    /// The mode the system has saved for the monitor.
    fn own_mode(&mut self, device: &str) -> Result<(), String>;
    fn set_scale(&mut self, device: &str, scale: u32) -> Result<(), String>;
    fn set_hdr(&mut self, device: &str, on: bool) -> Result<(), String>;
    /// All monitors with their modes and places, for `arrange`.
    fn arrangement(&mut self) -> Value;
    fn arrange(&mut self, a: &Value) -> Result<(), String>;
    /// Without those that can't be moved and Glide's own.
    fn windows(&mut self) -> Vec<Window>;
    /// Gives it the place, and whether it's minimized or maximized, from `w`.
    fn place(&mut self, w: &Window);
    /// How long nobody has used keyboard or mouse, the viewer included.
    fn idle(&mut self) -> Duration;
    fn full_screen(&mut self) -> bool;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Kept {
    /// Before anything changed.
    monitor: Monitor,
    monitors: Vec<Monitor>,
    arrangement: Value,
    windows: Vec<Window>,
    /// What Glide set; the scale as the system took it.
    to: Setting,
    /// Some time after the switch: what differs from this later was changed by somebody else.
    after: Vec<Monitor>,
    moved: Vec<Window>,
}

fn kept(v: &Value) -> Option<Kept> {
    serde_json::from_value(v.clone()).ok()
}

fn put(v: &mut Value, k: &Kept) {
    if let Ok(new) = serde_json::to_value(k) {
        *v = new;
    }
}

pub struct Switch<D: Desk>(pub D);

impl<D: Desk> Switch<D> {
    fn find(&mut self, id: &str) -> Option<Monitor> {
        self.0.monitors().into_iter().find(|m| m.id == id)
    }
}

/// The monitors without `id` are the same ones, with the same modes in the same places.
fn others_same(id: &str, a: &[Monitor], b: &[Monitor]) -> bool {
    let list = |m: &[Monitor]| {
        let mut v: Vec<_> = m.iter().filter(|m| m.id != id).map(|m| (m.id.clone(), (m.mode.w, m.mode.h), m.at)).collect();
        v.sort();
        v
    };
    list(a) == list(b)
}

impl<D: Desk> Fitter for Switch<D> {
    fn flashes(&self) -> bool {
        true
    }

    fn look(&mut self, device: Option<&str>) -> Option<Look> {
        let device = device?;
        let m = self.0.monitors().into_iter().find(|m| m.device.eq_ignore_ascii_case(device))?;
        let modes = self.0.modes(device);
        // Another mode can have others than this one: `switch` takes the closest.
        let scales = if self.0.scales(device).is_empty() { vec![] } else { SCALES.to_vec() };
        Some(Look { id: m.id, now: Some(Setting { mode: m.mode, scale: m.scale }), choice: Choice::Of { modes, scales } })
    }

    fn save(&mut self, _: Option<&str>, look: &Look) -> Result<Value, String> {
        let monitors = self.0.monitors();
        let monitor = monitors.iter().find(|m| m.id == look.id).ok_or("the monitor is gone")?.clone();
        let to = Setting { mode: monitor.mode, scale: monitor.scale };
        let k = Kept { monitors, arrangement: self.0.arrangement(), windows: self.0.windows(), to, after: vec![], moved: vec![], monitor };
        serde_json::to_value(k).map_err(|e| e.to_string())
    }

    fn switch(&mut self, v: &mut Value, to: &Setting) -> Result<(), String> {
        let mut k = kept(v).ok_or("what was written down can't be read")?;
        let now = self.find(&k.monitor.id).ok_or("the monitor is gone")?;
        // First, so that `undo` knows whatever happens next.
        k.to = *to;
        (k.after, k.moved) = (vec![], vec![]);
        put(v, &k);
        if !now.mode.same(&to.mode) {
            self.0.set_mode(&now.device, &to.mode)?;
        }
        let now = self.find(&k.monitor.id).ok_or("the monitor is gone")?;
        let scale = self.0.scales(&now.device).into_iter().min_by_key(|s| s.abs_diff(to.scale)).unwrap_or(now.scale);
        if now.scale != scale {
            // The picture fits all the same.
            if let Err(e) = self.0.set_scale(&now.device, scale) {
                log(&format!("the display's scale stays: {e}"));
            }
        }
        let now = self.find(&k.monitor.id).ok_or("the monitor is gone")?;
        k.to.scale = now.scale;
        put(v, &k);
        if now.mode.same_size(&to.mode) {
            Ok(())
        } else {
            Err(format!("the monitor didn't take the mode (it has {}x{})", now.mode.w, now.mode.h))
        }
    }

    fn settled(&mut self, v: &mut Value) {
        if let Some(mut k) = kept(v) {
            (k.after, k.moved) = (self.0.monitors(), self.0.windows());
            put(v, &k);
        }
    }

    fn ours(&mut self, v: &Value) -> bool {
        // A monitor that isn't there wasn't changed by hand.
        kept(v).is_none_or(|k| self.find(&k.monitor.id).is_none_or(|m| m.mode.same_size(&k.to.mode)))
    }

    fn undo(&mut self, v: &mut Value) -> Undo {
        let Some(mut k) = kept(v) else {
            log("what was written down about the display can't be read; leaving it as it is");
            return Undo::Done;
        };
        let monitors = self.0.monitors();
        if monitors.is_empty() {
            return Undo::Later("no monitor can be seen".into());
        }
        let Some(now) = monitors.iter().find(|m| m.id == k.monitor.id).cloned() else { return Undo::Missing };
        let windows = self.0.windows();
        let (before, id) = (k.monitor.clone(), k.monitor.id.clone());
        let after = k.after.iter().find(|m| m.id == id).cloned();
        let (mode_ours, scale_ours) = (now.mode.same_size(&k.to.mode), now.scale == k.to.scale);
        let mut arranged = false;
        if mode_ours && !now.mode.same(&before.mode) {
            // Everything as it was, if only Glide changed something; else only this monitor's mode.
            let untouched = !k.after.is_empty() && others_same(&id, &monitors, &k.after) && others_same_ids(&monitors, &k.monitors);
            arranged = untouched && self.0.arrange(&k.arrangement).inspect_err(|e| log(&format!("the arrangement of the monitors couldn't be put back in one go: {e}"))).is_ok();
            if !arranged {
                let r = self.0.set_mode(&now.device, &before.mode).or_else(|_| self.0.own_mode(&now.device));
                if let Err(e) = r {
                    return Undo::Later(e);
                }
            }
            match self.find(&id) {
                Some(m) if m.mode.same_size(&before.mode) => {}
                // Its own mode is another one by now.
                Some(m) if !arranged && !m.mode.same_size(&k.to.mode) => {}
                Some(_) => return Undo::Later("the monitor kept its mode".into()),
                None => return Undo::Missing,
            }
            // Should the rest not work now, only the rest is left to do.
            k.to.mode = before.mode;
            put(v, &k);
        } else if mode_ours {
            arranged = true;
        }
        let Some(m) = self.find(&id) else { return Undo::Missing };
        if scale_ours && m.scale != before.scale {
            if let Err(e) = self.0.set_scale(&m.device, before.scale) {
                return Undo::Later(e);
            }
        }
        if after.is_some_and(|a| a.hdr != before.hdr && a.hdr == now.hdr) && m.hdr != before.hdr {
            if let Err(e) = self.0.set_hdr(&m.device, before.hdr) {
                log(&format!("the monitor's HDR couldn't be put back: {e}"));
            }
        }
        if arranged {
            for w in &k.windows {
                let same = |x: &&Window| (x.handle, x.pid) == (w.handle, w.pid);
                let (Some(then), Some(now)) = (k.moved.iter().find(same), windows.iter().find(same)) else { continue };
                // What the user moved, minimized or maximized since stays.
                if (then.rect, then.show) == (now.rect, now.show) {
                    self.0.place(w);
                }
            }
        }
        Undo::Done
    }

    fn full_screen(&mut self) -> bool {
        self.0.full_screen()
    }

    fn somebody_here(&mut self, remote: Option<Duration>) -> bool {
        used_here(self.0.idle(), remote)
    }
}

fn others_same_ids(a: &[Monitor], b: &[Monitor]) -> bool {
    let ids = |m: &[Monitor]| {
        let mut v: Vec<_> = m.iter().map(|m| m.id.clone()).collect();
        v.sort();
        v
    };
    ids(a) == ids(b)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::host::fit::tests::mode;
    use std::sync::{Arc, Mutex, MutexGuard};

    /// A PC that exists only here. Monitors stand next to each other, and move when one gets
    /// another size, as Windows does it; windows are pushed into what is left of their monitor.
    #[derive(Default)]
    pub struct Pc {
        pub monitors: Vec<Monitor>,
        pub windows: Vec<Window>,
        /// The mode each monitor has without Glide (the registry).
        pub own: Vec<(String, Mode)>,
        pub refuses_mode: bool,
        pub refuses_scale: bool,
        /// Everything fails, as on the secure desktop.
        pub denied: bool,
        pub game: bool,
        pub idle: Duration,
        /// How often a monitor got another mode.
        pub flashes: u32,
    }

    #[derive(Clone, Default)]
    pub struct Fake(pub Arc<Mutex<Pc>>);

    impl Pc {
        fn layout(&mut self) {
            let mut x = 0;
            for m in &mut self.monitors {
                m.at.0 = x;
                x += m.mode.w as i32;
            }
            for w in &mut self.windows {
                w.rect = [w.normal[0].min(x - 100), w.normal[1], w.normal[2].min(x), w.normal[3]];
            }
        }

        fn change(&mut self, device: &str, mode: Mode) {
            let m = self.monitors.iter_mut().find(|m| m.device == device).unwrap();
            if m.mode != mode {
                m.mode = mode;
                self.flashes += 1;
                self.layout();
            }
        }
    }

    impl Fake {
        /// A 4K monitor at 150 %, and a small one to its right.
        pub fn new() -> Fake {
            let m = |id: &str, n: u32, w, h, hz, percent: u32| Monitor { id: id.into(), device: format!("DISPLAY{n}"), mode: mode(w, h, hz), at: (0, 0), scale: percent * 6 / 5, hdr: false };
            let monitors = vec![m("dell", 1, 3840, 2160, 120, 150), m("small", 2, 1920, 1080, 60, 100)];
            let own = monitors.iter().map(|m| (m.id.clone(), m.mode)).collect();
            let window = |handle, at: [i32; 4]| Window { handle, pid: 7, rect: at, show: 1, normal: at };
            let windows = vec![window(1, [100, 100, 900, 700]), window(2, [3000, 100, 3800, 700]), window(3, [5000, 100, 5700, 700])];
            let f = Fake(Arc::new(Mutex::new(Pc { monitors, windows, own, idle: Duration::from_secs(3600), ..Default::default() })));
            f.pc().layout();
            f
        }

        pub fn pc(&self) -> MutexGuard<'_, Pc> {
            self.0.lock().unwrap()
        }

        /// Everything a user would notice.
        pub fn seen(&self) -> (Vec<Monitor>, Vec<Window>) {
            let pc = self.pc();
            (pc.monitors.clone(), pc.windows.clone())
        }

        fn allowed(&self) -> Result<(), String> {
            if self.pc().denied { Err("access denied".into()) } else { Ok(()) }
        }
    }

    impl Desk for Fake {
        fn monitors(&mut self) -> Vec<Monitor> {
            self.pc().monitors.clone()
        }
        fn modes(&mut self, _: &str) -> Vec<Mode> {
            vec![mode(3840, 2160, 120), mode(3840, 2160, 60), mode(2560, 1440, 120), mode(1920, 1080, 120), mode(1920, 1080, 60)]
        }
        fn scales(&mut self, device: &str) -> Vec<u32> {
            let large = self.pc().monitors.iter().any(|m| m.device == device && m.mode.h > 1080);
            SCALES[..if large { 9 } else { 4 }].to_vec()
        }
        fn set_mode(&mut self, device: &str, m: &Mode) -> Result<(), String> {
            self.allowed()?;
            let mut pc = self.pc();
            if pc.refuses_mode {
                return Err("bad mode".into());
            }
            pc.change(device, *m);
            Ok(())
        }
        fn own_mode(&mut self, device: &str) -> Result<(), String> {
            self.allowed()?;
            let mut pc = self.pc();
            let id = pc.monitors.iter().find(|m| m.device == device).unwrap().id.clone();
            let own = pc.own.iter().find(|o| o.0 == id).unwrap().1;
            pc.change(device, own);
            Ok(())
        }
        fn set_scale(&mut self, device: &str, scale: u32) -> Result<(), String> {
            self.allowed()?;
            let mut pc = self.pc();
            if pc.refuses_scale {
                return Err("bad scale".into());
            }
            pc.monitors.iter_mut().find(|m| m.device == device).unwrap().scale = scale;
            Ok(())
        }
        fn set_hdr(&mut self, device: &str, on: bool) -> Result<(), String> {
            self.pc().monitors.iter_mut().find(|m| m.device == device).unwrap().hdr = on;
            Ok(())
        }
        fn arrangement(&mut self) -> Value {
            serde_json::to_value(&self.pc().monitors).unwrap()
        }
        fn arrange(&mut self, a: &Value) -> Result<(), String> {
            self.allowed()?;
            let mut pc = self.pc();
            for m in serde_json::from_value::<Vec<Monitor>>(a.clone()).unwrap() {
                let old = pc.monitors.iter_mut().find(|x| x.id == m.id).ok_or("no such monitor")?;
                let other = old.mode != m.mode;
                (old.mode, old.at) = (m.mode, m.at);
                pc.flashes += other as u32;
            }
            Ok(())
        }
        fn windows(&mut self) -> Vec<Window> {
            self.pc().windows.clone()
        }
        fn place(&mut self, w: &Window) {
            let mut pc = self.pc();
            let old = pc.windows.iter_mut().find(|x| x.handle == w.handle).unwrap();
            *old = Window { rect: w.normal, ..w.clone() };
        }
        fn idle(&mut self) -> Duration {
            self.pc().idle
        }
        fn full_screen(&mut self) -> bool {
            self.pc().game
        }
    }

    const LAPTOP: Setting = Setting { mode: Mode { w: 1920, h: 1080, mhz: 120_000 }, scale: 120 };

    /// Switched for a 1080p laptop, and what it was before.
    fn switched(f: &Fake) -> (Switch<Fake>, Value) {
        let mut s = Switch(f.clone());
        let look = s.look(Some("display1")).unwrap();
        let mut v = s.save(None, &look).unwrap();
        s.switch(&mut v, &LAPTOP).unwrap();
        s.settled(&mut v);
        // As it comes back from the file.
        let v = serde_json::from_str(&v.to_string()).unwrap();
        (s, v)
    }

    #[test]
    fn everything_comes_back() {
        let f = Fake::new();
        let before = f.seen();
        let (mut s, mut v) = switched(&f);
        let now = f.seen();
        assert_eq!((now.0[0].mode, now.0[0].scale, now.0[1].at), (LAPTOP.mode, 120, (1920, 0)), "the neighbour moved");
        assert_ne!(now.1, before.1);
        assert!(s.ours(&v));
        assert_eq!(s.undo(&mut v), Undo::Done);
        assert_eq!(f.seen(), before);
        assert_eq!(f.pc().flashes, 2);
        // Nothing left to do, whoever asks again.
        assert_eq!((s.undo(&mut v), f.seen()), (Undo::Done, before));
    }

    #[test]
    fn what_the_user_moved_stays() {
        let f = Fake::new();
        let before = f.seen();
        let (mut s, mut v) = switched(&f);
        f.pc().windows[1].rect = [10, 10, 500, 500];
        f.pc().windows[0].show = 3;
        f.pc().windows.remove(2);
        s.undo(&mut v);
        let after = f.seen();
        assert_eq!(after.0, before.0);
        assert_eq!((after.1[0].show, after.1[1].rect, after.1.len()), (3, [10, 10, 500, 500], 2));
    }

    #[test]
    fn a_mode_set_by_hand_stays() {
        let f = Fake::new();
        let (mut s, mut v) = switched(&f);
        f.pc().change("DISPLAY1", mode(2560, 1440, 120));
        assert!(!s.ours(&v));
        assert_eq!(s.undo(&mut v), Undo::Done);
        let m = f.pc().monitors[0].clone();
        assert_eq!((m.mode, m.scale), (mode(2560, 1440, 120), 180), "only Glide's scale goes");
        // A scale set by hand stays too.
        let f = Fake::new();
        let (mut s, mut v) = switched(&f);
        f.pc().monitors[0].scale = 240;
        assert_eq!(s.undo(&mut v), Undo::Done);
        let m = f.pc().monitors[0].clone();
        assert_eq!((m.mode, m.scale), (mode(3840, 2160, 120), 240));
    }

    #[test]
    fn monitors_come_and_go() {
        // The other one is unplugged: only this one's mode goes back.
        let f = Fake::new();
        let (mut s, mut v) = switched(&f);
        f.pc().monitors.pop();
        assert_eq!(s.undo(&mut v), Undo::Done);
        let m = f.seen().0;
        assert_eq!((m[0].mode, m[0].scale), (mode(3840, 2160, 120), 180));

        // The fitted one is unplugged, and comes back with its own mode, but Glide's scale.
        let f = Fake::new();
        let before = f.seen().0;
        let (mut s, mut v) = switched(&f);
        let mut dell = f.pc().monitors.remove(0);
        assert_eq!(s.undo(&mut v), Undo::Missing);
        assert!(s.ours(&v), "nobody changed it by hand");
        (dell.mode, dell.device) = (mode(3840, 2160, 120), "DISPLAY5".into());
        f.pc().monitors.insert(0, dell);
        f.pc().layout();
        assert_eq!(s.undo(&mut v), Undo::Done);
        let m = f.seen().0;
        assert_eq!((m[0].mode, m[0].scale, m[1].at), (before[0].mode, 180, (3840, 0)));

        // The user put the other one elsewhere in the meantime: it stays there.
        let f = Fake::new();
        let (mut s, mut v) = switched(&f);
        f.pc().monitors[1].mode = mode(1280, 720, 60);
        assert_eq!(s.undo(&mut v), Undo::Done);
        assert_eq!(f.pc().monitors[1].mode, mode(1280, 720, 60));
        assert_eq!(f.pc().monitors[0].mode, mode(3840, 2160, 120));
    }

    #[test]
    fn hdr_that_the_switch_turned_off_comes_back() {
        for by_hand in [false, true] {
            let f = Fake::new();
            f.pc().monitors[0].hdr = true;
            let mut s = Switch(f.clone());
            let look = s.look(Some("DISPLAY1")).unwrap();
            let mut v = s.save(None, &look).unwrap();
            s.switch(&mut v, &LAPTOP).unwrap();
            f.pc().monitors[0].hdr = by_hand;
            s.settled(&mut v);
            f.pc().monitors[0].hdr = false;
            s.undo(&mut v);
            assert_eq!(f.pc().monitors[0].hdr, !by_hand, "{by_hand}");
        }
    }

    #[test]
    fn denied_now_is_done_later() {
        let f = Fake::new();
        let before = f.seen().0;
        let (mut s, mut v) = switched(&f);
        f.pc().denied = true;
        assert_eq!(s.undo(&mut v), Undo::Later("access denied".into()));
        f.pc().denied = false;
        assert_eq!((s.undo(&mut v), f.seen().0), (Undo::Done, before));
    }

    #[test]
    fn a_monitor_that_takes_no_mode_keeps_its_own() {
        let f = Fake::new();
        let before = f.seen();
        f.pc().refuses_mode = true;
        let mut s = Switch(f.clone());
        let look = s.look(Some("DISPLAY1")).unwrap();
        let mut v = s.save(None, &look).unwrap();
        assert!(s.switch(&mut v, &LAPTOP).is_err());
        assert_eq!((s.undo(&mut v), f.seen()), (Undo::Done, before.clone()));
        // A scale that the new mode doesn't have: the closest one.
        f.pc().refuses_mode = false;
        assert!(s.switch(&mut v, &Setting { scale: 300, ..LAPTOP }).is_ok());
        assert_eq!(f.seen().0[0].scale, 210);
        assert_eq!((s.undo(&mut v), f.seen().0), (Undo::Done, before.0));
        // The scale is worth less than the mode.
        f.pc().refuses_scale = true;
        assert!(s.switch(&mut v, &LAPTOP).is_ok());
        let m = f.seen().0;
        assert_eq!((m[0].mode, m[0].scale), (LAPTOP.mode, 180));
    }
}
