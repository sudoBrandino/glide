//! Administrator prompts and the lock screen (docs/PROTOCOL.md §10, docs/design/SECURE_DESKTOP.md):
//! the inner connection between the viewer and the PC's broker.
//!
//! **Not in any release yet.** The module exists in tests and with the build feature
//! `secure-screens` only. Until stage 2 is done, no released program may send `SecureCaps` or set
//! caps bit 23: the viewer opens the normal session on the broker's word, and the service that
//! checks the screen itself doesn't exist yet. `not_in_release` below and CI check that.
//!
//! Everything but `win` is free of I/O, clocks and Windows calls.

pub mod again;
pub mod agent;
pub mod broker;
pub mod front;
pub mod guesses;
pub mod hands;
pub mod helper;
pub mod letters;
pub mod line;
pub mod outer;
pub mod pages;
#[cfg_attr(not(windows), allow(dead_code))]
pub mod pointer;
pub mod pipe_a;
pub mod pipe_b;
pub mod pipe_c;
pub mod pipe_h;
pub mod picture;
pub mod redraw;
pub mod rights;
pub mod service;
pub mod settings;
pub mod setup;
pub mod store;
pub mod watch;
#[cfg(windows)]
pub mod win;
pub mod wipe;
pub mod wire;
#[cfg(test)]
mod vectors;

use crate::handshake::Suite;

/// The inner handshake (§10.2). Nothing made with it fits an ordinary session, nor the other way
/// round (`handshake::Suite`).
pub static SECURE: Suite = Suite {
    magic: b"GLS1",
    version: 1,
    prologue: b"glide secure screens v1",
    commit_label: b"glide-secure-v1 pair commit",
    sas_label: b"glide-secure-v1 sas",
};

#[cfg(test)]
mod tests {
    /// The build feature is off unless someone asks for it, and nothing outside this module knows
    /// the capability bit or the outer messages.
    #[test]
    fn not_in_release() {
        let root = env!("CARGO_MANIFEST_DIR");
        let toml = std::fs::read_to_string(format!("{root}/Cargo.toml")).unwrap();
        let default = toml.lines().find(|l| l.trim_start().starts_with("default ="));
        assert!(!default.is_some_and(|l| l.contains("secure-screens")), "secure-screens is on by default");
        for f in ["../.github/workflows/release.yml", "../tools/release.sh"] {
            if let Ok(t) = std::fs::read_to_string(format!("{root}/{f}")) {
                assert!(!t.contains("--all-features"), "{f} builds every feature");
                assert!(!t.contains("--features secure-screens"), "{f} builds secure-screens");
            }
        }
        for f in ["../mac/Package.swift", "../.github/workflows/release.yml", "../tools/release.sh"] {
            if let Ok(t) = std::fs::read_to_string(format!("{root}/{f}")) {
                assert!(!t.contains("GLIDE_SECURE_SCREENS"), "{f} builds the Mac's side");
            }
        }
        // Nothing outside this module may know caps bit 23.
        let (mut dirs, mut seen) = (vec![std::path::PathBuf::from(format!("{root}/src"))], 0);
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(d).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    if !p.ends_with("src/secure") {
                        dirs.push(p);
                    }
                } else if p.extension().is_some_and(|x| x == "rs") {
                    let t = std::fs::read_to_string(&p).unwrap().replace('_', "").to_lowercase();
                    for bit in ["1 << 23", "1<<23", "0x800000,", "0x800000;", "0x800000)", "8388608"] {
                        // The session's test offers the bit to see that nothing comes back.
                        assert!(!t.contains(bit) || p.ends_with("host/session.rs"), "{} has caps bit 23", p.display());
                    }
                    seen += 1;
                }
            }
        }
        assert!(seen > 50, "the search found only {seen} files");
    }
}
