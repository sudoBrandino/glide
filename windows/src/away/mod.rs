//! Reaching your own computer from anywhere (docs/AWAY_PROTOCOL.md, docs/design/AWAY.md): a meeting
//! point introduces two paired computers, and a tunnel between them, direct where possible, carries
//! Glide's normal session.
mod flow;
pub mod keys;
pub mod link;
mod ranges;
mod tunnel;
pub(crate) mod wire;

#[cfg(test)]
mod sim;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tunnel_tests;
