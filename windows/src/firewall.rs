//! Windows Firewall decisions for the viewer's and the host's setup windows, kept platform
//! independent so they are unit-tested anywhere. `win::firewall` reads the rules (the
//! `INetFwPolicy2` COM API, plus the Group Policy rules in the registry), feeds them through these
//! functions and applies the result; nothing here touches the machine.
//!
//! The host (glide-host.exe) is narrow on purpose: its repair adds one Allow rule for its own exe
//! and TCP port on Private and Domain networks, and disables only the inbound TCP Block rules that
//! Windows itself created for that exe when someone dismissed its firewall prompt (the
//! "TCP Query User{…}" rules), on Private or Domain networks. Public-network, UDP, custom and
//! Group Policy rules are left alone: a block among those is reported, never changed.
//!
//! Glide.exe's repair (`app_repair`) is what This computer's Repair does: the host's changes above,
//! plus Glide's own Allow rules and the old programs' leftovers.

use crate::setup::FirewallStatus;

/// `NET_FW_PROFILE_TYPE2` bits.
pub const PROFILE_DOMAIN: u32 = 1;
pub const PROFILE_PRIVATE: u32 = 2;
pub const PROFILE_PUBLIC: u32 = 4;
/// Every profile (a rule's profiles are masked to these three bits).
pub const PROFILE_ALL: u32 = PROFILE_DOMAIN | PROFILE_PRIVATE | PROFILE_PUBLIC;
/// `NET_FW_IP_PROTOCOL`.
pub const PROTO_TCP: i32 = 6;
pub const PROTO_ANY: i32 = 256;

/// The host's Allow rule (the same name the MSI and install.ps1 use).
pub const HOST_RULE: &str = "Glide Host";
/// Glide.exe's Allow rule for the host agent's port (TCP 7421; the MSI and install.ps1 add it too).
pub const APP_RULE: &str = "Glide";
/// The MSI's Domain-profile companion to `APP_RULE` (WiX keys rules by Name and takes one Profile
/// per element, so Domain and Private are separate rules).
pub const APP_DOMAIN_RULE: &str = "Glide (Domain)";
/// Glide.exe's Allow rule for reverse connect (the Mac connects to this PC, TCP 7420): only while
/// a saved computer has it on.
pub const REVERSE_RULE: &str = "Glide (reverse connect)";
/// The MSI's Domain-profile companion to `REVERSE_RULE`.
pub const REVERSE_DOMAIN_RULE: &str = "Glide (reverse connect, Domain)";
/// The programs Glide.exe replaced. Their rules (in Glide.exe's own folder only) are removed by
/// the repair: they are forwarders now and never listen.
pub const OLD_EXES: [&str; 2] = ["glide-host.exe", "glide-client.exe"];
/// The viewer's Allow rule (`setup::FIREWALL_RULE`).
pub use crate::setup::FIREWALL_RULE as VIEWER_RULE;

/// Where a rule lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// This PC's own rules (what `INetFwPolicy2::Rules` lists, and what it can change).
    Local,
    /// Group Policy (read from the registry; never changed here).
    Policy,
}

/// One firewall rule, as far as these decisions need it.
#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    /// The display name (`INetFwRule::Name`).
    pub name: String,
    /// The program path, environment variables expanded ("" = any program).
    pub app: String,
    pub enabled: bool,
    pub inbound: bool,
    /// Allow (else Block).
    pub allow: bool,
    /// IP protocol number; `PROTO_ANY` for any.
    pub protocol: i32,
    /// Local ports as `INetFwRule::LocalPorts` gives them: "*", "7421", "7000-7100,7421", or a
    /// keyword such as "RPC" ("" = any).
    pub local_ports: String,
    /// Empty or "*" means unrestricted. Windows also returns "All" for interface types.
    pub remote_addresses: String,
    pub local_addresses: String,
    pub remote_ports: String,
    pub interface_types: String,
    /// The network adapters it is tied to, by name ("" = all of them).
    pub interfaces: String,
    /// INetFwRule2 edge traversal mode (zero is the standard rule).
    pub edge_traversal: i32,
    /// Limits that Glide can't show in full or copy (a service, certain users, IPsec, …), or that Windows
    /// couldn't tell: what they are, in words. A rule with one counts as limited and never moves by itself.
    pub special: String,
    /// `PROFILE_*` bits.
    pub profiles: u32,
    pub source: Source,
    /// One of the rules Windows creates when its firewall prompt is dismissed (rule ID
    /// "TCP Query User{…}…"). `INetFwPolicy2` doesn't expose rule IDs, so this comes from the
    /// local rules in the registry (`mark_prompt_rules`); None when they can't tell. Repair changes
    /// nothing it isn't sure of: it disables only Some(true) and removes only Some(false).
    pub prompt: Option<bool>,
}

impl Rule {
    fn for_exe(&self, exe: &str) -> bool {
        !self.app.is_empty() && norm_path(&self.app) == norm_path(exe)
    }

    /// Lets in (or blocks) inbound TCP on `port`.
    fn admits_tcp(&self, port: u16) -> bool {
        (self.protocol == PROTO_ANY || self.protocol == PROTO_TCP) && ports_include(&self.local_ports, port)
    }

    /// Identifies the same rule in `INetFwPolicy2` and in the registry.
    fn key(&self) -> (String, String, bool, bool, i32, u32) {
        (self.name.to_lowercase(), norm_path(&self.app), self.allow, self.inbound, self.protocol, self.profiles & PROFILE_ALL)
    }
}

/// Case-insensitive Windows path for comparison: `/` as `\`, no `\\?\` prefix, no trailing `\`.
pub fn norm_path(p: &str) -> String {
    let s = p.trim().replace('/', "\\");
    let s = s.strip_prefix("\\\\?\\").unwrap_or(&s);
    s.trim_end_matches('\\').to_lowercase()
}

/// A local-ports list ("*", "7421", "7000-7100,7421", keywords) includes `port`.
pub fn ports_include(list: &str, port: u16) -> bool {
    let list = list.trim();
    if list.is_empty() {
        return true;
    }
    list.split(',').map(str::trim).any(|p| {
        if p == "*" || p.eq_ignore_ascii_case("any") {
            return true;
        }
        if let Some((a, b)) = p.split_once('-') {
            return matches!((a.trim().parse::<u16>(), b.trim().parse::<u16>()), (Ok(a), Ok(b)) if a <= port && port <= b);
        }
        p.parse::<u16>() == Ok(port)
    })
}

/// A rule ID Windows gives the Block/Allow rules it creates from its firewall prompt:
/// `TCP Query User{GUID}C:\path\program.exe`.
pub fn is_prompt_rule_id(id: &str) -> bool {
    const PREFIX: &str = "tcp query user{";
    let Some(head) = id.get(..PREFIX.len()) else { return false };
    if !head.eq_ignore_ascii_case(PREFIX) {
        return false;
    }
    let rest = &id[PREFIX.len()..];
    let Some(end) = rest.find('}') else { return false };
    end > 0 && rest[..end].chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

/// One rule as Windows stores it in the registry (`v2.30|Action=Block|Active=TRUE|Dir=In|…|`, the
/// grammar in [MS-GPFAS] 2.2.2.10). None for an action other than Allow/Block, or nonsense.
pub fn parse_rule_string(data: &str, source: Source) -> Option<Rule> {
    let mut r = Rule {
        name: String::new(),
        app: String::new(),
        enabled: false,
        inbound: false,
        allow: false,
        protocol: PROTO_ANY,
        local_ports: String::new(),
        remote_addresses: String::new(),
        local_addresses: String::new(),
        remote_ports: String::new(),
        interface_types: String::new(),
        interfaces: String::new(),
        edge_traversal: 0,
        special: String::new(),
        profiles: 0,
        source,
        prompt: Some(false),
    };
    fn append(list: &mut String, v: &str) {
        if !list.is_empty() {
            list.push(',');
        }
        list.push_str(v);
    }
    let mut action = None;
    for field in data.split('|') {
        let Some((k, v)) = field.split_once('=') else { continue };
        match k.to_ascii_lowercase().as_str() {
            "action" if v.eq_ignore_ascii_case("allow") => action = Some(true),
            "action" if v.eq_ignore_ascii_case("block") => action = Some(false),
            "action" => return None,
            "active" => r.enabled = v.eq_ignore_ascii_case("true"),
            "dir" => r.inbound = v.eq_ignore_ascii_case("in"),
            "protocol" => r.protocol = v.parse().ok()?,
            "profile" if v.eq_ignore_ascii_case("domain") => r.profiles |= PROFILE_DOMAIN,
            "profile" if v.eq_ignore_ascii_case("private") => r.profiles |= PROFILE_PRIVATE,
            "profile" if v.eq_ignore_ascii_case("public") => r.profiles |= PROFILE_PUBLIC,
            // LPort2_10, LPort2_20…: keywords (RPC, IPHTTPS, …) in later grammar versions.
            k if k == "lport" || k.starts_with("lport2_") => append(&mut r.local_ports, v),
            k if k == "rport" || k.starts_with("rport2_") => append(&mut r.remote_ports, v),
            // RA42, LA62…: keywords (LocalSubnet, Intranet, …).
            k if k.starts_with("ra4") || k.starts_with("ra6") => append(&mut r.remote_addresses, v),
            k if k.starts_with("la4") || k.starts_with("la6") => append(&mut r.local_addresses, v),
            "iftype" => append(&mut r.interface_types, v),
            "if" => append(&mut r.interfaces, v),
            "svc" => append(&mut r.special, "a service"),
            "luauth" | "luown" => append(&mut r.special, "certain users"),
            "ruauth" | "rmauth" => append(&mut r.special, "certain users or computers"),
            "security" | "security2" => append(&mut r.special, "secure connections"),
            "apppkgid" | "pfn" => append(&mut r.special, "an app package"),
            k if k.starts_with("icmp") => append(&mut r.special, "ICMP types"),
            "app" => r.app = v.to_string(),
            "name" => r.name = v.to_string(),
            _ => {}
        }
    }
    r.allow = action?;
    if r.profiles == 0 {
        r.profiles = PROFILE_ALL;
    }
    Some(r)
}

/// Marks which of the local rules from `INetFwPolicy2` are Windows prompt rules, by matching them
/// with the local rules stored in the registry (`ID → rule string`) by name, program, action,
/// direction, protocol and profiles. One that matches both kinds, or none of them, could be either:
/// it stays None.
pub fn mark_prompt_rules(rules: &mut [Rule], stored: &[(String, String)]) {
    let parsed: Vec<(bool, Rule)> = stored.iter().filter_map(|(id, data)| Some((is_prompt_rule_id(id), parse_rule_string(data, Source::Local)?))).collect();
    for r in rules.iter_mut().filter(|r| r.source == Source::Local) {
        let key = r.key();
        let matches: Vec<bool> = parsed.iter().filter(|(_, s)| s.key() == key).map(|(p, _)| *p).collect();
        r.prompt = matches.first().copied().filter(|first| matches.iter().all(|p| p == first));
    }
}

/// What the firewall says about the host's exe and port.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HostCheck {
    pub rules: FirewallStatus,
    /// A blocking rule this repair won't change (custom, Group Policy, or Public networks).
    pub custom: bool,
    /// Windows Firewall blocks every incoming connection ("Block all incoming connections").
    pub blocks_all: bool,
}

impl HostCheck {
    pub fn can_repair(self) -> bool {
        !self.custom && !self.blocks_all && !self.rules.ok()
    }

    /// The `--firewall-status` line (the format the PowerShell check printed).
    pub fn line(self) -> String {
        format!("allow={} block={} public={} custom={}", self.rules.allow, self.rules.block, u8::from(self.rules.public), u8::from(self.custom))
    }

    pub fn summary(self) -> String {
        let status = self.summary_status();
        if self.rules.public {
            format!("{status} This PC is on a Public network now, which Glide’s rule leaves out. If you trust this network, set it to Private in Windows Settings → Network & internet.")
        } else {
            status.into()
        }
    }

    /// `summary` without what it says about Public networks.
    fn summary_status(self) -> &'static str {
        if self.blocks_all {
            "Windows Firewall blocks all incoming connections on this network. Turn off “Blocks all incoming connections” in Windows Security → Firewall & network protection."
        } else if self.custom {
            "A custom or managed firewall rule may block Glide Host. Ask your administrator to review it."
        } else if self.rules.block > 0 {
            "Windows Firewall blocks this host, because its question was closed or answered with Cancel. Choose Repair to undo that."
        } else if self.rules.allow == 0 {
            "Windows Firewall keeps other computers from reaching Glide. Choose Repair to let it in on Private and Domain networks."
        } else {
            "Windows Firewall lets other computers reach Glide."
        }
    }
}

/// Enabled inbound rules for `exe` that apply on Private or Domain networks and cover TCP `port`.
fn host_rules<'a>(rules: &'a [Rule], exe: &'a str, port: u16) -> impl Iterator<Item = (usize, &'a Rule)> + 'a {
    rules
        .iter()
        .enumerate()
        .filter(move |(_, r)| r.enabled && r.inbound && r.for_exe(exe) && r.profiles & (PROFILE_PRIVATE | PROFILE_DOMAIN) != 0 && r.admits_tcp(port))
}

/// A block the host's repair may disable: known to be Windows' own prompt rule, local, not on
/// Public networks. The check and the repair read the same things, so one of an unknown kind isn't
/// one in either: Repair wouldn't change it, so it isn't offered for it.
fn prompt_block(r: &Rule) -> bool {
    r.source == Source::Local && r.profiles & PROFILE_PUBLIC == 0 && r.prompt == Some(true)
}

/// The read-only check (runs unelevated).
pub fn host_check(rules: &[Rule], exe: &str, port: u16, public: bool, blocks_all: bool) -> HostCheck {
    let (mut allow, mut block, mut custom) = (0, 0, false);
    for (_, r) in host_rules(rules, exe, port) {
        if r.allow {
            allow += u32::from(r.profiles & PROFILE_PRIVATE != 0);
        } else {
            block += 1;
            custom |= !prompt_block(r);
        }
    }
    HostCheck { rules: FirewallStatus { allow, block, public }, custom, blocks_all }
}

/// What the host's repair does.
#[derive(Debug, PartialEq)]
pub enum HostRepair {
    /// Nothing it may change would help: a custom, policy or Public block (or block-all).
    Refuse,
    Apply {
        /// Add the "Glide Host" Allow rule (no Private-network Allow rule yet).
        add_allow: bool,
        /// Indices into the rules: Windows prompt blocks to disable.
        disable: Vec<usize>,
    },
}

/// Decided again in the repair: never a custom rule, a policy rule or a Public block.
pub fn host_repair(rules: &[Rule], exe: &str, port: u16) -> HostRepair {
    let check = host_check(rules, exe, port, false, false);
    if check.custom {
        return HostRepair::Refuse;
    }
    let disable = host_rules(rules, exe, port).filter(|(_, r)| !r.allow && r.protocol == PROTO_TCP && prompt_block(r)).map(|(i, _)| i).collect();
    HostRepair::Apply { add_allow: check.rules.allow == 0, disable }
}

/// The rules that the MSI adds and removes.
const MSI_RULES: [&str; 4] = [APP_RULE, APP_DOMAIN_RULE, REVERSE_RULE, REVERSE_DOMAIN_RULE];

fn msi_name(name: &str) -> bool {
    MSI_RULES.iter().any(|n| name.eq_ignore_ascii_case(n))
}

/// What the copy of a rule with one of the MSI's names gets added to it (`kept_name`).
const KEPT: &str = " (kept)";

/// The name of `name`'s copy for the installed Glide. Windows Installer finds its rules by name: an
/// upgrade would open a rule the user narrowed, and an uninstall would remove it.
fn kept_name(name: &str) -> String {
    if msi_name(name) { format!("{name}{KEPT}") } else { name.into() }
}

fn is_own_name(rule_name: &str, name: &str) -> bool {
    let rule_name = rule_name.strip_suffix(KEPT).unwrap_or(rule_name);
    rule_name.eq_ignore_ascii_case(name)
        || match name {
            APP_RULE => rule_name.eq_ignore_ascii_case(APP_DOMAIN_RULE),
            REVERSE_RULE => rule_name.eq_ignore_ascii_case(REVERSE_DOMAIN_RULE),
            _ => false,
        }
}

/// Profiles covered by one of Glide's own Allow rules for `exe` on TCP `port` (matching `name` or
/// its MSI Domain companion): enabled, inbound, TCP (or any protocol), and not created by Windows'
/// own firewall prompt (Glide.exe's file description is "Glide", so a prompt rule can carry it,
/// covers only the network type active when answered, and is replaced if answered again).
fn own_rule_profiles(r: &Rule, exe: &str, port: u16, name: &str) -> u32 {
    if is_own_name(&r.name, name) && r.enabled && r.inbound && r.allow && r.for_exe(exe) && r.admits_tcp(port) && r.prompt != Some(true) {
        r.profiles
    } else {
        0
    }
}

/// `exe` has Glide's own rule(s) `name` for TCP `port` covering both Private and Domain networks —
/// either one combined rule (`install.ps1` / Repair) or the MSI's Private + Domain pair — OR an
/// intentionally narrowed/migrated rule set for this role (`has_kept_or_narrowed`), which Repair
/// must never widen.
pub fn has_own_rule(rules: &[Rule], exe: &str, port: u16, name: &str) -> bool {
    if has_kept_or_narrowed(rules, exe, port, name) {
        return true;
    }
    const BOTH: u32 = PROFILE_PRIVATE | PROFILE_DOMAIN;
    let covered = rules.iter().fold(0, |acc, r| acc | own_rule_profiles(r, exe, port, name));
    covered & BOTH == BOTH
}

/// `exe` has an intentionally narrowed or migrated rule set for role `(port, name)` — carried
/// ` (kept)` rules, a custom/limited LAN Allow rule, a custom-port own rule, or a single-profile
/// MSI rule that was explicitly disabled. Repair must not add a wide Allow rule or remove disabled
/// MSI companions for such a role.
fn has_kept_or_narrowed(rules: &[Rule], exe: &str, port: u16, name: &str) -> bool {
    if self_narrowed(rules, exe, port, name) != 0
        // A standalone custom Block rule on a non-migrated install (with no kept/custom Allow and
        // no disabled MSI companion) is handled by `host_repair` returning Refuse while still
        // allowing `app_repair` to add Glide's own Allow rule for when the block is lifted.
        && rules.iter().any(|r| {
            r.for_exe(exe)
                && r.inbound
                && r.prompt != Some(true)
                && ((r.allow && !msi_name(&r.name) && (r.admits_tcp(port) || is_own_name(&r.name, name)))
                    || (is_own_name(&r.name, name) && r.name.ends_with(KEPT))
                    || (is_own_name(&r.name, name)
                        && msi_name(&r.name)
                        && r.allow
                        && !r.enabled
                        && matches!(r.profiles, PROFILE_PRIVATE | PROFILE_DOMAIN)))
        })
    {
        return true;
    }
    rules.iter().any(|r| {
        r.for_exe(exe)
            && r.inbound
            && r.prompt != Some(true)
            && is_own_name(&r.name, name)
            && (r.name.ends_with(KEPT)
                || (r.allow && r.admits_tcp(port) && limited(r))
                || (msi_name(&r.name) && r.allow && !r.enabled && r.admits_tcp(port) && matches!(r.profiles, PROFILE_PRIVATE | PROFILE_DOMAIN)))
    })
}

/// What Glide.exe's repair changes. Indices are into the rules it was decided from.
#[derive(Debug, Default, PartialEq)]
pub struct AppRepair {
    /// Local rules to remove: the old programs' rules in Glide.exe's folder (`old_rules`), and
    /// TCP Allow rules with Glide's own name for this exe that no longer do its job (turned off,
    /// another port, one network type), which the repair replaces. Never one for Public networks,
    /// nor one that may be Windows' own.
    pub remove: Vec<usize>,
    /// Windows prompt blocks to disable (`host_repair`).
    pub disable: Vec<usize>,
    /// Glide's own rules to add: (name, TCP port), for this exe, on Private and Domain networks.
    pub add: Vec<(&'static str, u16)>,
    /// Something the repair won't change still blocks a port: a custom, policy or Public block,
    /// or "Block all incoming connections". The rest is still done.
    pub refused: bool,
}

/// Glide.exe's repair (decided again once it is approved): Glide's own rule "Glide" for the host agent's
/// `port`, and "Glide (reverse connect)" for `reverse` while reverse connect is used, always, even
/// when a Windows prompt rule lets Glide in today (`own_rule`); the old programs' rules removed;
/// Windows prompt blocks disabled as `host_repair` decides. `blocks_all`: Windows Firewall blocks
/// every incoming connection (reported as refused; the rules are still put right for later).
pub fn app_repair(rules: &[Rule], exe: &str, port: u16, reverse: Option<u16>, blocks_all: bool) -> AppRepair {
    let mut plan = AppRepair { remove: old_rules(rules, exe), refused: blocks_all, ..Default::default() };
    for (p, name) in std::iter::once((port, APP_RULE)).chain(reverse.map(|r| (r, REVERSE_RULE))) {
        if !has_own_rule(rules, exe, p, name) {
            plan.add.push((name, p));
            let stale = rules.iter().enumerate().filter(|(_, r)| {
                r.source == Source::Local
                    && r.inbound
                    && r.allow
                    && is_own_name(&r.name, name)
                    && r.for_exe(exe)
                    // Only a rule like the ones Glide adds, known not to be Windows' own.
                    && r.protocol == PROTO_TCP
                    && r.profiles & PROFILE_PUBLIC == 0
                    && r.prompt == Some(false)
            });
            for (i, _) in stale {
                if !plan.remove.contains(&i) {
                    plan.remove.push(i);
                }
            }
        }
        match host_repair(rules, exe, p) {
            HostRepair::Refuse => plan.refused = true,
            HostRepair::Apply { disable, .. } => {
                for i in disable {
                    if !plan.disable.contains(&i) {
                        plan.disable.push(i);
                    }
                }
            }
        }
    }
    plan
}

/// One rule for the repair's log: `“Glide” (Allow TCP 7421, Private+Domain, Windows prompt rule)`.
pub fn describe_rule(r: &Rule) -> String {
    let proto = match r.protocol {
        PROTO_TCP => "TCP".to_string(),
        17 => "UDP".to_string(),
        PROTO_ANY => "any protocol".to_string(),
        n => format!("protocol {n}"),
    };
    let ports = match r.local_ports.trim() {
        "" | "*" => "any port".to_string(),
        p => p.to_string(),
    };
    let profiles: Vec<&str> = [(PROFILE_PRIVATE, "Private"), (PROFILE_DOMAIN, "Domain"), (PROFILE_PUBLIC, "Public")]
        .iter()
        .filter(|(bit, _)| r.profiles & bit != 0)
        .map(|(_, n)| *n)
        .collect();
    let mut extra = String::new();
    if r.edge_traversal != 0 {
        extra.push_str(&format!(", edge traversal mode {}", r.edge_traversal));
    }
    if !r.inbound {
        extra.push_str(", outbound");
    }
    for (label, value) in limits(r) {
        if !unrestricted(value) {
            extra.push_str(&format!(", {label} {value}"));
        }
    }
    if !r.enabled {
        extra.push_str(", off");
    }
    if r.prompt == Some(true) {
        extra.push_str(", Windows prompt rule");
    }
    if r.source == Source::Policy {
        extra.push_str(", Group Policy");
    }
    format!(
        "“{}” ({} {proto} {ports}, {}{extra}) for {}",
        r.name,
        if r.allow { "Allow" } else { "Block" },
        profiles.join("+"),
        if r.app.is_empty() { "any program" } else { &r.app }
    )
}

fn limits(r: &Rule) -> [(&'static str, &str); 6] {
    [
        ("remote addresses", &r.remote_addresses),
        ("local addresses", &r.local_addresses),
        ("remote ports", &r.remote_ports),
        ("interfaces", &r.interface_types),
        ("network adapters", &r.interfaces),
        ("only for", &r.special),
    ]
}

fn unrestricted(value: &str) -> bool {
    matches!(value.trim(), "" | "*") || value.trim().eq_ignore_ascii_case("all")
}

fn limited(r: &Rule) -> bool {
    !r.interfaces.is_empty() || !r.special.is_empty() || limits(r).iter().any(|(_, v)| !unrestricted(v))
}

const LAN: u32 = PROFILE_PRIVATE | PROFILE_DOMAIN;

/// The port of a rule as Glide, its MSI and install.ps1 add them. None if anything about it is different.
fn standard(r: &Rule) -> Option<u16> {
    let ours = msi_name(&r.name) || [HOST_RULE, VIEWER_RULE].iter().any(|name| r.name.eq_ignore_ascii_case(name));
    let same = r.source == Source::Local && r.enabled && r.inbound && r.allow && r.protocol == PROTO_TCP && r.prompt != Some(true) && !limited(r);
    if !ours || !same || r.profiles & LAN == 0 || r.profiles & !LAN != 0 {
        return None;
    }
    r.local_ports.trim().parse().ok()
}

/// Two local-ports lists have a port in common. What can't be told (a keyword) counts as one.
fn ports_overlap(a: &str, b: &str) -> bool {
    let ranges = |list: &str| -> Option<Vec<(u16, u16)>> {
        list.split(',')
            .map(|p| {
                let (from, to) = p.split_once('-').unwrap_or((p, p));
                Some((from.trim().parse().ok()?, to.trim().parse().ok()?))
            })
            .collect()
    };
    match (ranges(a), ranges(b)) {
        (Some(a), Some(b)) => a.iter().any(|x| b.iter().any(|y| x.0 <= y.1 && y.0 <= x.1)),
        _ => true,
    }
}

/// A block that is in force for the old copy and that Glide can't take along: it has limits that can't be
/// copied, or it is Group Policy's. The installed Glide would do without it.
fn stuck_block(r: &Rule) -> bool {
    r.enabled && r.inbound && !r.allow && r.prompt != Some(true) && (!r.special.is_empty() || r.source == Source::Policy)
}

/// Some of what `allow` lets in, `block` keeps out.
fn overlap(allow: &Rule, block: &Rule) -> bool {
    let protocol = allow.protocol == block.protocol || allow.protocol == PROTO_ANY || block.protocol == PROTO_ANY;
    protocol && allow.profiles & block.profiles != 0 && ports_overlap(&allow.local_ports, &block.local_ports)
}

/// The LAN profiles where the rules for `old` let fewer in on `port` than a plain Allow rule would:
/// nobody, only some, or everything is blocked there. Looks at all of its rules together (Private and
/// Domain may be two). A block beside a plain Allow counts too. Until that block has
/// been copied the MSI would admit the very addresses it excludes.
/// 0 if there are no rules to compare with (Windows' prompt rules say nothing about what is wanted).
fn narrowed(rules: &[Rule], old: &str, port: u16, name: &str) -> u32 {
    let (mut seen, mut open, mut blocked) = (false, 0, 0);
    for r in rules.iter().filter(|r| r.for_exe(old) && r.inbound && r.prompt != Some(true)) {
        if !r.admits_tcp(port) {
            // A changed port on Glide's own rule also leaves the original port closed.
            seen |= is_own_name(&r.name, name);
            continue;
        }
        seen = true;
        if r.enabled && !r.allow {
            blocked |= r.profiles;
        } else if r.enabled && r.allow && !limited(r) {
            open |= r.profiles;
        }
    }
    if seen { LAN & (!open | blocked) } else { 0 }
}

/// LAN profiles where `exe`'s own non-MSI rules on `(port, name)` restrict access compared to the
/// MSI's wide Private+Domain Allow rules. Derived directly from admin-protected Windows Firewall
/// state so MSI upgrades cannot silently re-open narrowed rules even if HKCU state is cleared.
///
/// A scoped Block can coexist with the MSI defaults. Once an Allow has been carried across,
/// preserve its exceptions as part of that move, including after an upgrade.
fn self_narrowed(rules: &[Rule], exe: &str, port: u16, name: &str) -> u32 {
    let (mut seen, mut open, mut blocked) = (false, 0, 0);
    let carried = rules.iter().any(|r| {
        r.for_exe(exe) && r.inbound && r.allow && r.name.ends_with(KEPT) && r.admits_tcp(port)
    });
    for r in rules.iter().filter(|r| r.for_exe(exe) && r.inbound && r.prompt != Some(true) && !msi_name(&r.name)) {
        if !r.admits_tcp(port) {
            seen |= is_own_name(&r.name, name);
            continue;
        }
        let kept = r.name.ends_with(KEPT);
        if r.allow {
            if r.profiles & LAN == 0 && !kept {
                continue;
            }
            seen = true;
            if r.enabled && !limited(r) {
                open |= r.profiles;
            }
        } else if r.enabled && (carried || r.source == Source::Policy || !limited(r) || !r.special.is_empty()) && r.profiles & LAN != 0 {
            seen = true;
            blocked |= r.profiles;
        } else if kept && r.profiles & LAN != 0 {
            seen = true;
        }
    }
    if seen { LAN & (!open | blocked) } else { 0 }
}

/// If `r` is a present, disabled standard MSI Allow rule for `exe`, returns its `(port, role)`.
/// A merely missing companion (such as an older MSI that never added `Glide (Domain)`) is not matched.
fn disabled_msi_standard(r: &Rule, exe: &str) -> Option<(u16, &'static str)> {
    let same = r.source == Source::Local && !r.enabled && r.inbound && r.allow && r.for_exe(exe) && r.protocol == PROTO_TCP && r.prompt != Some(true) && !limited(r);
    if !same || !msi_name(&r.name) || r.profiles & LAN == 0 || r.profiles & !LAN != 0 {
        return None;
    }
    let port = r.local_ports.trim().parse().ok()?;
    let role = if is_own_name(&r.name, REVERSE_RULE) { REVERSE_RULE } else { APP_RULE };
    Some((port, role))
}

/// Before the MSI is there: would its rules let more in than `old_exe`'s do? `port`: what the MSI opens;
/// `reverse`: its port for reverse connect, if it opens that too.
pub fn has_narrowed_rules(rules: &[Rule], old_exe: &str, port: u16, reverse: Option<u16>) -> bool {
    narrowed(rules, old_exe, port, APP_RULE) != 0 || reverse.is_some_and(|p| narrowed(rules, old_exe, p, REVERSE_RULE) != 0)
}

/// Moving the rules from a user's own copy of Glide to the installed one. The indices are into the
/// rules it was decided from.
#[derive(Debug, Default, PartialEq)]
pub struct FirewallMigration {
    /// The MSI's rules that let more in than the old copy's did: turned off first.
    pub disable: Vec<usize>,
    /// Rules to copy to `destination` with all their limits, blocks before allows.
    pub carry: Vec<usize>,
    /// Rules to remove, once every copy is in place.
    pub remove: Vec<usize>,
    /// What Glide leaves for somebody else to change: Group Policy's rules, and those with limits it
    /// can't copy.
    pub policy_notes: Vec<String>,
    /// The installed Glide.exe.
    pub destination: String,
}

impl FirewallMigration {
    /// Is there anything to do? Notes alone are nothing Glide could do.
    pub fn changes(&self) -> bool {
        !(self.disable.is_empty() && self.carry.is_empty() && self.remove.is_empty())
    }
}

/// A first move. A custom port remains a custom rule even when another rule on the
/// destination would also let traffic through it.
pub fn migrate_plan(rules: &[Rule], old_exe: &str, new_exe: &str, port: u16, reverse: Option<u16>) -> FirewallMigration {
    migrate_with_history(rules, old_exe, new_exe, port, reverse, &[])
}

/// How the rules move from `old_exe` (a user's own copy) to `new_exe` (the MSI's):
/// - Whenever `old_exe`'s rules (or `new_exe`'s own carried/custom non-MSI rules) narrow or restrict
///   an MSI-covered port — including single-profile narrowing (e.g. Private-only), custom port,
///   restricted addresses/ports/interfaces, disabled rule, or Block — ALL standard MSI Allow rules
///   for that port go off, and the user's narrowed/custom rules are carried onto `new_exe` (with
///   ` (kept)` for MSI names). That way admin-protected Windows Firewall state itself records the
///   exact narrowing and re-disables re-enabled MSI rules after upgrades even without HKCU memory.
/// - `off` (previously turned-off MSI rule names) also turns off matching enabled MSI rules.
/// - A standard rule goes if one that stays on for `new_exe` covers its port and networks (unless
///   dropping it would make `new_exe`'s carried rules look narrowed on that port).
/// - Windows' prompt rules and those of the programs Glide.exe replaced just go.
/// - A rule that opens what a block keeps closed stays where it is if that block can't be copied.
/// - Group Policy's rules, and other programs' (usbipd.exe's too), are never changed.
///
/// Planning again after some of it was done plans the rest, and nothing once all of it was. `old_exe`
/// can be empty: then `new_exe`'s own carried/custom rules (`self_narrowed`) and `off` still apply.
pub fn migrate_with_history(rules: &[Rule], old_exe: &str, new_exe: &str, host_port: u16, reverse: Option<u16>, off: &[String]) -> FirewallMigration {
    let mut plan = FirewallMigration { destination: new_exe.into(), ..Default::default() };
    if norm_path(old_exe) == norm_path(new_exe) || new_exe.is_empty() {
        return plan;
    }
    let in_off = |name: &str| off.iter().any(|o| o.eq_ignore_ascii_case(name));
    // Heal installs that already have a present disabled MSI companion (e.g. from an earlier
    // migration or manual disable) without ` (kept)` markers yet, so a later MSI upgrade cannot
    // re-open wide rules even if HKCU `DisabledMsiFirewallRules` is cleared. A merely missing
    // Domain companion (older MSI) is intentionally not in `heal_ports`.
    let mut heal_ports: Vec<(u16, &'static str)> = Vec::new();
    if old_exe.is_empty() {
        for r in rules {
            let Some((port, role)) = disabled_msi_standard(r, new_exe) else { continue };
            if self_narrowed(rules, new_exe, port, role) == 0 && !heal_ports.contains(&(port, role)) {
                heal_ports.push((port, role));
            }
        }
        // Also heal in one step when `off` disables a strict subset of a port's enabled MSI rules.
        for r in rules.iter().filter(|r| r.for_exe(new_exe) && msi_name(&r.name) && in_off(&r.name)) {
            let Some(port) = standard(r) else { continue };
            let role = if is_own_name(&r.name, REVERSE_RULE) { REVERSE_RULE } else { APP_RULE };
            let has_unmarked_enabled = rules.iter().any(|other| {
                other.for_exe(new_exe)
                    && msi_name(&other.name)
                    && !in_off(&other.name)
                    && standard(other) == Some(port)
                    && is_own_name(&other.name, role)
            });
            if has_unmarked_enabled && self_narrowed(rules, new_exe, port, role) == 0 && !heal_ports.contains(&(port, role)) {
                heal_ports.push((port, role));
            }
        }
    }
    for (i, r) in rules.iter().enumerate().filter(|(_, r)| r.for_exe(new_exe) && msi_name(&r.name)) {
        let Some(port) = standard(r) else { continue };
        let name = if is_own_name(&r.name, REVERSE_RULE) { REVERSE_RULE } else { APP_RULE };
        if narrowed(rules, old_exe, port, name) != 0
            || self_narrowed(rules, new_exe, port, name) != 0
            || heal_ports.contains(&(port, name))
            || in_off(&r.name)
        {
            plan.disable.push(i);
        }
    }
    // The installed Glide's own rules, as they are once those are off.
    let new: Vec<Rule> = rules
        .iter()
        .enumerate()
        .filter(|(_, r)| r.source == Source::Local && r.for_exe(new_exe) && r.prompt != Some(true))
        .map(|(i, r)| Rule { enabled: r.enabled && !plan.disable.contains(&i), ..r.clone() })
        .collect();
    let covered = |r: &Rule, port: u16| {
        let open = new.iter().filter(|n| n.enabled && n.inbound && n.allow && !limited(n) && n.admits_tcp(port)).fold(0, |all, n| all | n.profiles);
        r.profiles & !open == 0
    };
    let legacy = old_rules(rules, old_exe);
    let mut copies: Vec<Rule> = Vec::new();
    let mut dropped_standard: Vec<(usize, u16, &'static str)> = Vec::new();
    let copy_for = |r: &Rule| Rule { name: kept_name(&r.name), app: norm_path(new_exe), prompt: None, ..r.clone() };
    let same = |n: &Rule, c: &Rule| Rule { app: norm_path(&n.app), prompt: None, ..n.clone() } == *c;
    for (i, r) in rules.iter().enumerate() {
        if !(r.for_exe(old_exe) || legacy.contains(&i)) {
            continue;
        }
        if r.source == Source::Policy {
            plan.policy_notes.push(format!("Group Policy still names the old program. Ask your administrator to change {}.", describe_rule(r)));
            continue;
        }
        let std_covered = standard(r).filter(|&port| r.edge_traversal == 0 && (port == host_port || reverse == Some(port)) && covered(r, port));
        let goes = legacy.contains(&i) || r.prompt == Some(true) || std_covered.is_some();
        if !goes && !r.special.is_empty() {
            plan.policy_notes.push(format!(
                "Glide can’t copy {}. If you still need it, add the same rule for {new_exe} in Windows Firewall, then delete the old one.",
                describe_rule(r)
            ));
            continue;
        }
        if !goes && r.enabled && r.inbound && r.allow && rules.iter().any(|b| b.for_exe(old_exe) && stuck_block(b) && overlap(r, b)) {
            plan.policy_notes.push(format!(
                "Glide leaves {} as it is, because a rule that blocks some of it can’t be copied. If you still need it, add both for {new_exe} in Windows Firewall, then delete the old ones.",
                describe_rule(r)
            ));
            continue;
        }
        plan.remove.push(i);
        if goes {
            if let Some(port) = std_covered {
                let role = if is_own_name(&r.name, REVERSE_RULE) { REVERSE_RULE } else { APP_RULE };
                dropped_standard.push((i, port, role));
            }
            continue;
        }
        // Always carry under the non-MSI ` (kept)` name (never deduplicated against a disabled
        // MSI-named rule on `new_exe`), so even an explicitly disabled standard rule with no other
        // rules leaves an admin-protected narrowing marker that survives MSI upgrades.
        let kept = copy_for(r);
        if !new.iter().any(|n| same(n, &kept)) && !copies.contains(&kept) {
            copies.push(kept);
            plan.carry.push(i);
        }
    }
    // If `old_exe` had an unrestricted standard rule on a port alongside another carried rule for
    // the same role (e.g. both 7421 and custom 7500), also carry the standard rule as ` (kept)`
    // when dropping it would leave `self_narrowed` non-zero on the next pass.
    if !copies.is_empty() && !dropped_standard.is_empty() {
        let mut projected: Vec<Rule> = rules
            .iter()
            .enumerate()
            .filter(|(_, r)| r.for_exe(new_exe))
            .map(|(i, r)| Rule { enabled: r.enabled && !plan.disable.contains(&i), ..r.clone() })
            .collect();
        projected.extend(copies.iter().cloned());
        for (i, port, role) in dropped_standard {
            if self_narrowed(&projected, new_exe, port, role) != 0 {
                let kept = copy_for(&rules[i]);
                if !new.iter().any(|n| same(n, &kept)) && !copies.contains(&kept) {
                    projected.push(kept.clone());
                    copies.push(kept);
                    plan.carry.push(i);
                }
            }
        }
    }
    // Stamp ` (kept)` markers for healed ports (`heal_ports`) while the disabled MSI companion is
    // still present on disk: carry any enabled MSI rules not in `off` (e.g. Private-only), or one
    // already-disabled MSI rule when all rules for that port are disabled.
    for (port, role) in heal_ports {
        let enabled_keep: Vec<usize> = rules
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                r.for_exe(new_exe)
                    && msi_name(&r.name)
                    && !in_off(&r.name)
                    && standard(r) == Some(port)
                    && is_own_name(&r.name, role)
            })
            .map(|(i, _)| i)
            .collect();
        let sources: Vec<usize> = if !enabled_keep.is_empty() {
            enabled_keep
        } else {
            rules
                .iter()
                .enumerate()
                .find(|(_, r)| disabled_msi_standard(r, new_exe) == Some((port, role)))
                .map(|(i, _)| i)
                .into_iter()
                .collect()
        };
        for i in sources {
            let kept = copy_for(&rules[i]);
            if !new.iter().any(|n| same(n, &kept)) && !copies.contains(&kept) {
                copies.push(kept);
                plan.carry.push(i);
            }
        }
    }
    // Blocks before allows, so nothing is open in between.
    plan.carry.sort_by_key(|&i| rules[i].allow);
    plan
}

/// The name of the copy of `r` (`FirewallMigration::carry`).
pub fn carried_name(r: &Rule) -> String {
    kept_name(&r.name)
}

/// The names of the MSI's rules that are off once `plan` is done: to be remembered, and given to
/// `migrate_plan` from then on.
pub fn turned_off(plan: &FirewallMigration, rules: &[Rule], before: &[String]) -> Vec<String> {
    let mut names = before.to_vec();
    for r in plan.disable.iter().map(|&i| &rules[i]) {
        if !names.iter().any(|n| n.eq_ignore_ascii_case(&r.name)) {
            names.push(r.name.clone());
        }
    }
    names
}

/// Every change of `plan` in words, for the user to read before any of it is done.
pub fn describe_migration(plan: &FirewallMigration, rules: &[Rule]) -> Vec<String> {
    let mut lines = Vec::new();
    for &i in &plan.disable {
        lines.push(format!("Turn off {}", describe_rule(&rules[i])));
    }
    for &i in &plan.carry {
        let (old, name) = (&rules[i].name, carried_name(&rules[i]));
        let renamed = if *old == name { String::new() } else { format!(" as “{name}”") };
        lines.push(format!("Copy {} to {}{renamed}", describe_rule(&rules[i]), plan.destination));
    }
    for &i in &plan.remove {
        lines.push(format!("Remove {}", describe_rule(&rules[i])));
    }
    lines.extend(plan.policy_notes.iter().cloned());
    lines
}

/// Compare the underlying properties too. Two distinct rules can have identical
/// descriptions, and a retained rule can affect which changes are safe.
pub fn same_snapshot(before: &[Rule], after: &[Rule]) -> bool {
    if before.len() != after.len() {
        return false;
    }
    let mut remaining: Vec<_> = before.iter().collect();
    for rule in after {
        let Some(i) = remaining.iter().position(|&r| r == rule) else { return false };
        remaining.swap_remove(i);
    }
    true
}

/// The same changes, in whatever order Windows listed the rules: what the user agreed to is what
/// will be done.
pub fn same_changes(a: &[String], b: &[String]) -> bool {
    let sorted = |lines: &[String]| {
        let mut v = lines.to_vec();
        v.sort();
        v
    };
    sorted(a) == sorted(b)
}

/// How Repair ended (`win::firewall::repair`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Repaired {
    Done,
    /// Done, but a custom, policy or Public block (or block-all) that Repair won't change remains.
    Refused,
    /// Windows Firewall couldn't read or change a rule.
    Failed,
}

/// The log lines for one firewall check of Glide.exe (`when`: "before Repair", "after Repair"):
/// what This computer shows (`summary`), then each rule it was decided from.
pub fn check_log(when: &str, result: &Result<(AppCheck, Vec<Rule>), String>, reverse_port: u16) -> Vec<String> {
    match result {
        Err(e) => vec![format!("firewall check {when}: can't read Windows Firewall: {e}")],
        Ok((check, rules)) => {
            let mut v = vec![format!("firewall check {when}: {}", check.summary(reverse_port))];
            if rules.is_empty() {
                v.push(format!("firewall check {when}: no rules for Glide"));
            }
            v.extend(rules.iter().map(|r| format!("firewall check {when}: found {}", describe_rule(r))));
            v
        }
    }
}

/// The repair's last log line.
pub fn repair_result(plan: &AppRepair, failed: usize) -> String {
    let what = format!("{} removed, {} disabled, {} added", plan.remove.len(), plan.disable.len(), plan.add.len());
    if failed > 0 {
        format!("Windows Firewall repair: FAILED ({failed} change(s) failed; {what})")
    } else if plan.refused {
        format!("Windows Firewall repair: done, but a block it won't change remains ({what})")
    } else if plan.remove.is_empty() && plan.disable.is_empty() && plan.add.is_empty() {
        "Windows Firewall repair: done (nothing to change)".to_string()
    } else {
        format!("Windows Firewall repair: done ({what})")
    }
}

/// Local rules for the programs Glide.exe replaced, in `glide_exe`'s folder (another copy of
/// Glide elsewhere keeps its rules).
pub fn old_rules(rules: &[Rule], glide_exe: &str) -> Vec<usize> {
    let exe = norm_path(glide_exe);
    let Some(cut) = exe.rfind('\\') else { return Vec::new() };
    let dir = &exe[..=cut];
    rules
        .iter()
        .enumerate()
        .filter(|(_, r)| r.source == Source::Local && !r.app.is_empty())
        .filter(|(_, r)| {
            let app = norm_path(&r.app);
            app.strip_prefix(dir).is_some_and(|name| OLD_EXES.iter().any(|old| name.eq_ignore_ascii_case(old)))
        })
        .map(|(i, _)| i)
        .collect()
}

/// The This computer window's firewall check of Glide.exe: the host agent's port, reverse connect's
/// port when a saved computer uses it, and the old programs' leftover rules.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AppCheck {
    pub host: HostCheck,
    pub reverse: Option<HostCheck>,
    /// Rules for glide-host.exe / glide-client.exe in the install folder.
    pub old: usize,
    /// Glide's own rules are there (`has_own_rule`: "Glide", and "Glide (reverse connect)" when
    /// `reverse` was checked), or narrowed/migrated rules intentionally replace them. Without them
    /// only a Windows prompt rule may be letting Glide in, which Repair replaces with Glide's own.
    pub own: bool,
    /// Glide runs from the Microsoft Store package: its manifest's rule lets Glide in
    /// (`apply_packaged_manifest`), and there is no Repair (Windows owns a package's rules).
    pub packaged: bool,
    /// Narrowed or migrated rules apply to the host role, so Repair will not add a wide Allow rule
    /// for it (Repair may still disable Windows prompt blocks or remove old-program rules).
    pub host_narrowed: bool,
    /// Narrowed or migrated rules apply to the reverse-connect role, so Repair will not add a wide
    /// Allow rule for it.
    pub reverse_narrowed: bool,
}

/// Read-only check of Glide.exe's firewall rules (`win::firewall::app_check_rules`).
pub fn app_check(rules: &[Rule], exe: &str, port: u16, reverse: Option<u16>, public: bool, blocks_all: bool) -> AppCheck {
    let host_narrowed = has_kept_or_narrowed(rules, exe, port, APP_RULE);
    let reverse_narrowed = reverse.is_some_and(|r| has_kept_or_narrowed(rules, exe, r, REVERSE_RULE));
    AppCheck {
        host: host_check(rules, exe, port, public, blocks_all),
        reverse: reverse.map(|r| host_check(rules, exe, r, public, blocks_all)),
        old: old_rules(rules, exe).len(),
        own: has_own_rule(rules, exe, port, APP_RULE) && reverse.is_none_or(|r| has_own_rule(rules, exe, r, REVERSE_RULE)),
        packaged: false,
        host_narrowed,
        reverse_narrowed,
    }
}

impl AppCheck {
    fn role_can_repair(c: HostCheck, narrowed: bool) -> bool {
        if narrowed {
            // Never widen a narrowed rule set by adding a wide Allow rule; only Windows prompt
            // blocks can still be disabled.
            !c.custom && !c.blocks_all && c.rules.block > 0
        } else {
            c.can_repair()
        }
    }

    pub fn ok(self) -> bool {
        self.host.rules.ok() && self.reverse.is_none_or(|r| r.rules.ok())
    }

    pub fn can_repair(self) -> bool {
        if self.packaged {
            return false;
        }
        Self::role_can_repair(self.host, self.host_narrowed)
            || self.reverse.is_some_and(|r| Self::role_can_repair(r, self.reverse_narrowed))
            || ((self.old > 0 || !self.own) && !self.host.blocks_all)
    }

    /// `reverse_port`: the viewer's listen port (7420).
    pub fn summary(self, reverse_port: u16) -> String {
        if self.packaged {
            return self.packaged_summary(reverse_port);
        }
        let mut s = if self.host_narrowed && !self.host.blocks_all && !self.host.custom && self.host.rules.block == 0 && self.host.rules.allow == 0 {
            let base = "Custom Windows Firewall rules apply to Glide. Review or change them in Windows Security → Firewall & network protection.";
            if self.host.rules.public {
                format!("{base} This PC is on a Public network now, which Glide’s rule leaves out. If you trust this network, set it to Private in Windows Settings → Network & internet.")
            } else {
                base.into()
            }
        } else {
            self.host.summary().replace("Glide Host", "Glide").replace("this host", "Glide")
        };
        if let Some(r) = self.reverse.filter(|r| !r.rules.ok()) {
            s.push_str(&format!(
                " Reverse connect (TCP {reverse_port}) isn't allowed yet{}",
                if Self::role_can_repair(r, self.reverse_narrowed) { ": Repair adds it." } else { "." }
            ));
        }
        if !self.own && self.ok() && !self.host.blocks_all {
            s.push_str(" Some of Glide’s access comes only from a rule added by a Windows Firewall prompt, and that can change: Repair adds Glide’s own rule.");
        }
        if self.old > 0 && self.ok() {
            s.push_str(" Repair also removes the old Glide Viewer and Glide Host rules.");
        }
        s
    }

    /// `summary` in the package: what to do in Windows Security, never Repair.
    fn packaged_summary(self, reverse_port: u16) -> String {
        let mut s = if self.host.blocks_all {
            self.host.summary_status().to_string()
        } else if self.host.rules.block > 0 {
            "Windows Firewall blocks Glide. Allow Glide in Windows Security → Firewall & network protection (or ask your administrator).".to_string()
        } else if self.host.rules.allow == 0 {
            "No matching Private network rule for this custom port. Add an inbound TCP allow rule in Windows Security → Firewall & network protection.".to_string()
        } else {
            format!("Windows Firewall is configured by the Microsoft Store package (TCP {} on Private and Domain networks).", crate::packaged::MANIFEST_HOST_PORT)
        };
        if self.host.rules.public {
            s.push_str(" A Public network is active. The Store rule excludes Public networks.");
        }
        if self.reverse.is_some_and(|r| !r.rules.ok()) {
            s.push_str(&format!(" Reverse connect (TCP {reverse_port}) isn't allowed yet: allow it in Windows Security if the other computer connects to this PC."));
        }
        s
    }
}

/// The check in the Microsoft Store package. The manifest's rule (TCP
/// [`crate::packaged::MANIFEST_HOST_PORT`], Private and Domain networks) is Glide's own rule
/// there, whether or not the check could see it, and is added and removed with the package: there
/// are no old programs' rules to tidy and no Repair. Another port has no rule from the package.
pub fn apply_packaged_manifest(mut check: AppCheck, host_port: u16) -> AppCheck {
    check.packaged = true;
    check.old = 0;
    check.own = true;
    check.host_narrowed = false;
    check.reverse_narrowed = false;
    if host_port == crate::packaged::MANIFEST_HOST_PORT {
        check.host.rules.allow = check.host.rules.allow.max(1);
    }
    check
}

/// What the app says about Windows Firewall without being asked (a notification and a line in This
/// computer): after it starts while "Allow this computer to be controlled" is on (the first start
/// after an update from 0.7 included) or reverse connect is used, and when the switch is turned
/// on. None: nothing to say (the Mac can get in, as far as the firewall goes).
///
/// `allow`: the switch; the host agent's `port` matters only while it is on. `reverse`: the
/// viewer's listen port while reverse connect is used (`check.reverse` was checked for it).
pub fn app_alert(check: AppCheck, allow: bool, port: u16, reverse: Option<u16>) -> Option<String> {
    let host = allow && !check.host.rules.ok();
    let reverse = check.reverse.filter(|r| !r.rules.ok()).and(reverse);
    let mut ports: Vec<String> = Vec::new();
    if host {
        ports.push(format!("TCP {port}"));
    }
    if let Some(r) = reverse {
        ports.push(format!("TCP {r} (reverse connect)"));
    }
    if ports.is_empty() {
        return None;
    }
    let fix = if check.host.blocks_all {
        "Windows Firewall blocks all incoming connections on this network: turn that off in Windows Security → Firewall & network protection."
    } else if check.packaged {
        // The Store package has no Repair.
        if check.host.custom || check.reverse.is_some_and(|r| r.custom) {
            "A custom or managed firewall rule blocks it: ask your administrator."
        } else {
            "Allow it in Windows Security → Firewall & network protection."
        }
    } else if check.can_repair() {
        "Open Glide → This computer and choose Repair."
    } else if (check.host_narrowed && host && check.host.rules.block == 0)
        || (check.reverse_narrowed && reverse.is_some() && check.reverse.is_some_and(|r| r.rules.block == 0))
    {
        "Custom Windows Firewall rules apply: review them in Windows Security → Firewall & network protection."
    } else {
        "A custom or managed firewall rule blocks it: ask your administrator."
    };
    Some(format!("Windows Firewall doesn't let other computers reach Glide on {}. {fix}", ports.join(" and ")))
}

/// The viewer's check: enabled inbound local rules for `exe`. Allow rules count when they apply on
/// a Private or Domain network and admit TCP `port`; every Block rule counts (Block wins).
pub fn viewer_check(rules: &[Rule], exe: &str, port: u16, public: bool) -> FirewallStatus {
    let mine = rules.iter().filter(|r| r.source == Source::Local && r.enabled && r.inbound && r.for_exe(exe));
    let (mut allow, mut block) = (0, 0);
    for r in mine {
        if !r.allow {
            block += 1;
        } else if r.profiles & (PROFILE_PRIVATE | PROFILE_DOMAIN) != 0 && r.admits_tcp(port) {
            allow += 1;
        }
    }
    FirewallStatus { allow, block, public }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = r"C:\O'Brien\Glide\glide-host.exe";
    const PORT: u16 = 7523;

    fn rule(name: &str, allow: bool, protocol: i32, ports: &str, profiles: u32, app: &str) -> Rule {
        Rule {
            name: name.into(),
            app: app.into(),
            enabled: true,
            inbound: true,
            allow,
            protocol,
            local_ports: ports.into(),
            remote_addresses: String::new(),
            local_addresses: String::new(),
            remote_ports: String::new(),
            interface_types: String::new(),
            interfaces: String::new(),
            edge_traversal: 0,
            special: String::new(),
            profiles,
            source: Source::Local,
            prompt: Some(false),
        }
    }

    fn prompt(r: Rule) -> Rule {
        Rule { prompt: Some(true), ..r }
    }

    const USER: &str = r"C:\Local\Glide\Glide.exe";

    fn msi_rules() -> Vec<Rule> {
        vec![
            rule(APP_RULE, true, PROTO_TCP, "7421", PROFILE_PRIVATE, GLIDE),
            rule(APP_DOMAIN_RULE, true, PROTO_TCP, "7421", PROFILE_DOMAIN, GLIDE),
            rule(REVERSE_RULE, true, PROTO_TCP, "7420", PROFILE_PRIVATE, GLIDE),
            rule(REVERSE_DOMAIN_RULE, true, PROTO_TCP, "7420", PROFILE_DOMAIN, GLIDE),
        ]
    }

    /// The rules once Windows did what `plan` says.
    fn moved(rules: &[Rule], plan: &FirewallMigration) -> Vec<Rule> {
        let mut out = rules.to_vec();
        for &i in &plan.disable {
            out[i].enabled = false;
        }
        let copies: Vec<Rule> = plan.carry.iter().map(|&i| Rule { name: carried_name(&rules[i]), app: plan.destination.clone(), prompt: None, ..rules[i].clone() }).collect();
        for (i, r) in out.iter_mut().enumerate() {
            if plan.remove.contains(&i) {
                r.app = String::new();
            }
        }
        out.retain(|r| !r.app.is_empty());
        out.extend(copies);
        out
    }

    /// Plans the move, and that nothing is left to do after it, nor anything else after a stop halfway.
    fn plan_move(rules: &[Rule]) -> FirewallMigration {
        let plan = migrate_plan(rules, USER, GLIDE, 7421, Some(7420));
        assert!(!migrate_plan(&moved(rules, &plan), USER, GLIDE, 7421, Some(7420)).changes(), "{plan:?}");
        // Stopped before anything was removed: the copies aren't made twice.
        let halfway = moved(rules, &FirewallMigration { remove: Vec::new(), ..migrate_plan(rules, USER, GLIDE, 7421, Some(7420)) });
        let rest = migrate_plan(&halfway, USER, GLIDE, 7421, Some(7420));
        assert!(rest.carry.is_empty() && rest.disable.is_empty(), "{rest:?}");
        assert_eq!(rest.remove, plan.remove);
        plan
    }

    /// Who gets in to the installed Glide on `port`, without limits.
    fn open(rules: &[Rule], port: u16) -> u32 {
        let on = |allow: bool| rules.iter().filter(|r| r.for_exe(GLIDE) && r.enabled && r.inbound && r.allow == allow && !limited(r) && r.admits_tcp(port)).fold(0, |p, r| p | r.profiles);
        on(true) & !on(false)
    }

    #[test]
    fn migration_replaces_standard_rules() {
        let mut r = msi_rules();
        r.push(rule(APP_RULE, true, PROTO_TCP, "7421", LAN, USER));
        r.push(rule(REVERSE_RULE, true, PROTO_TCP, "7420", LAN, USER));
        assert!(!has_narrowed_rules(&r, USER, 7421, Some(7420)));
        let p = plan_move(&r);
        assert_eq!((p.disable.len(), p.carry.len()), (0, 0));
        assert_eq!(p.remove, [4, 5]);
        assert!(p.changes() && p.policy_notes.is_empty());
        // Nothing to compare with: the MSI's rules stay as they are.
        assert!(!migrate_plan(&msi_rules(), USER, GLIDE, 7421, Some(7420)).changes());
        assert!(!has_narrowed_rules(&msi_rules(), USER, 7421, Some(7420)));
    }

    #[test]
    fn migration_profiles_are_a_union_per_port() {
        let mut r = msi_rules();
        r.push(rule(APP_RULE, true, PROTO_TCP, "7421", PROFILE_PRIVATE, USER));
        r.push(rule(REVERSE_DOMAIN_RULE, true, PROTO_TCP, "7420", PROFILE_DOMAIN, USER));
        assert!(has_narrowed_rules(&r, USER, 7421, None));
        let p = plan_move(&r);
        assert_eq!(p.disable, [0, 1, 2, 3]);
        assert_eq!(p.carry, [4, 5]);
        assert_eq!(p.remove, [4, 5]);
        let after = moved(&r, &p);
        assert_eq!((open(&after, 7421), open(&after, 7420)), (PROFILE_PRIVATE, PROFILE_DOMAIN));

        r.push(rule(APP_DOMAIN_RULE, true, PROTO_TCP, "7421", PROFILE_DOMAIN, USER));
        assert!(!has_narrowed_rules(&r, USER, 7421, None));
        assert!(has_narrowed_rules(&r, USER, 7421, Some(7420)));
        // 7421 is full LAN (Private+Domain union), so MSI 7421 rules stay on; 7420 is Domain-only,
        // so both MSI 7420 rules go off and the Domain rule is carried as ` (kept)`.
        let p = plan_move(&r);
        assert_eq!(p.disable, [2, 3]);
        assert_eq!(p.carry, [5]);
        assert_eq!(p.remove, [4, 5, 6]);
        let after = moved(&r, &p);
        assert_eq!((open(&after, 7421), open(&after, 7420)), (LAN, PROFILE_DOMAIN));

        // One that was off: 7421 is Private-only again, so all 4 MSI rules go off and the
        // narrowed rules (including the disabled Domain rule) are carried as ` (kept)`.
        r[6].enabled = false;
        let p = plan_move(&r);
        assert_eq!(p.disable, [0, 1, 2, 3]);
        assert_eq!(p.carry, [4, 5, 6]);
        assert_eq!(p.remove, [4, 5, 6]);
        let after = moved(&r, &p);
        assert_eq!((open(&after, 7421), open(&after, 7420)), (PROFILE_PRIVATE, PROFILE_DOMAIN));
    }

    #[test]
    fn migration_never_loses_a_port_the_msi_doesnt_open() {
        // Without REVERSECONNECT=1 the MSI has no rule for 7420, and with DISABLELANMODE=1 none at all.
        for msi in [&msi_rules()[..2], &[]] {
            let mut r = msi.to_vec();
            r.push(rule(REVERSE_RULE, true, PROTO_TCP, "7420", LAN, USER));
            let p = plan_move(&r);
            assert_eq!(p.carry, [msi.len()]);
            let after = moved(&r, &p);
            assert_eq!(open(&after, 7420), LAN);
            assert!(has_own_rule(&after, GLIDE, 7420, REVERSE_RULE), "or Repair would add another");
        }
        // Glide listens on a port the user chose, and only that one was open.
        let mut r = msi_rules();
        r.push(rule(APP_RULE, true, PROTO_TCP, "7500", LAN, USER));
        assert!(has_narrowed_rules(&r, USER, 7421, None));
        let p = plan_move(&r);
        assert_eq!((p.disable.clone(), p.carry.clone()), (vec![0, 1], vec![4]));
        let after = moved(&r, &p);
        assert_eq!((open(&after, 7500), open(&after, 7421)), (LAN, 0));
        assert!(has_own_rule(&after, GLIDE, 7500, APP_RULE));
    }

    #[test]
    fn migration_does_not_discard_custom_ports_covered_by_another_rule() {
        let r = [
            rule("other", true, PROTO_TCP, "7000-8000", LAN, GLIDE),
            rule(APP_RULE, true, PROTO_TCP, "7500", LAN, USER),
            rule(REVERSE_RULE, true, PROTO_TCP, "7420", LAN, USER),
        ];
        assert_eq!(migrate_plan(&r, USER, GLIDE, 7421, None).carry, [1, 2]);
        assert!(migrate_plan(&r, USER, GLIDE, 7500, Some(7420)).carry.is_empty());
    }

    #[test]
    fn edge_traversal_is_part_of_the_review_and_of_equivalence() {
        let mut r = msi_rules();
        r.push(Rule { edge_traversal: 1, ..rule(APP_RULE, true, PROTO_TCP, "7421", LAN, USER) });
        r.push(rule(&kept_name(APP_RULE), true, PROTO_TCP, "7421", LAN, GLIDE));
        let p = plan_move(&r);
        assert_eq!(p.carry, [4]);
        assert!(describe_migration(&p, &r)[0].contains("edge traversal mode 1"));
    }

    #[test]
    fn msi_rules_with_edge_traversal_still_disable_and_heal() {
        // An administrator-edited MSI rule with edge traversal enabled must still be disabled
        // during a narrowed migration.
        let mut r = msi_rules();
        r[0].edge_traversal = 1;
        r[1].edge_traversal = 1;
        r.push(Rule { remote_addresses: "10.0.0.1".into(), ..rule(APP_RULE, true, PROTO_TCP, "7421", LAN, USER) });
        let p = plan_move(&r);
        assert_eq!(p.disable, [0, 1]);
        assert_eq!(p.carry, [4]);

        // `off` naming an edge-traversal-enabled MSI rule still disables and heals the port.
        let mut r = msi_rules();
        r[1].edge_traversal = 1;
        let p = migrate_with_history(&r, "", GLIDE, 7421, Some(7420), &[APP_DOMAIN_RULE.into()]);
        assert_eq!(p.disable, [0, 1]);
        assert_eq!(p.carry, [0]);

        // A disabled MSI companion with edge traversal enabled still heals on the empty-path check.
        let mut r = msi_rules();
        r[1].enabled = false;
        r[1].edge_traversal = 1;
        let p = migrate_plan(&r, "", GLIDE, 7421, Some(7420));
        assert_eq!(p.disable, [0]);
        assert_eq!(p.carry, [0]);
    }

    #[test]
    fn migration_blocks_and_exceptions() {
        let standard = rule(APP_RULE, true, PROTO_TCP, "7421", LAN, USER);
        let with = |extra: Rule| {
            let mut r = msi_rules()[..2].to_vec();
            r.extend([standard.clone(), extra]);
            r
        };
        // Everything blocked on Private networks. Both MSI rules go off; the Block and Allow rules are carried.
        let r = with(rule("no", false, PROTO_TCP, "7421", PROFILE_PRIVATE, USER));
        let p = plan_move(&r);
        assert_eq!((p.disable.clone(), p.carry.clone()), (vec![0, 1], vec![3, 2]));
        assert_eq!(open(&moved(&r, &p), 7421), PROFILE_DOMAIN);
        // An exception beside a plain Allow rule: everybody else still gets in.
        let r = with(Rule { remote_addresses: "10.0.0.9".into(), ..rule("not him", false, PROTO_TCP, "7421", LAN, USER) });
        assert!(has_narrowed_rules(&r, USER, 7421, None));
        let p = plan_move(&r);
        assert_eq!(p.disable, [0, 1]);
        assert_eq!(p.carry, [3, 2]);
        let after = moved(&r, &p);
        assert_eq!(open(&after, 7421), LAN);
        assert!(!migrate_plan(&after, "", GLIDE, 7421, None).changes());
        // One that is off changes nothing for the others.
        let r = with(Rule { enabled: false, ..rule("maybe", false, PROTO_TCP, "7421", LAN, USER) });
        let p = plan_move(&r);
        assert!(p.disable.is_empty());
        assert_eq!(p.carry, [3]);
        // The same without the plain Allow rule: nobody got in before.
        let mut r = r;
        r.remove(2);
        let p = plan_move(&r);
        assert_eq!((p.disable.clone(), p.carry.clone()), (vec![0, 1], vec![2]));
        assert_eq!(open(&moved(&r, &p), 7421), 0);
    }

    #[test]
    fn migration_carries_every_limit_and_never_repeats_a_copy() {
        let mut r = msi_rules();
        let mut scoped = parse_rule_string(
            "v2.30|Action=Allow|Active=TRUE|Dir=In|Protocol=6|Profile=Private|Profile=Domain|LPort=7421|RA4=10.0.0.1|RA6=::1|LA4=10.0.0.2|LA6=::2|RPort=10|RPort=20|IFType=Lan|IFType=Wireless|IF=Ethernet 2|",
            Source::Local,
        )
        .unwrap();
        scoped.app = USER.into();
        scoped.name = APP_RULE.into();
        assert!(scoped.special.is_empty());
        r.push(scoped.clone());
        let p = plan_move(&r);
        assert_eq!(p.disable, [0, 1]);
        assert_eq!(p.carry, [4]);
        let lines = describe_migration(&p, &r);
        assert_eq!(lines.len(), 4);
        for limit in ["10.0.0.1,::1", "10.0.0.2,::2", "10,20", "Lan,Wireless", "network adapters Ethernet 2", GLIDE, "as “Glide (kept)”"] {
            assert!(lines[2].contains(limit), "{lines:?}");
        }
        // The MSI's upgrade and uninstall look for their own names: the copy has another one, and still
        // counts as Glide's own rule, so Repair doesn't add a wider one next to it.
        let after = moved(&r, &p);
        let copy = after.last().unwrap();
        assert_eq!(copy.name, "Glide (kept)");
        assert!(has_own_rule(&after, GLIDE, 7421, APP_RULE));
        assert!(app_repair(&after, GLIDE, 7421, None, false).remove.is_empty());
        assert!(app_repair(&after, GLIDE, 7421, None, false).add.is_empty());
        assert_eq!(kept_name("My rule"), "My rule");
        // Listed twice, copied once, whatever the program's path looks like.
        r.push(Rule { app: USER.to_uppercase(), ..scoped });
        let p = plan_move(&r);
        assert_eq!((p.carry.clone(), p.remove.clone()), (vec![4], vec![4, 5]));
    }

    #[test]
    fn migration_preserves_widening_blocks_and_unrelated_paths() {
        let mut r = msi_rules();
        r.extend([
            rule(APP_RULE, true, PROTO_ANY, "*", PROFILE_ALL, USER),
            rule("other port", true, PROTO_TCP, "80", LAN, USER),
            rule("deny", false, PROTO_TCP, "7400-7500", PROFILE_PRIVATE, USER),
            Rule { inbound: false, ..rule("out", false, 17, "*", LAN, USER) },
            prompt(rule(APP_RULE, false, PROTO_TCP, "*", LAN, USER)),
            rule(HOST_RULE, true, PROTO_TCP, "7421", LAN, r"C:\Local\Glide\glide-host.exe"),
            rule(VIEWER_RULE, true, PROTO_TCP, "7420", LAN, r"C:\Other\glide-client.exe"),
            rule(crate::usb::fwrule::RULE_NAME, false, PROTO_ANY, "*", PROFILE_ALL, r"C:\Program Files\usbipd-win\usbipd.exe"),
            Rule { source: Source::Policy, ..rule("managed", true, PROTO_TCP, "7421", LAN, USER) },
        ]);
        let p = plan_move(&r);
        assert_eq!(p.disable, [0, 1, 2, 3]);
        assert_eq!(p.remove, [4, 5, 6, 7, 8, 9]);
        assert_eq!(p.carry, [6, 7, 4, 5]);
        assert_eq!(p.policy_notes.len(), 1);
        assert!(p.policy_notes[0].contains("managed"));
        assert!(describe_migration(&migrate_plan(&r, USER, USER, 7421, Some(7420)), &r).is_empty());
        assert!(describe_migration(&migrate_plan(&r, "", GLIDE, 7421, Some(7420)), &r).is_empty());
        assert!(!has_narrowed_rules(&r[..6], USER, 7421, None));
        // Only Group Policy's rule is left: something to say, nothing to do.
        let p = migrate_plan(&moved(&r, &p), USER, GLIDE, 7421, Some(7420));
        assert!(!p.changes() && p.policy_notes.len() == 1);
    }

    #[test]
    fn migration_leaves_what_it_cant_copy() {
        let mut r = msi_rules()[..2].to_vec();
        r.push(Rule { special: "certain users".into(), ..rule(APP_RULE, true, PROTO_TCP, "7421", LAN, USER) });
        // Not a standard rule, whatever its name: the MSI's would let in people it doesn't.
        assert!(has_narrowed_rules(&r, USER, 7421, None));
        let p = plan_move(&r);
        assert_eq!(p.disable, [0, 1]);
        assert!(p.carry.is_empty() && p.remove.is_empty());
        assert!(p.policy_notes[0].contains("certain users") && p.policy_notes[0].contains(GLIDE), "{:?}", p.policy_notes);
        // One that just goes has nothing to copy.
        r[2].prompt = Some(true);
        let p = plan_move(&r);
        assert!(p.policy_notes.is_empty() && p.disable.is_empty());
        assert_eq!(p.remove, [2]);
    }

    #[test]
    fn migration_never_drops_a_block_it_cant_copy() {
        let block = |r: Rule| Rule { allow: false, name: "no".into(), profiles: PROFILE_PRIVATE, ..r };
        let allow = rule(APP_RULE, true, PROTO_TCP, "7421", LAN, USER);
        for stuck in [
            block(Rule { special: "certain users".into(), ..allow.clone() }),
            block(Rule { source: Source::Policy, ..allow.clone() }),
            block(Rule { source: Source::Policy, remote_addresses: "10.0.0.9".into(), protocol: PROTO_ANY, local_ports: "*".into(), ..allow.clone() }),
        ] {
            let mut r = msi_rules()[..2].to_vec();
            r.extend([allow.clone(), stuck, rule("web", true, PROTO_TCP, "80", LAN, USER)]);
            assert!(has_narrowed_rules(&r, USER, 7421, None));
            let p = plan_move(&r);
            assert_eq!(p.disable, [0, 1]);
            // Neither the MSI's rules nor a copy opens what was blocked, and the old rules wait for the user.
            assert_eq!(open(&moved(&r, &p), 7421), 0);
            assert!(!p.remove.contains(&2) && !p.remove.contains(&3) && !p.carry.contains(&2), "{p:?}");
            assert!(p.policy_notes.iter().any(|n| n.contains("add both") && n.contains("“Glide”")), "{:?}", p.policy_notes);
            // What the block doesn't touch still moves.
            assert_eq!(p.carry.contains(&4), r[3].local_ports != "*", "{p:?}");
        }
        assert!(ports_overlap("7421", "7400-7500") && ports_overlap("80, 7421", "7421") && ports_overlap("*", "80") && ports_overlap("RPC", "80"));
        assert!(!ports_overlap("7421", "80,7422-7430"));
    }

    #[test]
    fn migration_after_an_upgrade_turns_its_rules_off_again() {
        let mut r = msi_rules()[..2].to_vec();
        r.push(rule(APP_RULE, true, PROTO_TCP, "7421", PROFILE_PRIVATE, USER));
        let p = plan_move(&r);
        let off = turned_off(&p, &r, &[]);
        assert_eq!(off, [APP_RULE, APP_DOMAIN_RULE]);
        let mut after = moved(&r, &p);
        assert!(!migrate_with_history(&after, "", GLIDE, 7421, Some(7420), &off).changes());
        assert!(!migrate_plan(&after, "", GLIDE, 7421, Some(7420)).changes());
        // The upgrade adds its rules anew: even with empty `off` (wiped HKCU), `Glide (kept)` on
        // `GLIDE` itself makes `migrate_plan` turn both MSI rules off again.
        after.retain(|r| !msi_name(&r.name));
        after.extend(msi_rules());
        let p_no_hkcu = migrate_plan(&after, "", GLIDE, 7421, Some(7420));
        assert_eq!(p_no_hkcu.disable.iter().map(|&i| after[i].name.as_str()).collect::<Vec<_>>(), [APP_RULE, APP_DOMAIN_RULE]);
        assert!(p_no_hkcu.carry.is_empty() && p_no_hkcu.remove.is_empty() && p_no_hkcu.policy_notes.is_empty());
        assert!(!migrate_plan(&moved(&after, &p_no_hkcu), "", GLIDE, 7421, Some(7420)).changes());

        let p = migrate_with_history(&after, "", GLIDE, 7421, Some(7420), &off);
        assert_eq!(p.disable, p_no_hkcu.disable);
        assert_eq!(turned_off(&p, &after, &off), off);
        // Case-insensitive match of previously disabled MSI rule names when no ` (kept)` rule is
        // present yet: heals the narrowed port into a ` (kept)` marker and turns off all MSI rules
        // for that port so later upgrades stay closed even without HKCU.
        let plain = msi_rules();
        let lower = vec![APP_DOMAIN_RULE.to_lowercase()];
        let p_ci = migrate_with_history(&plain, "", GLIDE, 7421, Some(7420), &lower);
        assert_eq!(p_ci.disable.iter().map(|&i| plain[i].name.as_str()).collect::<Vec<_>>(), [APP_RULE, APP_DOMAIN_RULE]);
        assert_eq!(p_ci.carry.iter().map(|&i| plain[i].name.as_str()).collect::<Vec<_>>(), [APP_RULE]);
        let healed_ci = moved(&plain, &p_ci);
        assert_eq!((open(&healed_ci, 7421), open(&healed_ci, 7420)), (PROFILE_PRIVATE, LAN));
        assert!(!migrate_with_history(&healed_ci, "", GLIDE, 7421, Some(7420), &lower).changes());
        assert!(!migrate_plan(&healed_ci, "", GLIDE, 7421, Some(7420)).changes());
        assert!(!migrate_plan(&plain, "", GLIDE, 7421, Some(7420)).changes());
    }

    #[test]
    fn pre_kept_disabled_msi_companion_heals_into_kept_marker_and_survives_upgrade() {
        // 1. Prior Private-only state: Private MSI rule enabled, Domain MSI companion disabled, no
        // ` (kept)` copy, and HKCU `DisabledMsiFirewallRules` wiped (`off = []`).
        let mut legacy = msi_rules();
        legacy[1].enabled = false;
        let heal = migrate_plan(&legacy, "", GLIDE, 7421, Some(7420));
        assert_eq!(heal.disable, [0]);
        assert_eq!(heal.carry, [0]);
        assert!(heal.remove.is_empty());
        let healed = moved(&legacy, &heal);
        assert_eq!((open(&healed, 7421), open(&healed, 7420)), (PROFILE_PRIVATE, LAN));
        assert!(healed.iter().any(|x| x.for_exe(GLIDE) && x.name == "Glide (kept)" && x.profiles == PROFILE_PRIVATE && x.enabled));
        assert!(!migrate_plan(&healed, "", GLIDE, 7421, Some(7420)).changes());

        // Subsequent MSI upgrade re-enables all 4 MSI rules with empty HKCU: Domain stays closed.
        let mut upgraded = healed;
        upgraded.retain(|x| !msi_name(&x.name));
        upgraded.extend(msi_rules());
        let p2 = migrate_plan(&upgraded, "", GLIDE, 7421, Some(7420));
        assert_eq!(p2.disable.iter().map(|&i| upgraded[i].name.as_str()).collect::<Vec<_>>(), [APP_RULE, APP_DOMAIN_RULE]);
        assert_eq!((open(&moved(&upgraded, &p2), 7421), open(&moved(&upgraded, &p2), 7420)), (PROFILE_PRIVATE, LAN));

        // 2. Reverse-only disabled Domain companion heals only 7420, leaving 7421 wide.
        let mut rev = msi_rules();
        rev[3].enabled = false;
        let heal_rev = migrate_plan(&rev, "", GLIDE, 7421, Some(7420));
        assert_eq!((heal_rev.disable.clone(), heal_rev.carry.clone()), (vec![2], vec![2]));
        let healed_rev = moved(&rev, &heal_rev);
        assert_eq!((open(&healed_rev, 7421), open(&healed_rev, 7420)), (LAN, PROFILE_PRIVATE));
        assert!(!migrate_plan(&healed_rev, "", GLIDE, 7421, Some(7420)).changes());

        // 3. Both MSI rules for 7421 disabled with no ` (kept)` copy: stamps a disabled kept marker.
        let mut both_off = msi_rules();
        both_off[0].enabled = false;
        both_off[1].enabled = false;
        let heal_off = migrate_plan(&both_off, "", GLIDE, 7421, Some(7420));
        assert!(heal_off.disable.is_empty());
        assert_eq!(heal_off.carry, [0]);
        let healed_off = moved(&both_off, &heal_off);
        assert_eq!(open(&healed_off, 7421), 0);
        assert!(!migrate_plan(&healed_off, "", GLIDE, 7421, Some(7420)).changes());
        let mut upgraded_off = healed_off;
        upgraded_off.retain(|x| !msi_name(&x.name));
        upgraded_off.extend(msi_rules());
        let p3 = migrate_plan(&upgraded_off, "", GLIDE, 7421, Some(7420));
        assert_eq!(p3.disable.iter().map(|&i| upgraded_off[i].name.as_str()).collect::<Vec<_>>(), [APP_RULE, APP_DOMAIN_RULE]);
        assert_eq!(open(&moved(&upgraded_off, &p3), 7421), 0);

        // 4. Negative control: an older MSI with only enabled Private `Glide` and a merely MISSING
        // Domain companion is NOT treated as narrowing, and Repair can still restore Private+Domain.
        let older_msi = vec![msi_rules()[0].clone()];
        assert!(!migrate_plan(&older_msi, "", GLIDE, 7421, Some(7420)).changes());
        let check = super::app_check(&older_msi, GLIDE, 7421, None, false, false);
        assert!(!check.own && !check.host_narrowed && check.can_repair(), "{check:?}");
        assert_eq!(app_repair(&older_msi, GLIDE, 7421, None, false).add, [(APP_RULE, 7421)]);
    }

    #[test]
    fn private_only_migration_survives_repair_and_upgrade_without_hkcu() {
        let mut r = msi_rules();
        r.push(rule(APP_RULE, true, PROTO_TCP, "7421", PROFILE_PRIVATE, USER));
        let p = plan_move(&r);
        assert_eq!(p.disable, [0, 1]);
        assert_eq!(p.carry, [4]);
        let after = moved(&r, &p);
        assert_eq!(open(&after, 7421), PROFILE_PRIVATE);
        assert!(after.iter().any(|x| x.for_exe(GLIDE) && x.name == "Glide (kept)" && x.profiles == PROFILE_PRIVATE && x.enabled));

        let c = super::app_check(&after, GLIDE, 7421, None, false, false);
        assert!(c.own && c.ok() && c.host_narrowed && !c.can_repair(), "{c:?}");
        assert_eq!(app_repair(&after, GLIDE, 7421, None, false), AppRepair::default());

        // Repair still disables Windows prompt blocks and removes legacy exe rules without widening
        // or deleting the disabled MSI companions.
        let mut with_prompt = after.clone();
        with_prompt.push(prompt(rule("glide.exe", false, PROTO_TCP, "*", PROFILE_PRIVATE, GLIDE)));
        with_prompt.push(rule(HOST_RULE, true, PROTO_TCP, "7421", LAN, r"C:\Program Files\Glide\glide-host.exe"));
        let c_prompt = super::app_check(&with_prompt, GLIDE, 7421, None, false, false);
        assert!(c_prompt.own && c_prompt.can_repair(), "{c_prompt:?}");
        let rep = app_repair(&with_prompt, GLIDE, 7421, None, false);
        assert!(rep.add.is_empty(), "{rep:?}");
        assert_eq!(rep.disable, [after.len()]);
        assert_eq!(rep.remove, [after.len() + 1]);

        // MSI upgrade re-enables standard rules and HKCU `DisabledMsiFirewallRules` is wiped.
        let mut upgraded = after;
        upgraded.retain(|x| !msi_name(&x.name));
        upgraded.extend(msi_rules());
        let p2 = migrate_plan(&upgraded, "", GLIDE, 7421, Some(7420));
        assert_eq!(p2.disable.iter().map(|&i| upgraded[i].name.as_str()).collect::<Vec<_>>(), [APP_RULE, APP_DOMAIN_RULE]);
        assert_eq!(open(&moved(&upgraded, &p2), 7421), PROFILE_PRIVATE);
    }

    #[test]
    fn custom_port_migration_survives_repair_and_upgrade_without_hkcu() {
        let mut r = msi_rules();
        r.push(rule(APP_RULE, true, PROTO_TCP, "7500", LAN, USER));
        let p = plan_move(&r);
        assert_eq!((p.disable.clone(), p.carry.clone()), (vec![0, 1], vec![4]));
        let after = moved(&r, &p);
        assert_eq!((open(&after, 7500), open(&after, 7421)), (LAN, 0));

        // Checked against 7500 (active host port): ok and not repairable.
        let c7500 = super::app_check(&after, GLIDE, 7500, None, false, false);
        assert!(c7500.own && c7500.ok() && !c7500.can_repair(), "{c7500:?}");
        assert_eq!(app_repair(&after, GLIDE, 7500, None, false), AppRepair::default());

        // Checked against default 7421: Repair MUST NOT open 7421 or remove disabled MSI rules.
        let c7421 = super::app_check(&after, GLIDE, 7421, None, false, false);
        assert!(c7421.own && c7421.host_narrowed && !c7421.can_repair(), "{c7421:?}");
        assert!(!c7421.summary(7420).contains("Repair"), "{}", c7421.summary(7420));
        assert_eq!(app_repair(&after, GLIDE, 7421, None, false), AppRepair::default());

        // Post-MSI-upgrade with wiped HKCU: 7421 MSI rules are disabled again; 7420 stays untouched.
        let mut upgraded = after;
        upgraded.retain(|x| !msi_name(&x.name));
        upgraded.extend(msi_rules());
        let p2 = migrate_plan(&upgraded, "", GLIDE, 7421, Some(7420));
        assert_eq!(p2.disable.iter().map(|&i| upgraded[i].name.as_str()).collect::<Vec<_>>(), [APP_RULE, APP_DOMAIN_RULE]);
        assert_eq!((open(&moved(&upgraded, &p2), 7500), open(&moved(&upgraded, &p2), 7421)), (LAN, 0));
    }

    #[test]
    fn address_and_interface_narrowed_migrations_survive_repair_and_upgrade_without_hkcu() {
        for narrowed_rule in [
            Rule { remote_addresses: "10.0.0.1".into(), ..rule(APP_RULE, true, PROTO_TCP, "7421", PROFILE_PRIVATE, USER) },
            Rule { interface_types: "Lan".into(), interfaces: "Ethernet 2".into(), ..rule(APP_RULE, true, PROTO_TCP, "7421", LAN, USER) },
            Rule { remote_addresses: "192.168.1.0/24".into(), ..rule("My Glide", true, PROTO_TCP, "7421", PROFILE_PRIVATE, USER) },
        ] {
            let mut r = msi_rules();
            r.push(narrowed_rule);
            let p = plan_move(&r);
            assert_eq!((p.disable.clone(), p.carry.clone()), (vec![0, 1], vec![4]));
            let after = moved(&r, &p);
            let c = super::app_check(&after, GLIDE, 7421, None, false, false);
            assert!(c.own && c.ok() && c.host_narrowed && !c.can_repair(), "{c:?}");
            assert_eq!(app_repair(&after, GLIDE, 7421, None, false), AppRepair::default());

            let mut upgraded = after;
            upgraded.retain(|x| !msi_name(&x.name));
            upgraded.extend(msi_rules());
            let p2 = migrate_plan(&upgraded, "", GLIDE, 7421, Some(7420));
            assert_eq!(p2.disable.iter().map(|&i| upgraded[i].name.as_str()).collect::<Vec<_>>(), [APP_RULE, APP_DOMAIN_RULE]);
        }
    }

    #[test]
    fn reverse_connect_narrowing_warns_and_survives_repair_and_upgrade_without_hkcu() {
        let mut r = msi_rules();
        r.push(rule(APP_RULE, true, PROTO_TCP, "7421", LAN, USER));
        r.push(Rule { remote_addresses: "10.0.0.5".into(), ..rule(REVERSE_RULE, true, PROTO_TCP, "7420", PROFILE_PRIVATE, USER) });
        // P28-05: checking port 7420 detects reverse-connect narrowing even when host port 7421 is wide.
        assert!(!has_narrowed_rules(&r, USER, 7421, None));
        assert!(has_narrowed_rules(&r, USER, 7421, Some(7420)));

        let p = plan_move(&r);
        assert_eq!(p.disable, [2, 3]);
        assert_eq!(p.carry, [5]);
        let after = moved(&r, &p);
        let c = super::app_check(&after, GLIDE, 7421, Some(7420), false, false);
        assert!(c.own && c.ok() && !c.host_narrowed && c.reverse_narrowed && !c.can_repair(), "{c:?}");
        assert_eq!(app_repair(&after, GLIDE, 7421, Some(7420), false), AppRepair::default());

        let mut upgraded = after;
        upgraded.retain(|x| !msi_name(&x.name));
        upgraded.extend(msi_rules());
        let p2 = migrate_plan(&upgraded, "", GLIDE, 7421, Some(7420));
        assert_eq!(p2.disable.iter().map(|&i| upgraded[i].name.as_str()).collect::<Vec<_>>(), [REVERSE_RULE, REVERSE_DOMAIN_RULE]);
    }

    #[test]
    fn block_and_disabled_rule_migrations_survive_repair_and_upgrade_without_hkcu() {
        // 1. Explicitly disabled standard rule with zero other rules: carried as disabled `Glide (kept)`.
        let mut r = msi_rules();
        r.push(Rule { enabled: false, ..rule(APP_RULE, true, PROTO_TCP, "7421", PROFILE_PRIVATE, USER) });
        let p = plan_move(&r);
        assert_eq!((p.disable.clone(), p.carry.clone()), (vec![0, 1], vec![4]));
        let after = moved(&r, &p);
        assert_eq!(open(&after, 7421), 0);
        let c = super::app_check(&after, GLIDE, 7421, None, false, false);
        assert!(c.own && c.host_narrowed && !c.can_repair(), "{c:?}");
        assert_eq!(app_repair(&after, GLIDE, 7421, None, false), AppRepair::default());
        let mut upgraded = after;
        upgraded.retain(|x| !msi_name(&x.name));
        upgraded.extend(msi_rules());
        let p2 = migrate_plan(&upgraded, "", GLIDE, 7421, Some(7420));
        assert_eq!(p2.disable.iter().map(|&i| upgraded[i].name.as_str()).collect::<Vec<_>>(), [APP_RULE, APP_DOMAIN_RULE]);

        // 2. Unrestricted Block rule on Private alongside LAN Allow.
        let mut r = msi_rules()[..2].to_vec();
        r.push(rule(APP_RULE, true, PROTO_TCP, "7421", LAN, USER));
        r.push(rule("no", false, PROTO_TCP, "7421", PROFILE_PRIVATE, USER));
        let p = plan_move(&r);
        assert_eq!((p.disable.clone(), p.carry.clone()), (vec![0, 1], vec![3, 2]));
        let after = moved(&r, &p);
        assert_eq!(open(&after, 7421), PROFILE_DOMAIN);
        let rep = app_repair(&after, GLIDE, 7421, None, false);
        assert!(rep.add.is_empty() && rep.remove.is_empty() && rep.refused, "{rep:?}");
        let mut upgraded = after;
        upgraded.retain(|x| !msi_name(&x.name));
        upgraded.extend(msi_rules()[..2].iter().cloned());
        let p2 = migrate_plan(&upgraded, "", GLIDE, 7421, Some(7420));
        assert_eq!(p2.disable.iter().map(|&i| upgraded[i].name.as_str()).collect::<Vec<_>>(), [APP_RULE, APP_DOMAIN_RULE]);
    }

    #[test]
    fn dual_port_migration_is_idempotent_without_closing_default_port() {
        let mut r = msi_rules();
        r.push(rule(APP_RULE, true, PROTO_TCP, "7421", LAN, USER));
        r.push(rule(APP_RULE, true, PROTO_TCP, "7500", LAN, USER));
        let p = plan_move(&r);
        assert!(p.disable.is_empty(), "{p:?}");
        let after = moved(&r, &p);
        assert_eq!((open(&after, 7421), open(&after, 7500)), (LAN, LAN));
        assert!(!migrate_plan(&after, "", GLIDE, 7421, Some(7420)).changes());
    }

    #[test]
    fn migration_agreed_to_in_any_order() {
        let mut r = msi_rules();
        r.push(Rule { remote_addresses: "10.0.0.1".into(), ..rule(APP_RULE, true, PROTO_TCP, "7421", LAN, USER) });
        let lines = |r: &[Rule]| describe_migration(&migrate_plan(r, USER, GLIDE, 7421, Some(7420)), r);
        let agreed = lines(&r);
        let before = r.clone();
        r.reverse();
        assert!(same_snapshot(&before, &r));
        assert_ne!(lines(&r), agreed);
        assert!(same_changes(&lines(&r), &agreed));
        // Another address, or one rule more, is something else.
        let old = r.iter().position(|x| x.for_exe(USER)).unwrap();
        r[old].remote_ports = "*".into();
        assert!(same_changes(&lines(&r), &agreed));
        assert!(!same_snapshot(&before, &r));
        r[old].remote_addresses = "*".into();
        assert!(!same_changes(&lines(&r), &agreed));
        assert!(!same_changes(&agreed[1..], &agreed));
    }

    #[test]
    fn old_program_rules() {
        let glide = r"C:\Users\Ann\AppData\Local\Glide\Glide.exe";
        let rules = [
            rule("Glide Host", true, PROTO_TCP, "7421", PROFILE_PRIVATE, r"C:\Users\Ann\AppData\Local\Glide\glide-host.exe"),
            rule("Glide Viewer", true, PROTO_TCP, "", PROFILE_PRIVATE, r"%LOCALAPPDATA%\Glide\GLIDE-CLIENT.EXE"),
            rule("Glide", true, PROTO_TCP, "7421", PROFILE_PRIVATE, glide),
            // Another copy elsewhere keeps its rules; a rule without a program is never ours.
            rule("Glide Host", true, PROTO_TCP, "7421", PROFILE_PRIVATE, r"D:\Tools\glide-host.exe"),
            rule("Glide Host", true, PROTO_TCP, "7421", PROFILE_PRIVATE, ""),
            Rule { source: Source::Policy, ..rule("Glide Host", false, PROTO_TCP, "7421", PROFILE_PRIVATE, r"C:\Users\Ann\AppData\Local\Glide\glide-host.exe") },
        ];
        // %LOCALAPPDATA% is expanded by the Windows side before this runs; unexpanded it doesn't match.
        assert_eq!(old_rules(&rules, glide), vec![0]);
        assert!(old_rules(&rules, "Glide.exe").is_empty());
    }

    fn check(host: HostCheck, reverse: Option<HostCheck>, old: usize, own: bool) -> AppCheck {
        AppCheck { host, reverse, old, own, packaged: false, host_narrowed: false, reverse_narrowed: false }
    }

    #[test]
    fn app_check() {
        let ok = HostCheck { rules: FirewallStatus { allow: 1, block: 0, public: false }, custom: false, blocks_all: false };
        let missing = HostCheck { rules: FirewallStatus { allow: 0, block: 0, public: false }, ..ok };
        let c = check(ok, None, 0, true);
        assert!(c.ok() && !c.can_repair());
        assert!(AppCheck { old: 2, ..c }.can_repair());
        assert!(AppCheck { old: 2, ..c }.summary(7420).contains("old Glide Viewer"));
        let r = AppCheck { reverse: Some(missing), ..c };
        assert!(!r.ok() && r.can_repair());
        assert!(r.summary(7420).contains("Reverse connect (TCP 7420)"));
        let blocked = HostCheck { blocks_all: true, ..missing };
        assert!(!check(blocked, None, 1, true).can_repair());
        assert!(!c.summary(7420).contains("Glide Host"));
    }

    const GLIDE: &str = r"C:\Program Files\Glide\Glide.exe";

    /// What the PC in the field had: Windows' prompt had allowed glide.exe (TCP and UDP, Private,
    /// any port), and 0.7's rules for the old programs were still there. Repair removed the old
    /// rules but added no "Glide" rule, because the prompt rule already let TCP 7421 in.
    #[test]
    fn app_repair_adds_own_rule_next_to_prompt_rules() {
        let rules = vec![
            prompt(rule("glide.exe", true, PROTO_TCP, "*", PROFILE_PRIVATE, GLIDE)),
            prompt(rule("glide.exe", true, 17, "*", PROFILE_PRIVATE, GLIDE)),
            rule("Glide Host", true, PROTO_TCP, "7421", PROFILE_PRIVATE | PROFILE_DOMAIN, r"C:\Program Files\Glide\glide-host.exe"),
            rule("Glide Viewer", true, PROTO_TCP, "", PROFILE_PRIVATE | PROFILE_DOMAIN, r"C:\Program Files\Glide\glide-client.exe"),
        ];
        // Reachable today, but not through Glide's own rule.
        assert!(host_check(&rules, GLIDE, 7421, false, false).rules.ok());
        assert!(!has_own_rule(&rules, GLIDE, 7421, APP_RULE));
        let plan = app_repair(&rules, GLIDE, 7421, None, false);
        assert_eq!(plan, AppRepair { remove: vec![2, 3], disable: vec![], add: vec![(APP_RULE, 7421)], refused: false });
        // With reverse connect, its rule too.
        let plan = app_repair(&rules, GLIDE, 7421, Some(7420), false);
        assert_eq!(plan.add, vec![(APP_RULE, 7421), (REVERSE_RULE, 7420)]);
        // The check offers Repair and says why, though the Mac can connect.
        let host = host_check(&rules, GLIDE, 7421, false, false);
        let c = check(host, None, 0, false);
        assert!(c.ok() && c.can_repair());
        assert!(c.summary(7420).contains("Glide’s own rule"), "{}", c.summary(7420));
        assert_eq!(app_alert(c, true, 7421, None), None, "reachable: no notification");
    }

    #[test]
    fn app_repair_keeps_a_good_own_rule() {
        let rules = vec![
            rule(APP_RULE, true, PROTO_TCP, "7421", PROFILE_PRIVATE | PROFILE_DOMAIN, GLIDE),
            rule(REVERSE_RULE, true, PROTO_TCP, "7420", PROFILE_ALL, GLIDE),
        ];
        let plan = app_repair(&rules, GLIDE, 7421, Some(7420), false);
        assert_eq!(plan, AppRepair::default());
        assert_eq!(repair_result(&plan, 0), "Windows Firewall repair: done (nothing to change)");
        let c = check(host_check(&rules, GLIDE, 7421, false, false), None, 0, true);
        assert!(c.ok() && !c.can_repair());
    }

    #[test]
    fn app_repair_keeps_msi_private_and_domain_pair() {
        let rules = vec![
            rule(APP_RULE, true, PROTO_TCP, "7421", PROFILE_PRIVATE, GLIDE),
            rule(APP_DOMAIN_RULE, true, PROTO_TCP, "7421", PROFILE_DOMAIN, GLIDE),
            rule(REVERSE_RULE, true, PROTO_TCP, "7420", PROFILE_PRIVATE, GLIDE),
            rule(REVERSE_DOMAIN_RULE, true, PROTO_TCP, "7420", PROFILE_DOMAIN, GLIDE),
        ];
        assert!(has_own_rule(&rules, GLIDE, 7421, APP_RULE));
        assert!(has_own_rule(&rules, GLIDE, 7420, REVERSE_RULE));
        assert_eq!(app_repair(&rules, GLIDE, 7421, Some(7420), false), AppRepair::default());

        // Missing the Domain companion (e.g. older MSI) still triggers Repair, which replaces the stale rules.
        let private_only = vec![rule(APP_RULE, true, PROTO_TCP, "7421", PROFILE_PRIVATE, GLIDE)];
        assert!(!has_own_rule(&private_only, GLIDE, 7421, APP_RULE));
        let plan = app_repair(&private_only, GLIDE, 7421, None, false);
        assert_eq!((plan.remove, plan.add), (vec![0], vec![(APP_RULE, 7421)]));

        // Stale wrong-port Domain companion is cleaned up alongside the stale Private rule; a Public rule stays.
        let stale = vec![
            rule(APP_RULE, true, PROTO_TCP, "7500", PROFILE_PRIVATE, GLIDE),
            rule(APP_DOMAIN_RULE, true, PROTO_TCP, "7500", PROFILE_DOMAIN, GLIDE),
            rule(APP_DOMAIN_RULE, true, PROTO_TCP, "7421", PROFILE_PUBLIC, GLIDE),
        ];
        let plan = app_repair(&stale, GLIDE, 7421, None, false);
        assert_eq!((plan.remove, plan.add), (vec![0, 1], vec![(APP_RULE, 7421)]));
    }

    #[test]
    fn repair_log_lines() {
        // The re-check: This computer's summary, then each rule it was decided from.
        let rules = vec![rule(APP_RULE, true, PROTO_TCP, "7421", PROFILE_PRIVATE | PROFILE_DOMAIN, GLIDE)];
        let c = check(host_check(&rules, GLIDE, 7421, false, false), None, 0, true);
        let lines = check_log("after Repair", &Ok((c, rules.clone())), 7420);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[0], format!("firewall check after Repair: {}", c.summary(7420)));
        assert_eq!(lines[1], format!("firewall check after Repair: found {}", describe_rule(&rules[0])));
        assert!(check_log("before Repair", &Ok((c, Vec::new())), 7420)[1].contains("no rules for Glide"));
        assert_eq!(check_log("before Repair", &Err("access denied".into()), 7420), vec!["firewall check before Repair: can't read Windows Firewall: access denied".to_string()]);
    }

    /// The body of `pub fn name` in `src` (up to the closing brace at column 0).
    fn fn_body<'a>(src: &'a str, name: &str) -> &'a str {
        let start = src.find(&format!("pub fn {name}(")).unwrap_or_else(|| panic!("no {name}"));
        // The closing brace at column 0, whatever the checkout's line endings (CRLF on Windows).
        let end = src[start..]
            .match_indices("\n}")
            .map(|(i, _)| i)
            .find(|&i| matches!(src.as_bytes().get(start + i + 2), None | Some(b'\n' | b'\r')))
            .expect("end of the function");
        &src[start..start + end]
    }

    #[test]
    fn elevated_steps_open_no_log_file() {
        // As administrator, a log in the user's %LOCALAPPDATA% could be redirected by a link
        // (#118): the elevated entry point logs to stderr only.
        let body = fn_body(include_str!("win/usb_setup.rs"), "setup_main");
        assert!(!body.contains("start_as") && !body.contains("viewer_log::start"), "setup_main opens a log file");
    }

    #[test]
    fn app_repair_what_is_not_glides_own_rule() {
        let both = PROFILE_PRIVATE | PROFILE_DOMAIN;
        let other_copy = r"D:\Tools\Glide\Glide.exe";
        let mut off = rule(APP_RULE, true, PROTO_TCP, "7421", both, GLIDE);
        off.enabled = false;
        // A prompt rule that Windows named after the file description ("Glide").
        let named_prompt = prompt(rule(APP_RULE, true, PROTO_TCP, "*", both, GLIDE));
        let cases = [
            off,
            rule(APP_RULE, true, PROTO_TCP, "7500", both, GLIDE),
            rule(APP_RULE, true, PROTO_TCP, "7421", PROFILE_PRIVATE, GLIDE),
            rule(APP_RULE, true, 17, "7421", both, GLIDE),
            rule("Glide 7421", true, PROTO_TCP, "7421", both, GLIDE),
            rule(APP_RULE, true, PROTO_TCP, "7421", both, other_copy),
            named_prompt.clone(),
        ];
        for r in &cases {
            assert!(!has_own_rule(std::slice::from_ref(r), GLIDE, 7421, APP_RULE), "{r:?}");
        }
        // Stale "Glide" Allow rules for this exe are replaced; other copies' rules, other names
        // and Windows' own rules stay.
        let plan = app_repair(&cases, GLIDE, 7421, None, false);
        assert_eq!(plan.add, vec![(APP_RULE, 7421)]);
        assert_eq!(plan.remove, vec![0, 1, 2], "TCP rules only");
        // Public and outbound rules stay, and so does one whose kind is unknown.
        let keep = [
            rule(APP_RULE, true, PROTO_TCP, "7421", PROFILE_PUBLIC, GLIDE),
            rule(APP_RULE, true, PROTO_TCP, "7500", PROFILE_ALL, GLIDE),
            Rule { inbound: false, ..rule(APP_RULE, true, PROTO_TCP, "7421", both, GLIDE) },
            Rule { prompt: None, ..rule(APP_RULE, true, PROTO_TCP, "7421", PROFILE_PUBLIC, GLIDE) },
            Rule { prompt: None, ..rule(APP_RULE, true, PROTO_TCP, "7421", PROFILE_PRIVATE, GLIDE) },
        ];
        let plan = app_repair(&keep, GLIDE, 7421, None, false);
        assert_eq!((plan.remove, plan.add), (vec![], vec![(APP_RULE, 7421)]));
        // A Group Policy rule with the name counts (and is never removed); any protocol counts.
        let gp = Rule { source: Source::Policy, ..rule(APP_RULE, true, PROTO_ANY, "7421", PROFILE_ALL, GLIDE) };
        assert!(has_own_rule(&[gp], GLIDE, 7421, APP_RULE));
        // A rule whose kind is unknown counts: Repair doesn't add another beside it.
        let unknown = Rule { prompt: None, ..rule(APP_RULE, true, PROTO_TCP, "7421", both, GLIDE) };
        assert!(has_own_rule(&[unknown], GLIDE, 7421, APP_RULE));
    }

    #[test]
    fn app_repair_blocks() {
        let both = PROFILE_PRIVATE | PROFILE_DOMAIN;
        // A Windows prompt block is disabled, and the own rule added.
        let rules = vec![prompt(rule("glide.exe", false, PROTO_TCP, "*", PROFILE_PRIVATE, GLIDE))];
        let plan = app_repair(&rules, GLIDE, 7421, Some(7420), false);
        assert_eq!(plan, AppRepair { remove: vec![], disable: vec![0], add: vec![(APP_RULE, 7421), (REVERSE_RULE, 7420)], refused: false });
        assert_eq!(repair_result(&plan, 0), "Windows Firewall repair: done (0 removed, 1 disabled, 2 added)");
        assert!(repair_result(&plan, 1).contains("FAILED"));
        // A custom block stays and is reported; the own rule is still added for when it goes.
        let rules = vec![rule("manual", false, PROTO_TCP, "7421", both, GLIDE)];
        let plan = app_repair(&rules, GLIDE, 7421, None, false);
        assert_eq!(plan, AppRepair { remove: vec![], disable: vec![], add: vec![(APP_RULE, 7421)], refused: true });
        assert!(repair_result(&plan, 0).contains("won't change"));
        // Block all incoming: refused, rules still put right.
        let plan = app_repair(&[], GLIDE, 7421, None, true);
        assert!(plan.refused && plan.add == vec![(APP_RULE, 7421)]);
        let c = check(host_check(&[], GLIDE, 7421, false, true), None, 0, false);
        assert!(!c.can_repair());
    }

    #[test]
    fn rule_descriptions() {
        let r = prompt(rule("glide.exe", true, 17, "*", PROFILE_PRIVATE, GLIDE));
        assert_eq!(describe_rule(&r), r"“glide.exe” (Allow UDP any port, Private, Windows prompt rule) for C:\Program Files\Glide\Glide.exe");
        let mut r = rule(APP_RULE, false, PROTO_TCP, "7421", PROFILE_PRIVATE | PROFILE_DOMAIN, "");
        r.enabled = false;
        r.source = Source::Policy;
        assert_eq!(describe_rule(&r), "“Glide” (Block TCP 7421, Private+Domain, off, Group Policy) for any program");
    }

    #[test]
    fn app_alerts() {
        let ok = HostCheck { rules: FirewallStatus { allow: 1, block: 0, public: false }, custom: false, blocks_all: false };
        let missing = HostCheck { rules: FirewallStatus { allow: 0, block: 0, public: false }, ..ok };
        let prompt_block = HostCheck { rules: FirewallStatus { allow: 1, block: 1, public: false }, ..ok };
        let custom = HostCheck { custom: true, ..prompt_block };
        // An update from 0.7: the old "Glide Host" rule names glide-host.exe, Glide.exe has none.
        let upgraded = check(missing, None, 1, true);
        let text = app_alert(upgraded, true, 7421, None).unwrap();
        assert!(text.contains("TCP 7421") && text.contains("This computer") && text.contains("Repair"), "{text}");
        // The switch off: the agent's port doesn't matter.
        assert_eq!(app_alert(upgraded, false, 7421, None), None);
        // Allowed: nothing to say (leftover old rules are This computer's business).
        assert_eq!(app_alert(check(ok, None, 2, true), true, 7421, None), None);
        // A Windows prompt block is repaired; a custom one isn't.
        assert!(app_alert(check(prompt_block, None, 0, true), true, 7421, None).unwrap().contains("Repair"));
        assert!(app_alert(check(custom, None, 0, true), true, 7421, None).unwrap().contains("administrator"));
        let all = HostCheck { blocks_all: true, ..missing };
        assert!(app_alert(check(all, None, 0, true), true, 7421, None).unwrap().contains("blocks all incoming"));
        // Reverse connect counts whether the switch is on or not.
        let rev = check(missing, Some(missing), 0, true);
        let text = app_alert(rev, false, 7421, Some(7420)).unwrap();
        assert!(text.contains("TCP 7420") && !text.contains("7421"), "{text}");
        let text = app_alert(rev, true, 7421, Some(7420)).unwrap();
        assert!(text.contains("TCP 7421 and TCP 7420"), "{text}");
        assert_eq!(app_alert(check(ok, Some(ok), 0, true), true, 7421, Some(7420)), None);
        // Short enough for a notification (Windows cuts its text at 255 characters).
        assert!(app_alert(check(all, Some(missing), 0, true), true, 65535, Some(65534)).unwrap().chars().count() < 256);
    }

    /// What `win::firewall::app_check` gives in the Microsoft Store package.
    fn packaged(host: HostCheck, reverse: Option<HostCheck>, port: u16) -> AppCheck {
        apply_packaged_manifest(check(host, reverse, 2, false), port)
    }

    #[test]
    fn packaged_manifest_rule() {
        let none = HostCheck { rules: FirewallStatus { allow: 0, block: 0, public: false }, custom: false, blocks_all: false };
        // The manifest's rule counts on its port (the check may not see it), and is Glide's own.
        let c = packaged(none, None, crate::packaged::MANIFEST_HOST_PORT);
        assert!(c.packaged && c.own && c.old == 0 && c.ok());
        assert!(!c.can_repair());
        assert_eq!(c.summary(7420), "Windows Firewall is configured by the Microsoft Store package (TCP 7421 on Private and Domain networks).");
        assert_eq!(app_alert(c, true, 7421, None), None);
        // A rule the check saw is kept as is.
        let seen = HostCheck { rules: FirewallStatus { allow: 2, ..none.rules }, ..none };
        assert_eq!(packaged(seen, None, 7421).host.rules.allow, 2);
        // Unpackaged, the same check is untouched.
        let plain = check(none, None, 2, false);
        assert!(!plain.ok() && plain.can_repair() && plain.summary(7420).contains("Repair"));
    }

    #[test]
    fn packaged_never_offers_repair() {
        let none = HostCheck { rules: FirewallStatus { allow: 0, block: 0, public: false }, custom: false, blocks_all: false };
        let ok = HostCheck { rules: FirewallStatus { allow: 1, ..none.rules }, ..none };
        let prompt_block = HostCheck { rules: FirewallStatus { allow: 1, block: 1, public: false }, ..none };
        let custom = HostCheck { custom: true, ..prompt_block };
        let all = HostCheck { blocks_all: true, ..none };
        let public = HostCheck { rules: FirewallStatus { public: true, ..none.rules }, ..none };
        let cases = [
            packaged(none, None, 7500),
            packaged(none, None, 7421),
            packaged(prompt_block, None, 7421),
            packaged(custom, None, 7421),
            packaged(all, None, 7421),
            packaged(public, None, 7421),
            packaged(ok, Some(none), 7421),
            packaged(all, Some(none), 65535),
        ];
        for c in cases {
            assert!(!c.can_repair(), "{c:?}");
            let text = c.summary(7420);
            assert!(!text.contains("Repair"), "{text}");
            for (allow, port, reverse) in [(true, 65535, Some(65534)), (true, 7421, Some(7420)), (false, 7421, Some(7420)), (true, 7500, None)] {
                if let Some(alert) = app_alert(c, allow, port, reverse) {
                    assert!(!alert.contains("Repair"), "{alert}");
                    assert!(alert.chars().count() < 256, "{alert}");
                }
            }
        }
    }

    #[test]
    fn packaged_summaries() {
        let none = HostCheck { rules: FirewallStatus { allow: 0, block: 0, public: false }, custom: false, blocks_all: false };
        let ok = HostCheck { rules: FirewallStatus { allow: 1, ..none.rules }, ..none };
        // A custom port: the manifest's rule doesn't cover it.
        let c = packaged(none, None, 7500);
        assert!(!c.ok());
        assert_eq!(
            c.summary(7420),
            "No matching Private network rule for this custom port. Add an inbound TCP allow rule in Windows Security → Firewall & network protection."
        );
        assert_eq!(app_alert(c, true, 7500, None).unwrap(), "Windows Firewall doesn't let other computers reach Glide on TCP 7500. Allow it in Windows Security → Firewall & network protection.");
        // A block.
        let blocked = HostCheck { rules: FirewallStatus { allow: 1, block: 1, public: false }, ..none };
        assert!(packaged(blocked, None, 7421).summary(7420).starts_with("Windows Firewall blocks Glide. Allow Glide in Windows Security"));
        let custom = HostCheck { custom: true, ..blocked };
        assert!(app_alert(packaged(custom, None, 7421), true, 7421, None).unwrap().contains("administrator"));
        // Block all incoming is still reported.
        let all = packaged(HostCheck { blocks_all: true, ..none }, None, 7421);
        assert!(all.summary(7420).contains("blocks all incoming"), "{}", all.summary(7420));
        // (As unpackaged, an alert needs a port without an Allow rule: here, a custom one.)
        let all_custom = packaged(HostCheck { blocks_all: true, ..none }, None, 7500);
        assert!(all_custom.summary(7420).contains("blocks all incoming"));
        assert!(app_alert(all_custom, true, 7500, None).unwrap().contains("blocks all incoming"));
        // A Public network.
        let public = packaged(HostCheck { rules: FirewallStatus { public: true, ..none.rules }, ..none }, None, 7421);
        assert!(public.summary(7420).ends_with(" A Public network is active. The Store rule excludes Public networks."), "{}", public.summary(7420));
        // Reverse connect (TCP 7420) has no rule from the package.
        let rev = packaged(ok, Some(none), 7421);
        assert!(!rev.ok());
        assert!(rev.summary(7420).ends_with(" Reverse connect (TCP 7420) isn't allowed yet: allow it in Windows Security if the other computer connects to this PC."), "{}", rev.summary(7420));
        let text = app_alert(rev, true, 7421, Some(7420)).unwrap();
        assert_eq!(text, "Windows Firewall doesn't let other computers reach Glide on TCP 7420 (reverse connect). Allow it in Windows Security → Firewall & network protection.");
        let custom_rev = HostCheck { custom: true, ..blocked };
        assert!(app_alert(packaged(ok, Some(custom_rev), 7421), false, 7421, Some(7420)).unwrap().contains("administrator"));
        assert_eq!(app_alert(packaged(ok, Some(ok), 7421), true, 7421, Some(7420)), None);
    }

    fn line(rules: &[Rule]) -> String {
        host_check(rules, EXE, PORT, false, false).line()
    }

    /// The cases windows/tests/host-firewall.ps1 covered for firewall.ps1.
    #[test]
    fn host_overlapping_allow_and_prompt_block() {
        let rules = vec![
            prompt(rule("glide-host.exe", false, PROTO_TCP, "*", PROFILE_PRIVATE, EXE)),
            prompt(rule("glide-host.exe", false, 17, "*", PROFILE_PRIVATE, EXE)), // UDP
            rule("unrelated", false, PROTO_TCP, "7420", PROFILE_PRIVATE, EXE),
            rule("public", false, PROTO_TCP, "*", PROFILE_PUBLIC, EXE),
            rule("another app", false, PROTO_TCP, "*", PROFILE_PRIVATE, r"C:\another\glide-host.exe"),
            rule(HOST_RULE, true, PROTO_TCP, "7523", PROFILE_PRIVATE, EXE),
        ];
        assert_eq!(line(&rules), "allow=1 block=1 public=0 custom=0", "only the TCP prompt block counts");
        assert!(host_check(&rules, EXE, PORT, false, false).can_repair());
        // The repair disables exactly the TCP prompt block and adds nothing.
        assert_eq!(host_repair(&rules, EXE, PORT), HostRepair::Apply { add_allow: false, disable: vec![0] });
    }

    #[test]
    fn host_custom_block_is_never_changed() {
        let rules = vec![rule("manual", false, PROTO_TCP, "7500-7600", PROFILE_PRIVATE, EXE)];
        let c = host_check(&rules, EXE, PORT, false, false);
        assert_eq!(c.line(), "allow=0 block=1 public=0 custom=1");
        assert!(!c.can_repair());
        assert!(c.summary().contains("administrator"));
        assert_eq!(host_repair(&rules, EXE, PORT), HostRepair::Refuse);
    }

    #[test]
    fn host_no_rules_adds_one_scoped_allow() {
        assert_eq!(line(&[]), "allow=0 block=0 public=0 custom=0");
        assert!(host_check(&[], EXE, PORT, false, false).can_repair());
        assert_eq!(host_repair(&[], EXE, PORT), HostRepair::Apply { add_allow: true, disable: vec![] });
    }

    #[test]
    fn host_custom_port_and_ranges() {
        let allow = |ports: &str| [rule(HOST_RULE, true, PROTO_TCP, ports, PROFILE_PRIVATE, EXE)];
        assert_eq!(line(&allow("7523")), "allow=1 block=0 public=0 custom=0");
        assert_eq!(line(&allow("7000-8000")), "allow=1 block=0 public=0 custom=0");
        assert_eq!(line(&allow("80,7523")), "allow=1 block=0 public=0 custom=0");
        assert_eq!(line(&allow("*")), "allow=1 block=0 public=0 custom=0");
        assert_eq!(line(&allow("7421")), "allow=0 block=0 public=0 custom=0", "another port");
        assert_eq!(line(&allow("RPC")), "allow=0 block=0 public=0 custom=0", "a keyword");
        // Any protocol counts as TCP; a check on the default port sees the default-port rule.
        assert_eq!(line(&[rule(HOST_RULE, true, PROTO_ANY, "", PROFILE_ALL, EXE)]), "allow=1 block=0 public=0 custom=0");
        let r = [rule(HOST_RULE, true, PROTO_TCP, "7421", PROFILE_PRIVATE, EXE)];
        assert_eq!(host_check(&r, EXE, 7421, false, false).line(), "allow=1 block=0 public=0 custom=0");
    }

    #[test]
    fn host_unrelated_programs_protocols_and_directions() {
        let mut out = rule("out", false, PROTO_TCP, "*", PROFILE_PRIVATE, EXE);
        out.inbound = false;
        let mut off = rule("off", false, PROTO_TCP, "*", PROFILE_PRIVATE, EXE);
        off.enabled = false;
        let rules = vec![
            out,
            off,
            rule("udp", false, 17, "*", PROFILE_PRIVATE, EXE),
            rule("other", false, PROTO_TCP, "*", PROFILE_PRIVATE, r"C:\other.exe"),
            rule("any program", false, PROTO_TCP, "*", PROFILE_PRIVATE, ""),
            rule("other port", false, PROTO_TCP, "7420", PROFILE_PRIVATE, EXE),
        ];
        assert_eq!(line(&rules), "allow=0 block=0 public=0 custom=0");
        // Same program, other spelling: case, `/`, `\\?\`.
        let r = [rule(HOST_RULE, true, PROTO_TCP, "*", PROFILE_PRIVATE, r"\\?\c:/o'brien/GLIDE/glide-host.exe")];
        assert_eq!(line(&r), "allow=1 block=0 public=0 custom=0");
    }

    #[test]
    fn host_public_profile() {
        // A Public block on its own doesn't apply on Private networks: not counted.
        assert_eq!(line(&[prompt(rule("p", false, PROTO_TCP, "*", PROFILE_PUBLIC, EXE))]), "allow=0 block=0 public=0 custom=0");
        // A prompt rule that also covers Public is left alone (custom).
        let both = [prompt(rule("p", false, PROTO_TCP, "*", PROFILE_PRIVATE | PROFILE_PUBLIC, EXE))];
        assert_eq!(line(&both), "allow=0 block=1 public=0 custom=1");
        assert_eq!(host_repair(&both, EXE, PORT), HostRepair::Refuse);
        // A Domain-only Allow doesn't count as Private, and a Public-only Allow not at all.
        assert_eq!(line(&[rule("d", true, PROTO_TCP, "*", PROFILE_DOMAIN, EXE)]), "allow=0 block=0 public=0 custom=0");
        assert_eq!(line(&[rule("p", true, PROTO_TCP, "*", PROFILE_PUBLIC, EXE)]), "allow=0 block=0 public=0 custom=0");
        // A connected Public network is reported; Repair still offered for Private.
        let c = host_check(&[], EXE, PORT, true, false);
        assert_eq!(c.line(), "allow=0 block=0 public=1 custom=0");
        assert!(c.can_repair() && c.summary().contains("Public"));
        let ok = host_check(&[rule(HOST_RULE, true, PROTO_TCP, "*", PROFILE_PRIVATE, EXE)], EXE, PORT, true, false);
        assert!(!ok.can_repair() && ok.summary().contains("Public"));
    }

    #[test]
    fn host_policy_rules_are_never_changed() {
        let mut gp = prompt(rule("gp", false, PROTO_TCP, "*", PROFILE_PRIVATE, EXE));
        gp.source = Source::Policy;
        assert_eq!(line(std::slice::from_ref(&gp)), "allow=0 block=1 public=0 custom=1");
        assert_eq!(host_repair(&[gp], EXE, PORT), HostRepair::Refuse);
        // A policy Allow counts.
        let mut allow = rule("gp allow", true, PROTO_TCP, "7523", PROFILE_PRIVATE, EXE);
        allow.source = Source::Policy;
        assert_eq!(line(&[allow]), "allow=1 block=0 public=0 custom=0");
    }

    #[test]
    fn host_unknown_rule_kind() {
        // Repair won't touch a block that may not be Windows' own, so the check doesn't offer it.
        let r = [Rule { prompt: None, ..rule("glide-host.exe", false, PROTO_TCP, "*", PROFILE_PRIVATE, EXE) }];
        let c = host_check(&r, EXE, PORT, false, false);
        assert_eq!(c.line(), "allow=0 block=1 public=0 custom=1");
        assert!(!c.can_repair());
        assert_eq!(host_repair(&r, EXE, PORT), HostRepair::Refuse);
    }

    #[test]
    fn host_any_protocol_prompt_block_is_counted_but_kept() {
        // firewall.ps1 disabled only TCP blocks: an Any-protocol prompt block is reported, kept.
        let r = [prompt(rule("glide-host.exe", false, PROTO_ANY, "", PROFILE_PRIVATE, EXE))];
        assert_eq!(line(&r), "allow=0 block=1 public=0 custom=0");
        assert_eq!(host_repair(&r, EXE, PORT), HostRepair::Apply { add_allow: true, disable: vec![] });
    }

    #[test]
    fn host_blocks_all_inbound() {
        let c = host_check(&[], EXE, PORT, false, true);
        assert!(!c.can_repair());
        assert!(c.summary().contains("all incoming"));
    }

    #[test]
    fn prompt_rule_ids() {
        assert!(is_prompt_rule_id(r"TCP Query User{6D3A1F2B-0C4E-4E1B-9A0B-1234567890AB}C:\x\glide-host.exe"));
        assert!(is_prompt_rule_id("tcp query user{aabb-1234}c:\\x.exe"));
        assert!(!is_prompt_rule_id("UDP Query User{aabb-1234}C:\\x.exe"));
        assert!(!is_prompt_rule_id("TCP Query User{}C:\\x.exe"));
        assert!(!is_prompt_rule_id("TCP Query User{zz}C:\\x.exe"));
        assert!(!is_prompt_rule_id("TCP Query User{aabb"));
        assert!(!is_prompt_rule_id("Glide Host"));
        assert!(!is_prompt_rule_id(""));
    }

    #[test]
    fn rule_strings() {
        let r = parse_rule_string(r"v2.30|Action=Block|Active=TRUE|Dir=In|Protocol=6|Profile=Private|App=C:\x\glide-host.exe|Name=glide-host|Desc=glide-host|Defer=User|", Source::Local).unwrap();
        assert!(r.enabled && r.inbound && !r.allow);
        assert_eq!((r.protocol, r.profiles, r.local_ports.as_str(), r.app.as_str(), r.name.as_str()), (6, PROFILE_PRIVATE, "", r"C:\x\glide-host.exe", "glide-host"));
        let r = parse_rule_string("v2.10|Action=Allow|Active=FALSE|Dir=Out|LPort=7421|LPort=7000-7100|Profile=Domain|Profile=Public|Name=x|", Source::Policy).unwrap();
        assert!(!r.enabled && !r.inbound && r.allow);
        assert_eq!((r.protocol, r.profiles, r.local_ports.as_str(), r.source), (PROTO_ANY, PROFILE_DOMAIN | PROFILE_PUBLIC, "7421,7000-7100", Source::Policy));
        // No profile = all of them.
        assert_eq!(parse_rule_string("v2.10|Action=Allow|Dir=In|", Source::Local).unwrap().profiles, PROFILE_ALL);
        assert_eq!(parse_rule_string("v2.10|Action=ByPass|Dir=In|", Source::Local), None);
        assert_eq!(parse_rule_string("v2.10|Dir=In|", Source::Local), None);
        assert_eq!(parse_rule_string("v2.10|Action=Allow|Protocol=x|", Source::Local), None);
    }

    #[test]
    fn prompt_rules_are_found_through_the_registry() {
        let stored = vec![
            (
                r"TCP Query User{6D3A1F2B-0C4E-4E1B-9A0B-1234567890AB}C:\x\glide-host.exe".to_string(),
                r"v2.30|Action=Block|Active=TRUE|Dir=In|Protocol=6|Profile=Private|App=c:\x\glide-host.exe|Name=glide-host|".to_string(),
            ),
            ("{0E1F}".to_string(), r"v2.30|Action=Block|Active=TRUE|Dir=In|Protocol=6|Profile=Domain|App=C:\x\glide-host.exe|Name=glide-host|".to_string()),
            ("{AAAA}".to_string(), r"v2.30|Action=Block|Active=TRUE|Dir=In|Protocol=17|Profile=Private|App=C:\x\glide-host.exe|Name=dup|".to_string()),
            (r"TCP Query User{1234}C:\x\glide-host.exe".to_string(), r"v2.30|Action=Block|Active=TRUE|Dir=In|Protocol=17|Profile=Private|App=C:\x\glide-host.exe|Name=dup|".to_string()),
        ];
        let exe = r"C:\x\glide-host.exe";
        let mut rules = vec![
            rule("glide-host", false, PROTO_TCP, "*", PROFILE_PRIVATE, exe),
            rule("glide-host", false, PROTO_TCP, "*", PROFILE_DOMAIN, exe),
            rule("Glide Host", true, PROTO_TCP, "7421", PROFILE_PRIVATE | PROFILE_DOMAIN, exe),
            rule("dup", false, 17, "*", PROFILE_PRIVATE, exe),
        ];
        rules.iter_mut().for_each(|r| r.prompt = None);
        mark_prompt_rules(&mut rules, &stored);
        let marks: Vec<_> = rules.iter().map(|r| r.prompt).collect();
        assert_eq!(marks, [Some(true), Some(false), None, None], "no match and both kinds: unknown");
    }

    /// The registry's rules, through to what Repair removes.
    #[test]
    fn repair_removes_only_rules_the_registry_is_clear_about() {
        let both = PROFILE_PRIVATE | PROFILE_DOMAIN;
        let stored = |id: &str, profile: &str, port: &str| {
            (id.to_string(), format!("v2.30|Action=Allow|Active=TRUE|Dir=In|Protocol=6|{profile}{port}App={GLIDE}|Name=Glide|"))
        };
        const PROMPT: &str = r"TCP Query User{6D3A1F2B-0C4E-4E1B-9A0B-1234567890AB}C:\Program Files\Glide\Glide.exe";
        let (domain, private) = ("Profile=Domain|", "Profile=Private|");
        let plan = |stored: &[(String, String)], rules: &[Rule]| {
            let mut rules: Vec<Rule> = rules.iter().map(|r| Rule { prompt: None, ..r.clone() }).collect();
            mark_prompt_rules(&mut rules, stored);
            let plan = app_repair(&rules, GLIDE, 7421, None, false);
            assert_eq!(plan.add, vec![(APP_RULE, 7421)]);
            plan.remove
        };
        // Glide's own rule for another port, and one for Domain networks only: replaced.
        let own = rule(APP_RULE, true, PROTO_TCP, "7500", both, GLIDE);
        let old = rule(APP_RULE, true, PROTO_TCP, "7421", PROFILE_DOMAIN, GLIDE);
        let clear = [stored("{0E1F}", "Profile=Private|Profile=Domain|", "LPort=7500|"), stored("{0E2F}", domain, "LPort=7421|")];
        assert_eq!(plan(&clear, &[own, old]), vec![0, 1]);
        // Windows' prompt rule (any port) and Glide's (7421) look the same but for the port.
        let windows = rule(APP_RULE, true, PROTO_TCP, "*", PROFILE_PRIVATE, GLIDE);
        let glides = rule(APP_RULE, true, PROTO_TCP, "7421", PROFILE_PRIVATE, GLIDE);
        let mixed = [stored(PROMPT, private, ""), stored("{0E1F}", private, "LPort=7421|")];
        assert_eq!(plan(&mixed, &[windows.clone(), glides]), Vec::<usize>::new());
        // Windows' alone, and one the registry doesn't have.
        assert_eq!(plan(&mixed[..1], std::slice::from_ref(&windows)), Vec::<usize>::new());
        assert_eq!(plan(&[], &[windows]), Vec::<usize>::new());
    }

    #[test]
    fn viewer_rules() {
        let exe = r"C:\Users\me\AppData\Local\Glide\glide-client.exe";
        let mut gp = rule("gp", false, PROTO_TCP, "*", PROFILE_PRIVATE, exe);
        gp.source = Source::Policy;
        let rules = vec![
            rule(VIEWER_RULE, true, PROTO_TCP, "", PROFILE_PRIVATE | PROFILE_DOMAIN, exe),
            rule("domain only", true, PROTO_TCP, "7420", PROFILE_DOMAIN, exe),
            rule("other port", true, PROTO_TCP, "7421", PROFILE_PRIVATE, exe),
            rule("public allow", true, PROTO_TCP, "*", PROFILE_PUBLIC, exe),
            rule("public block", false, 17, "*", PROFILE_PUBLIC, exe),
            rule(VIEWER_RULE, true, PROTO_TCP, "", PROFILE_PRIVATE, r"C:\old\glide-client.exe"),
            rule("other app", false, PROTO_TCP, "*", PROFILE_PRIVATE, r"C:\old\glide-client.exe"),
            gp,
        ];
        assert_eq!(viewer_check(&rules, exe, 7420, true), FirewallStatus { allow: 2, block: 1, public: true });
        assert_eq!(viewer_check(&[], exe, 7420, false), FirewallStatus::default());
    }

    #[test]
    fn port_lists() {
        assert!(ports_include("", 1) && ports_include("*", 1) && ports_include(" Any ", 1));
        assert!(ports_include("7000-7100, 7421", 7421) && ports_include("7000-7100,7421", 7000) && ports_include("7000-7100", 7100));
        assert!(!ports_include("7000-7100", 7101) && !ports_include("RPC,RPC-EPMap", 135) && !ports_include("7100-7000", 7050));
    }
}
