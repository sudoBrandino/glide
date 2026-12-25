//! The viewer's microphone on this computer (docs/PROTOCOL.md §14): a PipeWire source that programs can
//! record from, and a notification that says so for as long as it is there.

use crate::host::microphone::{Feed, Open};
use crate::linux::pipe::{Setup, Stream};
use crate::linux::sign::{Events, Sign, Words};
use crate::linux::sources::OWN;
use crate::seckey::confirm::display_safe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub fn open() -> Open {
    Box::new(|feed| {
        let recording = Arc::new(AtomicBool::new(false));
        // Never a microphone that nobody here can see.
        let sign = Sign::show(sign(&feed), recording.clone())?;
        let source = source(feed, recording).map_err(|e| e.unwrap_or("PipeWire doesn't answer".into()))?;
        // The microphone goes first.
        Ok(Box::new((source, sign)))
    })
}

fn source(feed: Arc<Feed>, recording: Arc<AtomicBool>) -> Result<Stream, Option<String>> {
    let title = format!("{} (Glide)", display_safe(&feed.viewer, 60));
    let properties = vec![
        ("media.class", "Audio/Source".to_string()),
        ("node.name", OWN.into()),
        ("node.description", title.clone()),
        ("node.virtual", "true".into()),
        // Used by programs that take "the" microphone, unless the user has chosen one: it was turned on to
        // be used. (WirePlumber takes the highest; devices have about 2000.)
        ("priority.session", "3000".into()),
        ("application.name", "Glide".into()),
    ];
    let state = {
        let feed = feed.clone();
        move |s: Result<bool, String>| match s {
            Ok(on) => {
                recording.store(on, Ordering::SeqCst);
                feed.recording(on);
            }
            Err(e) => feed.failed(&e),
        }
    };
    Stream::start(Setup { thread: "glide-mic-out", title, properties, source: true, #[cfg(test)] any: false }, Box::new(move |out| feed.pull(out)), Box::new(state))
}

fn sign(feed: &Arc<Feed>) -> Events {
    let (viewer, pressed, hidden, gone) = (feed.viewer.clone(), feed.clone(), feed.clone(), feed.clone());
    Events { words: Box::new(move |recording| words(&viewer, recording)), turned_off: Box::new(move || pressed.turned_off()), hidden: Box::new(move |yes| hidden.hidden(yes)), gone: Box::new(move |e| gone.failed(e)) }
}

fn words(viewer: &str, recording: bool) -> Words {
    let viewer = display_safe(viewer, 60);
    if recording {
        (format!("A program is listening to {viewer}"), "It records from that computer’s microphone, through Glide.")
    } else {
        (format!("The microphone of {viewer} is on"), "Programs on this computer can record from it, through Glide.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_viewer_cannot_write_the_notification() {
        assert_eq!(words("Laptop", false).0, "The microphone of Laptop is on");
        let (title, body) = words(&format!("a\n\u{202e}<b>{}", "x".repeat(100)), true);
        assert!(!title.contains(['\n', '\u{202e}']) && title.chars().count() < 100, "{title}");
        assert!(!body.contains("xx"), "servers may read markup in the body");
    }
}
