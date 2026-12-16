//! Glide from the Microsoft Store (an MSIX package): the decisions, platform independent and
//! unit-tested. `win::packaged` tells whether this process runs from a package
//! (`GetCurrentPackageFullName`) and talks to its startup task; nothing changes for the MSI, the
//! zip or a copied Glide.exe, which never run from a package.
//!
//! In the package, Windows owns what the MSI and the app did by hand:
//! - **Sign-in start** is the manifest's startup task ([`STARTUP_TASK_ID`]), not HKCU Run
//!   "Glide". The user can turn it off in Task Manager (or Settings → Apps → Startup), and then
//!   the app can't turn it back on; an organization can force it either way.
//! - **Windows Firewall** is the manifest's rule (TCP [`MANIFEST_HOST_PORT`], Private and Domain
//!   networks), added when the package is installed: there is no Repair.
//! - **No migration** from 0.7 or the MSI: a Store install starts with the switch off, whatever
//!   another install left in HKLM or the Startup folder.

use crate::app_migrate::Found;

/// The startup task's `TaskId` (`AppxManifest.xml.in`, `desktop:StartupTask`).
pub const STARTUP_TASK_ID: &str = "GlideSignIn";
/// The one port the manifest's firewall rule opens (`AppxManifest.xml.in`, `desktop2:FirewallRules`):
/// the host agent's default, as the MSI's rule.
pub const MANIFEST_HOST_PORT: u16 = 7421;
/// Marker file in the package's virtualized `%LOCALAPPDATA%\Glide` folder: present after the
/// Store install has saved its own initial choices, absent on a fresh install (even if an earlier
/// unpackaged install left `host.json` or `config.json` in `%APPDATA%\Glide`).
pub const STORE_INIT_MARKER: &str = "store-initialized";

/// `Windows.ApplicationModel.StartupTaskState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupState {
    Disabled,
    /// Turned off by the user (Task Manager, Settings → Apps → Startup): only they can turn it on.
    DisabledByUser,
    Enabled,
    DisabledByPolicy,
    EnabledByPolicy,
    /// Not packaged, or Windows didn't say.
    Unknown,
}

impl StartupState {
    /// From `StartupTaskState`'s value.
    pub fn from_winrt(raw: i32) -> StartupState {
        match raw {
            0 => StartupState::Disabled,
            1 => StartupState::DisabledByUser,
            2 => StartupState::Enabled,
            3 => StartupState::DisabledByPolicy,
            4 => StartupState::EnabledByPolicy,
            _ => StartupState::Unknown,
        }
    }

    /// Glide starts at sign-in.
    pub fn is_enabled(self) -> bool {
        matches!(self, StartupState::Enabled | StartupState::EnabledByPolicy)
    }
}

/// What to do with the startup task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupAction {
    None,
    /// `RequestEnableAsync` (no prompt for a desktop app: it just turns on).
    Enable,
    Disable,
    /// The user turned Glide on in Task Manager and it started at sign-in: take that as "Open
    /// Glide when I sign in" rather than turning the task off again.
    AdoptOpenAtSignin,
}

/// `wanted`: Glide should start at sign-in (`app_migrate::signin_wanted`). `launched_by_task`:
/// this start came from the startup task. `off_by_user`: the user turned "Open Glide when I sign
/// in" off in Glide (config `open_at_signin_off_by_user`): a task still enabled (a Disable that
/// didn't land, a race at sign-in) is turned off again, never adopted. A task the user or an
/// organization set is left alone: the app can't change it, and the user's own intent
/// (config.json) isn't overwritten by it.
pub fn startup_action(wanted: bool, state: StartupState, launched_by_task: bool, off_by_user: bool) -> StartupAction {
    if launched_by_task && !wanted && !off_by_user && state == StartupState::Enabled {
        StartupAction::AdoptOpenAtSignin
    } else if wanted && state == StartupState::Disabled {
        StartupAction::Enable
    } else if !wanted && state == StartupState::Enabled {
        StartupAction::Disable
    } else {
        StartupAction::None
    }
}

/// Whether a start that finds the task in `state` clears `open_at_signin_off_by_user`: once the
/// task is seen off, the user's "off" has landed, and a later Enabled (turned on in Task Manager)
/// is the user's own choice, adopted like any other.
pub fn off_by_user_settled(off_by_user: bool, state: StartupState) -> bool {
    off_by_user && matches!(state, StartupState::Disabled | StartupState::DisabledByUser)
}

/// "Open Glide when I sign in" in This computer: the box, whether it can be changed, the note
/// below it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInUi {
    pub checked: bool,
    pub enabled: bool,
    pub note: String,
}

const ALWAYS_STARTS: &str = "While this computer can be controlled, Glide always starts at sign-in, in the notification area.";
/// The startup task's state when Windows decides (None: the app does).
pub const DISABLED_BY_USER_NOTE: &str = "Turned off in Windows (Task Manager or Settings → Apps → Startup). Re-enable Glide there to start at sign-in.";
pub const DISABLED_BY_POLICY_NOTE: &str = "Your organization doesn't let Glide start at sign-in.";
pub const ENABLED_BY_POLICY_NOTE: &str = "Your organization starts Glide at sign-in.";

/// Why Windows, not Glide, decides whether Glide starts at sign-in (for Settings' General page);
/// None when Glide does.
pub fn startup_note(state: StartupState) -> Option<&'static str> {
    match state {
        StartupState::DisabledByUser => Some(DISABLED_BY_USER_NOTE),
        StartupState::DisabledByPolicy => Some(DISABLED_BY_POLICY_NOTE),
        StartupState::EnabledByPolicy => Some(ENABLED_BY_POLICY_NOTE),
        StartupState::Disabled | StartupState::Enabled | StartupState::Unknown => None,
    }
}

/// `startup`: the startup task's state in the package, None for every other install (the HKCU
/// Run entry, and the MSI's machine-wide one: `machine_run`). `allow`: the switch.
pub fn signin_ui(open_at_signin: bool, allow: bool, machine_run: bool, startup: Option<StartupState>) -> SignInUi {
    let always = if allow { ALWAYS_STARTS } else { "" };
    match startup {
        None => SignInUi {
            checked: open_at_signin || machine_run,
            enabled: !machine_run,
            note: if machine_run { "Your installer starts Glide for everyone at sign-in." } else { always }.into(),
        },
        Some(StartupState::DisabledByUser) => {
            let mut note = DISABLED_BY_USER_NOTE.to_string();
            if allow {
                note.push_str(" This PC can't be reached after sign-in until Glide is opened.");
            }
            SignInUi { checked: false, enabled: false, note }
        }
        Some(StartupState::DisabledByPolicy) => SignInUi { checked: false, enabled: false, note: DISABLED_BY_POLICY_NOTE.into() },
        Some(StartupState::EnabledByPolicy) => SignInUi { checked: true, enabled: false, note: ENABLED_BY_POLICY_NOTE.into() },
        Some(StartupState::Enabled | StartupState::Disabled | StartupState::Unknown) => SignInUi { checked: open_at_signin, enabled: true, note: always.into() },
    }
}

/// What the package keeps of what `win::glide_app::find` read:
/// - On a fresh Store install (`initialized == false`), only the `AllowControl` policy is kept:
///   `host.json` / `config.json` may have come from an uninstalled MSI/zip via AppData read
///   fallback, so hosting and sign-in start off until the user turns them on here.
/// - Once this Store install has saved its initial choices (`initialized == true`), its own
///   `allow_control` and `open_at_signin` are kept.
///
/// The MSI's installer markers, machine-wide Run entry and 0.7 shortcuts/Run values are always
/// ignored.
pub fn sanitize_found(f: Found, initialized: bool) -> Found {
    if initialized {
        Found { allow_control: f.allow_control, policy: f.policy, open_at_signin: f.open_at_signin, ..Found::default() }
    } else {
        Found { policy: f.policy, ..Found::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_migrate;

    const ALL: [StartupState; 6] = [
        StartupState::Disabled,
        StartupState::DisabledByUser,
        StartupState::Enabled,
        StartupState::DisabledByPolicy,
        StartupState::EnabledByPolicy,
        StartupState::Unknown,
    ];

    #[test]
    fn startup_states() {
        for (raw, s) in [(0, StartupState::Disabled), (1, StartupState::DisabledByUser), (2, StartupState::Enabled), (3, StartupState::DisabledByPolicy), (4, StartupState::EnabledByPolicy)] {
            assert_eq!(StartupState::from_winrt(raw), s);
        }
        for raw in [-1, 5, 1000, i32::MIN, i32::MAX] {
            assert_eq!(StartupState::from_winrt(raw), StartupState::Unknown);
        }
        let on: Vec<_> = ALL.into_iter().filter(|s| s.is_enabled()).collect();
        assert_eq!(on, [StartupState::Enabled, StartupState::EnabledByPolicy]);
    }

    #[test]
    fn startup_actions() {
        use StartupAction as A;
        use StartupState as S;
        assert_eq!(startup_action(true, S::Disabled, false, false), A::Enable);
        assert_eq!(startup_action(true, S::Disabled, true, false), A::Enable);
        assert_eq!(startup_action(false, S::Enabled, false, false), A::Disable);
        // The user turned Glide on in Task Manager and signed in: adopted, not turned off.
        assert_eq!(startup_action(false, S::Enabled, true, false), A::AdoptOpenAtSignin);
        // ...but never over the user's own "off" in Glide: turned off again.
        assert_eq!(startup_action(false, S::Enabled, true, true), A::Disable);
        // Once a start sees the task off, the flag goes: a later Enabled is adopted.
        assert!(off_by_user_settled(true, S::Disabled) && off_by_user_settled(true, S::DisabledByUser));
        assert!(!off_by_user_settled(true, S::Enabled) && !off_by_user_settled(true, S::Unknown) && !off_by_user_settled(false, S::Disabled));
        // Already right.
        assert_eq!(startup_action(true, S::Enabled, true, false), A::None);
        assert_eq!(startup_action(true, S::Enabled, false, false), A::None);
        assert_eq!(startup_action(false, S::Disabled, false, false), A::None);
        assert_eq!(startup_action(false, S::Disabled, true, false), A::None);
        // What the user or an organization set is never changed, whatever Glide wants.
        for s in [S::DisabledByUser, S::DisabledByPolicy, S::EnabledByPolicy, S::Unknown] {
            for wanted in [true, false] {
                for by_task in [true, false] {
                    assert_eq!(startup_action(wanted, s, by_task, false), A::None, "{s:?} wanted={wanted} by_task={by_task}");
                }
            }
        }
    }

    /// Unpackaged: exactly what This computer showed before the package existed.
    #[test]
    fn signin_ui_unpackaged() {
        for open in [false, true] {
            for allow in [false, true] {
                for machine_run in [false, true] {
                    let ui = signin_ui(open, allow, machine_run, None);
                    let note = if machine_run {
                        "Your installer starts Glide for everyone at sign-in."
                    } else if allow {
                        "While this computer can be controlled, Glide always starts at sign-in, in the notification area."
                    } else {
                        ""
                    };
                    assert_eq!(ui, SignInUi { checked: open || machine_run, enabled: !machine_run, note: note.into() });
                }
            }
        }
    }

    #[test]
    fn signin_ui_packaged() {
        use StartupState as S;
        for open in [false, true] {
            for allow in [false, true] {
                // machine_run is never set in the package; it must not matter either.
                for machine_run in [false, true] {
                    let ui = |s| signin_ui(open, allow, machine_run, Some(s));
                    let by_user = ui(S::DisabledByUser);
                    assert!(!by_user.checked && !by_user.enabled);
                    assert!(by_user.note.starts_with(DISABLED_BY_USER_NOTE));
                    assert_eq!(by_user.note.contains("can't be reached"), allow, "{}", by_user.note);
                    assert_eq!(ui(S::DisabledByPolicy), SignInUi { checked: false, enabled: false, note: DISABLED_BY_POLICY_NOTE.into() });
                    assert_eq!(ui(S::EnabledByPolicy), SignInUi { checked: true, enabled: false, note: ENABLED_BY_POLICY_NOTE.into() });
                    for s in [S::Enabled, S::Disabled, S::Unknown] {
                        let note = if allow { ALWAYS_STARTS } else { "" };
                        assert_eq!(ui(s), SignInUi { checked: open, enabled: true, note: note.into() }, "{s:?}");
                    }
                }
            }
        }
        assert_eq!(
            signin_ui(true, true, false, Some(S::DisabledByUser)).note,
            "Turned off in Windows (Task Manager or Settings → Apps → Startup). Re-enable Glide there to start at sign-in. This PC can't be reached after sign-in until Glide is opened."
        );
    }

    #[test]
    fn startup_notes() {
        assert_eq!(startup_note(StartupState::DisabledByUser), Some(DISABLED_BY_USER_NOTE));
        assert_eq!(startup_note(StartupState::DisabledByPolicy), Some(DISABLED_BY_POLICY_NOTE));
        assert_eq!(startup_note(StartupState::EnabledByPolicy), Some(ENABLED_BY_POLICY_NOTE));
        for s in [StartupState::Disabled, StartupState::Enabled, StartupState::Unknown] {
            assert_eq!(startup_note(s), None);
        }
    }

    /// Everything another install can leave on the machine.
    fn other_installs() -> Found {
        Found {
            allow_control: None,
            policy: None,
            host_startup_link: true,
            host_run_user: true,
            host_run_machine: true,
            msi_host_autostart: true,
            paired_viewers: 0,
            open_at_signin: None,
            viewer_run_user: true,
            msi_autostart: true,
            machine_run: true,
        }
    }

    #[test]
    fn a_store_install_starts_with_the_switch_off() {
        // Fresh Store install ignores both MSI/0.7 markers and leftover unpackaged host.json / config.json.
        let leftover = Found { allow_control: Some(true), open_at_signin: Some(true), paired_viewers: 3, ..other_installs() };
        let f = sanitize_found(leftover.clone(), false);
        assert_eq!(f, Found::default());
        let p = app_migrate::plan(&f);
        assert!(!p.allow_control && !p.open_at_signin && !p.signin_entry);
        assert_eq!((p.save_allow_control, p.save_open_at_signin), (Some(false), Some(false)));
        assert!(!p.remove_host_startup_link && !p.remove_host_run_user && !p.remove_viewer_run_user);
        // Group Policy still applies on first launch.
        let forced = sanitize_found(Found { policy: Some(true), ..leftover }, false);
        let p = app_migrate::plan(&forced);
        assert!(p.allow_control && p.forced && p.save_allow_control == Some(false));
        // Unsanitized, the same machine would have turned it on.
        assert!(app_migrate::plan(&other_installs()).allow_control);
    }

    #[test]
    fn a_store_install_keeps_its_own_settings_and_the_policy() {
        let f = sanitize_found(Found { allow_control: Some(true), open_at_signin: Some(true), paired_viewers: 3, ..other_installs() }, true);
        assert_eq!(f, Found { allow_control: Some(true), open_at_signin: Some(true), ..Found::default() });
        let p = app_migrate::plan(&f);
        assert!(p.allow_control && p.open_at_signin && p.signin_entry);
        // The policy still decides.
        let f = sanitize_found(Found { allow_control: Some(true), policy: Some(false), ..other_installs() }, true);
        let p = app_migrate::plan(&f);
        assert!(!p.allow_control && p.forced);
        let f = sanitize_found(Found { policy: Some(true), ..other_installs() }, true);
        assert!(app_migrate::plan(&f).allow_control);
    }
}
