//! Updating Glide (docs/design/UPDATES.md): finding out about a newer version, checking that a
//! download comes from this project, installing it, and going back if it doesn't run.
//!
//! Platform independent and unit-tested; `win::update` does the Windows work.

pub mod flow;
pub mod get;
pub mod list;
pub mod memory;
#[cfg(test)]
mod mldsa;
pub mod proof;
pub mod shown;
pub mod swap;
pub mod version;
pub mod words;
pub mod zip;

/// These public pairs are part of the program. Without both, Glide neither checks nor installs updates.
pub const KEYS_FILE: &str = include_str!("../../../packaging/update-keys.txt");

/// The way to other keys is in no other build: tests/release-files.ps1 looks for `test_mark`'s text
/// in the finished programs before they are published.
pub fn keys() -> list::Keys {
    #[cfg(feature = "test-hooks")]
    if let Some(k) = crate::util::test_hook("GLIDE_TEST_UPDATE_PAIRS") {
        return list::Keys::parse_pairs(&k);
    }
    list::Keys::parse_pairs(KEYS_FILE)
}

/// A test's own server instead of GitHub.
pub fn test_server() -> Option<String> {
    #[cfg(feature = "test-hooks")]
    return crate::util::test_hook("GLIDE_TEST_UPDATE_URL");
    #[cfg(not(feature = "test-hooks"))]
    None
}

/// Seconds since 1970.
pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// This program's version. Test builds take it from the end of their own file, so that one build can
/// play the old and the new version (tests/update.ps1).
pub fn running() -> &'static str {
    #[cfg(feature = "test-hooks")]
    if let Some(v) = test_mark("GLIDE-TEST-VERSION") {
        static V: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        return V.get_or_init(|| v);
    }
    crate::version::VERSION
}

/// The version of a Glide.exe, whatever computer it is for, from the properties that Windows shows
/// for the file (build.rs). None: it has none, or it is damaged there.
pub fn version_of(exe: &std::path::Path) -> Option<String> {
    version_in(&std::fs::read(exe).ok()?)
}

fn version_in(b: &[u8]) -> Option<String> {
    // Put together here, so that the program itself doesn't have this text a second time.
    let wide = |s: &str| s.bytes().flat_map(|c| [c, 0]).collect::<Vec<u8>>();
    let find = |b: &[u8], what: &[u8]| b.windows(what.len()).position(|w| w == what).map(|i| i + what.len());
    let at = find(b, &wide("VS_VERSION_INFO\0"))?;
    let info = &b[at..b.len().min(at + 4096)];
    let value = &info[find(info, &wide("ProductVersion\0"))?..];
    let text: String = value.chunks_exact(2).map(|c| char::from_u32(u32::from(u16::from_le_bytes([c[0], c[1]]))).unwrap_or('?')).skip_while(|c| *c == '\0').take_while(|c| *c != '\0').take(100).collect();
    version::Version::parse(&text)?;
    #[cfg(feature = "test-hooks")]
    if let Some(v) = mark(b, "GLIDE-TEST-VERSION") {
        return Some(v);
    }
    Some(text)
}

/// `NAME value;` in the last 200 bytes of this program's file.
#[cfg(feature = "test-hooks")]
pub fn test_mark(name: &str) -> Option<String> {
    mark(&std::fs::read(std::env::current_exe().ok()?).ok()?, name)
}

#[cfg(feature = "test-hooks")]
fn mark(b: &[u8], name: &str) -> Option<String> {
    let end = String::from_utf8_lossy(&b[b.len().saturating_sub(200)..]).into_owned();
    Some(end.split_once(&format!("{name} "))?.1.split(';').next()?.to_string())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::get::Net;
    use super::list::Keys;
    use ed25519_dalek::{Signer as _, SigningKey};
    use sha2::{Digest, Sha256};
    use std::collections::HashMap;

    fn base64(b: &[u8]) -> String {
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        b.chunks(3)
            .flat_map(|c| {
                let n = c.iter().fold(0u32, |n, b| n << 8 | u32::from(*b)) << (8 * (3 - c.len()));
                (0..4).map(move |i| if i <= c.len() { A[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' })
            })
            .collect()
    }

    pub fn unbase64(s: &str) -> Vec<u8> {
        super::list::base64(s.as_bytes()).unwrap()
    }

    /// A program with a version, as Windows' resources have it.
    pub fn program(version: &str) -> Vec<u8> {
        let text = format!("VS_VERSION_INFO\0\0\0StringFileInfo\0ProductName\0Glide\0ProductVersion\0\0{version}\0\0VarFileInfo\0");
        [b"MZ".to_vec(), text.encode_utf16().flat_map(u16::to_le_bytes).collect(), b"the rest".to_vec()].concat()
    }

    #[test]
    fn the_version_of_a_program() {
        for v in ["0.9.8", "1.0.0-rc.1", "12.0.345"] {
            assert_eq!(super::version_in(&program(v)).as_deref(), Some(v));
        }
        let p = program("1.2.3");
        for n in 0..p.len() {
            // Cut off: at most a shorter version, never something else.
            assert!(super::version_in(&p[..n]).is_none_or(|v| "1.2.3".starts_with(&v)), "{n}");
        }
        for not in [&b""[..], b"no program at all", &program(""), &program("Glide"), &program("1.2")] {
            assert_eq!(super::version_in(not), None);
        }
    }

    /// Makes signed lists.
    pub struct Signer {
        key: SigningKey,
        spare: bool,
        pub keys: Keys,
        /// The key file.
        pub text: String,
    }

    impl Signer {
        pub fn new() -> Signer {
            let (key, spare) = Self::pair();
            let line = |n: &str, k: &SigningKey| format!("{n} {}\n", base64(k.verifying_key().as_bytes()));
            let text = line("current", &key) + &line("spare", &spare);
            let text = Self::paired_text(&text);
            Signer { keys: Keys::parse_pairs(&text), key, text, spare: false }
        }

        fn partner(spare: bool) -> &'static ml_dsa::SigningKey<ml_dsa::MlDsa65> {
            static KEYS: [std::sync::OnceLock<ml_dsa::SigningKey<ml_dsa::MlDsa65>>; 2] = [const { std::sync::OnceLock::new() }; 2];
            KEYS[usize::from(spare)].get_or_init(|| ml_dsa::SigningKey::from_seed(&crate::handshake::random32().into()))
        }

        fn paired_text(text: &str) -> String {
            use ml_dsa::Keypair;
            text.lines().enumerate().map(|(i, line)| format!("{line} {}\n", base64(&Self::partner(i == 1).verifying_key().encode()))).collect()
        }

        /// Exercise the original signed payload vectors inside a second signature.
        pub fn with_partners(text: &str) -> Keys {
            Keys::parse_pairs(&Self::paired_text(text))
        }

        pub fn wrap(inner: &[u8], spare: bool) -> Vec<u8> {
            let sig = Self::partner(spare).expanded_key().sign_deterministic(inner, b"glide-update-mldsa65-v1").unwrap();
            [format!("glide-update-mldsa65-v1 {}\n", base64(&sig.encode())).as_bytes(), inner].concat()
        }

        /// One that signs with the spare key.
        pub fn spare() -> Signer {
            Signer { key: Self::pair().1, spare: true, ..Signer::new() }
        }

        /// The same two in all of a run.
        fn pair() -> (SigningKey, SigningKey) {
            static KEYS: std::sync::OnceLock<(SigningKey, SigningKey)> = std::sync::OnceLock::new();
            let new = || SigningKey::from_bytes(&crate::handshake::random32());
            KEYS.get_or_init(|| (new(), new())).clone()
        }

        /// `zip`: the Windows download, with these files.
        pub fn list(&self, version: &str, number: u64, zip: &[u8], files: &[(&str, &[u8])]) -> Vec<u8> {
            let hash = |b: &[u8]| crate::util::hex(&Sha256::digest(b));
            let contents: Vec<_> = files.iter().map(|(n, b)| serde_json::json!({"name": n, "size": b.len(), "sha256": hash(b)})).collect();
            let payload = serde_json::json!({
                "type": "glide-update", "version": version, "date": "2027-01-15", "number": number,
                "files": [{"for": "windows-x64", "name": format!("Glide-{version}-windows-x64.zip"), "size": zip.len(), "sha256": hash(zip), "contents": contents}],
                "notes": [{"kind": "new", "text": "Something."}],
            })
            .to_string();
            self.signed(&payload)
        }

        pub fn signed(&self, payload: &str) -> Vec<u8> {
            let message = format!("glide-update-v1\n{payload}");
            let inner = format!("glide-update-v1 {}\n{payload}", base64(&self.key.sign(message.as_bytes()).to_bytes()));
            Self::wrap(inner.as_bytes(), self.spare)
        }
    }

    /// Nobody must be asked for anything.
    pub struct NoWeb;

    impl Net for NoWeb {
        fn get(&self, url: &str, _: u64, _: &mut dyn FnMut(u64) -> bool) -> Result<Vec<u8>, String> {
            panic!("asked for {url}");
        }
    }

    #[derive(Default)]
    pub struct Web(HashMap<String, Vec<u8>>);

    impl Web {
        pub fn with(mut self, url: &str, body: Vec<u8>) -> Web {
            self.0.insert(url.into(), body);
            self
        }
    }

    impl Net for Web {
        fn get(&self, url: &str, max: u64, progress: &mut dyn FnMut(u64) -> bool) -> Result<Vec<u8>, String> {
            let b = self.0.get(url).ok_or("no connection to GitHub")?;
            if b.len() as u64 > max {
                return Err("larger than it should be".into());
            }
            for part in 1..=4 {
                if !progress(b.len() as u64 * part / 4) {
                    return Err("stopped".into());
                }
            }
            Ok(b.clone())
        }
    }
}
