//! USB redirection (docs/PROTOCOL.md §8, design in docs/USB_REDIRECTION.md), the viewer's side:
//! the wire messages (`proto`), the USB/IP URB phase and the two stream checks (`usbip`: the gate
//! on the host's commands, the reply check on usbipd's answers), what the host's `UsbCaps` means
//! and when this viewer negotiates at all (`caps`), and the device-channel state machine
//! (`channel`). All of it is sans-IO and platform independent; usbipd-win, the firewall and the
//! UI are Windows-only and come with the integration (phase U1, part 2).
//!
//! Off by default: config `usb_redirection` (§8.7), and nothing in Glide Cloud sessions yet.

pub mod caps;
pub mod channel;
pub(crate) mod proto;
pub mod usbip;

pub use caps::{usable, viewer_caps, Offer};
pub use proto::*;
