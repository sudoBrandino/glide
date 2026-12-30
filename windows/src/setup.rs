//! Setup logic shared by the setup dialog (`win::setup`), kept platform independent so it is
//! unit-tested on macOS: where the viewer installs, whether to offer installing, the Mac address
//! check, this PC's address as the Mac sees it (the firewall rules are in `firewall`).

use std::net::{SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Start Menu shortcut name (the same one install.ps1 creates).
pub const SHORTCUT_NAME: &str = "Glide Viewer.lnk";
/// Firewall rule display name (the same one install.ps1 creates).
pub const FIREWALL_RULE: &str = "Glide Viewer";
/// HKCU\Software\Microsoft\Windows\CurrentVersion\Run value name.
pub const RUN_VALUE: &str = "Glide Viewer";
/// Files copied next to the exe when installing, if present beside it.
pub const EXTRA_FILES: [&str; 3] = ["README.txt", "LICENSE.txt", crate::licenses::FILE];

/// `%LOCALAPPDATA%\Glide`, the default install folder.
pub fn default_install_dir(env: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    env("LOCALAPPDATA").filter(|s| !s.is_empty()).map(|d| PathBuf::from(d).join("Glide"))
}

/// Case-insensitive path comparison that ignores a `\\?\` prefix, `/` vs `\` and trailing
/// separators (Windows paths; good enough for "is this the same file/folder").
pub fn same_path(a: &Path, b: &Path) -> bool {
    fn norm(p: &Path) -> String {
        let s = p.to_string_lossy().replace('/', "\\");
        let s = s.strip_prefix("\\\\?\\").unwrap_or(&s);
        s.trim_end_matches('\\').to_lowercase()
    }
    norm(a) == norm(b)
}

/// Offer to install when the exe isn't in the install folder, and the user hasn't chosen to run
/// this exe as is before (config `portable_exe`).
pub fn offer_install(exe: &Path, install_dir: &Path, portable_exe: Option<&str>) -> bool {
    // Split on both separators by hand: Path only knows `\\` on Windows (and this is tested on macOS).
    let e = exe.to_string_lossy();
    let in_dir = e.rfind(['\\', '/']).is_some_and(|i| same_path(Path::new(&e[..i]), install_dir));
    let portable = portable_exe.is_some_and(|p| same_path(Path::new(p), exe));
    !in_dir && !portable
}

/// The exe runs from a per-machine install (the MSI puts it under Program Files): the installer
/// handles the location, sign-in start and the firewall, so the viewer doesn't offer them.
/// `env` gives `ProgramFiles`, `ProgramW6432` and `ProgramFiles(x86)`.
pub fn machine_installed(exe: &Path, env: impl Fn(&str) -> Option<String>) -> bool {
    let e = exe.to_string_lossy().replace('/', "\\");
    let e = e.strip_prefix("\\\\?\\").unwrap_or(&e).to_lowercase();
    ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"].iter().filter_map(|k| env(k)).filter(|d| !d.trim().is_empty()).any(|d| {
        let d = d.replace('/', "\\").trim_end_matches('\\').to_lowercase();
        e.starts_with(&format!("{d}\\"))
    })
}

/// Check what the user typed as a computer's address: a host name or IP, optional `:port`.
/// Returns the trimmed address (port kept as typed).
pub fn normalize_address(input: &str) -> Result<String, String> {
    let a = input.trim();
    if a.is_empty() {
        return Err("Enter the other computer's address (Glide shows it there)".into());
    }
    if a.chars().any(|c| c.is_whitespace() || c == '/' || c == '\\') {
        return Err(format!("“{a}” is not an address: use the computer's name or IP address, e.g. 192.168.1.20"));
    }
    let addr = crate::net::parse_addr(a);
    if let Some((_, port)) = addr.rsplit_once(':') {
        if port.parse::<u16>().ok().filter(|p| *p != 0).is_none() {
            return Err(format!("“{a}” has a bad port number. Use a number from 1 to 65535 or leave the port out."));
        }
    }
    Ok(a.to_string())
}

/// TCP connect test (no handshake): can this PC reach the Mac's Glide port at the address the
/// user typed? (Name lookup bounded by `timeout` too.)
pub fn test_reachable(addr: &str, timeout: Duration) -> Result<SocketAddr, String> {
    let stream = crate::net::tcp_connect(addr, timeout).map_err(|e| e.user_message(addr))?;
    stream.peer_addr().map_err(|e| crate::net::ConnectError::Io(e).user_message(addr))
}

/// This PC's IPv4 address on the interface that leads toward `toward` (the Mac, or any routable
/// address): what the Mac should dial. A UDP "connect" picks the route without sending anything.
pub fn local_ipv4_toward(toward: Option<SocketAddr>) -> Option<std::net::Ipv4Addr> {
    let target = toward
        .filter(SocketAddr::is_ipv4)
        .unwrap_or_else(|| SocketAddr::from(([10, 255, 255, 255], 9)));
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect(target).ok()?;
    match s.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(v4) if !v4.is_unspecified() && !v4.is_loopback() => Some(v4),
        _ => None,
    }
}

/// What Windows Firewall says about the viewer's exe and listen port (`firewall::viewer_check`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FirewallStatus {
    pub allow: u32,
    pub block: u32,
    /// A connected network is set to Public.
    pub public: bool,
}

impl FirewallStatus {
    /// The Mac can connect (as far as the firewall goes): an Allow rule and no Block rule
    /// (Block wins in Windows Firewall).
    pub fn ok(&self) -> bool {
        self.allow > 0 && self.block == 0
    }

    /// One line for the setup dialog.
    pub fn describe(&self) -> String {
        let base = if self.block > 0 {
            "Windows Firewall blocks Glide: click Allow to fix it."
        } else if self.allow > 0 {
            "Windows Firewall allows Glide."
        } else {
            "Windows Firewall will block the other computer until you click Allow."
        };
        if self.public {
            format!("{base} This network is set to Public, where Windows blocks it anyway: set it to Private in Settings → Network.")
        } else {
            base.to_string()
        }
    }
}

/// The value stored under the Run key: the quoted exe path and `--startup`, so a sign-in launch
/// opens without connecting (config `connect_at_signin`, see `signin`).
pub fn run_value(exe: &Path) -> String {
    format!("\"{}\" {}", exe.display(), crate::signin::STARTUP_FLAG)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_paths() {
        let env = |k: &str| (k == "LOCALAPPDATA").then(|| "C:\\Users\\me\\AppData\\Local".to_string());
        let dir = default_install_dir(env).unwrap();
        assert_eq!(dir, PathBuf::from("C:\\Users\\me\\AppData\\Local").join("Glide"));
        assert_eq!(default_install_dir(|_| None), None);
        let installed = Path::new("C:\\Users\\me\\AppData\\Local\\Glide\\glide-client.exe");
        let inst_dir = Path::new("c:\\users\\me\\appdata\\local\\glide\\");
        assert!(!offer_install(installed, inst_dir, None), "already installed (case, trailing slash)");
        assert!(!offer_install(Path::new("\\\\?\\C:\\Users\\me\\AppData\\Local\\Glide\\glide-client.exe"), inst_dir, None));
        let dl = Path::new("C:\\Users\\me\\Downloads\\glide-client.exe");
        assert!(offer_install(dl, inst_dir, None));
        assert!(offer_install(dl, inst_dir, Some("C:\\Other\\glide-client.exe")));
        assert!(!offer_install(dl, inst_dir, Some("c:/users/me/downloads/glide-client.exe")), "chose to run it from there");
    }

    #[test]
    fn per_machine_install_is_recognized() {
        let env = |k: &str| match k {
            "ProgramFiles" => Some("C:\\Program Files".to_string()),
            "ProgramFiles(x86)" => Some("C:\\Program Files (x86)\\".to_string()),
            _ => None,
        };
        assert!(machine_installed(Path::new("C:\\Program Files\\Glide\\glide-client.exe"), env));
        assert!(machine_installed(Path::new("\\\\?\\c:\\program files (x86)\\Glide\\glide-client.exe"), env));
        assert!(!machine_installed(Path::new("C:\\Program Files Extra\\glide-client.exe"), env));
        assert!(!machine_installed(Path::new("C:\\Users\\me\\Downloads\\glide-client.exe"), env));
        assert!(!machine_installed(Path::new("C:\\Program Files\\Glide\\glide-client.exe"), |_| None));
    }

    #[test]
    fn addresses() {
        assert_eq!(normalize_address("  192.168.50.4 ").unwrap(), "192.168.50.4");
        assert_eq!(normalize_address("mac.local:7421").unwrap(), "mac.local:7421");
        assert_eq!(normalize_address("fe80::1").unwrap(), "fe80::1");
        assert!(normalize_address("").is_err());
        assert!(normalize_address("my mac").is_err());
        assert!(normalize_address("http://mac").is_err());
        assert!(normalize_address("mac:99999").unwrap_err().contains("1 to 65535"));
        assert!(normalize_address("mac:0").is_err());
    }

    #[test]
    fn reachability_against_loopback() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        assert!(test_reachable(&format!("127.0.0.1:{port}"), Duration::from_secs(2)).is_ok());
        drop(l);
        let addr = format!("127.0.0.1:{port}");
        let message = test_reachable(&addr, Duration::from_secs(2)).unwrap_err();
        assert!(message.contains(&addr) && message.contains("Glide"), "{message}");
    }

    #[test]
    fn firewall_status() {
        let st = FirewallStatus { allow: 1, block: 0, public: false };
        assert!(st.ok());
        let st = FirewallStatus { allow: 2, block: 1, public: true };
        assert!(!st.ok());
        assert!(st.describe().contains("blocks") && st.describe().contains("Public"));
        assert!(!FirewallStatus::default().ok());
        assert_eq!(run_value(Path::new("C:\\a b\\g.exe")), "\"C:\\a b\\g.exe\" --startup");
    }

    #[test]
    fn local_address_is_not_loopback() {
        // No network in some sandboxes: only check what comes back.
        if let Some(ip) = local_ipv4_toward(None) {
            assert!(!ip.is_loopback() && !ip.is_unspecified());
        }
    }
}
