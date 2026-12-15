//! Security-key forwarding (docs/PROTOCOL.md §7, design in docs/SECURITY_KEYS.md): the wire
//! messages (`proto`), which kinds a side may offer or enable (`policy`), and the viewer's core
//! (SECURITY_KEYS.md §9 phase 4): its channel state machine (`channel`), the ssh-agent filter
//! (`agent`), and when and what the PC's user is asked (`confirm`; the Windows dialog is
//! `win::seckey_prompt`).
//!
//! The ssh-agent kind is implemented (phase 5): `driver::Driver` runs one session's channels,
//! each channel's bytes go through an `agent::AgentFilter` to the local agent (the Windows OpenSSH
//! agent's pipe, `win::seckey`), and sign requests through `confirm::ConfirmPolicy` and a
//! `confirm::Confirmer`. It is off unless config `security_keys` is on (and, in a Glide Cloud
//! session, the grant allows `agents`), and then off at the start of every session until the user
//! switches it on in the session menu.

pub mod agent;
pub mod channel;
pub mod confirm;
pub mod driver;
mod policy;
pub(crate) mod proto;

pub use policy::*;
pub use proto::*;
