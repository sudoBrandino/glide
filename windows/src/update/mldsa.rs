//! Pure ML-DSA-65, using the same verifier as the Mac. Only tests use it for now.

unsafe extern "C" {
    fn glide_mldsa65_verify(
        key: *const u8, key_len: usize,
        message: *const u8, message_len: usize,
        context: *const u8, context_len: usize,
        signature: *const u8, signature_len: usize,
    ) -> std::ffi::c_int;
}

pub(super) fn verify(key: &[u8], message: &[u8], context: &[u8], signature: &[u8]) -> bool {
    // CGlideMLDSA.h requires disjoint buffers. Shared Rust slices may overlap.
    let buffers = [key, message, context, signature];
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

#[cfg(test)]
mod tests {
    use super::verify;
    use crate::update::list::base64;
    use crate::util::unhex;
    use ml_dsa::{KeyInit, MlDsa65, Signature, VerifyingKey};
    use serde_json::Value;

    fn rustcrypto(key: &[u8], message: &[u8], context: &[u8], signature: &[u8]) -> bool {
        let Ok(key) = VerifyingKey::<MlDsa65>::new_from_slice(key) else { return false };
        let Ok(sig) = Signature::<MlDsa65>::try_from(signature) else { return false };
        key.verify_with_context(message, context, &sig)
    }

    fn both(key: &[u8], message: &[u8], context: &[u8], signature: &[u8]) -> bool {
        let valid = verify(key, message, context, signature);
        assert_eq!(valid, rustcrypto(key, message, context, signature), "mldsa-native and RustCrypto disagree");
        valid
    }

    #[test]
    fn wycheproof() {
        let vectors: Value = serde_json::from_str(include_str!("../../../docs/mldsa65-wycheproof.json")).unwrap();
        let mut count = 0;
        for group in vectors["testGroups"].as_array().unwrap() {
            let key = unhex(group["publicKey"].as_str().unwrap());
            for case in group["tests"].as_array().unwrap() {
                let message = unhex(case["msg"].as_str().unwrap());
                let context = unhex(case["ctx"].as_str().unwrap_or_default());
                let sig = unhex(case["sig"].as_str().unwrap());
                let result = if both(&key, &message, &context, &sig) { "valid" } else { "invalid" };
                assert_eq!(case["result"], result, "Wycheproof {}", case["tcId"]);
                count += 1;
            }
        }
        assert_eq!(count, 210);
        assert_eq!(vectors["numberOfTests"], count);
    }

    fn paired() -> Value {
        let mut vectors: Value = serde_json::from_str(include_str!("../../../docs/update-vectors.json")).unwrap();
        vectors["paired"].take()
    }

    fn decode(field: &Value) -> Vec<u8> {
        let bytes = field.as_str().unwrap().as_bytes();
        if bytes.is_empty() { Vec::new() } else { base64(bytes).unwrap() }
    }

    fn list(data: &[u8]) -> Option<(Vec<u8>, &[u8])> {
        let mut lines = data.splitn(2, |&c| c == b'\n');
        let signature = base64(lines.next()?.strip_prefix(b"glide-update-mldsa65-v1 ")?)?;
        Some((signature, lines.next()?))
    }

    #[test]
    fn signed_lists() {
        let v = paired();
        let context = v["contexts"]["list"].as_str().unwrap().as_bytes();
        let signers = v["signers"].as_object().unwrap();
        // Check just the outer signature. Some invalid lists have a valid ML-DSA
        // signature, even when the wrong partner signed or the JSON is broken.
        let signer = |message: &[u8], sig: &[u8]| {
            let mut matches = signers.iter().filter(|(_, k)| both(&decode(&k["mldsa65"]), message, context, sig));
            let found = matches.next().map(|(name, _)| name.as_str());
            assert!(matches.next().is_none());
            found
        };
        let mut count = 0;
        for case in v["cases"].as_array().unwrap() {
            let data = decode(&case["data"]);
            let Some((sig, message)) = list(&data) else { continue };
            let name = case["name"].as_str().unwrap();
            let expected = match name {
                "64 KiB plus one inside" | "inner CR LF" | "inner two spaces" | "inner noncanonical base64"
                | "other partner" | "right ML-DSA over wrong Ed25519" | "wrong ML-DSA over broken JSON" => Some("A"),
                "both right over broken JSON" => Some("B"),
                "B with B2's partner" => Some("B2"),
                "unknown key" => Some("C"),
                _ => case["signer"].as_str(),
            };
            assert_eq!(signer(message, &sig), expected, "{name}");
            count += 1;
        }
        assert_eq!(count, 25);

        // The histories also contain lists signed by withdrawn or unknown keys.
        let mut signed = 0;
        for history in v["histories"].as_array().unwrap() {
            for step in history["steps"].as_array().unwrap() {
                let data = decode(&step["data"]);
                if let Some((sig, message)) = list(&data) {
                    assert!(signer(message, &sig).is_some(), "{}", history["name"]);
                    signed += 1;
                }
            }
        }
        assert_eq!(signed, 32);
    }

    #[test]
    fn key_proofs() {
        let v = paired();
        let proof = v["contexts"]["proof"].as_str().unwrap().as_bytes();
        let list = v["contexts"]["list"].as_str().unwrap().as_bytes();
        let mut count = 0;
        for case in v["proofs"].as_array().unwrap() {
            let data = String::from_utf8(decode(&case["data"])).unwrap();
            // Order, spacing and missing or repeated lines are for the file reader.
            for line in data.lines() {
                let mut fields = line.split_ascii_whitespace();
                let ed = fields.next().unwrap();
                let message = base64(ed.as_bytes()).unwrap();
                let sig = base64(fields.next().unwrap().as_bytes()).unwrap();
                let id = ["A", "B", "C"].into_iter().find(|id| v["signers"][id]["ed25519"] == ed).unwrap();
                let key = decode(&v["signers"][id]["mldsa65"]);
                let other = id == "B" && case["name"] == "other partner";
                let swapped = id == "B" && case["name"] == "list context";
                assert_eq!(both(&key, &message, proof, &sig), !other && !swapped);
                assert_eq!(both(&key, &message, list, &sig), swapped);
                count += 1;
            }
        }
        assert_eq!(count, 16);
    }

    #[test]
    fn bounded_stack() {
        let v = paired();
        let key = decode(&v["signers"]["A"]["mldsa65"]);
        let data = decode(&v["cases"][0]["data"]);
        let (sig, message) = list(&data).unwrap();
        let context = b"glide-update-mldsa65-v1";
        let kib = if cfg!(debug_assertions) { 256 } else { 128 };
        std::thread::scope(|scope| {
            let thread = std::thread::Builder::new().stack_size(kib * 1024);
            thread.spawn_scoped(scope, || assert!(both(&key, message, context, &sig))).unwrap().join().unwrap();
        });
    }

    #[test]
    fn invalid_buffers() {
        let v = paired();
        let key = decode(&v["signers"]["A"]["mldsa65"]);
        let data = decode(&v["cases"][0]["data"]);
        let (sig, message) = list(&data).unwrap();
        let context = b"glide-update-mldsa65-v1";
        assert!(both(&key, message, context, &sig));
        for length in [0, key.len() - 1, key.len() + 1] {
            let mut bad = key.clone();
            bad.resize(length, 0);
            assert!(!both(&bad, message, context, &sig));
        }
        for length in [0, sig.len() - 1, sig.len() + 1] {
            let mut bad = sig.clone();
            bad.resize(length, 0);
            assert!(!both(&key, message, context, &bad));
        }
        assert!(!both(&key, &message[..message.len() - 1], context, &sig));
        assert!(!both(&key, message, b"glide-update-pair-v1", &sig));
        assert!(!both(&key, message, &[0; 256], &sig));
        assert!(!verify(&key, &key[1..], context, &sig));
    }
}
