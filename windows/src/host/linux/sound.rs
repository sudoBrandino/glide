//! What this computer plays, from PipeWire: the monitor of the default output. PipeWire moves the
//! stream along when another output becomes the default. A thread of its own runs PipeWire's loop.

use crate::host::audio::AudioOut;
use crate::host::log;
use crate::util::now_us;
use pipewire as pw;
use pw::spa;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::Duration;

const RATE: u32 = 48_000;
const CHANNELS: u8 = 2;
/// How often PipeWire hands over sound: every 10 ms, one frame on the wire.
const LATENCY: &str = "480/48000";
const RETRY: Duration = Duration::from_secs(1);

pub struct Sound {
    stop: pw::channel::Sender<()>,
    quitting: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Sound {
    /// `quiet`: nothing is sent while it is set.
    pub fn start(out: AudioOut, quiet: Arc<AtomicBool>) -> Result<Sound, String> {
        let (stop, stopped) = pw::channel::channel::<()>();
        let quitting = Arc::new(AtomicBool::new(false));
        let (ready, is_ready) = mpsc::channel();
        let q = quitting.clone();
        let thread = std::thread::Builder::new().name("glide-sound".into()).spawn(move || run(out, quiet, stopped, q, Some(ready))).map_err(|e| format!("thread: {e}"))?;
        let s = Sound { stop, quitting, thread: Some(thread) };
        is_ready.recv().map_err(|_| "the sound thread ended".to_string())??;
        Ok(s)
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        self.quitting.store(true, Ordering::Release);
        let _ = self.stop.send(());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

type Ready = Option<mpsc::Sender<Result<(), String>>>;

/// Captures until stopped. `ready` hears whether it worked the first time; if not, that was it.
fn run(out: AudioOut, quiet: Arc<AtomicBool>, stopped: pw::channel::Receiver<()>, quitting: Arc<AtomicBool>, mut ready: Ready) {
    pw::init();
    let main = match pw::main_loop::MainLoopRc::new(None) {
        Ok(m) => m,
        Err(e) => {
            if let Some(r) = ready {
                let _ = r.send(Err(format!("PipeWire: {e}")));
            }
            return;
        }
    };
    let stop = Rc::new(Cell::new(false));
    let _stopped = stopped.attach(main.loop_(), {
        let (main, stop, quitting) = (main.clone(), stop.clone(), quitting.clone());
        move |()| {
            quitting.store(true, Ordering::Release);
            stop.set(true);
            main.quit();
        }
    });
    let out = Rc::new(RefCell::new(out));
    let mut last_error = String::new();
    while !quitting.load(Ordering::Acquire) && !stop.get() {
        let Err(e) = capture(&main, &out, &quiet, &mut ready) else { continue };
        if let Some(r) = ready.take() {
            let _ = r.send(Err(e));
            return;
        }
        if quitting.load(Ordering::Acquire) || stop.get() {
            break;
        }
        if e != last_error {
            log(&format!("audio: {e}; retrying"));
            last_error = e;
        }
        // Not asleep: `stopped` is heard only while the loop runs, and the session's end waits for this thread.
        let timer = main.loop_().add_timer({
            let main = main.clone();
            move |_| main.quit()
        });
        let _ = timer.update_timer(Some(RETRY), None);
        if quitting.load(Ordering::Acquire) || stop.get() {
            break;
        }
        main.run();
    }
}

/// Runs one connection to PipeWire until the loop is told to quit (Ok) or it fails.
fn capture(main: &pw::main_loop::MainLoopRc, out: &Rc<RefCell<AudioOut>>, quiet: &Arc<AtomicBool>, ready: &mut Ready) -> Result<(), String> {
    let err = |e: pw::Error| format!("PipeWire: {e}");
    let context = pw::context::ContextRc::new(main, None).map_err(err)?;
    let core = context.connect_rc(None).map_err(err)?;
    let failed = Rc::new(RefCell::new(None::<String>));
    let fail = {
        let (failed, main) = (failed.clone(), main.clone());
        move |e: String| {
            failed.borrow_mut().get_or_insert(e);
            main.quit();
        }
    };
    let _core = core
        .add_listener_local()
        .error({
            let fail = fail.clone();
            // Errors of other objects reach the stream's state.
            move |id, _, _, message| {
                if id == pw::core::PW_ID_CORE {
                    fail(format!("PipeWire: {message}"));
                }
            }
        })
        .register();
    let props = pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Screen",
        *pw::keys::STREAM_CAPTURE_SINK => "true",
        *pw::keys::NODE_LATENCY => LATENCY,
        *pw::keys::NODE_NAME => "glide",
        *pw::keys::APP_NAME => "Glide",
    };
    let stream = pw::stream::StreamRc::new(core, "Glide", props).map_err(err)?;
    let mut samples = Vec::<f32>::new();
    let _stream = stream
        .add_local_listener::<()>()
        .state_changed(move |_, (), _, state| {
            if let pw::stream::StreamState::Error(e) = state {
                fail(format!("PipeWire: {e}"));
            }
        })
        .process({
            let (out, quiet) = (out.clone(), quiet.clone());
            move |stream, ()| {
                while let Some(mut buffer) = stream.dequeue_buffer() {
                    if quiet.load(Ordering::SeqCst) {
                        continue;
                    }
                    let Some(d) = buffer.datas_mut().first_mut() else { continue };
                    let (at, len) = (d.chunk().offset() as usize, d.chunk().size() as usize);
                    let Some(bytes) = d.data().and_then(|b| b.get(at..at + len)) else { continue };
                    samples.clear();
                    samples.extend(bytes.chunks_exact(4).map(|s| f32::from_le_bytes([s[0], s[1], s[2], s[3]])));
                    let us = (samples.len() / CHANNELS as usize) as u64 * 1_000_000 / RATE as u64;
                    out.borrow_mut().push(now_us().saturating_sub(us), RATE, CHANNELS, &samples);
                }
            }
        })
        .register()
        .map_err(err)?;

    // PipeWire converts whatever the output runs at.
    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::F32LE);
    info.set_rate(RATE);
    info.set_channels(CHANNELS as u32);
    let mut position = [0; spa::sys::SPA_AUDIO_MAX_CHANNELS as usize];
    position[..2].copy_from_slice(&[spa::sys::SPA_AUDIO_CHANNEL_FL, spa::sys::SPA_AUDIO_CHANNEL_FR]);
    info.set_position(position);
    let format = spa::pod::Value::Object(spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    });
    let pod = spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &format).map_err(|e| format!("sound format: {e:?}"))?.0.into_inner();
    let mut params = [spa::pod::Pod::from_bytes(&pod).ok_or("sound format")?];
    use pw::stream::StreamFlags;
    stream.connect(spa::utils::Direction::Input, None, StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS, &mut params).map_err(err)?;
    if let Some(r) = ready.take() {
        let _ = r.send(Ok(()));
    }
    out.borrow_mut().announce(RATE, CHANNELS);
    main.run();
    let e = failed.borrow_mut().take();
    e.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::Sealer;
    use crate::host::audio::AudioSwitch;
    use crate::net::Sender;

    /// PipeWire went away in the middle of a session (here it is usually not there at all). What the session's
    /// end waits for must not wait for PipeWire to come back.
    #[test]
    fn ends_without_pipewire() {
        let tx = Sender::with_writer(Box::new(std::io::sink()), None, Sealer::new(&crate::handshake::random32()));
        let out = AudioOut::new(tx, Arc::new(AudioSwitch::default()));
        let (stop, stopped) = pw::channel::channel::<()>();
        let quitting = Arc::new(AtomicBool::new(false));
        let q = quitting.clone();
        let thread = std::thread::spawn(move || run(out, Arc::new(AtomicBool::new(true)), stopped, q, None));
        let s = Sound { stop, quitting, thread: Some(thread) };
        // It waits before it tries again.
        std::thread::sleep(RETRY / 4);
        let (tx, ended) = mpsc::channel();
        std::thread::spawn(move || {
            drop(s);
            let _ = tx.send(());
        });
        assert!(ended.recv_timeout(Duration::from_secs(10)).is_ok(), "still waiting for PipeWire");
    }
}
