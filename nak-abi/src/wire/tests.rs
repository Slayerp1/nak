extern crate std;

use std::vec;
use std::vec::Vec;

use super::*;
use crate::ABI_VERSION;
use crate::nak_file::{
    MAX_TRAILING_TLV_BYTES, MIN_FRAME_ARENA_BYTES, NAK_MAGIC, OS_PAGE_BYTES, TLV_CRITICAL_BIT, TLV_TAG_DESCRIPTION,
    TLV_TAG_TITLE,
};

const PEERS: [&str; 2] = ["nak://peer.example", "nak://192.0.2.7:9000"];

struct TestApp<'a> {
    slug: &'a str,
    header: NakHeader,
    trailing_tlv: Vec<u8>,
}

#[test]
fn a_catalog_returns_its_apps_in_slug_order_with_their_sizes_and_its_peers() {
    let empty = parse_catalog(&[0; 8]).unwrap();
    assert_eq!(empty.entries().count() + empty.peers().count(), 0);

    let mut chat = build_header();
    chat.code_size = 4096;
    chat.rodata_size = 300;
    chat.data_size = 12;
    let apps = [
        TestApp {
            slug: "",
            header: build_header(),
            trailing_tlv: build_tlv_records(&[(TLV_TAG_TITLE, b"Home")]),
        },
        TestApp {
            slug: "chat",
            header: chat,
            trailing_tlv: build_tlv_records(&[(TLV_TAG_TITLE, b"Chat"), (TLV_TAG_DESCRIPTION, b"Rooms")]),
        },
        TestApp {
            slug: "photo_2",
            header: build_header(),
            trailing_tlv: Vec::new(),
        },
    ];
    let bytes = build_catalog(&apps, &PEERS);
    let catalog = parse_catalog(&bytes).unwrap();
    let read: Vec<_> = catalog
        .entries()
        .map(|item| match item {
            CatalogItem::Readable(entry) => (entry.slug, entry.title, entry.description, entry.image_size()),
            CatalogItem::Unreadable { slug } => (slug, None, None, 0),
        })
        .collect();
    assert_eq!(
        read,
        vec![
            ("", Some("Home"), None, 160 + 4 + 10),
            ("chat", Some("Chat"), Some("Rooms"), 160 + 4096 + 300 + 12 + 21),
            ("photo_2", None, None, 160 + 4),
        ]
    );
    assert_eq!(catalog.peers().collect::<Vec<_>>(), PEERS);
}

// Catches an app this client cannot read that refuses the whole catalog, or that comes out readable
#[test]
fn a_catalog_keeps_only_the_slug_of_an_app_this_client_cannot_read() {
    let app = |slug, header, records: &[(u16, &[u8])]| TestApp {
        slug,
        header,
        trailing_tlv: build_tlv_records(records),
    };
    let mut newer = build_header();
    newer.abi_version = ABI_VERSION + 1;
    newer.code_size = 0;
    let mut abi_0 = build_header();
    abi_0.abi_version = 0;
    let mut flagged = build_header();
    flagged.flags = 1;
    let mut no_code = build_header();
    no_code.code_size = 0;
    let long_record = vec![b'x'; MAX_TRAILING_TLV_BYTES];
    let apps = [
        app("a", build_header(), &[(TLV_TAG_TITLE, b"Known")]),
        app("b", newer, &[]),
        app("c", abi_0, &[]),
        app("d", flagged, &[]),
        app("e", build_header(), &[(TLV_CRITICAL_BIT | 0x0100, b"x")]),
        app("f", no_code, &[]),
        app("g", build_header(), &[(TLV_TAG_TITLE, "left\u{202E}right".as_bytes())]),
        app("h", build_header(), &[(0x0100, &long_record)]),
        app("i", build_header(), &[]),
    ];
    let bytes = build_catalog(&apps, &[]);
    let read: Vec<_> = parse_catalog(&bytes)
        .unwrap()
        .entries()
        .map(|item| (item.slug(), matches!(item, CatalogItem::Readable(_))))
        .collect();
    let expected = [
        ("a", true),
        ("b", false),
        ("c", false),
        ("d", false),
        ("e", false),
        ("f", false),
        ("g", false),
        ("h", false),
        ("i", true),
    ];
    assert_eq!(read, expected);
}

#[test]
fn a_hostile_catalog_is_refused() {
    let app = |slug| TestApp {
        slug,
        header: build_header(),
        trailing_tlv: build_tlv_records(&[(TLV_TAG_TITLE, b"App")]),
    };
    let mut newer = build_header();
    newer.abi_version = ABI_VERSION + 1;
    let valid = build_catalog(&[app("a"), app("b")], &PEERS);
    let mut reserved = valid.clone();
    reserved[10] = 1;
    let mut trailing = valid.clone();
    trailing.push(0);
    let rows: [(&str, Vec<u8>, CatalogError); 12] = [
        (
            "cut by one byte",
            valid[..valid.len() - 1].to_vec(),
            CatalogError::Truncated,
        ),
        ("reserved field", reserved, CatalogError::ReservedNotZero),
        (
            "descending slugs",
            build_catalog(&[app("b"), app("a")], &[]),
            CatalogError::SlugOrder,
        ),
        (
            "the same slug twice",
            build_catalog(&[app("a"), app("a")], &[]),
            CatalogError::SlugOrder,
        ),
        (
            "a second root app",
            build_catalog(&[app(""), app("")], &[]),
            CatalogError::SlugOrder,
        ),
        (
            "descending slugs around an app of a newer ABI",
            build_catalog(
                &[
                    TestApp {
                        header: newer,
                        ..app("b")
                    },
                    app("a"),
                ],
                &[],
            ),
            CatalogError::SlugOrder,
        ),
        (
            "a slash in a slug",
            build_catalog(&[app("a/b")], &[]),
            CatalogError::InvalidSlug,
        ),
        (
            "a dot in a slug",
            build_catalog(&[app("..")], &[]),
            CatalogError::InvalidSlug,
        ),
        ("an empty peer URL", build_catalog(&[], &[""]), CatalogError::PeerUrl),
        (
            "a BiDi control in a peer URL",
            build_catalog(&[], &["nak://\u{202E}elpmaxe.peer"]),
            CatalogError::PeerUrl,
        ),
        ("a byte past the end", trailing, CatalogError::TrailingBytes),
        (
            "past the size cap",
            vec![0; MAX_CATALOG_BYTES + 1],
            CatalogError::TooLarge(MAX_CATALOG_BYTES + 1),
        ),
    ];
    for (name, bytes, expected) in rows {
        assert_eq!(parse_catalog(&bytes).err(), Some(expected), "{name}");
    }
}

#[test]
fn a_mux_frame_header_holds_its_kind_above_a_28_bit_field() {
    let frame = MuxFrameHeader::new(0x0403_0201, MUX_KIND_PONG, 0x0060_5040).unwrap();
    assert_eq!(frame.to_le_bytes(), [1, 2, 3, 4, 0x40, 0x50, 0x60, 0x70]);
    let read = MuxFrameHeader::from_le_bytes(&frame.to_le_bytes());
    assert_eq!((read.kind(), read.field()), (MUX_KIND_PONG, 0x0060_5040));
}

// Catches a client-local code that a server could send, which the guest would read as a failure on its own side, and a
// code a later server adds that the client would refuse as a broken header
#[test]
fn a_gateway_error_carries_any_code_but_the_ones_of_the_client() {
    let client_codes = [
        0,
        TRANSPORT_ERR_NO_NETWORK_ORIGIN,
        TRANSPORT_ERR_OUT_OF_MEMORY,
        TRANSPORT_ERR_QUIC_UNAVAILABLE,
        TRANSPORT_ERR_INTEGRITY,
    ];
    for code in (0..=20).chain([u32::MAX]) {
        let header = ResponseHeader {
            outcome: OUTCOME_GATEWAY_ERROR,
            reserved: 0,
            content_type: 0,
            code,
            body_len_hint: 0,
        };
        let expected = if client_codes.contains(&code) {
            Err(WireError::TransportCode(code))
        } else {
            Ok(())
        };
        assert_eq!(validate_response_header(&header), expected, "code {code}");
    }
}

#[test]
fn the_header_validators_refuse_what_the_wire_does_not_allow() {
    let query = RequestHeader {
        wire_version: NAK1_WIRE_VERSION,
        wire_op: WIRE_OP_QUERY,
        flags: REQ_FLAG_0RTT,
        content_type: CONTENT_POSTCARD,
        slug_len: 4,
        path_len: 12,
        meta_len: 0,
        body_len: 0,
    };
    let at_replay_cap = (MAX_0RTT_REPLAY_BYTES - size_of::<RequestHeader>() - 16) as u32;
    let list = RequestHeader {
        wire_op: WIRE_OP_LIST_APPS,
        content_type: 0,
        slug_len: 0,
        path_len: 0,
        ..query
    };
    let requests: [(&str, RequestHeader, Result<(), WireError>); 17] = [
        ("an early query", query, Ok(())),
        (
            "an early query at the replay cap",
            RequestHeader {
                body_len: at_replay_cap,
                ..query
            },
            Ok(()),
        ),
        (
            "an early query past the replay cap",
            RequestHeader {
                body_len: at_replay_cap + 1,
                ..query
            },
            Err(WireError::EarlyDataNotAllowed),
        ),
        (
            "an early query with metadata",
            RequestHeader { meta_len: 8, ..query },
            Err(WireError::EarlyDataNotAllowed),
        ),
        (
            "an early action",
            RequestHeader {
                wire_op: WIRE_OP_ACTION,
                ..query
            },
            Err(WireError::EarlyDataNotAllowed),
        ),
        (
            "an early stream",
            RequestHeader {
                wire_op: WIRE_OP_STREAM,
                ..query
            },
            Err(WireError::EarlyDataNotAllowed),
        ),
        ("an early app list", list, Ok(())),
        (
            "an app list with a slug",
            RequestHeader { slug_len: 1, ..list },
            Err(WireError::SlugLength(1)),
        ),
        (
            "an app list with a route",
            RequestHeader { path_len: 1, ..list },
            Err(WireError::PathLength(1)),
        ),
        (
            "a query without a route",
            RequestHeader { path_len: 0, ..query },
            Err(WireError::PathLength(0)),
        ),
        (
            "a route past the cap",
            RequestHeader {
                flags: 0,
                path_len: 4097,
                ..query
            },
            Err(WireError::PathLength(4097)),
        ),
        (
            "metadata past the cap",
            RequestHeader {
                flags: 0,
                meta_len: 4097,
                ..query
            },
            Err(WireError::MetaLength(4097)),
        ),
        (
            "a slug past the cap",
            RequestHeader {
                wire_op: WIRE_OP_FETCH_SYM,
                slug_len: 65,
                ..list
            },
            Err(WireError::SlugLength(65)),
        ),
        (
            "a body past the cap",
            RequestHeader {
                flags: 0,
                body_len: MAX_SQE_SEND_BYTES_PER_FRAME + 1,
                ..query
            },
            Err(WireError::BodyLength(MAX_SQE_SEND_BYTES_PER_FRAME + 1)),
        ),
        (
            "the op of Flight 1",
            RequestHeader {
                wire_op: WIRE_OP_OPEN_APP,
                ..query
            },
            Err(WireError::UnknownOp(WIRE_OP_OPEN_APP)),
        ),
        (
            "an unknown flag",
            RequestHeader { flags: 2, ..query },
            Err(WireError::UnknownFlags(2)),
        ),
        (
            "version 2",
            RequestHeader {
                wire_version: 2,
                ..query
            },
            Err(WireError::UnsupportedVersion(2)),
        ),
    ];
    for (name, header, expected) in requests {
        assert_eq!(validate_request_header(&header), expected, "{name}");
    }

    let ok = ResponseHeader {
        outcome: OUTCOME_OK,
        reserved: 0,
        content_type: CONTENT_BYTES,
        code: 200,
        body_len_hint: u32::MAX,
    };
    let gateway = ResponseHeader {
        outcome: OUTCOME_GATEWAY_ERROR,
        code: TRANSPORT_ERR_NOT_FOUND,
        ..ok
    };
    let retry = ResponseHeader {
        outcome: OUTCOME_RETRY_1RTT,
        code: 0,
        body_len_hint: 0,
        ..ok
    };
    let responses: [(&str, ResponseHeader, Result<(), WireError>); 11] = [
        ("a body of unknown length", ok, Ok(())),
        ("a gateway error", gateway, Ok(())),
        (
            "a gateway error with a content type",
            ResponseHeader {
                content_type: CONTENT_UTF8,
                ..gateway
            },
            Err(WireError::ContentType(CONTENT_UTF8)),
        ),
        ("a retry", retry, Ok(())),
        (
            "a retry with a body",
            ResponseHeader {
                body_len_hint: 5,
                ..retry
            },
            Err(WireError::BodyLengthHint(5)),
        ),
        (
            "a retry with a code",
            ResponseHeader { code: 200, ..retry },
            Err(WireError::TransportCode(200)),
        ),
        (
            "a retry with a content type",
            ResponseHeader {
                content_type: CONTENT_UTF8,
                ..retry
            },
            Err(WireError::ContentType(CONTENT_UTF8)),
        ),
        (
            "a body of the largest response",
            ResponseHeader {
                body_len_hint: MAX_RESPONSE_BYTES,
                ..ok
            },
            Ok(()),
        ),
        (
            "a body past the largest response",
            ResponseHeader {
                body_len_hint: MAX_RESPONSE_BYTES + 1,
                ..ok
            },
            Err(WireError::BodyLengthHint(MAX_RESPONSE_BYTES + 1)),
        ),
        (
            "a reserved byte",
            ResponseHeader { reserved: 1, ..ok },
            Err(WireError::ReservedNotZero),
        ),
        (
            "an unknown outcome",
            ResponseHeader { outcome: 4, ..ok },
            Err(WireError::UnknownOutcome(4)),
        ),
    ];
    for (name, header, expected) in responses {
        assert_eq!(validate_response_header(&header), expected, "{name}");
    }

    let open = Flight1RequestHeader {
        wire_version: NAK1_WIRE_VERSION,
        wire_op: WIRE_OP_OPEN_APP,
        flags: REQ_FLAG_0RTT,
        path_len: 1,
        client_abi_version: ABI_VERSION,
        cached_nak_sha256: [0; 32],
    };
    assert_eq!(validate_flight1_request_header(&open), Ok(()));
    let newer = Flight1RequestHeader {
        client_abi_version: ABI_VERSION + 1,
        ..open
    };
    assert_eq!(validate_flight1_request_header(&newer), Ok(()));
    assert_eq!(
        validate_flight1_request_header(&Flight1RequestHeader {
            client_abi_version: 0,
            ..open
        }),
        Err(WireError::MissingClientAbiVersion)
    );
    assert_eq!(
        validate_flight1_request_header(&Flight1RequestHeader { path_len: 4097, ..open }),
        Err(WireError::PathLength(4097))
    );

    let follows = Flight1ResponseHeader {
        status: FLIGHT1_NAK_FOLLOWS,
        flags: FLIGHT1_HAS_ROUTE_PAYLOAD,
        slug_len: 4,
        nak_len: 1200,
    };
    let not_found = Flight1ResponseHeader {
        status: FLIGHT1_NOT_FOUND,
        flags: 0,
        slug_len: 0,
        nak_len: 0,
    };
    let flight1_responses: [(&str, Flight1ResponseHeader, Result<(), WireError>); 12] = [
        ("an image with a route payload", follows, Ok(())),
        (
            "an image shorter than its header",
            Flight1ResponseHeader {
                nak_len: 159,
                ..follows
            },
            Err(WireError::NakLength(159)),
        ),
        (
            "an image past the cap",
            Flight1ResponseHeader {
                nak_len: MAX_IMAGE_BYTES as u32 + 1,
                ..follows
            },
            Err(WireError::NakLength(MAX_IMAGE_BYTES as u32 + 1)),
        ),
        (
            "a slug past the cap",
            Flight1ResponseHeader {
                slug_len: 65,
                ..follows
            },
            Err(WireError::SlugLength(65)),
        ),
        (
            "an up to date image with bytes",
            Flight1ResponseHeader {
                status: FLIGHT1_NAK_UP_TO_DATE,
                ..follows
            },
            Err(WireError::NakLength(1200)),
        ),
        ("not found", not_found, Ok(())),
        (
            "not found with a slug",
            Flight1ResponseHeader {
                slug_len: 1,
                ..not_found
            },
            Err(WireError::SlugLength(1)),
        ),
        (
            "not found with bytes",
            Flight1ResponseHeader {
                nak_len: 1,
                ..not_found
            },
            Err(WireError::NakLength(1)),
        ),
        (
            "a catalog shorter than its counts",
            Flight1ResponseHeader {
                status: FLIGHT1_CATALOG_FOLLOWS,
                nak_len: 7,
                ..not_found
            },
            Err(WireError::NakLength(7)),
        ),
        (
            "a catalog past the cap",
            Flight1ResponseHeader {
                status: FLIGHT1_CATALOG_FOLLOWS,
                nak_len: MAX_CATALOG_BYTES as u32 + 1,
                ..not_found
            },
            Err(WireError::NakLength(MAX_CATALOG_BYTES as u32 + 1)),
        ),
        (
            "a catalog with a route payload",
            Flight1ResponseHeader {
                status: FLIGHT1_CATALOG_FOLLOWS,
                flags: FLIGHT1_HAS_ROUTE_PAYLOAD,
                nak_len: 8,
                ..not_found
            },
            Err(WireError::UnknownFlags(1)),
        ),
        (
            "an unknown status",
            Flight1ResponseHeader { status: 5, ..not_found },
            Err(WireError::UnknownStatus(5)),
        ),
    ];
    for (name, header, expected) in flight1_responses {
        assert_eq!(validate_flight1_response_header(&header), expected, "{name}");
    }
}

#[test]
fn metadata_pairs_end_at_the_last_byte_and_a_client_cannot_set_a_nak_key() {
    let pairs = build_meta(&[(b"lang", b"el"), (b"nak-client-ip", b"192.0.2.1")]);
    assert_eq!(validate_meta_bytes(&pairs, MAX_SQE_META_PAIRS, false), Ok(2));
    assert_eq!(
        validate_meta_bytes(&pairs, MAX_SQE_META_PAIRS, true),
        Err(MetaError::ReservedKey)
    );
    assert_eq!(
        validate_meta_bytes(&pairs[..pairs.len() - 1], MAX_SQE_META_PAIRS, false),
        Err(MetaError::Truncated)
    );
    for key in [
        "NAK-foo",
        "Lang",
        "na\u{212A}-client-ip",
        " nak-client-ip",
        "\u{200B}nak-client-ip",
        "nak_client_ip",
        "a\nb",
    ] {
        assert_eq!(
            validate_meta_bytes(&build_meta(&[(key.as_bytes(), b"v")]), MAX_SQE_META_PAIRS, true),
            Err(MetaError::InvalidKey),
            "{key:?}"
        );
    }
    let many: Vec<(&[u8], &[u8])> = vec![(b"k", b"v"); MAX_SQE_META_PAIRS + 1];
    assert_eq!(
        validate_meta_bytes(&build_meta(&many[1..]), MAX_SQE_META_PAIRS, false),
        Ok(MAX_SQE_META_PAIRS)
    );
    assert_eq!(
        validate_meta_bytes(&build_meta(&many), MAX_SQE_META_PAIRS, false),
        Err(MetaError::TooManyPairs)
    );
}

#[test]
fn a_forwarded_head_holds_34_pairs_in_4352_bytes_of_metadata_past_the_limits_of_a_client() {
    let value = [b'v'; 123];
    let pairs: Vec<(&[u8], &[u8])> = vec![(b"k", &value); MAX_UPSTREAM_META_PAIRS];
    let meta = build_meta(&pairs);
    assert_eq!((pairs.len(), meta.len()), (34, 4352), "the rows hold the two limits");
    assert_eq!(meta.len(), MAX_UPSTREAM_META_BYTES);
    let forwarded = RequestHeader {
        wire_version: NAK1_WIRE_VERSION,
        wire_op: WIRE_OP_QUERY,
        flags: 0,
        content_type: CONTENT_BYTES,
        slug_len: 0,
        path_len: 5,
        meta_len: meta.len() as u16,
        body_len: 0,
    };
    assert_eq!(validate_upstream_request_header(&forwarded), Ok(()));
    assert_eq!(
        validate_meta_bytes(&meta, MAX_UPSTREAM_META_PAIRS, false),
        Ok(MAX_UPSTREAM_META_PAIRS)
    );
    assert_eq!(validate_request_header(&forwarded), Err(WireError::MetaLength(4352)));
    assert_eq!(
        validate_meta_bytes(&meta, MAX_SQE_META_PAIRS, false),
        Err(MetaError::TooManyPairs)
    );
    let rows: [(&str, RequestHeader, Result<(), WireError>); 6] = [
        (
            "an action",
            RequestHeader {
                wire_op: WIRE_OP_ACTION,
                ..forwarded
            },
            Ok(()),
        ),
        (
            "a stream with a body",
            RequestHeader {
                wire_op: WIRE_OP_STREAM,
                body_len: MAX_SQE_SEND_BYTES_PER_FRAME,
                ..forwarded
            },
            Ok(()),
        ),
        (
            "one byte of metadata more",
            RequestHeader {
                meta_len: meta.len() as u16 + 1,
                ..forwarded
            },
            Err(WireError::MetaLength(4353)),
        ),
        (
            "a slug",
            RequestHeader {
                slug_len: 4,
                ..forwarded
            },
            Err(WireError::SlugLength(4)),
        ),
        (
            "the early data flag",
            RequestHeader {
                flags: REQ_FLAG_0RTT,
                ..forwarded
            },
            Err(WireError::UnknownFlags(REQ_FLAG_0RTT)),
        ),
        (
            "an app list",
            RequestHeader {
                wire_op: WIRE_OP_LIST_APPS,
                path_len: 0,
                meta_len: 0,
                ..forwarded
            },
            Err(WireError::UnknownOp(WIRE_OP_LIST_APPS)),
        ),
    ];
    for (name, header, expected) in rows {
        assert_eq!(validate_upstream_request_header(&header), expected, "{name}");
    }
}

// Catches a reset code outside the range read as a version, and a range that ends before the last version of a byte
#[test]
fn a_reset_code_names_the_wire_version_of_the_server_only_inside_its_range() {
    let rows = [
        (u64::from(ERR_BUSY), None),
        (0xFF, None),
        (0x100, Some(0)),
        (0x101, Some(NAK1_WIRE_VERSION)),
        (0x102, Some(2)),
        (0x1FF, Some(u8::MAX)),
        (0x200, None),
        (u64::MAX, None),
    ];
    for (code, expected) in rows {
        assert_eq!(wire_version_from_reset(code), expected, "{code:#x}");
    }
}

fn build_header() -> NakHeader {
    NakHeader {
        magic: NAK_MAGIC,
        abi_version: ABI_VERSION,
        flags: 0,
        permissions: 0,
        app_version: 1,
        app_id: [7; 16],
        entry_offset: 0,
        code_size: 4,
        rodata_size: 0,
        data_size: 0,
        bss_size: 0,
        stack_size: OS_PAGE_BYTES,
        frame_arena_size: MIN_FRAME_ARENA_BYTES,
        heap_size: OS_PAGE_BYTES,
        pubkey: [9; 32],
        signature: [0; 64],
    }
}

fn build_tlv_records(records: &[(u16, &[u8])]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for (tag, value) in records {
        bytes.extend_from_slice(&tag.to_le_bytes());
        bytes.extend_from_slice(&(value.len() as u32).to_le_bytes());
        bytes.extend_from_slice(value);
    }
    bytes
}

fn build_catalog(apps: &[TestApp<'_>], peers: &[&str]) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&(apps.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&(peers.len() as u32).to_le_bytes());
    for app in apps {
        bytes.extend_from_slice(&(app.slug.len() as u16).to_le_bytes());
        bytes.extend_from_slice(&0u16.to_le_bytes());
        bytes.extend_from_slice(&(app.trailing_tlv.len() as u32).to_le_bytes());
        bytes.extend_from_slice(bytemuck::bytes_of(&app.header));
        bytes.extend_from_slice(&[0x5A; 32]);
        bytes.extend_from_slice(app.slug.as_bytes());
        bytes.extend_from_slice(&app.trailing_tlv);
    }
    for peer in peers {
        bytes.extend_from_slice(&(peer.len() as u16).to_le_bytes());
        bytes.extend_from_slice(peer.as_bytes());
    }
    bytes
}

fn build_meta(pairs: &[(&[u8], &[u8])]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for (key, value) in pairs {
        bytes.extend_from_slice(&(key.len() as u16).to_le_bytes());
        bytes.extend_from_slice(&(value.len() as u16).to_le_bytes());
        bytes.extend_from_slice(key);
        bytes.extend_from_slice(value);
    }
    bytes
}
