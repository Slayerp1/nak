use std::net::IpAddr;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use nak_abi::delegation::{DelegationSan, parse_delegation_cert};
use nak_abi::nak_file::NakHeader;
use nak_pack::{build_delegation, derive_pubkey, format_pubkey_hex};

use super::*;
use crate::limits::SharedLimits;
use crate::test_support::{
    NOW, OTHER_KEY, PUBLISHER_KEY, SERVER_KEY, TempDir, build_image, build_one_file, build_rotated_image,
    build_rotated_key, build_test_sizing,
};

const NOT_AFTER: u64 = NOW + 30 * SECS_PER_DAY;

#[test]
fn a_loopback_bind_signs_a_dev_delegation_for_the_loopback_names() {
    let fixture = Fixture::new("dev");
    let site = fixture.prepare(&["127.0.0.1"], fixture.publisher_key(), NOW).unwrap();
    assert!(site.is_dev());
    assert_eq!(site.port, DEFAULT_DEV_PORT);
    let delegation = parse_delegation_cert(&site.cert_der).unwrap();
    assert_eq!(delegation.sans(), LOOPBACK_SANS);
    assert_eq!(delegation.publisher_pubkey, derive_pubkey(&PUBLISHER_KEY));
    assert_eq!(delegation.server_pubkey, derive_pubkey(&site.server_seed));
    assert_eq!((delegation.not_before, delegation.not_after), (0, NO_EXPIRATION_SECS));
    let key = format_pubkey_hex(&derive_pubkey(&PUBLISHER_KEY));
    assert_eq!(
        site.format_links(9001),
        [
            format!("nak://127.0.0.1:9001/?nak-key={key}"),
            format!("nak://127.0.0.1:9001/hello?nak-key={key}"),
        ]
    );

    let site = fixture
        .prepare(&["::1", "192.168.1.5", "127.0.0.1"], fixture.publisher_key(), NOW)
        .unwrap();
    let delegation = parse_delegation_cert(&site.cert_der).unwrap();
    assert_eq!(
        delegation.sans(),
        [&LOOPBACK_SANS[..], &[DelegationSan::Ipv4([192, 168, 1, 5])]].concat()
    );
    assert!(site.format_links(9000)[0].starts_with("nak://[::1]:9000/?nak-key="));

    let lan = ["10.0.0.1", "10.0.0.2", "10.0.0.3", "10.0.0.4", "10.0.0.5", "10.0.0.6"];
    let site = fixture.prepare(&lan, fixture.publisher_key(), NOW).unwrap();
    assert_eq!(parse_delegation_cert(&site.cert_der).unwrap().sans().len(), lan.len());
    let crowded = [&lan[..], &["127.0.0.1"]].concat();
    assert_eq!(
        fixture.prepare(&crowded, fixture.publisher_key(), NOW).err().as_deref(),
        Some("dev delegation includes 9 SAN entries, exceeding the maximum of 8")
    );
}

#[test]
fn a_loopback_private_ula_or_shared_address_is_a_local_network_address() {
    let ip = |text: &str| text.parse::<IpAddr>().unwrap();
    for text in [
        "100.64.0.1",
        "100.127.255.255",
        "172.31.0.1",
        "fd12::1",
        "::ffff:10.0.0.1",
    ] {
        assert!(is_local_network_address(ip(text)), "{text}");
    }
    for text in ["100.128.0.1", "172.32.0.1", "2001:db8::1"] {
        assert!(!is_local_network_address(ip(text)), "{text}");
    }
}

#[test]
fn a_delegation_outside_loopback_is_production_and_a_key_takes_only_dev_binds() {
    let fixture = Fixture::new("production");
    let sans = [DelegationSan::Dns("nak.example"), DelegationSan::Ipv4([203, 0, 113, 5])];
    let cert = build_cert(&PUBLISHER_KEY, derive_pubkey(&SERVER_KEY), NOW - 60, NOT_AFTER, &sans);
    for binds in [
        &["0.0.0.0"][..],
        &["::"],
        &["203.0.113.5"],
        &["127.0.0.1", "::"],
        &["10.0.1.5"],
        &["127.0.0.1", "fd12::1"],
    ] {
        let site = fixture.prepare(binds, fixture.write_delegation(&cert), NOW).unwrap();
        assert!(!site.is_dev(), "{binds:?}");
        assert_eq!(site.port, DEFAULT_PORT, "{binds:?}");
        assert!(site.format_links(443)[0].starts_with("nak://nak.example:443/?nak-key="));
        assert!(site.notices().is_empty(), "{:?}", site.notices());
    }
    let site = fixture
        .prepare(&["127.0.0.1"], fixture.write_delegation(&cert), NOW)
        .unwrap();
    assert!(site.is_dev());
    let printed = format!("{site:?}");
    assert!(
        printed.starts_with("Site {") && !printed.contains(&format!("{SERVER_KEY:?}")),
        "{printed}"
    );

    let lan = fixture.prepare(&["10.0.1.5"], fixture.publisher_key(), NOW).unwrap();
    assert!(lan.is_dev());
    assert_eq!(lan.port, DEFAULT_DEV_PORT);
    for binds in [&["0.0.0.0"][..], &["127.0.0.1", "203.0.113.5"]] {
        let error = fixture.prepare(binds, fixture.publisher_key(), NOW).err().unwrap();
        assert!(
            error.starts_with("--key is only allowed on loopback or LAN binds"),
            "{error}"
        );
        assert!(error.contains("--bind 192.168.x.y --key dev.key"), "{error}");
        assert!(
            error.contains("--delegation <cert.der> with --server-key <server.key>"),
            "{error}"
        );
    }
}

#[test]
fn a_delegation_that_fails_a_startup_check_stops_the_startup() {
    let fixture = Fixture::new("refusals");
    let sans = [DelegationSan::Dns("nak.example")];
    let server = derive_pubkey(&SERVER_KEY);
    let valid = build_cert(&PUBLISHER_KEY, server, NOW - 60, NOT_AFTER, &sans);
    let mut forged = valid.clone();
    let last = forged.len() - 1;
    forged[last] ^= 1;
    let rows: [(&str, Vec<u8>, u64, &[&str]); 5] = [
        (
            "an expired delegation",
            valid.clone(),
            NOT_AFTER,
            &["2026-12-27 00:00 UTC", "nak-pack delegate"],
        ),
        (
            "a delegation before its start",
            valid.clone(),
            NOW - 61,
            &["2026-11-26 23:59 UTC"],
        ),
        ("a broken publisher signature", forged, NOW, &["publisher signature"]),
        (
            "the publisher key as the server key",
            build_cert(
                &PUBLISHER_KEY,
                derive_pubkey(&PUBLISHER_KEY),
                NOW - 60,
                NOT_AFTER,
                &sans,
            ),
            NOW,
            &["the publisher key as the server key"],
        ),
        (
            "another server key",
            build_cert(&PUBLISHER_KEY, derive_pubkey(&OTHER_KEY), NOW - 60, NOT_AFTER, &sans),
            NOW,
            &["--server-key does not match"],
        ),
    ];
    for (name, cert, now, fragments) in rows {
        let error = fixture
            .prepare(&["0.0.0.0"], fixture.write_delegation(&cert), now)
            .err()
            .unwrap_or_else(|| panic!("{name} starts"));
        for fragment in fragments {
            assert!(error.contains(fragment), "{name}: {error}");
        }
    }

    let inside = KeyFiles::Delegation {
        cert: fixture.keys.write("cert.der", &valid),
        server_key: fixture.site.write("server.key", &SERVER_KEY),
    };
    let error = fixture.prepare(&["0.0.0.0"], inside, NOW).err().unwrap();
    assert!(error.contains("inside the served folder"), "{error}");

    let soon = build_cert(&PUBLISHER_KEY, server, NOW - 60, NOW + 3 * SECS_PER_DAY, &sans);
    let site = fixture
        .prepare(&["0.0.0.0"], fixture.write_delegation(&soon), NOW)
        .unwrap();
    assert!(
        site.notices()
            .iter()
            .any(|notice| notice.contains("2026-11-30 00:00 UTC") && notice.contains("in 3 days")),
        "{:?}",
        site.notices()
    );

    let site = fixture
        .prepare(
            &["127.0.0.1"],
            KeyFiles::Publisher(fixture.site.write("dev.key", &PUBLISHER_KEY)),
            NOW,
        )
        .unwrap();
    assert!(
        site.notices()
            .iter()
            .any(|notice| notice.contains("--key") && notice.contains("inside the served folder")),
        "{:?}",
        site.notices()
    );
}

#[test]
fn a_delegation_without_expiry_starts_without_a_notice_and_checks_its_expiry_within_a_year() {
    let fixture = Fixture::new("no-expiry");
    let cert = build_cert(
        &PUBLISHER_KEY,
        derive_pubkey(&SERVER_KEY),
        0,
        NO_EXPIRATION_SECS,
        &[DelegationSan::Dns("nak.example")],
    );
    for (binds, keys) in [
        (["0.0.0.0"], fixture.write_delegation(&cert)),
        (["127.0.0.1"], fixture.publisher_key()),
    ] {
        let site = fixture.prepare(&binds, keys, NOW).unwrap();
        assert_eq!(site.not_after, NO_EXPIRATION_SECS, "{binds:?}");
        assert!(site.notices().is_empty(), "{:?}", site.notices());
    }
    let limits = ServerLimits::default();
    let shared = SharedLimits::new(limits, &build_test_sizing(&limits), NO_EXPIRATION_SECS, NOW);
    let now = Instant::now();
    let next_check = shared.find_next_housekeeping_at(now, NOW).unwrap();
    assert!(next_check <= now + Duration::from_secs(365 * SECS_PER_DAY));
    assert!(shared.run_housekeeping(now, NOW).is_empty());
}

#[test]
fn the_images_of_a_folder_and_of_a_single_file_pass_their_signature_and_publisher() {
    let fixture = Fixture::new("images");
    let mut broken = build_image(&PUBLISHER_KEY, None);
    broken[size_of::<NakHeader>()] ^= 1;

    let single = |name: &str, image: &[u8]| {
        let path = fixture.keys.write(name, image);
        prepare_target(path, &["127.0.0.1"], fixture.publisher_key(), NOW)
    };
    let image = build_image(&PUBLISHER_KEY, None);
    let site = single("MyApp.nak", &image).unwrap();
    assert_eq!(site.format_links(9000).len(), 1);
    assert!(site.format_links(9000)[0].contains(":9000/?nak-key="));
    for name in [".nak", "..nak", "...nak"] {
        let error = single(name, &image).err().unwrap_or_else(|| panic!("{name} starts"));
        assert!(error.starts_with("invalid file name"), "{name}: {error}");
    }
    let error = single("broken.nak", &broken).err().unwrap();
    assert!(error.contains("broken.nak"), "{error}");
    let error = single("other.nak", &build_image(&OTHER_KEY, None)).err().unwrap();
    assert!(error.contains("other.nak"), "{error}");

    fixture.site.write("other.nak", &build_image(&OTHER_KEY, None));
    let error = fixture
        .prepare(&["127.0.0.1"], fixture.publisher_key(), NOW)
        .err()
        .unwrap();
    assert!(error.contains("other.nak"), "{error}");
}

#[test]
fn a_rotated_key_file_signs_a_leaf_with_its_chain_and_a_file_cut_inside_its_chain_is_refused() {
    let rotated = build_rotated_key();
    let fixture = RotatedFixture::new("rotated-key");
    let genesis = format_pubkey_hex(&derive_pubkey(&PUBLISHER_KEY));
    let site = fixture
        .prepare(&["127.0.0.1"], KeyFiles::Publisher(fixture.rotated_key()))
        .unwrap();
    let delegation = parse_delegation_cert(&site.cert_der).unwrap();
    assert_eq!(delegation.key_chain, rotated.key_chain());
    assert_eq!(delegation.publisher_pubkey, rotated.identity.active);
    let links = site.format_links(9000);
    assert!(
        links.len() == 2 && links.iter().all(|link| link.ends_with(&genesis)),
        "{links:?}"
    );

    let sans = [DelegationSan::Dns("nak.example")];
    let build_rotated_cert = |server: [u8; 32]| {
        build_delegation_with_chain(
            &rotated.seed,
            7,
            NOW - 60,
            NOT_AFTER,
            server,
            &sans,
            rotated.key_chain(),
        )
        .unwrap()
    };
    let delegation = |name: &str, cert: &[u8], server_key: PathBuf| KeyFiles::Delegation {
        cert: fixture.keys.write(name, cert),
        server_key,
    };
    let server = fixture.keys.write("server.key", &SERVER_KEY);
    let cert = build_rotated_cert(derive_pubkey(&SERVER_KEY));
    assert!(
        fixture
            .prepare(&["0.0.0.0"], delegation("cert.der", &cert, server))
            .is_ok()
    );

    let cut = fixture
        .keys
        .write("cut.key", &fixture.rotated_bytes[..fixture.rotated_bytes.len() - 1]);
    let genesis_as_server = build_rotated_cert(derive_pubkey(&PUBLISHER_KEY));
    let rows = [
        (
            "a key file cut inside its chain",
            KeyFiles::Publisher(cut),
            "invalid key",
        ),
        (
            "a rotated key file as --server-key",
            delegation("rotated-server.der", &cert, fixture.rotated_key()),
            "expected 32 bytes, got",
        ),
        (
            "the genesis key of the chain as the server key",
            delegation(
                "genesis-server.der",
                &genesis_as_server,
                fixture.keys.write("genesis.key", &PUBLISHER_KEY),
            ),
            "the publisher key as the server key",
        ),
    ];
    for (name, keys, fragment) in rows {
        let error = fixture
            .prepare(&["127.0.0.1"], keys)
            .err()
            .unwrap_or_else(|| panic!("{name} starts"));
        assert!(error.contains(fragment), "{name}: {error}");
    }
}

#[test]
fn a_folder_with_another_key_chain_than_the_delegation_stops_the_startup_with_the_name_of_the_file() {
    let fixture = RotatedFixture::new("mixed-chains");
    let genesis = fixture.keys.write("publisher.key", &PUBLISHER_KEY);
    let error = fixture
        .prepare(&["127.0.0.1"], KeyFiles::Publisher(genesis.clone()))
        .err()
        .unwrap();
    assert!(
        error.contains("hello.nak") && error.contains("different keys of one publisher"),
        "an app with a chain behind a leaf without one: {error}"
    );

    let unrotated = TempDir::create("mixed-chains-unrotated");
    unrotated.write("index.nak", &build_image(&PUBLISHER_KEY, None));
    let error = prepare_target(
        unrotated.path().to_owned(),
        &["127.0.0.1"],
        KeyFiles::Publisher(fixture.rotated_key()),
        NOW,
    )
    .err()
    .unwrap();
    assert!(
        error.contains("index.nak"),
        "an app without a chain behind a leaf with one: {error}"
    );

    fixture.site.write("old.nak", &build_image(&PUBLISHER_KEY, Some("old")));
    let error = fixture
        .prepare(&["127.0.0.1"], KeyFiles::Publisher(fixture.rotated_key()))
        .err()
        .unwrap();
    assert!(
        error.contains("old.nak"),
        "a folder that mixes the old and the new signing key: {error}"
    );
}

#[test]
fn the_sizing_fits_the_open_file_limit_and_grows_with_the_flags() {
    let small = ServerLimits::default();
    let tiny = ServerLimits {
        max_memory_bytes: 64 << 20,
        max_connections: 100,
        ..ServerLimits::default()
    };
    let large = ServerLimits {
        max_memory_bytes: 32 << 30,
        max_connections: 65_536,
        max_connections_per_ip: 512,
        ..ServerLimits::default()
    };
    let with_sockets = |limits: ServerLimits, count: usize| ServerLimits {
        max_upstream_sockets: Some(count),
        ..limits
    };
    let floors = ServerSizing::calculate(&small, 1, 1, 1, None, 0, 0, 0).unwrap();
    let rows = [
        (tiny, 1, 1, None, 0, 0),
        (small, 1, 1, None, 2, 0),
        (small, 2, 8, Some(1_048_576), 8, 0),
        (small, 1, 8, Some(1024), 0, 0),
        (small, 1, 4, Some(256), 4, 0),
        (large, 2, 64, Some(524_288), 16, 0),
        (large, 2, 64, Some(65_536), 0, 0),
        (large, 1, 64, None, 32, 0),
        (tiny, 1, 1, None, 0, 1),
        (small, 2, 8, Some(1_048_576), 8, 2),
        (small, 1, 8, Some(1024), 0, 1),
        (small, 1, 4, Some(512), 4, 3),
        (large, 2, 64, Some(65_536), 0, 1),
        (with_sockets(small, 8192), 1, 8, None, 0, 1),
        (with_sockets(tiny, MIN_UPSTREAM_SOCKETS), 1, 1, None, 0, 1),
        (with_sockets(small, 60_000), 1, 8, Some(16_384), 0, 1),
        (with_sockets(large, 200_000), 2, 64, Some(1_048_576), 16, 2),
    ];
    for (limits, binds, workers, open_file_limit, router_workers, upstreams) in rows {
        let row = format!("{limits:?} {binds} {workers} {open_file_limit:?} {router_workers} {upstreams}");
        let calculate = |open_file_limit| {
            ServerSizing::calculate(
                &limits,
                binds,
                workers,
                workers,
                open_file_limit,
                router_workers,
                upstreams,
                0,
            )
        };
        let sizing = calculate(open_file_limit).unwrap_or_else(|error| panic!("{row} {error}"));
        let unbounded = calculate(None).unwrap();
        assert_eq!(
            sizing.format_notices()[0].contains("router thread"),
            router_workers > 0,
            "{row}"
        );
        assert_eq!(unbounded.max_links, limits.max_connections, "{row}");
        let wanted_sockets = if upstreams > 0 {
            limits
                .max_upstream_sockets
                .unwrap_or(limits.max_connections.max(BASE_UPSTREAM_SOCKETS))
        } else {
            0
        };
        assert_eq!(unbounded.max_upstream_sockets, wanted_sockets, "{row}");
        if upstreams > 0 && limits.max_upstream_sockets.is_none() {
            let named = ServerLimits {
                max_upstream_sockets: Some(wanted_sockets),
                ..limits
            };
            assert_eq!(
                ServerSizing::calculate(
                    &named,
                    binds,
                    workers,
                    workers,
                    open_file_limit,
                    router_workers,
                    upstreams,
                    0
                )
                .unwrap(),
                sizing,
                "{row} the default count sizes as the flag that names it"
            );
        }
        let idle_per_thread = if upstreams > 0 {
            (IDLE_UPSTREAM_SOCKETS / workers).max(MIN_IDLE_UPSTREAM_SOCKETS)
        } else {
            0
        };
        let idle = upstreams * workers * idle_per_thread;
        assert_eq!(sizing.idle_upstream_sockets, idle_per_thread, "{row}");
        assert_eq!(
            sizing.format_notices()[0].contains(&format!("upstream sockets ({idle} idle)")),
            upstreams > 0,
            "{row}"
        );
        if upstreams > 0 {
            assert!(sizing.max_upstream_sockets >= MIN_UPSTREAM_SOCKETS, "{row}");
        } else {
            assert_eq!(
                calculate(open_file_limit).unwrap(),
                ServerSizing::calculate(&limits, binds, workers, workers, open_file_limit, router_workers, 0, 0)
                    .unwrap(),
                "{row}"
            );
        }
        assert!(unbounded.max_open_files >= floors.max_open_files, "{row}");
        assert!(sizing.ticket_capacity >= floors.ticket_capacity, "{row}");
        assert!(sizing.expected_token_uses >= floors.expected_token_uses, "{row}");
        assert!(sizing.max_links >= MIN_LINKS, "{row}");
        assert!(sizing.max_open_files >= MIN_OPEN_FILES, "{row}");
        assert!(
            (MIN_DISK_WORKERS..=MAX_DISK_WORKERS).contains(&sizing.disk_workers),
            "{row}"
        );
        let Some(limit) = open_file_limit else {
            continue;
        };
        let opened = sizing.max_links
            + sizing.max_open_files
            + sizing.max_upstream_sockets
            + idle
            + workers * (2 + 2 * binds)
            + 3;
        assert!(opened as u64 <= limit, "{row}");
        let in_full = if limit >= sizing.wanted_fds as u64 {
            sizing
        } else {
            let is_socket_cut = sizing.max_upstream_sockets < wanted_sockets;
            assert!(sizing.max_links < limits.max_connections || is_socket_cut, "{row}");
            let notices = sizing.format_notices();
            assert_eq!(notices.len(), 2, "{row}");
            assert!(notices[1].contains(&sizing.wanted_fds.to_string()), "{row}");
            assert!(notices[1].contains(NOFILE_HINT), "{row}");
            let socket_cut = format!(
                "{} of the {wanted_sockets} upstream sockets",
                sizing.max_upstream_sockets
            );
            assert_eq!(notices[1].contains(&socket_cut), is_socket_cut, "{row} {notices:?}");
            calculate(Some(sizing.wanted_fds as u64)).unwrap()
        };
        assert_eq!(
            (in_full.max_links, in_full.max_open_files, in_full.max_upstream_sockets),
            (
                unbounded.max_links,
                unbounded.max_open_files,
                unbounded.max_upstream_sockets
            ),
            "{row}"
        );
        assert_eq!(in_full.format_notices().len(), 1, "{row}");
    }

    let small_sizing = ServerSizing::calculate(&small, 1, 64, 64, None, 0, 0, 0).unwrap();
    let large_sizing = ServerSizing::calculate(&large, 1, 64, 64, None, 0, 0, 0).unwrap();
    assert!(large_sizing.max_open_files > small_sizing.max_open_files);
    assert!(large_sizing.ticket_capacity > small_sizing.ticket_capacity);
    assert!(large_sizing.expected_token_uses > small_sizing.expected_token_uses);
    assert_eq!(
        (floors.disk_workers, large_sizing.disk_workers),
        (MIN_DISK_WORKERS, MAX_DISK_WORKERS)
    );

    let error = ServerSizing::calculate(&small, 1, 8, 8, Some(100), 0, 0, 0).unwrap_err();
    let in_full = ServerSizing::calculate(&small, 1, 8, 8, None, 0, 0, 0).unwrap();
    assert!(error.contains(&in_full.wanted_fds.to_string()), "{error}");
    assert!(error.contains(NOFILE_HINT), "{error}");
    assert!(!error.contains("upstream"), "{error}");
    let error = ServerSizing::calculate(&small, 1, 8, 8, Some(100), 0, 1, 0).unwrap_err();
    let in_full = ServerSizing::calculate(&small, 1, 8, 8, None, 0, 1, 0).unwrap();
    assert!(error.contains(&in_full.wanted_fds.to_string()), "{error}");
    assert!(error.contains("16 upstream sockets"), "{error}");
}

#[test]
fn the_upstream_socket_flag_needs_an_upstream_and_a_count_of_at_least_16() {
    let fixture = Fixture::new("upstream-sockets");
    let prepare = |count: usize, upstreams: &[&str]| {
        let options = ServeOptions {
            target: fixture.site.path().to_owned(),
            binds: vec![IpAddr::from([127, 0, 0, 1])],
            port: None,
            keys: fixture.publisher_key(),
            limits: ServerLimits {
                max_upstream_sockets: Some(count),
                ..ServerLimits::default()
            },
            upstreams: upstreams.iter().map(|text| (*text).to_owned()).collect(),
            statics: Vec::new(),
            log_requests: false,
        };
        Site::prepare(&options, NOW).err()
    };
    assert_eq!(
        prepare(64, &[]),
        Some("--max-upstream-sockets needs at least one --upstream".to_owned())
    );
    assert_eq!(prepare(MIN_UPSTREAM_SOCKETS, &["127.0.0.1:9001"]), None);
    assert_eq!(
        prepare(MIN_UPSTREAM_SOCKETS - 1, &["127.0.0.1:9001"]),
        Some(format!(
            "--max-upstream-sockets must be at least {MIN_UPSTREAM_SOCKETS}"
        ))
    );
    assert_eq!(
        prepare(0, &["127.0.0.1:9001"]),
        Some("--max-upstream-sockets must be greater than 0".to_owned())
    );
}

// Catches two prefixes of one app that both claim a path, and a prefix whose app has no upstream that hides its folder
#[test]
fn a_static_prefix_needs_an_unprefixed_upstream_of_its_app_and_refuses_an_overlap() {
    let fixture = Fixture::new("statics");
    let prepare = |upstreams: &[&str], statics: &[&str]| {
        let options = ServeOptions {
            target: fixture.site.path().to_owned(),
            binds: vec![IpAddr::from([127, 0, 0, 1])],
            port: None,
            keys: fixture.publisher_key(),
            limits: ServerLimits::default(),
            upstreams: upstreams.iter().map(|text| (*text).to_owned()).collect(),
            statics: statics.iter().map(|text| (*text).to_owned()).collect(),
            log_requests: false,
        };
        Site::prepare(&options, NOW).err()
    };
    let hello = ["hello=127.0.0.1:9001"];
    let rows: [(&[&str], &[&str], &str); 7] = [
        (
            &hello,
            &["hello:/photos", "hello:/photos/big"],
            "--static 'hello:/photos/big' overlaps the prefix '/photos' of the app 'hello'",
        ),
        (
            &hello,
            &["hello:/photos/big", "hello:/photos"],
            "--static 'hello:/photos' overlaps the prefix '/photos/big' of the app 'hello'",
        ),
        (
            &hello,
            &["hello:/photos", "hello:/photos"],
            "overlaps the prefix '/photos'",
        ),
        (
            &[],
            &["hello:/photos"],
            "--static 'hello:/photos' needs --upstream hello=<addr> without a prefix",
        ),
        (
            &["hello:/api=127.0.0.1:9001"],
            &["hello:/photos"],
            "needs --upstream hello=<addr> without a prefix",
        ),
        (
            &hello,
            &["/photos"],
            "--static '/photos' needs --upstream <addr> without a prefix",
        ),
        (&hello, &["hello:/.git"], "a segment that the static reader refuses"),
    ];
    for (upstreams, statics, reason) in rows {
        let error = prepare(upstreams, statics).unwrap_or_else(|| panic!("{statics:?}"));
        assert!(error.contains(reason), "{statics:?} {error}");
    }
    let both = ["127.0.0.1:9001", "hello=127.0.0.1:9002"];
    assert_eq!(prepare(&both, &["/photos", "hello:/photos", "hello:/photosx"]), None);
}

// Catches a `--static` prefix of a one file app, whose indexed assets answer from the file already and whose other paths
// under the prefix the flag would take from the upstream
#[test]
fn a_static_prefix_of_an_app_served_from_a_one_file_stops_the_startup() {
    let fixture = Fixture::new("one-file-static");
    let gallery = build_one_file(&PUBLISHER_KEY, "gallery", &[("/photos/a.txt", b"in the file")]);
    fixture.site.write("gallery.nak", &gallery);
    let prepare = |statics: &[&str]| {
        let options = ServeOptions {
            target: fixture.site.path().to_owned(),
            binds: vec![IpAddr::from([127, 0, 0, 1])],
            port: None,
            keys: fixture.publisher_key(),
            limits: ServerLimits::default(),
            upstreams: vec!["gallery=127.0.0.1:9001".to_owned(), "hello=127.0.0.1:9002".to_owned()],
            statics: statics.iter().map(|text| (*text).to_owned()).collect(),
            log_requests: false,
        };
        Site::prepare(&options, NOW).err()
    };
    let error = prepare(&["gallery:/photos"]).expect("the one file app refuses its prefix");
    assert!(
        error.contains("--static 'gallery:/photos' names a prefix of the app 'gallery', a one file"),
        "{error}"
    );
    assert_eq!(prepare(&["hello:/photos"]), None);
}

// Catches a server that leaves the open file of each one file app out of the files it needs at once
#[test]
fn the_open_file_of_each_one_file_app_counts_among_the_files_a_server_holds() {
    let fixture = Fixture::new("one-file-sizing");
    fixture.site.write(
        "gallery.nak",
        &build_one_file(&PUBLISHER_KEY, "gallery", &[("/a.txt", b"a")]),
    );
    fixture.site.write(
        "notes.nak",
        &build_one_file(&PUBLISHER_KEY, "notes", &[("/b.txt", b"b")]),
    );
    let site = fixture.prepare(&["127.0.0.1"], fixture.publisher_key(), NOW).unwrap();
    assert_eq!(site.count_one_files(), 2);
    let limits = ServerLimits::default();
    let without = ServerSizing::calculate(&limits, 1, 2, 2, None, 0, 0, 0).unwrap();
    let with = ServerSizing::calculate(&limits, 1, 2, 2, None, 0, 0, site.count_one_files()).unwrap();
    assert_eq!(with.wanted_fds, without.wanted_fds + 2 * FDS_PER_ONE_FILE);
    let limit = Some(without.wanted_fds as u64);
    let fitted = ServerSizing::calculate(&limits, 1, 2, 2, limit, 0, 0, 2).unwrap();
    assert!(fitted.max_open_files < without.max_open_files || fitted.max_links < without.max_links);
}

#[test]
fn the_upstream_socket_count_sets_the_stream_share_and_the_share_of_an_ip() {
    let build_shared = |count: Option<usize>| {
        let limits = ServerLimits {
            max_upstream_sockets: count,
            ..ServerLimits::default()
        };
        let sizing = ServerSizing::calculate(&limits, 1, 2, 2, None, 0, 1, 0).unwrap();
        SharedLimits::new(limits, &sizing, NOW + 3600, NOW)
    };
    let named = build_shared(Some(8192));
    let default = build_shared(None);
    assert_eq!(
        (named.max_upstream_sockets(), default.max_upstream_sockets()),
        (8192, DEFAULT_MAX_CONNECTIONS)
    );
    assert_eq!(named.ip_upstream_cap(), 2 * default.ip_upstream_cap());
    let share = default.ip_upstream_cap() as u128;
    let expected = (usize::MAX as u128 * share / DEFAULT_MAX_CONNECTIONS as u128) as usize;
    assert_eq!(
        build_shared(Some(usize::MAX)).ip_upstream_cap(),
        expected,
        "a count without an open file limit to fit it keeps the share of an IP"
    );
    let mut streams = Vec::new();
    while let Ok(Some(slot)) = named.try_acquire_upstream_socket(None, true) {
        streams.push(slot);
    }
    assert_eq!(streams.len(), 8192 - 8192 / 8, "the streams stop at seven eighths");
    assert!(
        matches!(named.try_acquire_upstream_socket(None, false), Ok(Some(_))),
        "a unary op takes the eighth kept for it"
    );
}

#[test]
fn a_folder_without_an_app_starts_with_a_warning() {
    let fixture = Fixture::new("no-app");
    let empty = TempDir::create("no-app-site");
    let site = prepare_target(empty.path().to_owned(), &["127.0.0.1"], fixture.publisher_key(), NOW).unwrap();
    let warning = format!("warning: {} holds no app to serve", empty.path().display());
    assert!(site.notices().contains(&warning), "{:?}", site.notices());
}

struct Fixture {
    site: TempDir,
    keys: TempDir,
}

impl Fixture {
    fn new(label: &str) -> Self {
        let site = TempDir::create(&format!("{label}-site"));
        site.write("index.nak", &build_image(&PUBLISHER_KEY, None));
        site.write("hello.nak", &build_image(&PUBLISHER_KEY, Some("hello")));
        let keys = TempDir::create(&format!("{label}-keys"));
        keys.write("publisher.key", &PUBLISHER_KEY);
        keys.write("server.key", &SERVER_KEY);
        Self { site, keys }
    }

    fn write_delegation(&self, cert: &[u8]) -> KeyFiles {
        KeyFiles::Delegation {
            cert: self.keys.write("cert.der", cert),
            server_key: self.keys.path().join("server.key"),
        }
    }

    fn publisher_key(&self) -> KeyFiles {
        KeyFiles::Publisher(self.keys.path().join("publisher.key"))
    }

    fn prepare(&self, binds: &[&str], keys: KeyFiles, now: u64) -> Result<Site, String> {
        prepare_target(self.site.path().to_owned(), binds, keys, now)
    }
}

struct RotatedFixture {
    site: TempDir,
    keys: TempDir,
    rotated_bytes: Vec<u8>,
}

impl RotatedFixture {
    fn new(label: &str) -> Self {
        let rotated = build_rotated_key();
        let site = TempDir::create(&format!("{label}-site"));
        site.write("index.nak", &build_rotated_image(&rotated, None));
        site.write("hello.nak", &build_rotated_image(&rotated, Some("hello")));
        let keys = TempDir::create(&format!("{label}-keys"));
        let rotated_bytes = [rotated.seed.as_slice(), &rotated.chain].concat();
        keys.write("rotated.key", &rotated_bytes);
        Self {
            site,
            keys,
            rotated_bytes,
        }
    }

    fn rotated_key(&self) -> PathBuf {
        self.keys.path().join("rotated.key")
    }

    fn prepare(&self, binds: &[&str], keys: KeyFiles) -> Result<Site, String> {
        prepare_target(self.site.path().to_owned(), binds, keys, NOW)
    }
}

fn prepare_target(target: PathBuf, binds: &[&str], keys: KeyFiles, now: u64) -> Result<Site, String> {
    let options = ServeOptions {
        target,
        binds: binds.iter().map(|bind| bind.parse::<IpAddr>().unwrap()).collect(),
        port: None,
        keys,
        limits: ServerLimits::default(),
        upstreams: Vec::new(),
        statics: Vec::new(),
        log_requests: false,
    };
    Site::prepare(&options, now)
}

fn build_cert(
    publisher: &[u8; 32],
    server: [u8; 32],
    not_before: u64,
    not_after: u64,
    sans: &[DelegationSan<'_>],
) -> Vec<u8> {
    build_delegation(publisher, 7, not_before, not_after, server, sans).unwrap()
}
