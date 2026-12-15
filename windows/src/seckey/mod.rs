//! Security-key forwarding (docs/PROTOCOL.md §7, design in docs/SECURITY_KEYS.md): the wire
//! messages (`proto`), which kinds a side may offer or enable (`policy`), and the viewer's core
//! (SECURITY_KEYS.md §9 phase 4): its channel state machine (`channel`), the ssh-agent filter
//! (`agent`), and when and what the PC's user is asked (`confirm`; the Windows dialog is
//! `win::seckey_prompt`).
//!
//! Not on the wire yet: no kind is implemented (`IMPLEMENTED_KINDS` is empty), so the viewer never
//! sets caps bit 17, never sends `SkEnable` and nothing here runs in a session. Phase 5 wires the
//! ssh-agent kind: the session feeds `channel::ViewerChannels`, each channel's bytes go through an
//! `agent::AgentFilter` to the Windows OpenSSH agent, and its `Confirm` actions through
//! `confirm::ConfirmPolicy` and a `confirm::Confirmer`.

pub mod agent;
pub mod channel;
pub mod confirm;
mod policy;
pub(crate) mod proto;

pub use policy::*;
pub use proto::*;
