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
        Self::start_with(out, || Capture::open(Endpoint::Output))
    }

    fn start_with(out: AudioOut, open: impl FnMut() -> windows::core::Result<Capture> + Send + 'static) -> Result<Sound, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let thread = std::thread::Builder::new()
            .name("glide-sound".into())
            .spawn({
                let stop = stop.clone();
                move || run(out, &stop, open)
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

fn run(mut out: AudioOut, stop: &AtomicBool, mut open: impl FnMut() -> windows::core::Result<Capture>) {
    let _thread = AudioThread::enter();
    let mut last_error = String::new();
    while !stop.load(Ordering::SeqCst) {
        let Err(e) = open().and_then(|c| capture(c, &mut out, stop, &mut last_error)) else { continue };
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
fn capture(capture: Capture, out: &mut AudioOut, stop: &AtomicBool, last_error: &mut String) -> windows::core::Result<()> {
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
        let out = AudioOut::new(tx, Arc::new(AudioSwitch::default()));
        let (opened, ready) = std::sync::mpsc::channel();
        let s = Sound::start_with(out, move || {
            let start = Instant::now();
            let result = Capture::open(Endpoint::Output);
            let _ = opened.send((start.elapsed(), result.as_ref().err().map(ToString::to_string)));
            result
        })
        .expect("start sound worker");
        // A cold WASAPI Initialize can still be running after 300 ms. With no
        // device, exercise the one-second retry wait, not just the first 100 ms.
        let start = Instant::now();
        for attempt in 1..=2 {
            let remaining = Duration::from_secs(5).saturating_sub(start.elapsed());
            let (elapsed, error) = ready
                .recv_timeout(remaining)
                .unwrap_or_else(|e| panic!("output open {attempt} after {:?}: {e:?}", start.elapsed()));
            eprintln!("output open {attempt}: {elapsed:?}, error={error:?}");
            if error.is_none() {
                break;
            }
        }
        let t = Instant::now();
        drop(s);
        let stop = t.elapsed();
        eprintln!("sound stop and join: {stop:?}");
        assert!(stop < Duration::from_millis(500), "sound stop and join took {stop:?}, expected under 500 ms");
    }
}
