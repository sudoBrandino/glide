//! Reaching your own computer from anywhere (docs/AWAY_PROTOCOL.md, docs/design/AWAY.md): a meeting
//! point introduces two paired computers, and a tunnel between them, direct where possible, carries
//! Glide's normal session.
mod carrier;
mod flow;
pub mod host;
pub mod keys;
mod line;
pub mod link;
mod ranges;
pub mod settings;
mod stun;
mod tunnel;
pub mod viewer;
pub(crate) mod wire;
mod ws;

pub use carrier::Carrier;
pub use line::NoLine;

#[cfg(all(test, unix))]
pub(crate) mod end_to_end;
#[cfg(test)]
pub(crate) mod fuzz;
#[cfg(test)]
mod routers;
#[cfg(test)]
mod sim;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tunnel_tests;
