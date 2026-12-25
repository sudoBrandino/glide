//! This desktop's displays for the viewer's display picker (PROTOCOL.md §3.5), with the names and
//! numbers from the monitors' EDID.

use super::fit::{stands_for, NO_MONITOR, OUTPUT};
use super::wl::{main_output, wait, Desktop, Output};
use crate::host::displays::{distinct_names, stable_id};
use crate::protocol::{MacDisplay, DISPLAY_FLAG_BUILTIN, DISPLAY_FLAG_MAIN};
use std::time::Duration;
use wayland_client::EventQueue;

/// The displays as of the last `list`. One connection stays open to hear of changes, so asking again
/// waits for nothing.
#[derive(Default)]
pub struct Displays {
    watch: Option<(EventQueue<Desktop>, Desktop)>,
    /// Each with the desktop's name for it.
    listed: Vec<(MacDisplay, String)>,
}

impl Displays {
    pub fn list(&mut self) -> Vec<MacDisplay> {
        let same = self.watch.as_mut().is_some_and(|(q, d)| wait(q, d, Duration::ZERO, None).is_ok() && !d.changed);
        if !same {
            self.watch = Desktop::open().ok().map(|(_, _, q, d)| (q, d));
            self.listed = match &self.watch {
                Some((_, d)) => describe(&d.outputs, d.main(), stands_for().as_deref(), |name| edid(name).as_deref().and_then(Edid::read)),
                None => vec![],
            };
        }
        self.listed.iter().map(|(d, _)| d.clone()).collect()
    }

    pub fn name(&self, id: u32) -> Option<String> {
        self.listed.iter().find(|(d, _)| d.id == id).map(|(_, n)| n.clone())
    }

    pub fn id(&self, name: &str) -> Option<u32> {
        self.listed.iter().find(|(_, n)| n == name).map(|(d, _)| d.id)
    }
}

/// `stood_for`: the monitor whose place Glide's own output has while that is there (`fit`). The viewer
/// sees that monitor, in the output's size.
fn describe(outputs: &[Output], main: Option<&Output>, stood_for: Option<&str>, edid: impl Fn(&str) -> Option<Edid>) -> Vec<(MacDisplay, String)> {
    let own = outputs.iter().find(|o| o.is_on() && o.name == OUTPUT);
    let stood_for = stood_for.filter(|s| own.is_some() && outputs.iter().any(|o| o.is_on() && o.name == *s));
    let outputs: Vec<Output> = outputs.iter().filter(|o| o.name != NO_MONITOR && (o.name != OUTPUT || stood_for.is_none())).cloned().collect();
    let main = main.filter(|m| outputs.iter().any(|o| o.name == m.name)).or_else(|| main_output(&outputs, None));
    let Some(main) = main else { return vec![] };
    let mut ids = Vec::new();
    let mut out: Vec<(MacDisplay, String)> = outputs
        .iter()
        .filter(|o| o.is_on())
        .map(|o| {
            let e = edid(&o.name).unwrap_or_default();
            let shown = own.filter(|_| stood_for == Some(&o.name)).unwrap_or(o);
            let rect = shown.info().rect;
            let (w, h) = (px(rect.right), px(rect.bottom));
            let built_in = ["eDP", "LVDS", "DSI"].iter().any(|c| o.name.starts_with(c));
            let named = [&e.name, &o.model].into_iter().find(|n| !n.is_empty() && *n != "Unknown" && !n.starts_with("0x"));
            let d = MacDisplay {
                id: stable_id(&o.name, &ids),
                flags: if o.name == main.name { DISPLAY_FLAG_MAIN } else { 0 } | if built_in { DISPLAY_FLAG_BUILTIN } else { 0 },
                x: o.logical_pos.0.saturating_sub(main.logical_pos.0),
                y: o.logical_pos.1.saturating_sub(main.logical_pos.1),
                width: w,
                height: h,
                pixel_width: w,
                pixel_height: h,
                // The desktop gives mHz.
                refresh: px(shown.refresh / 10),
                vendor: e.vendor,
                model: e.model,
                serial: e.serial,
                name: if built_in { "Built-in display" } else if o.name == OUTPUT { "Made by Glide" } else { named.unwrap_or(&o.name) }.into(),
            };
            ids.push(d.id);
            (d, shown.name.clone())
        })
        .collect();
    // Some makers give every monitor the same serial number: then it tells nothing.
    let key = |d: &MacDisplay| (d.vendor, d.model, d.serial);
    let all: Vec<_> = out.iter().map(|(d, _)| key(d)).collect();
    for (d, _) in &mut out {
        if all.iter().filter(|k| **k == key(d)).count() > 1 {
            d.serial = 0;
        }
    }
    distinct_names(&mut out);
    out
}

fn px(v: i32) -> u16 {
    v.clamp(0, u16::MAX as i32) as u16
}

/// The EDID of the monitor on connector `name`, as the kernel shares it. None also when two graphics
/// cards have a monitor on a connector of that name.
fn edid(name: &str) -> Option<Vec<u8>> {
    let mut found = std::fs::read_dir("/sys/class/drm").ok()?.flatten().filter_map(|e| {
        let file = e.file_name();
        let (_, connector) = file.to_str()?.strip_prefix("card")?.split_once('-')?;
        std::fs::read(e.path().join("edid")).ok().filter(|b| connector == name && !b.is_empty())
    });
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

/// What the picker needs from a monitor's own description.
#[derive(Debug, Default, PartialEq)]
struct Edid {
    vendor: u32,
    model: u32,
    /// 0 = it has none.
    serial: u32,
    name: String,
}

impl Edid {
    fn read(b: &[u8]) -> Option<Edid> {
        let b = b.get(..128).filter(|b| b.starts_with(&[0, 255, 255, 255, 255, 255, 255, 0]))?;
        let serial = u32::from_le_bytes([b[12], b[13], b[14], b[15]]);
        // Four descriptors of 18 bytes; the one that starts like this holds the monitor's name.
        let name = b[54..126].chunks_exact(18).find(|d| d.starts_with(&[0, 0, 0, 0xFC, 0])).map_or(String::new(), |d| {
            let text: String = d[5..].iter().take_while(|c| **c != b'\n').filter(|c| (b' '..=b'~').contains(*c)).map(|c| *c as char).collect();
            text.trim().into()
        });
        Some(Edid {
            vendor: u16::from_be_bytes([b[8], b[9]]) as u32,
            model: u16::from_le_bytes([b[10], b[11]]) as u32,
            // Common ways to say that there is none.
            serial: if [0x0101_0101, u32::MAX].contains(&serial) { 0 } else { serial },
            name,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a_monitor(vendor: [u8; 2], model: u16, serial: u32, name: &str) -> Vec<u8> {
        let mut b = vec![0u8; 256];
        b[..8].copy_from_slice(&[0, 255, 255, 255, 255, 255, 255, 0]);
        b[8..10].copy_from_slice(&vendor);
        b[10..12].copy_from_slice(&model.to_le_bytes());
        b[12..16].copy_from_slice(&serial.to_le_bytes());
        // The second descriptor; the first is the preferred mode.
        b[54] = 1;
        b[72..77].copy_from_slice(&[0, 0, 0, 0xFC, 0]);
        b[77..90].fill(b' ');
        b[77..77 + name.len()].copy_from_slice(name.as_bytes());
        if name.len() < 13 {
            b[77 + name.len()] = b'\n';
        }
        b
    }

    #[test]
    fn reads_what_a_monitor_says_about_itself() {
        // The numbers Windows gives for the same monitor.
        let e = Edid::read(&a_monitor([0x10, 0xAC], 0xA0C4, 77, "DELL U2720Q")).unwrap();
        assert_eq!(e, Edid { vendor: 0x10AC, model: 0xA0C4, serial: 77, name: "DELL U2720Q".into() });
        assert_eq!(Edid::read(&a_monitor([1, 2], 3, 0x0101_0101, "")).unwrap(), Edid { vendor: 0x102, model: 3, ..Default::default() });
        assert_eq!(Edid::read(&a_monitor([1, 2], 3, 4, "THIRTEEN CHAR")).unwrap().name, "THIRTEEN CHAR");
        assert_eq!([&[][..], &[0; 128], &a_monitor([1, 2], 3, 4, "x")[..127]].map(Edid::read), [None, None, None]);
    }

    #[test]
    fn glides_own_output_passes_for_its_monitor() {
        let (socket, _other) = std::os::unix::net::UnixStream::pair().unwrap();
        let conn = wayland_client::Connection::from_socket(socket).unwrap();
        let on = |name: &str, x| output(&conn, name, "TV", (x, 0));
        let mut all = vec![on("DP-1", 0), on("DP-2", 2560)];
        let before = describe(&all, None, None, |_| None);
        let mut own = on(OUTPUT, 5120);
        own.mode = (1920, 1200);
        all.push(own);
        let list = describe(&all, None, Some("DP-2"), |_| None);
        let got: Vec<_> = list.iter().map(|(d, n)| (n.as_str(), d.id, d.x, d.width, d.name.as_str())).collect();
        assert_eq!(got, [("DP-1", before[0].0.id, 0, 2560, "TV (1)"), (OUTPUT, before[1].0.id, 2560, 1920, "TV (2)")]);
        // The monitor was unplugged, or there never was one.
        for stood_for in [Some("DP-9"), None] {
            assert_eq!(describe(&all[2..], None, stood_for, |_| None).iter().map(|(d, n)| (n.as_str(), d.name.as_str())).collect::<Vec<_>>(), [(OUTPUT, "Made by Glide")]);
        }
        // It is gone.
        assert_eq!(describe(&all[..2], None, Some("DP-2"), |_| None), before);
        assert!(describe(&[on(NO_MONITOR, 0)], None, None, |_| None).is_empty());
    }

    /// `at` in logical pixels, 2560x1440.
    fn output(conn: &wayland_client::Connection, name: &str, model: &str, at: (i32, i32)) -> Output {
        use wayland_client::Proxy;
        let mut o = Output::new(wayland_client::protocol::wl_output::WlOutput::inert(conn.backend().downgrade()));
        (o.name, o.model, o.logical_pos, o.mode, o.refresh) = (name.into(), model.into(), at, (2560, 1440), 59_951);
        o
    }

    #[test]
    fn lists_what_is_connected() {
        // A connection that leads nowhere, for proxies that do nothing.
        let (socket, _other) = std::os::unix::net::UnixStream::pair().unwrap();
        let conn = wayland_client::Connection::from_socket(socket).unwrap();
        let on = |name: &str, model: &str, x| output(&conn, name, model, (x, 0));
        let mut off = on("DP-9", "Off", -5000);
        off.mode = (0, 0);
        let all = [on("DP-2", "ignored", 2560), off, on("eDP-1", "0x1234", 100), on("DP-3", "", 6000), on("HEADLESS-2", "", 9000), on("HDMI-A-1", "TV", 12_000)];
        let same = || Edid { vendor: 1, model: 2, serial: 3, name: "Twin".into() };
        let list = describe(&all, None, None, |n| ["DP-2", "DP-3"].contains(&n).then(same));
        let got: Vec<_> = list.iter().map(|(d, n)| (n.as_str(), d.name.as_str(), d.x, d.flags, d.serial)).collect();
        assert_eq!(
            got,
            [
                // One serial number for two monitors tells nothing.
                ("DP-2", "Twin (1)", 2460, 0, 0),
                ("eDP-1", "Built-in display", 0, DISPLAY_FLAG_MAIN | DISPLAY_FLAG_BUILTIN, 0),
                ("DP-3", "Twin (2)", 5900, 0, 0),
                ("HEADLESS-2", "HEADLESS-2", 8900, 0, 0),
                ("HDMI-A-1", "TV", 11_900, 0, 0),
            ]
        );
        assert_eq!((list[0].0.width, list[0].0.pixel_height, list[0].0.refresh), (2560, 1440, 5995));
        assert!(list.iter().all(|(d, _)| d.id != 0));
        assert!(describe(&all[1..2], None, None, |_| None).is_empty());
    }
}
