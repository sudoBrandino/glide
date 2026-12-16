//! The reconnect window (USB_REDIRECTION.md §2.5), sans-IO: if the session comes back to the
//! same host (the same host key) within `REATTACH_WINDOW`, the viewer attaches again, without
//! asking, the devices that were attached (and answered) when it dropped. After that, or for
//! another host, the user picks again. The protocol carries nothing across sessions.

use std::time::{Duration, Instant};

pub const REATTACH_WINDOW: Duration = Duration::from_secs(120);

/// Whether a device detached for `reason` may come back without the user picking it again. Not
/// after a protocol error, a local I/O error or an invalid stream (6, 7, 9): whatever caused it
/// would likely happen again, and a compromised Mac mustn't get a device back by provoking one.
pub fn may_reattach(reason: u8) -> bool {
    !matches!(reason, super::proto::USB_PROTOCOL | super::proto::USB_IO | super::proto::USB_BAD_USBIP)
}

/// A device to attach again, by what survives a reconnect (bus ids can change on a replug, so
/// the Windows instance id decides; the bus id is looked up again).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remembered {
    pub instance_id: String,
    pub name: String,
}

#[derive(Debug, Default)]
pub struct Reconnect {
    last: Option<(Vec<u8>, Vec<Remembered>, Instant)>,
}

impl Reconnect {
    /// The session to `host_key` ended with `devices` attached.
    pub fn dropped(&mut self, host_key: &[u8], devices: Vec<Remembered>, now: Instant) {
        self.last = (!devices.is_empty()).then(|| (host_key.to_vec(), devices, now));
    }

    /// A session to `host_key` started: the devices to attach again (once).
    pub fn take_for(&mut self, host_key: &[u8], now: Instant) -> Vec<Remembered> {
        match self.last.take() {
            Some((k, d, at)) if k == host_key && now.saturating_duration_since(at) <= REATTACH_WINDOW => d,
            _ => Vec::new(),
        }
    }

    /// A device was detached for `reason` (`may_reattach`): forget it unless it may come back.
    pub fn detached(&mut self, instance_id: &str, reason: u8) {
        if !may_reattach(reason) {
            self.forget(instance_id);
        }
    }

    /// The user ended the session (Disconnect, Reconnect, Forget, quit): nothing comes back. Only
    /// a session that dropped on its own is remembered.
    pub fn clear(&mut self) {
        self.last = None;
    }

    /// The user detached a device meanwhile, or picked again: forget it.
    pub fn forget(&mut self, instance_id: &str) {
        if let Some((_, d, _)) = &mut self.last {
            d.retain(|r| !r.instance_id.eq_ignore_ascii_case(instance_id));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: &str) -> Remembered {
        Remembered { instance_id: n.into(), name: n.into() }
    }

    #[test]
    fn same_host_within_two_minutes_only_once() {
        let t = Instant::now();
        let mut r = Reconnect::default();
        r.dropped(b"mac", vec![key("a"), key("b")], t);
        assert_eq!(r.take_for(b"other", t), vec![], "another host: and the memory is gone");
        r.dropped(b"mac", vec![key("a"), key("b")], t);
        r.forget("A");
        assert_eq!(r.take_for(b"mac", t + REATTACH_WINDOW), vec![key("b")]);
        assert_eq!(r.take_for(b"mac", t + REATTACH_WINDOW), vec![], "once");
        r.dropped(b"mac", vec![key("a")], t);
        assert_eq!(r.take_for(b"mac", t + REATTACH_WINDOW + Duration::from_millis(1)), vec![]);
        r.dropped(b"mac", vec![], t);
        assert_eq!(r.take_for(b"mac", t), vec![]);
        r.dropped(b"mac", vec![key("a")], t);
        r.clear();
        assert_eq!(r.take_for(b"mac", t), vec![], "the user ended the session");
    }

    #[test]
    fn never_after_reasons_6_7_9() {
        use crate::usb::proto::*;
        let t = Instant::now();
        assert!(may_reattach(USB_DETACHED) && may_reattach(USB_UNAVAILABLE) && may_reattach(USB_UNPLUGGED));
        assert!(!may_reattach(USB_PROTOCOL) && !may_reattach(USB_IO) && !may_reattach(USB_BAD_USBIP));
        let mut r = Reconnect::default();
        r.dropped(b"mac", vec![key("a"), key("b"), key("c")], t);
        r.detached("a", USB_IO);
        r.detached("b", USB_UNPLUGGED);
        assert_eq!(r.take_for(b"mac", t), vec![key("b"), key("c")]);
    }
}
