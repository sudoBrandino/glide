//! UDP video, PROTOCOL.md §9: the viewer's side (`receiver`, `stream`, `transport`) and the host's
//! (`sender`, `rate`, `host`). Only the socket adapters read a clock.
pub(crate) mod crypto;
mod host;
mod rate;
mod receiver;
mod sender;
mod stream;
mod transport;
#[cfg(unix)]
mod unix_wait;
pub(crate) mod wire;

pub(crate) use host::HostPath;
pub(crate) use rate::{Known, Retry, TcpLine};
pub(crate) use sender::{Event, Sender};
pub(crate) use transport::{Change, Path};

#[cfg(test)]
pub(crate) mod fuzz;
#[cfg(test)]
mod line_tests;
#[cfg(test)]
mod sender_tests;
#[cfg(test)]
mod tests;
