//! Client and server `quinn-proto` QUIC configs for `nak/1`, enforcing client-opened bidirectional streams and flow caps.
//! Server endpoints sharing a config share one bounded address-token log and one single-use resumption ticket store.

use std::sync::Arc;

use quinn_proto::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn_proto::{
    BloomTokenLog, ClientConfig, IdleTimeout, ServerConfig, TransportConfig, VarInt,
};

use nak_abi::wire::{
    MAX_STREAM_CHUNK_LEN, MUX_INITIAL_REQ_CONN_CREDIT, MUX_INITIAL_REQ_STREAM_CREDIT,
    MUX_MAX_STREAMS,
};

use crate::{
    Clock, IDLE_TIMEOUT, ServerSessionStore, build_client_quic_tls_config,
    build_server_quic_tls_config,
};

/// Address-validation token Bloom filter size (2 MiB, replacing `quinn-proto`'s 10 MiB default).
const TOKEN_LOG_BYTES: usize = 2 << 20;
const TOKEN_LOG_EXPECTED_HITS: u64 = 200_000;
/// Per-connection unacknowledged server send window (four client stream windows).
const SERVER_SEND_WINDOW: u64 = 2 << 20;
const RING_HOLDS_INITIAL_SUITE: &str =
    "ring provider includes TLS13_AES_128_GCM_SHA256 for QUIC Initial packets";

pub fn build_server_quic_config(
    cert_der: Vec<u8>,
    server_seed: &[u8; 32],
    sessions: Arc<ServerSessionStore>,
    clock: Arc<dyn Clock>,
) -> Result<Arc<ServerConfig>, rustls::Error> {
    let tls = build_server_quic_tls_config(cert_der, server_seed, sessions, clock.clone())?;
    Ok(wrap_server_tls(tls, clock))
}

/// Callers keep one config per `(origin, expected_publisher_key)` so connections share one token store.
// @SECURITY `rustls` scopes ticket resumption to the verifier `Arc` that stored it, preventing cross-key resumption
pub fn build_client_quic_config(
    expected_publisher_key: Option<[u8; 32]>,
    clock: Arc<dyn Clock>,
) -> Result<ClientConfig, rustls::Error> {
    let tls = build_client_quic_tls_config(expected_publisher_key, clock)?;
    Ok(wrap_client_tls(tls))
}

fn wrap_server_tls(tls: Arc<rustls::ServerConfig>, clock: Arc<dyn Clock>) -> Arc<ServerConfig> {
    let crypto = QuicServerConfig::try_from(tls).expect(RING_HOLDS_INITIAL_SUITE);
    let mut transport = TransportConfig::default();
    transport
        .max_concurrent_bidi_streams(VarInt::from_u32(MUX_MAX_STREAMS as u32))
        .max_concurrent_uni_streams(VarInt::from_u32(0))
        .stream_receive_window(VarInt::from_u32(MUX_INITIAL_REQ_STREAM_CREDIT))
        .receive_window(VarInt::from_u32(MUX_INITIAL_REQ_CONN_CREDIT))
        .send_window(SERVER_SEND_WINDOW)
        .max_idle_timeout(Some(build_idle_timeout()))
        .datagram_receive_buffer_size(None);
    let mut config = ServerConfig::with_crypto(Arc::new(crypto));
    config
        .transport_config(Arc::new(transport))
        .migration(false)
        .time_source(clock);
    // @SECURITY Issue one 24-hour `NEW_TOKEN` per connection (matching `MAX_TICKET_TTL_SECS`) so 0-RTT resumptions keep
    // their `iw10` first-RTT budget while bounding token retention on shared addresses
    config
        .validation_token
        .sent(1)
        .lifetime(std::time::Duration::from_secs(crate::MAX_TICKET_TTL_SECS))
        .log(Arc::new(BloomTokenLog::new_expected_items(
            TOKEN_LOG_BYTES,
            TOKEN_LOG_EXPECTED_HITS,
        )));
    Arc::new(config)
}

fn wrap_client_tls(tls: Arc<rustls::ClientConfig>) -> ClientConfig {
    let crypto = QuicClientConfig::try_from(tls).expect(RING_HOLDS_INITIAL_SUITE);
    let mut transport = TransportConfig::default();
    transport
        // Keep the connection window open so an unread stream in one View cannot stall other Views on the same origin
        .receive_window(VarInt::MAX)
        .stream_receive_window(VarInt::from_u32(MAX_STREAM_CHUNK_LEN))
        .max_concurrent_bidi_streams(VarInt::from_u32(0))
        .max_concurrent_uni_streams(VarInt::from_u32(0))
        .max_idle_timeout(Some(build_idle_timeout()))
        .keep_alive_interval(None)
        .datagram_receive_buffer_size(None);
    let mut config = ClientConfig::new(Arc::new(crypto));
    config.transport_config(Arc::new(transport));
    config
}

fn build_idle_timeout() -> IdleTimeout {
    IdleTimeout::from(VarInt::from_u32(IDLE_TIMEOUT.as_millis() as u32))
}

#[cfg(test)]
mod tests;
