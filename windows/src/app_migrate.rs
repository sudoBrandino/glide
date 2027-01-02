//! Moving a 0.7 install (two programs, two sign-in entries) to Glide.exe (docs/design/ONE_APP.md
//! §4): the decisions, platform independent and unit-tested. `win::glide_app` reads the machine
//! into [`Found`], applies the [`Plan`], and keeps the sign-in entry in step with the switch.
//!
//! Principle: an update never unpairs anything and never turns hosting on or off by itself.
//! Config files, identity keys, ports, pins and pairings stay where they are. The switch "Allow
//! this computer to be controlled" (host.json `allowControl`) starts **on** when Glide Host was
//! set to start at sign-in (the Startup shortcut "Glide Host.lnk", a HKCU or HKLM Run value
//! "Glide Host", or the MSI's HOSTAUTOSTART) or has paired viewers, and **off** otherwise. "Open
//! Glide when I sign in" (config.json `open_at_signin`) starts on when the viewer was set to
//! (the HKCU Run value "Glide Viewer"). Both are decided once and then saved.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The one sign-in entry (HKCU, and HKLM for an MSI with HOSTAUTOSTART=1).
pub const RUN_VALUE: &str = "Glide";
/// 0.7's viewer sign-in entry (`setup::RUN_VALUE`).
pub const OLD_VIEWER_RUN_VALUE: &str = "Glide Viewer";
/// 0.7's host Run value (MSI, by hand).
pub const OLD_HOST_RUN_VALUE: &str = "Glide Host";
/// 0.7's host sign-in shortcut in the Startup folder.
pub const OLD_HOST_STARTUP_LINK: &str = "Glide Host.lnk";
/// The one Start menu shortcut.
pub const START_MENU_LINK: &str = "Glide.lnk";
/// 0.7's Start menu shortcuts.
pub const OLD_START_MENU_LINKS: [&str; 3] = ["Glide Viewer.lnk", "Glide Host.lnk", "Glide Host - Pair New Mac.lnk"];
/// The exe names of an install folder.
pub const EXE_NAMES: [&str; 3] = ["Glide.exe", "glide-client.exe", "glide-host.exe"];

/// What is on this machine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    /// host.json `allowControl` (None: never decided).
    pub allow_control: Option<bool>,
    /// The AllowControl policy (HKLM/HKCU `Software\Policies\Glide`): 1 forces on, 0 off.
    pub policy: Option<bool>,
    /// Startup folder "Glide Host.lnk" pointing into Glide's install folder.
    pub host_startup_link: bool,
    /// HKCU Run "Glide Host" pointing into Glide's install folder.
    pub host_run_user: bool,
    /// HKLM Run "Glide Host" (an MSI from before the upgrade, or by hand).
    pub host_run_machine: bool,
    /// The MSI was installed with HOSTAUTOSTART=1 (HKLM `SOFTWARE\Glide\Installer` HostAutostart, a DWORD).
    pub msi_host_autostart: bool,
    /// host.json pairedViewers.
    pub paired_viewers: usize,
    /// config.json `open_at_signin` (None: never decided).
    pub open_at_signin: Option<bool>,
    /// HKCU Run "Glide Viewer" pointing into Glide's install folder.
    pub viewer_run_user: bool,
    /// The MSI was installed with AUTOSTART=1 (HKLM `SOFTWARE\Glide\Installer` Autostart, a DWORD):
    /// "Open Glide when I sign in" starts on for users who haven't chosen.
    pub msi_autostart: bool,
    /// HKLM Run "Glide" (the MSI's sign-in entry): it starts Glide for every user already.
    pub machine_run: bool,
}

/// What to do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    /// The switch, after policy.
    pub allow_control: bool,
    /// The switch is set by policy (greyed out in Settings).
    pub forced: bool,
    /// Save this as host.json `allowControl` (first run: the derived value, never the policy's).
    pub save_allow_control: Option<bool>,
    pub open_at_signin: bool,
    /// Save this as config.json `open_at_signin` (first run).
    pub save_open_at_signin: Option<bool>,
    /// Remove these 0.7 entries (ours only).
    pub remove_host_startup_link: bool,
    pub remove_host_run_user: bool,
    pub remove_viewer_run_user: bool,
    /// HKCU Run "Glide" should exist.
    pub signin_entry: bool,
}

/// The AllowControl policy value (ADMX `AllowControl`): the first source (machine, then user)
/// that has the DWORD decides; 0 forces the switch off, anything else on.
pub const POLICY_VALUE: &str = "AllowControl";

pub fn allow_control_policy(sources: &[&dyn crate::cloud::managed::PolicySource]) -> Option<bool> {
    sources.iter().find_map(|s| s.dword(POLICY_VALUE)).map(|v| v != 0)
}

/// The switch's value when host.json doesn't have one yet: on if the host was set to start at
/// sign-in, or had paired viewers.
pub fn derived_allow_control(f: &Found) -> bool {
    f.host_startup_link || f.host_run_user || f.host_run_machine || f.msi_host_autostart || f.paired_viewers > 0
}

pub fn plan(f: &Found) -> Plan {
    let saved = f.allow_control.unwrap_or_else(|| derived_allow_control(f));
    let allow_control = f.policy.unwrap_or(saved);
    let open_at_signin = f.open_at_signin.unwrap_or(f.viewer_run_user || f.msi_autostart);
    Plan {
        allow_control,
        forced: f.policy.is_some(),
        save_allow_control: f.allow_control.is_none().then_some(saved),
        open_at_signin,
        save_open_at_signin: f.open_at_signin.is_none().then_some(open_at_signin),
        remove_host_startup_link: f.host_startup_link,
        remove_host_run_user: f.host_run_user,
        remove_viewer_run_user: f.viewer_run_user,
        signin_entry: signin_wanted(allow_control, open_at_signin, f.machine_run),
    }
}

/// HKCU Run "Glide" exists exactly while the switch is on or the user chose to open Glide at
/// sign-in, unless the MSI's machine-wide entry already starts Glide for everyone.
pub fn signin_wanted(allow_control: bool, open_at_signin: bool, machine_run: bool) -> bool {
    (allow_control || open_at_signin) && !machine_run
}

/// The app keeps running (tray icon) while the switch is on or a session runs; with neither, it
/// exits once its last window closes.
pub fn keep_running(allow_control: bool, windows_open: bool, sessions: usize) -> bool {
    allow_control || windows_open || sessions > 0
}

/// The text of "Quit Glide?": everything that ends. None: nothing is connected, and Glide quits
/// without a question. `open`: the computers with a window here; `files`: those that look at this
/// PC's files.
pub fn quit_text(open: &[&str], controlled: bool, files: &[&str], window: bool, allow_control: bool) -> Option<String> {
    let mut ends = match open {
        [] => vec![],
        [one] => vec![format!("the connection to {one}")],
        [_, _] | [_, _, _] => vec![format!("the connections to {}", crate::settings::join_words(open))],
        _ => vec![format!("your {} connections to other computers", open.len())],
    };
    if controlled {
        ends.push("the connection from the computer that controls this PC".into());
    }
    match files {
        [] => {}
        [one] => ends.push(format!("the connection through which {one} looks at files on this PC")),
        _ => ends.push(format!("the connections of {} computers to files on this PC", files.len())),
    }
    if ends.is_empty() {
        return None;
    }
    if window {
        ends.push("Glide’s window".into());
    }
    let mut text = format!("This closes {}.", crate::settings::join_words(&ends.iter().map(String::as_str).collect::<Vec<_>>()));
    if allow_control {
        text.push_str("\n\nOther computers can’t control this one until Glide starts again: the next time you sign in, or when you open Glide.");
    }
    Some(text)
}

/// The HKCU Run value: `"C:\…\Glide.exe" --background`.
pub fn run_value(glide_exe: &Path) -> String {
    format!("\"{}\" {}", glide_exe.display(), crate::app_args::BACKGROUND_FLAG)
}

/// A shortcut or Run value target that belongs to this install: one of Glide's exes in the same
/// folder as `glide_exe`. Anything else (another copy elsewhere, someone else's program) stays.
pub fn is_ours(target: &Path, glide_exe: &Path) -> bool {
    let (Some((dir, name)), Some((our_dir, _))) = (split(target), split(glide_exe)) else { return false };
    EXE_NAMES.iter().any(|e| e.eq_ignore_ascii_case(name)) && crate::setup::same_path(Path::new(dir), Path::new(our_dir))
}

/// Whether the Start menu shortcut or the Run value, now starting `current` (None: there is none),
/// should start `glide_exe` instead: when there is none, its program is gone, or it is this
/// install's (an older exe of ours in the same folder). A Glide.exe in another folder that still
/// exists keeps it: running a second copy (one in Downloads, say) doesn't take over the installed
/// one's entries.
pub fn retarget(current: Option<&Path>, current_exists: bool, glide_exe: &Path) -> bool {
    match current {
        None => true,
        Some(_) if !current_exists => true,
        Some(t) => is_ours(t, glide_exe) && !crate::setup::same_path(t, glide_exe),
    }
}

/// A version from an installed program's file properties, including release candidates.
pub fn msi_version_ready(running: &str, installed: &str) -> bool {
    use crate::update::version::Version;
    matches!((Version::parse(running), Version::parse(installed)), (Some(a), Some(b)) if a <= b)
}

/// Only hand over to the product we checked, after commit and while idle.
pub fn msi_handover(original: &str, installed: Option<&str>, checked: &str, committed: bool, idle: bool) -> bool {
    committed && idle && original != checked && installed == Some(checked)
}

/// An installed window can inherit a running host after a crash. Create
/// fresh state on each connection, even when the same host reconnects.
pub struct OlderMsiHost {
    legacy: bool,
    next: Option<Instant>,
}

impl OlderMsiHost {
    pub fn connected(app: &str, host: &str) -> Option<Self> {
        use crate::update::version::older;
        older(host, app).then(|| Self { legacy: !older("1.1.1", host), next: None })
    }

    pub fn observe(&mut self, status: &crate::ipc::AgentStatus, now: Instant) {
        if status.key.is_empty() || status.host_session != crate::ipc::HostSession::None || status.cloud_session.is_some()
            || status.hold || !status.files_open.is_empty() || status.pairing_left.is_some()
        {
            self.next = None;
            return;
        }
        // 1.1.1 ignores HandOver and doesn't report reconnect holds. Its
        // files::kept::KEEP_FOR (30 min) outlasts PASTES_FOR (2 min),
        // privacy::GRACE (10 s) and privacy::LEFT_ALONE (10 min).
        let delay = if self.legacy { Duration::from_secs(30 * 60 + 1) } else { Duration::ZERO };
        self.next.get_or_insert(now + delay);
    }

    /// The pipe sends only changes. Check the deadline on the supervisor's
    /// timer, including retries if the host still has a transfer to resume.
    pub fn message(&mut self, now: Instant) -> Option<crate::ipc::Msg> {
        if now < self.next? {
            return None;
        }
        self.next = Some(now + Duration::from_secs(5));
        Some(if self.legacy { crate::ipc::Msg::Quit {} } else { crate::ipc::Msg::HandOver {} })
    }
}

/// Keep a temporary gap in MSI-owned policy from turning off sharing. A
/// missing commit action must never disable policy reloads indefinitely.
pub fn wait_for_msi(since: &mut Option<Instant>, ready: bool, now: Instant) -> bool {
    if ready {
        *since = None;
        return false;
    }
    now.duration_since(*since.get_or_insert(now)) < Duration::from_secs(180)
}

#[derive(Default)]
pub struct MsiRetry {
    product: String,
    attempt: usize,
    next: Option<Instant>,
}

impl MsiRetry {
    pub fn due(&self, product: &str, now: Instant) -> bool {
        self.product != product || self.next.is_none_or(|t| now >= t)
    }

    pub fn tried(&mut self, product: &str, now: Instant) {
        if self.product != product {
            self.product = product.into();
            self.attempt = 0;
        }
        let delays = [5, 30, 120, 300];
        self.next = Some(now + Duration::from_secs(delays[self.attempt]));
        self.attempt = (self.attempt + 1).min(delays.len() - 1);
    }
}

/// During takeover the old program deliberately still exists until its entries are safe.
pub fn retarget_for_msi(current: Option<&Path>, current_exists: bool, msi_exe: &Path, old_dir: &Path) -> bool {
    retarget(current, current_exists, msi_exe)
        || current.is_some_and(|t| !crate::setup::same_path(t, msi_exe) && is_ours(t, &old_dir.join("Glide.exe")))
}

/// Only ordinary absolute paths on a drive. Reject aliases, traversal and system folders
/// before the Windows side checks the actual directory chain for reparse points.
pub fn is_safe_per_user_dir(old_dir: &Path, msi_dir: &Path) -> bool {
    let Some(path) = old_dir.to_str() else { return false };
    let path = path.replace('/', "\\").to_lowercase();
    let path = path.trim_end_matches('\\');
    let Some((drive, rest)) = path.split_once(":\\") else { return false };
    if drive.len() != 1 || !drive.as_bytes()[0].is_ascii_alphabetic() || rest.contains([':', '\0']) {
        return false;
    }
    if rest.split('\\').any(|part| part.is_empty() || part.ends_with(['.', ' ']) || matches!(part, "windows" | "program files" | "program files (x86)" | "programdata")) {
        return false;
    }
    let msi = crate::firewall::norm_path(&msi_dir.to_string_lossy());
    !msi.is_empty() && path != msi && !path.starts_with(&format!("{msi}\\")) && !msi.starts_with(&format!("{path}\\"))
}

pub fn removable_per_user_files<'a>(names: &[&'a str]) -> Vec<&'a str> {
    names.iter().copied().filter(|n| EXE_NAMES.iter().any(|exe| n.eq_ignore_ascii_case(exe)) || n.eq_ignore_ascii_case(crate::update::swap::FOLDER)).collect()
}

/// Whether `path` lives strictly inside `profile_dir` (e.g. `%USERPROFILE%` or `%LOCALAPPDATA%`):
/// case-insensitive, slash-normalized, and never matching a sibling prefix like `C:\Users\me2`.
pub fn is_under_user_profile(path: &Path, profile_dir: &Path) -> bool {
    let p = crate::firewall::norm_path(&path.to_string_lossy());
    let base = crate::firewall::norm_path(&profile_dir.to_string_lossy());
    if p.is_empty() || base.is_empty() {
        return false;
    }
    p.strip_prefix(&base).is_some_and(|rest| rest.starts_with('\\') && rest.len() > 1)
}

/// Whether `app` is one of Glide's executables (`Glide.exe`, `glide-client.exe`, `glide-host.exe`)
/// in a safe per-user folder under this user's `profile_roots` and distinct from `msi_exe`.
/// Returns that folder's `Glide.exe` path so legacy forwarder rules map to the same install.
pub fn per_user_firewall_program(app: &Path, msi_exe: &Path, profile_roots: &[PathBuf]) -> Option<PathBuf> {
    let (dir, name) = split(app)?;
    if !EXE_NAMES.iter().any(|e| e.eq_ignore_ascii_case(name)) {
        return None;
    }
    let dir_trimmed = dir.trim_end_matches(['\\', '/']);
    let (msi_dir, _) = split(msi_exe)?;
    if !is_safe_per_user_dir(Path::new(dir_trimmed), Path::new(msi_dir)) {
        return None;
    }
    if !profile_roots.iter().any(|root| is_under_user_profile(app, root)) {
        return None;
    }
    Some(PathBuf::from(format!("{dir_trimmed}\\Glide.exe")))
}

/// Prefer LocalAppData. An entry on its own is also enough for a complete install
/// (both forwarders beside Glide.exe). A lone portable copy needs matching entries.
pub fn discover_candidates(
    default_local: Option<&Path>,
    run_target: Option<&Path>,
    shortcut_target: Option<&Path>,
    profile_roots: &[PathBuf],
    msi_exe: Option<&Path>,
    has_forwarders: impl Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    let msi_dir = msi_exe.and_then(split).map_or(r"C:\Program Files\Glide", |(dir, _)| dir);
    let valid = |p: &Path| {
        let Some((dir, name)) = split(p) else { return false };
        name.eq_ignore_ascii_case("Glide.exe")
            && is_safe_per_user_dir(Path::new(dir), Path::new(msi_dir))
            && profile_roots.iter().any(|root| is_under_user_profile(p, root))
    };
    let mut out = Vec::new();
    if let Some(local) = default_local.filter(|p| valid(p)) {
        out.push(local.to_path_buf());
    }
    let both = run_target.zip(shortcut_target).is_some_and(|(a, b)| crate::setup::same_path(a, b));
    for p in [run_target, shortcut_target].into_iter().flatten() {
        if valid(p) && !out.iter().any(|o| crate::setup::same_path(o, p)) && (both || has_forwarders(p)) {
            out.push(p.to_path_buf());
        }
    }
    out
}

/// (folder, file name) of a Windows path, on any OS (`\` and `/` both separate).
fn split(p: &Path) -> Option<(&str, &str)> {
    let s = p.to_str()?;
    let i = s.rfind(['\\', '/'])?;
    Some((&s[..i], &s[i + 1..])).filter(|(d, n)| !d.is_empty() && !n.is_empty())
}

/// A Run value (`"C:\…\glide-client.exe" --startup`) that starts one of our exes.
pub fn run_value_is_ours(value: &str, glide_exe: &Path) -> bool {
    crate::signin::split_run_value(value).is_some_and(|(exe, _)| is_ours(Path::new(&exe), glide_exe))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn msi_replaces_only_an_older_idle_host() {
        use crate::ipc::{AgentStatus, HostSession, Msg};
        let now = Instant::now();
        for host in ["1.1.3", "1.1.4", "unknown"] {
            assert!(OlderMsiHost::connected("1.1.3", host).is_none());
        }
        let mut host = OlderMsiHost::connected("1.1.3", "1.1.2").unwrap();
        let mut s = AgentStatus::default();
        host.observe(&s, now);
        assert_eq!(host.message(now), None);
        s.key = "ready".into();
        host.observe(&s, now);
        assert_eq!(host.message(now), Some(Msg::HandOver {}));
        assert_eq!(host.message(now), None);
        assert_eq!(host.message(now + Duration::from_secs(5)), Some(Msg::HandOver {}));
        for session in [HostSession::Direct, HostSession::Cloud, HostSession::Files] {
            s.host_session = session;
            host.observe(&s, now);
            assert_eq!(host.message(now + Duration::from_secs(60)), None);
        }
    }

    #[test]
    fn msi_legacy_host_needs_continuous_idle_on_one_connection() {
        use crate::ipc::{AgentStatus, HostSession, Msg};
        let connect = || OlderMsiHost::connected("1.1.2", "1.1.1").unwrap();
        let mut host = connect();
        let mut s = AgentStatus { key: "ready".into(), ..Default::default() };
        let mut now = Instant::now();
        let hold = Duration::from_secs(30 * 60);
        host.observe(&s, now);
        assert_eq!(host.message(now), None);
        now += hold;
        assert_eq!(host.message(now), None);
        s.host_session = HostSession::Files;
        host.observe(&s, now);
        s.host_session = HostSession::None;
        host.observe(&s, now);
        now += hold;
        assert_eq!(host.message(now), None);
        s.hold = true;
        host.observe(&s, now);
        now += hold;
        assert_eq!(host.message(now), None);
        s.hold = false;
        host.observe(&s, now);
        now += hold;
        let mut reconnected = connect();
        reconnected.observe(&s, now);
        now += Duration::from_secs(1);
        host.observe(&s, now); // another idle report doesn't extend the wait
        assert_eq!(host.message(now), Some(Msg::Quit {}));
        assert_eq!(reconnected.message(now), None);
        assert_eq!(reconnected.message(now + hold), Some(Msg::Quit {}));
    }

    #[test]
    fn msi_policy_wait_expires_and_resets_only_when_ready() {
        let now = Instant::now();
        let mut since = None;
        assert!(wait_for_msi(&mut since, false, now));
        assert!(!wait_for_msi(&mut since, false, now + Duration::from_secs(180)));
        assert!(!wait_for_msi(&mut since, false, now + Duration::from_secs(200)));
        assert!(!wait_for_msi(&mut since, true, now + Duration::from_secs(201)));
        assert!(wait_for_msi(&mut since, false, now + Duration::from_secs(202)));
    }

    #[test]
    fn msi_retries_less_often_until_a_different_product_arrives() {
        let mut now = Instant::now();
        let mut retry = MsiRetry::default();
        for seconds in [5, 30, 120, 300, 300] {
            assert!(retry.due("new", now));
            retry.tried("new", now);
            now += Duration::from_secs(seconds);
            assert!(!retry.due("new", now - Duration::from_secs(1)));
        }
        retry.tried("new", now);
        assert!(retry.due("another", now));
        retry.tried("another", now);
        assert!(retry.due("another", now + Duration::from_secs(5)));
    }

    #[test]
    fn installed_glide_waits_for_commit_and_idle() {
        assert!(!msi_handover("old", Some("old"), "old", true, true));
        assert!(!msi_handover("old", None, "new", true, true));
        assert!(!msi_handover("old", Some("new"), "new", false, true));
        assert!(!msi_handover("old", Some("new"), "new", true, false));
        assert!(msi_handover("old", Some("new"), "new", true, true));
        assert!(!msi_handover("old", Some("old"), "new", true, true)); // rolled back
        assert!(!msi_handover("old", Some("third"), "new", true, true));
    }

    struct Dword(Option<u32>);
    impl crate::cloud::managed::PolicySource for Dword {
        fn string(&self, _: &str) -> Option<String> {
            None
        }
        fn multi_string(&self, _: &str) -> Option<Vec<String>> {
            None
        }
        fn dword(&self, name: &str) -> Option<u32> {
            self.0.filter(|_| name == POLICY_VALUE)
        }
    }

    #[test]
    fn quitting_asks_only_when_something_is_connected() {
        assert_eq!(quit_text(&[], false, &[], true, true), None);
        assert_eq!(quit_text(&["Studio"], false, &[], false, false).unwrap(), "This closes the connection to Studio.");
        let all = quit_text(&["Studio", "Laptop"], true, &[], true, true).unwrap();
        assert!(all.starts_with("This closes the connections to Studio and Laptop, the connection from the computer that controls this PC and Glide’s window.\n\nOther computers can’t control this one until"), "{all}");
        assert_eq!(quit_text(&["a", "b", "c", "d"], false, &["Studio"], false, false).unwrap(), "This closes your 4 connections to other computers and the connection through which Studio looks at files on this PC.");
        assert!(quit_text(&[], false, &["a", "b"], false, true).unwrap().starts_with("This closes the connections of 2 computers to files on this PC."));
    }

    #[test]
    fn msi_failed_uninstall_restores_signin_from_saved_choices() {
        let exe = Path::new(r"C:\Program Files\Glide\Glide.exe");
        assert!(run_value_is_ours(&run_value(exe), exe));
        assert!(!run_value_is_ours(&run_value(Path::new(r"D:\Glide\Glide.exe")), exe));
        for (allow, open) in [(true, false), (false, true), (false, false)] {
            let saved = Found { allow_control: Some(allow), open_at_signin: Some(open), ..Default::default() };
            let next = plan(&saved);
            assert_eq!(next.signin_entry && retarget(None, false, exe), allow || open);
            assert_eq!((next.save_allow_control, next.save_open_at_signin), (None, None));
            assert!(!plan(&Found { machine_run: true, ..saved }).signin_entry);
        }
    }

    #[test]
    fn msi_autostart_opens_at_signin_until_the_user_chooses() {
        let p = plan(&Found { msi_autostart: true, machine_run: true, ..Default::default() });
        assert!(p.open_at_signin && !p.allow_control && !p.signin_entry);
        assert_eq!(p.save_open_at_signin, Some(true));
        let p = plan(&Found { msi_autostart: true, open_at_signin: Some(false), ..Default::default() });
        assert!(!p.open_at_signin);
    }

    #[test]
    fn entries_follow_this_install_only() {
        let exe = Path::new(r"C:\Users\me\AppData\Local\Glide\Glide.exe");
        assert!(retarget(None, false, exe));
        assert!(!retarget(Some(exe), true, exe), "already ours");
        assert!(retarget(Some(Path::new(r"C:\Users\me\AppData\Local\Glide\glide-client.exe")), true, exe));
        let other = Path::new(r"C:\Users\me\Downloads\Glide.exe");
        assert!(!retarget(Some(other), true, exe), "another copy that still exists keeps it");
        assert!(retarget(Some(other), false, exe), "a copy that is gone doesn't");
        assert!(!retarget(Some(Path::new(r"C:\Tools\other.exe")), true, exe));
    }

    #[test]
    fn policy() {
        assert_eq!(allow_control_policy(&[&Dword(None), &Dword(None)]), None);
        assert_eq!(allow_control_policy(&[&Dword(None), &Dword(Some(1))]), Some(true));
        // The machine's value wins over the user's.
        assert_eq!(allow_control_policy(&[&Dword(Some(0)), &Dword(Some(1))]), Some(false));
        assert_eq!(allow_control_policy(&[&Dword(Some(7))]), Some(true));
    }

    const EXE: &str = r"C:\Users\me\AppData\Local\Glide\Glide.exe";

    #[test]
    fn owners_gaming_pc() {
        // 0.7.2: the viewer starts at sign-in (Run "Glide Viewer" --startup), the host from the
        // Startup shortcut, paired with a Mac in both directions.
        let f = Found { host_startup_link: true, paired_viewers: 1, viewer_run_user: true, ..Default::default() };
        let p = plan(&f);
        assert!(p.allow_control && !p.forced && p.open_at_signin && p.signin_entry);
        assert_eq!(p.save_allow_control, Some(true));
        assert_eq!(p.save_open_at_signin, Some(true));
        assert!(p.remove_host_startup_link && p.remove_viewer_run_user && !p.remove_host_run_user);
    }

    #[test]
    fn new_install_is_off() {
        let p = plan(&Found::default());
        assert!(!p.allow_control && !p.open_at_signin && !p.signin_entry);
        assert_eq!((p.save_allow_control, p.save_open_at_signin), (Some(false), Some(false)));
        assert!(!p.remove_host_startup_link && !p.remove_host_run_user && !p.remove_viewer_run_user);
    }

    #[test]
    fn each_old_host_entry_turns_it_on() {
        for f in [
            Found { host_startup_link: true, ..Default::default() },
            Found { host_run_user: true, ..Default::default() },
            Found { host_run_machine: true, ..Default::default() },
            Found { msi_host_autostart: true, ..Default::default() },
            Found { paired_viewers: 2, ..Default::default() },
        ] {
            let p = plan(&f);
            assert!(p.allow_control && p.signin_entry, "{f:?}");
            assert!(!p.open_at_signin, "hosting doesn't open a window at sign-in");
        }
        // Only the viewer started at sign-in: open Glide at sign-in, hosting stays off.
        let p = plan(&Found { viewer_run_user: true, ..Default::default() });
        assert!(!p.allow_control && p.open_at_signin && p.signin_entry);
    }

    #[test]
    fn decided_once() {
        // Turned off later: old leftovers (pairings) don't turn it back on.
        let f = Found { allow_control: Some(false), open_at_signin: Some(false), paired_viewers: 3, ..Default::default() };
        let p = plan(&f);
        assert!(!p.allow_control && !p.signin_entry);
        assert_eq!((p.save_allow_control, p.save_open_at_signin), (None, None));
        let p = plan(&Found { allow_control: Some(true), open_at_signin: Some(false), ..Default::default() });
        assert!(p.allow_control && p.signin_entry && p.save_allow_control.is_none());
    }

    #[test]
    fn policy_wins_but_isnt_saved() {
        let p = plan(&Found { policy: Some(true), ..Default::default() });
        assert!(p.allow_control && p.forced);
        assert_eq!(p.save_allow_control, Some(false), "the user's own choice stays what it was");
        let p = plan(&Found { policy: Some(false), allow_control: Some(true), ..Default::default() });
        assert!(!p.allow_control && p.forced && !p.signin_entry);
    }

    #[test]
    fn machine_entry_replaces_the_users() {
        let p = plan(&Found { allow_control: Some(true), machine_run: true, ..Default::default() });
        assert!(p.allow_control && !p.signin_entry);
        assert!(!signin_wanted(false, false, false));
        assert!(signin_wanted(false, true, false));
        assert!(!signin_wanted(true, true, true));
    }

    #[test]
    fn lifetime() {
        assert!(keep_running(true, false, 0));
        assert!(keep_running(false, true, 0));
        assert!(keep_running(false, false, 1));
        assert!(!keep_running(false, false, 0));
    }

    #[test]
    fn switching_keeps_newer_versions_and_other_copies() {
        assert!(msi_version_ready("0.9.9", "0.10.0"));
        assert!(msi_version_ready("1.0.0-rc.2", "1.0.0-rc.10"));
        assert!(msi_version_ready("1.0.0", "1.0.0"));
        for installed in ["0.9.4", "1.0.0-rc.9", "1.2", "1.0.1.exe", ""] {
            assert!(!msi_version_ready("1.0.0", installed));
        }
        assert!(!msi_version_ready("unknown", "2.0.0"));
        let msi = Path::new(r"C:\Program Files\Glide\Glide.exe");
        let old = Path::new(r"C:\Local\Glide");
        assert!(retarget_for_msi(None, false, msi, old));
        assert!(retarget_for_msi(Some(Path::new(r"C:\Downloads\Glide.exe")), false, msi, old));
        assert!(retarget_for_msi(Some(Path::new(r"c:\local\GLIDE\Glide.exe")), true, msi, old));
        assert!(retarget_for_msi(Some(Path::new(r"C:\Local\Glide\glide-host.exe")), true, msi, old));
        assert!(retarget_for_msi(Some(Path::new(r"C:\Local\Glide\glide-client.exe")), true, msi, old));
        for path in [msi, Path::new(r"C:\Downloads\Glide.exe"), Path::new(r"C:\Local\Glide\other.exe")] {
            assert!(!retarget_for_msi(Some(path), true, msi, old));
        }
    }

    #[test]
    fn switching_only_removes_known_names_in_a_separate_folder() {
        let msi = Path::new(r"D:\apps\Glide");
        assert!(is_safe_per_user_dir(Path::new(r"C:\Local\Glide\"), msi));
        assert!(is_safe_per_user_dir(Path::new(r"C:\Users\me\AppData\Local\Glide"), Path::new(r"C:\Program Files\Glide")));
        assert!(!is_safe_per_user_dir(Path::new(r"C:\Local\Glide"), Path::new("")));
        for bad in [r"C:\", r"C:Glide", "Glide", r"\\server\Glide", r"C:\windows\Temp", r"C:\Program Files (x86)\Glide",
            r"C:/PROGRAM FILES/Glide", r"C:\ProgramData\Glide", r"C:\Local\..\Bad", r"D:\apps", r"D:\Apps\Glide\", r"D:\apps\Glide\other", r"C:\folder.\foo"] {
            assert!(!is_safe_per_user_dir(Path::new(bad), msi), "{bad}");
        }
        let names = ["GLIDE.exe", "glide-host.exe", "glide-client.exe", ".update", "host.log", "app.log", "app.log.1", ".update.bak", "notes.txt", r"..\Glide.exe", "config.json"];
        assert_eq!(removable_per_user_files(&names), names[..4]);
    }

    #[test]
    fn per_user_firewall_programs_stay_within_current_user_profile() {
        let msi = Path::new(r"C:\Program Files\Glide\Glide.exe");
        let roots = [PathBuf::from(r"C:\Users\me"), PathBuf::from(r"D:\LocalAppData\me")];

        assert!(is_under_user_profile(Path::new(r"C:\Users\me\AppData\Local\Glide\Glide.exe"), Path::new(r"C:\Users\me")));
        assert!(is_under_user_profile(Path::new(r"\\?\c:/users/ME/Glide.exe"), Path::new(r"C:\Users\me\")));
        assert!(!is_under_user_profile(Path::new(r"C:\Users\me2\AppData\Local\Glide\Glide.exe"), Path::new(r"C:\Users\me")));
        assert!(!is_under_user_profile(Path::new(r"C:\Users\me"), Path::new(r"C:\Users\me")));
        assert!(!is_under_user_profile(Path::new(r"C:\Users\me\"), Path::new(r"C:\Users\me")));
        assert!(!is_under_user_profile(Path::new(""), Path::new(r"C:\Users\me")));

        assert_eq!(
            per_user_firewall_program(Path::new(r"C:\Users\me\AppData\Local\Glide\Glide.exe"), msi, &roots),
            Some(PathBuf::from(r"C:\Users\me\AppData\Local\Glide\Glide.exe"))
        );
        assert_eq!(
            per_user_firewall_program(Path::new(r"C:\Users\me\AppData\Local\Glide\glide-host.exe"), msi, &roots),
            Some(PathBuf::from(r"C:\Users\me\AppData\Local\Glide\Glide.exe"))
        );
        assert_eq!(
            per_user_firewall_program(Path::new(r"D:\LocalAppData\me\Glide\glide-client.exe"), msi, &roots),
            Some(PathBuf::from(r"D:\LocalAppData\me\Glide\Glide.exe"))
        );
        // Never touches another user's profile, system folders, traversal, or non-Glide executables.
        for bad in [
            r"C:\Users\you\AppData\Local\Glide\Glide.exe",
            r"C:\Users\me2\AppData\Local\Glide\Glide.exe",
            r"C:\Program Files\Glide\Glide.exe",
            r"C:\Program Files\usbipd-win\usbipd.exe",
            r"C:\Users\me\..\other\Glide.exe",
            r"C:\Users\me\AppData\Local\Glide\other.exe",
            r"D:\Tools\Glide\Glide.exe",
        ] {
            assert_eq!(per_user_firewall_program(Path::new(bad), msi, &roots), None, "{bad}");
        }
    }

    #[test]
    fn discover_candidates_prefers_localappdata_and_requires_corroboration_for_other_paths() {
        let msi = Path::new(r"C:\Program Files\Glide\Glide.exe");
        let roots = [PathBuf::from(r"C:\Users\me"), PathBuf::from(r"C:\Users\me\AppData\Local")];
        let local = Path::new(r"C:\Users\me\AppData\Local\Glide\Glide.exe");
        let custom = Path::new(r"C:\Users\me\Tools\Glide\Glide.exe");
        let outside = Path::new(r"D:\Tools\Glide\Glide.exe");

        // %LOCALAPPDATA%\Glide\Glide.exe is accepted without Run/Start Menu corroboration.
        assert_eq!(discover_candidates(Some(local), None, None, &roots, Some(msi), |_| false), vec![local.to_path_buf()]);

        // Uncorroborated Run-only or Start-Menu-only custom path is rejected.
        assert_eq!(discover_candidates(Some(local), Some(custom), None, &roots, Some(msi), |_| false), vec![local.to_path_buf()]);
        assert_eq!(discover_candidates(Some(local), None, Some(custom), &roots, Some(msi), |_| false), vec![local.to_path_buf()]);
        assert!(discover_candidates(None, Some(custom), None, &roots, Some(msi), |_| false).is_empty());

        // A complete install can have either entry alone. Sign-in is optional.
        for (run, link) in [(Some(custom), None), (None, Some(custom))] {
            assert_eq!(discover_candidates(None, run, link, &roots, Some(msi), |p| p == custom), [custom.to_path_buf()]);
        }
        assert!(discover_candidates(None, Some(outside), None, &roots, Some(msi), |_| true).is_empty());

        // Corroborated Run + Start Menu inside USERPROFILE is accepted, after LOCALAPPDATA.
        assert_eq!(
            discover_candidates(Some(local), Some(custom), Some(Path::new(r"c:\users\ME\tools\glide\glide.exe")), &roots, Some(msi), |_| false),
            vec![local.to_path_buf(), custom.to_path_buf()]
        );

        // Corroborated path matching LOCALAPPDATA is not duplicated.
        assert_eq!(discover_candidates(Some(local), Some(local), Some(local), &roots, Some(msi), |_| false), vec![local.to_path_buf()]);

        // Even corroborated Run + Start Menu outside USERPROFILE (or in another user's profile) is rejected.
        assert!(discover_candidates(None, Some(outside), Some(outside), &roots, Some(msi), |_| false).is_empty());
        let other = Path::new(r"C:\Users\you\AppData\Local\Glide\Glide.exe");
        assert!(discover_candidates(None, Some(other), Some(other), &roots, Some(msi), |_| false).is_empty());
        assert!(discover_candidates(None, Some(msi), Some(msi), &roots, Some(msi), |_| false).is_empty());
        // Pre-MSI guidance (`msi_exe: None`) still accepts valid per-user paths.
        assert_eq!(discover_candidates(Some(local), Some(custom), Some(custom), &roots, None, |_| false), vec![local.to_path_buf(), custom.to_path_buf()]);
    }

    #[test]
    fn ownership() {
        let exe = Path::new(EXE);
        assert!(is_ours(Path::new(r"C:\Users\me\AppData\Local\Glide\glide-host.exe"), exe));
        assert!(is_ours(Path::new(r"c:\users\ME\appdata\local\glide\GLIDE-CLIENT.EXE"), exe));
        assert!(is_ours(Path::new(EXE), exe));
        assert!(!is_ours(Path::new(r"C:\Tools\Glide\glide-host.exe"), exe), "another copy elsewhere");
        assert!(!is_ours(Path::new(r"C:\Users\me\AppData\Local\Glide\notepad.exe"), exe));
        assert!(run_value_is_ours(r#""C:\Users\me\AppData\Local\Glide\glide-client.exe" --startup"#, exe));
        assert!(run_value_is_ours(r"C:\Users\me\AppData\Local\Glide\glide-client.exe --startup", exe));
        assert!(!run_value_is_ours(r#""D:\Glide\glide-client.exe" --startup"#, exe));
        assert!(!run_value_is_ours("", exe));
        assert_eq!(run_value(exe), format!("\"{EXE}\" --background"));
        // What the Run value passes is what Glide.exe takes.
        let (_, rest) = crate::signin::split_run_value(&run_value(exe)).unwrap();
        let args: Vec<String> = rest.split_whitespace().map(String::from).collect();
        assert_eq!(crate::app_args::role(&args).unwrap(), crate::app_args::Role::App(crate::app_args::AppLaunch { background: true, ..Default::default() }));
    }
}
