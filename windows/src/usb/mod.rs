//! USB redirection (docs/PROTOCOL.md §8, design in docs/USB_REDIRECTION.md), the viewer's side:
//! the wire messages (`proto`), the USB/IP URB phase and the two stream checks (`usbip`: the gate
//! on the host's commands, the reply check on usbipd's answers), what the host's `UsbCaps` means
//! and when this viewer negotiates at all (`caps`), and the device-channel state machine
//! (`channel`), usbipd-win's state and the import over loopback (`usbipd`), the picker's
//! default policy (`devices`), Glide's firewall rule for usbipd (`fwrule`), the elevated
//! `--usb-setup` step's plan (`setup`), the reconnect window (`reconnect`) and the managed policy
//! (`policy`). All of it is
//! sans-IO and platform independent; `win::usb` and `win::usb_setup` run it on Windows.
//!
//! Off by default: config `usb_redirection` (§8.7), and nothing in Glide Cloud sessions yet.

pub mod caps;
pub mod channel;
pub mod devices;
pub mod fwrule;
pub mod policy;
pub(crate) mod proto;
pub mod reconnect;
pub mod setup;
pub mod usbip;
pub mod usbipd;

pub use caps::{usable, viewer_caps, Offer};
pub use proto::*;
