#![expect(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::unwrap_used,
    reason = "a fuzz harness reports a finding by panicking"
)]

extern crate std;

use std::string::{String, ToString};
use std::vec;

use crate::nak_file::{
    MAX_ASSET_INDEX_BYTES, MAX_DESCRIPTION_BYTES, MAX_IMAGE_BYTES, MAX_TITLE_BYTES, MIN_ASSET_INDEX_BYTES, NakHeader,
    SectionLayout, find_symbols, is_forbidden_metadata_char, is_symbol_name, parse_nak_envelope, parse_trailing_tlv,
};
use crate::rotation::{MAX_KEY_CHAIN_BYTES, MIN_KEY_CHAIN_BYTES};
use crate::route::{RouteError, RouteParts, decode_percent, split_query_params, split_route, write_percent_encoded};
use crate::wire::{
    CatalogItem, Flight1RequestHeader, Flight1ResponseHeader, MAX_CATALOG_PEER_URL_BYTES, MAX_REQUEST_HEADERS_BYTES,
    MAX_RESPONSE_BYTES, MAX_RESPONSE_HEADERS_BYTES, MAX_ROUTE_BYTES, MAX_SLUG_BYTES, MAX_SQE_META_BYTES,
    MAX_SQE_SEND_BYTES_PER_FRAME, MAX_UPSTREAM_META_BYTES, MUX_MAX_FIELD, MuxFrameHeader, REQ_FLAG_0RTT, RequestHeader,
    ResponseHeader, WIRE_OP_ACTION, WIRE_OP_FETCH_SYM, WIRE_OP_LIST_APPS, WIRE_OP_QUERY, WIRE_OP_STREAM, is_valid_slug,
    parse_catalog, validate_flight1_request_header, validate_flight1_response_header, validate_meta_bytes,
    validate_request_header, validate_response_header, validate_upstream_request_header,
};
use crate::{decode_pubkey_hex, encode_pubkey_hex};

pub fn check_wire_headers(data: &[u8]) {
    if let Some(bytes) = data.first_chunk() {
        let header = RequestHeader::from_le_bytes(bytes);
        if validate_upstream_request_header(&header).is_ok() {
            assert!(header.slug_len == 0 && header.flags == 0);
            assert!(matches!(
                header.wire_op,
                WIRE_OP_QUERY | WIRE_OP_ACTION | WIRE_OP_STREAM
            ));
            assert!(usize::from(header.meta_len) <= MAX_UPSTREAM_META_BYTES);
        }
        if validate_request_header(&header).is_ok() {
            let head_len = bytes.len()
                + usize::from(header.slug_len)
                + usize::from(header.path_len)
                + usize::from(header.meta_len);
            assert!(head_len <= MAX_REQUEST_HEADERS_BYTES as usize);
            assert!(usize::from(header.slug_len) <= MAX_SLUG_BYTES);
            assert!(usize::from(header.meta_len) <= MAX_SQE_META_BYTES);
            assert!(header.body_len <= MAX_SQE_SEND_BYTES_PER_FRAME);
            if header.flags & REQ_FLAG_0RTT != 0 {
                assert!(matches!(
                    header.wire_op,
                    WIRE_OP_LIST_APPS | WIRE_OP_FETCH_SYM | WIRE_OP_QUERY
                ));
            }
        }
    }
    if let Some(bytes) = data.first_chunk() {
        let header = ResponseHeader::from_le_bytes(bytes);
        if validate_response_header(&header).is_ok() {
            assert!(header.body_len_hint == u32::MAX || header.body_len_hint <= MAX_RESPONSE_BYTES);
            assert_eq!(header.reserved, 0);
        }
    }
    if let Some(bytes) = data.first_chunk() {
        let header = Flight1RequestHeader::from_le_bytes(bytes);
        if validate_flight1_request_header(&header).is_ok() {
            assert!((1..=MAX_ROUTE_BYTES).contains(&usize::from(header.path_len)));
            assert_ne!(header.client_abi_version, 0);
            assert!(bytes.len() + usize::from(header.path_len) <= MAX_REQUEST_HEADERS_BYTES as usize);
        }
    }
    if let Some(bytes) = data.first_chunk() {
        let header = Flight1ResponseHeader::from_le_bytes(bytes);
        if validate_flight1_response_header(&header).is_ok() {
            assert!(u64::from(header.nak_len) <= MAX_IMAGE_BYTES);
            assert!(bytes.len() + usize::from(header.slug_len) <= MAX_RESPONSE_HEADERS_BYTES as usize);
        }
        let frame = MuxFrameHeader::from_le_bytes(bytes);
        assert_eq!(
            MuxFrameHeader::new(frame.stream_id, frame.kind(), frame.field()),
            Some(frame)
        );
        assert!(frame.kind() <= 0xF && frame.field() <= MUX_MAX_FIELD);
    }
}

pub fn check_meta_and_query(data: &[u8]) {
    let Some((&mode, rest)) = data.split_first() else {
        return;
    };
    if mode & 1 == 0 {
        let max_pairs = usize::from(mode >> 1);
        for is_reserved_refused in [false, true] {
            let Ok(pairs) = validate_meta_bytes(rest, max_pairs, is_reserved_refused) else {
                continue;
            };
            assert!(pairs <= max_pairs);
            let mut walk = rest;
            let mut count = 0;
            while !walk.is_empty() {
                let key_len = usize::from(u16::from_le_bytes([walk[0], walk[1]]));
                let value_len = usize::from(u16::from_le_bytes([walk[2], walk[3]]));
                let key = &walk[4..4 + key_len];
                assert!(!key.is_empty());
                assert!(
                    key.iter()
                        .all(|&byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
                );
                assert!(!is_reserved_refused || !key.starts_with(b"nak-"));
                walk = &walk[4 + key_len + value_len..];
                count += 1;
            }
            assert_eq!(count, pairs);
        }
        return;
    }
    let mut encoded = String::new();
    write_percent_encoded(&mut encoded, rest).expect("writing to a String");
    let mut out = vec![0; encoded.len()];
    assert_eq!(decode_percent(&encoded, &mut out), Some(rest));
    let search = RouteParts {
        path: "/",
        query: Some(&encoded),
        fragment: None,
    };
    assert!(matches!(search.validate(), Ok(()) | Err(RouteError::TooLong)));
    let Ok(text) = core::str::from_utf8(rest) else {
        return;
    };
    let mut out = vec![0; text.len()];
    let decoded = decode_percent(text, &mut out).expect("a buffer as long as the text");
    assert!(decoded.len() <= text.len());
    if !text.contains('%') {
        assert_eq!(decoded, text.as_bytes());
    }
    if !text.is_empty() {
        let mut short = vec![0; text.len() - 1];
        assert!(decode_percent(text, &mut short).is_none());
    }
    for (key, value) in split_query_params(text) {
        assert!(!key.contains(['&', '=']) && !value.contains('&'));
        assert!(decode_percent(key, &mut vec![0; key.len()]).is_some());
        assert!(decode_percent(value, &mut vec![0; value.len()]).is_some());
    }
    let parts = split_route(text);
    assert_eq!(parts.to_string(), text);
    let _ = parts.validate();
}

pub fn check_catalog(data: &[u8]) {
    let Ok(view) = parse_catalog(data) else {
        return;
    };
    let app_count = u32::from_le_bytes(data[0..4].try_into().unwrap()) as usize;
    let peer_count = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
    let mut previous: Option<&str> = None;
    let mut apps = 0;
    for item in view.entries() {
        let slug = item.slug();
        assert!(is_valid_slug(slug.as_bytes()));
        assert!(previous.is_none_or(|previous| previous < slug));
        previous = Some(slug);
        apps += 1;
        let CatalogItem::Readable(entry) = item else {
            continue;
        };
        assert!(SectionLayout::from_header(&entry.header).is_ok());
        assert!(parse_trailing_tlv(entry.trailing_tlv).is_ok());
        let image_len = size_of::<NakHeader>() as u64
            + u64::from(entry.header.code_size)
            + u64::from(entry.header.rodata_size)
            + u64::from(entry.header.data_size)
            + entry.trailing_tlv.len() as u64;
        assert_eq!(u64::from(entry.image_size()), image_len);
        assert!(image_len <= MAX_IMAGE_BYTES);
    }
    assert_eq!(apps, app_count);
    let mut peers = 0;
    for peer in view.peers() {
        assert!(!peer.is_empty() && peer.len() <= MAX_CATALOG_PEER_URL_BYTES);
        peers += 1;
    }
    assert_eq!(peers, peer_count);
}

pub fn check_envelope(data: &[u8]) {
    let Some((&mode, rest)) = data.split_first() else {
        return;
    };
    match mode % 4 {
        0 => {
            let Ok(envelope) = parse_nak_envelope(rest) else {
                return;
            };
            let len = size_of::<NakHeader>() + envelope.payload.len() + envelope.trailing_tlv.len();
            assert_eq!(len, rest.len());
            assert!(rest.len() as u64 <= MAX_IMAGE_BYTES);
            assert_eq!(envelope.code.len(), envelope.header.code_size as usize);
            assert!(SectionLayout::from_header(&envelope.header).is_ok());
            if let Some(record) = envelope.asset_index {
                assert!((MIN_ASSET_INDEX_BYTES..=MAX_ASSET_INDEX_BYTES).contains(&record.index_bytes));
                assert_eq!(record.tlv_total_bytes as usize, envelope.trailing_tlv.len());
            }
        }
        1 => {
            if let Ok(metadata) = parse_trailing_tlv(rest) {
                if let Some(title) = metadata.title {
                    assert!(title.len() <= MAX_TITLE_BYTES);
                    assert!(!title.chars().any(is_forbidden_metadata_char));
                }
                if let Some(description) = metadata.description {
                    assert!(description.len() <= MAX_DESCRIPTION_BYTES);
                }
                if let Some(chain) = metadata.key_chain {
                    assert!((MIN_KEY_CHAIN_BYTES..=MAX_KEY_CHAIN_BYTES).contains(&chain.len()));
                }
            }
            if let Some(bytes) = rest.get(..size_of::<NakHeader>()) {
                let _ = SectionLayout::from_header(&bytemuck::pod_read_unaligned(bytes));
            }
        }
        2 => {
            if let Some((first, rest)) = rest.split_first_chunk()
                && let Some((second, table)) = rest.split_first_chunk()
            {
                let pcs = [u32::from_le_bytes(*first), u32::from_le_bytes(*second)];
                let mut found = [None; 2];
                find_symbols(table, &pcs, &mut found);
                for found in found.iter().flatten() {
                    assert!(is_symbol_name(found.name.as_bytes()) && found.offset < found.size);
                }
            }
        }
        _ => {
            if let Ok(text) = core::str::from_utf8(rest)
                && let Ok(key) = decode_pubkey_hex(text)
            {
                assert_eq!(&encode_pubkey_hex(&key)[..], text.to_ascii_lowercase().as_bytes());
            }
        }
    }
}

#[cfg(test)]
mod tests;
