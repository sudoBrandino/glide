//! DPAPI (`CryptProtectData`, current-user scope): only this Windows account on this PC can
//! decrypt. Used for the viewer's identity key (`identity.dpapi`, see `crate::identity`),
//! the host's identity key (`host-identity.dpapi`), and Glide Cloud enrollment files.
//! (The v1 `password.dpapi` file is no longer read or written.)

use std::sync::atomic::{compiler_fence, Ordering};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::*;
use zeroize::Zeroizing;

/// Extra entropy so other apps using DPAPI under the same account can't trivially reuse the blob.
pub const IDENTITY_ENTROPY: &[u8] = b"glide viewer identity key v2";

fn blob(b: &[u8], label: &str) -> Result<CRYPT_INTEGER_BLOB, String> {
    let cb_data = u32::try_from(b.len()).map_err(|_| format!("DPAPI {label} exceeds u32::MAX bytes"))?;
    Ok(CRYPT_INTEGER_BLOB { cbData: cb_data, pbData: b.as_ptr() as *mut u8 })
}

/// Unwind-safe owner of a DPAPI output `CRYPT_INTEGER_BLOB` (`LocalAlloc`-backed).
/// On drop (including panic unwinds, e.g. a panic between the DPAPI call and the copy), volatile-
/// zeroizes the buffer when non-null and non-empty before releasing it with `LocalFree`. Allocation
/// failure in `to_vec()` is not covered: it aborts the process rather than unwinding.
struct DpapiBlob(CRYPT_INTEGER_BLOB);

impl DpapiBlob {
    fn as_slice(&self) -> &[u8] {
        if self.0.pbData.is_null() || self.0.cbData == 0 {
            &[]
        } else {
            // SAFETY: DPAPI allocates `cbData` readable bytes at `pbData` on success.
            unsafe { std::slice::from_raw_parts(self.0.pbData, self.0.cbData as usize) }
        }
    }
}

impl Drop for DpapiBlob {
    fn drop(&mut self) {
        if !self.0.pbData.is_null() {
            unsafe {
                if self.0.cbData > 0 {
                    for i in 0..self.0.cbData as usize {
                        // Volatile so the wipe of memory about to be freed isn't optimized away.
                        std::ptr::write_volatile(self.0.pbData.add(i), 0);
                    }
                    compiler_fence(Ordering::SeqCst);
                }
                let _ = LocalFree(Some(HLOCAL(self.0.pbData as *mut _)));
            }
        }
    }
}

pub fn protect(data: &[u8], entropy: &[u8], description: &str) -> Result<Vec<u8>, String> {
    let inb = blob(data, "input")?;
    let ent = blob(entropy, "entropy")?;
    let desc: Vec<u16> = description.encode_utf16().chain(std::iter::once(0)).collect();
    let mut out = DpapiBlob(CRYPT_INTEGER_BLOB::default());
    unsafe {
        CryptProtectData(&inb, PCWSTR(desc.as_ptr()), Some(&ent), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out.0)
            .map_err(|e| format!("CryptProtectData: {e}"))?;
    }
    Ok(out.as_slice().to_vec())
}

pub fn unprotect(data: &[u8], entropy: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
    let inb = blob(data, "input")?;
    let ent = blob(entropy, "entropy")?;
    let mut out = DpapiBlob(CRYPT_INTEGER_BLOB::default());
    unsafe {
        CryptUnprotectData(&inb, None, Some(&ent), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out.0)
            .map_err(|e| format!("CryptUnprotectData: {e}"))?;
    }
    Ok(Zeroizing::new(out.as_slice().to_vec()))
}
