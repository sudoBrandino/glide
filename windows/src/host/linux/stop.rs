//! The desktop's own button ended the screen sharing: that counts for Glide as a whole, not only for the
//! picture (`crate::linux::stopped`). Says so at this computer, with a button that allows it again.

use super::bus::{options, Bus};
use crate::host::log;
use crate::linux::stopped;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

const NAME: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
const ALLOW: &str = "allow";
pub const WHY: &str = "somebody stopped the screen sharing at this computer";

pub fn stop() {
    stopped::stop();
    log(&format!("{WHY}: nobody can connect until it is allowed again (glide host on), or somebody signs in here again"));
    tell();
}

/// The notification, for as long as Glide is stopped. Also when the host starts and is.
pub fn tell() {
    let say = || {
        if let Err(e) = say() {
            log(&format!("no notification: {e}"));
        }
    };
    let _ = std::thread::Builder::new().name("glide-stopped".into()).spawn(say);
}

/// Err = while nothing may be shared.
pub fn check() -> Result<(), String> {
    if stopped::is() { Err(WHY.into()) } else { Ok(()) }
}

fn say() -> Result<(), String> {
    let bus = Bus::session()?;
    // Starts the program behind the name, if it has to.
    let _ = bus.call::<(Vec<String>,)>(NAME, PATH, NAME, "GetCapabilities", ())?;
    let (allow, closed, mine) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)), Arc::new(AtomicU32::new(0)));
    let (a, m) = (allow.clone(), mine.clone());
    bus.on(NAME, Some(PATH), NAME, "ActionInvoked", move |(id, what): (u32, String), _| {
        if id == m.load(Ordering::SeqCst) && what == ALLOW {
            a.store(true, Ordering::SeqCst);
        }
    })?;
    let (c, m) = (closed.clone(), mine.clone());
    bus.on(NAME, Some(PATH), NAME, "NotificationClosed", move |(id, _): (u32, u32), _| {
        if id == m.load(Ordering::SeqCst) {
            c.store(true, Ordering::SeqCst);
        }
    })?;
    let text = "You stopped the screen sharing. Other computers can't connect to this one until you allow it again: here, with “glide host on” in a terminal, or by signing in again.";
    // Urgent: it stays until somebody has seen it.
    let hints = options([("urgency", Box::new(2u8)), ("desktop-entry", Box::new("dev.brandino.glide".to_string()))]);
    let (id,): (u32,) = bus.call(NAME, PATH, NAME, "Notify", ("Glide", 0u32, "dev.brandino.glide", "Glide is stopped", text, vec![ALLOW, "Allow again"], hints, 0i32))?;
    mine.store(id, Ordering::SeqCst);
    while !closed.load(Ordering::SeqCst) {
        bus.0.process(Duration::from_secs(1)).map_err(|e| e.to_string())?;
        if allow.load(Ordering::SeqCst) && stopped::allow() {
            log("somebody at this computer allowed connections again");
        }
        if !stopped::is() {
            let _ = bus.call::<()>(NAME, PATH, NAME, "CloseNotification", (id,));
            break;
        }
    }
    Ok(())
}
