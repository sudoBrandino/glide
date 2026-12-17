//! usbipd-win, sans-IO (USB_REDIRECTION.md §2.1, §4.2, §5): what `usbipd state` says, the USB/IP
//! operation phase the viewer runs itself over loopback (`OP_REQ_IMPORT` / `OP_REP_IMPORT`; the
//! host never sees it, PROTOCOL.md §8), bus ids, and where to get usbipd-win. `win::usb` runs the
//! program and the socket.
//!
//! Glide never bundles or downloads usbipd-win itself (§4.7): it offers `winget` (which checks the
//! installer's hash against its manifest) or the official release page.

use serde::Deserialize;

use super::proto::UsbDeviceInfo;

/// usbipd-win's winget package.
pub const WINGET_ID: &str = "dorssel.usbipd-win";
/// The official release page (the signed MSI).
pub const RELEASES_URL: &str = "https://github.com/dorssel/usbipd-win/releases/latest";
/// Its license, shown next to the installed version.
pub const LICENSE_URL: &str = "https://github.com/dorssel/usbipd-win/blob/master/COPYING.md";
/// The Windows service's name.
pub const SERVICE: &str = "usbipd";
/// Where usbipd-win's installer records its folder (`HKLM`, value `APPLICATIONFOLDER`).
pub const INSTALL_KEY: &str = r"SOFTWARE\usbipd-win";
/// usbipd-win's exit codes (`ExitCode.cs`): 3 means it needed administrator rights.
pub const EXIT_ACCESS_DENIED: i32 = 3;
/// usbipd's default TCP port; the viewer only ever connects to it on 127.0.0.1.
pub const USBIPD_PORT: u16 = 3240;
/// What the viewer says usbipd-win is, before offering to install it.
pub const ABOUT: &str = "USB devices are shared through usbipd-win, a free, open-source USB sharing service by Frans van Dorsselaer (GPL-3.0). Glide doesn't include it: Windows installs it from its author.";

/// `winget` arguments that install usbipd-win (no console: the agreements are the ones the user
/// accepted by clicking Install, after `ABOUT`).
pub fn winget_install_args() -> Vec<&'static str> {
    vec!["install", "--exact", "--id", WINGET_ID, "--source", "winget", "--accept-source-agreements", "--accept-package-agreements", "--disable-interactivity"]
}

/// How the user can get usbipd-win.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Install {
    /// `winget` is there: Glide runs it (the MSI shows its own UAC prompt).
    Winget,
    /// Open `RELEASES_URL`; the user runs the MSI.
    Download,
}

pub fn install_route(winget_present: bool) -> Install {
    if winget_present {
        Install::Winget
    } else {
        Install::Download
    }
}

/// A usbipd bus id (`<bus>-<port>`, as usbipd-win lists them). Only these reach its command line.
pub fn valid_busid(s: &str) -> bool {
    let mut parts = s.split('-');
    let num = |p: Option<&str>| p.is_some_and(|p| !p.is_empty() && p.len() <= 3 && p.bytes().all(|b| b.is_ascii_digit()) && !p.starts_with('0'));
    num(parts.next()) && num(parts.next()) && parts.next().is_none()
}

/// One device in `usbipd state` (usbipd-win's `Usbipd.Automation.Device`, JSON).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct StateDevice {
    /// None for a device that is shared (persisted) but not plugged in.
    #[serde(default)]
    pub bus_id: Option<String>,
    #[serde(default)]
    pub description: String,
    /// The Windows instance id (`USB\VID_1050&PID_0407\…`).
    #[serde(default)]
    pub instance_id: String,
    /// Set while the device is shared (bound).
    #[serde(default)]
    pub persisted_guid: Option<String>,
    /// Set while a client has it attached.
    #[serde(default, rename = "ClientIPAddress")]
    pub client_ip_address: Option<String>,
    #[serde(default)]
    pub is_forced: bool,
}

impl StateDevice {
    /// Shared (bound): a client may import it.
    pub fn shared(&self) -> bool {
        self.persisted_guid.is_some()
    }

    /// Some client has it attached now.
    pub fn attached(&self) -> bool {
        self.client_ip_address.is_some()
    }

    /// Plugged in now (it has a bus id).
    pub fn present(&self) -> bool {
        self.bus_id.as_deref().is_some_and(valid_busid)
    }

    pub fn vid_pid(&self) -> Option<(u16, u16)> {
        super::devices::vid_pid(&self.instance_id)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct State {
    #[serde(default)]
    pub devices: Vec<StateDevice>,
}

/// `usbipd state`'s output. Unknown fields are ignored (newer usbipd versions add some).
pub fn parse_state(json: &str) -> Result<State, String> {
    serde_json::from_str(json.trim_start_matches('\u{feff}')).map_err(|e| format!("can't read usbipd's state: {e}"))
}

impl State {
    /// Shared devices (plugged in or not).
    pub fn shared(&self) -> impl Iterator<Item = &StateDevice> {
        self.devices.iter().filter(|d| d.shared())
    }

    pub fn by_busid(&self, busid: &str) -> Option<&StateDevice> {
        self.devices.iter().find(|d| d.bus_id.as_deref() == Some(busid))
    }

    pub fn by_instance(&self, instance_id: &str) -> Option<&StateDevice> {
        self.devices.iter().find(|d| d.instance_id.eq_ignore_ascii_case(instance_id))
    }
}

/// The program a service's `ImagePath` (`lpBinaryPathName`) runs: the quoted path, or an
/// unquoted one up to `.exe` (arguments may follow). None if it names no `.exe`.
pub fn service_binary(image_path: &str) -> Option<String> {
    let s = image_path.trim();
    if let Some(rest) = s.strip_prefix('"') {
        let p = &rest[..rest.find('"')?];
        return p.to_ascii_lowercase().ends_with(".exe").then(|| p.to_string());
    }
    let end = s.to_ascii_lowercase().find(".exe")? + 4;
    Some(s[..end].to_string())
}

/// One IPv4 TCP table row (`GetExtendedTcpTable`, owner PIDs), ports in host order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TcpRow {
    pub local: (std::net::Ipv4Addr, u16),
    pub remote: (std::net::Ipv4Addr, u16),
    pub pid: u32,
    pub listening: bool,
}

/// Where the viewer can reach usbipd over loopback: the port the usbipd service's process (`pid`)
/// listens on for 127.0.0.1 (itself or every address), preferring `USBIPD_PORT`. None if it
/// listens on none, or if another process also listens on that port for loopback (it could
/// answer instead).
pub fn usbipd_port(rows: &[TcpRow], pid: u32) -> Option<u16> {
    let loopback = |a: std::net::Ipv4Addr| a.is_loopback() || a.is_unspecified();
    let mut ports: Vec<u16> = rows.iter().filter(|r| r.listening && r.pid == pid && loopback(r.local.0)).map(|r| r.local.1).collect();
    ports.sort_by_key(|&p| (p != USBIPD_PORT, p));
    let port = *ports.first()?;
    let shared = rows.iter().any(|r| r.listening && r.pid != pid && r.local.1 == port && loopback(r.local.0));
    (!shared).then_some(port)
}

/// The process at the far end of the viewer's loopback connection from `ours` (its local port)
/// to `port`: the owner of the row 127.0.0.1:port → 127.0.0.1:ours.
pub fn server_pid(rows: &[TcpRow], port: u16, ours: u16) -> Option<u32> {
    rows.iter().find(|r| !r.listening && r.local == (std::net::Ipv4Addr::LOCALHOST, port) && r.remote == (std::net::Ipv4Addr::LOCALHOST, ours)).map(|r| r.pid)
}

// The USB/IP operation phase (usbip_protocol.rst): big-endian, version 1.1.1.
pub const USBIP_VERSION: u16 = 0x0111;
pub const OP_REQ_IMPORT: u16 = 0x8003;
pub const OP_REP_IMPORT: u16 = 0x0003;
/// `OP_REP_IMPORT`'s status for success.
pub const ST_OK: u32 = 0;
/// Already attached elsewhere, or Windows wouldn't release it (a driver holding it: Q2).
pub const ST_DEV_BUSY: u32 = 2;
/// Not shared (bound), unplugged, or on a hub usbipd can't use.
pub const ST_NODEV: u32 = 4;

/// Why usbipd refused an import, for the user.
pub fn import_refusal_text(status: u32) -> &'static str {
    match status {
        ST_DEV_BUSY => "the device is in use: another program attached it, or Windows wouldn't release it",
        ST_NODEV => "the device isn't shared or isn't plugged in",
        _ => "the USB sharing service couldn't take the device",
    }
}
/// The common header, then (on success) the 312-byte `usbip_usb_device`.
const OP_HEADER: usize = 8;
const USB_DEVICE: usize = 312;

/// `OP_REQ_IMPORT` for `busid` (None if it isn't a valid bus id).
pub fn import_request(busid: &str) -> Option<Vec<u8>> {
    if !valid_busid(busid) {
        return None;
    }
    let mut b = Vec::with_capacity(OP_HEADER + 32);
    b.extend(USBIP_VERSION.to_be_bytes());
    b.extend(OP_REQ_IMPORT.to_be_bytes());
    b.extend(0u32.to_be_bytes());
    let mut id = [0u8; 32];
    id[..busid.len()].copy_from_slice(busid.as_bytes());
    b.extend(id);
    Some(b)
}

/// What usbipd answered to an import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Import {
    /// Imported: the device's fields for `UsbAttach` (`name` empty: the viewer fills it in).
    Ok(UsbDeviceInfo),
    /// usbipd refused (not shared, busy, gone): its status.
    Refused(u32),
}

/// Bytes of `OP_REP_IMPORT` still needed after `got` bytes (0 once complete).
pub fn import_reply_needs(got: &[u8]) -> usize {
    if got.len() < OP_HEADER {
        return OP_HEADER - got.len();
    }
    let status = u32::from_be_bytes([got[4], got[5], got[6], got[7]]);
    if status != ST_OK {
        return 0;
    }
    (OP_HEADER + USB_DEVICE).saturating_sub(got.len())
}

/// Parses a complete `OP_REP_IMPORT` (as `import_reply_needs` measured it), for `busid`.
pub fn parse_import_reply(b: &[u8], busid: &str) -> Result<Import, String> {
    if b.len() < OP_HEADER {
        return Err("short reply".into());
    }
    let (version, code) = (u16::from_be_bytes([b[0], b[1]]), u16::from_be_bytes([b[2], b[3]]));
    if version != USBIP_VERSION || code != OP_REP_IMPORT {
        return Err(format!("unexpected reply {version:#06x} {code:#06x}"));
    }
    let status = u32::from_be_bytes([b[4], b[5], b[6], b[7]]);
    if status != ST_OK {
        return Ok(Import::Refused(status));
    }
    let d = b.get(OP_HEADER..OP_HEADER + USB_DEVICE).ok_or("short device record")?;
    // path[256], busid[32], then big-endian fields.
    let id = &d[256..288];
    let id = &id[..id.iter().position(|&c| c == 0).unwrap_or(32)];
    if id != busid.as_bytes() {
        return Err("usbipd answered for another device".into());
    }
    let be32 = |o: usize| u32::from_be_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]]);
    let be16 = |o: usize| u16::from_be_bytes([d[o], d[o + 1]]);
    let (busnum, devnum, speed) = (be32(288), be32(292), be32(296));
    if busnum > 0xFFFF || devnum > 0xFFFF || speed > 0xFF {
        return Err("device record out of range".into());
    }
    Ok(Import::Ok(UsbDeviceInfo {
        devid: busnum << 16 | devnum,
        speed: speed as u8,
        vendor: be16(300),
        product: be16(302),
        bcd_device: be16(304),
        class: d[306],
        subclass: d[307],
        protocol: d[308],
        configuration: d[309],
        num_configurations: d[310],
        num_interfaces: d[311],
        name: String::new(),
    }))
}

/// An `OP_REP_IMPORT` as usbipd writes it (tests, fuzzing).
pub fn build_import_reply(status: u32, busid: &str, info: &UsbDeviceInfo) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend(USBIP_VERSION.to_be_bytes());
    b.extend(OP_REP_IMPORT.to_be_bytes());
    b.extend(status.to_be_bytes());
    if status != ST_OK {
        return b;
    }
    let mut d = vec![0u8; USB_DEVICE];
    let path = format!("/sys/devices/usbip/{busid}");
    d[..path.len()].copy_from_slice(path.as_bytes());
    d[256..256 + busid.len()].copy_from_slice(busid.as_bytes());
    d[288..292].copy_from_slice(&(info.devid >> 16).to_be_bytes());
    d[292..296].copy_from_slice(&(info.devid & 0xFFFF).to_be_bytes());
    d[296..300].copy_from_slice(&u32::from(info.speed).to_be_bytes());
    d[300..302].copy_from_slice(&info.vendor.to_be_bytes());
    d[302..304].copy_from_slice(&info.product.to_be_bytes());
    d[304..306].copy_from_slice(&info.bcd_device.to_be_bytes());
    d[306..312].copy_from_slice(&[info.class, info.subclass, info.protocol, info.configuration, info.num_configurations, info.num_interfaces]);
    b.extend(d);
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bus_ids() {
        for ok in ["1-1", "2-14", "10-3", "999-999"] {
            assert!(valid_busid(ok), "{ok}");
        }
        for bad in ["", "1", "1-", "-1", "1-1-1", "01-2", "1-02", "1-a", "1000-1", "1 -1", "1-1\0", "1-1 & calc"] {
            assert!(!valid_busid(bad), "{bad:?}");
        }
        assert_eq!(import_request("1-1 & x"), None);
    }

    #[test]
    fn state_json() {
        // usbipd-win 5's `usbipd state` (abridged), with a field this version doesn't know.
        let s = parse_state(
            r#"{"Devices":[
              {"BusId":"1-3","ClientIPAddress":null,"Description":"USB Input Device, Microsoft Usbccid Smartcard Reader (WUDF)","InstanceId":"USB\\VID_1050&PID_0407\\5&2D3F6A1&0&3","IsForced":false,"PersistedGuid":"7b2b1fbe-7bd4-4c76-9c8c-a8e5fe44e7d4","StubInstanceId":null,"New":1},
              {"BusId":"1-5","ClientIPAddress":"127.0.0.1","Description":"Logi USB Receiver","InstanceId":"USB\\VID_046D&PID_C52B\\6&1","IsForced":false,"PersistedGuid":"0","StubInstanceId":"x"},
              {"BusId":null,"ClientIPAddress":null,"Description":"Old key","InstanceId":"USB\\VID_1050&PID_0406\\X","IsForced":false,"PersistedGuid":"1","StubInstanceId":null},
              {"BusId":"2-1","Description":"Webcam","InstanceId":"USB\\VID_046D&PID_085E\\Y"}
            ]}"#,
        )
        .unwrap();
        assert_eq!(s.devices.len(), 4);
        let key = s.by_busid("1-3").unwrap();
        assert!(key.shared() && !key.attached() && key.present());
        assert_eq!(key.vid_pid(), Some((0x1050, 0x0407)));
        assert!(s.by_busid("1-5").unwrap().attached());
        assert!(!s.devices[2].present() && s.devices[2].shared());
        assert!(!s.devices[3].shared());
        assert_eq!(s.shared().count(), 3);
        assert!(s.by_instance("usb\\vid_1050&pid_0407\\5&2d3f6a1&0&3").is_some());
        assert_eq!(parse_state("\u{feff}{\"Devices\":[]}").unwrap(), State::default());
        assert!(parse_state("usbipd: error").is_err());
    }

    #[test]
    fn import_roundtrip() {
        let req = import_request("1-3").unwrap();
        assert_eq!(req.len(), 40);
        assert_eq!(&req[..8], &[0x01, 0x11, 0x80, 0x03, 0, 0, 0, 0]);
        assert_eq!(&req[8..11], b"1-3");
        let info = UsbDeviceInfo { devid: 0x0001_0005, speed: 2, vendor: 0x1050, product: 0x0407, bcd_device: 0x0526, configuration: 1, num_configurations: 1, num_interfaces: 3, ..Default::default() };
        let rep = build_import_reply(ST_OK, "1-3", &info);
        assert_eq!(rep.len(), 320);
        for n in 0..rep.len() {
            assert!(import_reply_needs(&rep[..n]) > 0, "{n}");
        }
        assert_eq!(import_reply_needs(&rep), 0);
        assert_eq!(parse_import_reply(&rep, "1-3").unwrap(), Import::Ok(info.clone()));
        assert!(parse_import_reply(&rep, "1-4").is_err(), "another device");
        let refused = build_import_reply(1, "1-3", &info);
        assert_eq!(import_reply_needs(&refused), 0);
        assert_eq!(parse_import_reply(&refused, "1-3").unwrap(), Import::Refused(1));
        let mut bad = rep.clone();
        bad[3] = 5;
        assert!(parse_import_reply(&bad, "1-3").is_err());
        let mut big = rep;
        big[OP_HEADER + 288] = 1; // busnum ≥ 2^24
        assert!(parse_import_reply(&big, "1-3").is_err());
    }

    #[test]
    fn listener_checks() {
        use std::net::Ipv4Addr;
        let lo = Ipv4Addr::LOCALHOST;
        let any = Ipv4Addr::UNSPECIFIED;
        let listen = |a, port, pid| TcpRow { local: (a, port), remote: (any, 0), pid, listening: true };
        let usbipd = 4242;
        assert_eq!(usbipd_port(&[listen(any, 3240, usbipd)], usbipd), Some(3240));
        assert_eq!(usbipd_port(&[listen(any, 4000, usbipd)], usbipd), Some(4000), "usbipd:Port");
        assert_eq!(usbipd_port(&[listen(any, 4000, usbipd), listen(any, 3240, usbipd)], usbipd), Some(3240));
        assert_eq!(usbipd_port(&[listen(Ipv4Addr::new(192, 168, 1, 2), 3240, usbipd)], usbipd), None, "not on loopback");
        assert_eq!(usbipd_port(&[listen(any, 3240, 99)], usbipd), None, "someone else's listener");
        assert_eq!(usbipd_port(&[listen(any, 3240, usbipd), listen(lo, 3240, 99)], usbipd), None, "a more specific listener could answer");
        assert_eq!(usbipd_port(&[], usbipd), None);
        let conn = |l: (Ipv4Addr, u16), r: (Ipv4Addr, u16), pid| TcpRow { local: l, remote: r, pid, listening: false };
        let rows = [listen(any, 3240, usbipd), conn((lo, 50000), (lo, 3240), 7), conn((lo, 3240), (lo, 50000), usbipd), conn((lo, 3240), (lo, 50001), 99)];
        assert_eq!(server_pid(&rows, 3240, 50000), Some(usbipd));
        assert_eq!(server_pid(&rows, 3240, 50001), Some(99));
        assert_eq!(server_pid(&rows, 3240, 50002), None);
    }

    #[test]
    fn service_binary_path() {
        let exe = r"C:\Program Files\usbipd-win\usbipd.exe";
        assert_eq!(service_binary(&format!("\"{exe}\" server")).as_deref(), Some(exe));
        assert_eq!(service_binary(&format!("\"{exe}\"")).as_deref(), Some(exe));
        assert_eq!(service_binary(&format!("{exe} server")).as_deref(), Some(exe), "unquoted, with arguments");
        assert_eq!(service_binary(r"C:\Tools\USBIPD.EXE").as_deref(), Some(r"C:\Tools\USBIPD.EXE"));
        assert_eq!(service_binary("\"C:\\x\\usbipd.dll\""), None);
        assert_eq!(service_binary("\"C:\\x\\usbipd.exe"), None, "unterminated quote");
        assert_eq!(service_binary(""), None);
    }

    #[test]
    fn install() {
        assert_eq!(install_route(true), Install::Winget);
        assert_eq!(install_route(false), Install::Download);
        let a = winget_install_args();
        assert!(a.windows(2).any(|w| w == ["--id", WINGET_ID]) && a.contains(&"--exact"));
        assert!(RELEASES_URL.starts_with("https://github.com/dorssel/usbipd-win/"));
    }
}
