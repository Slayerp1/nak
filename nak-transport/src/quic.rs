//! Client and server `quinn-proto` QUIC configs for `nak/1`, enforcing client-opened bidirectional streams and flow caps.
//! Server endpoints sharing a config share one bounded address-token log and one single-use resumption ticket store.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use quinn_proto::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn_proto::{
    BloomTokenLog, ClientConfig, IdleTimeout, ServerConfig, TokenLog, TokenReuseError, TransportConfig, VarInt,
};

use nak_abi::wire::{MAX_STREAM_CHUNK_BYTES, MUX_INITIAL_REQ_STREAM_CREDIT, MUX_MAX_STREAMS};

use crate::{
    Clock, IDLE_TIMEOUT, RefusedValidity, ServerSessionStore, build_client_quic_tls_config,
    build_server_quic_tls_config,
};

/// Unacknowledged send window of a server connection until its handshake completes, and its floor after that.
pub const MIN_SERVER_SEND_WINDOW: u64 = 2 << 20;
/// Ceiling of the send window of a server connection, the bytes in flight of 2.5 Gbit/s over 120 ms.
pub const MAX_SERVER_SEND_WINDOW: u64 = 64 << 20;
/// Address-validation token Bloom filter bits per expected token use, split by `quinn-proto` between two period filters.
const TOKEN_LOG_BITS_PER_USE: u64 = 84;
/// Hashes for the 42 bits per use of one period filter, false positives near 2e-9 at the expected load.
const TOKEN_LOG_HASHES: u32 = 29;
/// Expected uses of one token log shard, where the switch of `quinn-proto` from a set to a Bloom filter took 4 ms.
const TOKEN_USES_PER_SHARD: u64 = 200_000;
/// Unacknowledged send window of a client connection, so an upload of 16 MiB leaves in one round trip with room for the
/// other requests of its Views.
const CLIENT_SEND_WINDOW: u64 = 64 << 20;
const RING_HOLDS_INITIAL_SUITE: &str = "ring provider includes TLS13_AES_128_GCM_SHA256 for QUIC Initial packets";

pub fn build_server_quic_config(
    cert_der: Vec<u8>,
    server_seed: &[u8; 32],
    sessions: Arc<ServerSessionStore>,
    expected_token_uses: u64,
    clock: Arc<dyn Clock>,
) -> Result<Arc<ServerConfig>, rustls::Error> {
    let tls = build_server_quic_tls_config(cert_der, server_seed, sessions, clock.clone())?;
    Ok(wrap_server_tls(tls, expected_token_uses, clock))
}

/// Callers keep one config per `(origin, expected_publisher_key)` so connections share one token store.
// @SECURITY `rustls` scopes ticket resumption to the verifier `Arc` that stored it, preventing cross-key resumption
pub fn build_client_quic_config(
    expected_publisher_key: Option<[u8; 32]>,
    clock: Arc<dyn Clock>,
    refused: Arc<RefusedValidity>,
) -> Result<ClientConfig, rustls::Error> {
    let tls = build_client_quic_tls_config(expected_publisher_key, clock, refused)?;
    Ok(wrap_client_tls(tls))
}

fn wrap_server_tls(
    tls: Arc<rustls::ServerConfig>,
    expected_token_uses: u64,
    clock: Arc<dyn Clock>,
) -> Arc<ServerConfig> {
    #[expect(
        clippy::expect_used,
        reason = "the ring provider of these configs holds TLS13_AES_128_GCM_SHA256 for QUIC Initial packets"
    )]
    let crypto = QuicServerConfig::try_from(tls).expect(RING_HOLDS_INITIAL_SUITE);
    let mut transport = TransportConfig::default();
    transport
        .max_concurrent_bidi_streams(VarInt::from_u32(MUX_MAX_STREAMS as u32))
        .max_concurrent_uni_streams(VarInt::from_u32(0))
        .stream_receive_window(VarInt::from_u32(MUX_INITIAL_REQ_STREAM_CREDIT))
        // @SECURITY The window of each request stream bounds the unread bytes of a connection, which `nakd` charges to
        // its address while a request half stays open without a reservation
        .receive_window(VarInt::MAX)
        .send_window(MIN_SERVER_SEND_WINDOW)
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
        .lifetime(Duration::from_secs(crate::MAX_TICKET_TTL_SECS))
        .log(Arc::new(ShardedTokenLog::new(expected_token_uses)));
    Arc::new(config)
}

fn wrap_client_tls(tls: Arc<rustls::ClientConfig>) -> ClientConfig {
    #[expect(
        clippy::expect_used,
        reason = "the ring provider of these configs holds TLS13_AES_128_GCM_SHA256 for QUIC Initial packets"
    )]
    let crypto = QuicClientConfig::try_from(tls).expect(RING_HOLDS_INITIAL_SUITE);
    let mut transport = TransportConfig::default();
    transport
        // Keep the connection window open so an unread stream in one View cannot stall other Views on the same origin
        .receive_window(VarInt::MAX)
        .stream_receive_window(VarInt::from_u32(MAX_STREAM_CHUNK_BYTES))
        .send_window(CLIENT_SEND_WINDOW)
        .max_concurrent_bidi_streams(VarInt::from_u32(0))
        .max_concurrent_uni_streams(VarInt::from_u32(0))
        .max_idle_timeout(Some(build_idle_timeout()))
        .keep_alive_interval(None)
        .datagram_receive_buffer_size(None);
    let mut config = ClientConfig::new(Arc::new(crypto));
    config.transport_config(Arc::new(transport));
    config
}

// @WORKAROUND `quinn-proto 0.11.19` fills each period filter as a set and rebuilds it as a Bloom filter under its lock,
// so one shared log of a large server stalls every worker for seconds, and shards of a fixed size keep that switch short.
// Remove once `BloomTokenLog` starts as a filter.
// Breaks if `quinn-proto` keeps the high 64 bits of the nonce, which pick the shard, since its entries then collide
struct ShardedTokenLog {
    shards: Box<[BloomTokenLog]>,
}

impl ShardedTokenLog {
    fn new(expected_token_uses: u64) -> Self {
        let shard_count = expected_token_uses.div_ceil(TOKEN_USES_PER_SHARD).max(1);
        let shard_uses = expected_token_uses.div_ceil(shard_count);
        let shard_bytes = shard_uses.saturating_mul(TOKEN_LOG_BITS_PER_USE) / 8;
        let shard_bytes = usize::try_from(shard_bytes).unwrap_or(usize::MAX);
        Self {
            shards: (0..shard_count)
                .map(|_| BloomTokenLog::new(shard_bytes, TOKEN_LOG_HASHES))
                .collect(),
        }
    }
}

impl TokenLog for ShardedTokenLog {
    fn check_and_insert(&self, nonce: u128, issued: SystemTime, lifetime: Duration) -> Result<(), TokenReuseError> {
        // `quinn-proto` keeps the low 64 bits of the random nonce in the filter, so the shard reads the high 64
        let shard = ((nonce >> 64) as u64 % self.shards.len() as u64) as usize;
        #[expect(clippy::indexing_slicing, reason = "shard is a remainder of shards.len()")]
        self.shards[shard].check_and_insert(nonce, issued, lifetime)
    }
}

fn build_idle_timeout() -> IdleTimeout {
    IdleTimeout::from(VarInt::from_u32(IDLE_TIMEOUT.as_millis() as u32))
}

#[cfg(test)]
mod tests;
