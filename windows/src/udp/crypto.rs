//! Packet numbers and replay state last for one offer, across video epochs.
use crate::crypto::TAG_LEN;
use chacha20poly1305::aead::{AeadInOut, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce, Tag};

const MARKER: u8 = 0xc1;
const HEADER: usize = 13;
pub const OVERHEAD: usize = HEADER + TAG_LEN;
const WINDOW: usize = 4096;

// Store the absolute number in each slot so jumping forward never needs a linear clear.
pub struct Replay {
    pub highest: u64,
    seen: Box<[Option<u64>]>,
}

impl Default for Replay {
    fn default() -> Self {
        Self { highest: 0, seen: vec![None; WINDOW].into_boxed_slice() }
    }
}

impl Replay {
    pub fn check(&self, seq: u64) -> bool {
        self.highest.saturating_sub(seq) < WINDOW as u64 && self.seen[seq as usize % WINDOW] != Some(seq)
    }

    pub fn update(&mut self, seq: u64) {
        self.highest = self.highest.max(seq);
        self.seen[seq as usize % WINDOW] = Some(seq);
    }
}

fn nonce(seq: u64) -> Nonce {
    let mut n = Nonce::default();
    n[4..].copy_from_slice(&seq.to_le_bytes());
    n
}

/// From the operating system's generator, never all zero.
pub fn random_key() -> [u8; 32] {
    let mut k = [0; 32];
    while k == [0; 32] {
        getrandom::fill(&mut k).expect("OS random number generator unavailable");
    }
    k
}

#[derive(Debug)]
pub enum OpenError {
    Invalid,
    Replay,
}

pub struct Key {
    cipher: ChaCha20Poly1305,
    conn: u32,
}

impl Key {
    pub fn new(key: &[u8; 32], conn: u32) -> Self {
        Self { cipher: ChaCha20Poly1305::new(key.into()), conn }
    }

    pub fn seal(&self, seq: u64, plaintext: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(OVERHEAD + plaintext.len());
        out.push(MARKER);
        out.extend_from_slice(&self.conn.to_le_bytes());
        out.extend_from_slice(&seq.to_le_bytes());
        out.extend_from_slice(plaintext);
        let (header, data) = out.split_at_mut(HEADER);
        let tag = self.cipher.encrypt_inout_detached(&nonce(seq), header, data.into()).expect("bounded datagram");
        out.extend_from_slice(&tag);
        out
    }

    pub fn open<'a>(&self, buf: &'a mut [u8], replay: &mut Replay) -> Result<&'a [u8], OpenError> {
        if buf.len() <= OVERHEAD || buf[0] != MARKER || buf[1..5] != self.conn.to_le_bytes() {
            return Err(OpenError::Invalid);
        }
        let (header, body) = buf.split_at_mut(HEADER);
        let seq = u64::from_le_bytes(header[5..].try_into().map_err(|_| OpenError::Invalid)?);
        if !replay.check(seq) {
            return Err(OpenError::Replay);
        }
        let (data, tag) = body.split_at_mut(body.len() - TAG_LEN);
        let tag: [u8; TAG_LEN] = (*tag).try_into().map_err(|_| OpenError::Invalid)?;
        self.cipher.decrypt_inout_detached(&nonce(seq), header, data.into(), &Tag::from(tag)).map_err(|_| OpenError::Invalid)?;
        replay.update(seq);
        Ok(data)
    }
}
