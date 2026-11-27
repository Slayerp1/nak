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

/// The bytes of the log of address tokens a server has seen, in place of the 10 MiB `quinn-proto` takes by default.
const TOKEN_LOG_BYTES: usize = 2 << 20;
const TOKEN_LOG_EXPECTED_HITS: u64 = 200_000;
/// The unacknowledged response bytes `nakd` keeps for one connection, four streams at the stream window of a client.
const SERVER_SEND_WINDOW: u64 = 2 << 20;
const RING_HOLDS_INITIAL_SUITE: &str =
    "the ring provider holds TLS13_AES_128_GCM_SHA256, the initial suite of QUIC";

pub fn build_server_quic_config(
    cert_der: Vec<u8>,
    server_seed: &[u8; 32],
    sessions: Arc<ServerSessionStore>,
    clock: Arc<dyn Clock>,
) -> Result<Arc<ServerConfig>, rustls::Error> {
    let tls = build_server_quic_tls_config(cert_der, server_seed, sessions, clock.clone())?;
    Ok(wrap_server_tls(tls, clock))
}

/// A caller keeps one config per origin and expected publisher key, so its connections share one store of tokens.
// @SECURITY `rustls` resumes a ticket only under the verifier `Arc` that stored it, and the config holds that `Arc`, so
// a ticket minted under another expected key does not resume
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
    config
        .validation_token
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
        // The connection window stays open, so a stream one View leaves unread does not stall another View of the origin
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
