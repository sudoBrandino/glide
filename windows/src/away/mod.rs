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
mod routers;
#[cfg(test)]
mod sim;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tunnel_tests;

/// Whether a server is on this computer or in this network, so that its STUN server may be, too.
fn is_near(link: &link::Link) -> bool {
    use std::net::ToSocketAddrs;
    let found: Vec<_> = (link.host().trim_matches(['[', ']']), link.port()).to_socket_addrs().map(Iterator::collect).unwrap_or_default();
    !found.is_empty() && found.iter().all(|a| carrier::is_private(a.ip()))
}
