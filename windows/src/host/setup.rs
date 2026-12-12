//! Host-only setup decisions. The viewer has a different executable, port and firewall rule.
use crate::setup::{ps_quote, FirewallStatus};

pub fn firewall_script(exe: &str, port: u16, repair: bool) -> String {
    format!("$program={}\n$port={port}\n$repair=${repair}\n{}", ps_quote(exe), include_str!("firewall.ps1"))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Check {
    pub rules: FirewallStatus,
    pub custom: bool,
}

impl Check {
    pub fn parse(text: &str) -> Option<Self> {
        let line = text.lines().rev().find(|line| line.starts_with("allow="))?;
        let rules = FirewallStatus::parse(line)?;
        let custom: u32 = line.split_whitespace().last()?.strip_prefix("custom=")?.parse().ok()?;
        (custom <= rules.block
            && line == format!("allow={} block={} public={} custom={custom}", rules.allow, rules.block, u8::from(rules.public)))
        .then_some(Self { rules, custom: custom > 0 })
    }

    pub fn can_repair(self) -> bool {
        !self.custom && !self.rules.ok()
    }

    pub fn summary(self) -> String {
        let status = if self.custom {
            "A custom or managed firewall rule may block Glide Host. Ask your administrator to review it."
        } else if self.rules.block > 0 {
            "Windows Firewall blocks this host. Choose Repair to disable the Windows prompt block."
        } else if self.rules.allow == 0 {
            "No matching Private network rule. Choose Repair to allow this host on Private and Domain networks."
        } else {
            "Found a matching Private network rule. Test the connection from your Mac."
        };
        if self.rules.public {
            format!("{status} A Public network is active. Repair excludes Public networks.")
        } else {
            status.into()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_rules_and_consent() {
        let check = |s| Check::parse(s).unwrap();
        assert!(check("allow=1 block=1 public=0 custom=0").can_repair());
        assert!(check("allow=0 block=0 public=1 custom=0").can_repair());
        assert!(!check("allow=0 block=1 public=0 custom=1").can_repair());
        assert!(!check("allow=1 block=0 public=1 custom=0").can_repair());
        assert!(check("allow=1 block=0 public=1 custom=0").summary().contains("Public"));
        for text in ["", "allow=1 custom=0", "allow=1 block=0 public=0 custom=1", "allow=1 block=1 public=0"] {
            assert_eq!(Check::parse(text), None);
        }
        let script = firewall_script(r"C:\O'Brien\glide-host.exe", 7523, false);
        assert!(script.starts_with("$program='C:\\O''Brien\\glide-host.exe'\n$port=7523\n$repair=$false\n"));
        assert!(firewall_script("host.exe", 7421, true).contains("$repair=$true"));
    }
}
