//! The other computer's sound (docs/PROTOCOL.md §3.2): PipeWire plays it out of the jitter buffer both
//! viewers share (`crate::audio`). The stream is open only while the host sends sound, and PipeWire
//! moves it along when another output becomes the default.

use super::keys::Volume;
use crate::audio::player::{Format, Player};
use crate::audio::JitterParams;
use crate::hud::AudioHud;
use crate::net::ClockSync;
use crate::protocol::AudioConfig;
use crate::session_log::{AudioState, AudioTotals};
use crate::util::now_us;
use crate::viewer::session;
use pipewire as pw;
use pw::spa;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const RETRY: Duration = Duration::from_secs(1);
/// How much PipeWire asks for at a time, if the output allows it: 11 ms at 48 kHz. With half of it,
/// a busy computer that gives PipeWire no real-time priority drops pieces.
const PIECE: u32 = 512;

struct Shared {
    player: Player,
    timing: Mutex<Timing>,
}

#[derive(Default)]
struct Timing {
    clock: Option<Arc<Mutex<ClockSync>>>,
    /// From recording there to the loudspeaker here, smoothed (ms).
    delay_ms: Option<f64>,
}

enum Msg {
    /// What to play; None = nothing.
    Play(Option<Format>),
    Quit,
}

/// Plays until dropped.
pub struct Sound {
    shared: Arc<Shared>,
    to: pw::channel::Sender<Msg>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Sound {
    pub fn start(muted: bool) -> std::io::Result<Sound> {
        let shared = Arc::new(Shared { player: Player::new(JitterParams::default(), muted), timing: Mutex::default() });
        let (to, orders) = pw::channel::channel();
        let s = shared.clone();
        let thread = std::thread::Builder::new().name("glide-sound".into()).spawn(move || run(&s, orders))?;
        Ok(Sound { shared, to, thread: Some(thread) })
    }

    /// For the stats overlay.
    pub fn hud(&self) -> AudioHud {
        let Shared { player, timing } = &*self.shared;
        let e2e_ms = timing.lock().unwrap().delay_ms;
        let (muted, streaming) = (player.muted(), player.streaming());
        let jb = player.buffer();
        AudioHud { muted, streaming, e2e_ms, buffer_ms: jb.level_ms(), underruns: jb.gaps().underruns, error: None }
    }

    /// The caller tells the host too, which then stops or starts sending.
    pub fn set_muted(&self, muted: bool) {
        self.shared.player.set_muted(muted);
        if muted {
            let _ = self.to.send(Msg::Play(None));
        }
    }
}

impl session::Sound for Sound {
    fn on_connected(&self, clock: Arc<Mutex<ClockSync>>) {
        self.shared.timing.lock().unwrap().clock = Some(clock);
        self.shared.player.connected();
    }

    /// A new stream, or none (codec 0).
    fn on_config(&self, c: &AudioConfig) {
        let _ = self.to.send(Msg::Play(self.shared.player.on_config(c)));
    }

    fn on_frame(&self, seq: u32, capture_time_us: u64, data: &[u8]) {
        self.shared.player.on_frame(seq, capture_time_us, data, now_us());
    }

    fn codec(&self, rtt_ms: f64) -> Option<u8> {
        self.shared.player.codec(now_us(), rtt_ms)
    }

    fn muted(&self) -> bool {
        self.shared.player.muted()
    }

    fn on_disconnected(&self) {
        self.shared.player.disconnected();
        *self.shared.timing.lock().unwrap() = Timing::default();
        let _ = self.to.send(Msg::Play(None));
    }

    fn log_state(&self) -> (AudioTotals, AudioState) {
        let Shared { player, timing } = &*self.shared;
        let state = match (player.muted(), player.streaming()) {
            (true, _) => AudioState::Muted,
            (_, false) => AudioState::NoStream,
            _ => AudioState::Playing(timing.lock().unwrap().delay_ms),
        };
        let jb = player.buffer();
        (AudioTotals { gaps: jb.gaps(), lost_packets: jb.stats.lost_packets, device_starved: 0 }, state)
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        let _ = self.to.send(Msg::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Shared {
    /// Fills `out`, which plays `ahead_ms` from now.
    fn pull(&self, format: Format, out: &mut [f32], ahead_ms: f64) {
        let recorded = {
            let mut jb = self.player.buffer();
            // The buffer may be in the next format already; this stream is about to end then.
            if (jb.rate(), jb.channels()) != (format.0, format.1 as usize) {
                out.fill(0.0);
                return;
            }
            let recorded = jb.next_play_ts_us();
            jb.pull(out, now_us());
            recorded.filter(|_| jb.is_playing())
        };
        // Not worth waiting for.
        let (Some(at), Ok(mut t)) = (recorded, self.timing.try_lock()) else { return };
        let Some(at) = t.clock.as_ref().and_then(|c| c.try_lock().ok()?.host_to_client_us(at)) else { return };
        let delay = (i128::from(now_us()) - i128::from(at)) as f64 / 1000.0 + ahead_ms;
        if (0.0..2000.0).contains(&delay) {
            t.delay_ms = Some(t.delay_ms.map_or(delay, |v| v + 0.05 * (delay - v)));
        }
    }
}

fn run(shared: &Arc<Shared>, orders: pw::channel::Receiver<Msg>) {
    pw::init();
    let main = match pw::main_loop::MainLoopRc::new(None) {
        Ok(m) => m,
        Err(e) => return crate::viewer_log!("no sound: PipeWire: {e}"),
    };
    let (wanted, quit) = (Rc::new(Cell::new(None::<Format>)), Rc::new(Cell::new(false)));
    let _orders = orders.attach(main.loop_(), {
        let (main, wanted, quit) = (main.clone(), wanted.clone(), quit.clone());
        move |m| {
            match m {
                Msg::Quit => quit.set(true),
                // The same format goes on playing: only the buffer started afresh.
                Msg::Play(f) if f == wanted.get() => return,
                Msg::Play(f) => wanted.set(f),
            }
            main.quit();
        }
    });
    let mut last_error = String::new();
    while !quit.get() {
        let Some(format) = wanted.get() else {
            main.run();
            continue;
        };
        let Err(e) = play(&main, shared, format) else { continue };
        if e != last_error {
            crate::viewer_log!("sound: {e}; trying again");
            last_error = e;
        }
        // Orders are read in between.
        let timer = main.loop_().add_timer({
            let main = main.clone();
            move |_| main.quit()
        });
        let _ = timer.update_timer(Some(RETRY), None);
        main.run();
    }
}

/// Plays until the loop is told to quit (Ok) or PipeWire fails.
fn play(main: &pw::main_loop::MainLoopRc, shared: &Arc<Shared>, format: Format) -> Result<(), String> {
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
    let (rate, channels) = format;
    let props = pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Playback",
        *pw::keys::MEDIA_ROLE => "Game",
        *pw::keys::NODE_LATENCY => format!("{PIECE}/{rate}"),
        *pw::keys::NODE_NAME => "glide",
        *pw::keys::APP_NAME => "Glide",
    };
    let stream = pw::stream::StreamRc::new(core, "Glide", props).map_err(err)?;
    let shared = shared.clone();
    // As much as can be asked for: nothing is allocated while playing.
    let mut samples = Vec::<f32>::with_capacity(rate as usize * channels as usize);
    let _stream = stream
        .add_local_listener::<()>()
        .state_changed(move |_, (), _, state| {
            if let pw::stream::StreamState::Error(e) = state {
                fail(format!("PipeWire: {e}"));
            }
        })
        // On PipeWire's own real-time thread: it uses nothing of this thread's but `shared`.
        .process(move |stream, ()| {
            let ahead_ms = stream.time().map_or(0.0, |t| t.delay() as f64 * t.rate().num as f64 * 1000.0 / t.rate().denom.max(1) as f64);
            let Some(mut buffer) = stream.dequeue_buffer() else { return };
            let asked = buffer.requested() as usize;
            let Some(d) = buffer.datas_mut().first_mut() else { return };
            let frame = channels as usize * size_of::<f32>();
            let Some(bytes) = d.data() else { return };
            let n = (bytes.len() / frame).min(if asked > 0 { asked } else { PIECE as usize });
            samples.clear();
            samples.resize(n * channels as usize, 0.0);
            shared.pull(format, &mut samples, ahead_ms);
            for (to, s) in bytes.chunks_exact_mut(size_of::<f32>()).zip(&samples) {
                to.copy_from_slice(&s.to_le_bytes());
            }
            let chunk = d.chunk_mut();
            (*chunk.offset_mut(), *chunk.stride_mut(), *chunk.size_mut()) = (0, frame as i32, (n * frame) as u32);
        })
        .register()
        .map_err(err)?;

    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::F32LE);
    info.set_rate(rate);
    info.set_channels(channels as u32);
    info.set_position(positions(channels));
    let format = spa::pod::Value::Object(spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    });
    let pod = spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &format).map_err(|e| format!("sound format: {e:?}"))?.0.into_inner();
    let mut params = [spa::pod::Pod::from_bytes(&pod).ok_or("sound format")?];
    use pw::stream::StreamFlags;
    let flags = StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS;
    stream.connect(spa::utils::Direction::Output, None, flags, &mut params).map_err(err)?;
    main.run();
    let e = failed.borrow_mut().take();
    e.map_or(Ok(()), Err)
}

/// Turns this computer's volume, with WirePlumber's own tool, as the desktops' volume keys do.
pub fn change_volume(v: Volume) {
    const OUT: &str = "@DEFAULT_AUDIO_SINK@";
    let args: &[&str] = match v {
        Volume::Up => &["set-volume", "-l", "1.0", OUT, "5%+"],
        Volume::Down => &["set-volume", OUT, "5%-"],
        Volume::Mute => &["set-mute", OUT, "toggle"],
    };
    let run = move || match std::process::Command::new("wpctl").args(args).stdin(std::process::Stdio::null()).output() {
        Ok(o) if o.status.success() => {}
        Ok(o) => crate::viewer_log!("volume: wpctl: {}", String::from_utf8_lossy(&o.stderr).trim()),
        Err(e) => crate::viewer_log!("volume: wpctl: {e}"),
    };
    let _ = std::thread::Builder::new().name("glide-volume".into()).spawn(run);
}

/// Which loudspeaker each channel is for, in the order of WAVE files.
fn positions(channels: u16) -> [u32; spa::sys::SPA_AUDIO_MAX_CHANNELS as usize] {
    use spa::sys::*;
    let mut p = [0; SPA_AUDIO_MAX_CHANNELS as usize];
    let order = [SPA_AUDIO_CHANNEL_FL, SPA_AUDIO_CHANNEL_FR, SPA_AUDIO_CHANNEL_FC, SPA_AUDIO_CHANNEL_LFE, SPA_AUDIO_CHANNEL_RL, SPA_AUDIO_CHANNEL_RR, SPA_AUDIO_CHANNEL_SL, SPA_AUDIO_CHANNEL_SR];
    match channels {
        1 => p[0] = SPA_AUDIO_CHANNEL_MONO,
        n => p[..n.min(8) as usize].copy_from_slice(&order[..n.min(8) as usize]),
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plays_what_arrives_and_silence_in_another_format() {
        let s = Shared { player: Player::new(JitterParams::default(), false), timing: Mutex::default() };
        let c = AudioConfig { codec: 1, sample_rate: 48_000, channels: 2, frame_samples: 480 };
        assert_eq!(s.player.on_config(&c), Some((48_000, 2)));
        let mut now = now_us();
        if now < 60_000 {
            std::thread::sleep(std::time::Duration::from_micros(60_000 - now));
            now = now_us();
        }
        for i in 0..5 {
            // Recorded a while ago: time to play.
            s.player.on_frame(i, i as u64 * 10_000, &crate::audio::codec::encode_s16le(&[0.5; 960]), now - 50_000 + i as u64 * 10_000);
        }
        let mut out = [9.0; 960];
        s.pull((48_000, 2), &mut out, 0.0);
        assert!((out[959] - 0.5).abs() < 0.01, "{}", out[959]);
        s.pull((44_100, 2), &mut out, 0.0);
        assert_eq!(out, [0.0; 960]);
        s.player.set_muted(true);
        out.fill(9.0);
        s.pull((48_000, 2), &mut out, 0.0);
        assert_eq!(out, [0.0; 960]);
    }

    #[test]
    fn loudspeakers() {
        use spa::sys::*;
        assert_eq!(positions(2)[..3], [SPA_AUDIO_CHANNEL_FL, SPA_AUDIO_CHANNEL_FR, 0]);
        assert_eq!(positions(1)[..2], [SPA_AUDIO_CHANNEL_MONO, 0]);
        assert_eq!(positions(8)[7], SPA_AUDIO_CHANNEL_SR);
    }
}
