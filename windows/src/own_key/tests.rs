use super::*;
use std::path::PathBuf;
use std::process::Command;

const X: [u8; 32] = [7; 32];

fn directory() -> PathBuf {
    let dir = crate::cloud::store::temp_dir("signing").join("Glide");
    fs::create_dir(&dir).unwrap();
    dir
}

fn key(dir: &Path, role: Role, public: &[u8; 32]) -> Vec<u8> {
    load_or_create(dir, role, public).unwrap().0.public_key().to_vec()
}

#[test]
fn updater_only_reports_existing_usable_keys() {
    use crate::update::proof::{wrong, Standing};
    let host = directory();
    let viewer = directory();
    let snapshot = || {
        let mut s = Standing::default();
        s.check_signers(Some(&host), Some(&viewer));
        s
    };
    let empty = snapshot();
    assert_eq!(empty, Standing { checks_signing_keys: true, ..Standing::default() });
    assert_eq!(fs::read_dir(&host).unwrap().count() + fs::read_dir(&viewer).unwrap().count(), 0);
    let v = crate::identity::load_or_create(Some(&viewer)).unwrap().0.public();
    let h = crate::host::trust::load_or_create_identity(&host).unwrap().0.public();
    assert_eq!(snapshot(), empty);
    assert_eq!(fs::read_dir(&host).unwrap().count() + fs::read_dir(&viewer).unwrap().count(), 2);

    let digest = |bytes: Vec<u8>| crate::util::hex(&Sha256::digest(bytes));
    let viewer_hash = digest(key(&viewer, Role::Viewer, &v));
    let one = snapshot();
    assert_eq!(one.viewer_mldsa65.as_ref(), Some(&viewer_hash));
    assert_eq!(one.host_mldsa65, None);
    assert!(wrong(&one, &empty, "").unwrap().contains("viewer"));
    assert_eq!(wrong(&empty, &one, ""), None);

    let host_hash = digest(key(&host, Role::Host, &h));
    let both = snapshot();
    assert_eq!(both.host_mldsa65.as_ref(), Some(&host_hash));
    assert_eq!(wrong(&one, &both, ""), None);
    assert!(wrong(&both, &one, "").unwrap().contains("host"));
    // The updater checks both keys even if the new version turns session proofs off.
    let reply = serde_json::to_vec(&snapshot()).unwrap();
    let now: Standing = serde_json::from_slice(&reply).unwrap();
    assert_eq!(now, both);
    assert_eq!(wrong(&both, &now, ""), None);

    let file = viewer.join(Role::Viewer.name(&v));
    let modified = || fs::metadata(&file).unwrap().modified().unwrap();
    let before = modified();
    assert_eq!(wrong(&both, &snapshot(), ""), None);
    assert_eq!(modified(), before);
    fs::write(&file, b"damaged").unwrap();
    let damaged = snapshot();
    assert_eq!(damaged.viewer_mldsa65, None);
    assert_eq!(fs::read(&file).unwrap(), b"damaged");
    assert_eq!(wrong(&damaged, &both, ""), None);
    assert!(wrong(&both, &damaged, "").unwrap().contains("viewer"));
    fs::remove_file(&file).unwrap();
    let _ = key(&viewer, Role::Viewer, &v);
    assert!(wrong(&both, &snapshot(), "").unwrap().contains("viewer"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(snapshot().viewer_mldsa65, None);
        assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, 0o644);
    }
}

#[test]
fn bound_to_role_and_full_key() {
    let dir = directory();
    let mut other = X;
    other[31] += 1;
    let original = key(&dir, Role::Host, &X);
    assert_ne!(original, key(&dir, Role::Viewer, &X));
    assert_ne!(original, key(&dir, Role::Host, &other));
    assert_eq!(original, key(&dir, Role::Host, &X));
    let path = dir.join(Role::Host.name(&X));
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    }
    #[cfg(windows)]
    {
        let bytes = fs::read(&path).unwrap();
        let blob = &bytes[..bytes.len() - 32];
        assert!(crate::win::dpapi::unprotect(blob, crate::win::dpapi::IDENTITY_ENTROPY).is_err());
        assert!(crate::win::dpapi::unprotect(blob, Role::Viewer.name(&X).as_bytes()).is_err());
    }
    let copy = directory();
    fs::copy(&path, copy.join(Role::Host.name(&X))).unwrap();
    assert_eq!(original, key(&copy, Role::Host, &X));
    fs::copy(path, copy.join(Role::Host.name(&other))).unwrap();
    assert!(matches!(load_or_create(&copy, Role::Host, &other), Err(Failure::Damaged)));
}

#[test]
fn failures_never_replace_a_record() {
    let dir = directory();
    let path = dir.join(Role::Host.name(&X));
    let result = load(&dir, Role::Host, &X, |_| Err(Failure::Random), |_| {});
    assert!(matches!(result, Err(Failure::Random)));
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    fs::create_dir(&path).unwrap();
    assert!(matches!(load_or_create(&dir, Role::Host, &X), Err(Failure::Unreadable)));
    fs::remove_dir(&path).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("dangling", &path).unwrap();
        assert!(matches!(load_or_create(&dir, Role::Host, &X), Err(Failure::Unreadable)));
        assert!(path.is_symlink());
        fs::remove_file(&path).unwrap();
    }
    let original = key(&dir, Role::Host, &X);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(original, key(&dir, Role::Host, &X));
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }
    #[cfg(windows)]
    {
        let writable = fs::metadata(&path).unwrap().permissions();
        let mut permissions = writable.clone();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions).unwrap();
        assert!(matches!(load_or_create(&dir, Role::Host, &X), Err(Failure::Unreadable)));
        fs::set_permissions(&path, writable).unwrap();
        assert_eq!(original, key(&dir, Role::Host, &X));
        // Intact file, but the current entropy cannot unlock the blob.
        let mut blob = crate::win::dpapi::protect(&[1; 32], b"other", "fixture").unwrap();
        let digest = checksum(&Role::Host.name(&X), &blob);
        blob.extend_from_slice(&digest);
        fs::write(&path, &blob).unwrap();
        assert!(matches!(load_or_create(&dir, Role::Host, &X), Err(Failure::Unreadable)));
        assert!(fs::read(&path).unwrap() == blob);
    }
    let mut bytes = Zeroizing::new(fs::read(&path).unwrap());
    bytes[5] ^= 1;
    for damaged in [&bytes[..], &bytes[..31], &[]] {
        fs::write(&path, damaged).unwrap();
        assert!(matches!(load_or_create(&dir, Role::Host, &X), Err(Failure::Damaged)));
        assert!(Zeroizing::new(fs::read(&path).unwrap()).as_slice() == damaged);
    }
}

#[test]
fn verify_the_stored_seed_before_use() {
    let dir = directory();
    let other = directory();
    let winner = key(&other, Role::Host, &X);
    let name = Role::Host.name(&X);
    let result = load(
        &dir,
        Role::Host,
        &X,
        |_| Ok(()),
        |step| {
            if step == "published" {
                fs::copy(other.join(&name), dir.join(&name)).unwrap();
            }
        },
    );
    assert!(matches!(result, Err(Failure::ReadBack)));
    assert_eq!(winner, key(&dir, Role::Host, &X));
}

fn worker(dir: &Path, job: &str) -> Command {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", "own_key::tests::worker_process", "--nocapture"])
        .env("GLIDE_TEST_OWN_DIR", dir)
        .env("GLIDE_TEST_OWN_JOB", job);
    cmd
}

#[test]
fn worker_process() {
    let Some(dir) = std::env::var_os("GLIDE_TEST_OWN_DIR").map(PathBuf::from) else { return };
    let job = std::env::var("GLIDE_TEST_OWN_JOB").unwrap();
    #[cfg(target_os = "linux")]
    if job == "paths" {
        let host = crate::host::trust::config_dir().unwrap();
        let viewer = crate::config::config_dir().unwrap();
        assert_eq!(host, dir.join(".config/glide"));
        assert_eq!(viewer, dir.join("xdg/glide"));
        let h = crate::host::trust::load_or_create_identity(&host).unwrap().0;
        let v = crate::identity::load_or_create(Some(&viewer)).unwrap().0;
        key(&host, Role::Host, &h.public());
        key(&viewer, Role::Viewer, &v.public());
        assert!(crate::host::trust::identity_path(&host).is_file() && host.join(Role::Host.name(&h.public())).is_file());
        assert!(crate::identity::identity_path(&viewer).is_file() && viewer.join(Role::Viewer.name(&v.public())).is_file());
        return;
    }
    let (loaded, how) = load(
        &dir,
        Role::Host,
        &X,
        |b| getrandom::fill(b).map_err(|_| Failure::Random),
        |step| {
            if step == job {
                std::process::exit(77);
            }
            if step == "flushed" && matches!(job.as_str(), "a" | "b") {
                fs::write(dir.join(&job), []).unwrap();
                let start = std::time::Instant::now();
                while !dir.join(if job == "a" { "b" } else { "a" }).exists() {
                    assert!(start.elapsed().as_secs() < 15);
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
        },
    )
    .unwrap();
    fs::write(dir.join(format!("{how:?}")), loaded.public_key()).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn linux_paths() {
    let dir = directory();
    assert!(worker(&dir, "paths")
        .env_remove("GLIDE_CONFIG_DIR")
        .env("HOME", &dir)
        .env("XDG_CONFIG_HOME", dir.join("xdg"))
        .status()
        .unwrap()
        .success());
    assert!(dir.join("xdg/glide/identity.key").exists());
}

#[cfg(windows)]
#[test]
fn temporary_file_owner_must_match_the_user_or_token_default() {
    assert!(owns_temporary_file("user", "user", Some("default")));
    assert!(owns_temporary_file("default", "user", Some("default")));
    assert!(!owns_temporary_file("other", "user", Some("default")));
    assert!(owns_temporary_file("user", "user", None));
    assert!(!owns_temporary_file("other", "user", None));
}

#[test]
fn startup_only_removes_old_temporary_files_for_its_role() {
    use std::time::{Duration, SystemTime};
    let dir = directory();
    let tmp = |role: Role, n: u8| dir.join(format!("{}.{}.tmp", role.name(&X), crate::util::hex(&[n; 16])));
    let old = tmp(Role::Host, 1);
    let fresh = tmp(Role::Host, 2);
    let other = tmp(Role::Viewer, 3);
    let directory = tmp(Role::Host, 4);
    let malformed = dir.join(format!("{}.short.tmp", Role::Host.name(&X)));
    let extra = old.with_extension("tmp.bak");
    let age = SystemTime::now() - Duration::from_secs(2 * 86_400);
    for path in [&old, &other, &malformed, &extra] {
        File::create(path).unwrap().set_modified(age).unwrap();
    }
    fs::create_dir(&directory).unwrap();
    fs::write(&fresh, b"writing").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&other, tmp(Role::Host, 5)).unwrap();

    key(&dir, Role::Host, &X);
    assert!(!old.exists());
    for path in [&fresh, &other, &directory, &malformed, &extra] {
        assert!(path.exists());
    }
    #[cfg(unix)]
    assert!(tmp(Role::Host, 5).is_symlink());
}

#[test]
fn abrupt_exit_at_each_step() {
    for step in ["drawn", "opened", "partial", "written", "flushed", "linked", "published", "verified", "synced"] {
        let dir = directory();
        assert_eq!(worker(&dir, step).status().unwrap().code(), Some(77));
        let present = matches!(step, "linked" | "published" | "verified" | "synced");
        assert_eq!(dir.join(Role::Host.name(&X)).exists(), present);
        let (k, how) = load_or_create(&dir, Role::Host, &X).unwrap();
        assert_eq!(how, if present { Loaded::Existing } else { Loaded::Created });
        assert_eq!(k.public_key(), key(&dir, Role::Host, &X));
    }
}

#[test]
fn simultaneous_publishers_agree() {
    let dir = directory();
    let mut a = worker(&dir, "a").spawn().unwrap();
    let b = worker(&dir, "b").status().unwrap();
    assert!(a.wait().unwrap().success() && b.success());
    let expected = key(&dir, Role::Host, &X);
    for how in ["Created", "AnotherWriter"] {
        assert_eq!(fs::read(dir.join(how)).unwrap(), expected);
    }
    assert_eq!(fs::read_dir(dir).unwrap().count(), 5);
}

#[test]
fn sync_before_use_even_after_a_failed_sync_or_lost_race() {
    use std::cell::RefCell;
    for (start, how) in [("new", Loaded::Created), ("existing", Loaded::Existing), ("race", Loaded::AnotherWriter)] {
        let dir = directory();
        let events = RefCell::new(Vec::new());
        let run = |fail: bool| {
            load_with_sync(
                &dir,
                Role::Host,
                &X,
                |b| getrandom::fill(b).map_err(|_| Failure::Random),
                |step| {
                    if step == "flushed" && start == "race" {
                        key(&dir, Role::Host, &X);
                    }
                    events.borrow_mut().push(step.to_owned());
                },
                |target| {
                    assert_eq!(target.metadata()?.is_dir(), cfg!(unix));
                    events.borrow_mut().push("sync".to_owned());
                    if fail {
                        Err(io::Error::other("sync failed"))
                    } else {
                        target.sync_all()
                    }
                },
            )
        };
        if start == "existing" {
            key(&dir, Role::Host, &X);
        }
        let (first, result) = run(false).unwrap();
        assert_eq!(result, how);
        let before = events.take();
        assert_eq!(&before[before.len() - 3..], ["verified", "sync", "synced"]);
        if start == "new" {
            assert_eq!(
                before,
                ["drawn", "opened", "partial", "written", "flushed", "linked", "published", "verified", "sync", "synced"]
            );
        }
        assert!(matches!(run(true), Err(Failure::Write)));
        assert_eq!(events.take(), ["verified", "sync"]);
        assert_eq!(first.public_key(), run(false).unwrap().0.public_key());
        assert_eq!(events.take(), ["verified", "sync", "synced"]);
    }
    let dir = directory();
    let failed = load_with_sync(&dir, Role::Host, &X, |_| Ok(()), |_| {}, |_| Err(io::Error::other("sync failed")));
    assert!(matches!(failed, Err(Failure::Write)));
    let (stored, how) = load_or_create(&dir, Role::Host, &X).unwrap();
    assert_eq!(how, Loaded::Existing);
    assert_eq!(stored.public_key(), SigningKey::from_seed(&mut [0; 32]).unwrap().public_key());
}

#[cfg(unix)]
#[test]
fn linked_settings_stay_on_the_open_directory() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let root = directory();
    let (first, second, link) = (root.join("custom"), root.join("other"), root.join("settings"));
    fs::create_dir(&first).unwrap();
    fs::create_dir(&second).unwrap();
    fs::set_permissions(&first, fs::Permissions::from_mode(0o755)).unwrap();
    symlink(&first, &link).unwrap();
    let (stored, _) = load(
        &link,
        Role::Host,
        &X,
        |_| Ok(()),
        |step| {
            if step == "drawn" {
                fs::remove_file(&link).unwrap();
                symlink(&second, &link).unwrap();
            }
        },
    )
    .unwrap();
    assert_eq!(stored.public_key(), key(&first, Role::Host, &X));
    assert_eq!(fs::read_dir(&second).unwrap().count(), 0);
    assert_eq!(fs::metadata(&first).unwrap().permissions().mode() & 0o777, 0o755);
    fs::set_permissions(&first, fs::Permissions::from_mode(0o775)).unwrap();
    assert!(matches!(load_or_create(&first, Role::Host, &X), Err(Failure::Unreadable)));
}
