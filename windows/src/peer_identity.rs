//! Identity proofs (§2.8). Each role has its own map, keyed by the paired X25519
//! public key. Only a confirmed pairing or the last unpair can forget an entry.
use crate::own_key::Role;
use crate::util::{hex, unhex};
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::fs::File;
use std::io;
use std::path::Path;
use std::time::Instant;

pub(crate) const FIELD: &str = "identityKeys";
type Key = [u8; 32];
type Fields = Map<String, Value>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerIdentity {
    pub mldsa65: [u8; 32],
    pub required: bool,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid identityKeys in settings")
}

fn decode(s: &str) -> io::Result<Key> {
    if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid());
    }
    unhex(s).try_into().map_err(|_| invalid())
}

fn entry(value: &Value) -> io::Result<PeerIdentity> {
    Ok(PeerIdentity {
        mldsa65: decode(value["mldsa65"].as_str().ok_or_else(invalid)?)?,
        required: value["required"].as_bool().ok_or_else(invalid)?,
    })
}

// Only the container must be an object. A different container needs a new
// field name. Leave each paired value intact until that peer is looked up.
pub(crate) fn prune(fields: &mut Fields, paired: impl FnOnce() -> HashSet<Key>) -> io::Result<()> {
    let Some(value) = fields.get_mut(FIELD) else { return Ok(()) };
    let map = value.as_object_mut().ok_or_else(invalid)?;
    let paired = paired();
    map.retain(|name, _| decode(name).is_ok_and(|key| paired.contains(&key)));
    if map.is_empty() {
        fields.remove(FIELD);
    }
    Ok(())
}

pub(crate) fn read(fields: &Fields, key: &Key) -> io::Result<Option<PeerIdentity>> {
    let Some(value) = fields.get(FIELD) else { return Ok(None) };
    let map = value.as_object().ok_or_else(invalid)?;
    let k = hex(key);
    let mut found: Option<PeerIdentity> = None;
    for (name, value) in map {
        if name.eq_ignore_ascii_case(&k) {
            let mut current = entry(value)?;
            if let Some(previous) = found {
                if current.mldsa65 != previous.mldsa65 {
                    return Err(invalid());
                }
                current.required |= previous.required;
            }
            found = Some(current);
        }
    }
    Ok(found)
}

pub(crate) fn remove(fields: &mut Fields, key: &Key) {
    if let Some(map) = fields.get_mut(FIELD).and_then(Value::as_object_mut) {
        let k = hex(key);
        map.retain(|s, _| !s.eq_ignore_ascii_case(&k));
        if map.is_empty() {
            fields.remove(FIELD);
        }
    }
}

// Both stores publish by replacement. Hold the original file open so its
// number cannot be recycled, even for a byte-identical re-pair within the
// same second. An unrelated settings write just defers learning one session.
pub(crate) struct Pairing {
    original: Original,
    path: std::path::PathBuf,
    peer: Key,
    role: Role,
    pub(crate) entry: Option<PeerIdentity>,
}

enum Original {
    Number { file: File, id: (u64, u64) },
    // Some network shares have no file numbers. Identical re-pairings are
    // indistinguishable there, but even an in-place edit changes these bytes.
    Contents(String),
}

enum Settings {
    Host(crate::host::trust::HostConfig),
    Viewer(Box<crate::config::Config>),
}

impl Settings {
    fn parse(text: &str, role: Role, peer: Key) -> io::Result<(Self, Option<PeerIdentity>)> {
        Ok(match role {
            Role::Host => {
                let c = crate::host::trust::HostConfig::parse(text).map_err(|_| invalid())?;
                if !c.is_paired(&peer) {
                    return Err(io::ErrorKind::NotFound.into());
                }
                let entry = read(&c.extra, &peer)?;
                (Settings::Host(c), entry)
            }
            Role::Viewer => {
                let c = crate::config::identity_settings(Some(text.as_bytes()))?;
                if !c.paired_keys().contains(&peer) {
                    return Err(io::ErrorKind::NotFound.into());
                }
                let entry = read(&c.extra, &peer)?;
                (Settings::Viewer(Box::new(c)), entry)
            }
        })
    }
}

impl Pairing {
    pub(crate) fn read(path: &Path, role: Role, peer: Key) -> io::Result<Self> {
        Self::read_with(path, role, peer, crate::files::file_id)
    }

    fn read_with(path: &Path, role: Role, peer: Key, number: impl FnOnce(&File, &std::fs::Metadata) -> Option<(u64, u64)>) -> io::Result<Self> {
        let mut file = File::open(path)?;
        let text = io::read_to_string(&mut file)?;
        let (_, entry) = Settings::parse(&text, role, peer)?;
        let original = match number(&file, &file.metadata()?) {
            Some(id) => Original::Number { file, id },
            None => Original::Contents(text),
        };
        Ok(Self { original, path: path.to_owned(), peer, role, entry })
    }

    pub(crate) fn save(self, hash: Key, until: Instant) -> Result<(), &'static str> {
        use crate::identity_proof::in_time;
        in_time(until)?;
        if self.entry.is_some() {
            return Err("keeping saved key");
        }
        let ext = match self.role {
            Role::Host => "json.lock",
            Role::Viewer => "lock",
        };
        let _lock = try_lock(&self.path.with_extension(ext)).map_err(|_| "cannot lock settings")?.ok_or("settings busy")?;
        let mut current = File::open(&self.path).map_err(|_| "cannot reopen settings")?;
        let text = io::read_to_string(&mut current).map_err(|_| "pairing or settings unavailable")?;
        let unchanged = match self.original {
            Original::Number { file, id } => {
                let same = current.metadata().ok().and_then(|m| crate::files::file_id(&current, &m)) == Some(id);
                drop(file);
                same
            }
            Original::Contents(original) => text == original,
        };
        drop(current);
        if !unchanged {
            return Err("settings changed");
        }
        in_time(until)?;
        // An editor can change the contents without replacing the file.
        // Recheck the pairing and preserve any such edits under the writer lock.
        let (mut settings, entry) = Settings::parse(&text, self.role, self.peer).map_err(|_| "pairing or settings unavailable")?;
        if entry.is_some() {
            return Err("keeping saved key");
        }
        in_time(until)?;
        let fields = match &mut settings {
            Settings::Host(c) => &mut c.extra,
            Settings::Viewer(c) => &mut c.extra,
        };
        let map = fields.entry(FIELD).or_insert_with(|| Value::Object(Map::new())).as_object_mut().ok_or("invalid identity map")?;
        map.insert(hex(&self.peer), serde_json::json!({"mldsa65": hex(&hash), "required": false}));
        let text = match &settings {
            Settings::Host(c) => serde_json::to_string_pretty(c).map_err(|_| "cannot encode host settings")? + "\n",
            Settings::Viewer(c) => crate::config::to_json(c),
        };
        in_time(until)?;
        let tmp = crate::host::trust::write_new_private(&self.path, text.as_bytes()).map_err(|_| "cannot stage identity")?;
        // sync_all may have consumed the remaining budget. Never queue a
        // retry or publish its result after the connection timed out.
        crate::config::retry_access(Some(until), || std::fs::rename(&tmp, &self.path)).map_err(|_| {
            let _ = std::fs::remove_file(tmp);
            "cannot save identity"
        })
    }
}

#[cfg(test)]
pub(crate) fn try_learn(path: &Path, role: Role, peer: Key, public: &[u8; crate::mldsa::PUBLIC]) -> io::Result<bool> {
    use sha2::{Digest, Sha256};
    let pairing = match Pairing::read(path, role, peer) {
        Ok(p) => p,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    match pairing.save(Sha256::digest(public).into(), Instant::now() + std::time::Duration::from_secs(5)) {
        Ok(()) => Ok(true),
        Err("settings busy" | "settings changed" | "keeping saved key") => Ok(false),
        Err(reason) => Err(io::Error::other(reason)),
    }
}

/// Don't queue a delayed write. Another session can try again.
pub(crate) fn try_lock(path: &Path) -> io::Result<Option<File>> {
    let lock = File::options().read(true).write(true).create(true).truncate(false).open(path)?;
    match lock.try_lock() {
        Ok(()) => Ok(Some(lock)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{self, Store};
    use crate::connections;
    use crate::host::trust::{self, HostConfig, TrustStore};
    use serde_json::json;
    use std::fs;

    const X: Key = [0xab; 32];
    const M: [u8; crate::mldsa::PUBLIC] = [7; crate::mldsa::PUBLIC];
    const HASH: &str = "bb889e3fb14f854198b8acc271869c0e3b5a9a35f9c316abcbadc069a4f3378f";

    fn file(path: &Path) -> Value {
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    fn paired(tag: &str) -> (Store, TrustStore) {
        let dir = crate::cloud::store::temp_dir(tag);
        let mut viewer = Store::open(Some(dir.clone())).0;
        viewer.pin_host("a:7420", &X, "Studio").unwrap();
        let host = TrustStore::new(Some(dir.join(trust::CONFIG_FILE)), HostConfig::default());
        host.add("Studio", &X).unwrap();
        (viewer, host)
    }

    #[test]
    fn without_file_numbers_only_the_first_session_learns() {
        let (viewer, _host) = paired("network-proof");
        let v = viewer.path().unwrap();
        let h = v.with_file_name(trust::CONFIG_FILE);
        let until = Instant::now() + std::time::Duration::from_secs(5);
        for (path, role) in [(&h, Role::Host), (&v, Role::Viewer)] {
            let read = || Pairing::read_with(path, role, X, |_, _| None).unwrap();
            let edited = read();
            let mut bytes = fs::read(path).unwrap();
            bytes.push(b' ');
            fs::write(path, &bytes).unwrap();
            assert_eq!(edited.save([0; 32], until), Err("settings changed"));
            assert_eq!(fs::read(path).unwrap(), bytes);

            let unpaired = read();
            fs::write(path, "{}").unwrap();
            assert_eq!(unpaired.save([0; 32], until), Err("settings changed"));
            assert_eq!(file(path), json!({}));
            fs::write(path, bytes).unwrap();

            let raced = read();
            for session in 1..=5 {
                let p = read();
                assert_eq!(p.entry.map(|e| e.mldsa65), (session > 1).then_some([1; 32]));
                assert_eq!(p.save([session; 32], until).is_ok(), session == 1);
            }
            assert_eq!(raced.save([6; 32], until), Err("settings changed"));
            assert_eq!(read().entry.unwrap().mldsa65, [1; 32]);
        }
    }

    #[test]
    fn proof_checked_before_an_identical_repair_cannot_be_saved_after_it() {
        let (mut viewer, host) = paired("stale-proof");
        let v = viewer.path().unwrap();
        let h = v.with_file_name(trust::CONFIG_FILE);
        let at_host = Pairing::read(&h, Role::Host, X).unwrap();
        let at_viewer = Pairing::read(&v, Role::Viewer, X).unwrap();
        viewer.pin_host("a:7420", &X, "Studio").unwrap();
        host.add("Studio", &X).unwrap();
        let until = Instant::now() + std::time::Duration::from_secs(5);
        for old in [at_host, at_viewer] {
            assert_eq!(old.save([1; 32], until), Err("settings changed"));
        }
        for (path, role) in [(&h, Role::Host), (&v, Role::Viewer)] {
            let current = Pairing::read(path, role, X).unwrap();
            assert!(current.entry.is_none());
            assert!(current.save([1; 32], Instant::now()).is_err());
            assert!(Pairing::read(path, role, X).unwrap().entry.is_none());
        }
    }

    #[test]
    fn learning_respects_in_place_edits_during_verification() {
        let (viewer, _host) = paired("edited-proof");
        let v = viewer.path().unwrap();
        let h = v.with_file_name(trust::CONFIG_FILE);
        let until = Instant::now() + std::time::Duration::from_secs(5);
        for (path, role) in [(&h, Role::Host), (&v, Role::Viewer)] {
            let mut edited = file(path);
            let old = Pairing::read(path, role, X).unwrap();
            fs::write(path, "{}").unwrap();
            assert!(old.save([1; 32], until).is_err());
            assert_eq!(file(path), json!({}));

            fs::write(path, edited.to_string()).unwrap();
            let old = Pairing::read(path, role, X).unwrap();
            edited[FIELD] = json!({hex(&X): {"mldsa65": HASH, "required": true}});
            fs::write(path, edited.to_string()).unwrap();
            assert_eq!(old.save([1; 32], until), Err("keeping saved key"));
            assert_eq!(file(path), edited);

            edited.as_object_mut().unwrap().remove(FIELD);
            fs::write(path, edited.to_string()).unwrap();
            let old = Pairing::read(path, role, X).unwrap();
            edited["later"] = json!([42]);
            fs::write(path, edited.to_string()).unwrap();
            old.save([1; 32], until).unwrap();
            assert_eq!(file(path)["later"], json!([42]));
            assert_eq!(Pairing::read(path, role, X).unwrap().entry.unwrap().mldsa65, [1; 32]);
        }
    }

    #[test]
    fn learn_once_and_only_while_paired() {
        let (mut viewer, host) = paired("identity-learn");
        let v = viewer.path().unwrap();
        let h = v.with_file_name(trust::CONFIG_FILE);
        for path in [&v, &h] {
            assert!(file(path).get(FIELD).is_none());
        }
        let vl = config::lock_config(&v).unwrap();
        let hl = trust::lock_config(&h).unwrap();
        assert!(!config::try_learn_identity(&v, &X, &M).unwrap());
        assert!(!trust::try_learn_identity(&h, &X, &M).unwrap());
        drop((vl, hl));
        assert!(config::try_learn_identity(&v, &X, &M).unwrap());
        assert!(trust::try_learn_identity(&h, &X, &M).unwrap());
        let other = [9; crate::mldsa::PUBLIC];
        assert!(!config::try_learn_identity(&v, &X, &other).unwrap());
        assert!(!trust::try_learn_identity(&h, &X, &other).unwrap());
        for path in [&v, &h] {
            assert_eq!(file(path)[FIELD], json!({hex(&X): {"mldsa65": HASH, "required": false}}));
        }
        // The viewer was opened before learning. Even a repeat with the same
        // name, address, key and timestamp is a new confirmation.
        viewer.pin_host("a:7420", &X, "Studio").unwrap();
        host.add("Studio", &X).unwrap();
        assert!(config::peer_identity(&v, &X).unwrap().is_none());
        assert!(trust::peer_identity(&h, &X).unwrap().is_none());
        assert!(config::try_learn_identity(&v, &X, &M).unwrap());
        assert!(trust::try_learn_identity(&h, &X, &M).unwrap());
        viewer.forget_host("a:7420").unwrap().unwrap();
        host.remove("Studio").unwrap();
        assert!(!config::try_learn_identity(&v, &X, &M).unwrap());
        assert!(!trust::try_learn_identity(&h, &X, &M).unwrap());
        for path in [&v, &h] {
            assert!(file(path).get(FIELD).is_none());
        }
    }

    #[test]
    fn required_survives_another_address_and_stale_writers() {
        let (mut viewer, _) = paired("identity-required");
        let v = viewer.path().unwrap();
        let h = v.with_file_name(trust::CONFIG_FILE);
        let x = hex(&X).to_ascii_uppercase();
        let entry = json!({"mldsa65": HASH, "required": true, "future": {"n": [null, 5]}});
        for path in [&v, &h] {
            let mut saved = file(path);
            saved[FIELD] = json!({x.clone(): entry, hex(&[2; 32]): entry});
            saved["later"] = json!([1, null]);
            fs::write(path, saved.to_string()).unwrap();
        }
        assert!(!config::try_learn_identity(&v, &X, &M).unwrap());
        assert!(!trust::try_learn_identity(&h, &X, &M).unwrap());
        assert!(config::peer_identity(&v, &[2; 32]).unwrap().is_none());
        assert!(trust::peer_identity(&h, &[2; 32]).unwrap().is_none());
        trust::set_allow_control(&h, true).unwrap();
        viewer
            .try_update(|c| {
                for name in ["a", "b"] {
                    connections::add(c, &connections::Draft { name: name.into(), address: format!("{name}:7420"), ..Default::default() })
                        .unwrap();
                }
                c.recognize("b:7420", &X, None).unwrap();
            })
            .unwrap();
        let ids: Vec<_> = viewer.config.connections.iter().map(|s| s.id.clone()).collect();
        viewer.try_update(|c| assert!(!connections::remove(c, &ids[0]).unwrap().unpaired)).unwrap();
        assert!(config::peer_identity(&v, &X).unwrap().unwrap().required);
        assert!(trust::peer_identity(&h, &X).unwrap().unwrap().required);
        for path in [&v, &h] {
            assert_eq!(file(path)[FIELD], json!({x.clone(): entry}));
            assert_eq!(file(path)["later"], json!([1, null]));
        }
        let mut stale = viewer.clone();
        viewer.try_update(|c| assert!(connections::unpair(c, &ids[1]))).unwrap();
        stale.try_update(|c| c.hud = !c.hud).unwrap();
        assert!(file(&v).get(FIELD).is_none());
    }

    #[test]
    fn non_object_container_is_a_file_error() {
        let (viewer, _) = paired("identity-invalid");
        let v = viewer.path().unwrap();
        let h = v.with_file_name(trust::CONFIG_FILE);
        for bad in [Value::Null, json!([])] {
            for path in [&v, &h] {
                let mut saved = file(path);
                saved[FIELD] = bad.clone();
                fs::write(path, saved.to_string()).unwrap();
            }
            assert!(config::peer_identity(&v, &X).is_err());
            assert!(trust::peer_identity(&h, &X).is_err());
            assert!(config::try_learn_identity(&v, &X, &M).is_err());
            assert!(trust::try_learn_identity(&h, &X, &M).is_err());
            assert!(Store::open(viewer.dir.clone()).0.read_only());
            assert!(trust::set_allow_control(&h, true).is_err());
            assert_eq!(file(&v)[FIELD], bad);
            assert_eq!(file(&h)[FIELD], bad);
        }
    }

    #[test]
    fn damaged_entries_only_block_their_own_peer() {
        const Y: Key = [0xcd; 32];
        let x = hex(&X);
        let valid = json!({"mldsa65": HASH, "required": true});
        for mut map in [
            json!({x.clone(): null}),
            json!({x.clone(): []}),
            json!({x.clone(): {"mldsa65": HASH}}),
            json!({x.clone(): {"mldsa65": HASH, "required": 1}}),
            json!({x.clone(): {"mldsa65": "z".repeat(64), "required": false}}),
            json!({x.clone(): {"later": [1, null], "required": true}}),
            json!({x.clone(): valid, x.to_ascii_uppercase(): null}),
            json!({x.clone(): valid, x.to_ascii_uppercase(): {"mldsa65": "00".repeat(32), "required": false}}),
        ] {
            let (mut viewer, host) = paired("identity-damaged");
            viewer.pin_host("b:7420", &Y, "Desk").unwrap();
            host.add("Desk", &Y).unwrap();
            let v = viewer.path().unwrap();
            let h = v.with_file_name(trust::CONFIG_FILE);
            let seed = |path: &Path, entries: &Value| {
                let mut saved = file(path);
                saved[FIELD] = entries.clone();
                fs::write(path, saved.to_string()).unwrap();
            };
            map[hex(&Y)] = valid.clone();
            seed(&v, &map);
            seed(&h, &map);
            assert!(config::peer_identity(&v, &X).is_err());
            assert!(trust::peer_identity(&h, &X).is_err());
            assert!(config::try_learn_identity(&v, &X, &M).is_err());
            assert!(trust::try_learn_identity(&h, &X, &M).is_err());
            assert!(config::peer_identity(&v, &Y).unwrap().unwrap().required);
            assert!(trust::peer_identity(&h, &Y).unwrap().unwrap().required);
            viewer.try_update(|c| c.hud = !c.hud).unwrap();
            trust::set_allow_control(&h, true).unwrap();
            assert_eq!(file(&v)[FIELD], map);
            assert_eq!(file(&h)[FIELD], map);
            viewer.forget_host("b:7420").unwrap().unwrap();
            host.remove("Desk").unwrap();
            viewer.pin_host("b:7420", &Y, "Desk").unwrap();
            host.add("Desk", &Y).unwrap();
            assert!(config::try_learn_identity(&v, &Y, &M).unwrap());
            assert!(trust::try_learn_identity(&h, &Y, &M).unwrap());
            map[hex(&Y)]["required"] = json!(false);
            assert_eq!(file(&v)[FIELD], map);
            assert_eq!(file(&h)[FIELD], map);

            // Either recovery action removes all spellings, even on a fresh load.
            viewer.pin_host("a:7420", &X, "Studio").unwrap();
            host.add("Studio", &X).unwrap();
            let healthy = json!({hex(&Y): map[hex(&Y)]});
            assert_eq!(file(&v)[FIELD], healthy);
            assert_eq!(file(&h)[FIELD], healthy);
            seed(&v, &map);
            seed(&h, &map);
            viewer.forget_host("a:7420").unwrap().unwrap();
            host.remove("Studio").unwrap();
            assert_eq!(file(&v)[FIELD], healthy);
            assert_eq!(file(&h)[FIELD], healthy);
        }
    }

    #[test]
    fn required_wins_across_spellings_and_bad_names_are_orphans() {
        let (mut viewer, _) = paired("identity-spellings");
        let v = viewer.path().unwrap();
        let x = hex(&X);
        let entries = json!({
            x.clone(): {"mldsa65": HASH, "required": false},
            x.to_ascii_uppercase(): {"mldsa65": HASH.to_ascii_uppercase(), "required": true, "later": 5}
        });
        let mut saved = file(&v);
        saved[FIELD] = entries.clone();
        saved[FIELD]["short"] = Value::Null;
        saved[FIELD]["z".repeat(64)] = Value::Null;
        fs::write(&v, saved.to_string()).unwrap();
        assert!(config::peer_identity(&v, &X).unwrap().unwrap().required);
        assert!(!config::try_learn_identity(&v, &X, &M).unwrap());
        viewer.try_update(|c| c.hud = !c.hud).unwrap();
        assert_eq!(file(&v)[FIELD], entries);
    }

    #[cfg(unix)]
    #[test]
    fn failed_save_does_not_learn() {
        // The file and lock fit in 255 bytes. The staging name exceeds NAME_MAX.
        let (viewer, _) = paired("identity-failed-write");
        let v = viewer.path().unwrap();
        let path = v.with_file_name(format!("{}.json", "a".repeat(240)));
        fs::copy(&v, &path).unwrap();
        drop(config::lock_config(&path).unwrap());
        assert!(config::try_learn_identity(&path, &X, &M).is_err());
        assert_eq!(fs::read(path).unwrap(), fs::read(v).unwrap());
    }

    #[test]
    fn concurrent_processes() {
        const CHILD: &str = "GLIDE_TEST_IDENTITY_DIR";
        if let Some(dir) = std::env::var_os(CHILD) {
            let dir = Path::new(&dir);
            // Each retry stands for another session.
            for attempt in 0..1000 {
                if config::try_learn_identity(&dir.join(config::CONFIG_FILE), &X, &M).unwrap() {
                    break;
                }
                assert!(attempt < 999);
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            trust::set_allow_control(&dir.join(trust::CONFIG_FILE), true).unwrap();
            return;
        }
        let (mut viewer, _) = paired("identity-processes");
        let v = viewer.path().unwrap();
        let h = v.with_file_name(trust::CONFIG_FILE);
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "peer_identity::tests::concurrent_processes", "--quiet"])
            .env(CHILD, v.parent().unwrap())
            .spawn()
            .unwrap();
        for n in 0..20 {
            viewer.try_update(|c| c.listen_port = 7500 + n).unwrap();
        }
        let learned = trust::try_learn_identity(&h, &X, &M).unwrap();
        assert!(child.wait().unwrap().success());
        if !learned {
            assert!(trust::try_learn_identity(&h, &X, &M).unwrap());
        }
        assert_eq!(file(&h)["allowControl"], true);
        assert_eq!(file(&v)["listen_port"], 7519);
        assert_eq!(file(&h)[FIELD][hex(&X)]["mldsa65"], HASH);
        assert_eq!(file(&v)[FIELD][hex(&X)]["mldsa65"], HASH);
    }
}
