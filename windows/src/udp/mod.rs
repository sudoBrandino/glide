//! Viewer side of PROTOCOL.md §9. Only the socket adapter reads a clock.
mod crypto;
mod receiver;
mod stream;
mod transport;
#[cfg(unix)]
mod unix_wait;
pub(crate) mod wire;

pub(crate) use transport::{Change, Path};

#[cfg(test)]
mod tests;
