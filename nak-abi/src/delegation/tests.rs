extern crate std;

use std::vec;
use std::vec::Vec;

use super::*;
use crate::rotation::{MAX_KEY_CHAIN_SIZE, ROTATION_LINK_SIZE};

const PUBLISHER: [u8; 32] = [0xA1; 32];
const SERVER: [u8; 32] = [0xB2; 32];
const SIGNATURE: [u8; 64] = [0xC3; 64];
const NOV_2026: u64 = 1_795_737_600;
const LAST_UTC_TIME: u64 = 2_524_607_999;
const LEAP_DAY_2028_NOON: u64 = 1_835_438_400;
const SANS: [DelegationSan<'static>; 8] = [
    DelegationSan::Dns("nak-labs.org"),
    DelegationSan::Ipv4([192, 0, 2, 1]),
    DelegationSan::Ipv6([0x20, 0x01, 0x0D, 0xB8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]),
    DelegationSan::Dns("xn--bcher-kva.example"),
    DelegationSan::Dns("localhost"),
    DelegationSan::Ipv4([127, 0, 0, 1]),
    DelegationSan::Ipv6([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]),
    DelegationSan::Dns("a-b.c0"),
];

#[test]
fn a_delegation_reads_back_every_field_and_matches_an_independent_encoding() {
    let windows: [(u64, u64, [&[u8]; 2]); 3] = [
        (
            NOV_2026,
            LAST_UTC_TIME,
            [b"261127000000Z", b"491231235959Z"],
        ),
        (
            LEAP_DAY_2028_NOON,
            LAST_UTC_TIME + 1,
            [b"280229120000Z", b"20500101000000Z"],
        ),
        (
            0,
            NO_EXPIRATION_SECS,
            [b"700101000000Z", b"99991231235959Z"],
        ),
    ];
    for san_count in 1..=MAX_DELEGATION_SANS {
        for (not_before, not_after, texts) in windows {
            let params = DelegationParams {
                serial: 0x80 << (8 * (san_count - 1)),
                not_before,
                not_after,
                publisher_pubkey: PUBLISHER,
                server_pubkey: SERVER,
                sans: &SANS[..san_count],
                key_chain: None,
            };
            let cert = build_cert(&params);
            let parsed = parse_delegation_cert(&cert).unwrap();
            assert_eq!(
                (parsed.serial, parsed.not_before, parsed.not_after),
                (params.serial, not_before, not_after)
            );
            assert_eq!(
                (parsed.publisher_pubkey, parsed.server_pubkey),
                (PUBLISHER, SERVER)
            );
            assert_eq!(
                (parsed.publisher_sig, parsed.sans()),
                (SIGNATURE, &SANS[..san_count])
            );
            let tbs = build_tbs_by_hand(&TbsParts::from_params(&params));
            assert_eq!(parsed.tbs_der, tbs.as_slice(), "{san_count} names");
            assert!(texts.iter().all(|text| contains(&cert, text)));
        }
    }
    let longest = "a".repeat(MAX_DNS_LABEL_LEN)
        + "."
        + &"b".repeat(63)
        + "."
        + &"c".repeat(63)
        + "."
        + &"d".repeat(61);
    let longest = [DelegationSan::Dns(&longest); MAX_DELEGATION_SANS];
    let mut longest_chain = vec![0; MAX_KEY_CHAIN_SIZE];
    longest_chain[..32].fill(1);
    for (link, key) in longest_chain[32..].chunks_mut(ROTATION_LINK_SIZE).zip(2..) {
        link[..32].fill(key);
    }
    longest_chain[MAX_KEY_CHAIN_SIZE - ROTATION_LINK_SIZE..][..32].copy_from_slice(&PUBLISHER);
    let cert = build_cert(&DelegationParams {
        serial: u64::MAX,
        sans: &longest,
        key_chain: Some(&longest_chain),
        ..build_params()
    });
    assert!(cert.len() <= MAX_DELEGATION_CERT_LEN);
    let parsed = parse_delegation_cert(&cert).unwrap();
    assert_eq!(parsed.sans(), &longest);
    assert_eq!(parsed.key_chain, Some(longest_chain.as_slice()));
}

#[test]
fn a_delegation_with_any_other_encoding_is_refused() {
    let params = build_params();
    let cert = build_cert(&params);
    for bit in 0..cert.len() * 8 {
        let mut flipped = cert.clone();
        flipped[bit / 8] ^= 1 << (bit % 8);
        if let Ok(parsed) = parse_delegation_cert(&flipped) {
            let read = DelegationParams {
                serial: parsed.serial,
                not_before: parsed.not_before,
                not_after: parsed.not_after,
                publisher_pubkey: parsed.publisher_pubkey,
                server_pubkey: parsed.server_pubkey,
                sans: parsed.sans(),
                key_chain: parsed.key_chain,
            };
            let mut tbs = [0; MAX_DELEGATION_TBS_LEN];
            let tbs_len = encode_delegation_tbs(&read, &mut tbs).unwrap();
            let mut encoded = [0; MAX_DELEGATION_CERT_LEN];
            let len = encode_delegation_cert(&tbs[..tbs_len], &parsed.publisher_sig, &mut encoded)
                .unwrap();
            assert_eq!(&encoded[..len], flipped.as_slice(), "bit {bit}");
        }
    }

    let mut trailing = cert.clone();
    trailing.push(0);
    let mut long_tbs_length = cert.clone();
    let tbs_len = usize::from(cert[6]);
    assert_eq!(
        &cert[4..6],
        &[TAG_SEQUENCE, 0x81],
        "the test SANs keep the tbsCertificate under 256 bytes"
    );
    long_tbs_length.splice(4..7, [TAG_SEQUENCE, 0x82, 0x00, tbs_len as u8]);
    long_tbs_length[3] += 1;
    let mut weak_boolean = cert.clone();
    let critical = find(&cert, &[0x55, 0x1D, 0x11, 0x01, 0x01, 0xFF]) + 5;
    weak_boolean[critical] = 0x01;
    let mut upper = cert.clone();
    let name = find(&cert, b"nak-labs.org");
    upper[name] = b'N';
    let patched: [(&str, Vec<u8>, DelegationError); 4] = [
        ("a byte past the end", trailing, DelegationError::Malformed),
        (
            "a tbsCertificate length in three bytes",
            long_tbs_length,
            DelegationError::Malformed,
        ),
        (
            "a TRUE other than 0xFF",
            weak_boolean,
            DelegationError::Malformed,
        ),
        (
            "an uppercase DNS name",
            upper,
            DelegationError::InvalidDnsName,
        ),
    ];
    for (name, der, expected) in patched {
        assert_eq!(parse_delegation_cert(&der).err(), Some(expected), "{name}");
    }

    let parts = || TbsParts::from_params(&params);
    let san = |names: &[Vec<u8>]| build_san_extension(names);
    let dns = |name: &[u8]| build_der(TAG_DNS_NAME, name);
    let basic_constraints = build_der(0x06, &[0x55, 0x1D, 0x13]);
    let unknown = build_der(
        TAG_SEQUENCE,
        &[
            basic_constraints,
            build_der(TAG_OCTET_STRING, &[TAG_SEQUENCE, 0x00]),
        ]
        .concat(),
    );
    let rows: [(&str, TbsParts, DelegationError); 16] = [
        (
            "serial 0",
            TbsParts {
                serial: build_der(TAG_INTEGER, &[0]),
                ..parts()
            },
            DelegationError::SerialZero,
        ),
        (
            "a serial with a leading zero",
            TbsParts {
                serial: build_der(TAG_INTEGER, &[0, 1]),
                ..parts()
            },
            DelegationError::NotCanonical,
        ),
        (
            "a negative serial",
            TbsParts {
                serial: build_der(TAG_INTEGER, &[0x80]),
                ..parts()
            },
            DelegationError::NotCanonical,
        ),
        (
            "a GeneralizedTime before 2050",
            TbsParts {
                not_before: build_der(TAG_GENERALIZED_TIME, b"20261127000000Z"),
                ..parts()
            },
            DelegationError::NotCanonical,
        ),
        (
            "a date before 1970",
            TbsParts {
                not_before: build_der(TAG_UTC_TIME, b"690101000000Z"),
                ..parts()
            },
            DelegationError::Malformed,
        ),
        (
            "day 0",
            TbsParts {
                not_before: build_der(TAG_UTC_TIME, b"261100000000Z"),
                ..parts()
            },
            DelegationError::Malformed,
        ),
        (
            "month 0",
            TbsParts {
                not_before: build_der(TAG_UTC_TIME, b"260001000000Z"),
                ..parts()
            },
            DelegationError::Malformed,
        ),
        (
            "February 30",
            TbsParts {
                not_before: build_der(TAG_UTC_TIME, b"260230000000Z"),
                ..parts()
            },
            DelegationError::NotCanonical,
        ),
        (
            "second 60 on the last day of 9999",
            TbsParts {
                not_after: build_der(TAG_GENERALIZED_TIME, b"99991231235960Z"),
                ..parts()
            },
            DelegationError::TimeOutOfRange(NO_EXPIRATION_SECS + 1),
        ),
        (
            "not_before equal to not_after",
            TbsParts {
                not_before: parts().not_after,
                ..parts()
            },
            DelegationError::InvalidValidity,
        ),
        (
            "not_before after not_after",
            TbsParts {
                not_before: parts().not_after,
                not_after: parts().not_before,
                ..parts()
            },
            DelegationError::InvalidValidity,
        ),
        (
            "a second subjectAltName",
            TbsParts {
                extensions: vec![
                    san(&[dns(b"a.example")]),
                    san(&[dns(b"b.example")]),
                    build_aki_extension(),
                ],
                ..parts()
            },
            DelegationError::Malformed,
        ),
        (
            "an extension after the authorityKeyIdentifier",
            TbsParts {
                extensions: vec![san(&[dns(b"a.example")]), build_aki_extension(), unknown],
                ..parts()
            },
            DelegationError::Malformed,
        ),
        (
            "a subjectAltName without names",
            TbsParts {
                extensions: vec![san(&[]), build_aki_extension()],
                ..parts()
            },
            DelegationError::SanCount(0),
        ),
        (
            "nine names",
            TbsParts {
                extensions: vec![san(&vec![dns(b"a.example"); 9]), build_aki_extension()],
                ..parts()
            },
            DelegationError::SanCount(9),
        ),
        (
            "an address of five bytes",
            TbsParts {
                extensions: vec![
                    san(&[build_der(TAG_IP_ADDRESS, &[1, 2, 3, 4, 5])]),
                    build_aki_extension(),
                ],
                ..parts()
            },
            DelegationError::Malformed,
        ),
    ];
    for (name, parts, expected) in rows {
        let tbs = build_tbs_by_hand(&parts);
        let mut der = [0; MAX_DELEGATION_CERT_LEN];
        let len = encode_delegation_cert(&tbs, &SIGNATURE, &mut der).unwrap();
        assert_eq!(
            parse_delegation_cert(&der[..len]).err(),
            Some(expected),
            "{name}"
        );
    }
}

#[test]
fn a_dns_name_of_a_delegation_is_lowercase_ldh_that_does_not_read_as_an_address() {
    for name in [
        "localhost",
        "nak-labs.org",
        "xn--bcher-kva.example",
        "a-b.c0",
        "x",
    ] {
        assert_eq!(validate_dns_name(name), Ok(()), "{name}");
    }
    let too_long = "a.".repeat(126) + "bc";
    let long_label = "a".repeat(64) + ".org";
    for name in [
        "0177.0.0.1",
        "127.1",
        "0x7f000001",
        "host.0x1",
        "UPPER",
        "a..b",
        "host.",
        ".host",
        "-a.org",
        "a-.org",
        "a%b.org",
        "a_b.org",
        "ü.example",
        "",
        too_long.as_str(),
        long_label.as_str(),
    ] {
        assert_eq!(
            validate_dns_name(name),
            Err(DelegationError::InvalidDnsName),
            "{name}"
        );
    }
}

struct TbsParts {
    serial: Vec<u8>,
    not_before: Vec<u8>,
    not_after: Vec<u8>,
    extensions: Vec<Vec<u8>>,
}

impl TbsParts {
    fn from_params(params: &DelegationParams<'_>) -> Self {
        let names: Vec<Vec<u8>> = params
            .sans
            .iter()
            .map(|san| match san {
                DelegationSan::Dns(name) => build_der(TAG_DNS_NAME, name.as_bytes()),
                DelegationSan::Ipv4(octets) => build_der(TAG_IP_ADDRESS, octets),
                DelegationSan::Ipv6(octets) => build_der(TAG_IP_ADDRESS, octets),
            })
            .collect();
        let raw = params.serial.to_be_bytes();
        let trimmed = &raw[raw.iter().position(|&b| b != 0).unwrap_or(raw.len() - 1)..];
        let mut serial_bytes = Vec::with_capacity(trimmed.len() + 1);
        if trimmed[0] & 0x80 != 0 {
            serial_bytes.push(0);
        }
        serial_bytes.extend_from_slice(trimmed);
        Self {
            serial: build_der(TAG_INTEGER, &serial_bytes),
            not_before: build_der_time(params.not_before),
            not_after: build_der_time(params.not_after),
            extensions: vec![build_san_extension(&names), build_aki_extension()],
        }
    }
}

fn build_params() -> DelegationParams<'static> {
    DelegationParams {
        serial: 0x1234_5678,
        not_before: NOV_2026,
        not_after: NOV_2026 + 90 * SECS_PER_DAY,
        publisher_pubkey: PUBLISHER,
        server_pubkey: SERVER,
        sans: &SANS[..3],
        key_chain: None,
    }
}

fn build_cert(params: &DelegationParams<'_>) -> Vec<u8> {
    let mut tbs = [0; MAX_DELEGATION_TBS_LEN];
    let tbs_len = encode_delegation_tbs(params, &mut tbs).unwrap();
    let mut cert = [0; MAX_DELEGATION_CERT_LEN];
    let len = encode_delegation_cert(&tbs[..tbs_len], &SIGNATURE, &mut cert).unwrap();
    cert[..len].to_vec()
}

fn build_tbs_by_hand(parts: &TbsParts) -> Vec<u8> {
    let ed25519 = build_der(TAG_SEQUENCE, &[0x06, 0x03, 0x2B, 0x65, 0x70]);
    let common_name = [
        build_der(0x06, &[0x55, 0x04, 0x03]),
        build_der(0x0C, b"nak-delegation-v1"),
    ];
    let issuer = build_der(
        TAG_SEQUENCE,
        &build_der(0x31, &build_der(TAG_SEQUENCE, &common_name.concat())),
    );
    let spki = build_der(
        TAG_SEQUENCE,
        &[
            ed25519.clone(),
            build_der(0x03, &[&[0][..], &SERVER[..]].concat()),
        ]
        .concat(),
    );
    let extensions = build_der(
        TAG_EXTENSIONS,
        &build_der(TAG_SEQUENCE, &parts.extensions.concat()),
    );
    let fields = [
        build_der(0xA0, &build_der(TAG_INTEGER, &[2])),
        parts.serial.clone(),
        ed25519,
        issuer,
        build_der(
            TAG_SEQUENCE,
            &[parts.not_before.clone(), parts.not_after.clone()].concat(),
        ),
        build_der(TAG_SEQUENCE, &[]),
        spki,
        extensions,
    ];
    build_der(TAG_SEQUENCE, &fields.concat())
}

fn build_san_extension(names: &[Vec<u8>]) -> Vec<u8> {
    let names = build_der(TAG_SEQUENCE, &names.concat());
    let fields = [
        build_der(0x06, &[0x55, 0x1D, 0x11]),
        build_der(0x01, &[0xFF]),
        build_der(TAG_OCTET_STRING, &names),
    ];
    build_der(TAG_SEQUENCE, &fields.concat())
}

fn build_aki_extension() -> Vec<u8> {
    let key_identifier = build_der(TAG_SEQUENCE, &build_der(0x80, &PUBLISHER));
    let fields = [
        build_der(0x06, &[0x55, 0x1D, 0x23]),
        build_der(TAG_OCTET_STRING, &key_identifier),
    ];
    build_der(TAG_SEQUENCE, &fields.concat())
}

fn build_der_time(unix_secs: u64) -> Vec<u8> {
    let time = DerTime::new(unix_secs).unwrap();
    build_der(time.tag, time.bytes())
}

fn build_der(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut bytes = vec![tag];
    match content.len() {
        len @ 0..0x80 => bytes.push(len as u8),
        len @ 0x80..0x100 => bytes.extend_from_slice(&[0x81, len as u8]),
        len => bytes.extend_from_slice(&[0x82, (len >> 8) as u8, len as u8]),
    }
    bytes.extend_from_slice(content);
    bytes
}

fn find(haystack: &[u8], needle: &[u8]) -> usize {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
        .expect("the needle is in the DER")
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}
