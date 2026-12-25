//! This PC's microphone for the other computer (docs/PROTOCOL.md §14): WASAPI, shared mode, from the
//! microphone Windows uses for calls, also when that becomes another one. As a call, Windows and the sound
//! driver take out what the loudspeakers play, where they can.

use super::audio::{device_id, enumerator, float_format, Event};
use crate::audio::codec::OPUS_RATE;
use crate::util::now_us;
use crate::viewer::microphone::{Open, Voice};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::core::{w, HRESULT};
use windows::Win32::Foundation::{E_ACCESSDENIED, E_POINTER, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::{AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW, WaitForSingleObject};

/// The buffer Windows keeps for us: this much can be late.
const BUFFER_HNS: i64 = 1_000_000;
const CHECK: Duration = Duration::from_secs(2);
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
            let _ = t.join();
        }
    }
}

fn run(voice: &Voice, stop: &AtomicBool, ready: &mpsc::Sender<windows::core::Result<()>>) {
    // SAFETY: this thread's own; undone below in the opposite order.
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let mut task = 0u32;
    // SAFETY: a constant name and a place for the number.
    let mmcss = unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task) }.ok();
    let (mut works, mut tries) = (false, 0);
    while !stop.load(Ordering::SeqCst) {
        let r = Device::open().and_then(|d| {
            tries = 0;
            if !std::mem::replace(&mut works, true) {
                let _ = ready.send(Ok(()));
            }
            d.record(voice, stop)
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
        std::thread::sleep(RETRY);
    }
    // SAFETY: only what succeeded above.
    unsafe {
        if let Some(h) = mmcss {
            let _ = AvRevertMmThreadCharacteristics(h);
        }
        if com.is_ok() {
            CoUninitialize();
        }
    }
}

struct Device {
    devices: IMMDeviceEnumerator,
    id: String,
    client: IAudioClient,
    capture: IAudioCaptureClient,
    event: Event,
}

fn microphone(e: &IMMDeviceEnumerator) -> windows::core::Result<IMMDevice> {
    // SAFETY: plain COM call.
    unsafe { e.GetDefaultAudioEndpoint(eCapture, eCommunications) }
}

impl Device {
    fn open() -> windows::core::Result<Device> {
        let devices = enumerator()?;
        let device = microphone(&devices)?;
        // SAFETY: COM calls with structures that outlive them; the event lives as long as the client.
        unsafe {
            let client: IAudioClient2 = device.Activate(CLSCTX_ALL, None)?;
            let call = AudioClientProperties { cbSize: size_of::<AudioClientProperties>() as u32, eCategory: AudioCategory_Communications, ..Default::default() };
            // Not every driver knows it.
            let _ = client.SetClientProperties(&call);
            let client: IAudioClient = client.into();
            let format = float_format(OPUS_RATE, 1);
            let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER_HNS, 0, &format.Format, None)?;
            let event = Event(CreateEventW(None, false, false, None)?);
            client.SetEventHandle(event.0)?;
            let capture = client.GetService()?;
            client.Start()?;
            Ok(Device { id: device_id(&device), devices, client, capture, event })
        }
    }

    /// Until told to stop, or Windows has another microphone for calls.
    fn record(&self, voice: &Voice, stop: &AtomicBool) -> windows::core::Result<()> {
        let mut checked = Instant::now();
        while !stop.load(Ordering::SeqCst) {
            // SAFETY: the event is open. Each buffer is read before it is given back, and as long as Windows
            // says: mono float, as asked for in `open`.
            unsafe {
                if WaitForSingleObject(self.event.0, 100) == WAIT_OBJECT_0 {
                    while self.capture.GetNextPacketSize()? > 0 {
                        let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
                        self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                        let us = now_us().saturating_sub(frames as u64 * 1_000_000 / OPUS_RATE as u64);
                        if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                            voice.heard(us, &vec![0.0; frames as usize]);
                        } else {
                            voice.heard(us, std::slice::from_raw_parts(data.cast::<f32>(), frames as usize));
                        }
                        self.capture.ReleaseBuffer(frames)?;
                    }
                }
            }
            if checked.elapsed() >= CHECK {
                checked = Instant::now();
                if device_id(&microphone(&self.devices)?) != self.id {
                    crate::viewer_log!("microphone: Windows uses another one now");
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: plain COM call.
        unsafe {
            let _ = self.client.Stop();
        }
    }
}
