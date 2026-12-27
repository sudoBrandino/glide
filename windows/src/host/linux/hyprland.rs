//! What Hyprland tells only through its own socket (the one `hyprctl` uses).

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn socket() -> Option<PathBuf> {
    let (run, sig) = (std::env::var_os("XDG_RUNTIME_DIR")?, std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?);
    Some(PathBuf::from(run).join("hypr").join(sig).join(".socket.sock"))
}

/// `limit` holds for connecting as well: a desktop that hangs takes no more connections once a few wait.
fn connect(path: impl AsRef<Path>, limit: Duration) -> std::io::Result<UnixStream> {
    let s = socket2::Socket::new(socket2::Domain::UNIX, socket2::Type::STREAM, None)?;
    s.set_read_timeout(Some(limit))?;
    s.set_write_timeout(Some(limit))?;
    s.connect(&socket2::SockAddr::unix(path)?)?;
    Ok(std::os::fd::OwnedFd::from(s).into())
}

/// The answer to a `hyprctl` request.
pub fn ask(request: &str) -> Option<String> {
    ask_for(request, Duration::from_millis(500))
}

/// `limit`: how long to wait for it.
pub fn ask_for(request: &str, limit: Duration) -> Option<String> {
    let mut s = connect(socket()?, limit).ok()?;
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

/// A lock screen has been drawn on every display. Hyprland says [`locked`] as soon as a program asks for the
/// lock, and shows the desktop until that program has drawn something. None = this version doesn't tell.
pub fn lock_drawn() -> Option<bool> {
    // It doesn't answer now: not drawn, as far as anybody knows.
    let Some(Ok(s)) = super::power::display(|k| std::env::var_os(k)).map(|p| connect(p, Duration::from_millis(500))) else { return Some(false) };
    ask_drawn(&s).unwrap_or(Some(false))
}

/// `hyprland_lock_notifier_v1`, by hand: this is asked by two processes while the desktop is busy, and the
/// Wayland library waits for an answer without a limit.
fn ask_drawn(mut s: &UnixStream) -> std::io::Result<Option<bool>> {
    const NOTIFIER: &[u8] = b"hyprland_lock_notifier_v1\0";
    // The numbers of the objects; the first is given.
    const DISPLAY: u32 = 1;
    const REGISTRY: u32 = 2;
    const FIRST: u32 = 3;
    const NOTIFIERS: u32 = 4;
    const LOCK: u32 = 5;
    const SECOND: u32 = 6;
    let request = |object: u32, code: u32, body: &[u32]| -> Vec<u8> {
        let size = 8 + 4 * body.len() as u32;
        [object, size << 16 | code].iter().chain(body).flat_map(|w| w.to_ne_bytes()).collect()
    };
    // wl_display.get_registry, wl_display.sync
    s.write_all(&[request(DISPLAY, 1, &[REGISTRY]), request(DISPLAY, 0, &[FIRST])].concat())?;
    let mut name = None;
    loop {
        match event(s)? {
            // wl_registry.global: number, interface, version
            (REGISTRY, 0, body) if body.get(8..).is_some_and(|b| b.starts_with(NOTIFIER)) => name = body.first_chunk().map(|n| u32::from_ne_bytes(*n)),
            (FIRST, ..) => break,
            _ => {}
        }
    }
    let Some(name) = name else { return Ok(None) };
    let mut text = NOTIFIER.to_vec();
    text.resize(NOTIFIER.len().next_multiple_of(4), 0);
    let mut bind = vec![name, NOTIFIER.len() as u32];
    bind.extend(text.as_chunks().0.iter().map(|w| u32::from_ne_bytes(*w)));
    bind.extend([1, NOTIFIERS]);
    // wl_registry.bind, get_lock_notification, wl_display.sync
    s.write_all(&[request(REGISTRY, 0, &bind), request(NOTIFIERS, 1, &[LOCK]), request(DISPLAY, 0, &[SECOND])].concat())?;
    // It says "locked" at once if that is so.
    let mut drawn = false;
    loop {
        match event(s)? {
            (LOCK, code, _) => drawn = code == 0,
            (SECOND, ..) => return Ok(Some(drawn)),
            _ => {}
        }
    }
}

/// The next one: object, number, content.
fn event(mut s: &UnixStream) -> std::io::Result<(u32, u32, Vec<u8>)> {
    let bad = || std::io::Error::from(std::io::ErrorKind::InvalidData);
    let (mut object, mut head) = ([0; 4], [0; 4]);
    s.read_exact(&mut object)?;
    s.read_exact(&mut head)?;
    let head = u32::from_ne_bytes(head);
    let mut body = vec![0; (head >> 16).checked_sub(8).ok_or_else(bad)? as usize];
    s.read_exact(&mut body)?;
    match (u32::from_ne_bytes(object), head & 0xffff) {
        (1, 0) => Err(bad()), // wl_display.error
        (object, code) => Ok((object, code, body)),
    }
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
    fn a_desktop_that_takes_no_connection_holds_nothing_up() {
        let at = std::env::temp_dir().join(format!("glide-hypr-test-{}", std::process::id()));
        let s = socket2::Socket::new(socket2::Domain::UNIX, socket2::Type::STREAM, None).unwrap();
        s.bind(&socket2::SockAddr::unix(&at).unwrap()).unwrap();
        s.listen(1).unwrap();
        let since = std::time::Instant::now();
        let waiting: Vec<_> = (0..9).map_while(|_| connect(&at, Duration::from_millis(100)).ok()).collect();
        std::fs::remove_file(&at).unwrap();
        assert!((1..9).contains(&waiting.len()), "{}", waiting.len());
        assert!(since.elapsed() < Duration::from_secs(5));
    }

    /// Hyprland's side of `ask_drawn`: it knows `globals`, and sends `then` once it was asked for the lock.
    fn desktop(globals: &[&[u8]], then: &[&[u32]]) -> std::io::Result<Option<bool>> {
        let (here, mut there) = UnixStream::pair().unwrap();
        here.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        let words = |w: &[u32]| w.iter().flat_map(|w| w.to_ne_bytes()).collect::<Vec<u8>>();
        let mut first = Vec::new();
        for (i, g) in globals.iter().enumerate() {
            let mut text = [g, &b"\0"[..]].concat();
            text.resize(text.len().next_multiple_of(4), 0);
            first.extend(words(&[2, (20 + text.len() as u32) << 16, 70 + i as u32, g.len() as u32 + 1]));
            first.extend(text);
            first.extend(words(&[1]));
        }
        // The first question is answered, and its number is free again.
        first.extend(words(&[3, 12 << 16, 0, 1, 12 << 16 | 1, 3]));
        there.write_all(&first).unwrap();
        there.write_all(&then.iter().flat_map(|e| words(e)).collect::<Vec<_>>()).unwrap();
        let r = ask_drawn(&here);
        // Not dropped: with something left unread, that would break the connection instead of ending it.
        here.shutdown(std::net::Shutdown::Write).unwrap();
        let mut asked = Vec::new();
        there.read_to_end(&mut asked).unwrap();
        assert_eq!(asked[..24], words(&[1, 12 << 16 | 1, 2, 1, 12 << 16, 3]));
        if let Some(i) = globals.iter().position(|g| *g == b"hyprland_lock_notifier_v1") {
            assert_eq!(asked[24..40], words(&[2, 52 << 16, 70 + i as u32, 26]));
            assert_eq!(&asked[40..68], b"hyprland_lock_notifier_v1\0\0\0");
            assert_eq!(asked[68..], words(&[1, 4, 4, 12 << 16 | 1, 5, 1, 12 << 16, 6]));
        }
        r
    }

    #[test]
    fn hears_whether_the_lock_screen_is_drawn() {
        const KNOWS: &[&[u8]] = &[b"wl_compositor", b"hyprland_lock_notifier_v1", b"wl_seat"];
        let (locked, unlocked): (&[u32], &[u32]) = (&[5, 8 << 16], &[5, 8 << 16 | 1]);
        // The second question's answer comes last (`wl_callback.done`).
        let ask = |events: &[&[u32]]| desktop(KNOWS, &[events, &[&[6, 12 << 16, 0]]].concat()).unwrap();
        assert_eq!(ask(&[locked]), Some(true));
        assert_eq!(ask(&[]), Some(false), "locked, but nothing is drawn yet");
        assert_eq!(ask(&[locked, unlocked]), Some(false));
        assert_eq!(desktop(&[b"wl_compositor"], &[]).unwrap(), None, "an older version");
        assert!(desktop(KNOWS, &[]).is_err(), "it hangs");
        assert!(desktop(KNOWS, &[&[1, 8 << 16]]).is_err(), "it refuses");
    }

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
