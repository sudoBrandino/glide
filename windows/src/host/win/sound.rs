//! What this PC plays (docs/PROTOCOL.md §3.2): WASAPI loopback of the default output device, on a
//! thread of its own. Windows converts whatever the device runs at to 48 kHz stereo. While nothing
//! plays, nothing arrives. The capture moves along when another device becomes the default, and
//! waits for one while the PC has none.

use crate::host::audio::AudioOut;
use crate::host::log;
use crate::util::now_us;
use crate::win::audio::{default_device, device_id, device_name, enumerator, float_format, Event};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW, WaitForSingleObject};

const RATE: u32 = 48_000;
const CHANNELS: u16 = 2;
/// Windows signals new sound every 10 ms. Looking that often anyway notices the session's end soon.
const WAIT_MS: u32 = 10;
/// How long this thread may be late without losing sound (100 ns units).
const BUFFER: i64 = 100 * 10_000;
const DEVICE_EVERY: Duration = Duration::from_secs(1);
const RETRY: Duration = Duration::from_secs(1);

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
    let mut task = 0;
    // SAFETY: undone below, on the same thread, after everything that uses COM is gone.
    let (com, mmcss) = unsafe { (CoInitializeEx(None, COINIT_MULTITHREADED).is_ok(), AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task)) };
    let mut last_error = String::new();
    while !stop.load(Ordering::SeqCst) {
        let Err(e) = capture(&mut out, stop, &mut last_error) else { continue };
        let e = e.to_string();
        if e != last_error {
            log(&format!("audio: can't capture what this PC plays ({e}); retrying"));
            last_error = e;
        }
        std::thread::park_timeout(RETRY); // `drop` ends the wait
    }
    // SAFETY: see above.
    unsafe {
        if let Ok(h) = mmcss {
            let _ = AvRevertMmThreadCharacteristics(h);
        }
        if com {
            CoUninitialize();
        }
    }
}

/// Captures the default output device until `stop` or until another one is the default.
fn capture(out: &mut AudioOut, stop: &AtomicBool, last_error: &mut String) -> windows::core::Result<()> {
    let devices = enumerator()?;
    let device = default_device(&devices)?;
    let id = device_id(&device);
    let format = float_format(RATE, CHANNELS);
    // SAFETY: valid arguments. The event outlives the client, which is dropped first and stops then.
    let (event, client, sound) = unsafe {
        let event = Event(CreateEventW(None, false, false, None)?);
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let flags = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER, 0, &format.Format, None)?;
        client.SetEventHandle(event.0)?;
        let sound: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        (event, client, sound)
    };
    log(&format!("audio: capturing what \"{}\" plays", device_name(&device)));
    last_error.clear();
    out.announce(RATE, CHANNELS as u8);
    let mut samples = Vec::<f32>::new();
    let mut checked = Instant::now();
    while !stop.load(Ordering::SeqCst) {
        // SAFETY: the event is open. After a timeout there may be sound all the same.
        unsafe { WaitForSingleObject(event.0, WAIT_MS) };
        // SAFETY: `GetBuffer` gives `frames` frames in the format asked for, valid until
        // `ReleaseBuffer`; they are copied before that.
        unsafe {
            while sound.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut flags, mut position) = (std::ptr::null_mut(), 0u32, 0u32, 0u64);
                sound.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut position))?;
                let n = frames as usize * CHANNELS as usize;
                samples.clear();
                if data.is_null() || flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                    samples.resize(n, 0.0);
                } else {
                    samples.extend(std::slice::from_raw_parts(data.cast::<f32>(), n));
                }
                sound.ReleaseBuffer(frames)?;
                let position = if flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0 { None } else { Some(position) };
                out.push(captured_at(now_us(), performance_time(), position, frames), RATE, CHANNELS as u8, &samples);
            }
        }
        if checked.elapsed() >= DEVICE_EVERY {
            checked = Instant::now();
            if device_id(&default_device(&devices)?) != id {
                break;
            }
        }
    }
    // SAFETY: no arguments.
    let _ = unsafe { client.Stop() };
    Ok(())
}

/// The performance counter in the unit of a buffer's position: 100 ns.
fn performance_time() -> u64 {
    let (mut now, mut per_second) = (0, 0);
    // SAFETY: valid out pointers. Neither call fails since Windows XP.
    unsafe {
        let _ = QueryPerformanceCounter(&mut now);
        let _ = QueryPerformanceFrequency(&mut per_second);
    }
    (now as u128 * 10_000_000 / per_second.max(1) as u128) as u64
}

/// When the first of `frames` was captured, on the clock of `now` (µs). `position` is what the
/// device says, on the clock of `performance_now` (100 ns); None or nonsense = they just ended.
fn captured_at(now: u64, performance_now: u64, position: Option<u64>, frames: u32) -> u64 {
    let ago = position.and_then(|p| performance_now.checked_sub(p)).map(|d| d / 10).filter(|&us| us < 1_000_000);
    now.saturating_sub(ago.unwrap_or(frames as u64 * 1_000_000 / RATE as u64))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::Sealer;
    use crate::host::audio::AudioSwitch;
    use crate::net::Sender;

    #[test]
    fn capture_times_are_on_the_sessions_clock() {
        assert_eq!(captured_at(5_000_000, 900_000_000, Some(899_880_000), 480), 4_988_000);
        for nonsense in [None, Some(900_000_001), Some(0)] {
            assert_eq!(captured_at(5_000_000, 900_000_000, nonsense, 480), 4_990_000);
        }
        assert_eq!(captured_at(3, 0, None, 480), 0);
    }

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
