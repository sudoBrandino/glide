//! Which security-key kinds a side may offer (host: `SkCaps`) or enable (viewer: `SkEnable`):
//! its own switch (off by default), and in a Glide Cloud session the grant's `security_keys`
//! permission (docs/ENTERPRISE.md §6.3), which denies everything unless it says otherwise.

use super::proto::SK_KINDS_DEFINED;
use crate::cloud::Permissions;
use crate::protocol::CAP_SECURITY_KEYS;

/// Kinds this build implements. Empty: the protocol and policy are in place, no kind is yet
/// (SECURITY_KEYS.md §9 phase 5 adds `SK_KIND_SSH_AGENT`).
pub const IMPLEMENTED_KINDS: u32 = 0;

/// The kinds `setting` (the viewer's config `security_keys`, the host's `securityKeys.enabled`)
/// and the session allow, before `IMPLEMENTED_KINDS` is applied. `perms` None = a LAN session.
/// Same rule as `mock_host.py sk_policy` and Swift `SecurityKeyPolicy.allowedKinds`
/// (docs/sk-vectors.json "policy").
pub fn allowed_kinds(setting: bool, perms: Option<&Permissions>) -> u32 {
    if !setting {
        return 0;
    }
    match perms {
        None => SK_KINDS_DEFINED,
        Some(p) => p.effective().security_keys.kinds(),
    }
}

/// `kinds` limited to what this build implements.
pub fn implemented(kinds: u32) -> u32 {
    kinds & IMPLEMENTED_KINDS
}

/// The kinds this side may actually use: `allowed_kinds` limited to what is implemented.
pub fn usable_kinds(setting: bool, perms: Option<&Permissions>) -> u32 {
    implemented(allowed_kinds(setting, perms))
}

/// The viewer's ClientHello caps with bit 17 set only when some kind is usable.
pub fn viewer_caps(caps: u32, setting: bool, perms: Option<&Permissions>) -> u32 {
    if usable_kinds(setting, perms) != 0 {
        caps | CAP_SECURITY_KEYS
    } else {
        caps & !CAP_SECURITY_KEYS
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seckey::{kind_bit, SK_KIND_SSH_AGENT};

    /// docs/sk-vectors.json "policy" (also checked by glide-selftest and mock_host.py --selftest).
    #[test]
    fn policy_vectors() {
        let v = crate::seckey::proto::tests::vectors();
        let cases = v["policy"].as_array().unwrap();
        assert!(cases.len() >= 10);
        for c in cases {
            let what = c["what"].as_str().unwrap();
            let setting = c["setting"].as_bool().unwrap();
            let perms: Option<Permissions> = (!c["permissions"].is_null()).then(|| serde_json::from_value(c["permissions"].clone()).unwrap());
            let want = u32::try_from(c["kinds"].as_u64().unwrap()).unwrap();
            assert_eq!(allowed_kinds(setting, perms.as_ref()), want, "{what}");
        }
    }

    #[test]
    fn nothing_is_advertised_until_a_kind_ships() {
        assert_eq!(usable_kinds(true, None), IMPLEMENTED_KINDS, "only defined kinds are implemented");
        assert_eq!(usable_kinds(false, None), 0);
        let caps = crate::protocol::CAP_HEVC_420 | crate::protocol::CAP_FILES;
        assert_eq!(viewer_caps(caps | CAP_SECURITY_KEYS, false, None), caps, "switch off clears the bit");
        let granted: Permissions = serde_json::from_str(r#"{"control":true,"security_keys":{"agents":true}}"#).unwrap();
        assert_eq!(allowed_kinds(true, Some(&granted)), kind_bit(SK_KIND_SSH_AGENT));
        let expect = if usable_kinds(true, Some(&granted)) != 0 { caps | CAP_SECURITY_KEYS } else { caps };
        assert_eq!(viewer_caps(caps, true, Some(&granted)), expect);
        assert_eq!(viewer_caps(caps, true, Some(&Permissions::default())), caps, "no grant, no bit");
    }
}
