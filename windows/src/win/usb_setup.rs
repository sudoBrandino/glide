//! usbipd-win on this PC (USB_REDIRECTION.md §4.2, §5): where it is installed, Glide's block rule
//! for it (read and written through `INetFwPolicy2`, never PowerShell or netsh), WSL's subnet, and
//! `Glide.exe --usb-setup …`, the elevated step (`usb::setup` has its command line and order).
//!
//! Everything here but `setup_main` runs unelevated: reading the rules, the firewall state, the
//! adapters and `usbipd state` needs no administrator rights.

use std::net::Ipv4Addr;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};

use windows::core::{w, Interface, BSTR, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::NetworkManagement::WindowsFirewall::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Ole::IEnumVARIANT;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY};
use windows::Win32::System::Variant::{VariantClear, VARIANT, VT_DISPATCH, VT_EMPTY, VT_NULL};

use super::firewall::{expand, Com};
use crate::usb::fwrule::{self, Remote, RuleStatus, RuleView, WslChoice};
use crate::usb::setup::{self as logic, SetupArgs, Step};
use crate::usb::usbipd;

/// No console window for usbipd.exe.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// usbipd.exe as its installer recorded it (`HKLM\SOFTWARE\usbipd-win`, `APPLICATIONFOLDER`),
/// else in the default folder. None: usbipd-win isn't installed.
pub fn usbipd_exe() -> Option<PathBuf> {
    let key: Vec<u16> = usbipd::INSTALL_KEY.encode_utf16().chain([0]).collect();
    let mut buf = vec![0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    // SAFETY: `key` is NUL-terminated; `buf` holds `len` bytes.
    let r = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, PCWSTR(key.as_ptr()), w!("APPLICATIONFOLDER"), RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY, None, Some(buf.as_mut_ptr().cast()), Some(&mut len)) };
    let from_registry = (r == ERROR_SUCCESS).then(|| {
        let s = String::from_utf16_lossy(&buf[..(len as usize / 2).min(buf.len())]);
        PathBuf::from(s.trim_end_matches('\0')).join("usbipd.exe")
    });
    let default = std::env::var_os("ProgramFiles").map(|p| PathBuf::from(p).join("usbipd-win").join("usbipd.exe"));
    [from_registry, default].into_iter().flatten().find(|p| p.is_absolute() && p.is_file())
}

/// `winget.exe` (App Installer), if this user has it.
pub fn winget_exe() -> Option<PathBuf> {
    let p = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(r"Microsoft\WindowsApps\winget.exe");
    p.exists().then_some(p)
}

/// Runs usbipd.exe (by its absolute path, no window) with `args`. Ok(stdout) when it exits 0.
pub fn run_usbipd(exe: &Path, args: &[&str]) -> Result<String, String> {
    let out = std::process::Command::new(exe).args(args).creation_flags(CREATE_NO_WINDOW).stdin(std::process::Stdio::null()).output().map_err(|e| format!("can't run usbipd: {e}"))?;
    match out.status.code() {
        Some(0) => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
        Some(usbipd::EXIT_ACCESS_DENIED) => Err("usbipd needs administrator rights for that".into()),
        code => {
            let err = String::from_utf8_lossy(&out.stderr);
            let err = err.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
            Err(format!("usbipd {} exited with {code:?}{}{err}", args.first().unwrap_or(&""), if err.is_empty() { "" } else { ": " }))
        }
    }
}

/// `usbipd state`, parsed.
pub fn state(exe: &Path) -> Result<usbipd::State, String> {
    usbipd::parse_state(&run_usbipd(exe, &["state"])?)
}

/// WSL's subnet: the first IPv4 address of the `vEthernet (WSL…)` adapter and its prefix. None
/// when WSL isn't running (the adapter comes and goes with it) or uses mirrored networking.
pub fn wsl_subnet() -> Option<(Ipv4Addr, u8)> {
    use windows::Win32::NetworkManagement::IpHelper::*;
    use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size = 16 * 1024u32;
    for _ in 0..3 {
        // u64 elements: the list is 8-byte aligned.
        let mut buf = vec![0u64; size as usize / 8 + 1];
        let first = buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        // SAFETY: `buf` holds `size` bytes.
        let r = unsafe { GetAdaptersAddresses(AF_INET.0 as u32, flags, None, Some(first), &mut size) };
        if r == ERROR_BUFFER_OVERFLOW.0 {
            continue;
        }
        if r != ERROR_SUCCESS.0 {
            return None;
        }
        // SAFETY: on success the list lives in `buf`, linked by `Next`, ending in null.
        unsafe {
            let mut a = first;
            while !a.is_null() {
                let name = (*a).FriendlyName.to_string().unwrap_or_default();
                if name.starts_with("vEthernet (WSL") {
                    let mut u = (*a).FirstUnicastAddress;
                    while !u.is_null() {
                        let sa = (*u).Address.lpSockaddr;
                        if !sa.is_null() && (*sa).sa_family == AF_INET {
                            let b = (*sa.cast::<SOCKADDR_IN>()).sin_addr.S_un.S_un_b;
                            return Some((Ipv4Addr::new(b.s_b1, b.s_b2, b.s_b3, b.s_b4), (*u).OnLinkPrefixLength));
                        }
                        u = (*u).Next;
                    }
                }
                a = (*a).Next;
            }
        }
        return None;
    }
    None
}

fn policy() -> Result<INetFwPolicy2, String> {
    // SAFETY: COM is initialised by the caller (`Com::init`).
    unsafe { CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER) }.map_err(|e| format!("Windows Firewall: {e}"))
}

fn read_rule(r: &INetFwRule) -> RuleView {
    // SAFETY: plain property reads on a live rule.
    unsafe {
        let s = |v: windows::core::Result<BSTR>| v.map(|b| String::from_utf16_lossy(&b)).unwrap_or_default();
        let interfaces = r.Interfaces().is_ok_and(|mut v| {
            let vt = v.Anonymous.Anonymous.vt;
            let _ = VariantClear(&mut v);
            vt != VT_EMPTY && vt != VT_NULL
        });
        RuleView {
            enabled: r.Enabled().is_ok_and(|b| b.as_bool()),
            inbound: r.Direction().is_ok_and(|d| d == NET_FW_RULE_DIR_IN),
            allow: r.Action().is_ok_and(|a| a == NET_FW_ACTION_ALLOW),
            app: expand(&s(r.ApplicationName())),
            service: s(r.ServiceName()),
            protocol: r.Protocol().unwrap_or(-1),
            local_ports: s(r.LocalPorts()),
            local_addresses: s(r.LocalAddresses()),
            interface_types: s(r.InterfaceTypes()),
            interfaces,
            profiles: r.Profiles().map(|p| p as u32).unwrap_or(0),
            remote_addresses: s(r.RemoteAddresses()),
        }
    }
}

/// Every rule named `fwrule::RULE_NAME`, with its COM object.
fn glide_rules(policy: &INetFwPolicy2) -> Result<Vec<(RuleView, INetFwRule)>, String> {
    let mut out = Vec::new();
    // SAFETY: enumerating the live rule collection; each VARIANT is cleared after use.
    unsafe {
        let list = policy.Rules().map_err(|e| format!("Windows Firewall rules: {e}"))?;
        let items: IEnumVARIANT = list._NewEnum().and_then(|u| u.cast()).map_err(|e| format!("Windows Firewall rules: {e}"))?;
        loop {
            let mut v = [VARIANT::default()];
            let mut got = 0u32;
            if items.Next(&mut v, &mut got) != S_OK || got == 0 {
                break;
            }
            let inner = &v[0].Anonymous.Anonymous;
            let rule = if inner.vt == VT_DISPATCH { inner.Anonymous.pdispVal.as_ref().and_then(|d| d.cast::<INetFwRule>().ok()) } else { None };
            let _ = VariantClear(&mut v[0]);
            if let Some(r) = rule {
                if r.Name().is_ok_and(|n| String::from_utf16_lossy(&n) == fwrule::RULE_NAME) {
                    out.push((read_rule(&r), r));
                }
            }
        }
    }
    Ok(out)
}

/// Windows Firewall is on for every profile of the networks this PC is on now.
fn firewall_on(policy: &INetFwPolicy2) -> bool {
    // SAFETY: plain property reads.
    unsafe {
        let Ok(current) = policy.CurrentProfileTypes() else { return false };
        [NET_FW_PROFILE2_DOMAIN, NET_FW_PROFILE2_PRIVATE, NET_FW_PROFILE2_PUBLIC]
            .into_iter()
            .filter(|p| current & p.0 != 0)
            .all(|p| policy.get_FirewallEnabled(p).is_ok_and(|b| b.as_bool()))
    }
}

/// Whether Glide's rule keeps usbipd at `exe` local now (`fwrule::check`).
pub fn rule_status(exe: &Path) -> Result<RuleStatus, String> {
    let _com = Com::init();
    let policy = policy()?;
    let rules: Vec<RuleView> = glide_rules(&policy)?.into_iter().map(|(v, _)| v).collect();
    Ok(fwrule::check(&rules, &exe.to_string_lossy(), firewall_on(&policy), wsl_subnet()))
}

/// Replaces Glide's rule(s) with one for `exe`, then reads it back. Elevated only.
fn add_rule(exe: &Path, choice: WslChoice) -> Result<(), String> {
    let _com = Com::init();
    let policy = policy()?;
    let wsl = wsl_subnet();
    let remote = match (choice, wsl) {
        (WslChoice::KeepWsl, Some((a, p))) => {
            let (net, p) = fwrule::subnet(a, p);
            Remote::AllExcept(net, p)
        }
        (WslChoice::KeepWsl, None) => {
            crate::viewer_log!("usb setup: WSL isn't running, so the rule blocks everything (Repair once it runs to keep it working)");
            Remote::All
        }
        (WslChoice::BlockAll, _) => Remote::All,
    };
    let want = RuleView::glide(&exe.to_string_lossy(), remote);
    // SAFETY: COM calls on live objects.
    unsafe {
        let list = policy.Rules().map_err(|e| format!("Windows Firewall rules: {e}"))?;
        // Renamed first so that Remove, which goes by name, takes exactly that rule.
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or_default();
        for (n, (_, r)) in glide_rules(&policy)?.into_iter().enumerate() {
            let unique = BSTR::from(format!("Glide removal {}-{stamp}-{n}", std::process::id()));
            r.SetName(&unique).and_then(|_| list.Remove(&unique)).map_err(|e| format!("can't replace the old rule: {e}"))?;
        }
        let r: INetFwRule = CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
        let set = || -> windows::core::Result<()> {
            r.SetName(&BSTR::from(fwrule::RULE_NAME))?;
            r.SetDescription(&BSTR::from(fwrule::RULE_DESCRIPTION))?;
            r.SetApplicationName(&BSTR::from(want.app.as_str()))?;
            r.SetDirection(NET_FW_RULE_DIR_IN)?;
            r.SetAction(NET_FW_ACTION_BLOCK)?;
            r.SetProtocol(NET_FW_IP_PROTOCOL_ANY.0)?;
            r.SetRemoteAddresses(&BSTR::from(want.remote_addresses.as_str()))?;
            r.SetInterfaceTypes(&BSTR::from("All"))?;
            r.SetProfiles(NET_FW_PROFILE2_ALL.0)?;
            r.SetEnabled(VARIANT_TRUE)?;
            list.Add(&r)
        };
        set().map_err(|e| format!("can't add the rule: {e}"))?;
    }
    let rules: Vec<RuleView> = glide_rules(&policy)?.into_iter().map(|(v, _)| v).collect();
    match fwrule::check(&rules, &want.app, firewall_on(&policy), wsl) {
        RuleStatus::Effective => Ok(()),
        // The rule was made for no WSL; Repair once it runs.
        RuleStatus::WslMoved if choice == WslChoice::KeepWsl && wsl.is_none() => Ok(()),
        s => Err(s.describe()),
    }
}

/// `Glide.exe --usb-setup …` (elevated). Returns the exit code (`usb::setup::EXIT_*`).
pub fn setup_main(argv: &[String]) -> i32 {
    crate::viewer_log::start_as("app.log", &format!("Glide {}: USB setup (administrator)", env!("CARGO_PKG_VERSION")));
    if super::packaged::is_packaged() {
        crate::viewer_log!("usb setup: not available in the Microsoft Store package");
        return logic::EXIT_PACKAGED;
    }
    let args: SetupArgs = match logic::parse(argv) {
        Ok(a) => a,
        Err(e) => {
            crate::viewer_log!("usb setup: {e}");
            return logic::EXIT_USAGE;
        }
    };
    let Some(exe) = usbipd_exe() else {
        crate::viewer_log!("usb setup: usbipd-win isn't installed");
        return logic::EXIT_NO_USBIPD;
    };
    crate::viewer_log!("usb setup: {} (usbipd at {})", args.command_line(), exe.display());
    let code = logic::run(
        &args,
        |step| match step {
            Step::Rule(choice) => add_rule(&exe, *choice),
            s => {
                let a = logic::usbipd_args(s).unwrap_or_default();
                run_usbipd(&exe, &a.iter().map(String::as_str).collect::<Vec<_>>()).map(|_| ())
            }
        },
        |line| crate::viewer_log!("{line}"),
    );
    crate::viewer_log!("usb setup: exit {code} ({})", logic::exit_text(Some(code)));
    code
}

/// Runs `--usb-setup` with `args` elevated (one UAC prompt owned by `owner`) and waits for it.
/// Ok(()) when it succeeded, else what to tell the user.
pub fn elevate(owner: HWND, args: &SetupArgs) -> Result<(), String> {
    let p = super::firewall::elevate(owner, &args.command_line()).map_err(|e| e.replace("firewall step", "USB setup step"))?;
    match p.wait() {
        Some(logic::EXIT_OK) => Ok(()),
        code => Err(logic::exit_text(code).to_string()),
    }
}
