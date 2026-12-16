//! What the host's `UsbCaps` means (PROTOCOL.md §8.1), and when the viewer negotiates at all.
//!
//! - `caps_effect`: which attached devices a repeated `UsbCaps` detaches. The host applies it and
//!   sends a `UsbDetach` for each; the viewer doesn't detach on its own, but uses it to know which
//!   devices are about to go (and the vectors keep the three implementations in step).
//! - `viewer_caps`: ClientHello bit 18, only with config `usb_redirection` on and outside Glide
//!   Cloud sessions (USB_REDIRECTION.md §4.5: a grant's `usb` permission comes with the
//!   `session.usb` audit events, phase U3; until then a managed session allows nothing).

use std::collections::BTreeMap;

use super::proto::*;
use crate::cloud::Permissions;
use crate::protocol::CAP_USB;

/// A `UsbCaps` offer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Offer {
    pub speeds: u32,
    pub max_devices: u8,
    pub categories: u32,
}

impl Offer {
    /// The offer withdraws the feature (§8.1 step 3): `speeds` or `max_devices` 0.
    pub fn withdrawn(&self) -> bool {
        self.speeds == 0 || self.max_devices == 0
    }

    /// Devices the viewer may have attached at once under this offer.
    pub fn max(&self) -> usize {
        if self.withdrawn() {
            0
        } else {
            usize::from(self.max_devices).min(USB_MAX_DEVICES)
        }
    }

    /// The host presents a device of this USB/IP speed.
    pub fn speed_ok(&self, speed: u8) -> bool {
        !self.withdrawn() && self.speeds & speed_bit(speed) != 0
    }
}

/// One attached device as `caps_effect` sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attached {
    pub device: u32,
    pub speed: u8,
    /// The categories of its interfaces (`USB_CAT_*` bits).
    pub categories: u32,
}

/// What a repeated `UsbCaps` does: device id → detach reason, for the devices the host detaches.
/// `attached` in attach order. Either field 0 withdraws everything (reason 1); a device whose speed
/// left `speeds` goes with reason 1, one with a category no longer offered with reason 2, and past
/// a smaller `max_devices` the most recently attached go with reason 5.
/// Same rule as `usb_caps_effect` in `tools/mock_host.py` (docs/usb-vectors.json "caps").
pub fn caps_effect(new: Offer, attached: &[Attached]) -> BTreeMap<u32, u8> {
    let mut out = BTreeMap::new();
    if new.withdrawn() {
        for a in attached {
            out.insert(a.device, USB_NOT_ENABLED);
        }
        return out;
    }
    let mut kept = Vec::new();
    for a in attached {
        if new.speeds & speed_bit(a.speed) == 0 {
            out.insert(a.device, USB_NOT_ENABLED);
        } else if a.categories & !new.categories != 0 {
            out.insert(a.device, USB_NOT_ALLOWED);
        } else {
            kept.push(a.device);
        }
    }
    for &d in kept.iter().skip(new.max()) {
        out.insert(d, USB_TOO_MANY);
    }
    out
}

/// May this session use USB redirection at all? `setting`: config `usb_redirection`. `perms`:
/// None for a LAN session; any Glide Cloud session allows nothing yet (§8.6: a missing `usb`
/// object allows nothing, and the grant field arrives with the audit events).
pub fn usable(setting: bool, perms: Option<&Permissions>) -> bool {
    setting && perms.is_none()
}

/// The viewer's ClientHello caps with bit 18 set only when the session may use it.
pub fn viewer_caps(caps: u32, setting: bool, perms: Option<&Permissions>) -> u32 {
    if usable(setting, perms) {
        caps | CAP_USB
    } else {
        caps & !CAP_USB
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// docs/usb-vectors.json "caps".
    #[test]
    fn caps_vectors() {
        let v = super::super::proto::tests::vectors();
        let cases = v["caps"].as_array().unwrap();
        assert!(cases.len() >= 6);
        let n = |x: &serde_json::Value| x.as_u64().unwrap();
        for c in cases {
            let what = c["what"].as_str().unwrap();
            let new = Offer { speeds: n(&c["new"][0]) as u32, max_devices: n(&c["new"][1]) as u8, categories: n(&c["new"][2]) as u32 };
            let attached: Vec<Attached> = c["attached"].as_array().unwrap().iter().map(|a| Attached { device: n(&a[0]) as u32, speed: n(&a[1]) as u8, categories: n(&a[2]) as u32 }).collect();
            let want: BTreeMap<u32, u8> = c["detach"].as_object().unwrap().iter().map(|(k, r)| (k.parse().unwrap(), n(r) as u8)).collect();
            assert_eq!(caps_effect(new, &attached), want, "{what}");
        }
    }

    #[test]
    fn offers() {
        let o = Offer { speeds: USB_SPEEDS_V1, max_devices: 200, categories: USB_CATS_DEFAULT };
        assert_eq!(o.max(), USB_MAX_DEVICES, "more than 8 is treated as 8");
        assert!(o.speed_ok(USB_SPEED_FULL) && !o.speed_ok(USB_SPEED_SUPER) && !o.speed_ok(77));
        let gone = Offer { speeds: USB_SPEEDS_V1, max_devices: 0, categories: USB_CATS_DEFAULT };
        assert!(gone.withdrawn() && gone.max() == 0 && !gone.speed_ok(USB_SPEED_FULL));
    }

    #[test]
    fn bit_18_only_with_the_switch_on_and_on_the_lan() {
        let caps = crate::protocol::CAP_HEVC_420 | crate::protocol::CAP_FILES;
        assert_eq!(viewer_caps(caps, true, None), caps | CAP_USB);
        assert_eq!(viewer_caps(caps | CAP_USB, false, None), caps, "off by default");
        let granted: Permissions = serde_json::from_str(r#"{"control":true,"security_keys":{"agents":true}}"#).unwrap();
        assert_eq!(viewer_caps(caps, true, Some(&granted)), caps, "not in Glide Cloud sessions yet");
    }
}
