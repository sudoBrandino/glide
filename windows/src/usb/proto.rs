//! USB redirection messages (PROTOCOL.md §8.2, types 0xA0–0xA4). Decoding is structural: it fails
//! only on a truncated message; the device rules (ids, sizes, window, stream checks) belong to
//! whoever runs the devices (`super::channel`). Glide's fields are little-endian; the USB/IP bytes
//! inside `UsbData` are USB/IP's own, big-endian (`super::usbip`).

use std::fmt;

use crate::protocol::{DecodeError, Reader, Writer, MSG_USB_ACK, MSG_USB_ATTACH, MSG_USB_CAPS, MSG_USB_DATA, MSG_USB_DETACH};

/// Largest `UsbData` payload (`USB_DATA_MAX`).
pub const USB_DATA_MAX: usize = 16 << 10;
/// Unacknowledged `UsbData` bytes a sender may have per device and direction (`USB_WINDOW`).
pub const USB_WINDOW: u64 = 256 << 10;
/// Devices attached at once in a session (`USB_MAX_DEVICES`).
pub const USB_MAX_DEVICES: usize = 8;
/// Longest `name` / `detail` a sender writes (bytes, cut at a character boundary).
pub const USB_TEXT_MAX: usize = 255;
/// Largest `transfer_buffer_length` of one submit (`USB_URB_MAX`).
pub const USB_URB_MAX: u32 = 1 << 20;
/// Requests (submits and unlinks) the viewer's gate lets the host keep pending per device.
pub const USB_MAX_PENDING: usize = 64;
/// Sum of the pending submits' `transfer_buffer_length`s the gate allows per device.
pub const USB_MAX_PENDING_BYTES: u64 = 4 << 20;
/// Completed request numbers remembered, for an unlink that crossed its reply (`USB_RECENT`).
pub const USB_RECENT: usize = 64;
/// Buffer bytes that inferred endpoint aborts may release per device before a later `RET_SUBMIT` on
/// the endpoint confirms them (§8.5 rule 7, `USB_UNCONFIRMED_BYTES`).
pub const USB_UNCONFIRMED_BYTES: u64 = 16 << 20;
/// ... and requests (`USB_UNCONFIRMED`).
pub const USB_UNCONFIRMED: usize = 1024;
/// The viewer detaches a device the host hasn't answered within this long (`USB_ATTACH_TIMEOUT`).
pub const USB_ATTACH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
/// The viewer detaches a device (reason 6) whose gate has held a submit back this long with no
/// reply from usbipd meanwhile (§8.5 rule 7). A pending idle read alone starts no timer.
pub const USB_HOLD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// USB/IP speeds (Linux `enum usb_device_speed`); `UsbCaps.speeds` bit n = speed n.
pub const USB_SPEED_LOW: u8 = 1;
pub const USB_SPEED_FULL: u8 = 2;
pub const USB_SPEED_HIGH: u8 = 3;
pub const USB_SPEED_SUPER: u8 = 5;
/// The speeds v1 presents: low, full and high.
pub const USB_SPEEDS_V1: u32 = speed_bit(USB_SPEED_LOW) | speed_bit(USB_SPEED_FULL) | speed_bit(USB_SPEED_HIGH);

/// Interface categories (§8.6), as `UsbCaps.categories` bits.
pub const USB_CAT_HID: u32 = 1 << 0;
pub const USB_CAT_HID_INPUT: u32 = 1 << 1;
pub const USB_CAT_SMART_CARD: u32 = 1 << 2;
pub const USB_CAT_OTHER: u32 = 1 << 3;
/// Every category v1 defines.
pub const USB_CATS_DEFINED: u32 = USB_CAT_HID | USB_CAT_HID_INPUT | USB_CAT_SMART_CARD | USB_CAT_OTHER;
/// The host's default (`"allow": ["hid", "smart_card"]`).
pub const USB_CATS_DEFAULT: u32 = USB_CAT_HID | USB_CAT_SMART_CARD;

// UsbDetach reasons (§8.8).
/// The user detached it, or the device's local end closed normally.
pub const USB_DETACHED: u8 = 0;
/// The feature is off or was withdrawn, or the device's speed was.
pub const USB_NOT_ENABLED: u8 = 1;
/// The permissions, a local policy, a category no longer offered, or a descriptor check.
pub const USB_NOT_ALLOWED: u8 = 2;
/// No virtual controller (host), usbipd isn't there, or no answer within `USB_ATTACH_TIMEOUT`.
pub const USB_UNAVAILABLE: u8 = 3;
/// Unplugged from the PC.
pub const USB_UNPLUGGED: u8 = 4;
/// Too many devices.
pub const USB_TOO_MANY: u8 = 5;
/// Window, payload size or ack.
pub const USB_PROTOCOL: u8 = 6;
/// I/O error on the local end (the usbipd connection, a reply from usbipd that doesn't parse).
pub const USB_IO: u8 = 7;
/// An isochronous transfer, a speed, a class or a hub v1 doesn't carry.
pub const USB_UNSUPPORTED: u8 = 8;
/// Invalid USB/IP stream (§8.5).
pub const USB_BAD_USBIP: u8 = 9;

/// The `speeds` bit of a USB/IP speed (0 for a value that has none).
pub const fn speed_bit(speed: u8) -> u32 {
    if speed < 32 {
        1 << speed
    } else {
        0
    }
}

/// A short phrase for a detach reason, for logs and toasts (an unknown value as a number, §8.8).
pub fn reason_text(reason: u8) -> String {
    match reason {
        USB_DETACHED => "detached".into(),
        USB_NOT_ENABLED => "not enabled".into(),
        USB_NOT_ALLOWED => "not allowed".into(),
        USB_UNAVAILABLE => "unavailable".into(),
        USB_UNPLUGGED => "unplugged".into(),
        USB_TOO_MANY => "too many devices".into(),
        USB_PROTOCOL => "protocol error".into(),
        USB_IO => "USB sharing service error".into(),
        USB_UNSUPPORTED => "not supported".into(),
        USB_BAD_USBIP => "invalid USB stream".into(),
        r => format!("reason {r}"),
    }
}

/// `UsbAttach`'s device fields: usbipd's `OP_REP_IMPORT` device, little-endian (§8.2).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UsbDeviceInfo {
    /// `busnum << 16 | devnum`.
    pub devid: u32,
    /// USB/IP speed (`USB_SPEED_*`).
    pub speed: u8,
    pub vendor: u16,
    pub product: u16,
    pub bcd_device: u16,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub configuration: u8,
    pub num_configurations: u8,
    pub num_interfaces: u8,
    /// Informational: the product name the PC shows.
    pub name: String,
}

/// One §8 message.
#[derive(Clone, PartialEq, Eq)]
pub enum UsbMsg {
    /// H→C: what the host can present.
    Caps { speeds: u32, max_devices: u8, categories: u32 },
    /// C→H: a new device channel.
    Attach { device: u32, info: UsbDeviceInfo },
    /// Either way: the next bytes of the device's URB-phase stream.
    Data { device: u32, data: Vec<u8> },
    /// Either way: stream bytes of this device the sender of the ack has consumed so far.
    Ack { device: u32, bytes: u64 },
    /// Either way: the device is gone, or refused.
    Detach { device: u32, reason: u8, detail: String },
}

impl fmt::Debug for UsbMsg {
    /// Data is shown by length only: it is the device's traffic.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UsbMsg::Caps { speeds, max_devices, categories } => write!(f, "UsbCaps {{ speeds: {speeds:#x}, max_devices: {max_devices}, categories: {categories:#x} }}"),
            UsbMsg::Attach { device, info } => write!(f, "UsbAttach {{ device: {device}, devid: {:#x}, speed: {}, {:04x}:{:04x}, name: {:?} }}", info.devid, info.speed, info.vendor, info.product, info.name),
            UsbMsg::Data { device, data } => write!(f, "UsbData {{ device: {device}, {} bytes }}", data.len()),
            UsbMsg::Ack { device, bytes } => write!(f, "UsbAck {{ device: {device}, bytes: {bytes} }}"),
            UsbMsg::Detach { device, reason, detail } => write!(f, "UsbDetach {{ device: {device}, reason: {reason}, detail: {detail:?} }}"),
        }
    }
}

/// `s` cut to at most `USB_TEXT_MAX` bytes at a character boundary.
fn text(s: &str) -> &str {
    let mut n = s.len().min(USB_TEXT_MAX);
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    &s[..n]
}

impl UsbMsg {
    pub fn is_usb_type(t: u8) -> bool {
        (MSG_USB_CAPS..=MSG_USB_DETACH).contains(&t)
    }

    /// The device a message belongs to (None for `UsbCaps`).
    pub fn device(&self) -> Option<u32> {
        match self {
            UsbMsg::Caps { .. } => None,
            UsbMsg::Attach { device, .. } | UsbMsg::Data { device, .. } | UsbMsg::Ack { device, .. } | UsbMsg::Detach { device, .. } => Some(*device),
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        match self {
            UsbMsg::Caps { speeds, max_devices, categories } => Writer::new(MSG_USB_CAPS).u32(*speeds).u8(*max_devices).u32(*categories).finish(),
            UsbMsg::Attach { device, info: i } => Writer::new(MSG_USB_ATTACH)
                .u32(*device)
                .u32(i.devid)
                .u8(i.speed)
                .u16(i.vendor)
                .u16(i.product)
                .u16(i.bcd_device)
                .u8(i.class)
                .u8(i.subclass)
                .u8(i.protocol)
                .u8(i.configuration)
                .u8(i.num_configurations)
                .u8(i.num_interfaces)
                .str(text(&i.name))
                .finish(),
            UsbMsg::Data { device, data } => {
                let mut w = Writer::new(MSG_USB_DATA);
                w.buf.reserve(4 + data.len());
                w.u32(*device).bytes(data).finish()
            }
            UsbMsg::Ack { device, bytes } => Writer::new(MSG_USB_ACK).u32(*device).u64(*bytes).finish(),
            UsbMsg::Detach { device, reason, detail } => Writer::new(MSG_USB_DETACH).u32(*device).u8(*reason).str(text(detail)).finish(),
        }
    }

    /// Decode a plaintext (type byte + payload). Bytes after the defined fields are ignored
    /// (`UsbData`'s payload is the rest of the message); invalid UTF-8 is replaced.
    pub fn decode(buf: &[u8]) -> Result<UsbMsg, DecodeError> {
        let (&t, body) = buf.split_first().ok_or(DecodeError::Empty)?;
        let mut r = Reader::new(t, body);
        Ok(match t {
            MSG_USB_CAPS => UsbMsg::Caps { speeds: r.u32()?, max_devices: r.u8()?, categories: r.u32()? },
            MSG_USB_ATTACH => UsbMsg::Attach {
                device: r.u32()?,
                info: UsbDeviceInfo {
                    devid: r.u32()?,
                    speed: r.u8()?,
                    vendor: r.u16()?,
                    product: r.u16()?,
                    bcd_device: r.u16()?,
                    class: r.u8()?,
                    subclass: r.u8()?,
                    protocol: r.u8()?,
                    configuration: r.u8()?,
                    num_configurations: r.u8()?,
                    num_interfaces: r.u8()?,
                    name: r.str_lossy()?,
                },
            },
            MSG_USB_DATA => UsbMsg::Data { device: r.u32()?, data: r.rest().to_vec() },
            MSG_USB_ACK => UsbMsg::Ack { device: r.u32()?, bytes: r.u64()? },
            MSG_USB_DETACH => UsbMsg::Detach { device: r.u32()?, reason: r.u8()?, detail: r.str_lossy()? },
            _ => return Err(DecodeError::BadLength(t)),
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::protocol::CAP_USB;
    use serde_json::Value;

    pub(crate) fn vectors() -> Value {
        serde_json::from_str(include_str!("../../../docs/usb-vectors.json")).unwrap()
    }

    /// The message a vector's decoded fields describe.
    fn from_fields(m: &Value) -> UsbMsg {
        let n = |k: &str| m[k].as_u64().unwrap();
        let u32_ = |k: &str| u32::try_from(n(k)).unwrap();
        let u16_ = |k: &str| u16::try_from(n(k)).unwrap();
        let u8_ = |k: &str| u8::try_from(n(k)).unwrap();
        let s = |k: &str| m[k].as_str().unwrap().to_string();
        match m["type"].as_str().unwrap() {
            "caps" => UsbMsg::Caps { speeds: u32_("speeds"), max_devices: u8_("max_devices"), categories: u32_("categories") },
            "attach" => UsbMsg::Attach {
                device: u32_("device"),
                info: UsbDeviceInfo {
                    devid: u32_("devid"),
                    speed: u8_("speed"),
                    vendor: u16_("vendor"),
                    product: u16_("product"),
                    bcd_device: u16_("bcd_device"),
                    class: u8_("class"),
                    subclass: u8_("subclass"),
                    protocol: u8_("protocol"),
                    configuration: u8_("configuration"),
                    num_configurations: u8_("num_configurations"),
                    num_interfaces: u8_("num_interfaces"),
                    name: s("name"),
                },
            },
            "data" => UsbMsg::Data { device: u32_("device"), data: crate::util::unhex(m["data"].as_str().unwrap()) },
            "ack" => UsbMsg::Ack { device: u32_("device"), bytes: n("bytes") },
            "detach" => UsbMsg::Detach { device: u32_("device"), reason: u8_("reason"), detail: s("detail") },
            t => panic!("unknown vector type {t}"),
        }
    }

    /// docs/usb-vectors.json "messages" (also checked by mock_host.py --selftest).
    #[test]
    fn messages_match_reference_bytes() {
        let v = vectors();
        let msgs = v["messages"].as_array().unwrap();
        assert!(msgs.len() >= 12);
        for m in msgs {
            let name = m["name"].as_str().unwrap();
            let want = crate::util::unhex(m["hex"].as_str().unwrap());
            let msg = from_fields(&m["msg"]);
            assert_eq!(msg.encode(), want, "{name} encode");
            assert_eq!(UsbMsg::decode(&want).unwrap(), msg, "{name} decode");
            assert!(UsbMsg::is_usb_type(want[0]), "{name}");
            // Truncation: every fixed field is required; UsbData's payload may be any length.
            for n in 1..want.len() {
                let fixed_ok = want[0] == MSG_USB_DATA && n >= 5;
                assert_eq!(UsbMsg::decode(&want[..n]).is_ok(), fixed_ok, "{name} truncated to {n}");
            }
        }
        // Trailing bytes after the defined fields are ignored (room for later additions).
        let caps = UsbMsg::Caps { speeds: USB_SPEEDS_V1, max_devices: 8, categories: USB_CATS_DEFAULT };
        let mut b = caps.encode();
        b.push(1);
        assert_eq!(UsbMsg::decode(&b).unwrap(), caps);
        assert!(UsbMsg::decode(&[0xA5, 0, 0, 0, 0]).is_err() && !UsbMsg::is_usb_type(0xA5) && !UsbMsg::is_usb_type(0x9F));
        assert!(UsbMsg::decode(&[]).is_err());
    }

    #[test]
    fn constants_match_the_vectors() {
        let c = &vectors()["constants"];
        let n = |k: &str| c[k].as_u64().unwrap();
        assert_eq!(CAP_USB, 1 << n("cap_bit"));
        assert_eq!(USB_DATA_MAX as u64, n("data_max"));
        assert_eq!(USB_WINDOW, n("window"));
        assert_eq!(USB_MAX_DEVICES as u64, n("max_devices"));
        assert_eq!(USB_TEXT_MAX as u64, n("text_max"));
        assert_eq!(u64::from(USB_URB_MAX), n("urb_max"));
        assert_eq!(USB_MAX_PENDING as u64, n("max_pending"));
        assert_eq!(USB_MAX_PENDING_BYTES, n("max_pending_bytes"));
        assert_eq!(USB_RECENT as u64, n("recent"));
        assert_eq!(USB_UNCONFIRMED_BYTES, n("unconfirmed_bytes"));
        assert_eq!(USB_UNCONFIRMED as u64, n("unconfirmed"));
        assert_eq!(USB_ATTACH_TIMEOUT.as_secs(), n("attach_timeout_s"));
        assert_eq!(USB_HOLD_TIMEOUT.as_secs(), n("hold_timeout_s"));
        assert_eq!(u64::from(USB_SPEEDS_V1), n("speeds_v1"));
        assert_eq!(u64::from(USB_CATS_DEFAULT), n("categories_default"));
        let cats = &c["categories"];
        for (k, bit) in [("hid", USB_CAT_HID), ("hid_input", USB_CAT_HID_INPUT), ("smart_card", USB_CAT_SMART_CARD), ("other", USB_CAT_OTHER)] {
            assert_eq!(cats[k].as_u64().unwrap(), u64::from(bit), "{k}");
        }
        assert_eq!((speed_bit(0), speed_bit(31), speed_bit(32), speed_bit(255)), (1, 1 << 31, 0, 0));
    }

    #[test]
    fn senders_cut_text_at_a_character_boundary() {
        let long = "é".repeat(200); // 400 bytes
        let m = UsbMsg::Detach { device: 1, reason: USB_IO, detail: long.clone() }.encode();
        let UsbMsg::Detach { detail, .. } = UsbMsg::decode(&m).unwrap() else { panic!() };
        assert_eq!(detail, "é".repeat(127), "127 two-byte characters");
        let info = UsbDeviceInfo { name: "x".repeat(300), ..Default::default() };
        let m = UsbMsg::Attach { device: 1, info }.encode();
        let UsbMsg::Attach { info, .. } = UsbMsg::decode(&m).unwrap() else { panic!() };
        assert_eq!(info.name.len(), USB_TEXT_MAX);
        // Invalid UTF-8 from a peer is replaced, never fatal.
        let UsbMsg::Detach { detail, .. } = UsbMsg::decode(&[MSG_USB_DETACH, 1, 0, 0, 0, 0, 1, 0, 0xFF]).unwrap() else { panic!() };
        assert_eq!(detail, "\u{FFFD}");
        // Debug never prints the device's bytes.
        let d = format!("{:?}", UsbMsg::Data { device: 3, data: b"secret".to_vec() });
        assert!(d.contains("6 bytes") && !d.contains("secret") && !d.contains("115"));
        assert_eq!(reason_text(USB_UNPLUGGED), "unplugged");
        assert_eq!(reason_text(200), "reason 200");
    }
}
