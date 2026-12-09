//! Test seams for the end-to-end tests of a client against a server of another wire version or ALPN, compiled only with
//! the `e2e-test` feature. `NAK_E2E_WIRE_VERSION` sets the wire version of the server, and `NAK_E2E_ALPN` of
//! `nak-transport` its ALPN.

use std::env;
use std::sync::OnceLock;

const WIRE_VERSION_VARIABLE: &str = "NAK_E2E_WIRE_VERSION";

static WIRE_VERSION: OnceLock<Option<u8>> = OnceLock::new();

pub(crate) fn read_wire_version() -> Option<u8> {
    *WIRE_VERSION.get_or_init(|| env::var(WIRE_VERSION_VARIABLE).ok()?.parse().ok())
}
