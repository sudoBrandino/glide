//! Audio output (docs/PROTOCOL.md §3.2): WASAPI shared-mode, event-driven render of the
//! jitter buffer in `crate::audio`, on a dedicated MMCSS ("Pro Audio") thread.
//!
//! - The stream format is the wire format (48 kHz stereo float); `AUTOCONVERTPCM` lets Windows
//!   resample/remix to whatever the device's mix format is.
//! - Shared-mode device buffer (Windows gives ~22 ms at a 10 ms engine period), refilled on every
//!   engine event but only up to `GLIDE_AUDIO_FILL_MS` (default 16 ms) of queued audio: the
//!   engine needs one period per pass, so this keeps ~6 ms of slack for thread wake-up lateness
//!   while not parking an extra ~6 ms of latency in the device. `GLIDE_AUDIO_LOWLAT=1` tries
//!   IAudioClient3 at the engine's minimum period.
//! - Windows notifies us of a default device change. A switch, a device error or a stalled
//!   engine reopens on the current default.
//! - The device is only open while the host is sending audio and the viewer isn't muted.

mod capture;
mod endpoint;
pub(crate) use capture::Capture;
pub(crate) use endpoint::Endpoint;
use endpoint::Watch;

use crate::audio::player::Player;
use crate::audio::{fill_cap_frames, speaker_mask, JitterParams};
use crate::net::ClockSync;
use crate::protocol::{AudioConfig, AUDIO_CODEC_PCM_S16};
use crate::session_log::{AudioState, AudioTotals};
use crate::util::{json_opt, json_str, now_us, percentile};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use windows::core::{w, Interface, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, E_UNEXPECTED, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc};
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::{AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW, WaitForSingleObject};

const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

/// What the title bar shows and `--audio-selftest` reports.
#[derive(Default, Clone)]
pub struct AudioStatus {
    pub device: Option<String>,
    pub error: Option<String>,
    /// Estimated host-capture → speaker latency (needs ping clock sync).
    pub e2e_ms: Option<f64>,
    /// Audio queued in the device buffer (+ the engine's reported stream latency).
    pub device_ms: f64,
    pub jitter_ms: f64,
    pub target_ms: f64,
    pub underruns: u64,
    pub lost: u64,
    pub trims: u64,
    pub resampling: bool,
    pub opens: u64,
    /// Engine events where the device buffer had already run dry (audible glitch).
    pub device_starved: u64,
}

#[derive(Default)]
struct RunStats {
    events: u64,
    event_gaps_ms: Vec<f64>,
    padding_ms: Vec<f64>,
}

struct Control {
    /// Some((rate, channels)) while the host is sending sound.
    format: Option<(u32, u16)>,
    generation: u64,
    muted: bool,
    quit: bool,
}

impl Control {
    fn active(&self) -> Option<(u32, u16)> {
        if self.muted { None } else { self.format }
    }
}

struct Inner {
    player: Player,
    control: Mutex<Control>,
    wake: Condvar,
    clock: Mutex<Option<Arc<Mutex<ClockSync>>>>,
    status: Mutex<AudioStatus>,
    /// Populated only in `--audio-selftest` mode so production sessions do zero stats locking/allocation.
    run_stats: Option<Mutex<RunStats>>,
    buffer_ms: f64,
    fill_ms: f64,
    params: JitterParams,
}

/// Handle shared by the UI / network threads. Cheap to clone.
#[derive(Clone)]
pub struct Audio {
    inner: Arc<Inner>,
}

impl Audio {
    /// Spawns the audio thread (idle until an AudioConfig arrives).
    pub fn start() -> Audio {
        Self::start_with_stats(false)
    }

    fn start_with_stats(collect_stats: bool) -> Audio {
        let buffer_ms = std::env::var("GLIDE_AUDIO_BUFFER_MS").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(20.0).clamp(3.0, 200.0);
        let fill_ms = std::env::var("GLIDE_AUDIO_FILL_MS").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(16.0).clamp(2.0, 500.0);
        let mut params = JitterParams::default();
        if let Some(t) = std::env::var("GLIDE_AUDIO_TARGET_MS").ok().and_then(|v| v.parse::<f64>().ok()) {
            params.min_delay_ms = t.clamp(5.0, 400.0);
        }
        let inner = Arc::new(Inner {
            player: Player::new(params, false),
            control: Mutex::new(Control { format: None, generation: 0, muted: false, quit: false }),
            wake: Condvar::new(),
            clock: Mutex::new(None),
            status: Mutex::new(AudioStatus::default()),
            run_stats: collect_stats.then(|| Mutex::new(RunStats::default())),
            buffer_ms,
            fill_ms,
            params,
        });
        let i = inner.clone();
        if let Err(e) = std::thread::Builder::new().name("glide-audio".into()).spawn(move || audio_thread(i)) {
            crate::viewer_log!("audio: cannot start the audio thread ({e}); audio unavailable");
            inner.status.lock().unwrap().error = Some(format!("unavailable ({e})"));
        }
        Audio { inner }
    }

    pub fn on_connected(&self, clock: Arc<Mutex<ClockSync>>) {
        *self.inner.clock.lock().unwrap() = Some(clock);
        self.inner.player.connected();
    }

    pub fn on_disconnected(&self) {
        *self.inner.clock.lock().unwrap() = None;
        self.inner.player.disconnected();
        let mut ctl = self.inner.control.lock().unwrap();
        ctl.format = None;
        ctl.generation = ctl.generation.wrapping_add(1);
        self.inner.wake.notify_all();
    }

    /// AudioConfig: a new stream, or codec 0 = no audio from this host.
    pub fn on_config(&self, c: &AudioConfig) {
        // (The device may still be in the old format for a moment; `render_loop` looks.)
        let mut ctl = self.inner.control.lock().unwrap();
        ctl.format = self.inner.player.on_config(c);
        ctl.generation = ctl.generation.wrapping_add(1);
        self.inner.wake.notify_all();
    }

    pub fn on_frame(&self, seq: u32, capture_time_us: u64, data: &[u8]) {
        self.inner.player.on_frame(seq, capture_time_us, data, now_us());
    }

    pub fn muted(&self) -> bool {
        self.inner.control.lock().unwrap().muted
    }

    /// Returns the new muted state. The caller tells the host (AudioEnable).
    pub fn set_muted(&self, m: bool) -> bool {
        let mut ctl = self.inner.control.lock().unwrap();
        self.inner.player.set_muted(m);
        ctl.muted = m;
        // Unmuting needs the host's next AudioConfig before there is anything to play.
        ctl.format = None;
        ctl.generation = ctl.generation.wrapping_add(1);
        self.inner.wake.notify_all();
        m
    }

    pub fn status(&self) -> AudioStatus {
        self.inner.status.lock().unwrap().clone()
    }

    /// Running totals and state for the session log.
    pub fn log_state(&self) -> (AudioTotals, AudioState) {
        let (gaps, lost_packets) = {
            let jb = self.inner.player.buffer();
            (jb.gaps(), jb.stats.lost_packets)
        };
        let (muted, stream) = {
            let ctl = self.inner.control.lock().unwrap();
            (ctl.muted, ctl.format.is_some())
        };
        let st = self.inner.status.lock().unwrap();
        let state = match (muted, &st.error, stream) {
            (true, _, _) => AudioState::Muted,
            (_, _, false) => AudioState::NoStream,
            (_, Some(_), _) => AudioState::Error,
            _ => AudioState::Playing(st.e2e_ms),
        };
        (AudioTotals { gaps, lost_packets, device_starved: st.device_starved }, state)
    }

    /// Short title-bar text, e.g. "audio 58 ms", "audio muted", or "" when there is no stream.
    pub fn status_text(&self) -> String {
        {
            let ctl = self.inner.control.lock().unwrap();
            if ctl.muted {
                return "audio muted".into();
            }
            if ctl.format.is_none() {
                return String::new();
            }
        }
        let s = self.status();
        if let Some(e) = &s.error {
            return format!("audio error: {e}");
        }
        let mut t = match s.e2e_ms {
            Some(ms) => format!("audio {ms:.0} ms"),
            None => format!("audio buf {:.0}+{:.0} ms", s.jitter_ms, s.device_ms),
        };
        if s.underruns > 0 {
            t.push_str(&format!(" ({} underruns)", s.underruns));
        }
        t
    }

    pub fn shutdown(&self) {
        let mut ctl = self.inner.control.lock().unwrap();
        ctl.quit = true;
        self.inner.wake.notify_all();
    }
}

impl crate::viewer::session::Sound for Audio {
    fn on_connected(&self, clock: Arc<Mutex<ClockSync>>) {
        Audio::on_connected(self, clock);
    }
    fn on_config(&self, c: &AudioConfig) {
        Audio::on_config(self, c);
    }
    fn on_frame(&self, seq: u32, capture_time_us: u64, data: &[u8]) {
        Audio::on_frame(self, seq, capture_time_us, data);
    }
    fn codec(&self, rtt_ms: f64) -> Option<u8> {
        self.inner.player.codec(now_us(), rtt_ms)
    }
    fn on_disconnected(&self) {
        Audio::on_disconnected(self);
    }
    fn muted(&self) -> bool {
        Audio::muted(self)
    }
    fn log_state(&self) -> (AudioTotals, AudioState) {
        Audio::log_state(self)
    }
}

// ------------------------------------------------------------------ device

/// COM and scheduling for a dedicated capture or render thread. The handle keeps this guard
/// on its own thread, where both registrations must be undone after releasing the clients.
pub(crate) struct AudioThread {
    com: bool,
    mmcss: Option<HANDLE>,
}

impl AudioThread {
    pub(crate) fn enter() -> Self {
        let mut task = 0;
        unsafe {
            let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
            let mmcss = AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task).ok();
            Self { com, mmcss }
        }
    }
}

impl Drop for AudioThread {
    fn drop(&mut self) {
        unsafe {
            if let Some(h) = self.mmcss {
                let _ = AvRevertMmThreadCharacteristics(h);
            }
            if self.com {
                CoUninitialize();
            }
        }
    }
}

fn pwstr_to_string(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    let s = unsafe { p.to_string() }.unwrap_or_default();
    unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
    s
}

fn enumerator() -> windows::core::Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

fn device_id(d: &IMMDevice) -> windows::core::Result<String> {
    unsafe { d.GetId() }.map(pwstr_to_string)
}

fn device_name(d: &IMMDevice) -> String {
    unsafe {
        let Ok(store) = d.OpenPropertyStore(STGM_READ) else { return "?".into() };
        let Ok(mut pv) = store.GetValue(&PKEY_Device_FriendlyName) else { return "?".into() };
        let s = PropVariantToStringAlloc(&pv).map(pwstr_to_string).unwrap_or_else(|_| "?".into());
        let _ = PropVariantClear(&mut pv);
        s
    }
}

fn float_format(rate: u32, ch: u16) -> WAVEFORMATEXTENSIBLE {
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE,
            nChannels: ch,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * ch as u32 * 4,
            nBlockAlign: ch * 4,
            wBitsPerSample: 32,
            cbSize: 22,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: 32 },
        dwChannelMask: speaker_mask(ch),
        SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
    }
}

/// An event handle, closed on drop (also when `Device::open` fails partway).
pub(crate) struct Event(pub(crate) HANDLE);

impl Event {
    fn wait(&self) -> windows::core::Result<bool> {
        match unsafe { WaitForSingleObject(self.0, 100) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(windows::core::Error::from_thread()),
        }
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct Device {
    render: IAudioRenderClient,
    client: IAudioClient,
    event: Event,
    watch: Watch,
    name: String,
    buffer_frames: u32,
    rate: u32,
    channels: u16,
    latency_ms: f64,
    default_period_ms: f64,
    min_period_ms: f64,
    /// The period this stream actually runs at (the low-latency one if that stream opened).
    period_ms: f64,
}

impl Drop for Device {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

impl Device {
    fn open(rate: u32, ch: u16, buffer_ms: f64) -> windows::core::Result<Device> {
        let (dev, watch) = Endpoint::Output.open()?;
        unsafe {
            let event = Event(CreateEventW(None, false, false, None)?);
            let fmt = float_format(rate, ch);
            // Opt-in (GLIDE_AUDIO_LOWLAT=1): IAudioClient3 at the engine's minimum period (e.g. 3 ms
            // instead of 10 ms). Only works when our format is the device mix format (no
            // AUTOCONVERTPCM); otherwise fall back to the normal shared-mode stream.
            let mut low = None;
            if std::env::var("GLIDE_AUDIO_LOWLAT").as_deref() == Ok("1") {
                // Any failure here (activation included) falls back to the standard stream.
                let r = dev.Activate::<IAudioClient3>(CLSCTX_ALL, None).and_then(|c3| {
                    let (mut def, mut fund, mut min, mut max) = (0u32, 0u32, 0u32, 0u32);
                    c3.GetSharedModeEnginePeriod(&fmt.Format, &mut def, &mut fund, &mut min, &mut max)?;
                    c3.InitializeSharedAudioStream(AUDCLNT_STREAMFLAGS_EVENTCALLBACK, min, &fmt.Format, None)?;
                    Ok((c3.cast::<IAudioClient>()?, min, def, fund))
                });
                match r {
                    Ok((c, min, def, fund)) => {
                        crate::viewer_log!("audio: low-latency shared stream, period {min} frames (default {def}, fundamental {fund})");
                        low = Some((c, min as f64 * 1000.0 / rate.max(1) as f64));
                    }
                    Err(e) => crate::viewer_log!("audio: low-latency stream unavailable ({e}); using the standard shared stream"),
                }
            }
            let low_period_ms = low.as_ref().map(|l| l.1);
            let client = match low {
                Some((c, _)) => c,
                None => {
                    let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
                    let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
                    let hns = (buffer_ms * 10_000.0) as i64;
                    client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, hns, 0, &fmt.Format, None)?;
                    client
                }
            };
            client.SetEventHandle(event.0)?;
            let buffer_frames = client.GetBufferSize()?;
            if buffer_frames == 0 {
                return Err(windows::core::Error::new(E_UNEXPECTED, "WASAPI returned a zero-frame buffer"));
            }
            let render: IAudioRenderClient = client.GetService()?;
            let (mut def, mut min) = (0i64, 0i64);
            let _ = client.GetDevicePeriod(Some(&mut def), Some(&mut min));
            let latency_ms = client.GetStreamLatency().unwrap_or(0) as f64 / 10_000.0;
            Ok(Device {
                client,
                render,
                event,
                watch,
                name: device_name(&dev),
                buffer_frames,
                rate,
                channels: ch,
                latency_ms,
                default_period_ms: def as f64 / 10_000.0,
                min_period_ms: min as f64 / 10_000.0,
                period_ms: low_period_ms.unwrap_or(def as f64 / 10_000.0),
            })
        }
    }

    fn buffer_ms(&self) -> f64 {
        self.buffer_frames as f64 * 1000.0 / self.rate as f64
    }
}

enum Stop {
    Inactive,
    FormatChanged,
    DeviceChanged,
    Error(String),
}

/// Event loop: refill the device buffer from the jitter buffer on every engine event.
fn render_loop(inner: &Inner, dev: &mut Device, gen: u64) -> Stop {
    let ch = dev.channels as usize;
    let mut buf: Vec<f32> = Vec::with_capacity(dev.buffer_frames as usize * ch);
    // Fill cap: GLIDE_AUDIO_FILL_MS, at least one (actual) engine period + 1 ms, at most the whole
    // buffer, and below the longest delay.
    let fill_cap = fill_cap_frames(inner.fill_ms, dev.period_ms, &inner.params, dev.rate, dev.buffer_frames);
    // Start from the steady-state fill level of silence; the loop tops it up on each event.
    let pre = fill_cap;
    let prefill = unsafe { dev.render.GetBuffer(pre).and_then(|_| dev.render.ReleaseBuffer(pre, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) };
    if let Err(err) = prefill {
        return Stop::Error(format!("prefill: {err}"));
    }
    if let Err(err) = unsafe { dev.client.Start() } {
        return Stop::Error(format!("Start: {err}"));
    }
    let mut last_wake = Instant::now();
    let mut last_event: Option<u64> = None;
    let mut e2e_ema: Option<f64> = None;
    let mut started = false;
    // Published to `status` with try_lock (the UI reads it), so keep what didn't make it yet.
    let mut starved_unpublished = 0u64;
    loop {
        let woke = match dev.event.wait() {
            Ok(woke) => woke,
            Err(err) => return Stop::Error(format!("waiting for output: {err}")),
        };
        {
            let ctl = inner.control.lock().unwrap();
            if ctl.quit || ctl.active().is_none() {
                return Stop::Inactive;
            }
            if ctl.generation != gen && ctl.active() != Some((dev.rate, dev.channels)) {
                return Stop::FormatChanged;
            }
        }
        if woke {
            last_wake = Instant::now();
            if let Some(rs_mu) = &inner.run_stats {
                let now = now_us();
                let mut rs = rs_mu.lock().unwrap();
                rs.events += 1;
                if let Some(l) = last_event {
                    if rs.event_gaps_ms.len() < 100_000 {
                        rs.event_gaps_ms.push((now - l) as f64 / 1000.0);
                    }
                }
                last_event = Some(now);
            }
        } else if last_wake.elapsed() >= Duration::from_millis(500) {
            // Unlike silent loopback, a running render stream must keep requesting samples.
            return Stop::Error("output device stopped requesting audio".into());
        }
        let padding = match unsafe { dev.client.GetCurrentPadding() } {
            Ok(p) => p,
            Err(err) => return Stop::Error(format!("GetCurrentPadding: {err}")),
        };
        if woke && started && padding == 0 {
            starved_unpublished += 1;
        }
        started = true;
        let avail = fill_cap.saturating_sub(padding) as usize;
        if avail > 0 {
            buf.clear();
            buf.resize(avail * ch, 0.0); // within the capacity reserved above: no allocation
            let (playing, ts, level, target, underruns, lost, trims, resampling) = {
                let mut jb = inner.player.buffer();
                // on_config has just put the buffer in a new format: never pull with the wrong
                // channel count.
                if jb.rate() != dev.rate || jb.channels() != ch {
                    return Stop::FormatChanged;
                }
                let ts = jb.next_play_ts_us();
                jb.pull(&mut buf, now_us());
                (jb.is_playing(), ts, jb.level_ms(), jb.target_ms(), jb.stats.underruns, jb.stats.lost_packets, jb.stats.trims, jb.ratio() != 1.0)
            };
            let queued_ms = padding as f64 * 1000.0 / dev.rate as f64;
            unsafe {
                let p = match dev.render.GetBuffer(avail as u32) {
                    Ok(p) => p,
                    Err(err) => return Stop::Error(format!("GetBuffer: {err}")),
                };
                if p.is_null() {
                    let _ = dev.render.ReleaseBuffer(0, 0);
                    return Stop::Error("GetBuffer returned a null audio buffer".into());
                }
                std::ptr::copy_nonoverlapping(buf.as_ptr().cast::<u8>(), p, size_of_val(buf.as_slice()));
                if let Err(err) = dev.render.ReleaseBuffer(avail as u32, 0) {
                    return Stop::Error(format!("ReleaseBuffer: {err}"));
                }
            }
            // Bookkeeping after the device has its audio.
            if let Some(rs_mu) = &inner.run_stats {
                let mut rs = rs_mu.lock().unwrap();
                if rs.padding_ms.len() < 100_000 {
                    rs.padding_ms.push(queued_ms);
                }
            }
            // Capture → speaker estimate for the first frame just pulled: it plays after the
            // `padding` frames already queued plus the engine's stream latency. Skipped this
            // period if the clock is busy.
            if let (true, Some(ts)) = (playing, ts) {
                let host_to_client = inner.clock.try_lock().ok().and_then(|c| c.as_ref().and_then(|c| c.try_lock().ok().and_then(|c| c.host_to_client_us(ts))));
                if let Some(cap) = host_to_client {
                    let e2e = (i128::from(now_us()) - i128::from(cap)) as f64 / 1000.0 + queued_ms + dev.latency_ms;
                    if (0.0..2000.0).contains(&e2e) {
                        e2e_ema = Some(e2e_ema.map_or(e2e, |v| v + 0.05 * (e2e - v)));
                    }
                }
            }
            if let Ok(mut st) = inner.status.try_lock() {
                st.jitter_ms = level;
                st.target_ms = target;
                st.underruns = underruns;
                st.lost = lost;
                st.trims = trims;
                st.resampling = resampling;
                st.device_ms = queued_ms + dev.latency_ms;
                st.e2e_ms = e2e_ema;
                st.device_starved += std::mem::take(&mut starved_unpublished);
            }
        }
        // Do the COM lookup after refilling, when the engine has a full period queued.
        match dev.watch.changed() {
            Ok(true) => return Stop::DeviceChanged,
            Ok(false) => {}
            Err(err) => return Stop::Error(format!("default device: {err}")),
        }
    }
}

fn sleep_while(inner: &Inner, d: Duration, gen: u64) {
    let end = Instant::now() + d;
    let mut ctl = inner.control.lock().unwrap();
    while !ctl.quit && ctl.generation == gen && ctl.active().is_some() {
        let Some(rem) = end.checked_duration_since(Instant::now()) else { break };
        let (guard, res) = inner.wake.wait_timeout(ctl, rem).unwrap();
        ctl = guard;
        if res.timed_out() {
            break;
        }
    }
}

fn audio_thread(inner: Arc<Inner>) {
    let _thread = AudioThread::enter();
    loop {
        let next = {
            let mut ctl = inner.control.lock().unwrap();
            loop {
                if ctl.quit {
                    break None;
                }
                if let Some((rate, ch)) = ctl.active() {
                    break Some((rate, ch, ctl.generation));
                }
                ctl = inner.wake.wait(ctl).unwrap();
            }
        };
        let Some((rate, ch, gen)) = next else { break };
        let mut dev = match Device::open(rate, ch, inner.buffer_ms) {
            Ok(d) => d,
            Err(err) => {
                let msg = format!("cannot open output device: {err}");
                let mut st = inner.status.lock().unwrap();
                if st.error.as_deref() != Some(&msg) {
                    crate::viewer_log!("audio: {msg}");
                }
                st.error = Some(msg);
                drop(st);
                sleep_while(&inner, Duration::from_secs(1), gen);
                continue;
            }
        };
        crate::viewer_log!(
            "audio: playing on '{}' ({} Hz {} ch float, buffer {} frames = {:.1} ms, period {:.1}/{:.1} ms, stream latency {:.1} ms)",
            dev.name,
            dev.rate,
            dev.channels,
            dev.buffer_frames,
            dev.buffer_ms(),
            dev.default_period_ms,
            dev.min_period_ms,
            dev.latency_ms
        );
        {
            let mut st = inner.status.lock().unwrap();
            st.device = Some(dev.name.clone());
            st.error = None;
            st.opens += 1;
        }
        let why = render_loop(&inner, &mut dev, gen);
        drop(dev);
        {
            let mut st = inner.status.lock().unwrap();
            st.device = None;
            st.device_ms = 0.0;
            st.e2e_ms = None;
        }
        inner.player.buffer().device_stopped();
        match why {
            Stop::Inactive => {}
            Stop::FormatChanged => crate::viewer_log!("audio: stream format changed; reopening"),
            Stop::DeviceChanged => crate::viewer_log!("audio: default output device changed; switching"),
            Stop::Error(msg) => {
                crate::viewer_log!("audio: {msg}; reopening");
                inner.status.lock().unwrap().error = Some(msg);
                sleep_while(&inner, Duration::from_millis(200), gen);
            }
        }
    }
}

// ------------------------------------------------------------------ headless self-test

/// `--audio-selftest [SECONDS]`: enumerate output devices, open the default one exactly as the
/// viewer does, and run the real render path for a few seconds fed with **digital silence**
/// (all-zero PCM through the jitter buffer) — nothing audible. Prints one JSON object.
pub fn selftest_json(seconds: f64) -> String {
    let mut errors: Vec<String> = Vec::new();
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let mut devices = Vec::new();
    let mut default_json = "null".to_string();
    let mut mix_json = "null".to_string();
    match enumerator() {
        Err(e) => errors.push(format!("enumerator: {e}")),
        Ok(e) => unsafe {
            if let Ok(col) = e.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) {
                for i in 0..col.GetCount().unwrap_or(0) {
                    if let Ok(d) = col.Item(i) {
                        devices.push(json_str(&device_name(&d)));
                    }
                }
            }
            match Endpoint::Output.default(&e) {
                Err(err) => errors.push(format!("default render device: {err}")),
                Ok(d) => {
                    default_json = format!("{{\"name\":{},\"id\":{}}}", json_str(&device_name(&d)), json_str(&device_id(&d).unwrap_or_default()));
                    match d.Activate::<IAudioClient>(CLSCTX_ALL, None).and_then(|c| c.GetMixFormat()) {
                        Ok(p) => {
                            let f = *p;
                            let (rate, ch, bits, tag) = (f.nSamplesPerSec, f.nChannels, f.wBitsPerSample, f.wFormatTag);
                            mix_json = format!("{{\"rate\":{rate},\"channels\":{ch},\"bits\":{bits},\"tag\":{tag}}}");
                            CoTaskMemFree(Some(p as *const _));
                        }
                        Err(err) => errors.push(format!("mix format: {err}")),
                    }
                }
            }
        },
    }

    if com.is_ok() {
        unsafe { CoUninitialize() };
    }

    // Real path: Audio handle + thread, fed zeros at 10 ms cadence like the network would.
    let audio = Audio::start_with_stats(true);
    audio.on_config(&AudioConfig { codec: AUDIO_CODEC_PCM_S16, sample_rate: 48_000, channels: 2, frame_samples: 480 });
    let silence = vec![0u8; 480 * 2 * 2];
    let t0 = Instant::now();
    let mut seq = 0u32;
    while t0.elapsed().as_secs_f64() < seconds {
        audio.on_frame(seq, seq as u64 * 10_000, &silence);
        seq += 1;
        let next = Duration::from_millis(10 * seq as u64);
        if let Some(d) = next.checked_sub(t0.elapsed()) {
            std::thread::sleep(d);
        }
    }
    let st = audio.status();
    let (frames_out, level) = {
        let jb = audio.inner.player.buffer();
        (jb.stats.frames_out, jb.level_ms())
    };
    let rs = std::mem::take(&mut *audio.inner.run_stats.as_ref().unwrap().lock().unwrap());
    audio.shutdown();
    std::thread::sleep(Duration::from_millis(150));
    if let Some(e) = &st.error {
        errors.push(e.clone());
    }
    let gaps = &rs.event_gaps_ms;
    let pad = &rs.padding_ms;
    format!(
        "{{\"devices\":[{}],\"default_device\":{},\"mix_format\":{},\"opened\":{},\"seconds\":{seconds},\"events\":{},\"event_gap_ms\":{{\"p50\":{},\"p99\":{},\"max\":{}}},\"device_queue_ms\":{{\"min\":{},\"p50\":{},\"max\":{}}},\"device_ms_with_latency\":{},\"fill_ms\":{},\"device_starved\":{},\"jitter_level_ms\":{},\"target_ms\":{},\"frames_played\":{},\"underruns\":{},\"errors\":[{}]}}",
        devices.join(","),
        default_json,
        mix_json,
        st.opens,
        rs.events,
        json_opt(percentile(gaps, 50.0)),
        json_opt(percentile(gaps, 99.0)),
        json_opt(gaps.iter().cloned().fold(None, |m: Option<f64>, v| Some(m.map_or(v, |m| m.max(v))))),
        json_opt(pad.iter().cloned().fold(None, |m: Option<f64>, v| Some(m.map_or(v, |m| m.min(v))))),
        json_opt(percentile(pad, 50.0)),
        json_opt(pad.iter().cloned().fold(None, |m: Option<f64>, v| Some(m.map_or(v, |m| m.max(v))))),
        json_opt(Some(st.device_ms)),
        json_opt(Some(audio.inner.fill_ms)),
        st.device_starved,
        json_opt(Some(level)),
        json_opt(Some(st.target_ms)),
        frames_out,
        st.underruns,
        errors.iter().map(|e| json_str(e)).collect::<Vec<_>>().join(",")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Exercise the real output and loopback paths together. Only count frames, never save sound.
    #[test]
    #[ignore = "requires a working default Windows output device"]
    fn plays_and_captures() {
        let _thread = AudioThread::enter();
        let capture = Capture::open(Endpoint::Output).unwrap();
        let mut frames = 0;
        let render = std::thread::spawn(|| selftest_json(2.0));
        capture.record(|| render.is_finished(), |_, samples| frames += samples.len() / 2).unwrap();
        let report = render.join().unwrap();
        let report: serde_json::Value = serde_json::from_str(&report).unwrap();
        assert_eq!(report["errors"], serde_json::json!([]));
        let played = report["frames_played"].as_u64().unwrap();
        eprintln!("played {played} frames, captured {frames}, {} render events, {} starved", report["events"], report["device_starved"]);
        assert!(played > 0 && frames > 0);
    }
}
