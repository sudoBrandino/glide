//! The managed USB policy on Windows (PROTOCOL.md §8.7), sans-IO: `DisableUSBRedirection` and
//! `USBAllowedDevices` in `HKLM`/`HKCU\SOFTWARE\Policies\Glide` (ADMX: packaging/windows/admx).
//! They can only make the viewer stricter:
//!
//! - `DisableUSBRedirection` (REG_DWORD): set to anything but 0 in either scope, USB redirection
//!   is off whatever config `usb_redirection` says (the ClientHello has no bit 18). A value of
//!   another type counts as set (fail closed).
//! - `USBAllowedDevices` (REG_MULTI_SZ): `"VVVV:PPPP"` entries (hex; `PPPP` may be `*`), the
//!   grant's `devices` syntax. Only matching devices can be attached. Set in both scopes, a device
//!   must match both. A value that exists but isn't such a list (another type, a malformed entry)
//!   allows nothing.

use crate::cloud::managed::PolicySource;

pub const DISABLE_VALUE: &str = "DisableUSBRedirection";
pub const ALLOWED_VALUE: &str = "USBAllowedDevices";

/// A device filter: vendor, and product or any (`*`).
type Filter = (u16, Option<u16>);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Policy {
    pub disabled: bool,
    /// One list per scope that sets `USBAllowedDevices`; a device must match each.
    allowed: Vec<Vec<Filter>>,
}

/// One `"VVVV:PPPP"` or `"VVVV:*"` entry.
fn parse_entry(s: &str) -> Option<Filter> {
    let (v, p) = s.trim().split_once(':')?;
    let hex = |x: &str| (x.len() == 4 && x.bytes().all(|b| b.is_ascii_hexdigit())).then(|| u16::from_str_radix(x, 16).ok()).flatten();
    let pid = if p == "*" { None } else { Some(hex(p)?) };
    Some((hex(v)?, pid))
}

/// Reads the policy from `sources` (machine, then user).
pub fn read(sources: &[&dyn PolicySource]) -> Policy {
    let disabled = sources.iter().any(|s| s.exists(DISABLE_VALUE) && s.dword(DISABLE_VALUE) != Some(0));
    let allowed = sources
        .iter()
        .filter(|s| s.exists(ALLOWED_VALUE))
        .map(|s| {
            let entries = s.multi_string(ALLOWED_VALUE).unwrap_or_default();
            // Malformed: allows nothing (an empty list).
            entries.iter().filter(|e| !e.trim().is_empty()).map(|e| parse_entry(e)).collect::<Option<Vec<Filter>>>().unwrap_or_default()
        })
        .collect();
    Policy { disabled, allowed }
}

impl Policy {
    /// May a device with this vendor and product be attached?
    pub fn allows(&self, vid: u16, pid: u16) -> bool {
        !self.disabled && self.allowed.iter().all(|list| list.iter().any(|&(v, p)| v == vid && p.is_none_or(|p| p == pid)))
    }

    /// Some devices are restricted (the picker says why one can't be attached).
    pub fn restricts_devices(&self) -> bool {
        !self.allowed.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::managed::MapSource;

    #[test]
    fn stricter_only() {
        let none = MapSource::default();
        let p = read(&[&none, &none]);
        assert!(!p.disabled && p.allows(0x1050, 0x0407) && !p.restricts_devices());
        let off = MapSource::default().with_dword(DISABLE_VALUE, 1);
        let on = MapSource::default().with_dword(DISABLE_VALUE, 0);
        assert!(read(&[&none, &off]).disabled, "either scope turns it off");
        assert!(read(&[&off, &on]).disabled, "0 in the other scope doesn't turn it back on");
        assert!(!read(&[&on]).disabled);
        assert!(read(&[&MapSource::default().with(DISABLE_VALUE, "0")]).disabled, "another type counts as set");
        assert!(!read(&[&off]).allows(0x1050, 0x0407));
    }

    #[test]
    fn allowed_devices() {
        let yubico = MapSource::default().with_multi(ALLOWED_VALUE, &["1050:*", "076B:3031"]);
        let p = read(&[&yubico]);
        assert!(p.restricts_devices());
        assert!(p.allows(0x1050, 0x0407) && p.allows(0x076b, 0x3031));
        assert!(!p.allows(0x076b, 0x3032) && !p.allows(0x046d, 0xc52b));
        // Both scopes: a device must match both.
        let one = MapSource::default().with_multi(ALLOWED_VALUE, &["1050:0407"]);
        let p = read(&[&yubico, &one]);
        assert!(p.allows(0x1050, 0x0407) && !p.allows(0x1050, 0x0402) && !p.allows(0x076b, 0x3031));
        // Malformed or of another type: nothing.
        for bad in [MapSource::default().with_multi(ALLOWED_VALUE, &["1050:*", "1050"]), MapSource::default().with_multi(ALLOWED_VALUE, &["1050:04070"]), MapSource::default().with(ALLOWED_VALUE, "1050:*"), MapSource::default().with_multi(ALLOWED_VALUE, &[])] {
            assert!(!read(&[&bad]).allows(0x1050, 0x0407), "{bad:?}");
        }
    }
}
