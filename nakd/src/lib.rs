//! `nak/1` server over QUIC and TLS 1.3 over TCP, usable as the standalone binary or embedded in a Rust host.
//! Startup validates the delegation and preloads signed `.nak` apps before launching the `mio` I/O and worker pools.
//!
//! Dynamic requests resolve across three backends in precedence order. An `--upstream` gateway forwards plain `nak/1`
//! calls over TCP or Unix sockets for a matched app slug and optional path prefix. Programmatic `Router` handlers
//! answer `.query`, `.action`, and `.stream` routes on dedicated router threads. Unmatched `QUERY` and `STREAM` calls
//! on a known app fall through to static files inside the served folder. A `--static` prefix of an app serves its files
//! beside the upstream of that app. `nakd/README.md` in the repository holds the wire of an upstream backend.
//!
//! Public entry points in reading order begin with `run` for the command line, followed by `ServeOptions`, `KeyFiles`,
//! `ServerLimits`, `Site`, and `Server` for embedded startup, and `run_backend`, `BackendOptions`, and
//! `Server::start_backend` for serving a `Router` as an isolated backend behind `nakd --upstream`. Programmatic
//! handlers use `Router`, `Request`, `Reply`, `AppError`, `StreamWriter`, and `SendError`, alongside the re-exported
//! `Bytes` and `CONTENT_*` constants.
#![deny(unsafe_code)]
#![deny(missing_docs)]
#![cfg_attr(all(test, loom), allow(dead_code, unused_imports))]
#![warn(clippy::indexing_slicing)]

#[cfg(all(feature = "e2e-test", not(debug_assertions)))]
compile_error!("the e2e-test feature serves the end-to-end tests of nak and does not build in a release");

mod catalog;
mod cli;
mod core;
mod io_loop;
mod limits;
mod log;
mod os;
mod request_log;
mod router;
mod startup;
mod static_files;
mod stream;
mod sync;
mod upstream;

#[cfg(test)]
mod counting_allocator;
#[cfg(feature = "e2e-test")]
mod e2e;
#[cfg(all(any(test, fuzzing), not(loom)))]
#[doc(hidden)]
pub mod fuzz;
#[cfg(any(test, fuzzing))]
mod test_support;

pub use bytes::Bytes;
pub use cli::{run, run_backend};
pub use io_loop::Server;
pub use nak_abi::wire::{CONTENT_BYTES, CONTENT_JSON, CONTENT_POD, CONTENT_POSTCARD, CONTENT_UTF8};
pub use router::{AppError, Reply, Request, Router};
pub use startup::{BackendOptions, KeyFiles, ServeOptions, ServerLimits, Site};
pub use stream::{SendError, StreamWriter};
