//! Security-key forwarding (docs/PROTOCOL.md §7, design in docs/SECURITY_KEYS.md): the wire
//! messages (`proto`) and which kinds a side may offer or enable (`policy`).
//!
//! Groundwork only: no kind is implemented yet (`IMPLEMENTED_KINDS` is empty), so the viewer never
//! sets caps bit 17, never sends `SkEnable` and nothing here runs in a session. The confirmation
//! dialog, the allowlists and the agent bridge come with the feature PRs (SECURITY_KEYS.md §9).

mod policy;
mod proto;

pub use policy::*;
pub use proto::*;
