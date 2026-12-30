//! The USB setup step that needs an administrator (one UAC prompt, USB_REDIRECTION.md §4.2 and §5;
//! `Glide.exe --usb-setup …` unless only the rule changes, `SetupArgs::rule_only`), sans-IO: its
//! command line and the order of its steps. `win::usb_setup` runs them.
//!
//! - `--rule block|keep-wsl` adds (or repairs) Glide's block rule for usbipd (`fwrule`).
//! - `--bind BUSID VID:PID` shares a device; only after the rule is in place in the same step, and
//!   only if `usbipd state` still shows that vendor and product at that bus id (another device may
//!   have been plugged in there while the UAC prompt was up: `EXIT_DEVICE_CHANGED`). If the rule
//!   can't be added, nothing is bound (exit `EXIT_NO_RULE`).
//! - `--unbind BUSID` / `--unbind-guid GUID` / `--unbind-all` stops sharing (turning the feature
//!   off; by GUID for a shared device that isn't plugged in).
//!
//! usbipd.exe runs by the absolute path its installer recorded in HKLM (or the Program Files known
//! folder), never through `PATH` or an environment variable, and only if neither it nor the folders
//! above it can be changed by anyone but administrators (`untrusted_writer`): the step runs as
//! administrator after a UAC prompt that names Glide. The argument list is fixed; bus ids and GUIDs
//! are checked (`usbipd::valid_busid`, `valid_guid`) before they reach it.

use super::fwrule::{WslChoice, WslExempt};
use super::usbipd::valid_busid;

#[cfg(any(windows, test))]
pub(crate) mod install;

pub const SETUP_FLAG: &str = "--usb-setup";

pub const EXIT_OK: i32 = 0;
/// Something else failed.
pub const EXIT_FAILED: i32 = 1;
pub const EXIT_USAGE: i32 = 2;
/// The rule couldn't be added: nothing was bound.
pub const EXIT_NO_RULE: i32 = 3;
/// usbipd-win isn't installed.
pub const EXIT_NO_USBIPD: i32 = 4;
/// The Microsoft Store package: no elevated step there (USB_REDIRECTION.md Q4).
pub const EXIT_PACKAGED: i32 = 5;
/// usbipd.exe, or a folder above it, can be changed by someone other than an administrator:
/// nothing was run.
pub const EXIT_UNSAFE: i32 = 6;
/// usbipd couldn't stop sharing a device.
pub const EXIT_UNBIND_FAILED: i32 = 7;
/// usbipd couldn't share a device (the rule is in place).
pub const EXIT_BIND_FAILED: i32 = 8;
/// Another device is at the bus id the user picked: it wasn't shared.
pub const EXIT_DEVICE_CHANGED: i32 = 9;
/// Done, but "Keep WSL working" was asked while WSL isn't running: the rule blocks WSL too until
/// it is repaired with WSL running.
pub const EXIT_WSL_NOT_RUNNING: i32 = 10;
/// The usbipd service runs another program than the usbipd.exe Glide found: nothing was run.
pub const EXIT_OTHER_SERVICE: i32 = 11;
/// Done, but "Keep WSL working" couldn't exempt WSL because its subnet overlaps another active
/// network on this PC (or is wider than `fwrule::MIN_EXEMPT_PREFIX`): the rule blocks everything
/// until that overlap is gone.
pub const EXIT_WSL_OVERLAPS: i32 = 12;
/// Done, but an old rule of Glide's couldn't be removed: it still blocks, WSL perhaps too.
pub const EXIT_OLD_RULE_LEFT: i32 = 13;
/// No protected all-users copy of Glide for sharing or unsharing.
pub const EXIT_NEEDS_MSI: i32 = 14;

/// At most this many devices per step.
pub const MAX_DEVICES: usize = 16;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SetupArgs {
    /// Add or repair the rule, with this WSL choice.
    pub rule: Option<WslChoice>,
    pub bind: Vec<Bind>,
    pub unbind: Vec<String>,
    /// Shared devices to stop sharing by usbipd's persisted GUID (plugged in or not).
    pub unbind_guid: Vec<String>,
    pub unbind_all: bool,
}

/// A device to share: its bus id, and the vendor and product the user picked there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bind {
    busid: [u8; 16],
    len: u8,
    pub vid: u16,
    pub pid: u16,
}

impl Bind {
    /// None unless `busid` is a valid bus id.
    pub fn new(busid: &str, vid: u16, pid: u16) -> Option<Bind> {
        if !valid_busid(busid) || busid.len() > 16 {
            return None;
        }
        let mut b = [0u8; 16];
        b[..busid.len()].copy_from_slice(busid.as_bytes());
        Some(Bind { busid: b, len: busid.len() as u8, vid, pid })
    }

    pub fn busid(&self) -> &str {
        std::str::from_utf8(&self.busid[..usize::from(self.len)]).unwrap_or("")
    }
}

/// `VID:PID` as four hex digits each.
fn parse_id(s: &str) -> Option<(u16, u16)> {
    let (v, p) = s.split_once(':')?;
    let hex = |x: &str| (x.len() == 4 && x.bytes().all(|b| b.is_ascii_hexdigit())).then(|| u16::from_str_radix(x, 16).ok()).flatten();
    Some((hex(v)?, hex(p)?))
}

/// A GUID as usbipd writes `PersistedGuid` (`xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx`, no braces).
pub fn valid_guid(s: &str) -> bool {
    s.len() == 36 && s.bytes().enumerate().all(|(i, b)| if matches!(i, 8 | 13 | 18 | 23) { b == b'-' } else { b.is_ascii_hexdigit() })
}

/// Parses `--usb-setup …` (the flag included, as `app_args` hands it over).
pub fn parse(argv: &[String]) -> Result<SetupArgs, String> {
    let mut a = SetupArgs::default();
    let mut it = argv.iter().map(String::as_str);
    if it.next() != Some(SETUP_FLAG) {
        return Err(format!("{SETUP_FLAG} must come first"));
    }
    while let Some(f) = it.next() {
        match f {
            "--rule" => {
                let v = it.next().and_then(WslChoice::from_arg).ok_or("--rule takes block or keep-wsl")?;
                a.rule = Some(v);
            }
            "--bind" => {
                let b = it.next().zip(it.next()).and_then(|(b, id)| parse_id(id).and_then(|(v, p)| Bind::new(b, v, p))).ok_or("--bind takes a bus id and VID:PID")?;
                if !a.bind.iter().any(|x| x.busid() == b.busid()) {
                    a.bind.push(b);
                }
            }
            "--unbind" => {
                let id = it.next().filter(|b| valid_busid(b)).ok_or("--unbind takes a bus id")?;
                if !a.unbind.iter().any(|b| b == id) {
                    a.unbind.push(id.to_string());
                }
            }
            "--unbind-guid" => {
                let g = it.next().filter(|g| valid_guid(g)).ok_or("--unbind-guid takes a GUID")?;
                if !a.unbind_guid.iter().any(|x| x.eq_ignore_ascii_case(g)) {
                    a.unbind_guid.push(g.to_string());
                }
            }
            "--unbind-all" => a.unbind_all = true,
            other => return Err(format!("unknown option {other}")),
        }
    }
    if !a.bind.is_empty() && a.rule.is_none() {
        return Err("--bind needs --rule: a device is never bound without Glide's firewall rule".into());
    }
    if a.bind.len() + a.unbind.len() + a.unbind_guid.len() > MAX_DEVICES {
        return Err("too many devices".into());
    }
    if a.rule.is_none() && a.unbind.is_empty() && a.unbind_guid.is_empty() && !a.unbind_all {
        return Err("nothing to do".into());
    }
    Ok(a)
}

impl SetupArgs {
    /// Only Glide's firewall rule changes: Windows' own elevated firewall object can do that, so
    /// nothing of Glide's has to run as administrator (#129).
    pub fn rule_only(&self) -> bool {
        self.rule.is_some() && self.bind.is_empty() && self.unbind.is_empty() && self.unbind_guid.is_empty() && !self.unbind_all
    }

    /// Select the operation before asking for approval. Only rule-only repair uses the
    /// Windows firewall object (None). A failed install check must never take that route.
    pub fn elevation_program<T>(&self, packaged: bool, installed: impl FnOnce() -> Option<T>) -> Result<Option<T>, i32> {
        if packaged {
            Err(EXIT_PACKAGED)
        } else if self.rule_only() {
            Ok(None)
        } else {
            installed().map(Some).ok_or(EXIT_NEEDS_MSI)
        }
    }

    /// The command line for `win::firewall::elevate` (bus ids are digits and a dash: no quoting).
    pub fn command_line(&self) -> String {
        let mut v = vec![SETUP_FLAG.to_string()];
        if let Some(r) = self.rule {
            v.extend(["--rule".into(), r.arg().into()]);
        }
        for b in &self.unbind {
            v.extend(["--unbind".into(), b.clone()]);
        }
        for g in &self.unbind_guid {
            v.extend(["--unbind-guid".into(), g.clone()]);
        }
        if self.unbind_all {
            v.push("--unbind-all".into());
        }
        for b in &self.bind {
            v.extend(["--bind".into(), b.busid().to_string(), format!("{:04x}:{:04x}", b.vid, b.pid)]);
        }
        v.join(" ")
    }
}

/// One thing the elevated step does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Unbind(String),
    UnbindGuid(String),
    UnbindAll,
    Rule(WslChoice),
    /// Checks that the device at the bus id is still the one picked (`usbipd state`).
    Check(Bind),
    Bind(Bind),
}

impl Step {
    /// The exit code when this step fails.
    fn failure(&self) -> i32 {
        match self {
            Step::Unbind(_) | Step::UnbindGuid(_) | Step::UnbindAll => EXIT_UNBIND_FAILED,
            Step::Rule(_) => EXIT_NO_RULE,
            Step::Check(_) => EXIT_DEVICE_CHANGED,
            Step::Bind(_) => EXIT_BIND_FAILED,
        }
    }
}

/// Runs the steps in order: unbinding first, then the rule, then for each device the check and
/// the bind, but only if the rule is in place. `exec` does one step, and gives `EXIT_OK` or, for
/// the rule, what `rule_done` says of it. Returns the exit code: the first failure's, else that.
pub fn run(a: &SetupArgs, mut exec: impl FnMut(&Step) -> Result<i32, String>, mut log: impl FnMut(String)) -> i32 {
    let mut code = EXIT_OK;
    let mut caveat = EXIT_OK;
    let mut step = |s: Step, code: &mut i32| match exec(&s) {
        Ok(c) => {
            if caveat == EXIT_OK {
                caveat = c;
            }
            true
        }
        Err(e) => {
            log(format!("usb setup: {s:?} failed: {e}"));
            if *code == EXIT_OK {
                *code = s.failure();
            }
            false
        }
    };
    if a.unbind_all {
        step(Step::UnbindAll, &mut code);
    }
    for b in &a.unbind {
        step(Step::Unbind(b.clone()), &mut code);
    }
    for g in &a.unbind_guid {
        step(Step::UnbindGuid(g.clone()), &mut code);
    }
    if let Some(r) = a.rule {
        if !step(Step::Rule(r), &mut code) {
            return EXIT_NO_RULE;
        }
    }
    for b in &a.bind {
        if step(Step::Check(*b), &mut code) {
            step(Step::Bind(*b), &mut code);
        }
    }
    if code == EXIT_OK { caveat } else { code }
}

/// The exit code once the rule is in place: `EXIT_OK`, or what the user should know about it.
/// `wsl`: whether WSL's subnet could be exempted, from the reading the rule was made from.
/// `old_left`: an old rule is still there under a temporary name.
pub fn rule_done(choice: WslChoice, wsl: WslExempt, old_left: bool) -> i32 {
    match (choice, wsl) {
        _ if old_left => EXIT_OLD_RULE_LEFT,
        (WslChoice::BlockAll, _) | (_, WslExempt::Subnet(_, _)) => EXIT_OK,
        (_, WslExempt::Overlaps) => EXIT_WSL_OVERLAPS,
        (_, WslExempt::NotRunning | WslExempt::Unreadable) => EXIT_WSL_NOT_RUNNING,
    }
}

/// The step did what was asked, with something to tell the user (`exit_text`).
pub fn is_caveat(code: i32) -> bool {
    matches!(code, EXIT_WSL_NOT_RUNNING | EXIT_WSL_OVERLAPS | EXIT_OLD_RULE_LEFT)
}

/// The usbipd.exe arguments for a step (None for the rule, which isn't usbipd's).
pub fn usbipd_args(s: &Step) -> Option<Vec<String>> {
    match s {
        Step::Bind(b) => Some(vec!["bind".into(), "--busid".into(), b.busid().to_string()]),
        Step::Unbind(b) => Some(vec!["unbind".into(), "--busid".into(), b.clone()]),
        Step::UnbindGuid(g) => Some(vec!["unbind".into(), "--guid".into(), g.clone()]),
        Step::UnbindAll => Some(vec!["unbind".into(), "--all".into()]),
        Step::Rule(_) | Step::Check(_) => None,
    }
}

/// What the unelevated side tells the user about the step's exit code.
pub fn exit_text(code: Option<i32>) -> &'static str {
    match code {
        Some(EXIT_OK) => "Done.",
        Some(EXIT_NO_RULE) => "Glide couldn't put its firewall rule for usbipd in place, so it shared nothing new. A device you shared before is still shared, and other computers on the network may be able to use it: try Repair again, or stop sharing it.",
        Some(EXIT_NO_USBIPD) => "usbipd-win isn't installed.",
        Some(EXIT_PACKAGED) => "The Microsoft Store version of Glide can't change Windows Firewall or share devices yet. Use the installer (MSI) version for USB devices.",
        Some(EXIT_NEEDS_MSI) => "Glide couldn't verify its installation in Program Files. To share or stop sharing USB devices, install Glide for all users with the Windows MSI or upgrade with a newer MSI. Devices already shared are still shared.",
        Some(EXIT_USAGE) => "Glide's USB setup step didn't understand its options.",
        Some(EXIT_UNSAFE) => "usbipd-win's files or folders can be changed without administrator rights, so Glide won't run it as administrator. Reinstall usbipd-win in Program Files.",
        Some(EXIT_UNBIND_FAILED) => "usbipd-win couldn't stop sharing a device, so it may still be shared. Try again, or run usbipd unbind as administrator.",
        Some(EXIT_BIND_FAILED) => "usbipd-win couldn't share the device (a driver may be holding it). Glide's firewall rule is in place.",
        Some(EXIT_DEVICE_CHANGED) => "Another device is plugged in where the one you picked was, so Glide didn't share it. Pick the device again.",
        Some(EXIT_WSL_NOT_RUNNING) => "WSL isn't running, so Glide's firewall rule blocks WSL too. Choose Repair in the USB devices menu once WSL runs to keep usbipd attach --wsl working.",
        Some(EXIT_OTHER_SERVICE) => "The USB sharing service runs a different program from the usbipd-win Glide found, so Glide won't change anything. Reinstall usbipd-win.",
        Some(EXIT_WSL_OVERLAPS) => "WSL's network overlaps another network on this PC, so Glide's firewall rule blocks WSL too until that overlap is gone.",
        Some(EXIT_OLD_RULE_LEFT) => "Glide's new firewall rule for usbipd is in place, but Windows couldn't remove an old one. Other computers are kept out, but WSL may be too. In Windows Defender Firewall with Advanced Security, under Inbound Rules, delete the rules whose names start with “Glide removal” or “Glide: keep usbipd local (new”.",
        Some(_) => "Part of the USB setup failed.",
        None => "The USB setup step didn't finish.",
    }
}

/// One access control entry of a file or folder, as `untrusted_writer` needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ace {
    /// An allow entry (deny entries only take rights away).
    pub allow: bool,
    /// Applies only to what is created inside, not to this object.
    pub inherit_only: bool,
    pub mask: u32,
    /// The account, as a string SID.
    pub sid: String,
}

/// Rights that let an account replace or change a file, or what a folder holds: write and
/// append data (add file, add subfolder), write extended attributes, delete child, write
/// attributes, delete, write DAC, write owner, generic write and generic all.
pub const WRITE_RIGHTS: u32 = 0x0002 | 0x0004 | 0x0010 | 0x0040 | 0x0100 | 0x0001_0000 | 0x0004_0000 | 0x0008_0000 | 0x4000_0000 | 0x1000_0000;

/// An existing ancestor must be protected too. Users may add unrelated files or folders
/// there (for instance at the volume root).
pub const ANCESTOR_RIGHTS: u32 = WRITE_RIGHTS & !(0x0002 | 0x0004);

/// Accounts that may change Glide, usbipd and their folders: SYSTEM, Administrators and
/// TrustedInstaller (an administrator could change them anyway).
pub const TRUSTED_SIDS: [&str; 3] = ["S-1-5-18", "S-1-5-32-544", "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464"];

/// Who other than an administrator holds any of `rights` (`WRITE_RIGHTS` for usbipd's files and
/// folder, `ANCESTOR_RIGHTS` above it) over an object with this owner and DACL entries, or None.
/// `dacl` None is a null DACL: everyone can.
pub fn untrusted_writer(owner: &str, dacl: Option<&[Ace]>, rights: u32) -> Option<String> {
    if !TRUSTED_SIDS.contains(&owner) {
        return Some(format!("owned by {owner}"));
    }
    let Some(dacl) = dacl else { return Some("no access control list".into()) };
    dacl.iter().find(|a| a.allow && !a.inherit_only && a.mask & rights != 0 && !TRUSTED_SIDS.contains(&a.sid.as_str())).map(|a| format!("{} may change it", a.sid))
}

#[cfg(test)]
#[path = "setup/usb_elevation_tests.rs"]
mod usb_elevation_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parse_and_command_line() {
        let a = parse(&v(&["--usb-setup", "--rule", "keep-wsl", "--bind", "1-3", "1050:0407", "--bind", "1-3", "1050:0407", "--unbind", "2-1"])).unwrap();
        assert_eq!(a, SetupArgs { rule: Some(WslChoice::KeepWsl), bind: vec![Bind::new("1-3", 0x1050, 0x0407).unwrap()], unbind: v(&["2-1"]), ..Default::default() });
        assert_eq!(a.command_line(), "--usb-setup --rule keep-wsl --unbind 2-1 --bind 1-3 1050:0407");
        assert_eq!(parse(&v(&a.command_line().split(' ').collect::<Vec<_>>())).unwrap(), a);
        assert!(parse(&v(&["--usb-setup", "--bind", "1-3", "1050:0407"])).unwrap_err().contains("--rule"), "never a bind without the rule");
        for bad in [&["--usb-setup"][..], &["--usb-setup", "--bind", "1-3 & calc", "1050:0407", "--rule", "block"], &["--usb-setup", "--rule", "block", "--bind", "1-3"], &["--usb-setup", "--rule", "block", "--bind", "1-3", "1050:407"], &["--usb-setup", "--rule", "block", "--bind", "1-3", "x050:0407"], &["--usb-setup", "--rule"], &["--usb-setup", "--rule", "open"], &["--usb-setup", "--x"], &["--bind", "1-1"]] {
            assert!(parse(&v(bad)).is_err(), "{bad:?}");
        }
        assert!(parse(&v(&["--usb-setup", "--unbind-all"])).unwrap().unbind_all);
        assert!(parse(&v(&["--usb-setup", "--rule", "block"])).unwrap().rule_only(), "repair only");
        for more in [&["--bind", "1-3", "1050:0407"][..], &["--unbind", "1-3"], &["--unbind-guid", "0a1b2c3d-4e5f-6789-abcd-ef0123456789"], &["--unbind-all"]] {
            let a = parse(&v(&[&["--usb-setup", "--rule", "block"], more].concat())).unwrap();
            assert!(!a.rule_only(), "usbipd has to run as administrator: {more:?}");
        }
        assert!(!parse(&v(&["--usb-setup", "--unbind-all"])).unwrap().rule_only());
        let g = "0a1b2c3d-4e5f-6789-abcd-ef0123456789";
        let a = parse(&v(&["--usb-setup", "--unbind-guid", g])).unwrap();
        assert_eq!(a.unbind_guid, v(&[g]));
        assert_eq!(parse(&v(&a.command_line().split(' ').collect::<Vec<_>>())).unwrap(), a);
        for bad in ["{0a1b2c3d-4e5f-6789-abcd-ef0123456789}", "0a1b2c3d-4e5f-6789-abcd-ef012345678", "0a1b2c3d-4e5f-6789-abcd-ef012345678x", "0a1b2c3d 4e5f-6789-abcd-ef0123456789"] {
            assert!(!valid_guid(bad) && parse(&v(&["--usb-setup", "--unbind-guid", bad])).is_err(), "{bad}");
        }
        assert_eq!(usbipd_args(&Step::UnbindGuid(g.into())).unwrap(), v(&["unbind", "--guid", g]));
    }

    #[test]
    fn only_administrators_may_change_usbipd() {
        let ace = |allow, inherit_only, mask, sid: &str| Ace { allow, inherit_only, mask, sid: sid.into() };
        let admins = "S-1-5-32-544";
        let users = "S-1-5-32-545";
        // Program Files as installed: users may read and execute; CREATOR OWNER's full control
        // applies only to what is created inside.
        let program_files = [ace(true, false, 0x001F_01FF, "S-1-5-18"), ace(true, false, 0x001F_01FF, admins), ace(true, false, 0x0012_00A9, users), ace(true, true, 0x1000_0000, "S-1-3-0")];
        assert_eq!(untrusted_writer(admins, Some(&program_files), WRITE_RIGHTS), None);
        assert_eq!(untrusted_writer("S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464", Some(&program_files), WRITE_RIGHTS), None);
        assert!(untrusted_writer("S-1-5-21-1-2-3-1001", Some(&program_files), WRITE_RIGHTS).unwrap().contains("owned by"));
        assert!(untrusted_writer(admins, None, WRITE_RIGHTS).is_some(), "a null DACL lets everyone in");
        // Users may add files (a folder under C:\ by default) or modify: refused.
        for mask in [0x0002, 0x0004, 0x0001_0000, 0x0004_0000, 0x1000_0000, 0x4000_0000, 0x0013_01BF] {
            let mut d = program_files.to_vec();
            d.push(ace(true, false, mask, "S-1-5-11"));
            assert!(untrusted_writer(admins, Some(&d), WRITE_RIGHTS).is_some(), "{mask:#x}");
        }
        // A deny entry, or one for children only, adds nothing.
        let mut d = program_files.to_vec();
        d.extend([ace(false, false, 0x0002, users), ace(true, true, 0x0002, users)]);
        assert_eq!(untrusted_writer(admins, Some(&d), WRITE_RIGHTS), None);
        // C:\ as installed: Authenticated Users may add folders there (and modify what they
        // create). Fine above usbipd's folder, not for usbipd's own.
        let root = [ace(true, false, 0x001F_01FF, admins), ace(true, false, 0x0000_0004, "S-1-5-11"), ace(true, true, 0x0001_0000, "S-1-5-11")];
        assert_eq!(untrusted_writer("S-1-5-18", Some(&root), ANCESTOR_RIGHTS), None);
        assert!(untrusted_writer("S-1-5-18", Some(&root), WRITE_RIGHTS).is_some());
        for mask in [0x0040, 0x0001_0000, 0x0004_0000, 0x0008_0000, 0x1000_0000] {
            let d = [ace(true, false, mask, "S-1-5-11")];
            assert!(untrusted_writer("S-1-5-18", Some(&d), ANCESTOR_RIGHTS).is_some(), "{mask:#x}");
        }
    }

    #[test]
    fn binds_only_after_the_rule() {
        use std::net::Ipv4Addr;
        let a = parse(&v(&["--usb-setup", "--rule", "block", "--bind", "1-3", "1050:0407", "--bind", "1-4", "046d:c52b", "--unbind", "2-1"])).unwrap();
        let (b3, b4) = (Bind::new("1-3", 0x1050, 0x0407).unwrap(), Bind::new("1-4", 0x046d, 0xc52b).unwrap());
        let mut done = Vec::new();
        assert_eq!(run(&a, |s| { done.push(s.clone()); Ok(EXIT_OK) }, |_| {}), EXIT_OK);
        assert_eq!(done, vec![Step::Unbind("2-1".into()), Step::Rule(WslChoice::BlockAll), Step::Check(b3), Step::Bind(b3), Step::Check(b4), Step::Bind(b4)]);
        // The rule fails: nothing is bound.
        let mut done = Vec::new();
        let mut logged = Vec::new();
        let code = run(&a, |s| {
            done.push(s.clone());
            if matches!(s, Step::Rule(_)) { Err("access denied".into()) } else { Ok(EXIT_OK) }
        }, |l| logged.push(l));
        assert_eq!(code, EXIT_NO_RULE);
        assert!(!done.iter().any(|s| matches!(s, Step::Bind(_))));
        assert!(logged[0].contains("access denied"));
        // One bind fails: the others still run.
        let mut done = Vec::new();
        let code = run(&a, |s| { done.push(s.clone()); if *s == Step::Bind(b3) { Err("no such device".into()) } else { Ok(EXIT_OK) } }, |_| {});
        assert_eq!(code, EXIT_BIND_FAILED);
        assert!(done.contains(&Step::Bind(b4)));
        // Another device at 1-3 now: it isn't bound; 1-4 still is.
        let mut done = Vec::new();
        let code = run(&a, |s| { done.push(s.clone()); if *s == Step::Check(b3) { Err("045e:0000 there now".into()) } else { Ok(EXIT_OK) } }, |_| {});
        assert_eq!(code, EXIT_DEVICE_CHANGED);
        assert!(!done.contains(&Step::Bind(b3)) && done.contains(&Step::Bind(b4)));
        // An unbind fails.
        assert_eq!(run(&a, |s| if matches!(s, Step::Unbind(_)) { Err("x".into()) } else { Ok(EXIT_OK) }, |_| {}), EXIT_UNBIND_FAILED);
        // "Keep WSL working" without WSL, or overlapping another adapter: done, and the code says so.
        let k = parse(&v(&["--usb-setup", "--rule", "keep-wsl"])).unwrap();
        let wsl_ok = WslExempt::Subnet(Ipv4Addr::new(172, 27, 80, 0), 20);
        for (wsl, old_left, want) in [
            (WslExempt::NotRunning, false, EXIT_WSL_NOT_RUNNING),
            (WslExempt::Unreadable, false, EXIT_WSL_NOT_RUNNING),
            (WslExempt::Overlaps, false, EXIT_WSL_OVERLAPS),
            (wsl_ok, false, EXIT_OK),
            // An old rule that blocks everything may be left beside the new one.
            (wsl_ok, true, EXIT_OLD_RULE_LEFT),
        ] {
            let c = rule_done(WslChoice::KeepWsl, wsl, old_left);
            assert_eq!((c, run(&k, |_| Ok(c), |_| {})), (want, want), "{wsl:?} {old_left}");
            assert_eq!(is_caveat(c), c != EXIT_OK);
        }
        assert_eq!(rule_done(WslChoice::BlockAll, WslExempt::NotRunning, false), EXIT_OK);
        // The rule's caveat doesn't stop the binds, and a failure comes first.
        let rule = |s: &Step| if matches!(s, Step::Rule(_)) { EXIT_WSL_NOT_RUNNING } else { EXIT_OK };
        assert_eq!(run(&a, |s| Ok(rule(s)), |_| {}), EXIT_WSL_NOT_RUNNING);
        assert_eq!(run(&a, |s| if *s == Step::Bind(b3) { Err("x".into()) } else { Ok(rule(s)) }, |_| {}), EXIT_BIND_FAILED);
        assert_eq!(usbipd_args(&Step::Bind(b3)).unwrap(), v(&["bind", "--busid", "1-3"]));
        assert_eq!(usbipd_args(&Step::Check(b3)), None);
        for c in [EXIT_FAILED, EXIT_UNBIND_FAILED, EXIT_BIND_FAILED, EXIT_DEVICE_CHANGED, EXIT_WSL_NOT_RUNNING, EXIT_OTHER_SERVICE, EXIT_WSL_OVERLAPS, EXIT_OLD_RULE_LEFT] {
            assert!(!exit_text(Some(c)).contains("log"), "{c}");
        }
        assert_eq!(usbipd_args(&Step::UnbindAll).unwrap(), v(&["unbind", "--all"]));
        assert_eq!(usbipd_args(&Step::Rule(WslChoice::BlockAll)), None);
        let no_rule = exit_text(Some(EXIT_NO_RULE));
        assert!(no_rule.contains("shared nothing new") && no_rule.contains("before is still shared"), "an earlier share may be open: {no_rule}");
    }
}
