//! The PC's devices as the picker shows them (USB_REDIRECTION.md §2.2, §4.3), sans-IO: ids and
//! interface classes from Windows (the instance id and each interface's compatible ids, read with
//! SetupAPI / cfgmgr32 in `win::usb`, unelevated, before the device is bound), grouped by the
//! default policy. The groups only order the picker: they rest on what a device says about
//! itself. The Mac decides what it presents from the descriptors (PROTOCOL.md §8.5).

use super::proto::*;

/// One interface's class triple.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Iface {
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
}

pub const CLASS_AUDIO: u8 = 0x01;
pub const CLASS_HID: u8 = 0x03;
pub const CLASS_STORAGE: u8 = 0x08;
pub const CLASS_HUB: u8 = 0x09;
pub const CLASS_SMART_CARD: u8 = 0x0B;
pub const CLASS_VIDEO: u8 = 0x0E;
pub const CLASS_AUDIO_VIDEO: u8 = 0x10;

/// Security keys by vendor (and product, where the vendor makes other things too). The list lives
/// here and is tested; a match only puts the device in the first group.
pub const SECURITY_KEYS: &[(u16, Option<u16>, &str)] = &[
    (0x1050, None, "Yubico"),
    (0x18D1, Some(0x5026), "Google Titan"),
    (0x096E, None, "Feitian"),
    (0x0483, Some(0xA2CA), "SoloKeys"),
    (0x1209, Some(0xBEEE), "SoloKeys"),
    (0x20A0, None, "Nitrokey"),
];

/// `VID_xxxx&PID_xxxx` in a Windows instance or hardware id.
pub fn vid_pid(id: &str) -> Option<(u16, u16)> {
    let up = id.to_ascii_uppercase();
    let hex4 = |key: &str| {
        let at = up.find(key)? + key.len();
        let h = up.get(at..at + 4)?;
        u16::from_str_radix(h, 16).ok()
    };
    Some((hex4("VID_")?, hex4("PID_")?))
}

/// `USB\Class_0b&SubClass_00&Prot_00` (a compatible id) → its class triple.
pub fn class_triple(compatible_id: &str) -> Option<Iface> {
    let up = compatible_id.to_ascii_uppercase();
    let hex2 = |key: &str| {
        let at = up.find(key)? + key.len();
        u8::from_str_radix(up.get(at..at + 2)?, 16).ok()
    };
    Some(Iface { class: hex2("CLASS_")?, subclass: hex2("SUBCLASS_")?, protocol: hex2("PROT_")? })
}

/// What a USB device node's compatible ids say: the device descriptor's class
/// (`USB\DevClass_xx…`, on a device node), and the interface's class triple (`USB\Class_xx…`, on
/// an interface node or a device with a single interface; a composite device's interfaces are its
/// child nodes).
pub fn node_classes(compatible_ids: &[String]) -> (Option<u8>, Option<Iface>) {
    let up: Vec<String> = compatible_ids.iter().map(|c| c.to_ascii_uppercase()).collect();
    let dev = up.iter().find_map(|c| {
        let at = c.find("\\DEVCLASS_")? + "\\DEVCLASS_".len();
        u8::from_str_radix(c.get(at..at + 2)?, 16).ok()
    });
    let iface = up.iter().filter(|c| c.contains("\\CLASS_")).find_map(|c| class_triple(c));
    (dev, iface)
}

/// The first class triple among a device node's compatible ids (most specific first).
pub fn first_class(compatible_ids: &[String]) -> Option<Iface> {
    compatible_ids.iter().find_map(|c| class_triple(c))
}

/// A HID boot keyboard or mouse (subclass 1, protocol 1 or 2).
fn boot_input(i: &Iface) -> bool {
    i.class == CLASS_HID && i.subclass == 1 && (i.protocol == 1 || i.protocol == 2)
}

/// The §8.6 category the PC can tell from an interface's class (a HID interface that isn't a boot
/// keyboard or mouse counts as `hid` until the Mac reads its report descriptor).
pub fn category(i: &Iface) -> u32 {
    match i.class {
        CLASS_HID if boot_input(i) => USB_CAT_HID_INPUT,
        CLASS_HID => USB_CAT_HID,
        CLASS_SMART_CARD => USB_CAT_SMART_CARD,
        _ => USB_CAT_OTHER,
    }
}

/// The picker's groups, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    /// Known security key, only HID and CCID: first, one click.
    SecurityKey,
    /// Every interface CCID: first, one click.
    SmartCard,
    /// Anything else non-isochronous: behind "Show all devices", with a warning.
    Other,
    /// Keyboards, mice, mass storage: behind "Show all devices", a stronger warning, never
    /// attached automatically.
    NotByDefault,
    /// Isochronous classes and hubs: greyed out.
    CantShare,
}

/// One PC device, classified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Classified {
    pub group: Group,
    /// `USB_CAT_*` of its interfaces.
    pub categories: u32,
    /// What the picker says about it (a warning, or why it can't be shared).
    pub note: Option<String>,
}

/// Group a device by the default policy (USB_REDIRECTION.md §4.3). `device_class` is the device
/// descriptor's class (0 when the interfaces say); `ifaces` every interface Windows lists.
pub fn classify(vid: u16, pid: u16, device_class: u8, ifaces: &[Iface]) -> Classified {
    // Nothing known about its interfaces (Windows lists none, e.g. while usbipd holds it): it
    // could be a keyboard or a disk, so it gets the stronger warning and is never attached again
    // automatically.
    if ifaces.is_empty() && (device_class == 0 || device_class == 0xEF || device_class == 0xFF) {
        return Classified {
            group: Group::NotByDefault,
            categories: USB_CAT_OTHER,
            note: Some("Glide can't tell what kind of device this is. It could be a keyboard or a storage device: while the Mac uses it, this PC can't.".into()),
        };
    }
    let all: Vec<Iface> = if ifaces.is_empty() { vec![Iface { class: device_class, subclass: 0, protocol: 0 }] } else { ifaces.to_vec() };
    let categories = all.iter().fold(0, |m, i| m | category(i));
    let has = |c: u8| all.iter().any(|i| i.class == c);
    let cant = |why: &str| Classified { group: Group::CantShare, categories, note: Some(why.into()) };
    if device_class == CLASS_HUB || has(CLASS_HUB) {
        return cant("USB hubs can't be shared");
    }
    if has(CLASS_AUDIO) || has(CLASS_VIDEO) || has(CLASS_AUDIO_VIDEO) {
        return cant("Webcams and audio devices can't be shared");
    }
    let key = SECURITY_KEYS.iter().any(|&(v, p, _)| v == vid && p.is_none_or(|p| p == pid));
    let hid_ccid = all.iter().all(|i| i.class == CLASS_HID || i.class == CLASS_SMART_CARD);
    let keyboard_note = "The Mac accepts this key only if Keyboards and pointers is on there. To share only FIDO and the smart card, turn OTP off on the key (ykman config usb --disable otp).";
    if key && hid_ccid {
        let note = (categories & USB_CAT_HID_INPUT != 0).then(|| keyboard_note.to_string());
        return Classified { group: Group::SecurityKey, categories, note };
    }
    if all.iter().all(|i| i.class == CLASS_SMART_CARD) {
        return Classified { group: Group::SmartCard, categories, note: None };
    }
    if categories & USB_CAT_HID_INPUT != 0 {
        let what = if all.iter().any(|i| boot_input(i) && i.protocol == 1) { "a keyboard" } else { "a mouse or pointer" };
        return Classified {
            group: Group::NotByDefault,
            categories,
            note: Some(format!("This is {what}: while the Mac uses it, it won't work on this PC, and the Mac accepts it only if Keyboards and pointers is on there.")),
        };
    }
    if has(CLASS_STORAGE) {
        return Classified { group: Group::NotByDefault, categories, note: Some("This is a storage device: while the Mac uses it, this PC can't, and the Mac's file system code reads everything on it.".into()) };
    }
    Classified { group: Group::Other, categories, note: Some("While the Mac uses this device, this PC can't.".into()) }
}

/// A configuration descriptor (as read from the device, possibly cut short) has a HID boot
/// interface (subclass 1: keyboard, mouse) or a mass-storage one. Malformed input stops the scan.
pub fn config_has_boot_or_storage(d: &[u8]) -> bool {
    let mut i = 0;
    while i + 1 < d.len() {
        let len = d[i] as usize;
        if len < 2 {
            return false;
        }
        if d[i + 1] == 4 && len >= 9 && i + 7 < d.len() {
            let (class, subclass) = (d[i + 5], d[i + 6]);
            if (class == CLASS_HID && subclass == 1) || class == CLASS_STORAGE {
                return true;
            }
        }
        i += len;
    }
    false
}

/// Would a host offering `categories` (`UsbCaps.categories`) accept a device with these?
pub fn host_accepts(offered: u32, device: u32) -> bool {
    device != 0 && device & !offered == 0
}

/// `"VVVV:PPPP"`, as the grant's `devices` and `USBAllowedDevices` write it.
pub fn id_string(vid: u16, pid: u16) -> String {
    format!("{vid:04x}:{pid:04x}")
}

/// What the consent dialog says, once per device and session (USB_REDIRECTION.md §2.2).
pub fn consent_text(name: &str, host: &str) -> String {
    format!(
        "{host} gets full control of {name} until you detach it or the session ends. It can send the device any command it could send if the device were plugged into the Mac, including ones that change or erase what the device stores.\n\nWhile it is attached, this PC can't use it."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn i(class: u8, subclass: u8, protocol: u8) -> Iface {
        Iface { class, subclass, protocol }
    }

    #[test]
    fn node_class_ids() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(node_classes(&v(&[r"USB\DevClass_00&SubClass_00&Prot_00", r"USB\DevClass_00", r"USB\COMPOSITE"])), (Some(0), None));
        let hid = Iface { class: 3, subclass: 1, protocol: 1 };
        assert_eq!(node_classes(&v(&[r"USB\Class_03&SubClass_01&Prot_01", r"USB\Class_03&SubClass_01", r"USB\Class_03"])), (None, Some(hid)));
        assert_eq!(node_classes(&v(&[r"USB\DevClass_09&SubClass_00&Prot_02", r"USB\Class_09&SubClass_00&Prot_02"])).0, Some(9));
        assert_eq!(node_classes(&[]), (None, None));
    }

    #[test]
    fn config_descriptor_scan() {
        let config = [9u8, 2, 0, 0, 2, 1, 0, 0x80, 50];
        let iface = |class: u8, sub: u8, proto: u8| [9u8, 4, 0, 0, 1, class, sub, proto, 0];
        let with = |ifs: &[[u8; 9]]| config.iter().chain(ifs.iter().flatten()).copied().collect::<Vec<u8>>();
        // YubiKey: OTP keyboard (boot) + FIDO + CCID.
        assert!(config_has_boot_or_storage(&with(&[iface(3, 1, 1), iface(3, 0, 0), iface(0x0B, 0, 0)])));
        assert!(!config_has_boot_or_storage(&with(&[iface(3, 0, 0), iface(0x0B, 0, 0)])), "FIDO + CCID only");
        assert!(config_has_boot_or_storage(&with(&[iface(8, 6, 0x50)])));
        assert!(!config_has_boot_or_storage(&config), "the 9-byte header read");
        assert!(!config_has_boot_or_storage(&[0, 4, 0, 0, 1, 8]), "malformed");
        assert!(!config_has_boot_or_storage(&with(&[iface(8, 6, 0x50)])[..15]), "cut short");
    }

    #[test]
    fn ids() {
        assert_eq!(vid_pid(r"USB\VID_1050&PID_0407\5&2D3F6A1&0&3"), Some((0x1050, 0x0407)));
        assert_eq!(vid_pid(r"usb\vid_1050&pid_0407&mi_01\6&1"), Some((0x1050, 0x0407)));
        assert_eq!(vid_pid(r"USB\ROOT_HUB30\4&1"), None);
        assert_eq!(vid_pid(r"USB\VID_10"), None);
        assert_eq!(class_triple(r"USB\Class_0b&SubClass_00&Prot_00"), Some(i(0x0B, 0, 0)));
        assert_eq!(class_triple(r"USB\Class_03&SubClass_01"), None);
        let compat = [r"USB\Class_03&SubClass_01&Prot_01".to_string(), r"USB\Class_03&SubClass_01".into(), r"USB\Class_03".into()];
        assert_eq!(first_class(&compat), Some(i(3, 1, 1)));
        assert_eq!(id_string(0x1050, 0x407), "1050:0407");
    }

    #[test]
    fn default_policy_groups() {
        // YubiKey 5 with OTP (boot keyboard), FIDO and CCID: a security key, with the note.
        let yk = classify(0x1050, 0x0407, 0, &[i(3, 1, 1), i(3, 0, 0), i(0x0B, 0, 0)]);
        assert_eq!(yk.group, Group::SecurityKey);
        assert_eq!(yk.categories, USB_CAT_HID | USB_CAT_HID_INPUT | USB_CAT_SMART_CARD);
        assert!(yk.note.as_deref().is_some_and(|n| n.contains("ykman config usb --disable otp")));
        assert!(!host_accepts(USB_CATS_DEFAULT, yk.categories), "a default Mac refuses it");
        // OTP turned off (1050:0406, FIDO + CCID): accepted by default.
        let fido = classify(0x1050, 0x0406, 0, &[i(3, 0, 0), i(0x0B, 0, 0)]);
        assert_eq!((fido.group, fido.note.is_none()), (Group::SecurityKey, true));
        assert!(host_accepts(USB_CATS_DEFAULT, fido.categories));
        // A Google phone isn't a Titan key; a reader with only CCID is a smart card.
        assert_eq!(classify(0x18D1, 0x4EE7, 0, &[i(0xFF, 0x42, 1)]).group, Group::Other);
        assert_eq!(classify(0x18D1, 0x5026, 0, &[i(3, 0, 0)]).group, Group::SecurityKey);
        assert_eq!(classify(0x076B, 0x3031, 0, &[i(0x0B, 0, 0)]).group, Group::SmartCard);
        // Keyboards, mice, storage: not by default. A Yubico device with storage isn't a key.
        let kb = classify(0x046D, 0xC52B, 0, &[i(3, 1, 1), i(3, 1, 2), i(3, 0, 0)]);
        assert_eq!((kb.group, kb.note.as_deref().unwrap().contains("keyboard")), (Group::NotByDefault, true));
        assert!(classify(0x046D, 0xC077, 0, &[i(3, 1, 2)]).note.unwrap().contains("mouse"));
        assert_eq!(classify(0x0781, 0x5581, 0, &[i(8, 6, 0x50)]).group, Group::NotByDefault);
        assert_eq!(classify(0x1050, 0x9999, 0, &[i(8, 6, 0x50)]).group, Group::NotByDefault);
        // Isochronous classes and hubs can't be shared.
        assert_eq!(classify(0x046D, 0x085E, 0xEF, &[i(0x0E, 1, 0), i(0x0E, 2, 0), i(1, 1, 0), i(1, 2, 0)]).group, Group::CantShare);
        assert_eq!(classify(0x05E3, 0x0610, CLASS_HUB, &[]).group, Group::CantShare);
        // Vendor-specific: other. No interfaces listed: the device class decides.
        let other = classify(0x0403, 0x6001, 0, &[i(0xFF, 0xFF, 0xFF)]);
        assert_eq!((other.group, other.categories), (Group::Other, USB_CAT_OTHER));
        assert_eq!(classify(0x1234, 1, 0x0B, &[]).group, Group::SmartCard);
        // Interfaces unknown: never Other (nor attached again automatically).
        for class in [0, 0xEF, 0xFF] {
            let c = classify(0x1050, 0x0407, class, &[]);
            assert!(c.group == Group::NotByDefault && c.note.is_some(), "{class:#x}");
        }
        assert!(Group::SecurityKey < Group::SmartCard && Group::Other < Group::CantShare);
        assert!(!host_accepts(USB_CATS_DEFINED, 0), "no interfaces known: not accepted");
        assert!(consent_text("YubiKey", "Studio").starts_with("Studio gets full control of YubiKey"));
    }
}
