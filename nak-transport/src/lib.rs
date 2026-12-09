//! Shared `nak/1` TLS, QUIC, TCP credit mux, connect-racing state machines, and non-blocking UDP socket helpers.
//! Connections trust peers only through publisher-signed delegation leaves checked against a caller-supplied clock.
#![forbid(unsafe_code)]
#![warn(clippy::indexing_slicing)]

mod quic;
mod racer;
mod tcp_mux;
mod tls;
mod tls_mux;
mod trust;
mod udp_io;

#[cfg(any(test, fuzzing))]
#[doc(hidden)]
pub mod fuzz;
#[cfg(test)]
mod test_support;

use std::time::Duration;

pub use quinn_proto;

pub use quic::*;
pub use racer::*;
pub use tcp_mux::*;
pub use tls::*;
pub use tls_mux::*;
pub use trust::*;
pub use udp_io::*;

pub const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// Keep-alive `PING` interval for connections with open streams or long-running operations.
pub const KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(15);
