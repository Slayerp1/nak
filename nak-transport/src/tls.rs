//! TLS 1.3 configs, delegation certificate verifier, and single-use resumption ticket store for `nak/1`.
//! A peer is trusted for a target name only when the publisher key signed a valid delegation leaf for its server key.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use ed25519_dalek::{Signature, VerifyingKey};
use quinn_proto::TimeSource;
use rustls::client::Resumption;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::ring::default_provider;
use rustls::server::{NoServerSessionStorage, StoresServerSessions};
use rustls::time_provider::TimeProvider;
use rustls::version::TLS13;
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, Error, PeerMisbehaved, ServerConfig,
    SignatureScheme,
};
use rustls_pki_types::{
    CertificateDer, IpAddr, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime,
};

use nak_abi::delegation::{
    DelegationError, DelegationSan, ParsedDelegation, parse_delegation_cert,
};
use nak_abi::rotation::ChainError;
use nak_abi::wire::ALPN_NAK_1;

use crate::{DelegationCheckError, verify_delegation};

/// Maximum lifetime `rustls` assigns to stateful TLS 1.3 tickets (24 hours).
pub(crate) const MAX_TICKET_TTL_SECS: u64 = 86_400;
/// PKCS#8 v1 DER prefix before a 32-byte Ed25519 seed (RFC 8410 without the optional public key).
const ED25519_PKCS8_V1_PREFIX: [u8; 16] = [
    0x30, 0x2E, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2B, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
];
const MIN_SESSION_SHARDS: usize = 16;
const TICKETS_PER_SHARD: usize = 1024;

pub trait Clock: TimeProvider + TimeSource {
    /// Unix seconds since 1970-01-01 UTC, or `None` if the clock is set before 1970.
    fn unix_secs(&self) -> Option<u64> {
        self.current_time().map(|time| time.as_secs())
    }
}

impl<T: TimeProvider + TimeSource> Clock for T {}

#[derive(Copy, Clone, Debug, Default)]
pub struct SystemClock;

impl TimeProvider for SystemClock {
    fn current_time(&self) -> Option<UnixTime> {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(UnixTime::since_unix_epoch)
    }
}

impl TimeSource for SystemClock {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PeerDelegationError {
    CertificateCount(usize),
    Delegation(DelegationError),
    NotValidAt(u64),
}

// @SECURITY `take` removes tickets atomically so each ticket resumes at most one connection across all server endpoints
pub struct ServerSessionStore {
    shards: Box<[Mutex<SessionShard>]>,
    shard_capacity: usize,
    delegation_not_after: u64,
    clock: Arc<dyn Clock>,
}

impl ServerSessionStore {
    pub fn new(delegation_not_after: u64, capacity: usize, clock: Arc<dyn Clock>) -> Self {
        // @PERF A shard holds about `TICKETS_PER_SHARD` tickets at every capacity, so its eviction and trim stay short
        let shard_count = capacity
            .div_ceil(TICKETS_PER_SHARD)
            .next_power_of_two()
            .clamp(MIN_SESSION_SHARDS, usize::from(u16::MAX) + 1);
        Self {
            shards: (0..shard_count).map(|_| Mutex::default()).collect(),
            shard_capacity: (capacity / shard_count).max(1),
            delegation_not_after,
            clock,
        }
    }
}

// @SECURITY Omit stored tickets from `Debug` output so resumption secrets are not logged
impl fmt::Debug for ServerSessionStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerSessionStore")
            .field("shard_capacity", &self.shard_capacity)
            .field("delegation_not_after", &self.delegation_not_after)
            .finish_non_exhaustive()
    }
}

impl StoresServerSessions for ServerSessionStore {
    // Rejects new tickets once the delegation expires and caps every ticket at `delegation_not_after`,
    // since resumed sessions reuse the leaf from the ticket.
    fn put(&self, key: Vec<u8>, value: Vec<u8>) -> bool {
        let Some(now) = self.clock.unix_secs() else {
            return false;
        };
        if now >= self.delegation_not_after {
            return false;
        }
        let expires_at = now
            .saturating_add(MAX_TICKET_TTL_SECS)
            .min(self.delegation_not_after);
        lock_shard(&self.shards, &key).insert(key, value, expires_at, self.shard_capacity);
        true
    }

    // TLS 1.3 resumption uses single-use `take`.
    fn get(&self, _key: &[u8]) -> Option<Vec<u8>> {
        None
    }

    fn take(&self, key: &[u8]) -> Option<Vec<u8>> {
        let now = self.clock.unix_secs();
        let ticket = lock_shard(&self.shards, key).tickets.remove(key)?;
        now.is_some_and(|now| now < ticket.expires_at)
            .then_some(ticket.value)
    }

    fn can_cache(&self) -> bool {
        self.clock
            .unix_secs()
            .is_some_and(|now| now < self.delegation_not_after)
    }
}

/// Builds a server TLS 1.3 config for the TCP fallback (stateless, zero resumption tickets, zero early data).
pub fn build_server_tls_config(
    cert_der: Vec<u8>,
    server_seed: &[u8; 32],
    clock: Arc<dyn Clock>,
) -> Result<Arc<ServerConfig>, Error> {
    let mut config = build_leaf_server_config(cert_der, server_seed, clock)?;
    config.session_storage = Arc::new(NoServerSessionStorage {});
    config.send_tls13_tickets = 0;
    config.max_early_data_size = 0;
    Ok(Arc::new(config))
}

/// Builds a client TLS 1.3 config for the TCP fallback (session resumption and early data disabled).
pub fn build_client_tls_config(
    expected_publisher_key: Option<[u8; 32]>,
    clock: Arc<dyn Clock>,
) -> Result<Arc<ClientConfig>, Error> {
    let mut config = build_delegation_client_config(expected_publisher_key, clock)?;
    config.resumption = Resumption::disabled();
    config.enable_early_data = false;
    Ok(Arc::new(config))
}

// @SECURITY Resumed sessions reuse the certificate from their ticket, so re-checking bounds resumptions by `not_after`
pub fn read_peer_delegation<'a>(
    certs: &'a [CertificateDer<'_>],
    now_secs: u64,
) -> Result<ParsedDelegation<'a>, PeerDelegationError> {
    let [leaf] = certs else {
        return Err(PeerDelegationError::CertificateCount(certs.len()));
    };
    let delegation = parse_delegation_cert(leaf).map_err(PeerDelegationError::Delegation)?;
    if !delegation.is_valid_at(now_secs) {
        return Err(PeerDelegationError::NotValidAt(now_secs));
    }
    Ok(delegation)
}

pub(crate) fn build_server_quic_tls_config(
    cert_der: Vec<u8>,
    server_seed: &[u8; 32],
    sessions: Arc<ServerSessionStore>,
    clock: Arc<dyn Clock>,
) -> Result<Arc<ServerConfig>, Error> {
    let mut config = build_leaf_server_config(cert_der, server_seed, clock)?;
    config.session_storage = sessions;
    // Clients maintain one connection per origin and spend at most one ticket, avoiding unused tickets in the store
    config.send_tls13_tickets = 1;
    config.max_early_data_size = u32::MAX;
    Ok(Arc::new(config))
}

pub(crate) fn build_client_quic_tls_config(
    expected_publisher_key: Option<[u8; 32]>,
    clock: Arc<dyn Clock>,
) -> Result<Arc<ClientConfig>, Error> {
    let mut config = build_delegation_client_config(expected_publisher_key, clock)?;
    config.resumption = Resumption::in_memory_sessions(1);
    config.enable_early_data = true;
    Ok(Arc::new(config))
}

pub(crate) fn wrap_ed25519_pkcs8(seed: &[u8; 32]) -> PrivateKeyDer<'static> {
    let mut der = Vec::with_capacity(ED25519_PKCS8_V1_PREFIX.len() + seed.len());
    der.extend_from_slice(&ED25519_PKCS8_V1_PREFIX);
    der.extend_from_slice(seed);
    PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(der))
}

#[derive(Debug)]
struct DelegationCertVerifier {
    expected_publisher_key: Option<[u8; 32]>,
}

impl ServerCertVerifier for DelegationCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        if !intermediates.is_empty() {
            return Err(Error::InvalidCertificate(CertificateError::BadEncoding));
        }
        let verified = verify_delegation(end_entity, now.as_secs()).map_err(|error| {
            Error::InvalidCertificate(match error {
                DelegationCheckError::Malformed(_)
                | DelegationCheckError::InvalidPublisherKey
                | DelegationCheckError::InvalidKeyChain(ChainError::InvalidKey) => {
                    CertificateError::BadEncoding
                }
                DelegationCheckError::BadSignature | DelegationCheckError::InvalidKeyChain(_) => {
                    CertificateError::BadSignature
                }
                DelegationCheckError::NotYetValid { .. } => CertificateError::NotValidYet,
                DelegationCheckError::Expired { .. } => CertificateError::Expired,
            })
        })?;
        if !is_named_by(&verified.delegation, server_name) {
            return Err(Error::InvalidCertificate(CertificateError::NotValidForName));
        }
        // @SECURITY `?nak-key=` names the genesis key, so a link keeps proving a publisher across its rotations
        if self
            .expected_publisher_key
            .is_some_and(|key| key != verified.identity.genesis)
        {
            return Err(Error::InvalidCertificate(CertificateError::UnknownIssuer));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(Error::InvalidCertificate(CertificateError::BadSignature))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        if dss.scheme != SignatureScheme::ED25519 {
            return Err(Error::PeerMisbehaved(
                PeerMisbehaved::SignedHandshakeWithUnadvertisedSigScheme,
            ));
        }
        let delegation = parse_delegation_cert(cert)
            .map_err(|_| Error::InvalidCertificate(CertificateError::BadEncoding))?;
        let server = VerifyingKey::from_bytes(&delegation.server_pubkey)
            .map_err(|_| Error::InvalidCertificate(CertificateError::BadEncoding))?;
        let signature = Signature::from_slice(dss.signature())
            .map_err(|_| Error::InvalidCertificate(CertificateError::BadSignature))?;
        server
            .verify_strict(message, &signature)
            .map_err(|_| Error::InvalidCertificate(CertificateError::BadSignature))?;
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

/// Tickets of one shard and their insertion order, where `take` leaves the entry of a taken ticket behind.
#[derive(Default)]
struct SessionShard {
    tickets: HashMap<Vec<u8>, StoredTicket>,
    order: VecDeque<Vec<u8>>,
}

impl SessionShard {
    fn insert(&mut self, key: Vec<u8>, value: Vec<u8>, expires_at: u64, capacity: usize) {
        if !self.tickets.contains_key(&key) {
            while self.tickets.len() >= capacity
                && let Some(oldest) = self.order.pop_front()
            {
                self.tickets.remove(&oldest);
            }
        }
        let ticket = StoredTicket { value, expires_at };
        if self.tickets.insert(key.clone(), ticket).is_none() {
            self.order.push_back(key);
        }
        if self.order.len() >= 2 * capacity {
            let tickets = &self.tickets;
            self.order.retain(|key| tickets.contains_key(key));
        }
    }
}

struct StoredTicket {
    value: Vec<u8>,
    expires_at: u64,
}

fn build_leaf_server_config(
    cert_der: Vec<u8>,
    server_seed: &[u8; 32],
    clock: Arc<dyn Clock>,
) -> Result<ServerConfig, Error> {
    let mut config = ServerConfig::builder_with_details(Arc::new(default_provider()), clock)
        .with_protocol_versions(&[&TLS13])?
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(cert_der)],
            wrap_ed25519_pkcs8(server_seed),
        )?;
    config.alpn_protocols = vec![ALPN_NAK_1.to_vec()];
    Ok(config)
}

fn build_delegation_client_config(
    expected_publisher_key: Option<[u8; 32]>,
    clock: Arc<dyn Clock>,
) -> Result<ClientConfig, Error> {
    let verifier = Arc::new(DelegationCertVerifier {
        expected_publisher_key,
    });
    let mut config = ClientConfig::builder_with_details(Arc::new(default_provider()), clock)
        .with_protocol_versions(&[&TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    config.alpn_protocols = vec![ALPN_NAK_1.to_vec()];
    config.enable_sni = true;
    Ok(config)
}

fn is_named_by(delegation: &ParsedDelegation<'_>, server_name: &ServerName<'_>) -> bool {
    delegation
        .sans()
        .iter()
        .any(|san| match (san, server_name) {
            (DelegationSan::Dns(name), ServerName::DnsName(dns)) => {
                name.eq_ignore_ascii_case(dns.as_ref())
            }
            (DelegationSan::Ipv4(octets), ServerName::IpAddress(IpAddr::V4(address))) => {
                octets == address.as_ref()
            }
            (DelegationSan::Ipv6(octets), ServerName::IpAddress(IpAddr::V6(address))) => {
                octets == address.as_ref()
            }
            _ => false,
        })
}

/// Selects a shard from the first two bytes of the random `rustls` ticket identifier.
fn lock_shard<'a>(shards: &'a [Mutex<SessionShard>], key: &[u8]) -> MutexGuard<'a, SessionShard> {
    let prefix = match key {
        [first, second, ..] => u16::from_le_bytes([*first, *second]),
        _ => 0,
    };
    shards[usize::from(prefix) % shards.len()]
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests;
