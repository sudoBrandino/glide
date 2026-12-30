//! Follow the Windows default for one kind of stream. The COM callback never opens a device or
//! waits on the audio thread. That thread checks the flag on its next engine event (also on a
//! timeout while loopback is silent) and looks up the current default, coalescing rapid changes.

use super::{device_id, enumerator};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::{implement, Result, PCWSTR};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::*;

#[derive(Clone, Copy)]
pub(crate) enum Endpoint {
    Output,
    Microphone,
}

impl Endpoint {
    fn role(self) -> (EDataFlow, ERole) {
        match self {
            Self::Output => (eRender, eConsole),
            Self::Microphone => (eCapture, eCommunications),
        }
    }

    pub(super) fn default(self, devices: &IMMDeviceEnumerator) -> Result<IMMDevice> {
        let (flow, role) = self.role();
        unsafe { devices.GetDefaultAudioEndpoint(flow, role) }
    }

    pub(super) fn open(self) -> Result<(IMMDevice, Watch)> {
        let devices = enumerator()?;
        let pending = Arc::new(AtomicBool::new(false));
        let client: IMMNotificationClient = Changes { endpoint: self, pending: pending.clone() }.into();
        // Subscribe before looking up the device so a change during open isn't missed.
        let registered = unsafe { devices.RegisterEndpointNotificationCallback(&client) }.is_ok();
        let mut watch = Watch { devices, client, registered, endpoint: self, pending, checked: Instant::now(), id: String::new() };
        let device = self.default(&watch.devices)?;
        watch.id = device_id(&device)?;
        Ok((device, watch))
    }
}

pub(super) struct Watch {
    devices: IMMDeviceEnumerator,
    client: IMMNotificationClient,
    registered: bool,
    endpoint: Endpoint,
    pending: Arc<AtomicBool>,
    checked: Instant,
    id: String,
}

impl Watch {
    pub(super) fn changed(&mut self) -> Result<bool> {
        // Keep a safety check for missed notifications, more often if registration failed.
        let every = Duration::from_secs(if self.registered { 10 } else { 1 });
        if !self.pending.swap(false, Ordering::Relaxed) && self.checked.elapsed() < every {
            return Ok(false);
        }
        self.checked = Instant::now();
        Ok(device_id(&self.endpoint.default(&self.devices)?)? != self.id)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // The enumerator borrows the callback. Keep it alive through unregistration.
        if self.registered {
            unsafe {
                let _ = self.devices.UnregisterEndpointNotificationCallback(&self.client);
            }
        }
    }
}

#[implement(IMMNotificationClient)]
struct Changes {
    endpoint: Endpoint,
    pending: Arc<AtomicBool>,
}

impl IMMNotificationClient_Impl for Changes_Impl {
    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _: &PCWSTR) -> Result<()> {
        if (flow, role) == self.endpoint.role() {
            self.pending.store(true, Ordering::Relaxed);
        }
        Ok(())
    }

    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> Result<()> {
        Ok(())
    }
    fn OnDeviceAdded(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn OnDeviceRemoved(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_default_for_this_stream_matters_even_when_it_disappears() {
        for endpoint in [Endpoint::Output, Endpoint::Microphone] {
            let pending = Arc::new(AtomicBool::new(false));
            let client: IMMNotificationClient = Changes { endpoint, pending: pending.clone() }.into();
            for flow in [eRender, eCapture] {
                for role in [eConsole, eMultimedia, eCommunications] {
                    // Windows passes a null ID when no device is left.
                    unsafe { client.OnDefaultDeviceChanged(flow, role, PCWSTR::null()).unwrap() };
                    let expected = match endpoint {
                        Endpoint::Output => flow == eRender && role == eConsole,
                        Endpoint::Microphone => flow == eCapture && role == eCommunications,
                    };
                    assert_eq!(pending.swap(false, Ordering::Relaxed), expected);
                }
            }
        }
    }

    #[test]
    #[ignore = "requires a working default Windows output device"]
    fn rechecks_the_current_default_on_notification_and_on_timeout() {
        let _thread = super::super::AudioThread::enter();
        let (_, mut watch) = Endpoint::Output.open().unwrap();
        assert!(watch.registered);
        // A burst that ends where it started does not warrant a reopen. The notification
        // itself can be stale, so always ask Windows which device is current.
        for id in [windows::core::w!("other"), PCWSTR::null()] {
            unsafe { watch.client.OnDefaultDeviceChanged(eRender, eConsole, id).unwrap() };
        }
        assert!(!watch.changed().unwrap());
        // Simulate having opened an older default without changing the PC's settings.
        watch.id = "previous".into();
        assert!(!watch.changed().unwrap(), "no second check for the burst");
        unsafe { watch.client.OnDefaultDeviceChanged(eRender, eConsole, PCWSTR::null()).unwrap() };
        assert!(watch.changed().unwrap());
        watch.checked = Instant::now() - Duration::from_secs(11);
        assert!(watch.changed().unwrap(), "missed notification");
    }
}
