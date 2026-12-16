//! usbipd-win on this PC (USB_REDIRECTION.md §4.2, §5): where it is installed, Glide's block rule
//! for it (read and written through `INetFwPolicy2`, never PowerShell or netsh), WSL's subnet, and
//! `Glide.exe --usb-setup …`, the elevated step (`usb::setup` has its command line and order).
//!
//! Everything here but `setup_main` runs unelevated: reading the rules, the firewall state, the
//! adapters and `usbipd state` needs no administrator rights.
//!
//! usbipd.exe is found the same way on both sides, from what only an administrator can change:
//! the folder its installer recorded in HKLM, else the Program Files known folder (never an
//! environment variable, which the user controls). The elevated step also refuses to run it unless
//! it and the folders above it belong to administrators and only they may change them.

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
use crate::usb::fwrule::{self, Firewall, Remote, RuleStatus, RuleView, WslChoice};
use crate::usb::setup::{self as logic, SetupArgs, Step};
use crate::usb::usbipd;

/// No console window for usbipd.exe.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// usbipd.exe as its installer recorded it (`HKLM\SOFTWARE\usbipd-win`, `APPLICATIONFOLDER`),
/// else in `usbipd-win` under the Program Files known folder. None: usbipd-win isn't installed.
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
    let default = program_files().map(|p| p.join("usbipd-win").join("usbipd.exe"));
    [from_registry, default].into_iter().flatten().find(|p| p.is_absolute() && p.is_file())
}

/// The Program Files known folder (from HKLM, not `%ProgramFiles%`).
fn program_files() -> Option<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_ProgramFiles, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    // SAFETY: the returned string is freed with CoTaskMemFree.
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

/// The owner and DACL of a file or folder, as string SIDs (`usb::setup::untrusted_writer`).
fn security(path: &Path) -> Result<(String, Option<Vec<logic::Ace>>), String> {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Authorization::{ConvertSidToStringSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT};
    use windows::Win32::Security::{GetAce, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID};
    const INHERIT_ONLY_ACE: u8 = 0x08;
    let wide: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().chain([0]).collect();
    let sid_string = |sid: PSID| -> String {
        let mut out = PWSTR::null();
        // SAFETY: `sid` points into the descriptor; the string is freed with LocalFree.
        unsafe {
            if ConvertSidToStringSidW(sid, &mut out).is_err() {
                return "?".into();
            }
            let s = out.to_string().unwrap_or_else(|_| "?".into());
            let _ = LocalFree(Some(HLOCAL(out.0.cast())));
            s
        }
    };
    let (mut owner, mut dacl, mut sd) = (PSID::default(), std::ptr::null_mut::<ACL>(), PSECURITY_DESCRIPTOR::default());
    // SAFETY: out-pointers to locals; the descriptor is freed with LocalFree below.
    let r = unsafe { GetNamedSecurityInfoW(PCWSTR(wide.as_ptr()), SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION, Some(&mut owner), None, Some(&mut dacl), None, &mut sd) };
    if r != ERROR_SUCCESS {
        return Err(format!("can't read the permissions of {}: error {}", path.display(), r.0));
    }
    let owner_s = sid_string(owner);
    let aces = std::ptr::NonNull::new(dacl).map(|dacl_nn| {
        // SAFETY: `dacl` is non-null and points into the descriptor, valid until it is freed.
        let n = unsafe { dacl_nn.as_ref().AceCount };
        (0..u32::from(n))
            .map(|i| {
                let mut ace = std::ptr::null_mut();
                // SAFETY: i < AceCount; ACCESS_ALLOWED_ACE and ACCESS_DENIED_ACE (and their callback
                // forms) are a header, the mask, then the SID.
                unsafe {
                    if GetAce(dacl, i, &mut ace).is_err() {
                        return logic::Ace { allow: true, inherit_only: false, mask: u32::MAX, sid: "?".into() };
                    }
                    let Some(ace) = std::ptr::NonNull::new(ace.cast::<u8>()) else {
                        return logic::Ace { allow: true, inherit_only: false, mask: u32::MAX, sid: "?".into() };
                    };
                    let h = ace.cast::<ACE_HEADER>().read_unaligned();
                    let mask = ace.add(4).cast::<u32>().read_unaligned();
                    match h.AceType {
                        // Allowed, allowed callback.
                        0 | 9 => logic::Ace { allow: true, inherit_only: h.AceFlags & INHERIT_ONLY_ACE != 0, mask, sid: sid_string(PSID(ace.add(8).as_ptr().cast())) },
                        // Denied, denied callback: they only take rights away.
                        1 | 10 => logic::Ace { allow: false, inherit_only: false, mask, sid: String::new() },
                        // Anything else isn't expected on a file: treat it as a stranger's write.
                        _ => logic::Ace { allow: true, inherit_only: false, mask: u32::MAX, sid: "?".into() },
                    }
                }
            })
            .collect()
    });
    // SAFETY: allocated by GetNamedSecurityInfoW.
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }
    Ok((owner_s, aces))
}

/// usbipd.exe, its folder and the folder above that may be changed only by administrators (else
/// anyone who can change them could get their program run by the elevated step).
pub fn check_safe(exe: &Path) -> Result<(), String> {
    for p in [Some(exe), exe.parent(), exe.parent().and_then(Path::parent)].into_iter().flatten() {
        let (owner, dacl) = security(p)?;
        if let Some(why) = logic::untrusted_writer(&owner, dacl.as_deref()) {
            return Err(format!("{}: {why}", p.display()));
        }
    }
    Ok(())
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

/// Windows Firewall's state for the networks this PC is on now: on for every current profile,
/// and whether Group Policy keeps local rules from applying.
fn firewall(policy: &INetFwPolicy2) -> Firewall {
    // SAFETY: plain property reads.
    unsafe {
        let on = policy.CurrentProfileTypes().is_ok_and(|current| {
            [NET_FW_PROFILE2_DOMAIN, NET_FW_PROFILE2_PRIVATE, NET_FW_PROFILE2_PUBLIC]
                .into_iter()
                .filter(|p| current & p.0 != 0)
                .all(|p| policy.get_FirewallEnabled(p).is_ok_and(|b| b.as_bool()))
        });
        // NET_FW_MODIFY_STATE_INBOUND_BLOCKED ("block all incoming connections") blocks usbipd
        // too, so only the Group Policy override voids the rule.
        let gp_override = policy.LocalPolicyModifyState().map_or(true, |m| m == NET_FW_MODIFY_STATE_GP_OVERRIDE);
        Firewall { on, gp_override }
    }
}

/// Whether Glide's rule keeps usbipd at `exe` local now (`fwrule::check`).
pub fn rule_status(exe: &Path) -> Result<RuleStatus, String> {
    let _com = Com::init();
    let policy = policy()?;
    let rules: Vec<RuleView> = glide_rules(&policy)?.into_iter().map(|(v, _)| v).collect();
    Ok(fwrule::check(&rules, &exe.to_string_lossy(), firewall(&policy), wsl_subnet()))
}

/// Replaces Glide's rule(s) with one for `exe`, then reads it back. Elevated only. The new rule is
/// added (under a temporary name) before the old ones are removed, so usbipd is never left
/// without a block rule meanwhile.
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
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or_default();
        let temp = BSTR::from(format!("{} (new {}-{stamp})", fwrule::RULE_NAME, std::process::id()));
        let old = glide_rules(&policy)?;
        let r: INetFwRule = CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
        let set = || -> windows::core::Result<()> {
            r.SetName(&temp)?;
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
        // Renamed first so that Remove, which goes by name, takes exactly that rule.
        for (n, (_, o)) in old.into_iter().enumerate() {
            let unique = BSTR::from(format!("Glide removal {}-{stamp}-{n}", std::process::id()));
            o.SetName(&unique).and_then(|_| list.Remove(&unique)).map_err(|e| format!("can't replace the old rule: {e}"))?;
        }
        r.SetName(&BSTR::from(fwrule::RULE_NAME)).map_err(|e| format!("can't name the rule: {e}"))?;
    }
    let rules: Vec<RuleView> = glide_rules(&policy)?.into_iter().map(|(v, _)| v).collect();
    match fwrule::check(&rules, &want.app, firewall(&policy), wsl) {
        RuleStatus::Effective => Ok(()),
        // The rule was made for no WSL; Repair once it runs.
        RuleStatus::WslMoved if choice == WslChoice::KeepWsl && wsl.is_none() => Ok(()),
        s => Err(s.describe()),
    }
}

/// The usbipd service's process id, while it runs (Service Control Manager, unelevated).
pub fn usbipd_pid() -> Result<u32, String> {
    use windows::Win32::System::Services::*;
    let name: Vec<u16> = usbipd::SERVICE.encode_utf16().chain([0]).collect();
    // SAFETY: handles are closed below; the buffer is SERVICE_STATUS_PROCESS-sized.
    unsafe {
        let scm = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), 0x0001 /* SC_MANAGER_CONNECT */).map_err(|e| format!("can't read services ({e})"))?;
        let svc = OpenServiceW(scm, PCWSTR(name.as_ptr()), 0x0004 /* SERVICE_QUERY_STATUS */);
        let r = svc.as_ref().map_err(|e| format!("the USB sharing service isn't installed ({e})")).and_then(|&h| {
            let mut buf = [0u8; 64];
            let mut need = 0u32;
            QueryServiceStatusEx(h, SC_STATUS_PROCESS_INFO, Some(&mut buf), &mut need).map_err(|e| e.to_string())?;
            let word = |at: usize| u32::from_ne_bytes([buf[at], buf[at + 1], buf[at + 2], buf[at + 3]]);
            // SERVICE_STATUS_PROCESS: dwCurrentState at 4 (4 = running), dwProcessId at 28.
            match (word(4), word(28)) {
                (4, pid) if pid != 0 => Ok(pid),
                _ => Err("the USB sharing service isn't running".to_string()),
            }
        });
        if let Ok(h) = svc {
            let _ = CloseServiceHandle(h);
        }
        let _ = CloseServiceHandle(scm);
        r
    }
}

/// This PC's TCP endpoints with their processes (IPv4, and IPv6 rows for `::` and IPv4-mapped
/// addresses, where a dual-stack listener shows up), for `usbipd::usbipd_port` and `server_pid`.
pub fn tcp_rows() -> Vec<usbipd::TcpRow> {
    use std::net::Ipv6Addr;
    use windows::Win32::NetworkManagement::IpHelper::*;
    const AF_INET: u32 = 2;
    const AF_INET6: u32 = 23;
    const LISTEN: u32 = 2;
    let table = |af: u32, row: usize| -> Vec<u8> {
        for _ in 0..4 {
            let mut size = 0u32;
            // SAFETY: a size query, then a buffer of that size.
            unsafe { GetExtendedTcpTable(None, &mut size, false, af, TCP_TABLE_OWNER_PID_ALL, 0) };
            let mut buf = vec![0u32; (size as usize).div_ceil(4) + row];
            let mut len = (buf.len() * 4) as u32;
            let r = unsafe { GetExtendedTcpTable(Some(buf.as_mut_ptr().cast()), &mut len, false, af, TCP_TABLE_OWNER_PID_ALL, 0) };
            if r == ERROR_SUCCESS.0 {
                let bytes: Vec<u8> = buf.iter().flat_map(|w| w.to_ne_bytes()).collect();
                return bytes[..(len as usize).min(bytes.len())].to_vec();
            }
            if r != ERROR_INSUFFICIENT_BUFFER.0 {
                break;
            }
        }
        Vec::new()
    };
    let word = |b: &[u8], at: usize| u32::from_ne_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
    let port = |w: u32| u16::from_be((w & 0xFFFF) as u16);
    let mut rows = Vec::new();
    let t4 = table(AF_INET, 24);
    if t4.len() >= 4 {
        let n = word(&t4, 0) as usize;
        for r in t4[4..].chunks_exact(24).take(n) {
            // MIB_TCPROW_OWNER_PID: state, local addr, local port, remote addr, remote port, pid.
            let addr = |at: usize| Ipv4Addr::from(word(r, at).to_ne_bytes());
            rows.push(usbipd::TcpRow { local: (addr(4), port(word(r, 8))), remote: (addr(12), port(word(r, 16))), pid: word(r, 20), listening: word(r, 0) == LISTEN });
        }
    }
    let t6 = table(AF_INET6, 56);
    if t6.len() >= 4 {
        let n = word(&t6, 0) as usize;
        let v4 = |b: &[u8]| -> Option<Ipv4Addr> {
            let a = Ipv6Addr::from(<[u8; 16]>::try_from(b).ok()?);
            if a.is_unspecified() {
                Some(Ipv4Addr::UNSPECIFIED)
            } else {
                a.to_ipv4_mapped()
            }
        };
        for r in t6[4..].chunks_exact(56).take(n) {
            // MIB_TCP6ROW_OWNER_PID: local addr, scope, port, remote addr, scope, port, state, pid.
            let (Some(local), Some(remote)) = (v4(&r[0..16]), v4(&r[24..40])) else { continue };
            rows.push(usbipd::TcpRow { local: (local, port(word(r, 20))), remote: (remote, port(word(r, 44))), pid: word(r, 52), listening: word(r, 48) == LISTEN });
        }
    }
    rows
}

/// `Glide.exe --usb-setup …` (elevated). Returns the exit code (`usb::setup::EXIT_*`).
///
/// It writes no log file: as administrator, opening or rotating a file in the user's own
/// `%LOCALAPPDATA%` could be redirected by a link. What it logs goes to stderr only (a terminal
/// that started it), and the unelevated side reports the exit code.
pub fn setup_main(argv: &[String]) -> i32 {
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
    if let Err(e) = check_safe(&exe) {
        crate::viewer_log!("usb setup: won't run usbipd as administrator: {e}");
        return logic::EXIT_UNSAFE;
    }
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

/// Runs `--usb-setup` with `args` elevated (one UAC prompt owned by `owner`) and waits for it, at
/// most a minute (`Elevated::wait`; past that it reports that the step didn't finish). Ok(())
/// when it succeeded, else what to tell the user. The Store package says why at once, with no
/// prompt.
pub fn elevate(owner: HWND, args: &SetupArgs) -> Result<(), String> {
    if super::packaged::is_packaged() {
        return Err(logic::exit_text(Some(logic::EXIT_PACKAGED)).to_string());
    }
    let p = super::firewall::elevate(owner, &args.command_line()).map_err(|e| e.replace("firewall step", "USB setup step"))?;
    match p.wait() {
        Some(logic::EXIT_OK) => Ok(()),
        code => Err(logic::exit_text(code).to_string()),
    }
}
