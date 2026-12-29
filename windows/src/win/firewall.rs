//! Windows Firewall through the `INetFwPolicy2` COM API: This computer's read-only check
//! (unelevated) and Repair. No PowerShell. The decisions are in `crate::firewall`; this module only
//! reads and writes rules.
//!
//! **Repair runs no Glide code as administrator (#129).** Glide.exe usually lives in a folder its
//! user's own programs can write to, so anything it started elevated could be swapped first.
//! Instead Windows starts its own firewall object elevated (`elevated_policy`: the COM elevation
//! moniker; System32's dllhost.exe with FirewallAPI.dll, one UAC prompt naming Windows Firewall),
//! and Glide, still unelevated, asks that object for each change. What the user approves can
//! change firewall rules and nothing else.
//!
//! `INetFwPolicy2::Rules` lists this PC's own (local) rules but not their IDs, which is how Windows'
//! prompt rules ("TCP Query User{…}") are told apart, so the local rules are also read from the
//! registry, where they are stored by ID (Windows lets every user read them; where that was taken
//! away, Repair leaves the blocks it can't tell apart alone). Group Policy rules are read from the registry too: they are
//! reported, never changed.

use crate::firewall::{self as logic, FirewallMigration, HostCheck, Repaired, Rule, Source};
use crate::setup::FirewallStatus;
use std::path::Path;
use windows::core::{w, Interface, BSTR, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::NetworkManagement::WindowsFirewall::*;
use windows::Win32::System::Com::{CoCreateInstance, CoGetObject, CoInitializeEx, CoUninitialize, BIND_OPTS3, CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Ole::IEnumVARIANT;
use windows::Win32::System::Registry::{RegCloseKey, RegEnumValueW, RegOpenKeyExW, RegQueryInfoKeyW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, REG_SZ};
use windows::Win32::System::Variant::{VariantClear, VARIANT, VT_ARRAY, VT_BSTR, VT_DISPATCH, VT_EMPTY, VT_NULL, VT_VARIANT};

const LOCAL_RULES: PCWSTR = w!(r"SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters\FirewallPolicy\FirewallRules");
const POLICY_RULES: PCWSTR = w!(r"SOFTWARE\Policies\Microsoft\WindowsFirewall\FirewallRules");

/// COM on this thread for the guard's lifetime (multithreaded; a thread that already chose an
/// apartment keeps it, and isn't uninitialized here).
pub(crate) struct Com(bool);

impl Com {
    pub(crate) fn init() -> Com {
        Com(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// Everything the decisions need, plus the COM objects to change.
struct Snapshot {
    policy: INetFwPolicy2,
    /// Local rules first, in `com` order, then the policy rules (no COM object).
    rules: Vec<Rule>,
    com: Vec<INetFwRule>,
    public: bool,
    blocks_all: bool,
}

/// Expands `%NAME%` in a path from a firewall rule or a service with the machine's variables only
/// (no user token: `HKLM`), as the services that act on those paths see them. Never with this
/// process's own environment, which the user's programs choose, even for an elevated process
/// (`HKCU\Environment`): a variable only the user has stays as it is, so such a path matches
/// nothing.
pub(crate) fn expand(s: &str) -> String {
    use windows::Win32::System::Environment::ExpandEnvironmentStringsForUserW;
    if !s.contains('%') {
        return s.to_string();
    }
    let src: Vec<u16> = s.encode_utf16().chain([0]).collect();
    let mut buf = vec![0u16; 4096];
    // SAFETY: `src` is NUL-terminated and the buffer's length is passed.
    if unsafe { ExpandEnvironmentStringsForUserW(None, PCWSTR(src.as_ptr()), &mut buf) }.is_err() {
        return s.to_string();
    }
    String::from_utf16_lossy(buf.split(|c| *c == 0).next().unwrap_or_default())
}

/// `(value name, string)` pairs of a registry key in HKLM (64-bit view). None if it can't be read
/// (missing: Some(empty)).
fn registry_strings(key: PCWSTR) -> Option<Vec<(String, String)>> {
    unsafe {
        let mut k = HKEY::default();
        let e = RegOpenKeyExW(HKEY_LOCAL_MACHINE, key, None, KEY_READ | KEY_WOW64_64KEY, &mut k);
        if e == ERROR_FILE_NOT_FOUND {
            return Some(Vec::new());
        }
        if e != ERROR_SUCCESS {
            return None;
        }
        let (mut count, mut max_name, mut max_data) = (0u32, 0u32, 0u32);
        let info = RegQueryInfoKeyW(k, None, None, None, None, None, None, Some(&mut count), Some(&mut max_name), Some(&mut max_data), None, None);
        let mut out = Vec::new();
        if info == ERROR_SUCCESS {
            let mut name = vec![0u16; max_name as usize + 1];
            let mut data = vec![0u16; (max_data as usize).div_ceil(2) + 1];
            for i in 0..count {
                let mut name_len = name.len() as u32;
                let mut data_len = (data.len() * 2) as u32;
                let mut ty = 0u32;
                let r = RegEnumValueW(k, i, Some(windows::core::PWSTR(name.as_mut_ptr())), &mut name_len, None, Some(&mut ty), Some(data.as_mut_ptr().cast()), Some(&mut data_len));
                if r != ERROR_SUCCESS {
                    let _ = RegCloseKey(k);
                    return None;
                }
                if ty != REG_SZ.0 {
                    continue;
                }
                let d = &data[..(data_len as usize / 2).min(data.len())];
                let d = d.split(|c| *c == 0).next().unwrap_or_default();
                out.push((String::from_utf16_lossy(&name[..name_len as usize]), String::from_utf16_lossy(d)));
            }
        }
        let _ = RegCloseKey(k);
        (info == ERROR_SUCCESS).then_some(out)
    }
}

/// Read each limit once. A failed getter must never turn into a wildcard on a copy.
fn read_rule(r: &INetFwRule) -> windows::core::Result<Rule> {
    let failed = std::cell::Cell::new(false);
    let text = |v: windows::core::Result<BSTR>| match v {
        Ok(b) => String::from_utf16_lossy(&b),
        Err(_) => {
            failed.set(true);
            String::new()
        }
    };
    // SAFETY: COM properties on the live rule returned by the enumerator.
    unsafe {
        let app = r.ApplicationName()?;
        let protocol = r.Protocol();
        let ports = matches!(protocol, Ok(logic::PROTO_TCP | 17));
        let (enabled, direction, action, profiles) = (r.Enabled(), r.Direction(), r.Action(), r.Profiles());
        let complete = protocol.is_ok() && enabled.is_ok() && direction.is_ok() && action.is_ok() && profiles.is_ok();
        Ok(Rule {
            name: text(r.Name()),
            app: expand(&String::from_utf16_lossy(&app)),
            enabled: enabled.is_ok_and(|b| b.as_bool()),
            inbound: direction.is_ok_and(|d| d == NET_FW_RULE_DIR_IN),
            allow: action.is_ok_and(|a| a == NET_FW_ACTION_ALLOW),
            protocol: protocol.unwrap_or(logic::PROTO_ANY),
            local_ports: if ports { text(r.LocalPorts()) } else { String::new() },
            remote_ports: if ports { text(r.RemotePorts()) } else { String::new() },
            local_addresses: text(r.LocalAddresses()),
            remote_addresses: text(r.RemoteAddresses()),
            interface_types: text(r.InterfaceTypes()),
            interfaces: String::new(),
            edge_traversal: 0,
            special: if complete && !failed.get() { String::new() } else { "a property Windows couldn’t read".into() },
            profiles: profiles.map(|p| p as u32 & logic::PROFILE_ALL).unwrap_or(logic::PROFILE_ALL),
            source: Source::Local,
            prompt: None,
        })
    }
}

/// The names in `INetFwRule::Interfaces` (a SAFEARRAY of VARIANTs or BSTRs; nothing for all adapters).
/// None if it is something else.
unsafe fn adapter_names(v: &VARIANT) -> Option<Vec<String>> {
    use windows::Win32::System::Ole::{SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound};
    let vt = v.vt();
    if vt == VT_EMPTY || vt == VT_NULL {
        return Some(Vec::new());
    }
    if vt.0 & VT_ARRAY.0 == 0 {
        return None;
    }
    // SAFETY (caller): a VT_ARRAY VARIANT holds a SAFEARRAY in parray, read while the VARIANT lives.
    unsafe {
        let psa = v.Anonymous.Anonymous.Anonymous.parray;
        if psa.is_null() {
            return None;
        }
        let (low, high) = (SafeArrayGetLBound(psa, 1).ok()?, SafeArrayGetUBound(psa, 1).ok()?);
        let mut names = Vec::new();
        for i in low..=high {
            let name = match vt.0 & !VT_ARRAY.0 {
                e if e == VT_VARIANT.0 => {
                    let mut x = VARIANT::default();
                    SafeArrayGetElement(psa, &i, (&mut x as *mut VARIANT).cast()).ok()?;
                    BSTR::try_from(&x).ok()?
                }
                e if e == VT_BSTR.0 => {
                    let mut x = BSTR::default();
                    SafeArrayGetElement(psa, &i, (&mut x as *mut BSTR).cast()).ok()?;
                    x
                }
                _ => return None,
            };
            names.push(String::from_utf16_lossy(&name));
        }
        Some(names)
    }
}

/// The rest of what limits a rule, for those that Glide moves (`firewall::migrate_plan`). What can't be
/// read, or can't be put into a copy, goes into `special`: a default there would often mean "anyone".
fn read_limits(r: &INetFwRule, rule: &mut Rule) {
    let mut special: Vec<&str> = Vec::new();
    // SAFETY: COM calls on a live object; the VARIANT is read while it lives.
    unsafe {
        match r.Interfaces().ok().and_then(|v| adapter_names(&v)) {
            Some(names) if names.iter().all(|n| !n.trim().is_empty()) => rule.interfaces = names.join(", "),
            _ => special.push("network adapters Windows couldn’t name"),
        }
        match r.cast::<INetFwRule2>().and_then(|v| v.EdgeTraversalOptions()) {
            Ok(mode) => rule.edge_traversal = mode,
            Err(_) => special.push("edge traversal Windows couldn’t read"),
        }
        if !rule.special.is_empty() {
            special.push("a property Windows couldn’t read");
        }
        let set = |v: windows::core::Result<BSTR>| v.map_or(true, |s| !s.is_empty());
        if set(r.ServiceName()) {
            special.push("a service");
        }
        // ICMP and ICMPv6.
        if matches!(rule.protocol, 1 | 58) && set(r.IcmpTypesAndCodes()) {
            special.push("ICMP types");
        }
        match r.cast::<INetFwRule3>() {
            Ok(r) => {
                if set(r.LocalAppPackageId()) {
                    special.push("an app package");
                }
                if set(r.LocalUserOwner()) || set(r.LocalUserAuthorizedList()) {
                    special.push("certain users");
                }
                if set(r.RemoteUserAuthorizedList()) || set(r.RemoteMachineAuthorizedList()) {
                    special.push("certain users or computers");
                }
                if r.SecureFlags() != Ok(0) {
                    special.push("secure connections");
                }
            }
            Err(_) => special.push("something Windows couldn’t tell"),
        }
    }
    special.dedup();
    rule.special = special.join(", ");
}

/// Reads the firewall. `exe`: only rules naming this program, or named `name`, are kept.
fn snapshot(exe: &Path, name: &str) -> Result<Snapshot, String> {
    snapshot_with(exe, name, &[])
}

/// `snapshot` that also keeps the rules for the programs in `also`.
fn snapshot_with(exe: &Path, name: &str, also: &[std::path::PathBuf]) -> Result<Snapshot, String> {
    // SAFETY: COM is initialised by the caller (`Com::init`).
    let policy = unsafe { CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER) }.map_err(|e| format!("Windows Firewall: {e}"))?;
    snapshot_of(policy, exe, name, also)
}

/// `snapshot_with` through `policy` (the elevated one in Repair: its rules can be changed).
fn snapshot_of(policy: INetFwPolicy2, exe: &Path, name: &str, also: &[std::path::PathBuf]) -> Result<Snapshot, String> {
    let exe = logic::norm_path(&exe.to_string_lossy());
    let also: Vec<String> = also.iter().map(|p| logic::norm_path(&p.to_string_lossy())).filter(|p| !p.is_empty()).collect();
    let keep = |r: &Rule| {
        let app = logic::norm_path(&r.app);
        (!app.is_empty() && (app == exe || also.contains(&app))) || (!name.is_empty() && r.name.eq_ignore_ascii_case(name))
    };
    unsafe {
        let list = policy.Rules().map_err(|e| format!("Windows Firewall rules: {e}"))?;
        let items: IEnumVARIANT = list._NewEnum().and_then(|u| u.cast()).map_err(|e| format!("Windows Firewall rules: {e}"))?;
        let (mut rules, mut com) = (Vec::new(), Vec::new());
        loop {
            let mut v = [VARIANT::default()];
            let mut got = 0u32;
            let next = items.Next(&mut v, &mut got);
            next.ok().map_err(|e| format!("Windows Firewall enumeration: {e}"))?;
            if next != S_OK || got == 0 {
                break;
            }
            let inner = &v[0].Anonymous.Anonymous;
            let rule = if inner.vt == VT_DISPATCH { inner.Anonymous.pdispVal.as_ref().and_then(|d| d.cast::<INetFwRule>().ok()) } else { None };
            let _ = VariantClear(&mut v[0]);
            if name.is_empty() && rule.is_none() {
                return Err("Windows Firewall returned an unreadable rule.".into());
            }
            if let Some(r) = rule {
                let mut data = match read_rule(&r) {
                    Ok(data) => data,
                    Err(e) if name.is_empty() => return Err(format!("Windows Firewall program path: {e}")),
                    Err(_) => continue,
                };
                if keep(&data) {
                    if name.is_empty() && !data.special.is_empty() {
                        return Err("Windows Firewall couldn’t read all the limits of a Glide rule.".into());
                    }
                    read_limits(&r, &mut data);
                    rules.push(data);
                    com.push(r);
                }
            }
        }
        let local = registry_strings(LOCAL_RULES);
        let policy_rules = registry_strings(POLICY_RULES);
        if name.is_empty() && (local.is_none() || policy_rules.is_none()) {
            return Err("Windows Firewall couldn’t read the local and managed rule stores.".into());
        }
        if let Some(stored) = local {
            logic::mark_prompt_rules(&mut rules, &stored);
        }
        for (_, data) in policy_rules.unwrap_or_default() {
            if let Some(mut r) = logic::parse_rule_string(&data, Source::Policy) {
                r.app = expand(&r.app);
                if keep(&r) {
                    rules.push(r);
                }
            }
        }
        let public = policy.CurrentProfileTypes().is_ok_and(|p| p as u32 & logic::PROFILE_PUBLIC != 0);
        let blocks_all = policy.LocalPolicyModifyState().is_ok_and(|s| s == NET_FW_MODIFY_STATE_INBOUND_BLOCKED);
        Ok(Snapshot { policy, rules, com, public, blocks_all })
    }
}

/// The host's read-only check (unelevated, no window). None if the firewall can't be read.
pub fn host_check(exe: &Path, port: u16) -> Result<HostCheck, String> {
    let _com = Com::init();
    let s = snapshot(exe, logic::HOST_RULE)?;
    Ok(logic::host_check(&s.rules, &exe.to_string_lossy(), port, s.public, s.blocks_all))
}

/// The viewer's read-only check for `exe` (the installed copy when Install is ticked) on `port`.
pub fn viewer_check(exe: &Path, port: u16) -> Result<FirewallStatus, String> {
    let _com = Com::init();
    let s = snapshot(exe, logic::VIEWER_RULE)?;
    Ok(logic::viewer_check(&s.rules, &exe.to_string_lossy(), port, s.public))
}

/// The old programs' paths next to `exe` (Glide.exe).
fn old_programs(exe: &Path) -> Vec<std::path::PathBuf> {
    exe.parent().map(|d| logic::OLD_EXES.iter().map(|n| d.join(n)).collect()).unwrap_or_default()
}

fn migration_paths(old: &Path, new: &Path) -> Vec<std::path::PathBuf> {
    let mut paths = old_programs(old);
    paths.push(new.to_path_buf());
    paths
}

/// Scans admin-protected Windows Firewall (`INetFwPolicy2` local rules and Group Policy rules)
/// directly for any Glide executable (`Glide.exe`, `glide-client.exe`, `glide-host.exe`) in a
/// safe per-user folder under this user's `profile_roots` and distinct from `new_exe`.
///
/// Returns deduplicated `<dir>\Glide.exe` paths (preferring `%LOCALAPPDATA%\Glide\Glide.exe`
/// first). Never touches another user's rules on a shared PC, and never relies on user-writable
/// HKCU state to find pending per-user rules.
pub fn find_per_user_rules(new_exe: &Path, profile_roots: &[std::path::PathBuf]) -> Result<Vec<std::path::PathBuf>, String> {
    if profile_roots.is_empty() {
        return Err("Glide couldn’t identify this user’s profile folders.".into());
    }
    let _com = Com::init();
    // SAFETY: COM is initialised above (`Com::init`).
    let policy: INetFwPolicy2 = unsafe { CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER) }.map_err(|e| format!("Windows Firewall: {e}"))?;
    let mut found: Vec<std::path::PathBuf> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut consider = |raw_app: &str| {
        let expanded = expand(raw_app);
        if expanded.is_empty() {
            return;
        }
        if let Some(old) = crate::app_migrate::per_user_firewall_program(Path::new(&expanded), new_exe, profile_roots) {
            let key = logic::norm_path(&old.to_string_lossy());
            if !seen.contains(&key) {
                seen.push(key);
                found.push(old);
            }
        }
    };
    // SAFETY: COM calls on live objects.
    unsafe {
        let list = policy.Rules().map_err(|e| format!("Windows Firewall rules: {e}"))?;
        let items: IEnumVARIANT = list._NewEnum().and_then(|u| u.cast()).map_err(|e| format!("Windows Firewall rules: {e}"))?;
        loop {
            let mut v = [VARIANT::default()];
            let mut got = 0u32;
            let next = items.Next(&mut v, &mut got);
            next.ok().map_err(|e| format!("Windows Firewall enumeration: {e}"))?;
            if next != S_OK || got == 0 {
                break;
            }
            let inner = &v[0].Anonymous.Anonymous;
            let rule = if inner.vt == VT_DISPATCH { inner.Anonymous.pdispVal.as_ref().and_then(|d| d.cast::<INetFwRule>().ok()) } else { None };
            let _ = VariantClear(&mut v[0]);
            let rule = rule.ok_or("Windows Firewall returned an unreadable rule.")?;
            let app = rule.ApplicationName().map_err(|e| format!("Windows Firewall program path: {e}"))?;
            consider(&String::from_utf16_lossy(&app));
        }
    }
    for (_, data) in registry_strings(POLICY_RULES).ok_or("Windows Firewall couldn’t read the managed rule store.")? {
        if let Some(r) = logic::parse_rule_string(&data, Source::Policy) {
            consider(&r.app);
        }
    }
    let default_local = super::glide_app::switch::default_local_exe().map(|p| logic::norm_path(&p.to_string_lossy()));
    found.sort_by(|a, b| {
        let (ka, kb) = (logic::norm_path(&a.to_string_lossy()), logic::norm_path(&b.to_string_lossy()));
        let (da, db) = (default_local.as_deref() == Some(ka.as_str()), default_local.as_deref() == Some(kb.as_str()));
        db.cmp(&da).then_with(|| ka.cmp(&kb))
    });
    Ok(found)
}

/// What moving the rules from `old_exe` to `new_exe` would change (`firewall::migrate_plan`), and the rules
/// it was decided from. With an empty source, check just the MSI rules after an upgrade.
pub fn check_migration(old_exe: &Path, new_exe: &Path, port: u16, reverse: Option<u16>) -> Result<(FirewallMigration, Vec<Rule>), String> {
    let off = super::glide_app::switch::disabled_msi_rules();
    let _com = Com::init();
    let s = snapshot_with(old_exe, "", &migration_paths(old_exe, new_exe))?;
    let plan = logic::migrate_with_history(&s.rules, &old_exe.to_string_lossy(), &new_exe.to_string_lossy(), port, reverse, &off);
    Ok((plan, s.rules))
}

/// Would the MSI's standard rules (host TCP 7421, and reverse-connect TCP 7420 when installed with
/// REVERSECONNECT=1) let more in than those for `exe` do (`firewall::has_narrowed_rules`)?
/// Asked before the MSI is there.
#[cfg(any(test, feature = "secure-screens"))]
pub fn narrowed(exe: &Path) -> Result<bool, String> {
    let _com = Com::init();
    let s = snapshot_with(exe, "", &[])?;
    Ok(logic::has_narrowed_rules(
        &s.rules,
        &exe.to_string_lossy(),
        crate::packaged::MANIFEST_HOST_PORT,
        Some(crate::protocol::DEFAULT_PORT),
    ))
}

/// Adds a copy of `source` (`from` in Windows) for `exe`, with every limit. It is on only once it is
/// complete, and is removed again unless Windows then has exactly what was asked for. It gets its name
/// last: rules are found by name, and another one may have the same.
fn copy_rule(list: &INetFwRules, from: &INetFwRule, source: &Rule, exe: &Path, temp: &BSTR) -> windows::core::Result<()> {
    // SAFETY: COM calls on live objects.
    unsafe {
        let r: INetFwRule = CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER)?;
        r.SetName(temp)?;
        r.SetApplicationName(&BSTR::from(exe.to_string_lossy().as_ref()))?;
        r.SetDirection(if source.inbound { NET_FW_RULE_DIR_IN } else { NET_FW_RULE_DIR_OUT })?;
        r.SetAction(if source.allow { NET_FW_ACTION_ALLOW } else { NET_FW_ACTION_BLOCK })?;
        // Before the ports, which only TCP and UDP have.
        r.SetProtocol(source.protocol)?;
        if matches!(source.protocol, logic::PROTO_TCP | 17) {
            r.SetLocalPorts(&BSTR::from(source.local_ports.as_str()))?;
            r.SetRemotePorts(&BSTR::from(source.remote_ports.as_str()))?;
        }
        r.SetLocalAddresses(&BSTR::from(source.local_addresses.as_str()))?;
        r.SetRemoteAddresses(&BSTR::from(source.remote_addresses.as_str()))?;
        r.SetInterfaceTypes(&BSTR::from(source.interface_types.as_str()))?;
        if !source.interfaces.is_empty() {
            r.SetInterfaces(&from.Interfaces()?)?;
        }
        // Connections through a NAT (edge traversal), as far as the rule lets them in.
        if source.edge_traversal != 0 {
            r.cast::<INetFwRule2>()?.SetEdgeTraversalOptions(source.edge_traversal)?;
        }
        r.SetProfiles(source.profiles as i32)?;
        // Read the persisted limits back before the rule can allow any traffic.
        r.SetEnabled(VARIANT_FALSE)?;
        list.Add(&r)?;
        let finish = || -> windows::core::Result<()> {
            let stored = list.Item(temp)?;
            let mut found = read_rule(&stored)?;
            read_limits(&stored, &mut found);
            found.app = logic::norm_path(&found.app);
            let wanted = Rule { enabled: false, name: String::from_utf16_lossy(temp), app: logic::norm_path(&exe.to_string_lossy()), prompt: None, ..source.clone() };
            if found != wanted {
                return Err(windows::core::Error::from(E_FAIL));
            }
            if source.enabled {
                stored.SetEnabled(VARIANT_TRUE)?;
                if !stored.Enabled()?.as_bool() {
                    return Err(windows::core::Error::from(E_FAIL));
                }
            }
            stored.SetName(&BSTR::from(logic::carried_name(source)))
        };
        finish().inspect_err(|_| {
            let _ = list.Remove(temp);
        })
    }
}

/// How moving the rules ended.
pub enum MigrationApplied {
    /// Done. What Glide leaves for somebody else to change (`FirewallMigration::policy_notes`).
    Done { changed: bool, notes: Vec<String> },
    /// The user wants to do it later.
    Later,
}

/// Moves the rules for `old_exe` to `new_exe`, the Glide installed for all users. Shows every change
/// first; then Windows asks for an administrator for its own firewall object (`elevated_policy`), so
/// nothing of Glide's runs elevated. Fails closed: the MSI's wider rules go off first, then the copies are
/// made, and the old rules go only once all copies are there. After an error, what is left can be done
/// by calling this again. Remember which rules went off in case an upgrade restores them.
pub fn apply_migration(owner: HWND, old_exe: &Path, new_exe: &Path, port: u16, reverse: Option<u16>) -> Result<MigrationApplied, &'static str> {
    use super::glide_app::switch;
    use super::prompt::{self, Kind, Mark};
    const READ: &str = "Glide couldn’t read Windows Firewall. No changes made.";
    if super::packaged::is_packaged() || !super::glide_app::msi_installed(new_exe) {
        return Err("Open the Glide installed for all users to move firewall rules.");
    }
    if !old_exe.as_os_str().is_empty() {
        let roots = super::glide_app::switch::user_profile_roots();
        let valid = old_exe.file_name().is_some_and(|n| n.eq_ignore_ascii_case("Glide.exe"))
            && crate::app_migrate::per_user_firewall_program(old_exe, new_exe, &roots).is_some();
        if !valid {
            crate::viewer_log!("firewall move: refused invalid source path {}", old_exe.display());
            return Err("Glide can only move firewall rules from a previous Glide installation in your user profile.");
        }
    }
    let read = |e: String| {
        crate::viewer_log!("firewall move: {e}");
        READ
    };
    let (plan, rules) = check_migration(old_exe, new_exe, port, reverse).map_err(read)?;
    if !plan.changes() {
        return Ok(MigrationApplied::Done { changed: false, notes: plan.policy_notes });
    }
    let agreed = logic::describe_migration(&plan, &rules);
    // A few at a time, so they can be read on a small screen. Nothing changes before the last page.
    let pages: Vec<&[String]> = agreed.chunks(3).collect();
    for (n, page) in pages.iter().enumerate() {
        let last = n + 1 == pages.len();
        let title = if pages.len() == 1 { "Move Glide’s firewall rules?".to_string() } else { format!("Move Glide’s firewall rules? ({} of {})", n + 1, pages.len()) };
        let mut text = page.join("\n\n");
        if last {
            text = super::approval::with_note(&format!("{text}\n\nWindows asks for an administrator to change its firewall."));
        }
        if !prompt::confirm(Some(owner), Mark::Attention, &title, &text, (if last { "Move rules" } else { "Next" }, Kind::Primary), "Later") {
            return Ok(MigrationApplied::Later);
        }
    }
    let _com = Com::init();
    let policy = elevated_policy(owner)?;
    let s = snapshot_of(policy, old_exe, "", &migration_paths(old_exe, new_exe)).map_err(read)?;
    // Decided again from what Windows has now. The order it lists them in may differ, the changes may not.
    let off = switch::disabled_msi_rules();
    let plan = logic::migrate_with_history(&s.rules, &old_exe.to_string_lossy(), &new_exe.to_string_lossy(), port, reverse, &off);
    let now = logic::describe_migration(&plan, &s.rules);
    if !logic::same_snapshot(&rules, &s.rules) || !logic::same_changes(&agreed, &now) {
        crate::viewer_log!("firewall move: not what was agreed to: {now:?}");
        return Err("The firewall rules changed in the meantime. No changes made. Look at them again.");
    }
    switch::save_disabled_msi_rules(&logic::turned_off(&plan, &s.rules, &off)).map_err(|e| {
        crate::viewer_log!("firewall move: {e}");
        "Glide couldn’t save which firewall rules must stay off. No changes made."
    })?;
    move_rules(&s, &plan, new_exe).map_err(|what| {
        crate::viewer_log!("firewall move stopped at {what}");
        "Windows Firewall couldn’t finish moving the rules. Check app.log for the failed change and review the remaining rules again."
    })?;
    crate::viewer_log!("firewall move: done ({} turned off, {} copied, {} removed)", plan.disable.len(), plan.carry.len(), plan.remove.len());
    Ok(MigrationApplied::Done { changed: true, notes: plan.policy_notes })
}

/// Does what `plan` says, in the order that never leaves more open than before. Err: the change that
/// failed; nothing after it was done.
fn move_rules(s: &Snapshot, plan: &FirewallMigration, new_exe: &Path) -> Result<(), String> {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or_default();
    let temp = |action: &str, i: usize| BSTR::from(format!("Glide {action} {}-{stamp}-{i}", std::process::id()));
    let step = |action: &str, i: usize, result: windows::core::Result<()>| {
        let what = format!("{action} {}", logic::describe_rule(&s.rules[i]));
        match result {
            Ok(()) => {
                crate::viewer_log!("firewall move: {what}");
                Ok(())
            }
            Err(e) => {
                crate::viewer_log!("firewall move: FAILED: {what}: {e}");
                Err(what)
            }
        }
    };
    // Only local rules have a COM object, and only those are ever in a plan.
    let com = |i: usize| s.com.get(i).ok_or_else(|| windows::core::Error::from(E_FAIL));
    // SAFETY: COM calls on live objects.
    unsafe {
        let list = s.policy.Rules().map_err(|e| format!("reading the rules ({e})"))?;
        for &i in &plan.disable {
            let disabled = com(i).and_then(|r| {
                r.SetEnabled(VARIANT_FALSE)?;
                if r.Enabled()?.as_bool() {
                    return Err(windows::core::Error::from(E_FAIL));
                }
                Ok(())
            });
            step("turn off", i, disabled)?;
        }
        for &i in &plan.carry {
            step("copy", i, com(i).and_then(|r| copy_rule(&list, r, &s.rules[i], new_exe, &temp("copy", i))))?;
        }
        for &i in &plan.remove {
            let removed = com(i).and_then(|r| {
                // INetFwRules removes by name, and names repeat: give the rule a unique one first.
                let unique = temp("removal", i);
                r.SetName(&unique)?;
                list.Remove(&unique).inspect_err(|_| {
                    let _ = r.SetName(&BSTR::from(s.rules[i].name.as_str()));
                })
            });
            step("remove", i, removed)?;
        }
    }
    Ok(())
}

/// Glide.exe's read-only check (This computer window): the host agent's `port`, `reverse` (the
/// viewer's listen port) while reverse connect is on, and the old programs' rules. In the
/// Microsoft Store package, its manifest's rule counts too (`firewall::apply_packaged_manifest`).
pub fn app_check(exe: &Path, port: u16, reverse: Option<u16>) -> Result<logic::AppCheck, String> {
    app_check_rules(exe, port, reverse).map(|(check, _)| check)
}

/// `app_check`, and the rules it was decided from (for the log around Repair).
pub fn app_check_rules(exe: &Path, port: u16, reverse: Option<u16>) -> Result<(logic::AppCheck, Vec<Rule>), String> {
    let _com = Com::init();
    let s = snapshot_with(exe, logic::APP_RULE, &old_programs(exe))?;
    let path = exe.to_string_lossy();
    let check = logic::app_check(&s.rules, &path, port, reverse, s.public, s.blocks_all);
    let check = if super::packaged::is_packaged() { logic::apply_packaged_manifest(check, port) } else { check };
    Ok((check, s.rules))
}

/// Windows' own firewall object, running as administrator: one UAC prompt naming Windows Firewall,
/// owned by `owner`. The object lives in a System32 process that Windows starts from its
/// machine-wide registration, so nothing in Glide's folder or the user's settings is loaded into
/// it. Err: what to tell the user (nothing was changed). COM must be initialised.
pub(crate) fn elevated_policy(owner: HWND) -> Result<INetFwPolicy2, &'static str> {
    let mut opts = BIND_OPTS3 { hwnd: owner, ..Default::default() };
    opts.Base.Base.cbStruct = std::mem::size_of::<BIND_OPTS3>() as u32;
    opts.Base.dwClassContext = CLSCTX_LOCAL_SERVER.0;
    let name: Vec<u16> = format!("Elevation:Administrator!new:{{{NetFwPolicy2:?}}}").encode_utf16().chain([0]).collect();
    // SAFETY: `name` is NUL-terminated; a BIND_OPTS3 starts with a BIND_OPTS, whose cbStruct says
    // which one it is.
    unsafe { CoGetObject(PCWSTR(name.as_ptr()), Some(std::ptr::from_ref(&opts).cast())) }.map_err(|e: windows::core::Error| {
        crate::viewer_log!("Windows Firewall as administrator: {e}");
        if e.code() == ERROR_CANCELLED.to_hresult() {
            "Windows approval cancelled. No changes made."
        } else {
            "Windows didn't allow changing the firewall. No changes made. Ask your administrator."
        }
    })
}

/// Repair for Glide.exe at `exe` (`firewall::app_repair`): removes the old programs' rules in its
/// folder, disables Windows prompt blocks, and makes sure Glide's own rules are there: "Glide" for
/// `port` and, when given, "Glide (reverse connect)" for `reverse`. One UAC prompt
/// (`elevated_policy`); Err when it was refused. Every change, and the result, is logged.
pub fn repair(owner: HWND, exe: &Path, port: u16, reverse: Option<u16>) -> Result<Repaired, &'static str> {
    // The package's rules are Windows' business (its manifest), and This computer offers no Repair there.
    if super::packaged::is_packaged() {
        crate::viewer_log!("firewall repair: not used in the Microsoft Store package");
        return Ok(Repaired::Refused);
    }
    let _com = Com::init();
    let policy = elevated_policy(owner)?;
    Ok(app_repair(policy, exe, port, reverse))
}

fn app_repair(policy: INetFwPolicy2, exe: &Path, port: u16, reverse: Option<u16>) -> Repaired {
    let s = match snapshot_of(policy, exe, logic::APP_RULE, &old_programs(exe)) {
        Ok(s) => s,
        Err(e) => {
            crate::viewer_log!("firewall repair: {e}");
            crate::viewer_log!("Windows Firewall repair: FAILED (can't read the rules)");
            return Repaired::Failed;
        }
    };
    let path = exe.to_string_lossy();
    let plan = logic::app_repair(&s.rules, &path, port, reverse, s.blocks_all);
    crate::viewer_log!(
        "firewall repair for {path}: TCP {port}{}; {} matching rule(s){}",
        reverse.map(|r| format!(" and {r} (reverse connect)")).unwrap_or_default(),
        s.rules.len(),
        if s.blocks_all { "; Windows Firewall blocks all incoming connections" } else { "" }
    );
    for r in &s.rules {
        crate::viewer_log!("firewall repair: found {}", logic::describe_rule(r));
    }
    let mut failed = 0;
    unsafe {
        let list = match s.policy.Rules() {
            Ok(l) => l,
            Err(e) => {
                crate::viewer_log!("firewall repair: {e}");
                crate::viewer_log!("Windows Firewall repair: FAILED (can't change the rules)");
                return Repaired::Failed;
            }
        };
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or_default();
        for (n, &i) in plan.remove.iter().enumerate() {
            let what = logic::describe_rule(&s.rules[i]);
            // INetFwRules removes by name, and names repeat: give the rule a unique one first.
            let unique = BSTR::from(format!("Glide removal {}-{stamp}-{n}", std::process::id()));
            match s.com[i].SetName(&unique).and_then(|_| list.Remove(&unique)) {
                Ok(()) => crate::viewer_log!("firewall repair: removed {what}"),
                Err(e) => {
                    crate::viewer_log!("firewall repair: can't remove {what}: {e}");
                    failed += 1;
                }
            }
        }
        for &i in &plan.disable {
            let what = logic::describe_rule(&s.rules[i]);
            match s.com[i].SetEnabled(VARIANT_FALSE) {
                Ok(()) => crate::viewer_log!("firewall repair: disabled {what}"),
                Err(e) => {
                    crate::viewer_log!("firewall repair: can't disable {what}: {e}");
                    failed += 1;
                }
            }
        }
        for &(name, p) in &plan.add {
            match new_allow_rule(name, exe, p).and_then(|r| list.Add(&r)) {
                Ok(()) => crate::viewer_log!("firewall repair: added “{name}” (Allow TCP {p}, Private+Domain) for {path}"),
                Err(e) => {
                    crate::viewer_log!("firewall repair: can't add “{name}” (TCP {p}): {e}");
                    failed += 1;
                }
            }
        }
    }
    crate::viewer_log!("{}", logic::repair_result(&plan, failed));
    if failed > 0 {
        Repaired::Failed
    } else if plan.refused {
        Repaired::Refused
    } else {
        Repaired::Done
    }
}

/// An Allow rule for `exe` on TCP `port`, not in the firewall yet: adding it needs `elevated_policy`.
fn new_allow_rule(name: &str, exe: &Path, port: u16) -> windows::core::Result<INetFwRule> {
    unsafe {
        let r: INetFwRule = CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER)?;
        r.SetName(&BSTR::from(name))?;
        r.SetApplicationName(&BSTR::from(exe.to_string_lossy().as_ref()))?;
        r.SetDirection(NET_FW_RULE_DIR_IN)?;
        r.SetAction(NET_FW_ACTION_ALLOW)?;
        r.SetProtocol(NET_FW_IP_PROTOCOL_TCP.0)?;
        r.SetLocalPorts(&BSTR::from(port.to_string()))?;
        r.SetProfiles(NET_FW_PROFILE2_PRIVATE.0 | NET_FW_PROFILE2_DOMAIN.0)?;
        r.SetEnabled(VARIANT_TRUE)?;
        Ok(r)
    }
}

/// A started elevated step (its process handle).
pub struct Elevated(HANDLE);

// The handle is only waited on and closed, from whichever thread holds it.
unsafe impl Send for Elevated {}

impl Elevated {
    /// Waits (at most a minute) for the step; its exit code, or None if it didn't finish.
    pub fn wait(self) -> Option<i32> {
        use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
        unsafe {
            let mut code = 0u32;
            let done = WaitForSingleObject(self.0, 60_000) == WAIT_OBJECT_0 && GetExitCodeProcess(self.0, &mut code).is_ok();
            done.then_some(code as i32)
        }
    }
}

impl Drop for Elevated {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Starts this exe elevated with `args` (`--usb-setup …`): one UAC prompt, owned by `owner`.
///
/// Only for what no Windows component can do for us (usbipd's bind and unbind): in a per-user
/// install the user's own programs can replace this exe before it starts, and nothing it does then
/// could tell (docs/THREAT_MODEL.md, #129). Once releases are signed, this is where to check
/// the file's signature and hold the file open without write or delete sharing until it runs.
/// That alone doesn't cover libraries planted beside it which Windows loads while it starts.
pub fn elevate(owner: HWND, args: &str) -> Result<Elevated, &'static str> {
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    let exe = std::env::current_exe().map_err(|_| "Cannot read this program's path.")?;
    let file: Vec<u16> = exe.as_os_str().to_string_lossy().encode_utf16().chain([0]).collect();
    let params: Vec<u16> = args.encode_utf16().chain([0]).collect();
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        hwnd: owner,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    if let Err(e) = unsafe { ShellExecuteExW(&mut sei) } {
        return Err(if e.code() == ERROR_CANCELLED.to_hresult() { "Windows approval cancelled. No changes made." } else { "Could not start the USB setup step." });
    }
    if sei.hProcess.is_invalid() || sei.hProcess.0.is_null() {
        return Err("Could not start the USB setup step.");
    }
    Ok(Elevated(sei.hProcess))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_with_the_machines_variables_only() {
        // What a program of the user's can do to Glide's environment.
        std::env::set_var("GLIDE_EXPAND_TEST", r"C:\Evil");
        std::env::set_var("ALLUSERSPROFILE", r"C:\Evil");
        assert_eq!(expand(r"%GLIDE_EXPAND_TEST%\Glide.exe"), r"%GLIDE_EXPAND_TEST%\Glide.exe");
        let data = expand(r"%ALLUSERSPROFILE%\x");
        assert!(!data.contains("Evil") && !data.contains('%'), "{data}");
        assert!(expand(r"%SystemRoot%\System32\svchost.exe").to_lowercase().ends_with(r":\windows\system32\svchost.exe"));
        assert_eq!(expand(r"C:\100% plain\a.exe"), r"C:\100% plain\a.exe");
    }

    /// The whole repair through Windows' elevated firewall object, on this PC's real firewall (for
    /// a program that doesn't exist; its rules are removed again). Shows a UAC prompt, so it is
    /// ignored: CI runs it by name as an unelevated administrator on a throwaway machine.
    #[test]
    #[ignore = "changes the firewall and asks for administrator approval"]
    fn repair_through_the_elevated_object() {
        let exe = Path::new(r"C:\glide-firewall-test\Glide.exe");
        let _com = Com::init();
        // SAFETY: COM calls on live objects.
        let plain: INetFwPolicy2 = unsafe { CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER) }.unwrap();
        let direct = unsafe { plain.Rules().unwrap().Add(&new_allow_rule("Glide test (unelevated)", exe, 7421).unwrap()) };
        assert!(direct.is_err(), "run this unelevated: the process could change the firewall by itself");
        let policy = elevated_policy(HWND::default()).unwrap();
        let list = unsafe { policy.Rules() }.unwrap();
        // An old program's rule beside it, to be removed.
        let old = exe.with_file_name("glide-host.exe");
        unsafe { list.Add(&new_allow_rule("Glide firewall test (old)", &old, 7421).unwrap()) }.unwrap();
        assert_eq!(app_check(exe, 7421, Some(7420)).unwrap().old, 1);
        assert_ne!(app_repair(policy.clone(), exe, 7421, Some(7420)), Repaired::Failed);
        let (check, rules) = app_check_rules(exe, 7421, Some(7420)).unwrap();
        let mine: Vec<&Rule> = rules.iter().filter(|r| logic::norm_path(&r.app).starts_with(r"c:\glide-firewall-test\")).collect();
        // Clean up before judging.
        for r in &mine {
            let name = BSTR::from(format!("Glide firewall test {}", r.local_ports));
            unsafe {
                let items: IEnumVARIANT = list._NewEnum().unwrap().cast().unwrap();
                let mut v = [VARIANT::default()];
                let mut got = 0u32;
                while items.Next(&mut v, &mut got) == S_OK && got == 1 {
                    let rule = v[0].Anonymous.Anonymous.Anonymous.pdispVal.as_ref().and_then(|d| d.cast::<INetFwRule>().ok());
                    let _ = VariantClear(&mut v[0]);
                    if let Some(x) = rule.filter(|x| read_rule(x).is_ok_and(|data| data.app == r.app)) {
                        x.SetName(&name).unwrap();
                        list.Remove(&name).unwrap();
                        break;
                    }
                }
            }
        }
        assert!(check.own && check.old == 0, "{check:?}");
        assert_eq!(mine.len(), 2, "{mine:?}");
        assert_eq!(app_check_rules(exe, 7421, Some(7420)).unwrap().1.iter().filter(|r| r.app.contains("glide-firewall-test")).count(), 0);
    }
}
