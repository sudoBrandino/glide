//! Both kinds of Windows capture use the same 48 kHz float packets and performance counter.
//! Only the default output is captured in loopback. The microphone is opened for calls.

use super::endpoint::{Endpoint, Watch};
use super::{device_name, float_format, Event};
use crate::audio::codec::OPUS_RATE;
use crate::util::now_us;
use windows::core::Result;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::CLSCTX_ALL;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::CreateEventW;

/// The buffer Windows keeps for us: this much can be late (100 ns units).
const BUFFER_HNS: i64 = 1_000_000;

pub(crate) struct Capture {
    capture: IAudioCaptureClient,
    client: IAudioClient,
    event: Event,
    watch: Watch,
    pub(crate) name: String,
    channels: u16,
}

impl Capture {
    pub(crate) fn open(endpoint: Endpoint) -> Result<Self> {
        let (device, watch) = endpoint.open()?;
        let name = device_name(&device);
        // SAFETY: valid structures throughout each call. The event outlives both client interfaces.
        unsafe {
            let event = Event(CreateEventW(None, false, false, None)?);
            let (client, channels, extra): (IAudioClient, _, _) = match endpoint {
                Endpoint::Output => (device.Activate(CLSCTX_ALL, None)?, 2, AUDCLNT_STREAMFLAGS_LOOPBACK),
                Endpoint::Microphone => {
                    let client: IAudioClient2 = device.Activate(CLSCTX_ALL, None)?;
                    let call = AudioClientProperties { cbSize: size_of::<AudioClientProperties>() as u32, eCategory: AudioCategory_Communications, ..Default::default() };
                    // Not every driver knows it.
                    let _ = client.SetClientProperties(&call);
                    (client.into(), 1, 0)
                }
            };
            let format = float_format(OPUS_RATE, channels);
            let flags = extra | AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER_HNS, 0, &format.Format, None)?;
            client.SetEventHandle(event.0)?;
            let capture = client.GetService()?;
            client.Start()?;
            Ok(Self { capture, client, event, watch, name, channels })
        }
    }

    /// Until told to stop or the default changes. A silent loopback can go indefinitely without
    /// an event. Check for packets even after a timeout, including errors from an invalidated device.
    pub(crate) fn record(mut self, stopped: impl Fn() -> bool, mut heard: impl FnMut(u64, &[f32])) -> Result<()> {
        let mut samples = Vec::<f32>::new();
        while !stopped() {
            self.event.wait()?;
            if stopped() || self.watch.changed()? {
                break;
            }
            // SAFETY: GetBuffer gives us interleaved floats in the requested format until
            // ReleaseBuffer. Give it back before doing anything that could wait on another thread.
            unsafe {
                while !stopped() && self.capture.GetNextPacketSize()? > 0 {
                    let (mut data, mut frames, mut flags, mut position) = (std::ptr::null_mut(), 0u32, 0u32, 0u64);
                    self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut position))?;
                    if frames == 0 {
                        break; // AUDCLNT_S_BUFFER_EMPTY
                    }
                    let n = frames as usize * self.channels as usize;
                    samples.clear();
                    if data.is_null() || flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                        samples.resize(n, 0.0);
                    } else {
                        samples.extend_from_slice(std::slice::from_raw_parts(data.cast::<f32>(), n));
                    }
                    self.capture.ReleaseBuffer(frames)?;
                    let position = (flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 == 0).then_some(position);
                    heard(captured_at(now_us(), performance_time(), position, frames), &samples);
                }
            }
        }
        Ok(())
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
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
    now.saturating_sub(ago.unwrap_or(frames as u64 * 1_000_000 / OPUS_RATE as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_times_are_on_the_sessions_clock() {
        assert_eq!(captured_at(5_000_000, 900_000_000, Some(899_880_000), 480), 4_988_000);
        for nonsense in [None, Some(900_000_001), Some(0)] {
            assert_eq!(captured_at(5_000_000, 900_000_000, nonsense, 480), 4_990_000);
        }
        assert_eq!(captured_at(3, 0, None, 480), 0);
    }
}
