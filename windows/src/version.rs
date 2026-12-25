//! Glide's release version. The repository's `VERSION` file is the source of truth; the crate
//! version in Cargo.toml must match it (`tools/version.sh set X.Y.Z` updates both, and the test
//! below fails if they drift).

/// Marketing version (semver), e.g. "0.2.0".
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Git commit the exe was built from: `GLIDE_BUILD_COMMIT` at build time, set by tools/release.sh
/// and by CI's Windows builds. A plain `cargo build` has none.
pub const COMMIT: Option<&str> = option_env!("GLIDE_BUILD_COMMIT");

/// Built for a release: `GLIDE_BUILD_RELEASE` at build time, set by release.yml for a version's tag.
const RELEASE: bool = matches!(option_env!("GLIDE_BUILD_RELEASE"), Some(s) if !s.is_empty());

/// "0.2.0" or "0.2.0 (abc1234)".
pub fn display() -> String {
    with(COMMIT)
}

/// For the window: a release is its version. Any other build says its commit too.
pub fn about() -> String {
    with(COMMIT.filter(|_| !RELEASE))
}

fn with(commit: Option<&str>) -> String {
    match commit.filter(|c| !c.is_empty()) {
        Some(c) => format!("{VERSION} ({c})"),
        None => VERSION.to_string(),
    }
}

/// One line for `--version` (every role of Glide.exe, and the forwarders, which run it) and the
/// top of each log: "Glide 0.2.0 (abc1234), protocol v2".
pub fn banner() -> String {
    format!("Glide {}, protocol v{}", display(), crate::protocol::PROTOCOL_VERSION)
}

#[cfg(test)]
mod tests {
    #[test]
    fn matches_version_file() {
        let file = include_str!("../../VERSION").trim();
        assert_eq!(super::VERSION, file, "windows/Cargo.toml version != VERSION; run tools/version.sh set {file}");
    }

    #[test]
    fn a_build_says_its_commit() {
        assert_eq!(super::with(Some("abc1234")), format!("{} (abc1234)", super::VERSION));
        assert_eq!(super::with(Some("")), super::VERSION);
        assert_eq!(super::about(), if super::RELEASE { super::VERSION.into() } else { super::display() });
    }

    #[test]
    fn banner_names_the_app_and_protocol() {
        let b = super::banner();
        assert!(b.starts_with(&format!("Glide {}", super::VERSION)), "{b}");
        assert!(b.starts_with(&format!("Glide {},", super::display())), "{b}");
        assert!(b.ends_with(&format!(", protocol v{}", crate::protocol::PROTOCOL_VERSION)), "{b}");
        assert!(!b.contains("glide-client") && !b.contains("glide-host"), "{b}");
    }
}
