//! `Glide.exe`'s command line: which of its three roles this process plays (docs/design/ONE_APP.md
//! §2), what a second launch hands to the running app, and what the two forwarder exes
//! (`glide-client.exe`, `glide-host.exe`, kept so old shortcuts and scripts still work) run.
//! Platform independent and unit-tested; `win::glide_app` does the work.
//!
//! | Command line | Role |
//! |---|---|
//! | `Glide.exe [--background] [--this-computer] [--pair]` | The app: computer list, tray icon, Settings → This computer, supervises the agent. One per user session. |
//! | `Glide.exe --session ID [viewer options]` | One viewer session (a saved computer), started by the app on Connect. |
//! | `Glide.exe --host-agent [host options]` | The host core (lets other computers control this one), headless, started by the app while the switch is on. |
//! | `Glide.exe --viewer [glide-client options]` | The old glide-client command line (what `glide-client.exe` forwards). |
//! | `Glide.exe --privacy-guard` | Locks this computer if the host dies while its screens are black, and ends a host that hangs then (`host::privacy`). |
//! | `Glide.exe --check-update-list [FILE]` | Print the built-in public keys and check a local file, without starting the app. |
//! | `Glide.exe --finish-update` | The helper that installs an update, from the working folder (`win::update`). |
//! | `Glide.exe --usb-setup …` | The elevated USB sharing step (one UAC prompt, `usb::setup`). |

/// One saved computer per process: `--session ID`.
pub const SESSION_FLAG: &str = "--session";
/// The headless host core: `--host-agent`.
pub const HOST_AGENT_FLAG: &str = "--host-agent";
/// The old glide-client command line: `--viewer ARGS…`.
pub const VIEWER_FLAG: &str = "--viewer";
/// What the sign-in entry passes: no window unless the user chose to open Glide at sign-in.
pub const BACKGROUND_FLAG: &str = "--background";
/// Open Settings → This computer.
pub const THIS_COMPUTER_FLAG: &str = "--this-computer";
/// Open Settings → This computer and the pairing window.
pub const PAIR_FLAG: &str = "--pair";
/// Linux: open Settings.
#[cfg(target_os = "linux")]
pub const SETTINGS_FLAG: &str = "--settings";
/// Ask the running Glide app for live sessions (`install.ps1`, #104).
pub const SESSIONS_FLAG: &str = "--sessions";
/// Resume the guided switch to the machine install (boolean only; never carries a path).
#[cfg(windows)]
pub const FROM_SWITCH_FLAG: &str = "--from-switch";

/// What a launch of the app asks for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AppLaunch {
    /// Started at sign-in (`--background`, or the old `--startup`).
    pub background: bool,
    /// Resume the guide. The old path is never taken from the command line.
    #[cfg(windows)]
    pub from_switch: bool,
    /// Open Settings → This computer.
    pub this_computer: bool,
    /// Open the pairing window too.
    pub pair: bool,
    /// Open Settings (only on Linux; elsewhere the app's own windows do that).
    pub settings: bool,
}

/// The role of this process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Role {
    App(AppLaunch),
    /// The viewer's arguments, `--session ID` included.
    Session(Vec<String>),
    /// The viewer's arguments (after `--viewer`).
    Viewer(Vec<String>),
    /// The host's arguments (after `--host-agent`).
    HostAgent(Vec<String>),
    /// Linux: `glide host …` (the arguments after `host`).
    #[cfg(target_os = "linux")]
    HostCommand(Vec<String>),
    /// Linux: `glide update`, which says who updates it.
    #[cfg(target_os = "linux")]
    Update,
    /// All arguments, the flag included (what `win::usb_setup::setup_main` takes).
    UsbSetup(Vec<String>),
    /// The privacy screen's second process (`host::privacy`).
    PrivacyGuard,
    /// The helper of an update (`win::update`), started by the app.
    #[cfg(windows)]
    FinishUpdate,
    /// Offline release check. No app, helper, network or settings.
    CheckUpdateList(Option<String>),
    /// Ask the running app whether any host or viewer session is live.
    Sessions,
    /// `glide connect` without an address, with these viewer options.
    #[cfg(target_os = "linux")]
    ConnectNearby(Vec<String>),
    Version,
    Licenses,
    Help,
}

#[cfg(target_os = "linux")]
pub const USAGE: &str = "usage: glide [--settings] [--this-computer] [--pair]
       glide connect [ADDRESS] [options]
       glide forget ADDRESS
       glide host [on | off | pair | paired | unpair NAME|KEY]
       glide update
       glide --host-agent [options]
       glide --viewer --bench [options]
       glide --version | --licenses

  (no options)      open Glide: your computers and its settings
    --settings      open the settings
    --this-computer open what other computers may do with this one
    --pair          let another computer pair with this one
  connect ADDRESS   see and control another computer, in a window. Its address is a name or an IP
                    address; add :PORT only if Glide there uses a port of its own. Without an
                    address, Glide lists the computers nearby that wait to be paired
    --no-clipboard  don't share the clipboard with it
    --no-audio      don't play its sound
    --no-tailscale  use the address as it is, not the computer's Tailscale address
  forget ADDRESS    unpair: the next connection to it pairs again
  host              let other computers control this one: show, turn on or off, pair (glide host --help)
  update            how Glide gets a new version here
  --host-agent      the host itself, in this terminal instead of as a service
  --viewer --bench  measure decoding";

#[cfg(not(target_os = "linux"))]
pub const USAGE: &str = "usage: Glide.exe [--background] [--this-computer] [--pair]
       Glide.exe --session ID [viewer options]
       Glide.exe --viewer [glide-client options]     (glide-client.exe forwards here)
       Glide.exe --host-agent [glide-host options]   (glide-host.exe forwards here)

  (no options)     open Glide: your computers, and Settings → This computer
  --background     what the sign-in entry passes: keep Glide in the notification area (when
                   \"Allow this computer to be controlled\" is on) without opening a window,
                   unless \"Open Glide when I sign in\" is on
  --this-computer  open Settings → This computer
  --pair           open Settings → This computer and the pairing window (Pair a computer…)
  --session ID     connect to the saved computer ID in a window of its own (the app does this
                   when you double-click a computer)
  --version        print the version
  --licenses       print Glide's license, and those of what it contains

Glide runs once per Windows user: a second launch brings the open window forward.";

/// Which role `argv` (without the program name) asks for.
pub fn role(argv: &[String]) -> Result<Role, String> {
    let Some(first) = argv.first().map(String::as_str) else { return Ok(Role::App(AppLaunch::default())) };
    match first {
        crate::usb::setup::SETUP_FLAG => return Ok(Role::UsbSetup(argv.to_vec())),
        SESSION_FLAG => return Ok(Role::Session(argv.to_vec())),
        VIEWER_FLAG => return Ok(Role::Viewer(argv[1..].to_vec())),
        HOST_AGENT_FLAG => return Ok(Role::HostAgent(argv[1..].to_vec())),
        crate::host::privacy::GUARD_ARG if argv.len() == 1 => return Ok(Role::PrivacyGuard),
        #[cfg(target_os = "linux")]
        "host" => return Ok(Role::HostCommand(argv[1..].to_vec())),
        #[cfg(target_os = "linux")]
        "update" if argv.len() == 1 => return Ok(Role::Update),
        #[cfg(target_os = "linux")]
        "connect" => return connect(&argv[1..]),
        #[cfg(target_os = "linux")]
        "forget" => {
            return match &argv[1..] {
                [a] if matches!(a.as_str(), "--help" | "-h") => Ok(Role::Help),
                [a] if !a.starts_with('-') && !a.trim().is_empty() => Ok(Role::Viewer(vec!["--no-listen".into(), "--forget-host".into(), a.trim().into()])),
                _ => Err("forget which computer? glide forget ADDRESS, as you connect to it".into()),
            }
        }
        #[cfg(windows)]
        crate::win::update::FINISH_FLAG if argv.len() == 1 => return Ok(Role::FinishUpdate),
        #[cfg(windows)]
        FROM_SWITCH_FLAG if argv.len() == 1 => return Ok(Role::App(AppLaunch { from_switch: true, this_computer: true, ..Default::default() })),
        #[cfg(windows)]
        FROM_SWITCH_FLAG => return Err(format!("{FROM_SWITCH_FLAG} takes no other options")),
        "--check-update-list" if argv.len() <= 2 => return Ok(Role::CheckUpdateList(argv.get(1).cloned())),
        SESSIONS_FLAG if argv.len() == 1 => return Ok(Role::Sessions),
        SESSIONS_FLAG => return Err(format!("{SESSIONS_FLAG} takes no other options")),
        _ => {}
    }
    let mut l = AppLaunch::default();
    for a in argv {
        match a.as_str() {
            BACKGROUND_FLAG | crate::signin::STARTUP_FLAG => l.background = true,
            THIS_COMPUTER_FLAG => l.this_computer = true,
            PAIR_FLAG => {
                l.this_computer = true;
                l.pair = true;
            }
            #[cfg(target_os = "linux")]
            SETTINGS_FLAG => l.settings = true,
            // Older relaunches (the setup dialog's restart): just open Glide.
            "--after-setup" | "--setup" => {}
            "--version" | "-V" => return Ok(Role::Version),
            "--licenses" => return Ok(Role::Licenses),
            "--help" | "-h" | "/?" => return Ok(Role::Help),
            SESSION_FLAG | VIEWER_FLAG | HOST_AGENT_FLAG | SESSIONS_FLAG => return Err(format!("{a} must come first")),
            other => return Err(format!("unknown option {other}")),
        }
    }
    Ok(Role::App(l))
}

/// `glide connect [ADDRESS] [options]`: the viewer, which only dials.
#[cfg(target_os = "linux")]
fn connect(args: &[String]) -> Result<Role, String> {
    let mut address = None;
    let mut viewer = vec!["--no-listen".to_string()];
    for a in args {
        match a.as_str() {
            "--help" | "-h" => return Ok(Role::Help),
            "--no-clipboard" | "--no-audio" | "--no-tailscale" => viewer.push(a.clone()),
            o if o.starts_with('-') => return Err(format!("unknown option {o}")),
            _ if address.is_none() && !a.trim().is_empty() => address = Some(a.trim().to_string()),
            _ => return Err(format!("one address at a time, not “{a}” too")),
        }
    }
    Ok(match address {
        Some(a) => {
            viewer.push(a);
            Role::Viewer(viewer)
        }
        None => Role::ConnectNearby(viewer),
    })
}

/// What the running app does with a launch: the first instance's own, or one a second instance
/// forwarded to it (`ipc::Msg::Activate`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Activation {
    /// Open (or bring forward) the main window.
    pub show_main: bool,
    /// Open (or bring forward) Settings → This computer.
    pub this_computer: bool,
    /// Open the pairing window.
    pub pair: bool,
}

/// `first`: this process is the app starting up (else a second launch forwarded to it).
/// `open_at_signin`: the user's "Open Glide when I sign in" choice.
pub fn activation(l: AppLaunch, first: bool, open_at_signin: bool) -> Activation {
    let page = l.this_computer || l.pair;
    let show_main = if l.background {
        // At sign-in: a window only if the user asked for one, and never for a second sign-in
        // entry (the HKLM one and the HKCU one both start Glide) of an app that already runs.
        first && open_at_signin && !page
    } else {
        !page
    };
    Activation { show_main, this_computer: page, pair: l.pair }
}

/// The two exes Glide.exe replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Legacy {
    /// glide-client.exe: the viewer.
    Client,
    /// glide-host.exe: the host.
    Host,
}

/// What a forwarder runs: `Glide.exe ARGS`, and whether it waits for it (a command-line use,
/// whose output and exit code the caller wants) or starts it and exits (the app).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Forward {
    pub args: Vec<String>,
    pub wait: bool,
}

/// The Glide.exe command line equivalent to the old exe's.
pub fn forward(exe: Legacy, args: &[String]) -> Forward {
    let app = |args: Vec<String>| Forward { args, wait: false };
    match exe {
        Legacy::Client => {
            // A plain launch (Start menu, the sign-in entry, the setup dialog's restart) is the app.
            let plain = args.iter().all(|a| matches!(a.as_str(), crate::signin::STARTUP_FLAG | "--setup" | "--after-setup"));
            if plain {
                let background = args.iter().any(|a| a == crate::signin::STARTUP_FLAG);
                return app(if background { vec![BACKGROUND_FLAG.into()] } else { Vec::new() });
            }
            Forward { args: std::iter::once(VIEWER_FLAG.to_string()).chain(args.iter().cloned()).collect(), wait: true }
        }
        Legacy::Host => match args {
            // The 0.7 Startup folder's "Glide Host" (and its Start menu entry): the app in the
            // background. Its first run turns "Allow this computer to be controlled" on because of
            // that very shortcut (`app_migrate`), so the host starts as it used to, and no window
            // opens at sign-in.
            [] => app(vec![BACKGROUND_FLAG.into()]),
            // "Set up…": This computer.
            [a] if a == "--setup" => app(vec![THIS_COMPUTER_FLAG.into()]),
            // "Glide Host - Pair New Mac".
            [a] if a == PAIR_FLAG => app(vec![PAIR_FLAG.into()]),
            _ => Forward { args: std::iter::once(HOST_AGENT_FLAG.to_string()).chain(args.iter().cloned()).collect(), wait: true },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[cfg(windows)]
    #[test]
    fn switch_has_no_path_or_other_arguments() {
        assert!(matches!(role(&v(&["--from-switch"])), Ok(Role::App(AppLaunch { from_switch: true, .. }))));
        assert!(role(&v(&["--from-switch", r"C:\Local"])).is_err());
        assert!(role(&v(&["--background", "--from-switch"])).is_err());
    }

    #[test]
    fn roles() {
        assert_eq!(role(&[]).unwrap(), Role::App(AppLaunch::default()));
        assert_eq!(role(&v(&["--background"])).unwrap(), Role::App(AppLaunch { background: true, ..Default::default() }));
        assert_eq!(role(&v(&["--startup"])).unwrap(), Role::App(AppLaunch { background: true, ..Default::default() }), "the old sign-in flag");
        assert_eq!(role(&v(&["--pair"])).unwrap(), Role::App(AppLaunch { this_computer: true, pair: true, ..Default::default() }));
        assert_eq!(role(&v(&["--this-computer", "--background"])).unwrap(), Role::App(AppLaunch { this_computer: true, background: true, ..Default::default() }));
        assert_eq!(role(&v(&["--after-setup"])).unwrap(), Role::App(AppLaunch::default()));
        assert_eq!(role(&v(&["--session", "c1", "--mode", "fast"])).unwrap(), Role::Session(v(&["--session", "c1", "--mode", "fast"])));
        assert_eq!(role(&v(&["--viewer", "mac.local"])).unwrap(), Role::Viewer(v(&["mac.local"])));
        assert_eq!(role(&v(&["--host-agent", "--paired"])).unwrap(), Role::HostAgent(v(&["--paired"])));
        // Repair no longer runs Glide.exe elevated (#129): the old flag does nothing.
        assert!(role(&v(&["--repair-firewall", "--port", "7421"])).is_err());
        assert_eq!(role(&v(&["--usb-setup", "--rule", "block"])).unwrap(), Role::UsbSetup(v(&["--usb-setup", "--rule", "block"])));
        assert_eq!(role(&v(&["--sessions"])).unwrap(), Role::Sessions);
        assert_eq!(role(&v(&["--privacy-guard"])).unwrap(), Role::PrivacyGuard);
        assert!(role(&v(&["--privacy-guard", "x"])).is_err());
        assert!(role(&v(&["--sessions", "--background"])).is_err());
        assert!(role(&v(&["--background", "--sessions"])).is_err());
        assert_eq!(role(&v(&["--version"])).unwrap(), Role::Version);
        assert_eq!(role(&v(&["--check-update-list"])).unwrap(), Role::CheckUpdateList(None));
        assert_eq!(role(&v(&["--check-update-list", "a file"])).unwrap(), Role::CheckUpdateList(Some("a file".into())));
        assert!(role(&v(&["--check-update-list", "file", "--background"])).is_err());
        assert_eq!(role(&v(&["--licenses"])).unwrap(), Role::Licenses);
        assert_eq!(role(&v(&["--help"])).unwrap(), Role::Help);
        assert!(role(&v(&["--nope"])).is_err());
        assert!(role(&v(&["--background", "--session", "c1"])).is_err(), "a role flag must come first");
        assert!(role(&v(&["mac.local"])).is_err());
        #[cfg(target_os = "linux")]
        assert_eq!(role(&v(&["host", "on"])).unwrap(), Role::HostCommand(v(&["on"])));
        #[cfg(target_os = "linux")]
        assert_eq!((role(&v(&["update"])).unwrap(), role(&v(&["update", "now"])).is_err()), (Role::Update, true));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn connect_command() {
        assert_eq!(role(&v(&["connect", "studio.local"])).unwrap(), Role::Viewer(v(&["--no-listen", "studio.local"])));
        assert_eq!(role(&v(&["connect", "--no-audio", " 10.0.0.5:7422 "])).unwrap(), Role::Viewer(v(&["--no-listen", "--no-audio", "10.0.0.5:7422"])));
        assert_eq!(role(&v(&["connect", "--help"])).unwrap(), Role::Help);
        assert_eq!(role(&v(&["forget", "10.0.0.5:7422"])).unwrap(), Role::Viewer(v(&["--no-listen", "--forget-host", "10.0.0.5:7422"])));
        assert_eq!(role(&v(&["connect"])).unwrap(), Role::ConnectNearby(v(&["--no-listen"])));
        assert_eq!(role(&v(&["connect", "--no-audio"])).unwrap(), Role::ConnectNearby(v(&["--no-listen", "--no-audio"])));
        for bad in [&["connect", ""][..], &["connect", "a", "b"], &["connect", "a", "--bench"], &["connect", "a", "--forget-host"], &["forget"], &["forget", ""], &["forget", "a", "b"], &["forget", "--all"]] {
            assert!(role(&v(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn first_launch_activation() {
        let plain = AppLaunch::default();
        let bg = AppLaunch { background: true, ..Default::default() };
        // Start menu: the main window.
        assert_eq!(activation(plain, true, false), Activation { show_main: true, ..Default::default() });
        // Sign-in: no window, unless the user chose to open Glide at sign-in.
        assert_eq!(activation(bg, true, false), Activation::default());
        assert_eq!(activation(bg, true, true), Activation { show_main: true, ..Default::default() });
        // Old "Glide Host" shortcuts: This computer only.
        let page = AppLaunch { this_computer: true, ..Default::default() };
        assert_eq!(activation(page, true, true), Activation { this_computer: true, ..Default::default() });
        let pair = AppLaunch { this_computer: true, pair: true, ..Default::default() };
        assert_eq!(activation(pair, true, false), Activation { this_computer: true, pair: true, show_main: false });
    }

    #[test]
    fn forwarded_launch_activation() {
        // A second Start-menu launch brings the main window forward.
        assert!(activation(AppLaunch::default(), false, false).show_main);
        // A second sign-in entry (HKLM and HKCU both start Glide) changes nothing.
        assert_eq!(activation(AppLaunch { background: true, ..Default::default() }, false, true), Activation::default());
        let pair = AppLaunch { this_computer: true, pair: true, ..Default::default() };
        assert_eq!(activation(pair, false, false), Activation { this_computer: true, pair: true, show_main: false });
    }

    #[test]
    fn client_forwarder() {
        assert_eq!(forward(Legacy::Client, &[]), Forward { args: vec![], wait: false });
        // The old "Glide Viewer" Run value.
        assert_eq!(forward(Legacy::Client, &v(&["--startup"])), Forward { args: v(&["--background"]), wait: false });
        assert_eq!(forward(Legacy::Client, &v(&["--after-setup"])), Forward { args: vec![], wait: false });
        // Command-line uses keep their meaning, and their output and exit code.
        assert_eq!(forward(Legacy::Client, &v(&["192.168.1.50", "--startup"])), Forward { args: v(&["--viewer", "192.168.1.50", "--startup"]), wait: true });
        assert_eq!(forward(Legacy::Client, &v(&["--identity"])), Forward { args: v(&["--viewer", "--identity"]), wait: true });
        assert_eq!(forward(Legacy::Client, &v(&["--bench", "5", "mac"])).args, v(&["--viewer", "--bench", "5", "mac"]));
        assert_eq!(forward(Legacy::Client, &v(&["--connection", "Studio"])).args, v(&["--viewer", "--connection", "Studio"]));
    }

    #[test]
    fn host_forwarder() {
        // "Glide Host" in the Start menu or the Startup folder.
        assert_eq!(forward(Legacy::Host, &[]), Forward { args: v(&["--background"]), wait: false });
        assert_eq!(forward(Legacy::Host, &v(&["--setup"])), Forward { args: v(&["--this-computer"]), wait: false });
        // "Glide Host - Pair New Mac".
        assert_eq!(forward(Legacy::Host, &v(&["--pair"])), Forward { args: v(&["--pair"]), wait: false });
        assert_eq!(forward(Legacy::Host, &v(&["--paired"])), Forward { args: v(&["--host-agent", "--paired"]), wait: true });
        assert_eq!(forward(Legacy::Host, &v(&["--unpair", "MacBook"])).args, v(&["--host-agent", "--unpair", "MacBook"]));
        assert_eq!(forward(Legacy::Host, &v(&["--pair", "--port", "7500"])).args, v(&["--host-agent", "--pair", "--port", "7500"]));
        // Every forwarded command line is one Glide.exe accepts.
        for f in [forward(Legacy::Host, &[]), forward(Legacy::Host, &v(&["--pair"])), forward(Legacy::Client, &v(&["--startup"]))] {
            assert!(matches!(role(&f.args), Ok(Role::App(_))), "{f:?}");
        }
        assert!(matches!(role(&forward(Legacy::Host, &v(&["--identity"])).args), Ok(Role::HostAgent(_))));
        assert!(matches!(role(&forward(Legacy::Client, &v(&["mac"])).args), Ok(Role::Viewer(_))));
    }
}
