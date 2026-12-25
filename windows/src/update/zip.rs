//! Takes files out of a zip whose hash is already known to be right: names, sizes and hashes come from
//! the signed list, and each file is checked again. Reads what `zip` and 7-Zip write for a release:
//! one disk, stored or deflated, below 4 GB.

use super::list::{Download, Member};
use sha2::{Digest, Sha256};

fn u16_at(b: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_le_bytes(b.get(at..at.checked_add(2)?)?.try_into().ok()?).into())
}

fn u32_at(b: &[u8], at: usize) -> Option<usize> {
    usize::try_from(u32::from_le_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?)).ok()
}

/// (method, packed bytes) of the entry `name`.
fn find<'a>(zip: &'a [u8], name: &str) -> Option<(usize, &'a [u8])> {
    // The end record: 22 bytes, then a comment of up to 64 KB.
    let last = zip.len().checked_sub(22)?;
    let end = (last.saturating_sub(0xFFFF)..=last).rev().find(|i| zip[*i..].starts_with(b"PK\x05\x06"))?;
    let (count, mut at) = (u16_at(zip, end + 10)?, u32_at(zip, end + 16)?);
    for _ in 0..count {
        if !zip.get(at..)?.starts_with(b"PK\x01\x02") {
            return None;
        }
        let (method, packed) = (u16_at(zip, at + 10)?, u32_at(zip, at + 20)?);
        let (n, extra, comment, local) = (u16_at(zip, at + 28)?, u16_at(zip, at + 30)?, u16_at(zip, at + 32)?, u32_at(zip, at + 42)?);
        if zip.get(at + 46..at + 46 + n)? == name.as_bytes() {
            if !zip.get(local..)?.starts_with(b"PK\x03\x04") {
                return None;
            }
            let data = local + 30 + u16_at(zip, local + 26)? + u16_at(zip, local + 28)?;
            return Some((method, zip.get(data..data.checked_add(packed)?)?));
        }
        at += 46 + n + extra + comment;
    }
    None
}

/// `m` from `zip`: exactly the file in the list, or an error.
pub fn take(zip: &[u8], m: &Member) -> Result<Vec<u8>, String> {
    let bad = |why: &str| format!("{} in the download {why}", m.name);
    let (method, packed) = find(zip, &m.name).ok_or_else(|| bad("is missing"))?;
    let size = usize::try_from(m.size).map_err(|_| bad("is too large"))?;
    let data = match method {
        0 => packed.to_vec(),
        8 => miniz_oxide::inflate::decompress_to_vec_with_limit(packed, size).map_err(|_| bad("can't be unpacked"))?,
        _ => return Err(bad("is packed in a way Glide doesn't know")),
    };
    if data.len() != size || <[u8; 32]>::from(Sha256::digest(&data)) != m.sha256 {
        return Err(bad("isn't the file that was released"));
    }
    Ok(data)
}

/// Is this the download from the list?
pub fn check(zip: &[u8], d: &Download) -> Result<(), String> {
    if zip.len() as u64 != d.size || <[u8; 32]>::from(Sha256::digest(zip)) != d.sha256 {
        return Err("the download arrived damaged".into());
    }
    Ok(())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A zip as `zip -X` writes it. `deflate` per file.
    pub fn make(files: &[(&str, &[u8], bool)]) -> Vec<u8> {
        let (mut out, mut dir) = (Vec::new(), Vec::new());
        for (name, data, deflate) in files {
            let packed = if *deflate { miniz_oxide::deflate::compress_to_vec(data, 6) } else { data.to_vec() };
            let mut head = Vec::new();
            head.extend_from_slice(&[20, 0, 0, 0, if *deflate { 8 } else { 0 }, 0, 0, 0, 0, 0, 0, 0, 0, 0]); // no CRC: Glide goes by SHA-256
            head.extend_from_slice(&(packed.len() as u32).to_le_bytes());
            head.extend_from_slice(&(data.len() as u32).to_le_bytes());
            head.extend_from_slice(&(name.len() as u16).to_le_bytes());
            head.extend_from_slice(&[0, 0]);
            dir.extend_from_slice(b"PK\x01\x02\x14\x00");
            dir.extend_from_slice(&head);
            dir.extend_from_slice(&[0; 10]);
            dir.extend_from_slice(&(out.len() as u32).to_le_bytes());
            dir.extend_from_slice(name.as_bytes());
            out.extend_from_slice(b"PK\x03\x04");
            out.extend_from_slice(&head);
            out.extend_from_slice(name.as_bytes());
            out.extend(packed);
        }
        let (at, n) = (out.len() as u32, files.len() as u16);
        out.extend(&dir);
        out.extend_from_slice(b"PK\x05\x06\0\0\0\0");
        out.extend_from_slice(&n.to_le_bytes());
        out.extend_from_slice(&n.to_le_bytes());
        out.extend_from_slice(&(dir.len() as u32).to_le_bytes());
        out.extend_from_slice(&at.to_le_bytes());
        out.extend_from_slice(&[0, 0]);
        out
    }

    pub fn member(name: &str, data: &[u8]) -> Member {
        Member { name: name.into(), size: data.len() as u64, sha256: Sha256::digest(data).into() }
    }

    #[test]
    fn takes_exactly_the_listed_files() {
        let exe = vec![7u8; 100_000];
        let zip = make(&[("Glide.exe", &exe, true), ("README.txt", b"hello", false)]);
        assert_eq!(take(&zip, &member("Glide.exe", &exe)).unwrap(), exe);
        assert_eq!(take(&zip, &member("README.txt", b"hello")).unwrap(), b"hello");
        assert!(take(&zip, &member("LICENSE.txt", b"x")).unwrap_err().contains("missing"));
        assert!(take(&zip, &member("README.txt", b"hallo")).unwrap_err().contains("isn't the file"));
        // Larger than the list says: it isn't even unpacked to the end.
        assert!(take(&zip, &member("Glide.exe", &exe[..500])).is_err());
    }

    #[test]
    fn damaged_archives_are_errors() {
        let data: Vec<u8> = (0..3000u32).flat_map(|i| (i * i).to_le_bytes()).collect();
        let zip = make(&[("a.txt", b"first", false), ("Glide.exe", &data, true)]);
        let m = member("Glide.exe", &data);
        for i in 0..zip.len() {
            assert!(take(&zip[..i], &m).is_err(), "cut at {i}");
            let mut b = zip.clone();
            b[i] = !b[i];
            if let Ok(got) = take(&b, &m) {
                assert_eq!(got, data); // a byte that doesn't matter (a time stamp)
            }
        }
        assert!(take(&[], &m).is_err());
    }

    /// The real tool, when it is there: the archive looks like a release's.
    #[test]
    fn reads_what_zip_writes() {
        let d = std::env::temp_dir().join(format!("glide-zip-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let data: Vec<u8> = (0..50_000u32).map(|i| (i / 7) as u8).collect();
        std::fs::write(d.join("Glide.exe"), &data).unwrap();
        std::fs::write(d.join("README.txt"), b"hi").unwrap();
        let made = std::process::Command::new("zip").args(["-X", "-q", "a.zip", "Glide.exe", "README.txt"]).current_dir(&d).status().is_ok_and(|s| s.success());
        if made {
            let zip = std::fs::read(d.join("a.zip")).unwrap();
            assert_eq!(take(&zip, &member("Glide.exe", &data)).unwrap(), data);
            assert_eq!(take(&zip, &member("README.txt", b"hi")).unwrap(), b"hi");
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}
