//! Socket-free `nak/1` TLS, QUIC, TCP credit mux, and connect-racing state machines shared by the client and `nakd`.
//! Connections trust peers only through publisher-signed delegation leaves checked against a caller-supplied clock.
#![forbid(unsafe_code)]

mod quic;
mod racer;
mod tcp_mux;
mod tls;

#[cfg(test)]
mod test_support;

use std::time::Duration;

pub use quic::*;
pub use racer::*;
pub use tcp_mux::*;
pub use tls::*;

pub const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// The keep alive `PING` interval of a connection that holds a stream open or waits on a long operation.
pub const KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(25);
