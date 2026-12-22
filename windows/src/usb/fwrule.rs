//! Glide's firewall rule for usbipd (USB_REDIRECTION.md §4.2), sans-IO: what the rule is, and
//! whether the rule Windows has is in effect. usbipd listens on every interface with no
//! authentication and its installer allows the local subnet in, so Glide adds an inbound **block**
//! rule for usbipd's program before it binds anything, checks it before every attach, and warns
//! whenever a device is bound without it. Windows Firewall applies block rules before allow rules;
//! loopback isn't filtered by them. `win::usb` reads and writes the rule (`INetFwPolicy2`).
//!
//! With WSL, `usbipd attach --wsl` connects from the WSL subnet, so the user may choose a rule
//! that blocks every remote address except that subnet ("Keep WSL working"); the subnet can change
//! at each boot, and the check says when it moved. While WSL is stopped nothing on this PC owns
//! that subnet, so a network numbered over it could reach usbipd: the check says so (a hint, with
//! Repair) but doesn't refuse, since WSL needs the exemption back the moment it starts.

use std::net::{Ipv4Addr, Ipv6Addr};

/// The rule's name (Glide never edits or deletes usbipd's own `usbipd` rule).
pub const RULE_NAME: &str = "Glide: keep usbipd local";
pub const RULE_DESCRIPTION: &str = "Added by Glide: stops other computers from reaching usbipd-win's USB sharing port. This PC's own programs (Glide included) still reach it over loopback.";
/// Every IPv6 address, as a `RemoteAddresses` range.
const V6_ALL: &str = "::-ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff";
/// Widest IPv4 subnet a WSL exemption may leave open (`/16`, 65,536 addresses; Hyper-V's WSL
/// switch allocates `/20` by default). Anything wider (e.g. `/1` or `/8`) is refused even if it
/// looks like one aligned subnet.
pub const MIN_EXEMPT_PREFIX: u8 = 16;

/// Which remote addresses the rule blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Remote {
    /// Every remote address (`*`): `usbipd attach --wsl` stops working.
    All,
    /// Every remote address except this IPv4 subnet (WSL's adapter): "Keep WSL working".
    AllExcept(Ipv4Addr, u8),
}

/// The WSL choice the setup step offers (§4.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WslChoice {
    /// No WSL found, or "Block everything".
    BlockAll,
    /// "Keep WSL working".
    KeepWsl,
}

impl WslChoice {
    pub fn arg(self) -> &'static str {
        match self {
            WslChoice::BlockAll => "block",
            WslChoice::KeepWsl => "keep-wsl",
        }
    }

    pub fn from_arg(s: &str) -> Option<WslChoice> {
        match s {
            "block" => Some(WslChoice::BlockAll),
            "keep-wsl" => Some(WslChoice::KeepWsl),
            _ => None,
        }
    }
}

fn mask(prefix: u8) -> u32 {
    if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - u32::from(prefix.min(32)))
    }
}

/// The subnet an address with this prefix length is on.
pub fn subnet(addr: Ipv4Addr, prefix: u8) -> (Ipv4Addr, u8) {
    (Ipv4Addr::from(u32::from(addr) & mask(prefix)), prefix.min(32))
}

/// Inclusive `(first, last)` IPv4 range of an adapter's `(addr, prefix)`. Prefix 0 or > 32
/// (unspecified `OnLinkPrefixLength` on some tunnel adapters) is treated as `/32`, so it checks
/// the adapter's own address without matching every IPv4 address.
fn adapter_range(addr: Ipv4Addr, prefix: u8) -> (u32, u32) {
    let p = if (1..=32).contains(&prefix) { prefix } else { 32 };
    let m = mask(p);
    let lo = u32::from(addr) & m;
    (lo, lo | !m)
}

/// True when any adapter subnet in `others` shares at least one IPv4 address with `[lo, hi]`.
pub fn range_overlaps(lo: u32, hi: u32, others: &[(Ipv4Addr, u8)]) -> bool {
    others.iter().any(|&(a, p)| {
        let (olo, ohi) = adapter_range(a, p);
        lo <= ohi && olo <= hi
    })
}

/// True when any adapter subnet in `others` overlaps `(net, prefix)`.
pub fn subnet_overlaps(net: Ipv4Addr, prefix: u8, others: &[(Ipv4Addr, u8)]) -> bool {
    let m = mask(prefix);
    let lo = u32::from(net) & m;
    range_overlaps(lo, lo | !m, others)
}

/// Whether WSL's current subnet may safely be exempted in Glide's block rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WslExempt {
    /// WSL is running on a subnet narrow enough (`>= MIN_EXEMPT_PREFIX`) and disjoint from other
    /// active adapters on this PC.
    Subnet(Ipv4Addr, u8),
    /// WSL isn't running (no `vEthernet (WSL…)` adapter).
    NotRunning,
    /// WSL's subnet overlaps another active network on this PC (or is wider than `MIN_EXEMPT_PREFIX`).
    Overlaps,
    /// Windows couldn't report the adapter list (`GetAdaptersAddresses` failed).
    Unreadable,
}

/// This PC's IPv4 adapter subnets, split into WSL's adapter and active non-WSL, non-loopback
/// adapters (`win::usb_setup::adapters`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Adapters {
    /// WSL's current IPv4 address and prefix (`vEthernet (WSL…)`), if WSL runs.
    pub wsl: Option<(Ipv4Addr, u8)>,
    /// Active non-WSL, non-loopback IPv4 adapter subnets on this PC.
    pub others: Vec<(Ipv4Addr, u8)>,
    /// False when Windows couldn't report the adapter list: a block-everything rule is still fine,
    /// but an exempt gap can't be checked for overlap.
    pub readable: bool,
}

impl Adapters {
    pub fn none() -> Adapters {
        Adapters { wsl: None, others: Vec::new(), readable: true }
    }

    pub fn wsl(addr: Ipv4Addr, prefix: u8) -> Adapters {
        Adapters { wsl: Some((addr, prefix)), others: Vec::new(), readable: true }
    }

    pub fn unreadable() -> Adapters {
        Adapters { wsl: None, others: Vec::new(), readable: false }
    }

    pub fn with_others(mut self, others: Vec<(Ipv4Addr, u8)>) -> Adapters {
        self.others = others;
        self
    }

    pub fn wsl_exempt(&self) -> WslExempt {
        if !self.readable {
            return WslExempt::Unreadable;
        }
        let Some((a, p)) = self.wsl else {
            return WslExempt::NotRunning;
        };
        if !(MIN_EXEMPT_PREFIX..=32).contains(&p) || subnet_overlaps(a, p, &self.others) {
            return WslExempt::Overlaps;
        }
        let (net, p) = subnet(a, p);
        WslExempt::Subnet(net, p)
    }
}

/// The rule's `RemoteAddresses` value.
pub fn remote_addresses(r: Remote) -> String {
    match r {
        Remote::All => "*".into(),
        Remote::AllExcept(net, prefix) => {
            let lo = u32::from(net) & mask(prefix);
            let hi = lo | !mask(prefix);
            let mut parts = Vec::new();
            if lo > 0 {
                parts.push(format!("{}-{}", Ipv4Addr::from(0u32), Ipv4Addr::from(lo - 1)));
            }
            if hi < u32::MAX {
                parts.push(format!("{}-{}", Ipv4Addr::from(hi + 1), Ipv4Addr::from(u32::MAX)));
            }
            parts.push(V6_ALL.into());
            parts.join(",")
        }
    }
}

/// The IPv4 ranges a `RemoteAddresses` value names (`*` / `Any` is everything). None if it uses a
/// form this check doesn't read (keywords such as `LocalSubnet`).
fn v4_ranges(remote: &str) -> Option<Vec<(u32, u32)>> {
    let mut out = Vec::new();
    for part in remote.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        if part == "*" || part.eq_ignore_ascii_case("any") {
            return Some(vec![(0, u32::MAX)]);
        }
        if part.contains(':') {
            continue; // IPv6
        }
        let range = if let Some((a, b)) = part.split_once('-') {
            (u32::from(a.trim().parse::<Ipv4Addr>().ok()?), u32::from(b.trim().parse::<Ipv4Addr>().ok()?))
        } else if let Some((a, p)) = part.split_once('/') {
            let a = u32::from(a.parse::<Ipv4Addr>().ok()?);
            let m = if let Ok(n) = p.parse::<u8>() { mask(n) } else { u32::from(p.parse::<Ipv4Addr>().ok()?) };
            (a & m, (a & m) | !m)
        } else {
            let a = u32::from(part.parse::<Ipv4Addr>().ok()?);
            (a, a)
        };
        out.push(range);
    }
    out.sort();
    Some(out)
}

/// Whether a `RemoteAddresses` value covers every IPv6 address (`*`, `::/0`, the full range, or
/// ranges that add up to it). A rule that blocks only IPv4 would leave usbipd's listener reachable
/// over IPv6 (link-local included) if it listens on both.
fn v6_full(remote: &str) -> bool {
    let mut ranges: Vec<(u128, u128)> = Vec::new();
    for part in remote.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        if part == "*" || part.eq_ignore_ascii_case("any") {
            return true;
        }
        if !part.contains(':') {
            continue; // IPv4, or a keyword (v4_ranges refuses those)
        }
        let v6 = |a: &str| a.trim().parse::<Ipv6Addr>().ok().map(u128::from);
        let r = if let Some((a, b)) = part.split_once('-') {
            (v6(a), v6(b))
        } else if let Some((a, p)) = part.split_once('/') {
            match (v6(a), p.trim().parse::<u32>().ok().filter(|p| *p <= 128)) {
                (Some(a), Some(p)) => {
                    let m = if p == 0 { 0 } else { u128::MAX << (128 - p) };
                    (Some(a & m), Some((a & m) | !m))
                }
                _ => (None, None),
            }
        } else {
            (v6(part), v6(part))
        };
        match r {
            (Some(a), Some(b)) if a <= b => ranges.push((a, b)),
            _ => return false,
        }
    }
    ranges.sort();
    let mut next: u128 = 0;
    for (a, b) in ranges {
        if a > next {
            return false;
        }
        if b == u128::MAX {
            return true;
        }
        next = next.max(b + 1);
    }
    false
}

/// What a rule's `RemoteAddresses` leaves out of IPv4: None when it covers every address, else
/// the one gap (first, last). `Err` for anything else (several gaps, an unreadable form).
fn v4_gap(remote: &str) -> Result<Option<(u32, u32)>, ()> {
    let ranges = v4_ranges(remote).ok_or(())?;
    let mut next: u64 = 0;
    let mut gap = None;
    for (a, b) in ranges {
        if u64::from(a) > next {
            if gap.is_some() {
                return Err(());
            }
            gap = Some((next as u32, a - 1));
        }
        next = next.max(u64::from(b) + 1);
    }
    if next <= u64::from(u32::MAX) {
        if gap.is_some() {
            return Err(());
        }
        gap = Some((next as u32, u32::MAX));
    }
    Ok(gap)
}

/// A firewall rule as far as this check needs it (read through `INetFwRule`): every field that
/// could narrow what a block rule blocks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleView {
    pub enabled: bool,
    pub inbound: bool,
    pub allow: bool,
    /// The program path, environment variables expanded.
    pub app: String,
    /// `ServiceName`: empty or `*` for every service.
    pub service: String,
    /// IP protocol number (`firewall::PROTO_ANY` for any).
    pub protocol: i32,
    pub local_ports: String,
    pub local_addresses: String,
    /// `InterfaceTypes` (`All`, or a list such as `Lan,Wireless`).
    pub interface_types: String,
    /// The rule names particular interfaces (`Interfaces` isn't empty).
    pub interfaces: bool,
    /// `NET_FW_PROFILE_TYPE2` bits.
    pub profiles: u32,
    pub remote_addresses: String,
    /// Every property read back without an error (a rule Windows can't fully report doesn't
    /// count).
    pub readable: bool,
}

impl RuleView {
    /// The rule Glide adds (`win::usb_setup`), as the check expects to read it back.
    pub fn glide(app: &str, remote: Remote) -> RuleView {
        RuleView {
            enabled: true,
            inbound: true,
            allow: false,
            app: app.into(),
            service: String::new(),
            protocol: crate::firewall::PROTO_ANY,
            local_ports: "*".into(),
            local_addresses: "*".into(),
            interface_types: "All".into(),
            interfaces: false,
            profiles: crate::firewall::PROFILE_ALL,
            remote_addresses: remote_addresses(remote),
            readable: true,
        }
    }
}

/// "Every": empty or `*`.
fn every(s: &str) -> bool {
    matches!(s.trim(), "" | "*")
}

/// Windows Firewall's state for the current network's profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Firewall {
    /// On for every current profile.
    pub on: bool,
    /// Group Policy overrides local rules (`NET_FW_MODIFY_STATE_GP_OVERRIDE`): Glide's rule,
    /// though present, isn't applied.
    pub gp_override: bool,
    /// Another firewall product is registered with Windows Security (`INetFwProducts`): it may be
    /// in charge, and Glide can't check it.
    pub third_party: bool,
}

impl Firewall {
    pub const ON: Firewall = Firewall { on: true, gp_override: false, third_party: false };
}

/// Whether Glide's rule keeps usbipd local now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleStatus {
    Effective,
    /// No rule named `RULE_NAME`.
    Missing,
    /// The rule is there but doesn't do its job (disabled, an allow rule, another program, not
    /// every profile, a gap that isn't WSL's subnet).
    Wrong(String),
    /// "Keep WSL working", and WSL runs on another subnet than the one the rule lets in.
    WslMoved,
    /// "Keep WSL working", WSL runs, and the rule blocks everything (it was made while WSL
    /// wasn't running): usbipd is protected, WSL just can't reach it until Repair.
    WslBlocked,
    /// The rule lets in one subnet (WSL's, when it was made) and WSL isn't running, so no adapter
    /// on this PC owns it: a network that uses those addresses could reach usbipd. Attaching goes
    /// on (a hint offers Repair, which blocks everything until WSL runs again) as long as no active
    /// adapter on this PC overlaps it; refusing would break WSL users each time WSL stops.
    WslStopped,
    /// Another active network adapter on this PC overlaps the subnet the rule lets in for WSL
    /// (whether WSL is running or stopped): hosts on that network can reach usbipd right now.
    /// Attaching is refused and shared devices warn, with Repair (which blocks everything while
    /// the overlap exists).
    WslOverlap,
    /// Windows Firewall is off for the current network's profile.
    FirewallOff,
    /// Another firewall product is registered: Glide can't check what it lets in.
    CantCheck,
}

impl RuleStatus {
    /// Attaching goes ahead and nothing warns. The rule keeps usbipd local, except for
    /// `WslStopped`: WSL's unowned subnet still gets in, an accepted trade-off that only a hint
    /// mentions (USB_REDIRECTION.md §4.2).
    pub fn ok(&self) -> bool {
        matches!(self, RuleStatus::Effective | RuleStatus::WslBlocked | RuleStatus::WslStopped)
    }

    /// Whether Repair (re-adding the rule) can fix it: not when Windows Firewall is off or
    /// another firewall is in charge, where the only fix Glide offers is to stop sharing.
    pub fn repairable(&self) -> bool {
        !matches!(self, RuleStatus::FirewallOff | RuleStatus::CantCheck)
    }

    /// The USB devices menu's hint (with Repair) when `shared` devices are bound: `WslStopped`
    /// only matters while something is shared (nothing else is exposed through usbipd).
    pub fn menu_hint(&self, shared: usize) -> Option<&'static str> {
        self.hint().filter(|_| shared > 0 || *self != RuleStatus::WslStopped)
    }

    /// A note that doesn't block anything, or None.
    pub fn hint(&self) -> Option<&'static str> {
        match self {
            RuleStatus::WslBlocked => Some("WSL can't reach usbipd until you Repair"),
            RuleStatus::WslStopped => Some("WSL isn't running, but its network can still reach usbipd until you Repair"),
            _ => None,
        }
    }

    /// For the attach refusal and the warning.
    pub fn describe(&self) -> String {
        match self {
            RuleStatus::Effective => "usbipd is reachable from this PC only".into(),
            RuleStatus::Missing => "Glide's firewall rule for usbipd is missing, so other computers on the network can take a shared USB device".into(),
            RuleStatus::Wrong(why) => format!("Glide's firewall rule for usbipd doesn't protect it ({why})"),
            RuleStatus::WslMoved => "WSL's network changed since Glide's firewall rule for usbipd was made".into(),
            RuleStatus::WslBlocked => "usbipd is reachable from this PC only; WSL can't reach it until you Repair".into(),
            RuleStatus::WslStopped => "WSL isn't running, but Glide's firewall rule for usbipd still lets in WSL's network, which another network could use until you Repair".into(),
            RuleStatus::WslOverlap => "another network on this PC overlaps the subnet Glide's firewall rule lets in for WSL".into(),
            RuleStatus::FirewallOff => "Windows Firewall is off for this network, so Glide can't keep usbipd local".into(),
            RuleStatus::CantCheck => "another firewall program is installed, and Glide can't check that it keeps usbipd local".into(),
        }
    }
}

/// `NET_FW_RULE_CATEGORY_FIREWALL`.
const CATEGORY_FIREWALL: i32 = 2;

/// Whether a product registered with Windows Security (`INetFwProducts`) with these rule
/// categories may be the firewall in charge: only one registered for the firewall category.
/// None (unreadable): assume it is.
pub fn firewall_product(categories: Option<&[i32]>) -> bool {
    categories.is_none_or(|c| c.contains(&CATEGORY_FIREWALL))
}

/// Are `rules` (every rule named `RULE_NAME`) in effect for usbipd at `usbipd_exe`?
/// `firewall`: Windows Firewall's state. `adapters`: WSL's current subnet (if WSL runs) and other
/// active non-loopback adapters on this PC. `keep_wsl`: the user chose "Keep WSL working" (a rule
/// that blocks everything while WSL runs on a non-overlapping subnet is then out of date). More
/// than one rule by that name is wrong (Repair replaces them with one): a copy someone else made
/// could look right while the one that counts doesn't.
pub fn check(rules: &[RuleView], usbipd_exe: &str, firewall: Firewall, adapters: &Adapters, keep_wsl: bool) -> RuleStatus {
    if firewall.third_party {
        return RuleStatus::CantCheck;
    }
    if firewall.gp_override {
        return RuleStatus::Wrong("Group Policy doesn't apply local firewall rules".into());
    }
    let r = match rules {
        [] => return RuleStatus::Missing,
        [r] => r,
        _ => return RuleStatus::Wrong("there is more than one rule by its name".into()),
    };
    if !r.readable {
        return RuleStatus::Wrong("Windows Firewall can't report all of it".into());
    }
    if !r.enabled {
        return RuleStatus::Wrong("it is turned off".into());
    }
    if !r.inbound || r.allow {
        return RuleStatus::Wrong("it isn't an inbound block rule".into());
    }
    if !r.app.eq_ignore_ascii_case(usbipd_exe) {
        return RuleStatus::Wrong("it names another program".into());
    }
    if r.profiles & crate::firewall::PROFILE_ALL != crate::firewall::PROFILE_ALL {
        return RuleStatus::Wrong("it doesn't cover every network profile".into());
    }
    if !every(&r.service) {
        return RuleStatus::Wrong("it names a service".into());
    }
    if r.protocol != crate::firewall::PROTO_ANY || !every(&r.local_ports) {
        return RuleStatus::Wrong("it doesn't cover every protocol and port".into());
    }
    if !every(&r.local_addresses) || r.interfaces || !r.interface_types.trim().eq_ignore_ascii_case("All") {
        return RuleStatus::Wrong("it doesn't cover every network interface and address".into());
    }
    // The rule lets in a subnet that no running WSL owns (WslStopped), or that overlaps another
    // active adapter on this PC (WslOverlap).
    let mut unowned_gap = false;
    let mut overlap_gap = false;
    match v4_gap(&r.remote_addresses) {
        Ok(None) if keep_wsl && adapters.wsl.is_some() => {
            if !v6_full(&r.remote_addresses) {
                return RuleStatus::Wrong("it doesn't block every IPv6 address".into());
            }
            if !firewall.on {
                return RuleStatus::FirewallOff;
            }
            // Only offer Repair to re-open WSL when WSL's subnet can actually be exempted safely.
            return if matches!(adapters.wsl_exempt(), WslExempt::Subnet(_, _)) {
                RuleStatus::WslBlocked
            } else {
                RuleStatus::Effective
            };
        }
        Ok(None) => {}
        Ok(Some((lo, hi))) => {
            let gap_prefix = 32 - (hi - lo).checked_add(1).map_or(32, |n| n.trailing_zeros()) as u8;
            let is_subnet = (hi - lo).wrapping_add(1).is_power_of_two() && lo & !mask(gap_prefix) == 0;
            if !is_subnet {
                return RuleStatus::Wrong("it lets in more than WSL's subnet".into());
            }
            if gap_prefix < MIN_EXEMPT_PREFIX {
                return RuleStatus::Wrong("its exempt subnet is too wide".into());
            }
            if !adapters.readable {
                return RuleStatus::Wrong("couldn't check this PC's network adapters".into());
            }
            if range_overlaps(lo, hi, &adapters.others) {
                overlap_gap = true;
            } else {
                // WSL not running: the gap is the subnet it last had, and nothing on this PC owns it
                // now. Not refused (WSL needs it back when it starts), but hinted (WslStopped).
                // Running on another subnet: Repair.
                match adapters.wsl.map(|(a, p)| subnet(a, p)) {
                    Some((net, p)) if u32::from(net) == lo && p == gap_prefix => {}
                    None => unowned_gap = true,
                    Some(_) => return RuleStatus::WslMoved,
                }
            }
        }
        Err(()) => return RuleStatus::Wrong("it doesn't block every remote address".into()),
    }
    if !v6_full(&r.remote_addresses) {
        return RuleStatus::Wrong("it doesn't block every IPv6 address".into());
    }
    if !firewall.on {
        return RuleStatus::FirewallOff;
    }
    if overlap_gap {
        return RuleStatus::WslOverlap;
    }
    if unowned_gap {
        return RuleStatus::WslStopped;
    }
    RuleStatus::Effective
}

/// The warning for devices shared without the rule in effect (§4.2 rule 3), or None.
pub fn bound_warning(shared: usize, status: &RuleStatus) -> Option<String> {
    if shared == 0 || status.ok() {
        return None;
    }
    let n = if shared == 1 { "A USB device is".to_string() } else { format!("{shared} USB devices are") };
    let what = match status {
        RuleStatus::FirewallOff => "Turn Windows Firewall on, or stop sharing.",
        RuleStatus::CantCheck => "Stop sharing unless that firewall blocks usbipd from other computers.",
        _ => "Repair, or stop sharing.",
    };
    Some(format!("{n} shared with usbipd on this PC, and {}. {what}", status.describe()))
}

/// Windows Firewall as `replace` needs it. A rule that `replace` was given or added is a stored
/// block rule until it is removed, whatever name it has.
pub trait RuleStore {
    type Rule;
    /// Every rule of Glide's for usbipd, those a failed run left under a temporary name included.
    fn existing(&mut self) -> Result<Vec<Self::Rule>, String>;
    /// Adds the new rule under a temporary name, and reads it back as Windows stored it.
    fn add(&mut self) -> Result<Self::Rule, String>;
    /// The stored rule does its job.
    fn verify(&mut self, r: &Self::Rule) -> Result<(), String>;
    /// Gives it its real name (`RULE_NAME`).
    fn name(&mut self, r: &Self::Rule) -> Result<(), String>;
    /// Removes a rule (logged when it can't be; the caller looks for what is left).
    fn remove(&mut self, r: Self::Rule);
}

/// Replaces Glide's rules for usbipd with a new one. A shared device is open to the network when no
/// rule blocks it, so nothing is removed until the new rule is stored, checked and named, and on a
/// failure everything stays: a block rule too many keeps other computers out all the same, and the
/// next run replaces them all. This is about the stored rules: Windows may take a moment to apply
/// a new one.
pub fn replace<S: RuleStore>(s: &mut S) -> Result<(), String> {
    let old = s.existing()?;
    let new = s.add()?;
    s.verify(&new)?;
    s.name(&new)?;
    for r in old {
        s.remove(r);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rules by name; the step named in `fail` fails.
    #[derive(Default)]
    struct Fake {
        rules: Vec<(u32, &'static str)>,
        next: u32,
        fail: &'static str,
        /// Fewest rules there at any point after a change.
        fewest: usize,
    }

    impl Fake {
        fn step(&mut self, name: &str) -> Result<(), String> {
            if self.fail == name { Err(format!("{name} failed")) } else { Ok(()) }
        }
    }

    impl RuleStore for Fake {
        type Rule = u32;
        fn existing(&mut self) -> Result<Vec<u32>, String> {
            self.step("existing")?;
            Ok(self.rules.iter().map(|r| r.0).collect())
        }
        fn add(&mut self) -> Result<u32, String> {
            self.step("add")?;
            self.next += 1;
            self.rules.push((self.next, "temporary"));
            // Added, but it can't be read back.
            self.step("read back")?;
            Ok(self.next)
        }
        fn verify(&mut self, _: &u32) -> Result<(), String> {
            self.step("verify")
        }
        fn name(&mut self, r: &u32) -> Result<(), String> {
            self.step("name")?;
            self.rules.iter_mut().find(|x| x.0 == *r).unwrap().1 = RULE_NAME;
            Ok(())
        }
        fn remove(&mut self, r: u32) {
            if self.step("remove").is_ok() {
                self.rules.retain(|x| x.0 != r);
            }
            self.fewest = self.fewest.min(self.rules.len());
        }
    }

    #[test]
    fn replacing_the_rule_never_leaves_usbipd_open() {
        for fail in ["", "existing", "add", "read back", "verify", "name", "remove"] {
            let mut f = Fake { rules: vec![(1, RULE_NAME)], next: 1, fail, fewest: usize::MAX };
            let r = replace(&mut f);
            assert_eq!(r.is_ok(), matches!(fail, "" | "remove"), "{fail}");
            assert!(!f.rules.is_empty() && f.fewest >= 1, "{fail}: nothing blocks usbipd");
            assert!(r.is_ok() || f.rules.contains(&(1, RULE_NAME)), "{fail}: the old rule went");
            // The next run recovers, whatever was left.
            f.fail = "";
            assert_eq!(replace(&mut f), Ok(()));
            assert_eq!(f.rules, vec![(f.next, RULE_NAME)], "{fail}");
            assert!(f.fewest >= 1, "{fail}");
        }
        // Only a temporary rule is left of an older version's failed run: it goes last too.
        let mut f = Fake { rules: vec![(1, "temporary")], next: 1, fail: "verify", fewest: usize::MAX };
        assert!(replace(&mut f).is_err());
        assert!(f.rules.contains(&(1, "temporary")));
    }

    const EXE: &str = r"C:\Program Files\usbipd-win\usbipd.exe";

    fn rule(remote: &str) -> RuleView {
        RuleView { remote_addresses: remote.into(), ..RuleView::glide(EXE, Remote::All) }
    }

    fn one(r: RuleView) -> Vec<RuleView> {
        vec![r]
    }

    #[test]
    fn remote_address_values() {
        assert_eq!(remote_addresses(Remote::All), "*");
        let wsl = Ipv4Addr::new(172, 27, 80, 1);
        let (net, p) = subnet(wsl, 20);
        assert_eq!((net, p), (Ipv4Addr::new(172, 27, 80, 0), 20));
        assert_eq!(remote_addresses(Remote::AllExcept(net, p)), format!("0.0.0.0-172.27.79.255,172.27.96.0-255.255.255.255,{V6_ALL}"));
        assert_eq!(remote_addresses(Remote::AllExcept(Ipv4Addr::new(0, 0, 0, 0), 8)), format!("1.0.0.0-255.255.255.255,{V6_ALL}"));
        assert_eq!(WslChoice::from_arg(WslChoice::KeepWsl.arg()), Some(WslChoice::KeepWsl));
        assert_eq!(WslChoice::from_arg("x"), None);
    }

    #[test]
    fn rule_checks() {
        let no_net = Adapters::none();
        assert_eq!(check(&[], EXE, Firewall::ON, &no_net, false), RuleStatus::Missing);
        assert_eq!(check(&one(rule("*")), EXE, Firewall::ON, &no_net, false), RuleStatus::Effective);
        assert_eq!(check(&one(rule("*")), &EXE.to_uppercase(), Firewall::ON, &no_net, false), RuleStatus::Effective);
        assert_eq!(check(&one(rule("*")), EXE, Firewall { on: false, ..Firewall::ON }, &no_net, false), RuleStatus::FirewallOff);
        assert!(matches!(check(&one(RuleView { enabled: false, ..rule("*") }), EXE, Firewall::ON, &no_net, false), RuleStatus::Wrong(_)));
        assert!(matches!(check(&one(RuleView { allow: true, ..rule("*") }), EXE, Firewall::ON, &no_net, false), RuleStatus::Wrong(_)));
        assert!(matches!(check(&one(RuleView { profiles: 3, ..rule("*") }), EXE, Firewall::ON, &no_net, false), RuleStatus::Wrong(_)));
        assert!(matches!(check(&one(rule("*")), r"C:\other.exe", Firewall::ON, &no_net, false), RuleStatus::Wrong(_)));
        assert!(matches!(check(&one(rule("LocalSubnet")), EXE, Firewall::ON, &no_net, false), RuleStatus::Wrong(_)));
        // Keep WSL working: in effect while the gap is WSL's current subnet; Windows may write
        // the ranges in another order or as a prefix.
        let wsl_addr = Ipv4Addr::new(172, 27, 80, 1);
        let wsl = Adapters::wsl(wsl_addr, 20).with_others(vec![(Ipv4Addr::new(192, 168, 1, 5), 24)]);
        let keep = remote_addresses(Remote::AllExcept(Ipv4Addr::new(172, 27, 80, 0), 20));
        assert_eq!(check(&one(rule(&keep)), EXE, Firewall::ON, &wsl, false), RuleStatus::Effective);
        let reordered = format!("{V6_ALL}, 172.27.96.0-255.255.255.255, 0.0.0.0/255.0.0.0, 1.0.0.0-172.27.79.255");
        assert_eq!(check(&one(rule(&reordered)), EXE, Firewall::ON, &wsl, false), RuleStatus::Effective);
        assert_eq!(check(&one(rule(&keep)), EXE, Firewall::ON, &Adapters::wsl(Ipv4Addr::new(172, 30, 0, 1), 20), true), RuleStatus::WslMoved);
        // WSL stopped (#123): nothing on this PC owns the exempt subnet, and no active adapter
        // overlaps it. Not refused, but hinted with Repair, whatever usb_keep_wsl says; no warning
        // for shared devices.
        let disjoint = Adapters::none().with_others(vec![
            (Ipv4Addr::new(192, 168, 1, 5), 24),
            (Ipv4Addr::new(172, 27, 96, 1), 20), // adjacent above
            (Ipv4Addr::new(172, 27, 79, 255), 24), // adjacent below
            (Ipv4Addr::new(100, 64, 1, 2), 0), // bogus /0 treated as /32
        ]);
        for keep_wsl in [true, false] {
            let stopped = check(&one(rule(&keep)), EXE, Firewall::ON, &disjoint, keep_wsl);
            assert_eq!(stopped, RuleStatus::WslStopped, "keep_wsl {keep_wsl}");
            assert!(stopped.ok() && stopped.repairable() && bound_warning(1, &stopped).is_none());
            assert!(stopped.hint().is_some_and(|h| h.contains("Repair")), "{:?}", stopped.hint());
            // In the menu only while something is shared; WslBlocked's hint shows regardless.
            assert_eq!(stopped.menu_hint(0), None);
            assert_eq!(stopped.menu_hint(1), stopped.hint());
        }
        assert_eq!(RuleStatus::WslBlocked.menu_hint(0), RuleStatus::WslBlocked.hint());
        assert_eq!(RuleStatus::Effective.menu_hint(3), None);
        assert_eq!(check(&one(rule(&keep)), EXE, Firewall { on: false, ..Firewall::ON }, &no_net, true), RuleStatus::FirewallOff, "firewall off comes first");
        assert!(matches!(check(&one(rule(&keep.replace("ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff", "ffff::"))), EXE, Firewall::ON, &no_net, true), RuleStatus::Wrong(_)), "IPv6 still checked");
        // A gap that isn't one subnet, or two gaps: wrong.
        assert!(matches!(check(&one(rule("0.0.0.0-9.255.255.255,11.0.0.1-255.255.255.255")), EXE, Firewall::ON, &no_net, false), RuleStatus::Wrong(_)));
        assert!(matches!(check(&one(rule("0.0.0.0-9.255.255.255,11.0.0.0-11.255.255.255,13.0.0.0-255.255.255.255")), EXE, Firewall::ON, &no_net, false), RuleStatus::Wrong(_)));
        assert!(matches!(check(&one(rule("10.0.0.1")), EXE, Firewall::ON, &no_net, false), RuleStatus::Wrong(_)));
        // Anything that narrows the block: wrong.
        assert_eq!(check(&one(RuleView { local_ports: String::new(), local_addresses: String::new(), ..rule("*") }), EXE, Firewall::ON, &no_net, false), RuleStatus::Effective);
        for narrowed in [
            RuleView { protocol: 6, ..rule("*") },
            RuleView { protocol: 6, local_ports: "3240".into(), ..rule("*") },
            RuleView { local_addresses: "192.168.1.5".into(), ..rule("*") },
            RuleView { interface_types: "Wireless".into(), ..rule("*") },
            RuleView { interfaces: true, ..rule("*") },
            RuleView { service: "other".into(), ..rule("*") },
        ] {
            assert!(matches!(check(&one(narrowed.clone()), EXE, Firewall::ON, &no_net, false), RuleStatus::Wrong(_)), "{narrowed:?}");
        }
        assert!(matches!(check(&[rule("*"), rule("*")], EXE, Firewall::ON, &no_net, false), RuleStatus::Wrong(_)), "two rules by the name");
        // Group Policy overriding local rules: wrong, even with the rule in place.
        assert!(matches!(check(&one(rule("*")), EXE, Firewall { gp_override: true, ..Firewall::ON }, &no_net, false), RuleStatus::Wrong(w) if w.contains("Group Policy")));
        // Another firewall product: can't check, whatever the rules say.
        assert_eq!(check(&one(rule("*")), EXE, Firewall { third_party: true, ..Firewall::ON }, &no_net, false), RuleStatus::CantCheck);
        assert!(!RuleStatus::CantCheck.ok() && bound_warning(1, &RuleStatus::CantCheck).is_some());
        assert!(!RuleStatus::CantCheck.repairable() && !RuleStatus::FirewallOff.repairable());
        // Only a product registered for the firewall category (2) counts; unreadable: it does.
        assert!(firewall_product(Some(&[0, 2])) && firewall_product(None));
        assert!(!firewall_product(Some(&[0, 1, 3])) && !firewall_product(Some(&[])));
        assert!(RuleStatus::Missing.repairable() && RuleStatus::WslMoved.repairable() && RuleStatus::Effective.hint().is_none());
        // A property Windows couldn't report: the rule doesn't count.
        assert!(matches!(check(&one(RuleView { readable: false, ..rule("*") }), EXE, Firewall::ON, &no_net, false), RuleStatus::Wrong(_)));
        // "Keep WSL working" with a block-everything rule (made while WSL wasn't running): out of
        // date once WSL runs; fine while it doesn't, or if the user chose to block WSL.
        let blocked = check(&one(rule("*")), EXE, Firewall::ON, &wsl, true);
        assert_eq!(blocked, RuleStatus::WslBlocked);
        assert!(blocked.ok() && blocked.hint().is_some() && bound_warning(1, &blocked).is_none(), "protected: a hint, no warning");
        assert_eq!(check(&one(rule("*")), EXE, Firewall { on: false, ..Firewall::ON }, &wsl, true), RuleStatus::FirewallOff);
        assert_eq!(check(&one(rule("*")), EXE, Firewall::ON, &no_net, true), RuleStatus::Effective);
        assert_eq!(check(&one(rule("*")), EXE, Firewall::ON, &wsl, false), RuleStatus::Effective);
    }

    #[test]
    fn overlap_and_exempt_cap() {
        let wsl_addr = Ipv4Addr::new(172, 27, 80, 1);
        let keep = remote_addresses(Remote::AllExcept(Ipv4Addr::new(172, 27, 80, 0), 20));
        // Live overlap (#128): refuses attach and warns, whether WSL is stopped or running, and
        // for exact match, subset, superset, or /32 (and bogus /0) inside the exempt subnet.
        for other in [
            (Ipv4Addr::new(172, 27, 80, 42), 20), // exact subnet
            (Ipv4Addr::new(172, 27, 85, 10), 24), // subset
            (Ipv4Addr::new(172, 27, 0, 5), 16),   // superset
            (Ipv4Addr::new(172, 27, 95, 254), 32), // /32 at top edge
            (Ipv4Addr::new(172, 27, 80, 5), 0),   // unspecified prefix, host inside gap
        ] {
            for net in [
                Adapters::none().with_others(vec![other]),
                Adapters::wsl(wsl_addr, 20).with_others(vec![other]),
                Adapters::wsl(Ipv4Addr::new(172, 30, 0, 1), 20).with_others(vec![other]),
            ] {
                let s = check(&one(rule(&keep)), EXE, Firewall::ON, &net, true);
                assert_eq!(s, RuleStatus::WslOverlap, "other {other:?}, wsl {:?}", net.wsl);
                assert!(!s.ok() && s.repairable() && bound_warning(1, &s).is_some());
            }
        }
        // Firewall off still beats WslOverlap (Repair can't turn Windows Firewall on).
        let overlap_net = Adapters::none().with_others(vec![(Ipv4Addr::new(172, 27, 85, 10), 24)]);
        assert_eq!(check(&one(rule(&keep)), EXE, Firewall { on: false, ..Firewall::ON }, &overlap_net, true), RuleStatus::FirewallOff);
        // After Repair wrote `*` while WSL overlaps another adapter: Effective (no Repair loop).
        let running_overlap = Adapters::wsl(wsl_addr, 20).with_others(vec![(Ipv4Addr::new(172, 27, 85, 10), 24)]);
        assert_eq!(running_overlap.wsl_exempt(), WslExempt::Overlaps);
        assert_eq!(check(&one(rule("*")), EXE, Firewall::ON, &running_overlap, true), RuleStatus::Effective);
        // Unreadable adapter list: `*` is still Effective, an exempt gap fails closed.
        let bad = Adapters::unreadable();
        assert_eq!(bad.wsl_exempt(), WslExempt::Unreadable);
        assert_eq!(check(&one(rule("*")), EXE, Firewall::ON, &bad, true), RuleStatus::Effective);
        assert!(matches!(check(&one(rule(&keep)), EXE, Firewall::ON, &bad, true), RuleStatus::Wrong(w) if w.contains("adapters")));
        // Exempt subnet size cap (#128): wider than /16 is refused, /16 itself is allowed.
        let half = format!("128.0.0.0-255.255.255.255,{V6_ALL}");
        assert!(matches!(check(&one(rule(&half)), EXE, Firewall::ON, &Adapters::none(), false), RuleStatus::Wrong(w) if w.contains("wide")));
        let slash12 = remote_addresses(Remote::AllExcept(Ipv4Addr::new(172, 16, 0, 0), 12));
        assert!(matches!(check(&one(rule(&slash12)), EXE, Firewall::ON, &Adapters::wsl(Ipv4Addr::new(172, 16, 0, 1), 12), true), RuleStatus::Wrong(w) if w.contains("wide")));
        assert_eq!(Adapters::wsl(Ipv4Addr::new(172, 16, 0, 1), 12).wsl_exempt(), WslExempt::Overlaps);
        let slash16 = remote_addresses(Remote::AllExcept(Ipv4Addr::new(172, 27, 0, 0), 16));
        assert_eq!(check(&one(rule(&slash16)), EXE, Firewall::ON, &Adapters::wsl(Ipv4Addr::new(172, 27, 0, 1), 16), true), RuleStatus::Effective);
    }

    #[test]
    fn ipv6_must_be_blocked_too() {
        let v4_all = "0.0.0.0-255.255.255.255";
        let no_net = Adapters::none();
        let v6 = |r: &str| check(&one(rule(r)), EXE, Firewall::ON, &no_net, false);
        assert!(matches!(v6(v4_all), RuleStatus::Wrong(w) if w.contains("IPv6")), "IPv4 only");
        assert!(matches!(v6("0.0.0.0/0"), RuleStatus::Wrong(_)));
        for full in [format!("{v4_all},{V6_ALL}"), format!("{v4_all},::/0"), format!("{v4_all}, ::/1, 8000::/1"), format!("{v4_all},::-7fff:ffff:ffff:ffff:ffff:ffff:ffff:ffff,8000::-ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff")] {
            assert_eq!(v6(&full), RuleStatus::Effective, "{full}");
        }
        for partial in [format!("{v4_all},fe80::/10"), format!("{v4_all},::/1"), format!("{v4_all},::-fe7f:ffff:ffff:ffff:ffff:ffff:ffff:ffff,fec0::-ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff"), format!("{v4_all},::/129"), format!("{v4_all},zz::/0")] {
            assert!(matches!(v6(&partial), RuleStatus::Wrong(_)), "{partial}");
        }
    }

    #[test]
    fn warning() {
        assert_eq!(bound_warning(0, &RuleStatus::Missing), None);
        assert_eq!(bound_warning(2, &RuleStatus::Effective), None);
        let w = bound_warning(2, &RuleStatus::Missing).unwrap();
        assert!(w.starts_with("2 USB devices are shared") && w.contains("missing") && w.ends_with("Repair, or stop sharing."));
        assert!(bound_warning(1, &RuleStatus::FirewallOff).unwrap().starts_with("A USB device is shared"));
    }
}
