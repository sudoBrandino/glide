//! Device enrollment (docs/ENTERPRISE.md §5.1): with no stored enrollment, or one for a different
//! `CloudURL`, call `POST /v1/enroll` with the managed `EnrollmentToken` and store the result.
//!
//! Every enrollment proves possession of the device key: `POST /v1/enroll/challenge` first, then
//! `proof: {challenge_id, mac}` on `/v1/enroll` (`proof_mac`). The cloud requires the proof to
//! enroll a key it already knows (a lost enrollment file, a damaged one, a new CloudURL that is
//! the same service), so a stolen enrollment token plus the public key can't take a device over.

use super::api::{DeviceInfo, EnrollChallengeRequest, EnrollProof, EnrollRequest, Settings};
use super::client::{CloudClient, CloudError};
use super::managed::ManagedConfig;
use super::store::{Enrollment, LoadError, Store};
use crate::identity::Identity;
use crate::util::{hex, StopFlag};
use hkdf::hmac::{Hmac, KeyInit, Mac};
use hkdf::Hkdf;
use sha2::Sha256;
use x25519_dalek::PublicKey;
use zeroize::Zeroizing;

/// Domain label of the enrollment key proof: the HKDF salt and the transcript's first line.
pub const POP_LABEL: &str = "glide-enroll-pop-v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Host,
    Viewer,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Host => "host",
            Kind::Viewer => "viewer",
        }
    }
    pub fn file(self) -> &'static str {
        match self {
            Kind::Host => super::store::HOST_FILE,
            Kind::Viewer => super::store::VIEWER_FILE,
        }
    }
}

/// What this installation tells the cloud about itself.
#[derive(Debug, Clone)]
pub struct DeviceFacts {
    pub kind: Kind,
    /// The device's X25519 identity: its public key is enrolled, its private key proves it.
    pub identity: Identity,
    /// Managed `DeviceName`, else the computer name.
    pub name: String,
    pub os_version: String,
    pub app_version: String,
}

impl DeviceFacts {
    pub fn public_key(&self) -> [u8; 32] {
        self.identity.public()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnrollError {
    /// Not enrolled and no `EnrollmentToken` configured.
    NoToken,
    /// `409 device_revoked`: this device's key was revoked; enrolling it again is refused.
    Revoked,
    /// `401 invalid_enrollment_token`: retrying won't help until the configuration changes.
    Refused(String),
    /// `401 proof_required`: the cloud knows this key and wants a proof this build didn't send.
    /// Final: only another version of Glide can change it.
    UpdateRequired,
    /// Couldn't reach the cloud, or a server error: retry later.
    Retry(String),
    /// The enrollment file can't be read or written right now: retry later (fail closed
    /// meanwhile: no org settings are known, so LAN mode stays off).
    Storage(String),
    /// `stop` was set while waiting for another process's enrollment: give up quietly.
    Stopped,
}

impl std::fmt::Display for EnrollError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EnrollError::NoToken => write!(f, "not enrolled and no EnrollmentToken is configured"),
            EnrollError::Revoked => write!(f, "this device was revoked by the organization"),
            EnrollError::Refused(e) => write!(f, "enrollment refused: {e}"),
            EnrollError::UpdateRequired => {
                write!(f, "this device is already enrolled, and Glide Cloud needs proof of its key to enroll it again: update Glide")
            }
            EnrollError::Retry(e) => write!(f, "enrollment failed, will retry: {e}"),
            EnrollError::Storage(e) => write!(f, "{e}"),
            EnrollError::Stopped => write!(f, "stopped while waiting to enroll"),
        }
    }
}

/// The stored enrollment if it is for `managed.cloud_url`; otherwise enrolls (replacing one for
/// another cloud) and stores the result.
///
/// Enrolling holds `Store::enroll_lock` from the second look at the file through the save, so
/// session processes starting together enroll once: the others wait, then find the new
/// enrollment. A usable enrollment is returned without that lock. Waiting for it ends early with
/// `Stopped` once `stop` is set.
pub fn ensure(managed: &ManagedConfig, store: &Store, client: &CloudClient, facts: &DeviceFacts, stop: &StopFlag) -> Result<Enrollment, EnrollError> {
    // Revoked at this CloudURL: never enroll again until the CloudURL changes (§6.7).
    let usable = |e: Enrollment| if e.revoked { Err(EnrollError::Revoked) } else { Ok(e) };
    if let Stored::Usable(e) = stored(managed, store)? {
        return usable(*e);
    }
    // Lock order: `.enroll.lock` first, then the store's transactions (`wipe_unless_usable`,
    // `save`, `mark_revoked`) take `.lock` inside it. Never the other way round.
    let Some(_enrolling) = store.enroll_lock(stop).map_err(EnrollError::Storage)? else {
        return Err(EnrollError::Stopped);
    };
    // Another process may have enrolled (or been told this device is revoked) while this one
    // waited for the lock: use that, without asking the cloud again.
    let stale = match stored(managed, store)? {
        Stored::Usable(e) => return usable(*e),
        Stored::Stale(why) => {
            crate::host::log(&format!("cloud: {why}; enrolling again"));
            true
        }
        Stored::Missing => false,
    };
    // Deleted only if still stale inside the transaction.
    if stale {
        if let Some(e) = store.wipe_unless_usable(&managed.cloud_url).map_err(EnrollError::Storage)? {
            return usable(e);
        }
    }
    let token = managed.enrollment_token.clone().ok_or(EnrollError::NoToken)?;
    let mut req = EnrollRequest {
        enrollment_token: token,
        kind: facts.kind.name().into(),
        public_key: hex(&facts.public_key()),
        name: facts.name.clone(),
        platform: "windows".into(),
        os_version: facts.os_version.clone(),
        app_version: facts.app_version.clone(),
        tags: (!managed.tags.is_empty()).then(|| managed.tags.clone()),
        proof: None,
    };
    let r = enroll_with_proof(client, &managed.cloud_url, facts, &mut req).inspect_err(|e| {
        if *e == EnrollError::Revoked {
            // 409 device_revoked: remembered, so a restart doesn't ask again.
            if let Err(err) = store.mark_revoked(&managed.cloud_url, None, "") {
                crate::host::log(&format!("cloud: {err}"));
            }
        }
    })?;
    let e = Enrollment {
        cloud_url: managed.cloud_url.clone(),
        org_id: r.org.id.clone(),
        device_id: r.device_id,
        device_token: r.device_token,
        enrolled_at: crate::config::rfc3339_utc(std::time::SystemTime::now()),
        org_name: r.org.name,
        // Over nothing known: keys left out keep LAN mode off (§6.7). A wrong type: no settings
        // until the hub's `hello` (LAN stays off meanwhile).
        settings: r.settings.apply(None).inspect_err(|err| crate::host::log(&format!("cloud: enrollment settings ignored: {err}"))).ok(),
        ..Default::default()
    };
    if !e.plausible() {
        return Err(EnrollError::Retry("the enrollment answer has no usable device token".into()));
    }
    store.save(&e).map_err(EnrollError::Storage)?;
    Ok(e)
}

/// What the enrollment file holds for this CloudURL.
enum Stored {
    /// A usable enrollment or a revocation record for it (`Enrollment::usable_cache_for`).
    Usable(Box<Enrollment>),
    /// Something to replace (why, for the log): another CloudURL's record, one without a usable
    /// device token, or a file that will never decode (DPAPI key changed, damaged JSON: the same
    /// key gets the same device and a fresh token, or `409 device_revoked` if it was revoked).
    Stale(String),
    Missing,
}

fn stored(managed: &ManagedConfig, store: &Store) -> Result<Stored, EnrollError> {
    match store.load_checked() {
        Ok(Some(e)) if e.usable_cache_for(&managed.cloud_url) => Ok(Stored::Usable(Box::new(e))),
        Ok(Some(e)) => {
            let e = Zeroizing::new(e);
            Ok(Stored::Stale(if e.cloud_url == managed.cloud_url {
                "stored enrollment has no usable device token".into()
            } else {
                format!("stored enrollment is for {} (now {})", e.cloud_url, managed.cloud_url)
            }))
        }
        Ok(None) => Ok(Stored::Missing),
        // Locked by a scanner, a sharing violation: try again later; nothing is replaced.
        Err(LoadError::Unreadable(e)) => Err(EnrollError::Storage(e)),
        Err(LoadError::Damaged(e)) => Ok(Stored::Stale(e)),
    }
}

/// Challenge, prove, enroll. A proof the cloud refuses (`401 invalid_proof`: it expired, or a
/// concurrent request used it) is tried once more with a fresh challenge, then retried later.
/// `origin` is the CloudURL, already in origin form (`managed::normalize_cloud_url`).
fn enroll_with_proof(client: &CloudClient, origin: &str, facts: &DeviceFacts, req: &mut EnrollRequest) -> Result<super::api::EnrollResponse, EnrollError> {
    let mut fresh_tries = 1;
    loop {
        let ch = client
            .enroll_challenge(&EnrollChallengeRequest { enrollment_token: req.enrollment_token.clone(), kind: req.kind.clone(), public_key: req.public_key.clone() })
            .map_err(classify)?;
        let mac = proof_mac(&facts.identity, origin, &ch.challenge_id, &req.kind, &ch.server_public_key)
            .map_err(|e| EnrollError::Retry(format!("unusable enrollment challenge: {e}")))?;
        req.proof = Some(EnrollProof { challenge_id: ch.challenge_id, mac });
        match client.enroll(req) {
            Err(CloudError::Api { status: 401, code, .. }) if code == "invalid_proof" && fresh_tries > 0 => {
                fresh_tries -= 1;
                crate::host::log("cloud: the enrollment key proof was not accepted; trying once more with a fresh challenge");
            }
            r => return r.map_err(classify),
        }
    }
}

fn classify(e: CloudError) -> EnrollError {
    match &e {
        CloudError::Api { status: 409, code, .. } if code == "device_revoked" => EnrollError::Revoked,
        CloudError::Api { status: 401, code, .. } if code == "invalid_enrollment_token" => EnrollError::Refused(e.user_message()),
        CloudError::Api { status: 401, code, .. } if code == "proof_required" => EnrollError::UpdateRequired,
        // Expired or used meanwhile, or made for another origin (CloudURL not the service's own
        // address): the token still works, so retry with backoff.
        CloudError::Api { status: 401, code, .. } if code == "invalid_proof" => {
            EnrollError::Retry(format!("Glide Cloud did not accept this device's key proof ({})", e.user_message()))
        }
        _ => EnrollError::Retry(e.to_string()),
    }
}

/// The enrollment key proof (§5.1). The device key is X25519 and can't sign, so the proof is a
/// MAC keyed by a Diffie-Hellman with the challenge's ephemeral server key:
///
/// ```text
/// shared = X25519(device_private, server_public_key)        (all zeros: refused)
/// info   = "glide-enroll-pop-v1\n" + origin + "\n" + challenge_id + "\n" + kind + "\n"
///          + public_key + "\n" + server_public_key           (keys as 64 lowercase hex)
/// key    = HKDF-SHA256(ikm = shared, salt = "glide-enroll-pop-v1", info, 32 bytes)
/// mac    = hex(HMAC-SHA256(key, info))
/// ```
///
/// `origin` is the CloudURL as `scheme://host[:port]`, binding the proof to one service.
pub fn proof_mac(identity: &Identity, origin: &str, challenge_id: &str, kind: &str, server_public_key: &str) -> Result<String, String> {
    if challenge_id.is_empty() || challenge_id.len() > 64 || !challenge_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err("the challenge id is malformed".into());
    }
    let server_hex = server_public_key.to_ascii_lowercase();
    if server_hex.len() != 64 || !server_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("the server key is not 64 hexadecimal characters".into());
    }
    let mut server = [0u8; 32];
    server.copy_from_slice(&crate::util::unhex(&server_hex));
    let shared = identity.secret().diffie_hellman(&PublicKey::from(server));
    // A low-order server key gives a secret anyone can compute: no proof over it.
    if !shared.was_contributory() {
        return Err("the server key is not usable".into());
    }
    let info = [POP_LABEL, origin, challenge_id, kind, &hex(&identity.public()), &server_hex].join("\n");
    let mut key = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(Some(POP_LABEL.as_bytes()), shared.as_bytes())
        .expand(info.as_bytes(), key.as_mut())
        .map_err(|_| "HKDF output length".to_string())?;
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key.as_ref()).map_err(|_| "HMAC key length".to_string())?;
    mac.update(info.as_bytes());
    Ok(hex(&mac.finalize().into_bytes()))
}

/// `GET /v1/device` (on each hub connection, §6.7): refreshes the device name, tags and org name
/// in `enrollment` and in the enrollment file. A `401` is returned as is (the device was revoked).
pub fn refresh_device(store: &Store, client: &CloudClient, enrollment: &mut Enrollment) -> Result<DeviceInfo, CloudError> {
    let d = client.device()?;
    let mut changed = false;
    let mut set = |field: &mut String, v: &str| {
        if !v.is_empty() && field != v {
            *field = v.to_string();
            changed = true;
        }
    };
    set(&mut enrollment.device_name, &d.name);
    set(&mut enrollment.org_name, &d.org.name);
    if enrollment.tags != d.tags {
        enrollment.tags = d.tags.clone();
        changed = true;
    }
    if changed {
        // Only these fields, in one transaction: whatever else changes in the file meanwhile
        // (settings from the hub, the user) stays.
        let r = store.update(|e| {
            if e.device_id != enrollment.device_id || e.revoked {
                return false;
            }
            (e.device_name, e.org_name, e.tags) = (enrollment.device_name.clone(), enrollment.org_name.clone(), enrollment.tags.clone());
            true
        });
        if let Err(err) = r {
            crate::host::log(&format!("cloud: {err}"));
        }
    }
    Ok(d)
}

/// Keep the newest settings in the enrollment file (startup LAN decision); errors are logged.
pub fn remember_settings(store: &Store, settings: &Settings) {
    let r = store.update(|e| {
        if e.settings.as_ref() == Some(settings) {
            return false;
        }
        e.settings = Some(settings.clone());
        true
    });
    if let Err(err) = r {
        crate::host::log(&format!("cloud: {err}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::client::fake::FakeHttp;
    use crate::cloud::store::{temp_dir, Plain};
    use std::sync::Arc;

    /// From glide-cloud's own `src/lib/pop.ts` (checked against an independent implementation):
    /// device private key 01..20, server private key a0..bf, challenge `chl_ABC…XYZ`.
    const VEC_DEVICE_PUBLIC: &str = "07a37cbc142093c8b755dc1b10e86cb426374ad16aa853ed0bdfc0b2b86d1c7c";
    const VEC_SERVER_PUBLIC: &str = "605a725d2a4adfeeb1a29e17edd621c1b7593ee8cdbc44ac6c4ab6e2f805d23c";
    const VEC_CHALLENGE: &str = "chl_ABCDEFGHIJKLMNOPQRSTUVWXYZ";

    /// `super::ensure` with a stop flag that is never set (what every test but the stop one needs).
    fn ensure(m: &ManagedConfig, store: &Store, client: &CloudClient, f: &DeviceFacts) -> Result<Enrollment, EnrollError> {
        super::ensure(m, store, client, f, &StopFlag::default())
    }

    fn vec_identity() -> Identity {
        Identity::from_bytes(std::array::from_fn(|i| i as u8 + 1))
    }

    fn challenge_body(id: &str) -> String {
        format!(r#"{{"challenge_id":"{id}","server_public_key":"{VEC_SERVER_PUBLIC}","expires_at":"2026-12-13T00:02:00.000Z"}}"#)
    }

    /// Clears every route and answers challenges again (what most tests need before `/v1/enroll`).
    fn reset(http: &FakeHttp) {
        http.routes.lock().unwrap().clear();
        http.on("POST /v1/enroll/challenge", 201, &challenge_body(VEC_CHALLENGE));
    }

    fn bodies(http: &FakeHttp, path: &str) -> Vec<serde_json::Value> {
        let url = format!("https://c.example.com{path}");
        http.requests.lock().unwrap().iter().filter(|r| r.url == url).map(|r| serde_json::from_slice(r.body.as_ref().unwrap()).unwrap()).collect()
    }

    fn setup(token: Option<&str>) -> (Arc<FakeHttp>, CloudClient, Store, ManagedConfig, DeviceFacts, std::path::PathBuf) {
        let http = Arc::new(FakeHttp::default());
        reset(&http);
        let client = CloudClient::new("https://c.example.com", http.clone());
        let dir = temp_dir("enroll");
        let store = Store::new(&dir, Kind::Host.file(), Arc::new(Plain));
        let m = ManagedConfig { cloud_url: "https://c.example.com".into(), enrollment_token: token.map(Into::into), tags: vec!["lab".into()], ..Default::default() };
        let f = DeviceFacts { kind: Kind::Host, identity: vec_identity(), name: "PC".into(), os_version: "10.0".into(), app_version: "0.3.1".into() };
        (http, client, store, m, f, dir)
    }

    const OK: &str = r#"{"device_id":"dev_1","device_token":"gd_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA","org":{"id":"org_1","slug":"acme","name":"Acme"},"settings":{"lan_mode":false}}"#;

    #[test]
    fn enrollment_without_settings_keeps_lan_off() {
        for body in [
            r#"{"device_id":"dev_1","device_token":"gd_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA","org":{"id":"org_1","slug":"acme","name":"Acme"}}"#,
            r#"{"device_id":"dev_1","device_token":"gd_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA","settings":{"owner_access":false}}"#,
        ] {
            let (http, client, store, m, f, dir) = setup(Some("enr_x"));
            http.on("POST /v1/enroll", 201, body);
            let s = ensure(&m, &store, &client, &f).unwrap().settings.unwrap();
            assert!(!s.lan_mode && !s.allow_local_pairing, "{body}");
            assert!(!super::super::settings::lan_allowed(Some(&s), false));
            let _ = std::fs::remove_dir_all(dir);
        }
        // A wrong type: no settings until the hub's hello (LAN off meanwhile).
        let (http, client, store, m, f, dir) = setup(Some("enr_x"));
        http.on("POST /v1/enroll", 201, r#"{"device_id":"dev_1","device_token":"gd_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA","settings":{"lan_mode":"yes"}}"#);
        assert_eq!(ensure(&m, &store, &client, &f).unwrap().settings, None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn enrolls_once_then_reuses() {
        let (http, client, store, m, f, dir) = setup(Some("enr_x"));
        http.on("POST /v1/enroll", 201, OK);
        let e = ensure(&m, &store, &client, &f).unwrap();
        assert_eq!((e.device_id.as_str(), e.org_name.as_str()), ("dev_1", "Acme"));
        assert!(!e.settings.unwrap().lan_mode);
        let body = bodies(&http, "/v1/enroll").remove(0);
        assert_eq!(body["kind"], "host");
        assert_eq!(body["public_key"], VEC_DEVICE_PUBLIC);
        assert_eq!(body["platform"], "windows");
        assert_eq!(body["tags"], serde_json::json!(["lab"]));
        ensure(&m, &store, &client, &f).unwrap();
        assert_eq!(http.count("POST /v1/enroll"), 1, "the stored enrollment is reused");
        // Another CloudURL: enroll again.
        let m2 = ManagedConfig { cloud_url: "https://other.example.com".into(), ..m.clone() };
        let c2 = CloudClient::new("https://other.example.com", http.clone());
        ensure(&m2, &store, &c2, &f).unwrap();
        assert_eq!(http.count("POST /v1/enroll"), 2);
        assert_eq!(store.load().unwrap().unwrap().cloud_url, "https://other.example.com");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn errors() {
        let (http, client, store, m, f, dir) = setup(None);
        assert_eq!(ensure(&m, &store, &client, &f), Err(EnrollError::NoToken));
        let m = ManagedConfig { enrollment_token: Some("t".into()), ..m };
        http.on("POST /v1/enroll", 409, r#"{"error":{"code":"device_revoked","message":"revoked"}}"#);
        assert_eq!(ensure(&m, &store, &client, &f), Err(EnrollError::Revoked));
        // Remembered: the next start doesn't ask the cloud again (same CloudURL).
        assert!(store.revoked_for(&m.cloud_url).is_some());
        assert_eq!(ensure(&m, &store, &client, &f), Err(EnrollError::Revoked));
        assert_eq!(http.count("POST /v1/enroll"), 1);
        // Another CloudURL enrolls afresh.
        let m2 = ManagedConfig { cloud_url: "https://other.example.com".into(), ..m.clone() };
        let c2 = CloudClient::new("https://other.example.com", http.clone());
        reset(&http);
        http.on("POST /v1/enroll", 201, OK);
        assert!(ensure(&m2, &store, &c2, &f).is_ok());
        store.wipe().unwrap();
        reset(&http);
        http.on("POST /v1/enroll", 401, r#"{"error":{"code":"invalid_enrollment_token","message":"The enrollment token is not valid."}}"#);
        assert_eq!(ensure(&m, &store, &client, &f), Err(EnrollError::Refused("The enrollment token is not valid.".into())));
        // Anything else retries (with backoff), even other 4xx answers.
        reset(&http);
        http.on("POST /v1/enroll", 403, r#"{"error":{"code":"forbidden","message":"x"}}"#);
        assert!(matches!(ensure(&m, &store, &client, &f), Err(EnrollError::Retry(_))));
        reset(&http);
        http.on("POST /v1/enroll", 503, "");
        assert!(matches!(ensure(&m, &store, &client, &f), Err(EnrollError::Retry(_))));
        // Final only for exactly those two codes: other 401 / 409 answers, 429, garbage retry.
        for (status, body) in [(401, r#"{"error":{"code":"unauthorized","message":"x"}}"#), (409, r#"{"error":{"code":"conflict","message":"x"}}"#), (429, r#"{"error":{"code":"rate_limited","message":"x"}}"#), (401, ""), (201, "{}")] {
            reset(&http);
            http.on("POST /v1/enroll", status, body);
            assert!(matches!(ensure(&m, &store, &client, &f), Err(EnrollError::Retry(_))), "{status} {body}");
        }
        // No server at all: retry.
        http.routes.lock().unwrap().remove("POST /v1/enroll");
        http.routes.lock().unwrap().remove("POST /v1/enroll/challenge");
        assert!(matches!(ensure(&m, &store, &client, &f), Err(EnrollError::Retry(_))));
        assert_eq!(store.load(), Ok(None), "nothing stored on failure");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A file that will never decode is replaced by a fresh enrollment; one that can't be read
    /// right now is kept and retried (fail closed meanwhile).
    #[test]
    fn damaged_file_enrolls_again_unreadable_retries() {
        let (http, client, store, m, f, dir) = setup(Some("enr_x"));
        http.on("POST /v1/enroll", 201, OK);
        std::fs::write(&store.path, b"\x00not json").unwrap();
        let e = ensure(&m, &store, &client, &f).unwrap();
        assert_eq!(e.device_id, "dev_1");
        assert_eq!(http.count("POST /v1/enroll"), 1);
        assert_eq!(store.load().unwrap().unwrap().device_id, "dev_1");
        // A directory where the file should be: reading fails with an I/O error, not "damaged".
        std::fs::remove_file(&store.path).unwrap();
        std::fs::create_dir(&store.path).unwrap();
        assert!(matches!(ensure(&m, &store, &client, &f), Err(EnrollError::Storage(_))));
        assert_eq!(http.count("POST /v1/enroll"), 1, "not re-enrolled over a file it couldn't read");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn proof_matches_reference_vectors() {
        let id = vec_identity();
        assert_eq!(hex(&id.public()), VEC_DEVICE_PUBLIC);
        let mac = proof_mac(&id, "https://glide.example.com", VEC_CHALLENGE, "host", VEC_SERVER_PUBLIC).unwrap();
        assert_eq!(mac, "8fde813f80db111d76b78cb448a57e6046974cb94b978b34a16ac0ca769932da");
        // Bound to the origin (port included) and kind; the server key is read in any case.
        let mac = proof_mac(&id, "https://glide.example.com:8443", VEC_CHALLENGE, "viewer", &VEC_SERVER_PUBLIC.to_uppercase()).unwrap();
        assert_eq!(mac, "a767ab356057dfa9cc32d91dd405af6010da92e010d4baabbb98b3510a88cd7e");
        // Refused: a low-order server key (all-zero secret), bad hex, a malformed challenge id.
        assert!(proof_mac(&id, "https://glide.example.com", VEC_CHALLENGE, "host", &"00".repeat(32)).is_err());
        assert!(proof_mac(&id, "https://glide.example.com", VEC_CHALLENGE, "host", &"0".repeat(63)).is_err());
        assert!(proof_mac(&id, "https://glide.example.com", VEC_CHALLENGE, "host", &"zz".repeat(32)).is_err());
        for bad in ["", "chl_x\nhost", "chl-1", &"c".repeat(65)] {
            assert!(proof_mac(&id, "https://glide.example.com", bad, "host", VEC_SERVER_PUBLIC).is_err(), "{bad:?}");
        }
    }

    /// Every enrollment asks for a challenge, then sends the proof for this CloudURL and key.
    #[test]
    fn enrollment_proves_the_device_key() {
        let (http, client, store, m, f, dir) = setup(Some("enr_x"));
        http.on("POST /v1/enroll", 201, OK);
        ensure(&m, &store, &client, &f).unwrap();
        let ch = bodies(&http, "/v1/enroll/challenge");
        assert_eq!(ch, vec![serde_json::json!({"enrollment_token":"enr_x","kind":"host","public_key":VEC_DEVICE_PUBLIC})]);
        let req = http.requests.lock().unwrap()[0].clone();
        assert!(req.headers.iter().all(|(k, _)| k != "Authorization"), "no bearer on the challenge");
        let body = bodies(&http, "/v1/enroll").remove(0);
        let mac = proof_mac(&f.identity, "https://c.example.com", VEC_CHALLENGE, "host", VEC_SERVER_PUBLIC).unwrap();
        assert_eq!(body["proof"], serde_json::json!({"challenge_id": VEC_CHALLENGE, "mac": mac}));
        let completed = http.completed.lock().unwrap().clone();
        assert_eq!(completed, vec!["POST /v1/enroll/challenge", "POST /v1/enroll"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A proof refused once (it expired, or was used meanwhile) gets one fresh challenge; refused
    /// again, enrollment retries later with backoff and the token stays usable.
    #[test]
    fn invalid_or_expired_challenge() {
        const INVALID: &str = r#"{"error":{"code":"invalid_proof","message":"The key proof is unknown, expired, already used or does not match this device key."}}"#;
        let (http, client, store, m, f, dir) = setup(Some("enr_x"));
        http.routes.lock().unwrap().clear();
        http.on("POST /v1/enroll/challenge", 201, &challenge_body("chl_first"));
        http.on("POST /v1/enroll/challenge", 201, &challenge_body("chl_second"));
        http.on("POST /v1/enroll", 401, INVALID);
        http.on("POST /v1/enroll", 201, OK);
        assert_eq!(ensure(&m, &store, &client, &f).unwrap().device_id, "dev_1");
        let ids: Vec<_> = bodies(&http, "/v1/enroll").iter().map(|b| b["proof"]["challenge_id"].as_str().unwrap().to_string()).collect();
        assert_eq!(ids, ["chl_first", "chl_second"], "a fresh challenge for the second try");
        store.wipe().unwrap();

        // Refused twice: Retry (not final), two challenges, nothing stored.
        reset(&http);
        http.on("POST /v1/enroll", 401, INVALID);
        let before = (http.count("POST /v1/enroll/challenge"), http.count("POST /v1/enroll"));
        match ensure(&m, &store, &client, &f) {
            Err(EnrollError::Retry(e)) => assert!(e.contains("did not accept this device's key proof"), "{e}"),
            other => panic!("{other:?}"),
        }
        assert_eq!((http.count("POST /v1/enroll/challenge"), http.count("POST /v1/enroll")), (before.0 + 2, before.1 + 2));
        assert_eq!(store.load(), Ok(None));

        // A challenge that can't be answered (low-order server key, malformed id) or refused:
        // no enrollment request at all.
        for (status, body) in [
            (201, format!(r#"{{"challenge_id":"chl_1","server_public_key":"{}"}}"#, "00".repeat(32))),
            (201, challenge_body("chl bad")),
            (201, r#"{"challenge_id":"chl_1"}"#.to_string()),
            (429, r#"{"error":{"code":"rate_limited","message":"x"}}"#.to_string()),
        ] {
            http.routes.lock().unwrap().clear();
            http.on("POST /v1/enroll/challenge", status, &body);
            http.on("POST /v1/enroll", 201, OK);
            let n = http.count("POST /v1/enroll");
            assert!(matches!(ensure(&m, &store, &client, &f), Err(EnrollError::Retry(_))), "{body}");
            assert_eq!(http.count("POST /v1/enroll"), n, "{body}");
        }
        // The token refused at the challenge: final, as on /v1/enroll.
        http.routes.lock().unwrap().clear();
        http.on("POST /v1/enroll/challenge", 401, r#"{"error":{"code":"invalid_enrollment_token","message":"The enrollment token is not valid."}}"#);
        assert_eq!(ensure(&m, &store, &client, &f), Err(EnrollError::Refused("The enrollment token is not valid.".into())));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// `401 proof_required`: final, with a message that says to update Glide; nothing stored and
    /// nothing marked revoked.
    #[test]
    fn proof_required_is_final() {
        let (http, client, store, m, f, dir) = setup(Some("enr_x"));
        http.on("POST /v1/enroll", 401, r#"{"error":{"code":"proof_required","message":"This device is already enrolled."}}"#);
        let e = ensure(&m, &store, &client, &f).unwrap_err();
        assert_eq!(e, EnrollError::UpdateRequired);
        assert!(e.to_string().contains("update Glide"), "{e}");
        assert_eq!(http.count("POST /v1/enroll"), 1, "not retried with another challenge");
        assert_eq!(store.load(), Ok(None));
        assert!(store.revoked_for(&m.cloud_url).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    const OK_OTHER: &str = r#"{"device_id":"dev_2","device_token":"gd_BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB","org":{"id":"org_1","slug":"acme","name":"Acme"}}"#;

    /// Waits (bounded) until `cond` holds.
    fn wait_until(what: &str, cond: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !cond() {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// Two callers enrolling for the first time at once (two session processes): the second
    /// waits for the first's enrollment instead of calling `/v1/enroll` again and saving an older
    /// device token over it. And the enrollment lock never deadlocks with the store's own.
    #[test]
    fn concurrent_first_enrollments_enroll_once() {
        let (http, client, store, m, f, dir) = setup(Some("enr_x"));
        http.on("POST /v1/enroll", 201, OK);
        http.on("POST /v1/enroll", 201, OK_OTHER);
        let gate = http.hold("POST /v1/enroll");
        let spawn = || {
            let (m, store, client, f) = (m.clone(), store.clone(), client.clone(), f.clone());
            std::thread::spawn(move || ensure(&m, &store, &client, &f))
        };
        let first = spawn();
        // The first is inside the network call, holding the enrollment lock.
        wait_until("the first /v1/enroll", || http.count("POST /v1/enroll") == 1);
        let second = spawn();
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(http.count("POST /v1/enroll/challenge"), 1, "the second waits for the lock, not the cloud");
        gate.release();
        let (a, b) = (first.join().unwrap().unwrap(), second.join().unwrap().unwrap());
        assert_eq!(http.count("POST /v1/enroll"), 1, "enrolled exactly once");
        assert_eq!((a.device_id.as_str(), a.device_token.as_str()), ("dev_1", "gd_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"));
        assert_eq!((b.device_id.as_str(), b.device_token.as_str()), (a.device_id.as_str(), a.device_token.as_str()));
        assert_eq!(store.load().unwrap().unwrap().device_token, a.device_token);

        // Revoked while the other waits: `mark_revoked` (the store's `.lock`) runs under the
        // enrollment lock without deadlock, and the waiter returns Revoked without asking again.
        store.wipe().unwrap();
        reset(&http);
        http.on("POST /v1/enroll", 409, r#"{"error":{"code":"device_revoked","message":"revoked"}}"#);
        let gate = http.hold("POST /v1/enroll");
        let before = http.count("POST /v1/enroll");
        let first = spawn();
        wait_until("the first /v1/enroll", || http.count("POST /v1/enroll") == before + 1);
        let second = spawn();
        std::thread::sleep(std::time::Duration::from_millis(100));
        gate.release();
        assert_eq!(first.join().unwrap(), Err(EnrollError::Revoked));
        assert_eq!(second.join().unwrap(), Err(EnrollError::Revoked));
        assert_eq!(http.count("POST /v1/enroll"), before + 1);
        assert!(store.revoked_for(&m.cloud_url).is_some());

        // Many at once, nothing held: still one enrollment, one token everywhere.
        store.wipe().unwrap();
        reset(&http);
        http.on("POST /v1/enroll", 201, OK);
        http.on("POST /v1/enroll", 201, OK_OTHER);
        let before = http.count("POST /v1/enroll");
        let all: Vec<_> = (0..8).map(|_| spawn()).collect();
        let tokens: Vec<_> = all.into_iter().map(|t| t.join().unwrap().unwrap().device_token).collect();
        assert_eq!(http.count("POST /v1/enroll"), before + 1);
        assert!(tokens.iter().all(|t| *t == tokens[0]), "one device token for every caller");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A caller waiting for another's enrollment gives up as soon as it is stopped (quitting
    /// isn't held up by the other's network call), and asks the cloud nothing.
    #[test]
    fn stop_ends_the_wait_for_the_enrollment_lock() {
        let (http, client, store, m, f, dir) = setup(Some("enr_x"));
        http.on("POST /v1/enroll", 201, OK);
        let gate = http.hold("POST /v1/enroll");
        let first = {
            let (m, store, client, f) = (m.clone(), store.clone(), client.clone(), f.clone());
            std::thread::spawn(move || ensure(&m, &store, &client, &f))
        };
        wait_until("the first /v1/enroll", || http.count("POST /v1/enroll") == 1);
        let stop = StopFlag::new();
        let second = {
            let (m, store, client, f, stop) = (m.clone(), store.clone(), client.clone(), f.clone(), stop.clone());
            std::thread::spawn(move || super::ensure(&m, &store, &client, &f, &stop))
        };
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(!second.is_finished(), "waits while the first holds the lock");
        let t = std::time::Instant::now();
        stop.stop();
        wait_until("the stopped waiter", || second.is_finished());
        assert!(t.elapsed() < std::time::Duration::from_secs(2), "gave up promptly: {:?}", t.elapsed());
        assert_eq!(second.join().unwrap(), Err(EnrollError::Stopped));
        assert_eq!(http.count("POST /v1/enroll/challenge"), 1, "the stopped one never asked the cloud");
        gate.release();
        assert_eq!(first.join().unwrap().unwrap().device_id, "dev_1");
        // Already stopped: no wait at all, even with the lock free.
        assert_eq!(super::ensure(&m, &store, &client, &f, &stop).map(|e| e.device_id), Ok("dev_1".into()), "a usable enrollment needs no lock");
        store.wipe().unwrap();
        assert_eq!(super::ensure(&m, &store, &client, &f, &stop), Err(EnrollError::Stopped));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The same race between two processes (this test runs itself as the second one, as
    /// `store::tests::interprocess_updates_of_different_fields_all_stick` does): the child,
    /// started while the parent is enrolling, ends up with the parent's device token and never
    /// calls `/v1/enroll` itself (it would get another token).
    #[test]
    fn interprocess_first_enrollments_enroll_once() {
        if let Some(dir) = std::env::var_os("GLIDE_ENROLL_LOCK_CHILD") {
            let (http, client, _, m, f, own) = setup(Some("enr_x"));
            let _ = std::fs::remove_dir_all(own);
            let store = Store::new(std::path::Path::new(&dir), Kind::Host.file(), Arc::new(Plain));
            http.on("POST /v1/enroll", 201, OK_OTHER);
            let e = ensure(&m, &store, &client, &f).unwrap();
            let out = format!("{} {} {}", http.count("POST /v1/enroll"), e.device_id, e.device_token);
            std::fs::write(std::path::Path::new(&dir).join("child.out"), out).unwrap();
            return;
        }
        let (http, client, store, m, f, dir) = setup(Some("enr_x"));
        http.on("POST /v1/enroll", 201, OK);
        let gate = http.hold("POST /v1/enroll");
        let first = {
            let (m, store, client, f) = (m.clone(), store.clone(), client.clone(), f.clone());
            std::thread::spawn(move || ensure(&m, &store, &client, &f))
        };
        wait_until("the parent's /v1/enroll", || http.count("POST /v1/enroll") == 1);
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "cloud::enroll::tests::interprocess_first_enrollments_enroll_once", "--test-threads=1", "--quiet"])
            .env("GLIDE_ENROLL_LOCK_CHILD", &dir)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // Long enough for the child to start and block on the enrollment lock (if it is slower,
        // it finds the enrollment on its first look: the same outcome).
        std::thread::sleep(std::time::Duration::from_millis(300));
        gate.release();
        let a = first.join().unwrap().unwrap();
        assert!(child.wait().unwrap().success(), "the second process failed");
        let out = std::fs::read_to_string(dir.join("child.out")).unwrap();
        assert_eq!(out, format!("0 {} {}", a.device_id, a.device_token), "the child reused the parent's enrollment");
        assert_eq!(store.load().unwrap().unwrap().device_token, a.device_token);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn device_refresh() {
        let (http, client, store, m, f, dir) = setup(Some("t"));
        http.on("POST /v1/enroll", 201, OK);
        let mut e = ensure(&m, &store, &client, &f).unwrap();
        let dc = client.clone().with_device(&e.device_token);
        http.on("GET /v1/device", 200, r#"{"device_id":"dev_1","kind":"host","name":"Front desk","tags":["lobby","staff"],"org":{"id":"org_1","slug":"acme","name":"Acme Corp"},"settings":{}}"#);
        let d = refresh_device(&store, &dc, &mut e).unwrap();
        assert_eq!(d.name, "Front desk");
        assert_eq!((e.device_name.as_str(), e.org_name.as_str(), e.tags.clone()), ("Front desk", "Acme Corp", vec!["lobby".to_string(), "staff".to_string()]));
        let saved = store.load().unwrap().unwrap();
        assert_eq!((saved.device_name.as_str(), saved.org_name.as_str(), saved.tags.len()), ("Front desk", "Acme Corp", 2));
        assert_eq!(saved.settings.map(|s| s.lan_mode), Some(false), "settings untouched (the hub's are authoritative)");
        let req = http.requests.lock().unwrap().last().cloned().unwrap();
        assert!(req.headers.contains(&("Authorization".into(), format!("Bearer {}", e.device_token))));
        // An empty name or org from the cloud doesn't wipe what is known.
        http.routes.lock().unwrap().clear();
        http.on("GET /v1/device", 200, r#"{"device_id":"dev_1","tags":[]}"#);
        refresh_device(&store, &dc, &mut e).unwrap();
        assert_eq!((e.device_name.as_str(), e.org_name.as_str(), e.tags.len()), ("Front desk", "Acme Corp", 0));
        // 401: returned for the caller to treat as revoked.
        http.routes.lock().unwrap().clear();
        http.on("GET /v1/device", 401, "");
        assert!(refresh_device(&store, &dc, &mut e).unwrap_err().is_unauthorized());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn settings_are_remembered() {
        let (http, client, store, m, f, dir) = setup(Some("t"));
        http.on("POST /v1/enroll", 201, OK);
        ensure(&m, &store, &client, &f).unwrap();
        let s = Settings { lan_mode: true, allow_local_pairing: false, ..Settings::default() };
        remember_settings(&store, &s);
        assert_eq!(store.load().unwrap().unwrap().settings, Some(s));
        let _ = std::fs::remove_dir_all(dir);
    }
}
