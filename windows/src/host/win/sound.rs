//! What this PC plays (docs/PROTOCOL.md §3.2): WASAPI loopback of the default output device, on a
//! thread of its own. Windows converts whatever the device runs at to 48 kHz stereo. While nothing
//! plays, nothing arrives. The capture moves along when another device becomes the default, and
//! waits for one while the PC has none.

use crate::audio::codec::OPUS_RATE;
use crate::host::audio::AudioOut;
use crate::host::log;
use crate::win::audio::{AudioThread, Capture, Endpoint};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

pub struct Sound {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Sound {
    pub fn start(out: AudioOut) -> Result<Sound, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let thread = std::thread::Builder::new()
            .name("glide-sound".into())
            .spawn({
                let stop = stop.clone();
                move || run(out, &stop)
            })
            .map_err(|e| format!("thread: {e}"))?;
        Ok(Sound { stop, thread: Some(thread) })
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            t.thread().unpark();
            let _ = t.join();
        }
    }
}

fn run(mut out: AudioOut, stop: &AtomicBool) {
    let _thread = AudioThread::enter();
    let mut last_error = String::new();
    while !stop.load(Ordering::SeqCst) {
        let Err(e) = capture(&mut out, stop, &mut last_error) else { continue };
        // Unplugging the active device can invalidate it before Windows tells us about the
        // replacement. Try the new default promptly, then back off while there is none.
        let retry = if last_error.is_empty() { Duration::from_millis(100) } else { Duration::from_secs(1) };
        let e = e.to_string();
        if e != last_error {
            log(&format!("audio: can't capture what this PC plays ({e}); retrying"));
            last_error = e;
        }
        std::thread::park_timeout(retry); // `drop` ends the wait
    }
}

/// Captures the default output device until `stop` or until another one is the default.
fn capture(out: &mut AudioOut, stop: &AtomicBool, last_error: &mut String) -> windows::core::Result<()> {
    let capture = Capture::open(Endpoint::Output)?;
    log(&format!("audio: capturing what \"{}\" plays", capture.name));
    last_error.clear();
    out.announce(OPUS_RATE, 2);
    capture.record(|| stop.load(Ordering::SeqCst), |us, samples| out.push(us, OPUS_RATE, 2, samples))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::Sealer;
    use crate::host::audio::AudioSwitch;
    use crate::net::Sender;
    use std::time::Instant;

    /// With or without an output device (CI has none), and without waiting for the next try.
    #[test]
    fn stops_at_once() {
        let key = crate::identity::Identity::generate().public();
        let tx = Sender::with_writer(Box::new(std::io::sink()), None, Sealer::new(&key));
        let s = Sound::start(AudioOut::new(tx, Arc::new(AudioSwitch::default()))).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let t = Instant::now();
        drop(s);
        assert!(t.elapsed() < Duration::from_millis(500), "{:?}", t.elapsed());
    }
}
