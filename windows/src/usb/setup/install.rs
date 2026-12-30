//! The Windows paths used for USB setup. Only Windows supplies the Program Files folder.

/// An ordinary drive path, with no network or device prefix, alternate stream, relative
/// component or trailing dot/space that Win32 could interpret differently. The caller also
/// checks the drive type, reparse points and permissions before using the file.
pub(crate) fn local_path(path: &str) -> bool {
    let [drive, b':', b'\\', ..] = path.as_bytes() else { return false };
    drive.is_ascii_alphabetic()
        && path[3..].split('\\').all(|part| {
            !part.is_empty() && !part.ends_with(['.', ' ']) && !part.contains(['/', ':', '\0'])
        })
}

/// The MSI records its folder in HKLM. Use that value only to confirm the installation.
/// Both the executable path and its working directory come from the system known folder.
pub(crate) fn glide_exe(program_files: &str, install_dir: &str) -> Option<String> {
    let root = program_files.trim_end_matches('\\');
    let dir = format!(r"{root}\Glide");
    (local_path(root) && dir.eq_ignore_ascii_case(install_dir.trim_end_matches('\\')))
        .then(|| format!(r"{dir}\Glide.exe"))
}

#[cfg(test)]
#[path = "usb_setup_install_tests.rs"]
mod tests;
