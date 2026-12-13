//! What the org settings (docs/ENTERPRISE.md §7) mean for this app, as pure functions.

use super::api::Settings;
use super::managed::ManagedConfig;
use super::store::Store;

/// A managed device (a `CloudURL` is configured) may listen on and dial its LAN port. A local
/// `DisableLANMode` only makes this stricter. `settings` None = the org's settings aren't known
/// (not enrolled yet, the enrollment file is missing or unreadable, revoked before any settings
/// arrived): LAN mode stays off until they are (fail closed, docs/ENTERPRISE.md §6.7). An
/// unmanaged device never asks.
pub fn lan_allowed(settings: Option<&Settings>, local_disable: bool) -> bool {
    !local_disable && settings.is_some_and(|s| s.lan_mode)
}

/// The LAN pairing window may be opened (host) / a new LAN host may be paired (viewer).
pub fn local_pairing_allowed(settings: Option<&Settings>, local_disable: bool) -> bool {
    lan_allowed(settings, local_disable) && settings.is_some_and(|s| s.allow_local_pairing)
}

/// (LAN allowed, pairing a new computer allowed) where no cloud agent of this process has
/// answered: the Windows app (its reverse-connect listener), `--bench`, CLI listings, and every
/// startup before the hub is back. From the managed configuration `m` and the org settings
/// cached for its CloudURL in `store` (`Store::cached_settings_for`: only a usable enrollment or
/// a revocation record counts). Unmanaged: both allowed. Managed with no usable cache (none, a
/// damaged or credential-less record, another CloudURL, no store): both off (fail closed).
pub fn cached_policy(m: Option<&ManagedConfig>, store: Option<&Store>) -> (bool, bool) {
    let Some(m) = m else { return (true, true) };
    if m.lan_forced_off() || !m.has_cloud() {
        return (false, false);
    }
    let cached = store.and_then(|s| s.cached_settings_for(&m.cloud_url));
    (lan_allowed(cached.as_ref(), m.disable_lan_mode), local_pairing_allowed(cached.as_ref(), m.disable_lan_mode))
}

/// Dotted numeric version → components ("0.3.1" → [0, 3, 1]); a pre-release or build suffix
/// after '-' or '+' is ignored. None if a component isn't a number.
pub fn parse_version(v: &str) -> Option<Vec<u64>> {
    let v = v.trim();
    let v = v.strip_prefix(['v', 'V']).unwrap_or(v);
    let core = v.split(['-', '+']).next()?;
    if core.is_empty() {
        return None;
    }
    core.split('.').map(|p| p.parse::<u64>().ok()).collect()
}

/// This app (`app_version`) satisfies `min_app_version`. An unparsable minimum is treated as not
/// satisfied: the org asked for something this app can't prove it meets.
pub fn version_ok(app_version: &str, min: Option<&str>) -> bool {
    let Some(min) = min.map(str::trim).filter(|m| !m.is_empty()) else { return true };
    let (Some(mut a), Some(mut m)) = (parse_version(app_version), parse_version(min)) else { return false };
    let n = a.len().max(m.len());
    a.resize(n, 0);
    m.resize(n, 0);
    a >= m
}

/// This app's version.
pub fn app_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// The user-facing line when the org requires a newer app.
pub fn update_required(min: &str) -> String {
    format!("Update required: your organization requires Glide {min} or later (this is {}). Managed sessions are refused until Glide is updated.", app_version())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(lan: bool, pair: bool) -> Settings {
        Settings { lan_mode: lan, allow_local_pairing: pair, ..Settings::default() }
    }

    #[test]
    fn lan_and_pairing() {
        assert!(!lan_allowed(None, false), "managed, settings unknown: fail closed");
        assert!(!local_pairing_allowed(None, false));
        assert!(!lan_allowed(None, true));
        assert!(lan_allowed(Some(&s(true, true)), false));
        assert!(!lan_allowed(Some(&s(false, true)), false));
        assert!(!lan_allowed(Some(&s(true, true)), true), "the local override is stricter");
        assert!(local_pairing_allowed(Some(&s(true, true)), false));
        assert!(!local_pairing_allowed(Some(&s(true, false)), false));
        assert!(!local_pairing_allowed(Some(&s(false, true)), false), "no LAN, no LAN pairing");
        assert!(!local_pairing_allowed(None, true));
    }

    /// The policy of a process without an agent (the app's listener, `--bench`, CLI): only a
    /// usable enrollment or a revocation record for the CloudURL counts, and it is re-read on
    /// every call, so settings a session saves later apply.
    #[test]
    fn cached_policy_trusts_only_usable_records() {
        use crate::cloud::store::{temp_dir, Enrollment, Plain, Store};
        use std::sync::Arc;
        let url = "https://c.example.com";
        let m = ManagedConfig { cloud_url: url.into(), ..Default::default() };
        let dir = temp_dir("cached-policy");
        let st = Store::new(&dir, "cloud-viewer.dpapi", Arc::new(Plain));
        let live = Enrollment {
            cloud_url: url.into(),
            device_id: "dev_1".into(),
            device_token: "gd_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
            settings: Some(s(true, true)),
            ..Default::default()
        };
        assert_eq!(cached_policy(None, None), (true, true), "unmanaged");
        assert_eq!(cached_policy(Some(&ManagedConfig { disable_lan_mode: true, ..Default::default() }), Some(&st)), (false, false));
        assert_eq!(cached_policy(Some(&ManagedConfig { cloud_url_error: Some("bad".into()), ..Default::default() }), Some(&st)), (false, false));
        assert_eq!(cached_policy(Some(&m), None), (false, false), "no config folder: unknown, off");
        assert_eq!(cached_policy(Some(&m), Some(&st)), (false, false), "nothing cached: off");
        st.save(&live).unwrap();
        assert_eq!(cached_policy(Some(&m), Some(&st)), (true, true));
        assert_eq!(cached_policy(Some(&ManagedConfig { disable_lan_mode: true, ..m.clone() }), Some(&st)), (false, false), "DisableLANMode wins");
        // Settings a session saves later apply at the next read.
        st.update(|e| {
            e.settings = Some(s(false, true));
            true
        })
        .unwrap();
        assert_eq!(cached_policy(Some(&m), Some(&st)), (false, false), "org turned LAN mode off");
        st.update(|e| {
            e.settings = Some(s(true, false));
            true
        })
        .unwrap();
        assert_eq!(cached_policy(Some(&m), Some(&st)), (true, false), "pairing off, LAN on");
        // Decodable but not usable: no credentials, damaged token, another CloudURL.
        for bad in [
            Enrollment { cloud_url: url.into(), settings: Some(s(true, true)), ..Default::default() },
            Enrollment { device_token: "not-a-token".into(), ..live.clone() },
            Enrollment { device_id: String::new(), ..live.clone() },
            Enrollment { cloud_url: "https://other.example.com".into(), ..live.clone() },
        ] {
            st.save(&bad).unwrap();
            assert_eq!(cached_policy(Some(&m), Some(&st)), (false, false), "{bad:?}");
        }
        // A revocation record keeps applying its last settings (§6.7).
        st.mark_revoked(url, Some(s(true, false)), "Acme").unwrap();
        assert_eq!(cached_policy(Some(&m), Some(&st)), (true, false));
        st.mark_revoked(url, Some(s(false, false)), "Acme").unwrap();
        assert_eq!(cached_policy(Some(&m), Some(&st)), (false, false));
        std::fs::write(&st.path, b"\x00damaged").unwrap();
        assert_eq!(cached_policy(Some(&m), Some(&st)), (false, false), "damaged file: off");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn versions() {
        assert!(version_ok("0.3.1", None));
        assert!(version_ok("0.3.1", Some("")));
        assert!(version_ok("0.3.1", Some("0.3.1")));
        assert!(version_ok("0.3.1", Some("0.3")));
        assert!(version_ok("0.10.0", Some("0.9.9")));
        assert!(version_ok("1.0.0-beta", Some("1.0")));
        assert!(!version_ok("0.3.1", Some("0.3.2")));
        assert!(!version_ok("0.3.1", Some("1")));
        assert!(!version_ok("0.3.1", Some("latest")), "unparsable minimum: refuse");
        assert_eq!(parse_version("v1.2.3+abc"), Some(vec![1, 2, 3]));
        assert_eq!(parse_version("V1.0"), Some(vec![1, 0]));
        assert!(version_ok("0.3.1", Some("V0.3")));
        assert!(!version_ok("0.3.1", Some("1.x")), "a part that isn't a number: refuse");
        assert_eq!(parse_version("1..2"), None);
        assert!(update_required("9.0").contains("9.0"));
    }
}
