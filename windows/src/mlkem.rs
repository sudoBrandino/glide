//! Ephemeral ML-KEM-768 (FIPS 203). Only wire bytes and the shared secret leave this module.
//! RustCrypto checks the public key's encoding and zeroizes the private key on drop.

use crate::crypto::os_rng;
use ml_kem::ml_kem_768::{Ciphertext, DecapsulationKey, EncapsulationKey};
use ml_kem::{Decapsulate, Encapsulate, Generate, KeyExport, TryKeyInit};
use zeroize::{Zeroize, Zeroizing};

pub(crate) const PUBLIC_KEY_LEN: usize = 1184;
pub(crate) const CIPHERTEXT_LEN: usize = 1088;
pub(crate) type SharedSecret = Zeroizing<[u8; 32]>;

#[derive(Debug)]
pub(crate) struct InvalidInput;

/// One exchange. Keep the private key opaque and consume it on the first decapsulation attempt.
pub(crate) struct KeyPair(DecapsulationKey);

impl KeyPair {
    pub(crate) fn generate() -> Self {
        Self(DecapsulationKey::generate_from_rng(&mut os_rng()))
    }

    pub(crate) fn public_key(&self) -> [u8; PUBLIC_KEY_LEN] {
        self.0.encapsulation_key().to_bytes().into()
    }

    /// A wrong length is an error. A modified, full-length ciphertext yields a replacement
    /// secret (implicit rejection). The caller must still authenticate the handshake.
    pub(crate) fn decapsulate(self, ciphertext: &[u8]) -> Result<SharedSecret, InvalidInput> {
        let ciphertext = <&Ciphertext>::try_from(ciphertext).map_err(|_| InvalidInput)?;
        let mut key = self.0.decapsulate(ciphertext);
        Ok(take_secret(&mut key))
    }

    #[cfg(test)]
    pub(crate) fn from_seed(seed: [u8; 64]) -> Self {
        Self(DecapsulationKey::from_seed(seed.into()))
    }
}

pub(crate) fn encapsulate(
    public_key: &[u8],
) -> Result<([u8; CIPHERTEXT_LEN], SharedSecret), InvalidInput> {
    let ek = parse_public_key(public_key)?;
    let (ciphertext, mut key) = ek.encapsulate_with_rng(&mut os_rng());
    Ok((ciphertext.into(), take_secret(&mut key)))
}

fn parse_public_key(bytes: &[u8]) -> Result<EncapsulationKey, InvalidInput> {
    // FIPS 203 §7.2. The provider checks both the exact length and the modulus.
    EncapsulationKey::new_from_slice(bytes).map_err(|_| InvalidInput)
}

// The provider returns a plain byte array. Wipe it in place after copying into the drop guard.
fn take_secret(key: &mut ml_kem::SharedKey) -> SharedSecret {
    let secret = Zeroizing::new(key.0);
    key.zeroize();
    secret
}

#[cfg(test)]
pub(crate) fn encapsulate_deterministic(
    public_key: &[u8],
    m: [u8; 32],
) -> Result<([u8; CIPHERTEXT_LEN], SharedSecret), InvalidInput> {
    let ek = parse_public_key(public_key)?;
    let (ciphertext, mut key) = ek.encapsulate_deterministic(&m.into());
    Ok((ciphertext.into(), take_secret(&mut key)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::{hex, unhex};
    use serde_json::Value;

    // Published inputs and answers only. Provenance and test case IDs are in the fixture.
    fn vectors() -> Value {
        serde_json::from_str(include_str!("mlkem/acvp.json")).unwrap()
    }

    fn bytes(value: &Value) -> Vec<u8> {
        unhex(value.as_str().unwrap())
    }

    #[test]
    fn nist_encapsulation() {
        let v = &vectors()["encapsulation"];
        let (ct, key) =
            encapsulate_deterministic(&bytes(&v["ek"]), bytes(&v["m"]).try_into().unwrap())
                .unwrap();
        assert_eq!(hex(&ct), v["c"]);
        assert_eq!(hex(&*key), v["k"]);
    }

    #[test]
    fn nist_decapsulation_and_implicit_rejection() {
        let vectors = vectors();
        for name in ["decapsulation", "modified_ciphertext"] {
            let v = &vectors[name];
            let seed = [bytes(&v["d"]), bytes(&v["z"])].concat();
            let pair = KeyPair::from_seed(seed.try_into().unwrap());
            assert_eq!(hex(&pair.public_key()), v["ek"], "{name}");
            let key = pair.decapsulate(&bytes(&v["c"])).unwrap();
            assert_eq!(hex(&*key), v["k"], "{name}");
        }
    }

    #[test]
    fn fresh_keys_round_trip() {
        let pair = KeyPair::generate();
        let public = pair.public_key();
        assert_ne!(public, KeyPair::generate().public_key());
        let (ct, sent) = encapsulate(&public).unwrap();
        assert_ne!(ct, encapsulate(&public).unwrap().0);
        let received = pair.decapsulate(&ct).unwrap();
        assert!(sent == received);
    }

    #[test]
    fn reject_wrong_lengths_and_noncanonical_public_keys() {
        for len in [0, PUBLIC_KEY_LEN - 1, PUBLIC_KEY_LEN + 1] {
            assert!(encapsulate(&vec![0; len]).is_err());
        }
        for len in [0, CIPHERTEXT_LEN - 1, CIPHERTEXT_LEN + 1] {
            assert!(KeyPair::generate().decapsulate(&vec![0; len]).is_err());
        }
        // Last two packed coefficients out of range, just before the 32-byte public seed.
        let mut public = KeyPair::generate().public_key();
        public[PUBLIC_KEY_LEN - 35..PUBLIC_KEY_LEN - 32].fill(0xff);
        assert!(encapsulate(&public).is_err());
    }

    #[test]
    fn provider_and_returned_secrets_are_wiped() {
        fn wipes_on_drop<T: zeroize::ZeroizeOnDrop>() {}
        wipes_on_drop::<DecapsulationKey>();
        wipes_on_drop::<SharedSecret>();
        let mut raw = ml_kem::SharedKey::from([17; 32]);
        let guarded = take_secret(&mut raw);
        assert_eq!(*guarded, [17; 32]);
        assert_eq!(raw.0, [0; 32]);
    }
}
