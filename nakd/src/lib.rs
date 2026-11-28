//! `nak/1` server daemon serving signed `.nak` apps over QUIC and TLS 1.3 over TCP.
//! Startup validates the server delegation and preloads verified apps before launching the `mio` I/O loop.
#![deny(unsafe_code)]

mod catalog;
mod core;
mod io_loop;
mod limits;
mod os;
mod startup;
mod static_files;

#[cfg(test)]
mod test_support;

pub use io_loop::Server;
pub use startup::{
    DEFAULT_MAX_CONNECTIONS, DEFAULT_MAX_CONNECTIONS_PER_IP, DEFAULT_MAX_HANDSHAKES_PER_IP,
    DEFAULT_MAX_MEMORY_MIB, KeyFiles, ServeOptions, ServerLimits, Site,
};
