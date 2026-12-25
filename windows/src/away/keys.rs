//! What two paired computers derive from their pinned keys, and the ring and its answer
//! (docs/AWAY_PROTOCOL.md §2; why this second use of the keys is safe: docs/design/AWAY.md).
use crate::crypto::{os_rng, TAG_LEN};
use crate::identity::Identity;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use hkdf::Hkdf;
use sha2::Sha256;
use x25519_dalek::PublicKey;
use zeroize::Zeroizing;

const VERSION: u8 = 1;
const NONCE: usize = 12;
const MAX_SEALED: usize = 512;

pub type Box32 = [u8; 32];
pub type Random = [u8; 16];
pub(crate) type Secret = Zeroizing<[u8; 32]>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Yes,
    Busy,
    NotNow,
}

/// The secrets of one host and one viewer that are paired with each other.
pub struct Pair {
    secret: Secret,
    ring: Secret,
    answer: Secret,
}

/// The keys of one tunnel.
pub struct TunnelKeys {
    pub v2h: Secret,
    pub h2v: Secret,
}

/// `info` starts with the key's label, and no label is the start of another.
fn derive(ikm: &[u8], info: &[&[u8]]) -> Secret {
    expand(Hkdf::new(None, ikm), info)
}

fn expand(from: Hkdf<Sha256>, info: &[&[u8]]) -> Secret {
    let mut out = Zeroizing::new([0u8; 32]);
    from.expand_multi_info(info, out.as_mut()).expect("32 bytes is a valid HKDF output length");
    out
}

pub fn random16() -> Random {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("OS random number generator unavailable");
    b
}

impl Pair {
    /// On the viewer. None when `host` is a key of low order, which would give everybody the same secret.
    pub fn viewer(own: &Identity, host: &[u8; 32]) -> Option<Pair> {
        Self::new(own, host, host, &own.public())
    }
    /// On the host. None as above.
    pub fn host(own: &Identity, viewer: &[u8; 32]) -> Option<Pair> {
        Self::new(own, viewer, &own.public(), viewer)
    }

    fn new(own: &Identity, other: &[u8; 32], host: &[u8; 32], viewer: &[u8; 32]) -> Option<Pair> {
        let shared = own.secret().diffie_hellman(&PublicKey::from(*other)); // wiped on drop
        if !shared.was_contributory() {
            return None;
        }
        let secret = derive(shared.as_bytes(), &[b"glide away pair v1", host, viewer]);
        Some(Pair { ring: derive(&*secret, &[b"ring"]), answer: derive(&*secret, &[b"answer"]), secret })
    }

    pub fn box_at(&self, origin: &str) -> Box32 {
        *derive(&*self.secret, &[b"box", origin.as_bytes()])
    }

    pub fn tunnel(&self, n_v: &Random, n_h: &Random) -> TunnelKeys {
        let call = Hkdf::new(Some(&[&n_v[..], &n_h[..]].concat()), &*self.secret);
        TunnelKeys { v2h: expand(call.clone(), &[b"tunnel v2h"]), h2v: expand(call, &[b"tunnel h2v"]) }
    }

    pub fn seal_ring(&self, at: &Box32, n_v: &Random) -> Vec<u8> {
        self.seal_ring_with(new_nonce(), at, n_v)
    }
    pub(super) fn seal_ring_with(&self, nonce: [u8; NONCE], at: &Box32, n_v: &Random) -> Vec<u8> {
        seal(&self.ring, nonce, &[&b"ring"[..], at].concat(), &[&[VERSION][..], n_v].concat())
    }
    pub fn open_ring(&self, at: &Box32, sealed: &[u8]) -> Option<Random> {
        let p = open(&self.ring, &[&b"ring"[..], at].concat(), sealed)?;
        (p.first() == Some(&VERSION)).then_some(())?;
        p.get(1..17)?.try_into().ok()
    }

    /// `n_h` counts only with `Status::Yes`.
    pub fn seal_answer(&self, at: &Box32, n_v: &Random, status: Status, n_h: &Random) -> Vec<u8> {
        self.seal_answer_with(new_nonce(), at, n_v, status, n_h)
    }
    pub(super) fn seal_answer_with(&self, nonce: [u8; NONCE], at: &Box32, n_v: &Random, status: Status, n_h: &Random) -> Vec<u8> {
        let (code, n_h) = match status {
            Status::Yes => (0, n_h),
            Status::Busy => (1, &[0; 16]),
            Status::NotNow => (2, &[0; 16]),
        };
        seal(&self.answer, nonce, &[&b"answer"[..], at, n_v].concat(), &[&[VERSION, code][..], n_h].concat())
    }
    pub fn open_answer(&self, at: &Box32, n_v: &Random, sealed: &[u8]) -> Option<(Status, Random)> {
        let p = open(&self.answer, &[&b"answer"[..], at, n_v].concat(), sealed)?;
        (p.first() == Some(&VERSION)).then_some(())?;
        let status = match p.get(1)? {
            0 => Status::Yes,
            1 => Status::Busy,
            _ => Status::NotNow,
        };
        Some((status, p.get(2..18)?.try_into().ok()?))
    }

    #[cfg(test)]
    pub(super) fn parts(&self) -> [&[u8; 32]; 3] {
        [&self.secret, &self.ring, &self.answer]
    }
}

fn new_nonce() -> [u8; NONCE] {
    use chacha20poly1305::aead::Generate;
    Nonce::generate_from_rng(&mut os_rng()).into()
}

fn seal(key: &Secret, nonce: [u8; NONCE], aad: &[u8], msg: &[u8]) -> Vec<u8> {
    let cipher = ChaCha20Poly1305::new((&**key).into());
    let mut out = nonce.to_vec();
    out.extend(cipher.encrypt(&Nonce::from(nonce), Payload { msg, aad }).expect("a few bytes"));
    out
}

fn open(key: &Secret, aad: &[u8], sealed: &[u8]) -> Option<Vec<u8>> {
    if !(NONCE + TAG_LEN..=MAX_SEALED).contains(&sealed.len()) {
        return None;
    }
    let (nonce, msg) = sealed.split_at(NONCE);
    let nonce: [u8; NONCE] = nonce.try_into().ok()?;
    ChaCha20Poly1305::new((&**key).into()).decrypt(&Nonce::from(nonce), Payload { msg, aad }).ok()
}
