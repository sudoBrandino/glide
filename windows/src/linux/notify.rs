//! Notifications of the desktop, through `notify-send`: Glide has no connection to D-Bus of its own.

use crate::ipc::NoticeButton;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The text of a notification may contain markup, and names come from other computers.
fn plain(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn command(options: &[&str], title: &str, text: &str) -> Command {
    let mut c = Command::new("notify-send");
    // After `--` nothing is an option, whatever it starts with.
    c.args(["--app-name=Glide", "--icon=dev.brandino.glide"]).args(options).args(["--", title, &plain(text)]);
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    c
}

/// How long the button of a notification does something. Desktops keep old notifications in a list, some for ever.
const BUTTON_FOR: Duration = Duration::from_secs(10 * 60);

/// Shows the person something, with a button for it. A desktop without buttons shows the text only, one without
/// notifications nothing.
pub fn tell(title: &str, text: &str, button: Option<NoticeButton>) {
    let (title, text) = (title.to_string(), text.to_string());
    let _ = std::thread::Builder::new().name("glide-notice".into()).spawn(move || {
        let Some(NoticeButton::Show { dir }) = button else { return drop(command(&[], &title, &text).status()) };
        match press(&title, &text, "Show") {
            Some(true) => drop(show_folder(&dir).map_err(|e| crate::host::log(&format!("can't show the folder: {e}")))),
            Some(false) => {}
            // One from before 0.8 knows no buttons.
            None => drop(command(&[], &title, &text).status()),
        }
    });
}

/// Whether the button was pressed. None: there is no notification.
fn press(title: &str, text: &str, button: &str) -> Option<bool> {
    let mut c = command(&[&format!("--action=do={button}")], title, text).stdout(Stdio::piped()).spawn().ok()?;
    let until = Instant::now() + BUTTON_FOR;
    let ended = loop {
        match c.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(300)),
            _ => {
                let _ = c.kill();
                let _ = c.wait();
                return Some(false);
            }
        }
    };
    let mut said = String::new();
    let _ = c.stdout.take()?.take(64).read_to_string(&mut said);
    ended.success().then(|| said.trim() == "do")
}

/// Shows `dir` in the file manager.
pub fn show_folder(dir: &Path) -> std::io::Result<()> {
    let mut open = Command::new("xdg-open");
    let mut child = open.arg(dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

#[derive(Default)]
struct Shown {
    child: Option<Child>,
    /// The desktop's number of the notification.
    id: Option<u32>,
    over: bool,
}

/// A notification that stays until this is dropped.
pub struct Sign {
    shown: Arc<Mutex<Shown>>,
    title: String,
    after: String,
}

/// Shows `text` with a button to disconnect (`act`), which becomes `after` when it is over. A desktop without buttons
/// shows the text only. `quiet`: without drawing attention, where the desktop can do that.
pub fn sign(title: &str, text: &str, after: &str, quiet: bool, act: impl FnOnce() + Send + 'static) -> Sign {
    let shown = Arc::<Mutex<Shown>>::default();
    let s = Sign { shown: shown.clone(), title: title.into(), after: after.into() };
    let (title, text, urgency) = (title.to_string(), text.to_string(), if quiet { "--urgency=low" } else { "--urgency=normal" });
    let run = move || {
        let out = {
            let mut g = shown.lock().unwrap();
            if g.over {
                return;
            }
            let c = command(&["--expire-time=0", "--print-id", urgency, "--action=end=Disconnect"], &title, &text).stdout(Stdio::piped()).spawn();
            let Ok(mut c) = c else { return crate::host::log("no notifications here: notify-send isn't installed") };
            let out = c.stdout.take();
            g.child = Some(c);
            out
        };
        let Some(out) = out else { return };
        let mut lines = BufReader::new(out).lines().map_while(Result::ok);
        let id = lines.next().and_then(|l| l.trim().parse().ok());
        {
            let mut g = shown.lock().unwrap();
            g.id = id;
            if id.is_none() && !g.over {
                drop(g);
                // One from before 0.8 knows no buttons.
                let _ = command(&[urgency], &title, &text).status();
                return;
            }
        }
        if lines.any(|l| l.trim() == "end") {
            act();
        }
    };
    let _ = std::thread::Builder::new().name("glide-sign".into()).spawn(run);
    s
}

impl Drop for Sign {
    fn drop(&mut self) {
        let mut g = self.shown.lock().unwrap();
        g.over = true;
        if let Some(mut c) = g.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        // In its place, as nothing else takes it away everywhere.
        if let Some(id) = g.id {
            let (title, after) = (self.title.clone(), self.after.clone());
            let _ = std::thread::Builder::new().name("glide-sign".into()).spawn(move || {
                let _ = command(&[&format!("--replace-id={id}"), "--urgency=low"], &title, &after).status();
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_only_text() {
        let c = command(&["--expire-time=0"], "--help", "<a href=\"x\">Mac</a> & co");
        let args: Vec<_> = c.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args[args.len() - 3..], ["--", "--help", "&lt;a href=\"x\"&gt;Mac&lt;/a&gt; &amp; co"]);
    }
}
