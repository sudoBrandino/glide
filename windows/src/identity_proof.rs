//! Ordinary sessions (§2.8). Proofs are advisory. Framing and the applicable
//! handshake deadline still apply even when a signature is bad.
use crate::crypto::{Opener, TAG_LEN};
use crate::handshake::{HFS_VERSION, VIEWER_FLAG_PAIR_REQUEST};
use crate::identity::Identity;
use crate::identity_details::{self, Outcome, Problem};
use crate::mldsa::{self, SigningKey};
use crate::own_key::{self, Role};
use crate::peer_identity::Pairing;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

pub(crate) const ENABLED: bool = true;
pub(crate) const SESSION: u8 = 2;
const PAIR: u8 = 4;
pub(crate) const PROOF: u8 = 0x0b;
pub(crate) const REFUSED: u8 = 6;
const BODY: usize = 2 + mldsa::PUBLIC + mldsa::SIGNATURE + TAG_LEN;
type Key = [u8; 32];

pub(crate) struct Proofs {
    key: SigningKey,
    hash: Key,
    settings: PathBuf,
    failed: AtomicBool,
    #[cfg(test)]
    pub(crate) fail_sign: AtomicBool,
    #[cfg(test)]
    pub(crate) counts: Counts,
}

impl Identity {
    pub(crate) fn start_proofs(&mut self, dir: &Path, role: Role, new_x: bool) {
        self.start_proofs_if(ENABLED, dir, role, new_x);
    }

    fn start_proofs_if(&mut self, enabled: bool, dir: &Path, role: Role, new_x: bool) {
        if enabled {
            self.load_proofs(dir, role, new_x);
        }
    }

    pub(crate) fn load_proofs(&mut self, dir: &Path, role: Role, new_x: bool) {
        let (key, how) = match own_key::load_or_create(dir, role, &self.public()) {
            Ok(k) => k,
            Err(e) => {
                identity_details::failed(role);
                role.log(&format!("signing key unavailable ({e:?}), identity proofs off until restart"));
                return;
            }
        };
        if how == own_key::Loaded::Created && !new_x {
            role.log("created a signing key for this device key");
        }
        let file = match role {
            Role::Viewer => crate::config::CONFIG_FILE,
            Role::Host => crate::host::trust::CONFIG_FILE,
        };
        self.proofs = Some(Arc::new(Proofs::new(key, dir.join(file))));
    }

    pub(crate) fn signer(&self) -> Option<&Proofs> {
        self.proofs.as_deref().filter(|p| !p.failed.load(Ordering::Acquire))
    }
}

impl Role {
    fn context(self) -> &'static [u8] {
        match self {
            Self::Viewer => b"glide identity v1 viewer",
            Self::Host => b"glide identity v1 host",
        }
    }

    fn log(self, line: &str) {
        match self {
            Self::Viewer => crate::viewer_log!("identity: {line}"),
            Self::Host => crate::host::log(&format!("identity: {line}")),
        }
    }
}

pub(crate) fn negotiated(revision: u16, host: u8, viewer: u8) -> Result<bool, &'static str> {
    let proof = viewer & SESSION != 0;
    let offer = if viewer & VIEWER_FLAG_PAIR_REQUEST != 0 { PAIR } else { SESSION };
    if (revision != HFS_VERSION && (host & (SESSION | PAIR) != 0 || proof))
        || (host & PAIR != 0 && host & SESSION == 0)
        || (proof && host & offer == 0)
    {
        return Err("invalid identity flags");
    }
    Ok(proof)
}

pub(crate) struct Transcript {
    pub h: Key,
    pub viewer: Key,
    pub host: Key,
}

impl Transcript {
    // None for a viewer proof. For a host proof use the hash of the key on
    // the wire, even when the viewer's signature didn't check out.
    fn content(&self, sender: Key, viewer_hash: Option<Key>, flags: u8) -> [u8; 161] {
        let mut bytes = [0; 161];
        bytes[..32].copy_from_slice(&self.h);
        bytes[32..64].copy_from_slice(&self.viewer);
        bytes[64..96].copy_from_slice(&self.host);
        bytes[96..128].copy_from_slice(&viewer_hash.unwrap_or(sender));
        if viewer_hash.is_some() {
            bytes[128..160].copy_from_slice(&sender);
        }
        bytes[160] = flags;
        bytes
    }
}

pub(crate) enum Incoming {
    Proof(Vec<u8>),
    Refusal(u8),
}

pub(crate) enum ReceiveError {
    Io(std::io::Error),
    Protocol(&'static str),
}

/// Check the prefix before allocating, then the phase-specific type. Do not
/// teach the general message decoder to accept AuthResult 6.
pub(crate) fn receive(mut r: impl Read, opener: &mut Opener, from: Role) -> Result<Incoming, ReceiveError> {
    let mut prefix = [0; 4];
    r.read_exact(&mut prefix).map_err(ReceiveError::Io)?;
    let n = u32::from_le_bytes(prefix) as usize;
    if n != BODY && !(from == Role::Host && n == 2 + TAG_LEN) {
        return Err(ReceiveError::Protocol("wrong identity proof length"));
    }
    let mut body = vec![0; n];
    r.read_exact(&mut body).map_err(ReceiveError::Io)?;
    opener.open_in_place(&mut body).map_err(|_| ReceiveError::Protocol("identity record failed to decrypt"))?;
    match body.as_slice() {
        [crate::protocol::MSG_AUTH_RESULT, code @ 1..=REFUSED] => Ok(Incoming::Refusal(*code)),
        [PROOF, ..] if n == BODY => Ok(Incoming::Proof(body)),
        _ => Err(ReceiveError::Protocol("expected identity proof")),
    }
}

pub(crate) const DEADLINE: &str = "identity proof deadline exceeded";

pub(crate) fn in_time(until: Instant) -> Result<(), &'static str> {
    if Instant::now() >= until { Err(DEADLINE) } else { Ok(()) }
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct Counts {
    pub(crate) hashes: std::sync::atomic::AtomicUsize,
    pub(crate) checks: std::sync::atomic::AtomicUsize,
    pub(crate) saves: std::sync::atomic::AtomicUsize,
    pub(crate) signs: std::sync::atomic::AtomicUsize,
}

impl Proofs {
    pub(crate) fn new(key: SigningKey, settings: PathBuf) -> Self {
        Self {
            hash: Sha256::digest(key.public_key()).into(),
            key,
            settings,
            failed: AtomicBool::new(false),
            #[cfg(test)]
            fail_sign: AtomicBool::new(false),
            #[cfg(test)]
            counts: Counts::default(),
        }
    }

    pub(crate) fn sign(&self, t: &Transcript, viewer_hash: Option<Key>, until: Instant) -> Result<Vec<u8>, &'static str> {
        in_time(until)?;
        let role = if viewer_hash.is_some() { Role::Host } else { Role::Viewer };
        let content = t.content(self.hash, viewer_hash, 0);
        #[cfg(test)]
        self.counts.signs.fetch_add(1, Ordering::Relaxed);
        let available = !self.failed.load(Ordering::Acquire);
        #[cfg(test)]
        let available = available && !self.fail_sign.load(Ordering::Relaxed);
        // glide_mldsa65_sign checks its own signature before returning.
        let Some(signature) = available.then(|| self.key.sign(&content, role.context()).ok()).flatten() else {
            self.failed.store(true, Ordering::Release);
            identity_details::failed(role);
            role.log("signing failed, identity proofs off until restart");
            return Err("identity signing failed");
        };
        in_time(until)?;
        Ok([&[PROOF, 0], self.key.public_key(), &signature].concat())
    }

    pub(crate) fn pairing(&self, role: Role, peer: Key) -> Option<Pairing> {
        match Pairing::read(&self.settings, role, peer) {
            Ok(p) => Some(p),
            Err(_) => {
                role.log("pairing or identity entry unavailable, skipping learning");
                None
            }
        }
    }

    /// A changed key costs one digest but no signature check. Neither it
    /// nor a bad signature can revoke or replace a saved entry.
    pub(crate) fn check(&self, t: &Transcript, frame: &[u8], pairing: Option<Pairing>, local: Role, until: Instant) -> Result<(Key, Outcome), &'static str> {
        in_time(until)?;
        if frame.len() != BODY - TAG_LEN || frame[0] != PROOF {
            return Err("expected identity proof");
        }
        let public = &frame[2..2 + mldsa::PUBLIC];
        let hash = Sha256::digest(public).into();
        #[cfg(test)]
        self.counts.hashes.fetch_add(1, Ordering::Relaxed);
        let saved = pairing.as_ref().and_then(|p| p.entry);
        let peer = match local { Role::Host => t.viewer, Role::Viewer => t.host };
        if let Some(old) = saved.filter(|e| e.mldsa65 != hash) {
            identity_details::record(local, peer, Some(Problem::Changed(old.mldsa65)));
            local.log("peer signing key changed, keeping saved key");
            return in_time(until).map(|()| (hash, Outcome::One));
        }
        let (sender, viewer_hash) = match local {
            Role::Host => (Role::Viewer, None),
            Role::Viewer => (Role::Host, Some(self.hash)),
        };
        let content = t.content(hash, viewer_hash, frame[1]);
        in_time(until)?;
        #[cfg(test)]
        self.counts.checks.fetch_add(1, Ordering::Relaxed);
        let valid = mldsa::verify(public, &content, sender.context(), &frame[2 + mldsa::PUBLIC..]);
        in_time(until)?;
        if !valid {
            local.log("bad identity signature, ignoring proof");
            return in_time(until).map(|()| (hash, Outcome::One));
        }
        let (outcome, problem) = if saved.is_some() {
            (Outcome::Both, None)
        } else if let Some(p) = pairing {
            #[cfg(test)]
            self.counts.saves.fetch_add(1, Ordering::Relaxed);
            match p.save(hash, until) {
                Ok(()) => (Outcome::Saved, None),
                Err(reason) => {
                    local.log(reason);
                    let problem = match reason {
                        "settings busy" | "settings changed" | "keeping saved key" => Problem::Busy,
                        "pairing or settings unavailable" | "cannot reopen settings" => Problem::Unavailable,
                        _ => Problem::Write,
                    };
                    (Outcome::One, Some(problem))
                }
            }
        } else {
            (Outcome::One, Some(Problem::Unavailable))
        };
        in_time(until)?;
        identity_details::record(local, peer, problem);
        Ok((hash, outcome))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::Sealer;

    #[test]
    fn startup_switch_controls_both_roles_and_disk() {
        let dir = crate::cloud::store::temp_dir("switch");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        for enabled in [false, true] {
            for role in [Role::Host, Role::Viewer] {
                let mut id = Identity::generate();
                id.start_proofs_if(enabled, &dir, role, false);
                assert_eq!(id.signer().is_some(), enabled);
            }
            assert_eq!(dir.read_dir().unwrap().count(), if enabled { 2 } else { 0 });
        }
    }

    #[test]
    fn exact_length_before_reading_body_and_no_success_in_place_of_proof() {
        let key = [1; 32];
        assert_eq!(BODY, 5279);
        assert_eq!(BODY * crate::host::auth::MAX_PREAUTH_CONNECTIONS, 84464);
        for from in [Role::Host, Role::Viewer] {
            for n in [0, 17, 19, 5278, 5280, u32::MAX] {
                let mut data = n.to_le_bytes().to_vec();
                data.extend([1; 10]);
                let mut r = data.as_slice();
                assert!(receive(&mut r, &mut Opener::new(&key), from).is_err());
                assert_eq!(r.len(), 10);
            }
            for code in [0, 7] {
                let wire = Sealer::new(&key).seal(&[crate::protocol::MSG_AUTH_RESULT, code]);
                assert!(receive(wire.as_slice(), &mut Opener::new(&key), from).is_err());
            }
        }
    }

    #[test]
    fn learning_table_keeps_existing_entries_even_with_r() {
        use crate::host::trust::HostConfig;
        use crate::util::{hex, unhex};
        use serde_json::{json, Value};
        let vectors: Value = serde_json::from_str(include_str!("../../docs/identity-vectors.json")).unwrap();
        let table = &vectors["table"];
        let dir = crate::cloud::store::temp_dir("learning-table");
        let path = dir.join("host.json");
        let checker = Proofs::new(SigningKey::from_seed(&mut [3; 32]).unwrap(), path.clone());
        for (state, row) in table["A"].as_object().unwrap() {
            for (column, expected) in table["columns"].as_array().unwrap().iter().zip(row.as_array().unwrap()) {
                let column = column.as_str().unwrap();
                let r = u8::from(column.ends_with(" R"));
                let name = format!("6/2 viewer R={r} host R=0");
                let case = vectors["accepted"].as_array().unwrap().iter().find(|s| s["name"] == name).unwrap();
                let key = |field: &str| -> Key { unhex(case[field].as_str().unwrap()).try_into().unwrap() };
                let t = Transcript { h: key("handshake_hash"), viewer: key("viewer_x"), host: key("host_x") };
                let mut frame = unhex(case["records"][0]["plaintext"].as_str().unwrap());
                let shown: Key = Sha256::digest(&frame[2..2 + mldsa::PUBLIC]).into();
                let old = if column.starts_with("other") { [42; 32] } else { shown };
                let mut c = HostConfig::default();
                c.add("viewer", &t.viewer, std::time::SystemTime::now());
                if state != "unknown" {
                    c.extra.insert("identityKeys".into(), json!({hex(&t.viewer): {"mldsa65": hex(&old), "required": state == "required"}}));
                }
                c.save(&path).unwrap();
                let read = || checker.pairing(Role::Host, t.viewer).unwrap();
                if column != "absent" {
                    if column == "bad signature" {
                        frame[2 + mldsa::PUBLIC] ^= 1;
                    }
                    let until = Instant::now() + std::time::Duration::from_secs(5);
                    let check = |p| checker.check(&t, &frame, p, Role::Host, until).unwrap().1;
                    let stale = read();
                    let outcome = check(Some(read()));
                    if column == "bad signature" || (state != "unknown" && old != shown) {
                        assert_eq!(outcome, Outcome::One);
                    } else if state == "unknown" {
                        assert_eq!(outcome, Outcome::Saved);
                        assert_eq!(check(Some(stale)), Outcome::One);
                        assert_eq!(check(None), Outcome::One);
                        assert_eq!(check(Some(read())), Outcome::Both);
                    } else {
                        assert_eq!(outcome, Outcome::Both);
                    }
                }
                let result = match read().entry {
                    None => "unknown",
                    Some(e) => {
                        assert_eq!(e.mldsa65, if state == "unknown" { shown } else { old });
                        if e.required { "required" } else { "stored" }
                    }
                };
                assert_eq!(result, expected, "{state}, {column}");
            }
        }
    }

    #[test]
    fn no_work_after_expiry() {
        let p = Proofs::new(SigningKey::from_seed(&mut [7; 32]).unwrap(), PathBuf::new());
        let t = Transcript { h: [0; 32], host: [1; 32], viewer: [2; 32] };
        let expired = Instant::now();
        assert!(p.sign(&t, None, expired).is_err());
        assert!(p.check(&t, &[], None, Role::Host, expired).is_err());
        assert_eq!(p.counts.signs.load(Ordering::Relaxed), 0);
        assert_eq!(p.counts.hashes.load(Ordering::Relaxed), 0);
    }
}
