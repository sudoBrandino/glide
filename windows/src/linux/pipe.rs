//! A PipeWire stream on a thread of its own, for the microphone of either side (docs/PROTOCOL.md §14):
//! mono float samples at 48 kHz.

use super::sources::Watch;
use pipewire as pw;
use pw::spa;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

pub const RATE: u32 = 48_000;
/// How long PipeWire may take to start a stream.
const START: Duration = Duration::from_secs(3);

/// Samples going out are written to the slice; what came in is read from it.
pub type Samples = Box<dyn FnMut(&mut [f32]) + Send>;
/// Ok(whether sound flows), or why the stream is over.
pub type State = Box<dyn FnMut(Result<bool, String>) + Send>;

pub struct Setup {
    pub thread: &'static str,
    /// What the stream is called where people choose one.
    pub title: String,
    pub properties: Vec<(&'static str, String)>,
    /// This computer records from Glide; otherwise Glide records from the microphone that `Watch` chooses.
    pub source: bool,
    /// Record from whatever the desktop has chosen, also from Glide's own.
    #[cfg(test)]
    pub any: bool,
}

pub struct Stream {
    stop: pw::channel::Sender<()>,
    thread: Option<JoinHandle<()>>,
}

impl Stream {
    /// Returns once the stream is there: a source that can be chosen, or a recording that runs. The error
    /// None: nothing answered in time.
    pub fn start(setup: Setup, samples: Samples, state: State) -> Result<Stream, Option<String>> {
        let (stop, stopped) = pw::channel::channel::<()>();
        let (ready, is_ready) = mpsc::channel();
        let thread = std::thread::Builder::new().name(setup.thread.into()).spawn(move || {
            let state = Rc::new(RefCell::new((Some(ready), state)));
            if let Err(e) = run(setup, samples, &state, stopped) {
                let mut s = state.borrow_mut();
                match s.0.take() {
                    Some(r) => drop(r.send(Err(e))),
                    None => (s.1)(Err(e)),
                }
            }
        });
        let s = Stream { stop, thread: Some(thread.map_err(|e| Some(e.to_string()))?) };
        match is_ready.recv_timeout(START) {
            Ok(r) => r.map(|()| s).map_err(Some),
            Err(_) => Err(None),
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

type Watched = Rc<RefCell<(Option<mpsc::Sender<Result<(), String>>>, State)>>;

/// Another microphone may take a moment to be there when one is unplugged.
const RETRY: Duration = Duration::from_millis(500);
const RETRIES: u32 = 5;

/// Until told to stop (Ok), or PipeWire fails.
fn run(setup: Setup, samples: Samples, state: &Watched, stopped: pw::channel::Receiver<()>) -> Result<(), String> {
    let err = |e: pw::Error| format!("PipeWire: {e}");
    pw::init();
    let main = pw::main_loop::MainLoopRc::new(None).map_err(err)?;
    let stop = Rc::new(Cell::new(false));
    let _stopped = stopped.attach(main.loop_(), {
        let (main, stop) = (main.clone(), stop.clone());
        move |()| {
            stop.set(true);
            main.quit()
        }
    });
    let context = pw::context::ContextRc::new(&main, None).map_err(err)?;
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
    #[cfg(test)]
    let chooses = !setup.source && !setup.any;
    #[cfg(not(test))]
    let chooses = !setup.source;
    let watch = if chooses {
        let main = main.clone();
        Some(Watch::new(&core, move || main.quit()).map_err(err)?)
    } else {
        None
    };
    let over = || stop.get() || failed.borrow().is_some();
    while !over() && watch.as_ref().is_some_and(|w| !w.ready()) {
        main.run();
    }
    let (mut tries, samples) = (0, Arc::new(Mutex::new(samples)));
    while !over() {
        let target = watch.as_ref().and_then(|w| w.choice());
        if watch.is_some() && target.is_none() {
            // One that was there may come back.
            tries += 1;
            if state.borrow().0.is_some() || tries > RETRIES {
                return Err("there is no microphone to record from".into());
            }
            let timer = main.loop_().add_timer({
                let main = main.clone();
                move |_| main.quit()
            });
            let _ = timer.update_timer(Some(RETRY), None);
            main.run();
            continue;
        }
        tries = 0;
        let stream = connect(&setup, &core, target.as_deref(), &samples, state, fail.clone())?;
        while !over() && watch.as_ref().is_none_or(|w| w.choice() == target) {
            main.run();
        }
        drop(stream);
        // The microphone it recorded from is gone: that isn't an error if there is another.
        if watch.as_ref().is_some_and(|w| w.choice() != target) {
            failed.borrow_mut().take_if(|e| e.starts_with(STREAM));
        }
    }
    let e = failed.borrow_mut().take();
    e.map_or(Ok(()), Err)
}

/// How errors of the stream begin, not of the connection.
const STREAM: &str = "PipeWire stream";
type Running = (pw::stream::StreamListener<()>, pw::stream::StreamRc);

/// A stream from or to `target`, or wherever the desktop wants it.
fn connect(setup: &Setup, core: &pw::core::CoreRc, target: Option<&str>, samples: &Arc<Mutex<Samples>>, state: &Watched, fail: impl Fn(String) + 'static) -> Result<Running, String> {
    let err = |e: pw::Error| format!("PipeWire: {e}");
    let mut props = pw::properties::PropertiesBox::new();
    for (k, v) in &setup.properties {
        props.insert(*k, v.as_str());
    }
    if let Some(t) = target {
        // This one and no other: not when it goes away, and not because somebody moves the stream.
        for (k, v) in [("target.object", t), ("node.dont-fallback", "true"), ("node.dont-move", "true")] {
            props.insert(k, v);
        }
    }
    let stream = pw::stream::StreamRc::new(core.clone(), &setup.title, props).map_err(err)?;
    let (source, samples) = (setup.source, samples.clone());
    // As much as can be asked for: nothing is allocated while it runs.
    let mut piece = Vec::<f32>::with_capacity(RATE as usize);
    let heard = stream
        .add_local_listener::<()>()
        .state_changed({
            let state = state.clone();
            move |_, (), _, now| {
                use pw::stream::StreamState as S;
                let flows = match now {
                    S::Error(e) => return fail(format!("{STREAM}: {e}")),
                    S::Streaming => true,
                    S::Paused => false,
                    S::Connecting | S::Unconnected => return,
                };
                let mut s = state.borrow_mut();
                if flows || source {
                    if let Some(r) = s.0.take() {
                        let _ = r.send(Ok(()));
                    }
                }
                (s.1)(Ok(flows));
            }
        })
        // On PipeWire's own real-time thread: it uses nothing of this thread's.
        .process(move |stream, ()| {
            // Nobody else has it while the stream runs.
            let Ok(mut samples) = samples.try_lock() else { return };
            const S: usize = size_of::<f32>();
            while let Some(mut buffer) = stream.dequeue_buffer() {
                let asked = buffer.requested() as usize;
                let Some(d) = buffer.datas_mut().first_mut() else { return };
                piece.clear();
                if source {
                    let Some(bytes) = d.data() else { return };
                    piece.resize((bytes.len() / S).min(if asked > 0 { asked } else { RATE as usize / 50 }), 0.0);
                    samples(&mut piece);
                    for (to, s) in bytes.chunks_exact_mut(S).zip(&piece) {
                        to.copy_from_slice(&s.to_le_bytes());
                    }
                    let chunk = d.chunk_mut();
                    (*chunk.offset_mut(), *chunk.stride_mut(), *chunk.size_mut()) = (0, S as i32, (piece.len() * S) as u32);
                    return;
                }
                let (at, len) = (d.chunk().offset() as usize, d.chunk().size() as usize);
                let Some(bytes) = d.data().and_then(|b| b.get(at..at + len)) else { continue };
                piece.extend(bytes.chunks_exact(S).map(|s| f32::from_le_bytes([s[0], s[1], s[2], s[3]])));
                samples(&mut piece);
            }
        })
        .register()
        .map_err(err)?;

    // PipeWire converts from and to whatever the others use.
    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::F32LE);
    info.set_rate(RATE);
    info.set_channels(1);
    let mut position = [0; spa::sys::SPA_AUDIO_MAX_CHANNELS as usize];
    position[0] = spa::sys::SPA_AUDIO_CHANNEL_MONO;
    info.set_position(position);
    let format = spa::pod::Value::Object(spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    });
    let pod = spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &format).map_err(|e| format!("sound format: {e:?}"))?.0.into_inner();
    let mut params = [spa::pod::Pod::from_bytes(&pod).ok_or("sound format")?];
    use pw::stream::StreamFlags;
    let (direction, flags) = if source { (spa::utils::Direction::Output, StreamFlags::empty()) } else { (spa::utils::Direction::Input, StreamFlags::AUTOCONNECT) };
    stream.connect(direction, None, flags | StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS, &mut params).map_err(err)?;
    Ok((heard, stream))
}
