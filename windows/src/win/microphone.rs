//! This PC's microphone for the other computer (docs/PROTOCOL.md §14): WASAPI, shared mode, from the
//! microphone Windows uses for calls, also when that becomes another one. As a call, Windows and the sound
//! driver take out what the loudspeakers play, where they can.

use super::audio::{AudioThread, Capture, Endpoint};
use crate::viewer::microphone::{Open, Voice};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::Duration;
use windows::core::HRESULT;
use windows::Win32::Foundation::{E_ACCESSDENIED, E_POINTER};

/// Another microphone may take a moment to be there when one is unplugged.
const RETRIES: u32 = 5;
const RETRY: Duration = Duration::from_millis(500);
/// `HRESULT_FROM_WIN32(ERROR_NOT_FOUND)`: no such device.
const NONE: HRESULT = HRESULT(0x8007_0490_u32 as i32);

pub(crate) fn open() -> Open {
    Box::new(|voice| {
        let stop = Arc::new(AtomicBool::new(false));
        let (ready, is_ready) = mpsc::channel();
        let s = stop.clone();
        let thread = std::thread::Builder::new().name("glide-mic-in".into()).spawn(move || run(&voice, &s, &ready)).map_err(|e| e.to_string())?;
        let recording = Recording { stop, thread: Some(thread) };
        is_ready.recv().unwrap_or_else(|_| Err(E_POINTER.into())).map_err(|e| words(&e))?;
        Ok(Box::new(recording))
    })
}

fn words(e: &windows::core::Error) -> String {
    crate::viewer_log!("microphone: {e}");
    match e.code() {
        E_ACCESSDENIED => "Windows doesn’t let Glide use the microphone. Allow it in Settings > Privacy & security > Microphone",
        NONE => "This PC has no microphone",
        _ => "This PC’s microphone doesn’t work",
    }
    .into()
}

struct Recording {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            t.thread().unpark();
            let _ = t.join();
        }
    }
}

fn run(voice: &Voice, stop: &AtomicBool, ready: &mpsc::Sender<windows::core::Result<()>>) {
    let _thread = AudioThread::enter();
    let (mut works, mut tries) = (false, 0);
    while !stop.load(Ordering::SeqCst) {
        let r = Capture::open(Endpoint::Microphone).and_then(|d| {
            tries = 0;
            if !std::mem::replace(&mut works, true) {
                let _ = ready.send(Ok(()));
            }
            d.record(|| stop.load(Ordering::SeqCst), |us, samples| voice.heard(us, samples))
        });
        // Ok: stopped, or another microphone is the one for calls now.
        let Err(e) = r else { continue };
        if !works {
            let _ = ready.send(Err(e));
            break;
        }
        tries += 1;
        if tries > RETRIES {
            voice.failed(words(&e));
            break;
        }
        std::thread::park_timeout(RETRY);
    }
}
