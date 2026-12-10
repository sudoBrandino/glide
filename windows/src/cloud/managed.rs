//! Managed configuration (docs/ENTERPRISE.md §11.2): what the organization's MDM / Group Policy
//! sets. On Windows: `HKLM\SOFTWARE\Policies\Glide`, then `HKCU\SOFTWARE\Policies\Glide`, values
//! `CloudURL` (REG_SZ), `EnrollmentToken` (REG_SZ), `DeviceName` (REG_SZ), `Tags` (REG_MULTI_SZ),
//! `DisableLANMode` (REG_DWORD). Elsewhere (tests) a `MapSource` stands in for the registry.
//!
//! Precedence: machine policy is authoritative. The enrollment values (`CloudURL`,
//! `EnrollmentToken`, `DeviceName`, `Tags`) come as one set from the first scope that has a
//! `CloudURL`, so a user-policy value can never be mixed into a machine-policy enrollment (e.g. a
//! different token for the machine's tenant). `DisableLANMode` is set if either scope sets it: a
//! local override may only be stricter.

use std::collections::HashMap;

/// One policy scope (a registry key, or a map in tests).
pub trait PolicySource {
    fn string(&self, name: &str) -> Option<String>;
    fn multi_string(&self, name: &str) -> Option<Vec<String>>;
    fn dword(&self, name: &str) -> Option<u32>;
    /// The value exists, whatever its type or content: it may be empty, of the wrong type, too
    /// large or unreadable. A `CloudURL` that exists but isn't a usable string still means the
    /// device is meant to be managed (fail closed, ENTERPRISE.md §6.7; as the Mac).
    fn exists(&self, name: &str) -> bool {
        self.string(name).is_some() || self.multi_string(name).is_some() || self.dword(name).is_some()
    }
}

/// In-memory policy scope (tests, and non-Windows builds that inject a configuration).
#[derive(Default, Clone, Debug)]
pub struct MapSource {
    pub strings: HashMap<String, String>,
    pub multi: HashMap<String, Vec<String>>,
    pub dwords: HashMap<String, u32>,
}

impl MapSource {
    pub fn with(mut self, name: &str, value: &str) -> Self {
        self.strings.insert(name.into(), value.into());
        self
    }
    pub fn with_multi(mut self, name: &str, v: &[&str]) -> Self {
        self.multi.insert(name.into(), v.iter().map(|s| s.to_string()).collect());
        self
    }
    pub fn with_dword(mut self, name: &str, v: u32) -> Self {
        self.dwords.insert(name.into(), v);
        self
    }
}

impl PolicySource for MapSource {
    fn string(&self, name: &str) -> Option<String> {
        self.strings.get(name).cloned()
    }
    fn multi_string(&self, name: &str) -> Option<Vec<String>> {
        self.multi.get(name).cloned()
    }
    fn dword(&self, name: &str) -> Option<u32> {
        self.dwords.get(name).copied()
    }
}

/// The effective managed configuration. `Debug` redacts the enrollment token.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct ManagedConfig {
    /// Normalized: scheme + host[:port], no trailing slash or path.
    pub cloud_url: String,
    pub enrollment_token: Option<String>,
    pub device_name: Option<String>,
    pub tags: Vec<String>,
    pub disable_lan_mode: bool,
    /// A `CloudURL` is set but invalid (why). The device is still managed: no cloud can be
    /// reached, so the org settings are unknown and LAN mode stays off (fail closed, §6.7).
    pub cloud_url_error: Option<String>,
}

impl std::fmt::Debug for ManagedConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let token = self.enrollment_token.as_deref().map(super::api::redacted);
        f.debug_struct("ManagedConfig")
            .field("cloud_url", &self.cloud_url)
            .field("enrollment_token", &token)
            .field("device_name", &self.device_name)
            .field("tags", &self.tags)
            .field("disable_lan_mode", &self.disable_lan_mode)
            .field("cloud_url_error", &self.cloud_url_error)
            .finish()
    }
}

/// Parsed `scheme://host[:port]` of a cloud or relay URL. `Debug` redacts query values (a relay
/// URL carries `?ticket=`).
#[derive(Clone, PartialEq, Eq)]
pub struct Url {
    /// "https", "http", "wss" or "ws".
    pub scheme: String,
    /// Lowercase host (IPv6 without brackets).
    pub host: String,
    pub port: u16,
    /// Path and query, starting with '/' ("/" when empty).
    pub path: String,
}

impl std::fmt::Debug for Url {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Url")
            .field("scheme", &self.scheme)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("path", &super::api::redact_url(&self.path))
            .finish()
    }
}

impl Url {
    pub fn parse(s: &str) -> Result<Url, String> {
        let s = s.trim();
        let (scheme, rest) = s.split_once("://").ok_or_else(|| format!("{s:?} is not a URL"))?;
        let scheme = scheme.to_ascii_lowercase();
        let default_port = match scheme.as_str() {
            "https" | "wss" => 443,
            "http" | "ws" => 80,
            _ => return Err(format!("unsupported URL scheme {scheme:?}")),
        };
        let (authority, path) = match rest.find(['/', '?', '#']) {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, ""),
        };
        if authority.contains('@') {
            return Err("URLs with user information are not allowed".into());
        }
        let (host, port) = if let Some(r) = authority.strip_prefix('[') {
            let (h, after) = r.split_once(']').ok_or("bad IPv6 address in URL")?;
            let port = match after.strip_prefix(':') {
                Some(p) => p.parse().map_err(|_| "bad port in URL")?,
                None if after.is_empty() => default_port,
                None => return Err("bad URL authority".into()),
            };
            (h.to_string(), port)
        } else {
            match authority.rsplit_once(':') {
                Some((h, p)) => (h.to_string(), p.parse().map_err(|_| "bad port in URL")?),
                None => (authority.to_string(), default_port),
            }
        };
        if host.is_empty() || host.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err("missing or invalid host in URL".into());
        }
        let path = path.split('#').next().unwrap_or("");
        let path = if path.is_empty() { "/".to_string() } else if path.starts_with('?') { format!("/{path}") } else { path.to_string() };
        Ok(Url { scheme, host: host.to_ascii_lowercase(), port, path })
    }

    pub fn secure(&self) -> bool {
        matches!(self.scheme.as_str(), "https" | "wss")
    }

    pub fn is_loopback(&self) -> bool {
        self.host == "localhost" || self.is_loopback_ip()
    }

    /// The host is a loopback IP address (`127.0.0.0/8`, `::1`), not a name.
    pub fn is_loopback_ip(&self) -> bool {
        self.host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
    }

    /// `scheme://host[:port]` (default port omitted).
    pub fn origin(&self) -> String {
        let default = if self.secure() { 443 } else { 80 };
        let host = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        if self.port == default {
            format!("{}://{host}", self.scheme)
        } else {
            format!("{}://{host}:{}", self.scheme, self.port)
        }
    }
}

/// Validates and normalizes `CloudURL` (docs/ENTERPRISE.md §6.7): an origin, `https://host[:port]`
/// with no user info, path, query or fragment (a lone `/` is allowed). Plain `http` only when the
/// host is a loopback IP address (`127.0.0.0/8`, `::1`), for a local development service.
pub fn normalize_cloud_url(s: &str) -> Result<String, String> {
    let s = s.trim();
    let u = Url::parse(s)?;
    let rest = s.split_once("://").map(|(_, r)| r).unwrap_or("");
    let tail = rest.find(['/', '?', '#']).map(|i| &rest[i..]).unwrap_or("");
    if !tail.is_empty() && tail != "/" {
        return Err(format!("CloudURL must be an origin like https://glide.example.com, without a path, query or fragment (got {s:?})"));
    }
    match u.scheme.as_str() {
        "https" => {}
        "http" if u.is_loopback_ip() => {}
        "http" => return Err("CloudURL must use https:// (plain http only to a loopback IP address)".into()),
        _ => return Err("CloudURL must be an https:// URL".into()),
    }
    Ok(u.origin())
}

/// May the viewer open `url` in the browser (§6.7)? Only `https` URLs on the CloudURL's host and
/// port, without whitespace or control characters.
pub fn browser_url_allowed(cloud_url: &str, url: &str) -> bool {
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    match (Url::parse(cloud_url), Url::parse(url)) {
        (Ok(c), Ok(u)) => u.scheme == "https" && u.host == c.host && u.port == c.port,
        _ => false,
    }
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// Reads the managed configuration from `scopes` in precedence order (machine policy first).
/// `None`: not managed (no scope has a `CloudURL`, and none disables LAN mode). An invalid
/// `CloudURL` doesn't make the device unmanaged: the result has `cloud_url_error` set, no cloud,
/// and LAN mode off (`lan_forced_off`), so a typo in the policy can't turn LAN mode back on.
pub fn read(scopes: &[&dyn PolicySource]) -> Option<ManagedConfig> {
    let disable_lan_mode = scopes.iter().any(|s| s.dword("DisableLANMode").is_some_and(|v| v != 0));
    // A CloudURL that exists but is empty, of the wrong type or unreadable counts: it is an
    // invalid CloudURL (LAN off), never "not managed".
    let Some(at) = scopes.iter().position(|s| s.exists("CloudURL")) else {
        return disable_lan_mode.then(|| ManagedConfig { disable_lan_mode, ..Default::default() });
    };
    let src = &scopes[at];
    // The first scope with a CloudURL is used as a set (ENTERPRISE.md §11.2): enrollment values
    // in an earlier scope (HKLM) without its own CloudURL are ignored. Say so.
    if scopes[..at].iter().any(|s| non_empty(s.string("EnrollmentToken")).is_some() || non_empty(s.string("DeviceName")).is_some() || s.multi_string("Tags").is_some()) {
        crate::host::log("cloud: managed settings: enrollment values in the machine policy are ignored because it has no CloudURL; the user policy's set is used");
    }
    let raw = non_empty(src.string("CloudURL")).ok_or_else(|| "CloudURL is set but empty, not a string (REG_SZ) or unreadable".to_string());
    let cloud_url = match raw.and_then(|s| normalize_cloud_url(&s)) {
        Ok(u) => u,
        Err(e) => return Some(ManagedConfig { disable_lan_mode, cloud_url_error: Some(e), ..Default::default() }),
    };
    Some(ManagedConfig {
        cloud_url,
        enrollment_token: non_empty(src.string("EnrollmentToken")).filter(|t| t.len() <= 512 && !t.chars().any(|c| c.is_whitespace() || c.is_control())),
        device_name: non_empty(src.string("DeviceName")).map(|n| super::api::clean_display(&n).chars().take(64).collect()).filter(|n: &String| !n.is_empty()),
        tags: clean_tags(src.multi_string("Tags").unwrap_or_default()),
        disable_lan_mode,
        cloud_url_error: None,
    })
}

/// Tags as the Mac reads them: display-cleaned, at most 64 characters each, no empty ones, no
/// case-insensitive duplicates, at most 32.
fn clean_tags(raw: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in raw {
        let t: String = super::api::clean_display(t.trim()).chars().take(64).collect();
        let t = t.trim().to_string();
        if t.is_empty() || out.iter().any(|o| o.to_lowercase() == t.to_lowercase()) {
            continue;
        }
        out.push(t);
        if out.len() == 32 {
            break;
        }
    }
    out
}

impl ManagedConfig {
    /// A cloud is configured (not just `DisableLANMode`).
    pub fn has_cloud(&self) -> bool {
        !self.cloud_url.is_empty()
    }

    /// LAN mode is off whatever the org settings say: `DisableLANMode`, or a `CloudURL` that is
    /// set but invalid (the org's settings can't be known, so fail closed).
    pub fn lan_forced_off(&self) -> bool {
        self.disable_lan_mode || self.cloud_url_error.is_some()
    }
}

/// The registry scopes (Windows).
#[cfg(windows)]
pub mod registry {
    use super::PolicySource;
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::*;

    pub const KEY: &str = "SOFTWARE\\Policies\\Glide";

    pub struct RegSource {
        root: HKEY,
        key: &'static str,
    }

    impl RegSource {
        pub fn machine() -> RegSource {
            RegSource { root: HKEY_LOCAL_MACHINE, key: KEY }
        }
        pub fn user() -> RegSource {
            RegSource { root: HKEY_CURRENT_USER, key: KEY }
        }
        /// Any key under HKLM (e.g. the OS version).
        pub fn hklm(key: &'static str) -> RegSource {
            RegSource { root: HKEY_LOCAL_MACHINE, key }
        }
        /// The policy key exists in machine policy (the organization deploys Glide).
        pub fn machine_policy_exists() -> bool {
            let key: Vec<u16> = KEY.encode_utf16().chain(Some(0)).collect();
            let mut h = HKEY::default();
            unsafe {
                let ok = RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(key.as_ptr()), Some(0), KEY_READ, &mut h) == windows::Win32::Foundation::ERROR_SUCCESS;
                if ok {
                    let _ = RegCloseKey(h);
                }
                ok
            }
        }

        fn raw(&self, name: &str, want: REG_VALUE_TYPE) -> Option<Vec<u8>> {
            let key: Vec<u16> = self.key.encode_utf16().chain(Some(0)).collect();
            let val: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
            unsafe {
                let mut size = 0u32;
                let mut ty = REG_VALUE_TYPE(0);
                // RRF_NOEXPAND on both calls: without it RegGetValueW expands a REG_EXPAND_SZ from
                // this process's environment variables and reports it as REG_SZ, so a policy
                // string like `%CLOUD%` would be filled in from the (user-controlled) environment.
                // Not expanded, it stays REG_EXPAND_SZ and `ty != want` refuses it.
                let flags = RRF_RT_ANY | RRF_NOEXPAND;
                if RegGetValueW(self.root, PCWSTR(key.as_ptr()), PCWSTR(val.as_ptr()), flags, Some(&mut ty as *mut _), None, Some(&mut size as *mut _)) != windows::Win32::Foundation::ERROR_SUCCESS {
                    return None;
                }
                if ty != want || size == 0 || size > 1 << 16 {
                    return None;
                }
                let mut buf = vec![0u8; size as usize];
                if RegGetValueW(self.root, PCWSTR(key.as_ptr()), PCWSTR(val.as_ptr()), flags, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size as *mut _))
                    != windows::Win32::Foundation::ERROR_SUCCESS
                {
                    return None;
                }
                buf.truncate(size as usize);
                Some(buf)
            }
        }
    }

    fn utf16(b: &[u8]) -> Vec<u16> {
        b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect()
    }

    impl PolicySource for RegSource {
        fn exists(&self, name: &str) -> bool {
            // Any type; a value that can't be read (access denied, ...) counts as present.
            let key: Vec<u16> = self.key.encode_utf16().chain(Some(0)).collect();
            let val: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
            let r = unsafe { RegGetValueW(self.root, PCWSTR(key.as_ptr()), PCWSTR(val.as_ptr()), RRF_RT_ANY, None, None, None) };
            r != windows::Win32::Foundation::ERROR_FILE_NOT_FOUND && r != windows::Win32::Foundation::ERROR_PATH_NOT_FOUND
        }
        fn string(&self, name: &str) -> Option<String> {
            let w = utf16(&self.raw(name, REG_SZ)?);
            let end = w.iter().position(|&c| c == 0).unwrap_or(w.len());
            Some(String::from_utf16_lossy(&w[..end]))
        }
        fn multi_string(&self, name: &str) -> Option<Vec<String>> {
            let w = utf16(&self.raw(name, REG_MULTI_SZ)?);
            Some(w.split(|&c| c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect())
        }
        fn dword(&self, name: &str) -> Option<u32> {
            let b = self.raw(name, REG_DWORD)?;
            (b.len() >= 4).then(|| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        }
    }
}

/// The managed configuration of this machine (registry on Windows; never managed elsewhere).
pub fn load() -> Option<ManagedConfig> {
    #[cfg(windows)]
    {
        let (m, u) = (registry::RegSource::machine(), registry::RegSource::user());
        read(&[&m, &u])
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_enrollment_token() {
        let m = ManagedConfig {
            cloud_url: "https://glide.example.com".into(),
            enrollment_token: Some("enroll-secret-5e8c".into()),
            device_name: Some("pc".into()),
            ..Default::default()
        };
        // Assertion messages name only the field and mode, never the token or the output.
        for (mode, r) in [("{:?}", format!("{m:?}")), ("{:#?}", format!("{m:#?}"))] {
            assert!(!r.contains("enroll-secret-5e8c"), "ManagedConfig.enrollment_token is not redacted in {mode} output");
            assert!(r.contains("<redacted>"), "ManagedConfig.enrollment_token has no redaction marker in {mode} output");
            assert!(r.contains("glide.example.com"), "ManagedConfig {mode} output lost a non-secret field");
        }
        assert!(format!("{:?}", ManagedConfig::default()).contains("enrollment_token: None"));
    }

    #[test]
    fn not_managed() {
        assert_eq!(read(&[&MapSource::default(), &MapSource::default()]), None);
        assert_eq!(read(&[]), None);
    }

    #[test]
    fn machine_policy() {
        let m = MapSource::default()
            .with("CloudURL", " https://Glide.Example.com/ ")
            .with("EnrollmentToken", "enr_secret")
            .with("DeviceName", "Front desk")
            .with_multi("Tags", &["staff-macs", " ", "lobby"]);
        let c = read(&[&m, &MapSource::default()]).unwrap();
        assert_eq!(c.cloud_url, "https://glide.example.com");
        assert_eq!(c.enrollment_token.as_deref(), Some("enr_secret"));
        assert_eq!(c.device_name.as_deref(), Some("Front desk"));
        assert_eq!(c.tags, vec!["staff-macs", "lobby"]);
        assert!(!c.disable_lan_mode && c.has_cloud());
    }

    #[test]
    fn machine_wins_and_scopes_never_mix() {
        let m = MapSource::default().with("CloudURL", "https://machine.example.com").with("EnrollmentToken", "enr_m");
        let u = MapSource::default().with("CloudURL", "https://user.example.com").with("EnrollmentToken", "enr_u").with("DeviceName", "mine");
        let c = read(&[&m, &u]).unwrap();
        assert_eq!((c.cloud_url.as_str(), c.enrollment_token.as_deref(), c.device_name.as_deref()), ("https://machine.example.com", Some("enr_m"), None));
        // A machine token without a URL doesn't borrow the user's URL.
        let m = MapSource::default().with("EnrollmentToken", "enr_m");
        let c = read(&[&m, &u]).unwrap();
        assert_eq!((c.cloud_url.as_str(), c.enrollment_token.as_deref()), ("https://user.example.com", Some("enr_u")));
    }

    #[test]
    fn disable_lan_mode_is_stricter_of_both() {
        let m = MapSource::default().with("CloudURL", "https://c.example.com").with_dword("DisableLANMode", 0);
        let u = MapSource::default().with_dword("DisableLANMode", 1);
        assert!(read(&[&m, &u]).unwrap().disable_lan_mode);
        // DisableLANMode alone: "managed" only in that LAN mode is off.
        let c = read(&[&MapSource::default().with_dword("DisableLANMode", 1)]).unwrap();
        assert!(c.disable_lan_mode && !c.has_cloud() && c.lan_forced_off());
    }

    #[test]
    fn cloud_url_rules() {
        assert_eq!(normalize_cloud_url("https://glide.example.com:8443"), Ok("https://glide.example.com:8443".into()));
        assert_eq!(normalize_cloud_url("https://glide.example.com:443"), Ok("https://glide.example.com".into()));
        assert_eq!(normalize_cloud_url("HTTPS://Glide.Example.com/"), Ok("https://glide.example.com".into()), "a lone / is fine");
        assert_eq!(normalize_cloud_url("http://127.0.0.1:8787"), Ok("http://127.0.0.1:8787".into()));
        assert_eq!(normalize_cloud_url("http://127.1.2.3:8787/"), Ok("http://127.1.2.3:8787".into()));
        assert_eq!(normalize_cloud_url("http://[::1]:8787"), Ok("http://[::1]:8787".into()));
        assert_eq!(normalize_cloud_url("https://[::1]:9000"), Ok("https://[::1]:9000".into()));
        // An origin only: no path, query or fragment.
        for bad in [
            "https://glide.example.com/console",
            "https://glide.example.com/console/",
            "https://glide.example.com:8443/x?y",
            "https://glide.example.com?x=1",
            "https://glide.example.com/?x",
            "https://glide.example.com#top",
            "https://glide.example.com/#",
            "https://glide.example.com//",
        ] {
            assert!(normalize_cloud_url(bad).is_err(), "{bad}");
        }
        assert!(read(&[&MapSource::default().with("CloudURL", "https://glide.example.com/tenant")]).unwrap().cloud_url_error.is_some());
        // Plain http only to a loopback IP address (not a name).
        assert!(normalize_cloud_url("http://localhost:8787").is_err());
        assert!(normalize_cloud_url("http://10.0.0.1").is_err());
        assert!(normalize_cloud_url("http://glide.example.com").is_err());
        assert!(normalize_cloud_url("ftp://glide.example.com").is_err());
        assert!(normalize_cloud_url("https://user:pw@glide.example.com").is_err());
        assert!(normalize_cloud_url("glide.example.com").is_err());
        assert!(normalize_cloud_url("https://").is_err());
        assert!(read(&[&MapSource::default().with("CloudURL", "http://evil.example.com")]).unwrap().cloud_url_error.is_some());
    }

    /// Fail closed (§6.7): an invalid CloudURL keeps the device managed with LAN mode off, and
    /// never drops `DisableLANMode`.
    #[test]
    fn invalid_cloud_url_keeps_lan_off() {
        let m = MapSource::default().with("CloudURL", "https://glide.example.com/tenant").with_dword("DisableLANMode", 1).with("EnrollmentToken", "enr_x");
        let c = read(&[&m]).unwrap();
        assert!(c.disable_lan_mode && c.lan_forced_off() && !c.has_cloud());
        assert!(c.enrollment_token.is_none(), "nothing from a broken enrollment set is used");
        // Without DisableLANMode too: the org's settings are unknown, so LAN stays off.
        let c = read(&[&MapSource::default().with("CloudURL", "ftp://glide.example.com")]).unwrap();
        assert!(!c.disable_lan_mode && c.lan_forced_off() && !c.has_cloud());
        // A user-scope DisableLANMode still applies next to a broken machine CloudURL.
        let c = read(&[&MapSource::default().with("CloudURL", "nope"), &MapSource::default().with_dword("DisableLANMode", 1)]).unwrap();
        assert!(c.disable_lan_mode);
    }

    /// LAN allowed for a managed configuration and the org settings cached for its cloud, as the
    /// host and viewer compose them (`cli_lan_allowed`, `start_managed_mode`).
    fn lan(m: Option<&ManagedConfig>, cached: Option<&crate::cloud::api::Settings>) -> bool {
        match m {
            None => true,
            Some(m) if m.lan_forced_off() => false,
            Some(m) => crate::cloud::settings::lan_allowed(if m.has_cloud() { cached } else { None }, m.disable_lan_mode),
        }
    }

    /// Fail-closed matrix (ENTERPRISE.md §6.7, §11.2): every way a CloudURL can be present but
    /// unusable keeps LAN off, even next to org settings that allow LAN; only a configuration
    /// without any CloudURL (or a token alone, which §11.2 ignores) is unmanaged.
    #[test]
    fn fail_closed_matrix() {
        let org_on: crate::cloud::api::Settings = serde_json::from_str(r#"{"lan_mode":true,"allow_local_pairing":true}"#).unwrap();
        let read1 = |m: MapSource| read(&[&m, &MapSource::default()]);
        // Unmanaged: nothing, unknown keys, a token / name / tags without a CloudURL, DisableLANMode 0.
        for m in [
            MapSource::default(),
            MapSource::default().with("Bogus", "x").with_dword("AlsoUnknown", 1),
            MapSource::default().with("EnrollmentToken", "enr_x").with("DeviceName", "d").with_multi("Tags", &["t"]),
            MapSource::default().with_dword("DisableLANMode", 0),
        ] {
            let c = read1(m.clone());
            assert_eq!(c, None, "{m:?}");
            assert!(lan(c.as_ref(), None), "{m:?}: unmanaged -> LAN as before");
        }
        // Present but unusable CloudURL: empty, blank, wrong type (DWORD, MULTI_SZ), not an origin.
        let mut wrong_dword = MapSource::default().with("EnrollmentToken", "enr_x");
        wrong_dword.dwords.insert("CloudURL".into(), 1);
        for m in [
            MapSource::default().with("CloudURL", ""),
            MapSource::default().with("CloudURL", "   ").with("EnrollmentToken", "enr_x"),
            wrong_dword,
            MapSource::default().with_multi("CloudURL", &["https://c.example.com"]),
            MapSource::default().with("CloudURL", "c.example.com"),
            MapSource::default().with("CloudURL", "https://c.example.com/path"),
        ] {
            let c = read1(m.clone()).unwrap_or_else(|| panic!("{m:?}: a present CloudURL must not mean unmanaged"));
            assert!(c.cloud_url_error.is_some() && !c.has_cloud() && c.lan_forced_off(), "{m:?}: {c:?}");
            assert!(c.enrollment_token.is_none(), "{m:?}: nothing from a broken set is used");
            assert!(!lan(Some(&c), Some(&org_on)), "{m:?}: LAN off even if the org allows it");
        }
        // Partial: a CloudURL without a token (can't enroll): managed, LAN off until the org's
        // settings are known; then the cached settings decide.
        let c = read1(MapSource::default().with("CloudURL", "https://c.example.com")).unwrap();
        assert!(c.has_cloud() && c.enrollment_token.is_none() && !c.lan_forced_off());
        assert!(!lan(Some(&c), None), "settings unknown -> LAN off");
        assert!(lan(Some(&c), Some(&org_on)), "the org's cached settings allow LAN");
        // A broken machine CloudURL is not skipped in favour of the user's valid one.
        let c = read(&[&MapSource::default().with("CloudURL", ""), &MapSource::default().with("CloudURL", "https://user.example.com").with("EnrollmentToken", "enr_u")])
            .unwrap();
        assert!(c.cloud_url_error.is_some() && !c.has_cloud() && !lan(Some(&c), Some(&org_on)), "{c:?}");
        // DisableLANMode is a REG_DWORD: any non-zero value turns LAN off, also with a valid cloud.
        let c = read1(MapSource::default().with("CloudURL", "https://c.example.com").with("EnrollmentToken", "enr_x").with_dword("DisableLANMode", 7)).unwrap();
        assert!(!lan(Some(&c), Some(&org_on)));
    }

    #[test]
    fn token_and_tags_are_checked_like_the_mac() {
        let tags: Vec<String> = (0..40).map(|i| format!("t{i}")).collect();
        let tag_refs: Vec<&str> = tags.iter().map(String::as_str).collect();
        let m = MapSource::default().with("CloudURL", "https://c.example.com").with("EnrollmentToken", "enr bad").with_multi("Tags", &tag_refs);
        let c = read(&[&m]).unwrap();
        assert!(c.enrollment_token.is_none(), "whitespace in a token");
        assert_eq!(c.tags.len(), 32);
        let m = MapSource::default().with("CloudURL", "https://c.example.com").with_multi("Tags", &["Lab", "lab", "a\u{202E}b", "LAB", &"x".repeat(80)]);
        let c = read(&[&m]).unwrap();
        assert_eq!(c.tags[..2], ["Lab".to_string(), "ab".to_string()]);
        assert_eq!(c.tags[2].chars().count(), 64);
    }

    #[test]
    fn browser_urls() {
        let c = "https://glide.example.com";
        assert!(browser_url_allowed(c, "https://glide.example.com/auth/device?user_code=ABCD-EFGH"));
        assert!(browser_url_allowed(c, "https://Glide.Example.com:443/auth/device"));
        assert!(!browser_url_allowed(c, "http://glide.example.com/auth/device"), "https only");
        assert!(!browser_url_allowed(c, "https://glide.example.com:8443/auth/device"), "same port");
        assert!(!browser_url_allowed(c, "https://evil.example.com/auth/device"));
        assert!(!browser_url_allowed(c, "https://glide.example.com.evil.example/auth"));
        assert!(!browser_url_allowed(c, "https://user@glide.example.com/"));
        assert!(!browser_url_allowed(c, "file:///C:/Windows/System32/calc.exe"));
        assert!(!browser_url_allowed(c, "https://glide.example.com/a b"));
        assert!(!browser_url_allowed(c, "https://glide.example.com/\u{0}"));
        assert!(browser_url_allowed("https://glide.example.com:8443", "https://glide.example.com:8443/auth/device"));
        // A loopback development cloud on plain http: its pages aren't opened (shown only).
        assert!(!browser_url_allowed("http://127.0.0.1:8787", "http://127.0.0.1:8787/auth/device"));
    }

    #[test]
    fn url_debug_redacts_query() {
        const TICKET: &str = "relay-ticket-secret-77e0";
        let u = Url::parse(&format!("wss://glide.example.com/v1/relay/ses_1?ticket={TICKET}")).unwrap();
        for (mode, r) in [("{:?}", format!("{u:?}")), ("{:#?}", format!("{u:#?}"))] {
            assert!(!r.contains(TICKET), "Url.path query is not redacted in {mode} output");
            assert!(r.contains("/v1/relay/ses_1?ticket=<redacted>"), "Url {mode} output lost the path");
        }
    }

    #[test]
    fn url_parts() {
        let u = Url::parse("wss://Glide.example.com/v1/relay/ses_1?ticket=a.b").unwrap();
        assert_eq!((u.scheme.as_str(), u.host.as_str(), u.port, u.path.as_str()), ("wss", "glide.example.com", 443, "/v1/relay/ses_1?ticket=a.b"));
        assert_eq!(Url::parse("http://h:81").unwrap().path, "/");
        assert!(Url::parse("https://h:x").is_err());
    }
}
