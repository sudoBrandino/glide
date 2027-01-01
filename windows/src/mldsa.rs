//! Pure ML-DSA-65. Only verification is used by the apps so far.
use std::ffi::{c_int, c_void};
use std::ptr::NonNull;
use zeroize::Zeroize;

const PUBLIC: usize = 1952;
const SIGNATURE: usize = 3309;

unsafe extern "C" {
    fn glide_mldsa65_create(public: *mut u8, public_len: usize, seed: *const u8, seed_len: usize) -> *mut c_void;
    fn glide_mldsa65_destroy(key: *mut c_void);
    fn glide_mldsa65_sign(
        key: *const c_void,
        message: *const u8, message_len: usize,
        context: *const u8, context_len: usize,
        signature: *mut u8, signature_len: usize,
    ) -> c_int;
    fn glide_mldsa65_verify(
        key: *const u8, key_len: usize,
        message: *const u8, message_len: usize,
        context: *const u8, context_len: usize,
        signature: *const u8, signature_len: usize,
    ) -> c_int;
}

fn disjoint(buffers: &[&[u8]]) -> bool {
    // CGlideMLDSA.h requires disjoint buffers. Shared Rust slices may overlap.
    for (i, a) in buffers.iter().enumerate() {
        for b in &buffers[..i] {
            if a.is_empty() || b.is_empty() {
                continue;
            }
            if a.as_ptr_range().contains(&b.as_ptr()) || b.as_ptr_range().contains(&a.as_ptr()) {
                return false;
            }
        }
    }

    true
}

pub(crate) fn verify(key: &[u8], message: &[u8], context: &[u8], signature: &[u8]) -> bool {
    if key.len() != PUBLIC || signature.len() != SIGNATURE || context.len() > 255
        || !disjoint(&[key, message, context, signature])
    {
        return false;
    }
    // SAFETY: The disjoint slices stay live and immutable for the whole call. C reads
    // only, retains no pointers and checks lengths before calling mldsa-native.
    unsafe {
        glide_mldsa65_verify(
            key.as_ptr(), key.len(),
            message.as_ptr(), message.len(),
            context.as_ptr(), context.len(),
            signature.as_ptr(), signature.len(),
        ) == 1
    }
}

/// One owner of the C allocation. No cloning, formatting or raw private key export.
pub(crate) struct SigningKey {
    handle: NonNull<c_void>,
    public: [u8; PUBLIC],
}

#[derive(Debug)]
pub(crate) struct Failed;

impl SigningKey {
    pub(crate) fn generate() -> Result<Self, Failed> {
        Self::create(None)
    }

    /// Consume the bytes in place even if they have the wrong length.
    pub(crate) fn from_seed(seed: &mut [u8]) -> Result<Self, Failed> {
        let result = Self::create(Some(seed));
        seed.zeroize();
        result
    }

    fn create(seed: Option<&[u8]>) -> Result<Self, Failed> {
        let (bytes, len) = match seed {
            Some(s) if s.len() == 32 => (s.as_ptr(), s.len()),
            Some(_) => return Err(Failed),
            None => (std::ptr::null(), 0),
        };
        let mut public = [0; PUBLIC];
        // SAFETY: The seed and output are live and disjoint. C retains neither.
        let raw = unsafe { glide_mldsa65_create(public.as_mut_ptr(), public.len(), bytes, len) };
        Ok(Self { handle: NonNull::new(raw).ok_or(Failed)?, public })
    }

    pub(crate) fn public_key(&self) -> &[u8] {
        &self.public
    }

    pub(crate) fn sign(&self, message: &[u8], context: &[u8]) -> Result<[u8; SIGNATURE], Failed> {
        if context.len() > 255 || !disjoint(&[message, context]) {
            return Err(Failed);
        }
        let mut signature = [0; SIGNATURE];
        // SAFETY: self keeps the handle alive. C borrows the disjoint slices only
        // during this call and writes to the fixed-size output.
        let ok = unsafe {
            glide_mldsa65_sign(
                self.handle.as_ptr(), message.as_ptr(), message.len(), context.as_ptr(),
                context.len(), signature.as_mut_ptr(), signature.len(),
            )
        };
        if ok == 1 { Ok(signature) } else { Err(Failed) }
    }
}

impl Drop for SigningKey {
    fn drop(&mut self) {
        // SAFETY: The only owner releases this handle exactly once.
        unsafe { glide_mldsa65_destroy(self.handle.as_ptr()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::unhex;
    use ml_dsa::{KeyInit, MlDsa65, Signature, VerifyingKey};
    use serde_json::Value;
    use sha2::{Digest, Sha256};

    #[test]
    fn fresh_and_loaded() {
        let fresh = SigningKey::generate().unwrap();
        let mut seed = [42; 32]; // public fixture
        let other = ml_dsa::SigningKey::<MlDsa65>::new_from_slice(&seed).unwrap();
        let loaded = SigningKey::from_seed(&mut seed).unwrap();
        assert!(seed.iter().all(|&b| b == 0));
        let msg = b"message";
        let ctx = b"glide identity v1 host";
        for key in [fresh, loaded] {
            let sig = key.sign(msg, ctx).unwrap();
            assert_ne!(sig, key.sign(msg, ctx).unwrap());
            let vk = VerifyingKey::<MlDsa65>::new_from_slice(key.public_key()).unwrap();
            assert!(vk.verify_with_context(msg, ctx, &Signature::try_from(sig.as_slice()).unwrap()));
            assert!(key.sign(msg, &[0; 256]).is_err());
            assert!(key.sign(msg, &msg[1..]).is_err());
        }
        let sig = other.expanded_key().sign_deterministic(msg, ctx).unwrap();
        let key = SigningKey::from_seed(&mut [42; 32]).unwrap();
        assert!(verify(key.public_key(), msg, ctx, &sig.encode()));
    }

    fn bytes(value: &Value) -> Vec<u8> {
        unhex(value.as_str().unwrap())
    }

    #[test]
    fn wycheproof_sign() {
        let vectors: Value = serde_json::from_str(include_str!("../../docs/mldsa65-sign-wycheproof.json")).unwrap();
        let mut count = 0;
        for group in vectors["testGroups"].as_array().unwrap() {
            for case in group["tests"].as_array().unwrap() {
                // Only the C harness uses the internal precomputed-mu API.
                if case.get("msg").is_none() { continue; }
                let mut seed = bytes(&group["privateSeed"]);
                let key = SigningKey::from_seed(&mut seed);
                assert!(seed.iter().all(|&b| b == 0));
                let message = bytes(&case["msg"]);
                let context = unhex(case["ctx"].as_str().unwrap_or_default());
                let result = key.and_then(|key| {
                    assert_eq!(key.public_key(), bytes(&group["publicKey"]));
                    let sig = key.sign(&message, &context)?;
                    let vk = VerifyingKey::<MlDsa65>::new_from_slice(key.public_key()).unwrap();
                    assert!(vk.verify_with_context(&message, &context, &Signature::try_from(sig.as_slice()).unwrap()));
                    Ok(())
                });
                assert_eq!(result.is_ok(), case["result"] == "valid", "case {}", case["tcId"]);
                count += 1;
            }
        }
        assert_eq!(count, 88);
    }

    #[test]
    fn identity_vectors() {
        let vectors: Value = serde_json::from_str(include_str!("../../docs/identity-vectors.json")).unwrap();
        let mut counts = [0, 0];
        for section in ["accepted", "refused"] {
            for case in vectors[section].as_array().unwrap() {
                let rejected = matches!(case["error"].as_str(),
                    Some("bad signature" | "wrong length for proof" | "wrong length for proof or refusal"));
                if section == "refused" && !rejected { continue; }
                let records = case["records"].as_array().unwrap();
                let mut viewer = [0; 32];
                for (i, record) in records.iter().enumerate() {
                    if record.get("signed").is_none() { continue; }
                    let frame = bytes(&record["plaintext"]);
                    let key = &frame[2..1954];
                    let role = record["sender"].as_str().unwrap();
                    let context = format!("glide identity v1 {role}");
                    let mut host = [0; 32];
                    let own = if role == "viewer" { &mut viewer } else { &mut host };
                    own.copy_from_slice(&Sha256::digest(key));
                    // Rebuild the verifier's inputs. A replay retains its original signed bytes.
                    let mut msg = bytes(&case["handshake_hash"]);
                    msg.extend(bytes(&case["viewer_x"]));
                    msg.extend(bytes(&case["host_x"]));
                    msg.extend(viewer);
                    msg.extend(host);
                    msg.push(frame[1]);
                    let bad = rejected && i + 1 == records.len();
                    assert_eq!(verify(key, &msg, context.as_bytes(), &frame[1954..]), !bad, "{}", case["name"]);
                    if section == "accepted" {
                        assert_eq!(msg, bytes(&record["signed"]));
                        let mut seed = bytes(&vectors[format!("{role}_m_seed")]);
                        assert_eq!(SigningKey::from_seed(&mut seed).unwrap().public_key(), key);
                        counts[0] += 1;
                    } else if bad {
                        counts[1] += 1;
                    }
                }
            }
        }
        assert_eq!(counts, [24, 11]);
    }
}
