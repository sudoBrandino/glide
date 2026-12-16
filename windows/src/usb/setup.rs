//! `Glide.exe --usb-setup …`, the elevated step (one UAC prompt naming Glide, USB_REDIRECTION.md
//! §4.2 and §5), sans-IO: its command line and the order of its steps. `win::usb_setup` runs them.
//!
//! - `--rule block|keep-wsl` adds (or repairs) Glide's block rule for usbipd (`fwrule`).
//! - `--bind BUSID` shares a device; only after the rule is in place in the same step. If the rule
//!   can't be added, nothing is bound (exit `EXIT_NO_RULE`).
//! - `--unbind BUSID` / `--unbind-all` stops sharing (Settings → *Stop sharing*, and turning the
//!   feature off).
//!
//! usbipd.exe runs by the absolute path its installer recorded, never through `PATH`, with a
//! fixed argument list; bus ids are checked (`usbipd::valid_busid`) before they reach it.

use super::fwrule::WslChoice;
use super::usbipd::valid_busid;

pub const SETUP_FLAG: &str = "--usb-setup";

pub const EXIT_OK: i32 = 0;
/// A step failed (the log says which); the rule, if asked for, is in place.
pub const EXIT_FAILED: i32 = 1;
pub const EXIT_USAGE: i32 = 2;
/// The rule couldn't be added: nothing was bound.
pub const EXIT_NO_RULE: i32 = 3;
/// usbipd-win isn't installed.
pub const EXIT_NO_USBIPD: i32 = 4;
/// The Microsoft Store package: no elevated step there (USB_REDIRECTION.md Q4).
pub const EXIT_PACKAGED: i32 = 5;

/// At most this many devices per step.
const MAX_DEVICES: usize = 16;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SetupArgs {
    /// Add or repair the rule, with this WSL choice.
    pub rule: Option<WslChoice>,
    pub bind: Vec<String>,
    pub unbind: Vec<String>,
    pub unbind_all: bool,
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
            "--bind" | "--unbind" => {
                let id = it.next().filter(|b| valid_busid(b)).ok_or_else(|| format!("{f} takes a bus id"))?;
                let list = if f == "--bind" { &mut a.bind } else { &mut a.unbind };
                if !list.iter().any(|b| b == id) {
                    list.push(id.to_string());
                }
            }
            "--unbind-all" => a.unbind_all = true,
            other => return Err(format!("unknown option {other}")),
        }
    }
    if !a.bind.is_empty() && a.rule.is_none() {
        return Err("--bind needs --rule: a device is never bound without Glide's firewall rule".into());
    }
    if a.bind.len() + a.unbind.len() > MAX_DEVICES {
        return Err("too many devices".into());
    }
    if a.rule.is_none() && a.unbind.is_empty() && !a.unbind_all {
        return Err("nothing to do".into());
    }
    Ok(a)
}

impl SetupArgs {
    /// The command line for `win::firewall::elevate` (bus ids are digits and a dash: no quoting).
    pub fn command_line(&self) -> String {
        let mut v = vec![SETUP_FLAG.to_string()];
        if let Some(r) = self.rule {
            v.extend(["--rule".into(), r.arg().into()]);
        }
        for b in &self.unbind {
            v.extend(["--unbind".into(), b.clone()]);
        }
        if self.unbind_all {
            v.push("--unbind-all".into());
        }
        for b in &self.bind {
            v.extend(["--bind".into(), b.clone()]);
        }
        v.join(" ")
    }
}

/// One thing the elevated step does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Unbind(String),
    UnbindAll,
    Rule(WslChoice),
    Bind(String),
}

/// Runs the steps in order: unbinding first, then the rule, then binding, but only if the rule is
/// in place. `exec` does one step. Returns the exit code.
pub fn run(a: &SetupArgs, mut exec: impl FnMut(&Step) -> Result<(), String>, mut log: impl FnMut(String)) -> i32 {
    let mut code = EXIT_OK;
    let mut step = |s: Step, code: &mut i32| match exec(&s) {
        Ok(()) => true,
        Err(e) => {
            log(format!("usb setup: {s:?} failed: {e}"));
            *code = EXIT_FAILED;
            false
        }
    };
    if a.unbind_all {
        step(Step::UnbindAll, &mut code);
    }
    for b in &a.unbind {
        step(Step::Unbind(b.clone()), &mut code);
    }
    if let Some(r) = a.rule {
        if !step(Step::Rule(r), &mut code) {
            return EXIT_NO_RULE;
        }
    }
    for b in &a.bind {
        step(Step::Bind(b.clone()), &mut code);
    }
    code
}

/// The usbipd.exe arguments for a step (None for the rule, which isn't usbipd's).
pub fn usbipd_args(s: &Step) -> Option<Vec<String>> {
    match s {
        Step::Bind(b) => Some(vec!["bind".into(), "--busid".into(), b.clone()]),
        Step::Unbind(b) => Some(vec!["unbind".into(), "--busid".into(), b.clone()]),
        Step::UnbindAll => Some(vec!["unbind".into(), "--all".into()]),
        Step::Rule(_) => None,
    }
}

/// What the unelevated side tells the user about the step's exit code.
pub fn exit_text(code: Option<i32>) -> &'static str {
    match code {
        Some(EXIT_OK) => "Done.",
        Some(EXIT_NO_RULE) => "Glide couldn't add its firewall rule for usbipd, so nothing was shared.",
        Some(EXIT_NO_USBIPD) => "usbipd-win isn't installed.",
        Some(EXIT_PACKAGED) => "The Microsoft Store version of Glide can't change Windows Firewall or share devices yet. Use the installer (MSI) version for USB devices.",
        Some(EXIT_USAGE) => "Glide's USB setup step didn't understand its options.",
        Some(_) => "Part of the USB setup failed (Glide's app.log has the details).",
        None => "The USB setup step didn't finish.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parse_and_command_line() {
        let a = parse(&v(&["--usb-setup", "--rule", "keep-wsl", "--bind", "1-3", "--bind", "1-3", "--unbind", "2-1"])).unwrap();
        assert_eq!(a, SetupArgs { rule: Some(WslChoice::KeepWsl), bind: v(&["1-3"]), unbind: v(&["2-1"]), unbind_all: false });
        assert_eq!(a.command_line(), "--usb-setup --rule keep-wsl --unbind 2-1 --bind 1-3");
        assert_eq!(parse(&v(&a.command_line().split(' ').collect::<Vec<_>>())).unwrap(), a);
        assert!(parse(&v(&["--usb-setup", "--bind", "1-3"])).unwrap_err().contains("--rule"), "never a bind without the rule");
        for bad in [&["--usb-setup"][..], &["--usb-setup", "--bind", "1-3 & calc", "--rule", "block"], &["--usb-setup", "--rule"], &["--usb-setup", "--rule", "open"], &["--usb-setup", "--x"], &["--bind", "1-1"]] {
            assert!(parse(&v(bad)).is_err(), "{bad:?}");
        }
        assert!(parse(&v(&["--usb-setup", "--unbind-all"])).unwrap().unbind_all);
        assert!(parse(&v(&["--usb-setup", "--rule", "block"])).is_ok(), "repair only");
    }

    #[test]
    fn binds_only_after_the_rule() {
        let a = parse(&v(&["--usb-setup", "--rule", "block", "--bind", "1-3", "--bind", "1-4", "--unbind", "2-1"])).unwrap();
        let mut done = Vec::new();
        assert_eq!(run(&a, |s| { done.push(s.clone()); Ok(()) }, |_| {}), EXIT_OK);
        assert_eq!(done, vec![Step::Unbind("2-1".into()), Step::Rule(WslChoice::BlockAll), Step::Bind("1-3".into()), Step::Bind("1-4".into())]);
        // The rule fails: nothing is bound.
        let mut done = Vec::new();
        let mut logged = Vec::new();
        let code = run(&a, |s| {
            done.push(s.clone());
            if matches!(s, Step::Rule(_)) { Err("access denied".into()) } else { Ok(()) }
        }, |l| logged.push(l));
        assert_eq!(code, EXIT_NO_RULE);
        assert!(!done.iter().any(|s| matches!(s, Step::Bind(_))));
        assert!(logged[0].contains("access denied"));
        // One bind fails: the others still run.
        let code = run(&a, |s| if *s == Step::Bind("1-3".into()) { Err("no such device".into()) } else { Ok(()) }, |_| {});
        assert_eq!(code, EXIT_FAILED);
        assert_eq!(usbipd_args(&Step::Bind("1-3".into())).unwrap(), v(&["bind", "--busid", "1-3"]));
        assert_eq!(usbipd_args(&Step::UnbindAll).unwrap(), v(&["unbind", "--all"]));
        assert_eq!(usbipd_args(&Step::Rule(WslChoice::BlockAll)), None);
        assert!(exit_text(Some(EXIT_NO_RULE)).contains("nothing was shared"));
    }
}
