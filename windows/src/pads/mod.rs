//! Game controllers (PROTOCOL.md §11, docs/design/CONTROLLERS.md): the wire messages. The host's side
//! is `host::pads`, the viewer's `viewer::pads`.

use std::time::Duration;

mod proto;
pub mod sony;

pub use proto::*;

/// The viewer repeats the state of a controller that isn't at rest after this long.
pub const CONFIRM_AFTER: Duration = Duration::from_millis(500);
/// The host puts a controller it has heard nothing about for this long at rest, and the viewer stops the
/// motors after this long without a `PadRumble`.
pub const EXPIRE_AFTER: Duration = Duration::from_secs(2);
/// The host repeats a `PadRumble` that isn't zero this often.
pub const RUMBLE_REPEAT: Duration = Duration::from_secs(1);
/// Shortest time between two states of one controller that differ only in sticks and triggers.
pub const STATE_SPACING: Duration = Duration::from_millis(4);
