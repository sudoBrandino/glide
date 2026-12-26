//! Glide's meeting point (docs/AWAY_PROTOCOL.md §3, docs/design/AWAY.md): two paired computers that can't reach
//! each other meet here. It introduces them and, where nothing else works, passes their encrypted bytes on. It
//! can't read them, keeps nothing on disk, and knows no accounts.
pub mod config;
#[cfg(test)]
mod fuzz;
mod hub;
mod limits;
pub mod server;
mod stun;
