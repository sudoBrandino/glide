//! usbipd-win on this PC (USB_REDIRECTION.md §4.2, §5): where it is installed, Glide's block rule
//! for it (read and written through `INetFwPolicy2`, never PowerShell or netsh), WSL's subnet, and
//! the step that needs an administrator (`usb::setup` has its options and order).
//!
//! That step runs one of two ways, each with one UAC prompt (`elevate`). Adding or repairing the
//! rule alone goes through Windows' own elevated firewall object, with no Glide code running as
//! administrator (`firewall::elevated_policy`). Sharing or unsharing a device needs usbipd.exe as
//! administrator, so only the checked MSI copy runs `Glide.exe --usb-setup …` elevated (`setup_main`).
//!
//! Everything else here runs unelevated: reading the rules, the firewall state, the adapters and
//! `usbipd state` needs no administrator rights.
//!
//! usbipd.exe is found the same way on both sides, from what only an administrator can change:
//! the folder its installer recorded in HKLM, else the Program Files known folder (never an
//! environment variable, which the user controls). The elevated step also refuses to run it unless
//! it and the folders above it belong to administrators and only they may change them.

use std::net::Ipv4Addr;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};

use windows::core::{w, Interface, BSTR, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::NetworkManagement::WindowsFirewall::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Ole::IEnumVARIANT;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_NOEXPAND, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY};
use windows::Win32::System::Variant::{VariantClear, VARIANT, VT_DISPATCH, VT_EMPTY, VT_NULL};

use super::firewall::{elevated_policy, expand, Com};
use crate::usb::fwrule::{self, Adapters, Firewall, Remote, RuleStatus, RuleView, WslChoice, WslExempt};
use crate::usb::setup::{self as logic, SetupArgs, Step};
use crate::usb::usbipd;

/// No console window for usbipd.exe.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// A literal installer path in the machine's 64-bit view. Never expand the user's variables.
fn install_dir(key: &str, name: PCWSTR) -> Option<String> {
    let key: Vec<u16> = key.encode_utf16().chain([0]).collect();
    let mut buf = vec![0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    let flags = RRF_RT_REG_SZ | RRF_NOEXPAND | RRF_SUBKEY_WOW6464KEY;
    // SAFETY: both names are NUL-terminated and `buf` holds `len` bytes.
    let r = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, PCWSTR(key.as_ptr()), name, flags, None, Some(buf.as_mut_ptr().cast()), Some(&mut len)) };
    if r != ERROR_SUCCESS || !len.is_multiple_of(2) {
        return None;
    }
    let s = String::from_utf16(buf.get(..len as usize / 2)?.strip_suffix(&[0])?).ok()?;
    (!s.contains('\0')).then_some(s)
}

/// usbipd.exe as its installer recorded it (`HKLM\SOFTWARE\usbipd-win`, `APPLICATIONFOLDER`),
/// else in `usbipd-win` under the Program Files known folder. None: usbipd-win isn't installed.
pub fn usbipd_exe() -> Option<PathBuf> {
    let from_registry = install_dir(usbipd::INSTALL_KEY, w!("APPLICATIONFOLDER")).map(|s| PathBuf::from(s).join("usbipd.exe"));
    let default = program_files().map(|p| p.join("usbipd-win").join("usbipd.exe"));
    [from_registry, default].into_iter().flatten().find(|p| p.to_str().is_some_and(logic::install::local_path) && p.is_file())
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
fn security(file: &std::fs::File) -> Result<(String, Option<Vec<logic::Ace>>), String> {
    use std::os::windows::io::AsRawHandle;
    use windows::core::PWSTR;
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Authorization::{ConvertSidToStringSidW, GetSecurityInfo, SE_FILE_OBJECT};
    use windows::Win32::Security::{GetAce, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID};
    const INHERIT_ONLY_ACE: u8 = 0x08;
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
    // SAFETY: the file stays open, out-pointers are to locals and the descriptor is freed below.
    let r = unsafe { GetSecurityInfo(HANDLE(file.as_raw_handle()), SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION, Some(&mut owner), None, Some(&mut dacl), None, Some(&mut sd)) };
    if r != ERROR_SUCCESS {
        return Err(format!("can't read permissions: error {}", r.0));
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
    // SAFETY: allocated by GetSecurityInfo.
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }
    Ok((owner_s, aces))
}

/// The limit per installation (usbipd has about a hundred files).
const CHECK_MAX: usize = 4000;

/// Read the attributes and permissions of the very same object, without following even
/// a junction. Only the executable needs to stay open for reading through launch.
fn checked_file(path: &Path, rights: u32, executable: bool) -> Result<std::fs::File, String> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, READ_CONTROL};
    let mut open = std::fs::File::options();
    if executable {
        open.read(true).share_mode(FILE_SHARE_READ.0).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
    } else {
        open.access_mode(READ_CONTROL.0 | FILE_READ_ATTRIBUTES.0)
            .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0);
    }
    let file = open.open(path).map_err(|e| format!("can't open {}: {e}", path.display()))?;
    let meta = file.metadata().map_err(|e| format!("can't inspect {}: {e}", path.display()))?;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(format!("{}: a reparse point", path.display()));
    }
    let (owner, dacl) = security(&file)?;
    if let Some(why) = logic::untrusted_writer(&owner, dacl.as_deref(), rights) {
        return Err(format!("{}: {why}", path.display()));
    }
    Ok(file)
}

/// Check Glide or usbipd from the volume root down, including the whole folder Windows could
/// load libraries from. Keep the executable open without write or delete sharing.
pub fn check_safe(exe: &Path) -> Result<std::fs::File, String> {
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows::Win32::System::WindowsProgramming::DRIVE_FIXED;

    if !exe.to_str().is_some_and(logic::install::local_path) {
        return Err("expected an absolute path on a local drive".into());
    }
    let dir = exe.parent().ok_or("missing installation folder")?;
    let ancestors: Vec<_> = dir.ancestors().collect();
    let root: Vec<u16> = ancestors.last().ok_or("missing drive root")?.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: `root` holds the NUL-terminated drive root.
    if unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } != DRIVE_FIXED {
        return Err("the installation needs a fixed local drive".into());
    }
    for &p in ancestors.iter().rev() {
        checked_file(p, if p == dir { logic::WRITE_RIGHTS } else { logic::ANCESTOR_RIGHTS }, false)?;
    }
    let locked = checked_file(exe, logic::WRITE_RIGHTS, true)?;
    let mut todo = vec![dir.to_path_buf()];
    let mut seen = 0usize;
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).map_err(|e| format!("can't list {}: {e}", d.display()))? {
            let e = e.map_err(|e| format!("can't list {}: {e}", d.display()))?;
            seen += 1;
            if seen > CHECK_MAX {
                return Err(format!("{} holds too many files to check", dir.display()));
            }
            let p = e.path();
            checked_file(&p, logic::WRITE_RIGHTS, false)?;
            if e.file_type().map_err(|e| e.to_string())?.is_dir() {
                todo.push(p);
            }
        }
    }
    Ok(locked)
}

/// The program the usbipd service runs (its configuration, unelevated).
pub fn service_exe() -> Result<PathBuf, String> {
    use windows::Win32::System::Services::*;
    let name: Vec<u16> = usbipd::SERVICE.encode_utf16().chain([0]).collect();
    // SAFETY: handles are closed below; the buffer is sized by the first call and 8-aligned.
    unsafe {
        let scm = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), 0x0001 /* SC_MANAGER_CONNECT */).map_err(|e| format!("can't read services ({e})"))?;
        let svc = OpenServiceW(scm, PCWSTR(name.as_ptr()), 0x0001 /* SERVICE_QUERY_CONFIG */);
        let r = svc.as_ref().map_err(|e| format!("the USB sharing service isn't installed ({e})")).and_then(|&h| {
            let mut need = 0u32;
            let _ = QueryServiceConfigW(h, None, 0, &mut need);
            let mut buf = vec![0u64; (need as usize).div_ceil(8).max(8)];
            QueryServiceConfigW(h, Some(buf.as_mut_ptr().cast()), (buf.len() * 8) as u32, &mut need).map_err(|e| format!("can't read the USB sharing service ({e})"))?;
            let cfg = &*buf.as_ptr().cast::<QUERY_SERVICE_CONFIGW>();
            let image = cfg.lpBinaryPathName.to_string().unwrap_or_default();
            usbipd::service_binary(&expand(&image)).map(PathBuf::from).ok_or_else(|| format!("the USB sharing service runs {image}"))
        });
        if let Ok(h) = svc {
            let _ = CloseServiceHandle(h);
        }
        let _ = CloseServiceHandle(scm);
        r
    }
}

/// The usbipd service runs `exe` (the program Glide's rule names and the setup step runs).
fn same_as_service(exe: &Path) -> Result<(), String> {
    let svc = service_exe()?;
    if crate::setup::same_path(&svc, exe) {
        Ok(())
    } else {
        Err(format!("the USB sharing service runs {}, not {}", svc.display(), exe.display()))
    }
}

/// `winget.exe` (App Installer), if this user has it.
pub fn winget_exe() -> Option<PathBuf> {
    let p = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(r"Microsoft\WindowsApps\winget.exe");
    p.exists().then_some(p)
}

/// The Windows folder (`GetSystemWindowsDirectoryW`, not `%SystemRoot%`).
fn windows_dir() -> PathBuf {
    use windows::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
    let mut buf = [0u16; 260];
    // SAFETY: the buffer's length is passed.
    let n = unsafe { GetSystemWindowsDirectoryW(Some(&mut buf)) } as usize;
    if n == 0 || n >= buf.len() {
        return PathBuf::from(r"C:\Windows");
    }
    PathBuf::from(String::from_utf16_lossy(&buf[..n]))
}

/// Runs usbipd.exe (by its absolute path, no window) with `args`. Ok(stdout) when it exits 0.
///
/// With a fixed environment, not the caller's: usbipd is a .NET program, and variables such as
/// `DOTNET_STARTUP_HOOKS` or `CORECLR_PROFILER*` would load code into it (as administrator, in
/// the setup step). It starts in its own folder.
pub fn run_usbipd(exe: &Path, args: &[&str]) -> Result<String, String> {
    let win = windows_dir();
    let sys = win.join("System32");
    let temp = win.join("Temp");
    let drive = win.to_string_lossy().get(..2).unwrap_or("C:").to_string();
    let path = format!("{};{};{}", sys.display(), win.display(), sys.join("Wbem").display());
    let mut cmd = std::process::Command::new(exe);
    cmd.args(args).env_clear().env("SystemRoot", &win).env("windir", &win).env("SystemDrive", drive).env("TEMP", &temp).env("TMP", &temp).env("PATH", path);
    if let Some(dir) = exe.parent() {
        cmd.current_dir(dir);
    }
    let out = cmd.creation_flags(CREATE_NO_WINDOW).stdin(std::process::Stdio::null()).output().map_err(|e| format!("can't run usbipd: {e}"))?;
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

/// This PC's IPv4 adapters: WSL's subnet (`vEthernet (WSL…)`), plus every other active
/// non-loopback adapter's IPv4 subnets (so `fwrule::check` can detect a live overlap with an
/// exempt WSL subnet). Returns `Adapters::unreadable()` if `GetAdaptersAddresses` fails.
pub fn adapters() -> Adapters {
    use windows::Win32::NetworkManagement::IpHelper::*;
    use windows::Win32::NetworkManagement::Ndis::{IfOperStatusDown, IfOperStatusLowerLayerDown, IfOperStatusNotPresent};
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
            return Adapters::unreadable();
        }
        let mut out = Adapters::none();
        // SAFETY: on success the list lives in `buf`, linked by `Next`, ending in null.
        unsafe {
            let mut a = first;
            while !a.is_null() {
                let name = (*a).FriendlyName.to_string().unwrap_or_default();
                let is_wsl = name.starts_with("vEthernet (WSL");
                let st = (*a).OperStatus;
                let skip_other = !is_wsl
                    && ((*a).IfType == IF_TYPE_SOFTWARE_LOOPBACK
                        || st == IfOperStatusDown
                        || st == IfOperStatusNotPresent
                        || st == IfOperStatusLowerLayerDown);
                if !skip_other {
                    let mut u = (*a).FirstUnicastAddress;
                    while !u.is_null() {
                        let sa = (*u).Address.lpSockaddr;
                        if !sa.is_null() && (*sa).sa_family == AF_INET {
                            let b = (*sa.cast::<SOCKADDR_IN>()).sin_addr.S_un.S_un_b;
                            let addr = Ipv4Addr::new(b.s_b1, b.s_b2, b.s_b3, b.s_b4);
                            let prefix = (*u).OnLinkPrefixLength;
                            if is_wsl {
                                if out.wsl.is_none() {
                                    out.wsl = Some((addr, prefix));
                                }
                            } else if !addr.is_loopback() {
                                out.others.push((addr, prefix));
                            }
                        }
                        u = (*u).Next;
                    }
                }
                a = (*a).Next;
            }
        }
        return out;
    }
    Adapters::unreadable()
}

/// WSL's subnet: the first IPv4 address of the `vEthernet (WSL…)` adapter and its prefix. None
/// when WSL isn't running (the adapter comes and goes with it) or uses mirrored networking.
pub fn wsl_subnet() -> Option<(Ipv4Addr, u8)> {
    adapters().wsl
}

fn policy() -> Result<INetFwPolicy2, String> {
    // SAFETY: COM is initialised by the caller (`Com::init`).
    unsafe { CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER) }.map_err(|e| format!("Windows Firewall: {e}"))
}

/// The rule's properties. Any that Windows fails to report makes the rule unreadable (it
/// doesn't count: `RuleView::readable`).
fn read_rule(r: &INetFwRule) -> RuleView {
    use std::cell::Cell;
    let ok = Cell::new(true);
    macro_rules! got {
        ($e:expr) => {
            match $e {
                Ok(v) => Some(v),
                Err(_) => {
                    ok.set(false);
                    None
                }
            }
        };
    }
    // SAFETY: plain property reads on a live rule.
    unsafe {
        let s = |v: windows::core::Result<BSTR>| got!(v).map(|b| String::from_utf16_lossy(&b)).unwrap_or_default();
        let interfaces = got!(r.Interfaces()).is_none_or(|mut v| {
            let vt = v.Anonymous.Anonymous.vt;
            let _ = VariantClear(&mut v);
            vt != VT_EMPTY && vt != VT_NULL
        });
        let view = RuleView {
            enabled: got!(r.Enabled()).is_some_and(|b| b.as_bool()),
            inbound: got!(r.Direction()).is_some_and(|d| d == NET_FW_RULE_DIR_IN),
            allow: got!(r.Action()).is_none_or(|a| a == NET_FW_ACTION_ALLOW),
            app: expand(&s(r.ApplicationName())),
            service: s(r.ServiceName()),
            protocol: got!(r.Protocol()).unwrap_or(-1),
            local_ports: s(r.LocalPorts()),
            local_addresses: s(r.LocalAddresses()),
            interface_types: s(r.InterfaceTypes()),
            interfaces,
            profiles: got!(r.Profiles()).map(|p| p as u32).unwrap_or(0),
            remote_addresses: s(r.RemoteAddresses()),
            readable: true,
        };
        RuleView { readable: ok.get(), ..view }
    }
}

/// Every rule named `fwrule::RULE_NAME`, with its COM object.
fn glide_rules(policy: &INetFwPolicy2) -> Result<Vec<(RuleView, INetFwRule)>, String> {
    rules_named(policy, |n| n == fwrule::RULE_NAME)
}

/// A temporary name `Store` gives a rule it adds or removes.
fn temp_name(n: &str) -> bool {
    n.starts_with(&format!("{} (new ", fwrule::RULE_NAME)) || n.starts_with("Glide removal ")
}

/// Every rule whose name `want` accepts, with its COM object.
fn rules_named(policy: &INetFwPolicy2, want: impl Fn(&str) -> bool) -> Result<Vec<(RuleView, INetFwRule)>, String> {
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
                if r.Name().is_ok_and(|n| want(&String::from_utf16_lossy(&n))) {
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
        Firewall { on, gp_override, third_party: third_party_firewall() }
    }
}

/// Whether another product registered with Windows Security for the firewall category may be the
/// firewall in charge (`fwrule::firewall_product`). Products registered only for other
/// categories (boot time, stealth mode, consec) don't count. Anything unreadable: assume one is.
fn third_party_firewall() -> bool {
    // SAFETY: COM calls on live objects; the SAFEARRAY is the VARIANT's own, read while it lives.
    unsafe {
        let Ok(products) = CoCreateInstance::<_, INetFwProducts>(&NetFwProducts, None, CLSCTX_INPROC_SERVER) else { return true };
        let Ok(n) = products.Count() else { return true };
        (0..n).any(|i| {
            let cats = products.Item(i).and_then(|p| p.RuleCategories()).ok().and_then(|v| categories(&v));
            fwrule::firewall_product(cats.as_deref())
        })
    }
}

/// The `NET_FW_RULE_CATEGORY` values in a product's `RuleCategories` (a SAFEARRAY of VARIANTs
/// or of I4s), or None if it isn't one.
unsafe fn categories(v: &VARIANT) -> Option<Vec<i32>> {
    use windows::Win32::System::Ole::{SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound};
    use windows::Win32::System::Variant::{VT_ARRAY, VT_I4, VT_VARIANT};
    let vt = v.vt().0;
    if vt & VT_ARRAY.0 == 0 {
        return None;
    }
    // SAFETY (caller): a VT_ARRAY VARIANT holds a SAFEARRAY in parray.
    let psa = unsafe { v.Anonymous.Anonymous.Anonymous.parray };
    if psa.is_null() {
        return None;
    }
    let (lo, hi) = unsafe { (SafeArrayGetLBound(psa, 1).ok()?, SafeArrayGetUBound(psa, 1).ok()?) };
    let mut out = Vec::new();
    for i in lo..=hi.min(lo.saturating_add(64)) {
        let c = match vt & !VT_ARRAY.0 {
            e if e == VT_VARIANT.0 => {
                let mut x = VARIANT::default();
                unsafe { SafeArrayGetElement(psa, &i, (&mut x as *mut VARIANT).cast()).ok()? };
                i32::try_from(&x).ok()?
            }
            e if e == VT_I4.0 => {
                let mut x = 0i32;
                unsafe { SafeArrayGetElement(psa, &i, (&mut x as *mut i32).cast()).ok()? };
                x
            }
            _ => return None,
        };
        out.push(c);
    }
    Some(out)
}

/// Whether Glide's rule keeps usbipd at `exe` local now (`fwrule::check`). `keep_wsl`: the user's
/// answer to "Keep WSL working?". The rule names `exe`, so the service must run `exe` too.
pub fn rule_status(exe: &Path, keep_wsl: bool) -> Result<RuleStatus, String> {
    if let Err(e) = same_as_service(exe) {
        return Ok(RuleStatus::Wrong(e));
    }
    let _com = Com::init();
    let policy = policy()?;
    let rules: Vec<RuleView> = glide_rules(&policy)?.into_iter().map(|(v, _)| v).collect();
    Ok(fwrule::check(&rules, &exe.to_string_lossy(), firewall(&policy), &adapters(), keep_wsl))
}

/// Windows Firewall for `fwrule::replace`, through an elevated `policy`.
struct Store<'a> {
    policy: &'a INetFwPolicy2,
    want: RuleView,
    adapters: &'a Adapters,
    keep_wsl: bool,
    /// Tells this run's temporary names from any other's.
    stamp: String,
    removed: usize,
}

impl fwrule::RuleStore for Store<'_> {
    type Rule = INetFwRule;

    fn existing(&mut self) -> Result<Vec<INetFwRule>, String> {
        Ok(rules_named(self.policy, |n| n == fwrule::RULE_NAME || temp_name(n))?.into_iter().map(|(_, r)| r).collect())
    }

    fn add(&mut self) -> Result<INetFwRule, String> {
        let temp = BSTR::from(format!("{} (new {})", fwrule::RULE_NAME, self.stamp));
        // SAFETY: COM calls on live objects.
        unsafe {
            let r: INetFwRule = CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
            let add = || -> windows::core::Result<INetFwRule> {
                r.SetName(&temp)?;
                r.SetDescription(&BSTR::from(fwrule::RULE_DESCRIPTION))?;
                r.SetApplicationName(&BSTR::from(self.want.app.as_str()))?;
                r.SetDirection(NET_FW_RULE_DIR_IN)?;
                r.SetAction(NET_FW_ACTION_BLOCK)?;
                r.SetProtocol(NET_FW_IP_PROTOCOL_ANY.0)?;
                r.SetRemoteAddresses(&BSTR::from(self.want.remote_addresses.as_str()))?;
                r.SetInterfaceTypes(&BSTR::from("All"))?;
                r.SetProfiles(NET_FW_PROFILE2_ALL.0)?;
                r.SetEnabled(VARIANT_TRUE)?;
                let list = self.policy.Rules()?;
                list.Add(&r)?;
                // The stored rule: `r` is this process's own object, which may not be elevated.
                list.Item(&temp)
            };
            add().map_err(|e| format!("can't add the rule: {e}"))
        }
    }

    /// The rule itself, whatever state Windows Firewall is in (`add_rule` checks that at the end).
    fn verify(&mut self, r: &INetFwRule) -> Result<(), String> {
        match fwrule::check(&[read_rule(r)], &self.want.app, Firewall::ON, self.adapters, self.keep_wsl) {
            s if s.ok() => Ok(()),
            s => Err(s.describe()),
        }
    }

    fn name(&mut self, r: &INetFwRule) -> Result<(), String> {
        // SAFETY: a COM call on a live rule.
        unsafe { r.SetName(&BSTR::from(fwrule::RULE_NAME)) }.map_err(|e| format!("can't name the rule: {e}"))
    }

    fn remove(&mut self, r: INetFwRule) {
        // Remove goes by name, and names repeat: a unique one first, so it takes exactly this rule.
        self.removed += 1;
        let unique = BSTR::from(format!("Glide removal {}-{}", self.stamp, self.removed));
        // SAFETY: COM calls on live objects.
        if let Err(e) = unsafe { self.policy.Rules().and_then(|list| r.SetName(&unique).and_then(|_| list.Remove(&unique))) } {
            crate::viewer_log!("usb setup: can't remove an old rule (it still blocks): {e}");
        }
    }
}

/// Replaces Glide's rule(s) with one for `exe` (`fwrule::replace`: a block rule is stored throughout,
/// also on a failure), then checks that it is in effect. `policy` must be elevated (or this
/// process). `adapters`: this PC's now; the rule, the checks and the exit code (`logic::rule_done`)
/// all go by this one reading.
fn add_rule(policy: &INetFwPolicy2, exe: &Path, choice: WslChoice, adapters: &Adapters) -> Result<i32, String> {
    let wsl = adapters.wsl_exempt();
    let remote = match (choice, wsl) {
        (WslChoice::KeepWsl, WslExempt::Subnet(net, p)) => Remote::AllExcept(net, p),
        (WslChoice::KeepWsl, WslExempt::Overlaps) => {
            crate::viewer_log!("usb setup: WSL's network overlaps another network on this PC (or is wider than /{}), so the rule blocks everything", fwrule::MIN_EXEMPT_PREFIX);
            Remote::All
        }
        (WslChoice::KeepWsl, WslExempt::NotRunning | WslExempt::Unreadable) => {
            crate::viewer_log!("usb setup: WSL isn't running, so the rule blocks everything (Repair once it runs to keep it working)");
            Remote::All
        }
        (WslChoice::BlockAll, _) => Remote::All,
    };
    let want = RuleView::glide(&exe.to_string_lossy(), remote);
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or_default();
    let keep_wsl = choice == WslChoice::KeepWsl;
    fwrule::replace(&mut Store { policy, want: want.clone(), adapters, keep_wsl, stamp: format!("{}-{stamp}", std::process::id()), removed: 0 })?;
    let rules: Vec<RuleView> = glide_rules(policy)?.into_iter().map(|(v, _)| v).collect();
    match fwrule::check(&rules, &want.app, firewall(policy), adapters, keep_wsl) {
        s if s.ok() => Ok(logic::rule_done(choice, wsl, !rules_named(policy, temp_name)?.is_empty())),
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

/// Only this module can supply the program for the USB administrator prompt. Keep the
/// checked file open across approval and launch, and check it again in the child.
pub(super) struct SetupProgram {
    exe: PathBuf,
    _locked: std::fs::File,
}

impl SetupProgram {
    fn installed() -> Option<Self> {
        let root = program_files()?;
        let dir = install_dir(r"SOFTWARE\Glide\Installer", w!("InstallDir"))?;
        let exe = PathBuf::from(logic::install::glide_exe(root.to_str()?, &dir)?);
        let locked = check_safe(&exe).ok()?;
        Some(Self { exe, _locked: locked })
    }

    pub(super) fn path(&self) -> &Path {
        &self.exe
    }
}

/// `Glide.exe --usb-setup …` (elevated). Returns the exit code (`usb::setup::EXIT_*`).
///
/// It writes no log file: as administrator, opening or rotating a file in the user's own
/// `%LOCALAPPDATA%` could be redirected by a link. What it logs goes to stderr only, which is lost
/// unless the caller redirected it (`dispatch::main` returns before `console::attach_parent`, so
/// even a terminal shows nothing), and the unelevated side reports the exit code.
///
/// Restrict libraries loaded by name to System32 first. Windows loads some libraries before
/// this code runs, which is why the caller checks the whole installation before elevation.
pub fn setup_main(argv: &[String]) -> i32 {
    use windows::Win32::System::LibraryLoader::{SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32};
    // SAFETY: sets this process's library search path.
    if let Err(e) = unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) } {
        crate::viewer_log!("usb setup: can't limit where libraries load from: {e}");
        return logic::EXIT_FAILED;
    }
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
    let Some(_program) = SetupProgram::installed().filter(|p| {
        std::env::current_exe().is_ok_and(|exe| exe.as_os_str().eq_ignore_ascii_case(p.path().as_os_str()))
    }) else {
        crate::viewer_log!("usb setup: {}", logic::exit_text(Some(logic::EXIT_NEEDS_MSI)));
        return logic::EXIT_NEEDS_MSI;
    };
    let _com = Com::init();
    run_steps(&args, policy)
}

/// Does what `args` asks for and returns the exit code, once usbipd is what and where it should
/// be. `policy` gives the elevated firewall object (it may ask the user); see `do_steps`.
fn run_steps(args: &SetupArgs, policy: impl Fn() -> Result<INetFwPolicy2, String>) -> i32 {
    let Some(exe) = usbipd_exe() else {
        crate::viewer_log!("usb setup: usbipd-win isn't installed");
        return logic::EXIT_NO_USBIPD;
    };
    if let Err(e) = same_as_service(&exe) {
        crate::viewer_log!("usb setup: {e}");
        return logic::EXIT_OTHER_SERVICE;
    }
    // Held until the step ends: usbipd.exe can't be changed after it was checked.
    let _locked = match check_safe(&exe) {
        Ok(f) => f,
        Err(e) => {
            crate::viewer_log!("usb setup: won't run usbipd as administrator: {e}");
            return logic::EXIT_UNSAFE;
        }
    };
    crate::viewer_log!("usb setup: {} (usbipd at {})", args.command_line(), exe.display());
    let code = do_steps(args, &exe, policy, adapters);
    crate::viewer_log!("usb setup: exit {code} ({})", logic::exit_text(Some(code)));
    code
}

/// The steps, with usbipd at `exe`. `policy` is called for the rule only: Stop sharing has to work
/// when Windows Firewall doesn't, which is when Glide offers it. `adapters` is read after it: WSL
/// may stop while the user is being asked.
fn do_steps(args: &SetupArgs, exe: &Path, policy: impl Fn() -> Result<INetFwPolicy2, String>, adapters: impl Fn() -> Adapters) -> i32 {
    logic::run(
        args,
        |step| match step {
            Step::Rule(choice) => {
                let policy = policy()?;
                add_rule(&policy, exe, *choice, &adapters())
            }
            Step::Check(b) => {
                let st = state(exe)?;
                let now = st.by_busid(b.busid()).filter(|d| d.present()).and_then(|d| d.vid_pid());
                match now {
                    Some(id) if id == (b.vid, b.pid) => Ok(logic::EXIT_OK),
                    Some((v, p)) => Err(format!("{v:04x}:{p:04x} is at {} now", b.busid())),
                    None => Err(format!("nothing is plugged in at {}", b.busid())),
                }
            }
            s => {
                let a = logic::usbipd_args(s).unwrap_or_default();
                run_usbipd(exe, &a.iter().map(String::as_str).collect::<Vec<_>>()).map(|_| logic::EXIT_OK)
            }
        },
        |line| crate::viewer_log!("{line}"),
    )
}

/// Does what `args` asks for as administrator (one UAC prompt owned by `owner`) and waits for it:
/// the rule alone through Windows' elevated firewall object, anything with usbipd in it by running
/// `--usb-setup` elevated, at most a minute (`Elevated::wait`; past that it reports that the step
/// didn't finish). Ok when it succeeded, with something to tell the user when it did with a caveat
/// (`logic::is_caveat`), else what to tell the user. The Store package says why at once, with no prompt.
/// While this PC is controlled through Glide, asks first (`approval::confirm`).
pub fn elevate(owner: HWND, args: &SetupArgs) -> Result<Option<String>, String> {
    let program = args.elevation_program(super::packaged::is_packaged(), SetupProgram::installed)
        .map_err(|code| logic::exit_text(Some(code)))?;
    if !super::approval::confirm(owner) {
        return Err("Cancelled. No changes made.".into());
    }
    let code = if let Some(program) = program {
        super::firewall::elevate(owner, &program, &args.command_line())?.wait()
    } else {
        let _com = Com::init();
        // Refused (or cancelled): nothing changed, and that is what to say.
        let refused = std::cell::Cell::new(None);
        let code = run_steps(args, || {
            elevated_policy(owner).map_err(|e| {
                refused.set(Some(e));
                e.to_string()
            })
        });
        if let Some(e) = refused.get() {
            return Err(e.into());
        }
        Some(code)
    };
    match code {
        Some(logic::EXIT_OK) => Ok(None),
        Some(c) if logic::is_caveat(c) => Ok(Some(logic::exit_text(Some(c)).to_string())),
        code => Err(logic::exit_text(code).to_string()),
    }
}

#[cfg(test)]
#[path = "usb_setup/usb_program_tests.rs"]
mod usb_program_tests;

#[cfg(test)]
mod tests {
    use super::*;

    /// Glide offers Stop sharing when Windows Firewall can't be used: it must not need it.
    #[test]
    fn stop_sharing_works_without_the_firewall() {
        // Any program that starts and ends by itself will do for usbipd.
        let program = windows_dir().join(r"System32\where.exe");
        let asked = std::cell::Cell::new(0);
        let no_firewall = || {
            asked.set(asked.get() + 1);
            Err("Windows Firewall isn't running".to_string())
        };
        let stop = SetupArgs { unbind_all: true, ..Default::default() };
        // It ran and turned the options down: past the firewall, and the unbind's own failure.
        assert_eq!(do_steps(&stop, &program, no_firewall, Adapters::none), logic::EXIT_UNBIND_FAILED);
        assert_eq!(asked.get(), 0, "Stop sharing asked for the firewall");
        // The rule does need it.
        let rule = SetupArgs { rule: Some(WslChoice::BlockAll), ..Default::default() };
        assert_eq!(do_steps(&rule, &program, no_firewall, Adapters::none), logic::EXIT_NO_RULE);
        assert_eq!(asked.get(), 1);
    }

    /// Adding, replacing and naming the rule from an unelevated process, on this PC's real firewall
    /// (for a program that doesn't exist). Replaces a Glide rule that is there: ignored, and run by
    /// CI on a throwaway machine (tests/repair-unelevated.ps1).
    #[test]
    #[ignore = "changes the firewall and asks for administrator approval"]
    fn usb_rule_through_the_elevated_object() {
        let exe = Path::new(r"C:\glide-firewall-test\usbipd.exe");
        let _com = Com::init();
        let elevated = elevated_policy(HWND::default()).unwrap();
        // WSL on a subnet no adapter has (it holds TEST-NET-2).
        let wsl = Adapters::wsl(Ipv4Addr::new(198, 51, 96, 1), 20);
        let none = Adapters::none();
        let named = |want: fn(&str) -> bool| rules_named(&policy().unwrap(), want).unwrap();
        // The rule in place, as `adapters` need it; Effective also means that it exempts WSL's
        // subnet there and nothing else.
        let stored = |adapters: &Adapters| {
            let rules = named(|n| n == fwrule::RULE_NAME);
            assert_eq!(rules.len(), 1, "one rule: {rules:?}");
            let got = &rules[0].0;
            assert_eq!((got.protocol, got.profiles, got.enabled, got.inbound, got.allow), (crate::firewall::PROTO_ANY, NET_FW_PROFILE2_ALL.0 as u32, true, true, false), "{got:?}");
            // The program, ports, interfaces and remote addresses too.
            assert_eq!(fwrule::check(std::slice::from_ref(got), &exe.to_string_lossy(), Firewall::ON, adapters, adapters.wsl.is_some()), RuleStatus::Effective, "{got:?}");
        };
        assert_eq!(add_rule(&elevated, exe, WslChoice::BlockAll, &none), Ok(logic::EXIT_OK));
        stored(&none);
        assert_eq!(add_rule(&elevated, exe, WslChoice::KeepWsl, &wsl), Ok(logic::EXIT_OK));
        stored(&wsl);
        assert!(named(temp_name).is_empty());
        // WSL stops while the user is being asked: no exemption, and the exit code says so.
        let approved = std::cell::Cell::new(false);
        let approve = || {
            approved.set(true);
            Ok(elevated.clone())
        };
        let keep = SetupArgs { rule: Some(WslChoice::KeepWsl), ..Default::default() };
        assert_eq!(do_steps(&keep, exe, approve, || if approved.get() { none.clone() } else { wsl.clone() }), logic::EXIT_WSL_NOT_RUNNING);
        stored(&none);
        // What a run that failed before naming its rule, or while removing the old one, leaves: it
        // is seen, and replaced as well.
        for temp in [format!("{} (new test)", fwrule::RULE_NAME), "Glide removal test".to_string()] {
            // SAFETY: COM calls on live objects.
            unsafe { elevated.Rules().unwrap().Item(&BSTR::from(fwrule::RULE_NAME)).unwrap().SetName(&BSTR::from(temp)) }.unwrap();
            assert_eq!(named(temp_name).len(), 1);
            assert_eq!(add_rule(&elevated, exe, WslChoice::BlockAll, &none), Ok(logic::EXIT_OK));
            stored(&none);
            assert!(named(temp_name).is_empty());
        }
        // SAFETY: a COM call on a live object.
        unsafe { elevated.Rules().unwrap().Remove(&BSTR::from(fwrule::RULE_NAME)) }.unwrap();
        assert!(glide_rules(&policy().unwrap()).unwrap().is_empty());
    }
}
