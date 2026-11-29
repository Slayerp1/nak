//! `nak/1` server serving signed `.nak` apps and the routes of a `Router` over QUIC and TLS 1.3 over TCP.
//! Startup validates the server delegation and preloads verified apps before launching the `mio` I/O loop.
#![deny(unsafe_code)]

mod catalog;
mod cli;
mod core;
mod io_loop;
mod limits;
mod os;
mod router;
mod startup;
mod static_files;
mod stream;
mod upstream;

#[cfg(test)]
mod test_support;

pub use cli::run;
pub use io_loop::Server;
pub use nak_abi::wire::{CONTENT_BYTES, CONTENT_JSON, CONTENT_POD, CONTENT_POSTCARD, CONTENT_UTF8};
pub use router::{AppError, Reply, Request, Router};
pub use startup::{
    DEFAULT_MAX_CONNECTIONS, DEFAULT_MAX_CONNECTIONS_PER_IP, DEFAULT_MAX_HANDSHAKES_PER_IP,
    DEFAULT_MAX_MEMORY_MIB, KeyFiles, ServeOptions, ServerLimits, Site,
};
pub use stream::{SendError, StreamWriter};
