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

use std::path::Path;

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
