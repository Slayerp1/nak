use std::io::{ErrorKind, Read};
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::{env, fs};

use rustls::pki_types::CertificateDer;
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::{CertifiedKey, Signer, SigningKey};
use rustls::version::TLS13;
use rustls::{ServerConfig, ServerConnection, SignatureAlgorithm, SignatureScheme, StreamOwned};
use socket2::{Domain, Protocol, Socket, Type};

use nak_abi::delegation::DelegationSan;
use nak_abi::nak_file::{EnvelopeError, HeaderError};
use nak_abi::rotation::{MAX_KEY_ROTATIONS, PublisherIdentity};
use nak_abi::wire::{ERR_BUSY, ERR_WIRE_VERSION_BASE};
use nak_abi::{ABI_VERSION, MIN_ABI_VERSION};
use nak_pack::{build_delegation, derive_pubkey};
use nak_transport::{Clock, SystemClock, ValidityRefusal, build_server_tls_config};

use super::test_support::{
    LocalServer, Relay, SECS_PER_DAY, bind_port_pair, bind_silent_port, build_host_pin, build_pin, connect_client,
    create_folder, format_link_at, pipe_tcp, wait_for_event,
};
use super::*;
use crate::sandbox::test_support::{
    NOP, TEST_KEY, add_sym_hash, build_rotated_key, counted_loop_image, rotate_image, sign_code,
};

mod calls;
mod prefetch;
mod soak;
mod streams;

const CORPUS_VARIABLE: &str = "NAK_FUZZ_CORPUS";

type FuzzTarget<'a> = (&'a str, &'a dyn Fn(&[u8]));
type SeededTarget = (&'static str, &'static dyn Fn(&[u8]), fn() -> Vec<(String, Vec<u8>)>);

#[test]
fn a_second_load_resumes_in_0rtt_and_a_server_that_lost_the_connection_takes_the_load_on_a_new_race() {
    let image = counted_loop_image(1);
    let folder = create_folder("early", &[("index.nak", &image)]);
    let mut first = LocalServer::start(&folder.path, &TEST_KEY);
    let relay = Relay::start(first.port());
    let link = format_link_at(relay.port(), "/", Some(&derive_pubkey(&TEST_KEY)));
    let remote = RemoteAddress::parse(&link).unwrap();
    let (net, loads) = connect_client(Transports::QUIC_ONLY);
    let load = |ticket: u64| {
        net.load(&remote, None, ticket);
        let (received, kind) = wait_for_event(&loads);
        assert_eq!(received, ticket);
        let NetEventKind::Load(Ok(Fetched::App(fetched))) = kind else {
            panic!("load {ticket} fails");
        };
        assert_eq!(fetched.body, image);
        fetched.sent_early
    };
    assert!(!load(1), "the first load sends its request on 1-RTT");
    net.close_connections();
    assert!(load(2), "the second load resumes in 0-RTT");
    let second = LocalServer::start(&folder.path, &TEST_KEY);
    relay.forward_to(second.port());
    first.stop();
    assert!(
        !load(3),
        "the load races again to a server that does not hold the ticket, so its request goes on 1-RTT"
    );
}

#[test]
fn the_fallback_to_tcp_runs_after_the_300_ms_of_a_silent_udp_port() {
    let image = counted_loop_image(1);
    let folder = create_folder("fallback", &[("index.nak", &image)]);
    let server = LocalServer::start(&folder.path, &TEST_KEY);
    let (silent_udp, listener) = bind_silent_port();
    let port = listener.local_addr().unwrap().port();
    let has_forwarded = Arc::new(AtomicBool::new(false));
    forward_tcp(listener, server.port(), Arc::clone(&has_forwarded));
    let link = format_link_at(port, "/", Some(&derive_pubkey(&TEST_KEY)));
    let (net, loads) = connect_client(Transports::BOTH);
    net.load(&RemoteAddress::parse(&link).unwrap(), None, 1);
    let (_, kind) = wait_for_event(&loads);
    let NetEventKind::Load(Ok(Fetched::App(fetched))) = kind else {
        panic!("the load fails over TCP");
    };
    assert_eq!(fetched.body, image);
    assert!(has_forwarded.load(Ordering::Relaxed));
    assert!(
        fetched.load.timings.connect_us >= 300_000.0,
        "TCP connected after {} us",
        fetched.load.timings.connect_us
    );
    drop(silent_udp);
}

#[test]
fn an_image_past_512_kb_loads_over_each_transport_through_the_credit_the_client_returns() {
    let image = sign_code(&vec![NOP; 200 * 1024]);
    assert!(image.len() > 512 * 1024);
    let folder = create_folder("large", &[("index.nak", &image)]);
    let server = LocalServer::start(&folder.path, &TEST_KEY);
    for transports in [Transports::TCP_ONLY, Transports::QUIC_ONLY] {
        let (net, loads) = connect_client(transports);
        net.load(&server.parse_link("/"), None, 1);
        let (_, kind) = wait_for_event(&loads);
        let NetEventKind::Load(Ok(Fetched::App(fetched))) = kind else {
            panic!("{transports:?} fails the large image");
        };
        assert!(fetched.body == image, "{transports:?}");
    }
}

#[test]
fn a_folder_without_index_answers_the_root_with_its_catalog_and_a_missing_app_with_not_found() {
    let image = counted_loop_image(1);
    let folder = create_folder("catalog", &[("hello.nak", &image)]);
    let server = LocalServer::start(&folder.path, &TEST_KEY);
    let (net, loads) = connect_client(Transports::BOTH);
    net.load(&server.parse_link("/"), None, 1);
    let (_, kind) = wait_for_event(&loads);
    let NetEventKind::Load(Ok(Fetched::Catalog(catalog))) = kind else {
        panic!("the root of a folder without index.nak gives its catalog");
    };
    assert_eq!(catalog.publisher.id.genesis, derive_pubkey(&TEST_KEY));
    let slugs: Vec<_> = catalog.apps.iter().map(|app| app.path.as_str()).collect();
    assert_eq!(slugs, ["hello"]);
    assert_eq!(catalog.apps[0].size, image.len() as u32);
    net.load(&server.parse_link("/absent"), None, 2);
    let (_, kind) = wait_for_event(&loads);
    assert!(matches!(kind, NetEventKind::Load(Err(LoadError::NotFound))));
}

#[test]
fn localhost_resolves_on_a_lookup_thread_to_its_loopback_addresses_and_loads() {
    let image = counted_loop_image(1);
    let folder = create_folder("localhost", &[("index.nak", &image)]);
    let server = LocalServer::start(&folder.path, &TEST_KEY);
    let link = server
        .format_link("/", Some(&derive_pubkey(&TEST_KEY)))
        .replace("127.0.0.1", "localhost");
    let (net, loads) = connect_client(Transports::BOTH);
    net.load(&RemoteAddress::parse(&link).unwrap(), None, 1);
    let (_, kind) = wait_for_event(&loads);
    assert!(
        matches!(kind, NetEventKind::Load(Ok(Fetched::App(ref fetched))) if fetched.body == image),
        "{link}"
    );
}

#[test]
fn the_root_app_answers_the_symbol_table_beside_index_nak() {
    let table = b"00010000 4 nak_render\n".to_vec();
    let image = add_sym_hash(counted_loop_image(1), &table);
    let folder = create_folder("symbols", &[("index.nak", &image), ("index.sym", &table)]);
    let server = LocalServer::start(&folder.path, &TEST_KEY);
    let (net, loads) = connect_client(Transports::BOTH);
    let remote = server.parse_link("/docs/page");
    net.load(&remote, None, 1);
    let (_, kind) = wait_for_event(&loads);
    let NetEventKind::Load(Ok(Fetched::App(fetched))) = kind else {
        panic!("the root app loads");
    };
    assert_eq!(fetched.load.slug, "");
    let other = build_pin([0x5c; 32]);
    net.fetch_symbols(&remote, Some(other), &fetched.load.slug, 3);
    let (ticket, kind) = wait_for_event(&loads);
    assert_eq!(ticket, 3);
    assert!(matches!(kind, NetEventKind::Symbols(None)));
    net.fetch_symbols(&remote, None, &fetched.load.slug, 2);
    let (ticket, kind) = wait_for_event(&loads);
    assert_eq!(ticket, 2);
    assert!(matches!(kind, NetEventKind::Symbols(Some(ref found)) if *found == table));
}

#[test]
fn an_expired_delegation_fails_each_transport_with_the_date_it_expired() {
    let folder = create_folder("expired", &[("index.nak", &counted_loop_image(1))]);
    let server = LocalServer::start_expired(&folder.path, &TEST_KEY);
    for transports in [Transports::BOTH, Transports::QUIC_ONLY, Transports::TCP_ONLY] {
        let (net, loads) = connect_client(transports);
        net.load(&server.parse_link("/"), None, 1);
        let (_, kind) = wait_for_event(&loads);
        assert!(
            matches!(
                kind,
                NetEventKind::Load(Err(LoadError::Validity(ValidityRefusal::Expired { .. })))
            ),
            "{transports:?}"
        );
    }
}

#[test]
fn a_tcp_server_that_does_not_select_nak_1_is_refused() {
    let server_key = [0x33; 32];
    let now = SystemClock.unix_secs().unwrap();
    let cert = build_delegation(
        &TEST_KEY,
        5,
        now - 60,
        now + SECS_PER_DAY,
        derive_pubkey(&server_key),
        &[DelegationSan::Ipv4([127, 0, 0, 1])],
    )
    .unwrap();
    let mut config = (*build_server_tls_config(cert, &server_key, Arc::new(SystemClock)).unwrap()).clone();
    config.alpn_protocols.clear();
    let config = Arc::new(config);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        let Ok((socket, _)) = listener.accept() else {
            return;
        };
        let mut stream = StreamOwned::new(ServerConnection::new(config).unwrap(), socket);
        let _ = stream.conn.complete_io(&mut stream.sock);
        let _ = stream.read(&mut [0; 64]);
    });
    let (net, loads) = connect_client(Transports::TCP_ONLY);
    net.load(
        &RemoteAddress::parse(&format_link_at(port, "/", None)).unwrap(),
        None,
        1,
    );
    let (_, kind) = wait_for_event(&loads);
    assert!(matches!(kind, NetEventKind::Load(Err(LoadError::NoNakProtocol))));
}

// Catches a reset of another server version read as a truncated answer, a reset of the version of this nak offered as
// an update, and an older server offered an update of nak
#[test]
fn a_reset_in_the_wire_version_range_names_the_version_of_the_server() {
    let reset = |version: u8| LoadError::from_reset(u64::from(ERR_WIRE_VERSION_BASE + u32::from(version)));
    assert_eq!(reset(2), LoadError::WireVersion { server_version: 2 });
    assert!(reset(2).needs_newer_nak());
    assert_eq!(reset(0), LoadError::WireVersion { server_version: 0 });
    assert!(!reset(0).needs_newer_nak());
    assert!(matches!(reset(NAK1_WIRE_VERSION), LoadError::Protocol(_)));
    assert_eq!(LoadError::from_reset(u64::from(ERR_BUSY)), LoadError::Truncated);
}

// Catches a web server, whose key signs with no scheme that nak offers, read as a bare TLS failure
#[test]
fn a_tcp_server_without_an_ed25519_key_reads_as_a_web_server() {
    let config = ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_protocol_versions(&[&TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(EcdsaServerCert));
    let config = Arc::new(config);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        let Ok((socket, _)) = listener.accept() else {
            return;
        };
        let mut stream = StreamOwned::new(ServerConnection::new(config).unwrap(), socket);
        let _ = stream.conn.complete_io(&mut stream.sock);
    });
    let (net, loads) = connect_client(Transports::TCP_ONLY);
    net.load(
        &RemoteAddress::parse(&format_link_at(port, "/", None)).unwrap(),
        None,
        1,
    );
    let (_, kind) = wait_for_event(&loads);
    let NetEventKind::Load(result) = kind else {
        panic!("the load ends in a load event");
    };
    assert_eq!(result.err(), Some(LoadError::NotNakServer));
}

// Catches a load of a closed port that does not end in the refusal of the OS, and a check of that text in English only
#[test]
fn a_port_without_a_server_fails_the_load_with_the_refusal_of_its_tcp_connect() {
    let (silent_udp, refusing_tcp) = bind_refusing_port();
    let port = silent_udp.local_addr().unwrap().port();
    let refusal = TcpStream::connect(("127.0.0.1", port)).unwrap_err();
    assert_eq!(refusal.kind(), ErrorKind::ConnectionRefused);
    let (net, loads) = connect_client(Transports::BOTH);
    net.load(
        &RemoteAddress::parse(&format_link_at(port, "/", None)).unwrap(),
        None,
        1,
    );
    let (_, kind) = wait_for_event(&loads);
    let NetEventKind::Load(Err(LoadError::Connect(reason))) = kind else {
        panic!("the load of a closed port fails to connect");
    };
    assert_eq!(reason, refusal.to_string());
    drop((silent_udp, refusing_tcp));
}

#[test]
fn a_cancelled_load_leaves_without_a_result() {
    let (silent_udp, listener) = bind_silent_port();
    let link = format_link_at(listener.local_addr().unwrap().port(), "/", None);
    let remote = RemoteAddress::parse(&link).unwrap();
    let (net, loads) = connect_client(Transports::QUIC_ONLY);
    net.load(&remote, None, 1);
    net.cancel(1);
    net.load(&remote, None, 2);
    let (ticket, kind) = wait_for_event(&loads);
    assert_eq!(ticket, 2);
    assert!(
        matches!(kind, NetEventKind::Load(Err(LoadError::Unanswered))),
        "the QUIC error of a client without TCP"
    );
    drop((silent_udp, listener));
}

#[test]
fn a_load_after_the_network_thread_ended_fails_at_once_and_a_cancel_does_not_start_the_thread() {
    let (silent_udp, listener) = bind_silent_port();
    let link = format_link_at(listener.local_addr().unwrap().port(), "/", None);
    let remote = RemoteAddress::parse(&link).unwrap();
    let (mut net, loads) = connect_client(Transports::QUIC_ONLY);
    net.cancel(1);
    assert!(net.worker.get().is_none());
    net.load(&remote, None, 1);
    if let Some(Some(worker)) = Arc::get_mut(&mut net.worker).and_then(OnceLock::get_mut) {
        worker.stop();
    }
    net.load(&remote, None, 2);
    let (ticket, kind) = wait_for_event(&loads);
    assert_eq!(ticket, 2);
    assert!(matches!(kind, NetEventKind::Load(Err(LoadError::Io(_)))));
    drop((silent_udp, listener));
}

// Catches a pin that keeps the next visit of a run off 0-RTT, since the pin of a host is the key the ticket was issued for
#[test]
fn a_second_load_pinned_to_the_key_of_the_server_resumes_in_0rtt() {
    let image = counted_loop_image(1);
    let folder = create_folder("pinned-early", &[("index.nak", &image)]);
    let server = LocalServer::start(&folder.path, &TEST_KEY);
    let remote = RemoteAddress::parse(&server.format_link("/", None)).unwrap();
    let (net, loads) = connect_client(Transports::QUIC_ONLY);
    let pin = build_pin(derive_pubkey(&TEST_KEY));
    let load = |pin: Option<PinExpectation>, ticket: u64| {
        net.load(&remote, pin, ticket);
        let (_, kind) = wait_for_event(&loads);
        let NetEventKind::Load(Ok(Fetched::App(fetched))) = kind else {
            panic!("load {ticket} fails");
        };
        fetched.sent_early
    };
    assert!(!load(None, 1));
    net.close_connections();
    assert!(load(Some(pin), 2));
}

// Catches a link of the genesis key that a rotated server fails, a link of its signing key that passes, a saved key
// position that an older chain or a fork passes, and a resumed visit that skips the keys between the saved position and
// the leaf of its ticket
#[test]
fn a_rotated_server_proves_its_genesis_key_and_the_saved_key_position_before_a_request_leaves() {
    let key = build_rotated_key(MAX_KEY_ROTATIONS as u8);
    let image = rotate_image(&counted_loop_image(1), &key);
    let folder = create_folder("rotated", &[("index.nak", &image)]);
    let server = LocalServer::start_rotated(&folder.path, &key);
    let unlinked = RemoteAddress::parse(&server.format_link("/", None)).unwrap();
    let signing_link = server.format_link("/", Some(&key.identity.active));
    let signing_link = RemoteAddress::parse(&signing_link).unwrap();
    let once = build_rotated_key(1).identity;
    let fork = PublisherIdentity {
        active: [0x77; 32],
        ..once
    };
    let ahead = PublisherIdentity {
        chain_len: key.identity.chain_len + 1,
        ..key.identity
    };
    let expect = |position| PinExpectation::new(Some(build_host_pin(key.identity.genesis)), position);
    for transports in [Transports::QUIC_ONLY, Transports::TCP_ONLY] {
        let (net, loads) = connect_client(transports);
        let load = |remote: &RemoteAddress, pin: Option<PinExpectation>, ticket: u64| {
            net.load(remote, pin, ticket);
            match wait_for_event(&loads).1 {
                NetEventKind::Load(Ok(Fetched::App(fetched))) => Ok(fetched),
                NetEventKind::Load(Err(error)) => Err(error),
                _ => panic!("load {ticket} answers with an app or an error"),
            }
        };
        let fetched = load(&server.parse_link("/"), None, 1).unwrap();
        assert_eq!(fetched.publisher, key.identity, "{transports:?}");
        assert_eq!(
            load(&signing_link, None, 2).err(),
            Some(LoadError::KeyMismatch),
            "{transports:?}"
        );
        for (position, is_downgrade) in [(ahead, Some(true)), (fork, Some(false)), (once, None)] {
            let loaded = load(&unlinked, expect(Some(position)), 3);
            let refused = is_downgrade.map(|is_downgrade| LoadError::KeyPositionConflict {
                saved_signing_key: position.active,
                shown: key.identity,
                is_downgrade,
            });
            assert_eq!(loaded.err(), refused, "{transports:?} at {position:?}");
        }
    }

    let (net, loads) = connect_client(Transports::QUIC_ONLY);
    let load = |pin: Option<PinExpectation>, ticket: u64| {
        net.load(&unlinked, pin, ticket);
        let NetEventKind::Load(Ok(Fetched::App(fetched))) = wait_for_event(&loads).1 else {
            panic!("load {ticket} fails");
        };
        fetched.sent_early
    };
    assert!(!load(expect(Some(key.identity)), 1));
    net.close_connections();
    assert!(load(expect(Some(key.identity)), 2), "the saved position itself resumes");
    net.close_connections();
    assert!(
        !load(expect(Some(once)), 3),
        "an earlier position runs a full handshake"
    );
}

#[test]
fn every_corpus_input_passes_the_fuzz_targets_of_nak_host() {
    let seeded = list_seeded_targets();
    let targets: Vec<FuzzTarget> = [
        ("host_address", &crate::fuzz::check_address as &dyn Fn(&[u8])),
        ("host_job", &crate::fuzz::play_job),
        ("host_sqe", &crate::fuzz::play_sqes),
    ]
    .into_iter()
    .chain(seeded.iter().map(|&(target, check, _)| (target, check)))
    .collect();
    replay_corpus(&targets);
}

#[test]
fn the_seeds_of_the_host_targets_pass_their_fuzz_bodies() {
    for (target, check, build_seeds) in list_seeded_targets() {
        let seeds = build_seeds();
        assert!(!seeds.is_empty(), "{target} has seeds");
        for (name, data) in seeds {
            let outcome = panic::catch_unwind(AssertUnwindSafe(|| check(&data)));
            assert!(outcome.is_ok(), "{target} fails on its seed {name}");
        }
    }
}

#[test]
#[ignore]
fn write_the_seeds_of_the_host_targets() {
    let corpus = env::var_os(CORPUS_VARIABLE).expect("NAK_FUZZ_CORPUS names the corpus folder");
    for (target, _, build_seeds) in list_seeded_targets() {
        let folder = Path::new(&corpus).join(target);
        fs::create_dir_all(&folder).unwrap();
        for (name, data) in build_seeds() {
            fs::write(folder.join(format!("seed_{name}")), data).unwrap();
        }
    }
}

// Catches an app of a newer nak that reaches the person as the error of a broken image, and an image below the oldest ABI
// that asks for a newer nak
#[test]
fn an_image_of_a_newer_abi_asks_for_a_newer_nak() {
    let header = |error| NakVerifyError::Envelope(EnvelopeError::Header(error));
    let newer = [
        header(HeaderError::UnsupportedAbiVersion(ABI_VERSION + 1)),
        header(HeaderError::UnsupportedFlags(1)),
        NakVerifyError::Envelope(EnvelopeError::UnsupportedCriticalTag(0x8100)),
    ];
    for error in newer {
        assert!(error.needs_newer_nak(), "{error:?}");
        assert!(LoadError::Verify(error.clone()).needs_newer_nak(), "{error:?}");
        assert!(!LoadError::Verify(error).to_string().contains("Envelope"));
    }
    assert!(!header(HeaderError::UnsupportedAbiVersion(MIN_ABI_VERSION - 1)).needs_newer_nak());
    assert!(!header(HeaderError::BadMagic).needs_newer_nak());
}

// A TCP socket bound without listen refuses a connect, and its port stays out of every other bind until the test drops it
fn bind_refusing_port() -> (UdpSocket, Socket) {
    bind_port_pair(|port| {
        let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
        socket.bind(&SocketAddr::from(([127, 0, 0, 1], port)).into())?;
        Ok(socket)
    })
}

fn forward_tcp(listener: TcpListener, target: u16, has_forwarded: Arc<AtomicBool>) {
    thread::spawn(move || {
        let Ok((client, _)) = listener.accept() else {
            return;
        };
        let Ok(server) = TcpStream::connect(("127.0.0.1", target)) else {
            return;
        };
        has_forwarded.store(true, Ordering::Relaxed);
        pipe_tcp(client, server);
    });
}

fn list_seeded_targets() -> Vec<SeededTarget> {
    vec![
        (
            "host_verify_nak",
            &crate::fuzz::play_nak,
            crate::sandbox::fuzz::build_nak_seeds,
        ),
        (
            "host_mmu",
            &crate::fuzz::play_mmu,
            crate::sandbox::fuzz::build_mmu_seeds,
        ),
        (
            "host_pass0",
            &crate::fuzz::play_pass0,
            crate::sandbox::fuzz::build_pass0_seeds,
        ),
        (
            "host_images",
            &crate::fuzz::decode_image,
            crate::encoded_images::fuzz::build_image_seeds,
        ),
        (
            "host_http",
            &crate::fuzz::read_http_response,
            crate::net::http_fuzz::build_http_seeds,
        ),
        #[cfg(target_arch = "x86_64")]
        (
            "host_cpu_vs_jit",
            &crate::fuzz::compare_engines,
            crate::sandbox::fuzz::build_engine_seeds,
        ),
    ]
}

/// A missing or empty folder fails, so a renamed target is not skipped.
fn replay_corpus(targets: &[FuzzTarget]) {
    let Some(corpus) = env::var_os(CORPUS_VARIABLE) else {
        println!("{CORPUS_VARIABLE} is not set, so the corpus is not replayed");
        return;
    };
    for &(target, check) in targets {
        let folder = Path::new(&corpus).join(target);
        let entries =
            fs::read_dir(&folder).unwrap_or_else(|error| panic!("{} cannot be read: {error}", folder.display()));
        let mut count = 0;
        for entry in entries {
            let path = entry.unwrap().path();
            let data = fs::read(&path).unwrap();
            let outcome = panic::catch_unwind(AssertUnwindSafe(|| check(&data)));
            assert!(outcome.is_ok(), "{target} fails on {}", path.display());
            count += 1;
        }
        assert!(count > 0, "{} is empty", folder.display());
    }
}

#[derive(Debug)]
struct EcdsaServerCert;

impl ResolvesServerCert for EcdsaServerCert {
    fn resolve(&self, _hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let chain = vec![CertificateDer::from(vec![0])];
        Some(Arc::new(CertifiedKey::new(chain, Arc::new(EcdsaKey))))
    }
}

#[derive(Debug)]
struct EcdsaKey;

impl SigningKey for EcdsaKey {
    fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn Signer>> {
        assert!(
            !offered.contains(&SignatureScheme::ECDSA_NISTP256_SHA256),
            "{offered:?}"
        );
        None
    }

    fn algorithm(&self) -> SignatureAlgorithm {
        SignatureAlgorithm::ECDSA
    }
}
