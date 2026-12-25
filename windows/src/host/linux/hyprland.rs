//! What Hyprland tells only through its own socket (the one `hyprctl` uses).

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

fn socket() -> Option<PathBuf> {
    let (run, sig) = (std::env::var_os("XDG_RUNTIME_DIR")?, std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?);
    Some(PathBuf::from(run).join("hypr").join(sig).join(".socket.sock"))
}

/// The answer to a `hyprctl` request.
pub fn ask(request: &str) -> Option<String> {
    ask_for(request, Duration::from_millis(500))
}

/// `limit`: how long to wait for it.
pub fn ask_for(request: &str, limit: Duration) -> Option<String> {
    let mut s = UnixStream::connect(socket()?).ok()?;
    let limit = Some(limit);
    s.set_read_timeout(limit).ok()?;
    s.set_write_timeout(limit).ok()?;
    s.write_all(request.as_bytes()).ok()?;
    let mut out = String::new();
    s.take(1 << 20).read_to_string(&mut out).ok()?;
    Some(out)
}

/// The session is locked. None = it didn't say.
pub fn locked() -> Option<bool> {
    lock_answer().ok()
}

/// The session is locked, or why Hyprland didn't say.
pub fn lock_answer() -> Result<bool, &'static str> {
    let answer = ask("j/locked").ok_or("Hyprland doesn't answer whether the screen is locked")?;
    locked_in(&answer).ok_or("Hyprland's answer doesn't say whether the screen is locked")
}

/// Hyprland is this desktop.
pub fn is_here() -> bool {
    socket().is_some()
}

fn locked_in(answer: &str) -> Option<bool> {
    serde_json::from_str::<serde_json::Value>(answer).ok()?["locked"].as_bool()
}

/// Hyprland draws the cursor into the picture of `output` itself, because the GPU can't or because a
/// setting says so. Captures then contain it whatever they ask for. None = it didn't say.
pub fn draws_cursor(output: &str) -> Option<bool> {
    draws_cursor_in(&ask("j/monitors")?, output)
}

/// Among the reasons a display's picture can't come straight from one window, "SW" is the cursor.
fn draws_cursor_in(monitors: &str, output: &str) -> Option<bool> {
    let all: serde_json::Value = serde_json::from_str(monitors).ok()?;
    let m = all.as_array()?.iter().find(|m| m["name"] == output)?;
    Some(m["directScanoutBlockedBy"].as_array()?.iter().any(|r| r == "SW"))
}

/// How much larger or smaller than their pictures Hyprland draws a theme's cursors on `output`: it
/// loads them for the largest scale of all displays, rounded up.
pub fn cursor_drawn(output: &str) -> Option<f64> {
    cursor_drawn_in(&ask("j/monitors")?, output)
}

fn cursor_drawn_in(monitors: &str, output: &str) -> Option<f64> {
    let all: serde_json::Value = serde_json::from_str(monitors).ok()?;
    let scale = |m: &serde_json::Value| m["scale"].as_f64().filter(|s| *s > 0.0);
    let own = scale(all.as_array()?.iter().find(|m| m["name"] == output)?)?;
    Some(own / all.as_array()?.iter().filter_map(scale).fold(1.0, f64::max).ceil())
}

/// Ties the touchscreen or pen called `device` to a display, also one that comes later. Until its configuration
/// is read again. False = not on this desktop, or it didn't work.
pub fn bind(device: &str, display: &str) -> bool {
    // First as Hyprland 0.55 and later take it, then as older ones do.
    bind_requests(device, display).into_iter().flatten().any(|r| ask(&r).is_some_and(|a| a.trim() == "ok"))
}

/// Both become part of Hyprland's configuration, so nothing but plain names gets in.
fn bind_requests(device: &str, display: &str) -> Option<[String; 2]> {
    let plain = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
    (plain(device) && plain(display)).then(|| [format!(r#"eval hl.device({{ name = "{device}", output = "{display}" }})"#), format!("keyword device[{device}]:output {display}")])
}

/// Hyprland takes input from a touchscreen or pen called `device`. None = it didn't say.
pub fn has_device(device: &str) -> Option<bool> {
    has_device_in(&ask("j/devices")?, device)
}

fn has_device_in(devices: &str, device: &str) -> Option<bool> {
    let all: serde_json::Value = serde_json::from_str(devices).ok()?;
    let mut kinds = ["touch", "tablets"].iter().filter_map(|k| all[k].as_array()).flatten();
    Some(kinds.any(|d| d["name"] == device))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursors_are_made_for_the_largest_scale() {
        let json = r#"[{"name":"A","scale":1.50},{"name":"B","scale":1.00}]"#;
        assert_eq!(["A", "B", "C"].map(|n| cursor_drawn_in(json, n)), [Some(0.75), Some(0.5), None]);
        assert_eq!(cursor_drawn_in(r#"[{"name":"A","scale":0.80}]"#, "A"), Some(0.8));
    }

    #[test]
    fn binds_a_device_to_a_display() {
        let [new, old] = bind_requests("glide-pen", "HDMI-A-1").unwrap();
        assert_eq!(new, r#"eval hl.device({ name = "glide-pen", output = "HDMI-A-1" })"#);
        assert_eq!(old, "keyword device[glide-pen]:output HDMI-A-1");
        for bad in ["", "A\" })", "A B", "A\nB"] {
            assert_eq!(bind_requests("glide-pen", bad), None);
        }
        let json = r#"{"mice":[{"name":"glide-mouse"}],"tablets":[{"type":"tabletTool"},{"name":"glide-pen"}],"touch":[{"name":"glide-touchscreen"}]}"#;
        assert_eq!(["glide-pen", "glide-touchscreen", "glide-mouse"].map(|d| has_device_in(json, d)), [Some(true), Some(true), Some(false)]);
        assert_eq!(has_device_in("unknown request", "glide-pen"), None);
    }

    #[test]
    fn reads_the_reasons() {
        let json = r#"[{"name":"DP-1","directScanoutBlockedBy":["USER","CANDIDATE"]},{"name":"DP-2","directScanoutBlockedBy":["USER","SW"]},{"name":"DP-3"}]"#;
        assert_eq!(["DP-1", "DP-2", "DP-3", "DP-4"].map(|n| draws_cursor_in(json, n)), [Some(false), Some(true), None, None]);
        assert_eq!(draws_cursor_in("unknown request", "DP-1"), None);
        assert_eq!(["{\n    \"locked\": true\n}", r#"{"locked": false}"#, "unknown request"].map(locked_in), [Some(true), Some(false), None]);
    }
}
