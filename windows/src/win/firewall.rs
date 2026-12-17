//! Windows Firewall through the `INetFwPolicy2` COM API: This computer's read-only check
//! (unelevated) and the repairs, which run this same exe elevated (`--repair-firewall`, one UAC
//! prompt naming Glide) and wait for its exit code. No PowerShell. The decisions are in
//! `crate::firewall`; this module only reads and writes rules.
//!
//! `INetFwPolicy2::Rules` lists this PC's own (local) rules but not their IDs, which is how Windows'
//! prompt rules ("TCP Query User{…}") are told apart, so the local rules are also read from the
//! registry, where they are stored by ID (Administrators can read it; standard users may not, and
//! then the elevated repair decides). Group Policy rules are read from the registry too: they are
//! reported, never changed.

use crate::firewall::{self as logic, HostCheck, HostRepair, Rule, Source};
use crate::setup::FirewallStatus;
use std::path::Path;
use windows::core::{w, Interface, BSTR, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::NetworkManagement::WindowsFirewall::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Ole::IEnumVARIANT;
use windows::Win32::System::Registry::{RegCloseKey, RegEnumValueW, RegOpenKeyExW, RegQueryInfoKeyW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, REG_SZ};
use windows::Win32::System::Variant::{VariantClear, VARIANT, VT_DISPATCH};

/// The internal flag both exes handle first thing (before anything else starts): the elevated
/// half of Repair. glide-host: `--repair-firewall --port N`; glide-client: `--repair-firewall
/// --program PATH`.
pub const REPAIR_FLAG: &str = "--repair-firewall";
/// Glide.exe: also allow reverse connect's port (`--repair-firewall --port 7421 --reverse-port 7420`).
pub const REVERSE_PORT_FLAG: &str = "--reverse-port";

/// The elevated repair's exit codes (`crate::firewall::repair_exit_text` says what they mean).
pub use crate::firewall::{EXIT_FAILED, EXIT_OK, EXIT_REFUSED, EXIT_USAGE};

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

pub(crate) fn expand(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let src: Vec<u16> = s.encode_utf16().chain([0]).collect();
    let mut buf = vec![0u16; 1024];
    let n = unsafe { windows::Win32::System::Environment::ExpandEnvironmentStringsW(PCWSTR(src.as_ptr()), Some(&mut buf)) } as usize;
    if n == 0 || n > buf.len() {
        return s.to_string();
    }
    String::from_utf16_lossy(&buf[..n - 1])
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
                if r != ERROR_SUCCESS || ty != REG_SZ.0 {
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

fn read_rule(r: &INetFwRule) -> Rule {
    unsafe {
        let s = |v: windows::core::Result<BSTR>| v.map(|b| String::from_utf16_lossy(&b)).unwrap_or_default();
        Rule {
            name: s(r.Name()),
            app: expand(&s(r.ApplicationName())),
            enabled: r.Enabled().is_ok_and(|b| b.as_bool()),
            inbound: r.Direction().is_ok_and(|d| d == NET_FW_RULE_DIR_IN),
            allow: r.Action().is_ok_and(|a| a == NET_FW_ACTION_ALLOW),
            protocol: r.Protocol().unwrap_or(logic::PROTO_ANY),
            local_ports: s(r.LocalPorts()),
            profiles: r.Profiles().map(|p| p as u32 & logic::PROFILE_ALL).unwrap_or(logic::PROFILE_ALL),
            source: Source::Local,
            prompt: None,
        }
    }
}

/// Reads the firewall. `exe`: only rules naming this program, or named `name`, are kept.
fn snapshot(exe: &Path, name: &str) -> Result<Snapshot, String> {
    snapshot_with(exe, name, &[])
}

/// `snapshot` that also keeps the rules for the programs in `also`.
fn snapshot_with(exe: &Path, name: &str, also: &[std::path::PathBuf]) -> Result<Snapshot, String> {
    let exe = exe.to_string_lossy();
    let also: Vec<String> = also.iter().map(|p| logic::norm_path(&p.to_string_lossy())).collect();
    let keep = |r: &Rule| {
        let app = logic::norm_path(&r.app);
        app == logic::norm_path(&exe) || r.name.eq_ignore_ascii_case(name) || also.contains(&app)
    };
    unsafe {
        let policy: INetFwPolicy2 = CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER).map_err(|e| format!("Windows Firewall: {e}"))?;
        let list = policy.Rules().map_err(|e| format!("Windows Firewall rules: {e}"))?;
        let items: IEnumVARIANT = list._NewEnum().and_then(|u| u.cast()).map_err(|e| format!("Windows Firewall rules: {e}"))?;
        let (mut rules, mut com) = (Vec::new(), Vec::new());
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
                let data = read_rule(&r);
                if keep(&data) {
                    rules.push(data);
                    com.push(r);
                }
            }
        }
        if let Some(stored) = registry_strings(LOCAL_RULES) {
            logic::mark_prompt_rules(&mut rules, &stored);
        }
        for (_, data) in registry_strings(POLICY_RULES).unwrap_or_default() {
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
    let check = logic::AppCheck {
        host: logic::host_check(&s.rules, &path, port, s.public, s.blocks_all),
        reverse: reverse.map(|r| logic::host_check(&s.rules, &path, r, s.public, s.blocks_all)),
        old: logic::old_rules(&s.rules, &path).len(),
        own: logic::has_own_rule(&s.rules, &path, port, logic::APP_RULE)
            && reverse.is_none_or(|r| logic::has_own_rule(&s.rules, &path, r, logic::REVERSE_RULE)),
        packaged: false,
    };
    let check = if super::packaged::is_packaged() { logic::apply_packaged_manifest(check, port) } else { check };
    Ok((check, s.rules))
}

/// Glide.exe's elevated repair (`firewall::app_repair`): removes the old programs' rules in its
/// folder, disables Windows prompt blocks, and makes sure Glide's own rules are there: "Glide" for
/// `port` and, when given, "Glide (reverse connect)" for `reverse`. Every change, and the result,
/// goes to stderr (`repair_main`: no log file); This computer logs the exit code and its checks
/// before and after.
fn app_repair(exe: &Path, port: u16, reverse: Option<u16>) -> i32 {
    let _com = Com::init();
    let s = match snapshot_with(exe, logic::APP_RULE, &old_programs(exe)) {
        Ok(s) => s,
        Err(e) => {
            crate::viewer_log!("firewall repair: {e}");
            crate::viewer_log!("Windows Firewall repair: FAILED (can't read the rules)");
            return EXIT_FAILED;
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
                return EXIT_FAILED;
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
            match new_allow_rule(name, exe, Some(p)).and_then(|r| list.Add(&r)) {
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
        EXIT_FAILED
    } else if plan.refused {
        EXIT_REFUSED
    } else {
        EXIT_OK
    }
}

fn new_allow_rule(name: &str, exe: &Path, port: Option<u16>) -> windows::core::Result<INetFwRule> {
    unsafe {
        let r: INetFwRule = CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER)?;
        r.SetName(&BSTR::from(name))?;
        r.SetApplicationName(&BSTR::from(exe.to_string_lossy().as_ref()))?;
        r.SetDirection(NET_FW_RULE_DIR_IN)?;
        r.SetAction(NET_FW_ACTION_ALLOW)?;
        r.SetProtocol(NET_FW_IP_PROTOCOL_TCP.0)?;
        if let Some(p) = port {
            r.SetLocalPorts(&BSTR::from(p.to_string()))?;
        }
        r.SetProfiles(NET_FW_PROFILE2_PRIVATE.0 | NET_FW_PROFILE2_DOMAIN.0)?;
        r.SetEnabled(VARIANT_TRUE)?;
        Ok(r)
    }
}

/// glide-host's elevated repair: the narrow changes of `firewall::host_repair`.
fn host_repair(exe: &Path, port: u16) -> i32 {
    let _com = Com::init();
    let s = match snapshot(exe, logic::HOST_RULE) {
        Ok(s) => s,
        Err(e) => {
            crate::viewer_log!("firewall repair: {e}");
            return EXIT_FAILED;
        }
    };
    if s.blocks_all {
        return EXIT_REFUSED;
    }
    let HostRepair::Apply { add_allow, disable } = logic::host_repair(&s.rules, &exe.to_string_lossy(), port) else { return EXIT_REFUSED };
    let mut code = EXIT_OK;
    unsafe {
        for i in disable {
            if let Err(e) = s.com[i].SetEnabled(VARIANT_FALSE) {
                crate::viewer_log!("firewall repair: can't disable “{}”: {e}", s.rules[i].name);
                code = EXIT_FAILED;
            }
        }
        if add_allow {
            let added = s.policy.Rules().and_then(|list| list.Add(&new_allow_rule(logic::HOST_RULE, exe, Some(port))?));
            if let Err(e) = added {
                crate::viewer_log!("firewall repair: can't add the {} rule: {e}", logic::HOST_RULE);
                code = EXIT_FAILED;
            }
        }
    }
    code
}

/// glide-client's elevated repair: remove `exe`'s inbound Block rules and old "Glide Viewer" rules,
/// then allow inbound TCP for `exe` on Private and Domain networks (any port, so a later change of
/// the listen port keeps working).
fn viewer_repair(exe: &Path) -> i32 {
    let _com = Com::init();
    let s = match snapshot(exe, logic::VIEWER_RULE) {
        Ok(s) => s,
        Err(e) => {
            crate::viewer_log!("firewall repair: {e}");
            return EXIT_FAILED;
        }
    };
    let mut code = EXIT_OK;
    unsafe {
        let Ok(list) = s.policy.Rules() else { return EXIT_FAILED };
        // INetFwRules removes by name, and names repeat: give each rule a unique one first.
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or_default();
        for (n, i) in logic::viewer_repair(&s.rules, &exe.to_string_lossy()).into_iter().enumerate() {
            let unique = BSTR::from(format!("Glide removal {}-{stamp}-{n}", std::process::id()));
            if let Err(e) = s.com[i].SetName(&unique).and_then(|_| list.Remove(&unique)) {
                crate::viewer_log!("firewall repair: can't remove “{}”: {e}", s.rules[i].name);
                code = EXIT_FAILED;
            }
        }
        if let Err(e) = new_allow_rule(logic::VIEWER_RULE, exe, None).and_then(|r| list.Add(&r)) {
            crate::viewer_log!("firewall repair: can't add the {} rule: {e}", logic::VIEWER_RULE);
            code = EXIT_FAILED;
        }
    }
    code
}

/// `--repair-firewall …` (both exes, elevated by `elevate`). Returns the exit code.
///
/// It writes no log file, like `win::usb_setup::setup_main`: as administrator, opening or
/// rotating a file in the user's own `%LOCALAPPDATA%` could be redirected by a link. What it logs
/// goes to stderr only, which is lost unless the caller redirected it: `dispatch::main` returns
/// before `console::attach_parent`, so even a terminal shows nothing. The unelevated side (This
/// computer) logs what the exit code means and its own firewall checks before and after.
pub fn repair_main(args: &[String]) -> i32 {
    let mut it = args.iter();
    let (mut port, mut reverse, mut program) = (None, None, None);
    while let Some(a) = it.next() {
        match a.as_str() {
            REPAIR_FLAG => {}
            "--port" => port = it.next().and_then(|p| p.parse::<u16>().ok()).filter(|p| *p != 0),
            REVERSE_PORT_FLAG => reverse = Some(it.next().and_then(|p| p.parse::<u16>().ok()).filter(|p| *p != 0)),
            "--program" => program = it.next().cloned(),
            _ => return EXIT_USAGE,
        }
    }
    let Ok(me) = std::env::current_exe() else { return EXIT_FAILED };
    let is_app = me.file_name().is_some_and(|n| n.eq_ignore_ascii_case("Glide.exe"));
    // The package's rules are Windows' business (its manifest), and This computer offers no Repair there.
    if super::packaged::is_packaged() {
        crate::viewer_log!("firewall repair: not used in the Microsoft Store package");
        return EXIT_REFUSED;
    }
    match (port, reverse, program) {
        // A reverse port that isn't one.
        (_, Some(None), _) => EXIT_USAGE,
        // Glide.exe (This computer): the host agent's port, reverse connect's, the old rules.
        (Some(p), r, None) if is_app => app_repair(&me, p, r.flatten()),
        // glide-host (a build without Glide.exe): its own exe.
        (Some(p), None, None) => host_repair(&me, p),
        // glide-client: the viewer at the path the setup window names (the installed copy when
        // Install is ticked): only ever a glide-client.exe, by absolute path.
        (None, None, Some(prog)) => {
            let path = Path::new(&prog);
            let viewer = path.is_absolute() && path.file_name().is_some_and(|n| n.eq_ignore_ascii_case("glide-client.exe"));
            if viewer {
                viewer_repair(path)
            } else {
                EXIT_USAGE
            }
        }
        _ => EXIT_USAGE,
    }
}

/// A started elevated repair (its process handle).
pub struct Elevated(HANDLE);

// The handle is only waited on and closed, from whichever thread holds it.
unsafe impl Send for Elevated {}

impl Elevated {
    /// Waits (at most a minute) for the repair; its exit code, or None if it didn't finish.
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

/// Starts this exe elevated with `args` (`--repair-firewall …`): one UAC prompt, owned by `owner`.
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
        return Err(if e.code() == ERROR_CANCELLED.to_hresult() { "Windows approval cancelled. No changes made." } else { "Could not start the firewall step." });
    }
    if sei.hProcess.is_invalid() || sei.hProcess.0.is_null() {
        return Err("Could not start the firewall step.");
    }
    Ok(Elevated(sei.hProcess))
}

/// A command-line argument for `elevate` (a path: no `"` in Windows paths).
pub fn quote(arg: &str) -> String {
    format!("\"{arg}\"")
}
