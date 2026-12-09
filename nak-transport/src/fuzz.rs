#![expect(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    reason = "a fuzz harness reports a finding by panicking"
)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use bytes::Bytes;
use ed25519_dalek::SigningKey;

use nak_abi::delegation::{
    DelegationParams, DelegationSan, MAX_DELEGATION_CERT_BYTES, MAX_DELEGATION_SANS, MAX_DELEGATION_TBS_BYTES,
    MAX_DNS_NAME_BYTES, NO_EXPIRATION_SECS, encode_delegation_cert, encode_delegation_tbs, parse_delegation_cert,
    validate_dns_name,
};
use nak_abi::update::{
    MAX_UPDATE_FILE_BYTES, MAX_UPDATE_MANIFEST_BYTES, MAX_UPDATE_TARGETS, UpdateFields, encode_update, parse_update,
};
use nak_abi::wire::{
    MAX_REQUEST_HEADERS_BYTES, MAX_RESPONSE_HEADERS_BYTES, MUX_INITIAL_REQ_STREAM_CREDIT, MUX_KIND_CREDIT,
    MUX_KIND_DATA, MUX_KIND_FIN, MUX_KIND_HEADERS, MUX_KIND_PING, MUX_KIND_PONG, MUX_KIND_RESET, MUX_KIND_STOP,
    MUX_MAX_DATA_PAYLOAD, MUX_MAX_REQ_STREAM_CREDIT, MUX_MAX_RESP_STREAM_CREDIT, MUX_MAX_STREAMS, MuxFrameHeader,
};

use crate::{MIN_WRITE_ROOM, MuxEvent, MuxRole, TcpMux, verify_delegation, verify_update_manifest};

const DELEGATION_CHECKED_AT: u64 = 1_795_737_600;
const UPDATE_CHECKED_AT: u64 = 1_795_737_600;
/// Past the end of the 30-day grant among the seeds of `update_manifest`, so an input reaches an ended endorsement.
const UPDATE_CHECKED_AFTER_GRANTS: u64 = 2_000_000_000;
/// The seeds of the corpus folder `update_manifest` are signed and endorsed by these two test keys.
const UPDATE_SEED_BYTES: [u8; 2] = [0x31, 0x33];
static UPDATE_COMPILED_KEYS: LazyLock<[[u8; 32]; 2]> =
    LazyLock::new(|| UPDATE_SEED_BYTES.map(|byte| SigningKey::from_bytes(&[byte; 32]).verifying_key().to_bytes()));
const MUX_PAIR_MAX_STEPS: usize = 400;
const MUX_PAIR_MAX_ROUNDS: usize = 20_000;
/// The connection credit of the muxes of the fuzz targets, small enough that an input reaches the end of it.
const FUZZ_CONN_WINDOW: u32 = 512 * 1024;

pub fn check_delegation(data: &[u8]) {
    let _ = verify_delegation(data, DELEGATION_CHECKED_AT);
    if let Ok(text) = core::str::from_utf8(data)
        && validate_dns_name(text).is_ok()
    {
        assert!(!text.is_empty() && text.len() <= MAX_DNS_NAME_BYTES);
    }
    let Ok(parsed) = parse_delegation_cert(data) else {
        return;
    };
    let params = DelegationParams {
        serial: parsed.serial,
        not_before: parsed.not_before,
        not_after: parsed.not_after,
        publisher_pubkey: parsed.publisher_pubkey,
        server_pubkey: parsed.server_pubkey,
        sans: parsed.sans(),
        key_chain: parsed.key_chain,
    };
    let mut tbs = [0; MAX_DELEGATION_TBS_BYTES];
    let tbs_len = encode_delegation_tbs(&params, &mut tbs).expect("a parsed delegation encodes");
    assert_eq!(&tbs[..tbs_len], parsed.tbs_der);
    let mut cert = [0; MAX_DELEGATION_CERT_BYTES];
    let cert_len = encode_delegation_cert(&tbs[..tbs_len], &parsed.publisher_sig, &mut cert)
        .expect("a parsed certificate encodes");
    assert_eq!(&cert[..cert_len], data);
    assert!(parsed.not_before < parsed.not_after);
    assert_ne!(parsed.serial, 0);
    assert!((1..=MAX_DELEGATION_SANS).contains(&parsed.sans().len()));
    for san in parsed.sans() {
        if let DelegationSan::Dns(name) = san {
            assert!(validate_dns_name(name).is_ok());
        }
    }
}

pub fn check_update_manifest(data: &[u8]) {
    let compiled = &*UPDATE_COMPILED_KEYS;
    for unix_secs in [Some(UPDATE_CHECKED_AT), Some(UPDATE_CHECKED_AFTER_GRANTS), None] {
        let Ok(update) = verify_update_manifest(data, compiled, &[], unix_secs) else {
            continue;
        };
        assert!(verify_update_manifest(data, compiled, &[update.signer], unix_secs).is_err());
        if let Some(endorsement) = update.endorsement
            && !compiled.contains(&update.signer)
        {
            assert!(verify_update_manifest(data, compiled, &[endorsement.endorser], unix_secs).is_err());
            if endorsement.not_after != NO_EXPIRATION_SECS {
                assert!(unix_secs.is_some_and(|now| now < endorsement.not_after));
            }
        }
    }
    let Ok(parsed) = parse_update(data) else {
        return;
    };
    let fields = UpdateFields {
        version: parsed.version,
        targets: parsed.targets(),
        changelog_zlib: parsed.changelog_zlib,
        endorsement: parsed.endorsement,
        signer: parsed.signer,
    };
    let mut encoded = vec![0; MAX_UPDATE_MANIFEST_BYTES];
    let signed_len = encode_update(&fields, &mut encoded).expect("a parsed manifest encodes");
    assert_eq!(&encoded[..signed_len], parsed.signed_bytes);
    assert_eq!(&data[signed_len..], parsed.signature);
    assert!((1..=MAX_UPDATE_TARGETS).contains(&parsed.targets().len()));
    for (index, target) in parsed.targets().iter().enumerate() {
        assert_eq!(parsed.find_target(target.triple), Some(target));
        assert!(
            parsed.targets()[..index]
                .iter()
                .all(|earlier| earlier.triple != target.triple)
        );
        assert!((1..=MAX_UPDATE_FILE_BYTES).contains(&target.compressed_bytes));
        assert!((1..=MAX_UPDATE_FILE_BYTES).contains(&target.inflated_bytes));
    }
}

pub fn play_mux(data: &[u8]) {
    let mut input = Input(data);
    let Some(mode) = input.take_byte() else {
        return;
    };
    let role = if mode & 1 == 0 {
        MuxRole::Client
    } else {
        MuxRole::Server
    };
    let mut now = Instant::now();
    let mut mux = TcpMux::with_small_conn_window(role, now, FUZZ_CONN_WINDOW);
    let mut unread: HashMap<u32, u64> = HashMap::new();
    let mut known: Vec<u32> = Vec::new();
    let mut opened_by_peer: HashSet<u32> = HashSet::new();
    let mut answered: HashSet<u32> = HashSet::new();
    let mut admitted: HashSet<u32> = HashSet::new();
    let mut finished: HashSet<u32> = HashSet::new();
    let mut out = vec![0; MIN_WRITE_ROOM + 1024];
    let max_buffered = size_of::<MuxFrameHeader>() + MAX_REQUEST_HEADERS_BYTES.max(MUX_MAX_DATA_PAYLOAD) as usize;
    while let Some(op) = input.take_byte() {
        let fed = match op % 12 {
            0 => {
                let len = usize::from(input.take_u16().unwrap_or(0));
                mux.feed_bytes(input.take(len), now)
            }
            1 => {
                let stream_id = input.pick_stream(&known);
                let kind = input.take_byte().unwrap_or(0) & 0x7;
                let field =
                    u32::from(input.take_u16().unwrap_or(0)) | (u32::from(input.take_byte().unwrap_or(0) & 0x3) << 16);
                let mut frame = MuxFrameHeader::new(stream_id, kind, field)
                    .unwrap()
                    .to_le_bytes()
                    .to_vec();
                if matches!(kind, MUX_KIND_DATA | MUX_KIND_HEADERS) {
                    let fill = input.take_byte().unwrap_or(0);
                    frame.extend(std::iter::repeat_n(fill, field as usize));
                }
                mux.feed_bytes(&frame, now)
            }
            2 => {
                let len = mux.poll_write(&mut out);
                check_mux_output(&out[..len], role);
                Ok(Vec::new())
            }
            3 => {
                let len = usize::from(input.take_u16().unwrap_or(1));
                let credit = u32::from(input.take_u16().unwrap_or(0)) << 9;
                let fin = input.take_byte().unwrap_or(0) & 1 == 1;
                if let Some(stream_id) = mux.open_stream(vec![0x5A; len], credit, fin) {
                    known.push(stream_id);
                }
                Ok(Vec::new())
            }
            4 => {
                let stream_id = input.pick_stream(&known);
                let len = usize::from(input.take_u16().unwrap_or(0)) * 4;
                let fin = input.take_byte().unwrap_or(0) & 1 == 1;
                if role == MuxRole::Client || answered.contains(&stream_id) {
                    mux.send_data(stream_id, Bytes::from(vec![0xA5; len]), fin);
                }
                Ok(Vec::new())
            }
            5 => {
                let stream_id = input.pick_stream(&known);
                let len = usize::from(input.take_byte().unwrap_or(1)).max(1);
                if role == MuxRole::Server
                    && opened_by_peer.contains(&stream_id)
                    && len <= MAX_RESPONSE_HEADERS_BYTES as usize
                {
                    answered.insert(stream_id);
                }
                mux.send_headers(stream_id, vec![1; len]);
                Ok(Vec::new())
            }
            6 => {
                let stream_id = input.pick_stream(&known);
                let want = u32::from(input.take_u16().unwrap_or(0)) << 4;
                let desired = u32::from(input.take_u16().unwrap_or(0)) << 8;
                let is_forced = input.take_byte().unwrap_or(0) & 1 == 1;
                let held = unread.entry(stream_id).or_default();
                let count = u64::from(want).min(*held) as u32;
                *held -= u64::from(count);
                mux.handle_bytes_consumed(stream_id, count, desired, is_forced, now);
                Ok(Vec::new())
            }
            7 => {
                let stream_id = input.pick_stream(&known);
                mux.stop_recv(stream_id, 7);
                if !finished.contains(&stream_id) {
                    unread.insert(stream_id, 0);
                }
                Ok(Vec::new())
            }
            8 => {
                let stream_id = input.pick_stream(&known);
                mux.reset_send(stream_id, 9);
                Ok(Vec::new())
            }
            9 => {
                let stream_id = input.pick_stream(&known);
                let delta = u32::from(input.take_u16().unwrap_or(0)) << 8;
                mux.grant_credit(stream_id, delta);
                Ok(Vec::new())
            }
            10 => {
                let byte = input.take_byte().unwrap_or(0);
                if byte & 1 == 0 {
                    mux.set_credit_paused(byte & 2 != 0);
                } else {
                    let stream_id = input.pick_stream(&known);
                    mux.skip_credit_pause(stream_id);
                    if opened_by_peer.contains(&stream_id) {
                        admitted.insert(stream_id);
                    }
                }
                Ok(Vec::new())
            }
            _ => {
                let secs = u64::from(input.take_byte().unwrap_or(0));
                now += Duration::from_secs(secs);
                mux.set_keep_alive(secs & 1 == 1, now);
                mux.handle_timeout(now).map(|_| Vec::new())
            }
        };
        let Ok(events) = fed else {
            return;
        };
        for event in events {
            match event {
                MuxEvent::Headers { stream_id, payload } if role == MuxRole::Server => {
                    *unread.entry(stream_id).or_default() += payload.len() as u64;
                    known.push(stream_id);
                    opened_by_peer.insert(stream_id);
                }
                MuxEvent::Data { stream_id, payload } => {
                    *unread.entry(stream_id).or_default() += payload.len() as u64;
                }
                MuxEvent::Reset { stream_id, .. } => {
                    unread.insert(stream_id, 0);
                }
                MuxEvent::Fin { stream_id } => {
                    finished.insert(stream_id);
                }
                _ => {}
            }
        }
        unread.retain(|&stream_id, _| mux.holds_stream(stream_id));
        assert!(mux.buffered_bytes() <= max_buffered);
        assert!(mux.active_streams() <= MUX_MAX_STREAMS);
        for (stream_id, &held) in &unread {
            let stream_cap = match role {
                MuxRole::Server if admitted.contains(stream_id) => u64::from(MUX_MAX_REQ_STREAM_CREDIT),
                MuxRole::Server => u64::from(MUX_INITIAL_REQ_STREAM_CREDIT),
                MuxRole::Client => u64::from(MUX_MAX_RESP_STREAM_CREDIT),
            };
            assert!(held <= stream_cap, "stream {stream_id} holds {held} unread bytes");
        }
        if role == MuxRole::Server {
            let total: u64 = unread.values().sum();
            assert!(total <= u64::from(FUZZ_CONN_WINDOW));
        }
    }
}

pub fn play_mux_pair(data: &[u8]) {
    let now = Instant::now();
    let mut client = TcpMux::with_small_conn_window(MuxRole::Client, now, FUZZ_CONN_WINDOW);
    let mut server = TcpMux::with_small_conn_window(MuxRole::Server, now, FUZZ_CONN_WINDOW);
    let mut requests: BTreeMap<u32, Flow> = BTreeMap::new();
    let mut responses: HashMap<u32, Flow> = HashMap::new();
    let mut client_unread: HashMap<u32, u32> = HashMap::new();
    let mut exchanges: BTreeMap<u32, ServerExchange> = BTreeMap::new();
    let mut to_server: Vec<u8> = Vec::new();
    let mut to_client: Vec<u8> = Vec::new();
    let mut out = vec![0; MIN_WRITE_ROOM + 4096];
    let mut input = data.iter().copied();
    let mut steps = 0;
    while let Some(op) = input.next()
        && steps < MUX_PAIR_MAX_STEPS
    {
        steps += 1;
        let mut next = || input.next().unwrap_or(0);
        match op % 11 {
            0 => {
                let len = 1 + usize::from(next()) * 16;
                let credit = u32::from(next()) << 12;
                let fin = next() & 1 == 1;
                let expected = requests.keys().last().map_or(1, |&last| last + 1);
                let headers = build_pattern(expected, 0, len);
                if let Some(stream_id) = client.open_stream(headers.clone(), credit, fin) {
                    assert_eq!(stream_id, expected);
                    let flow = requests.entry(stream_id).or_default();
                    flow.headers.push(headers);
                    flow.fin = fin;
                }
            }
            1 | 2 => {
                if requests.is_empty() {
                    continue;
                }
                let pick = usize::from(next()) % requests.len();
                let (&stream_id, flow) = requests.iter_mut().nth(pick).unwrap();
                if flow.fin {
                    continue;
                }
                let len = if op % 11 == 1 { usize::from(next()) * 512 } else { 0 };
                let fin = op % 11 == 2 || next() & 1 == 1;
                let bytes = build_pattern(stream_id, flow.data.len(), len);
                flow.data.extend_from_slice(&bytes);
                flow.fin = fin;
                client.send_data(stream_id, Bytes::from(bytes), fin);
            }
            3 => {
                let len = client.poll_write(&mut out);
                to_server.extend_from_slice(&out[..len]);
            }
            4 => {
                let len = (usize::from(next()) * 37 + 1).min(to_server.len());
                let chunk: Vec<u8> = to_server.drain(..len).collect();
                take_server_events(&mut exchanges, feed_honest(&mut server, &chunk, now));
            }
            5 => {
                if exchanges.is_empty() {
                    continue;
                }
                let pick = usize::from(next()) % exchanges.len();
                let (&stream_id, exchange) = exchanges.iter_mut().nth(pick).unwrap();
                if exchange.sent.fin {
                    continue;
                }
                if exchange.sent.headers.is_empty() {
                    let head = build_pattern(stream_id ^ 0xFF, 0, 12);
                    server.send_headers(stream_id, head.clone());
                    exchange.sent.headers.push(head);
                }
                let len = usize::from(next()) * 700;
                let fin = next() & 1 == 1;
                let bytes = build_pattern(stream_id ^ 0xFF, exchange.sent.data.len(), len);
                exchange.sent.data.extend_from_slice(&bytes);
                exchange.sent.fin = fin;
                server.send_data(stream_id, Bytes::from(bytes), fin);
            }
            6 => {
                let len = server.poll_write(&mut out);
                to_client.extend_from_slice(&out[..len]);
            }
            7 => {
                let len = (usize::from(next()) * 41 + 1).min(to_client.len());
                let chunk: Vec<u8> = to_client.drain(..len).collect();
                take_client_events(
                    &mut responses,
                    &mut client_unread,
                    feed_honest(&mut client, &chunk, now),
                );
            }
            8 => consume_server_reads(&mut server, &mut exchanges, now),
            9 => {
                consume_client_reads(&mut client, &mut client_unread, now);
                if let Some(&stream_id) = requests.keys().next() {
                    client.grant_credit(stream_id, u32::from(next()) << 10);
                }
            }
            _ => {
                let byte = next();
                if byte & 2 == 0 {
                    server.set_credit_paused(byte & 1 == 1);
                } else if !exchanges.is_empty() {
                    let pick = usize::from(next()) % exchanges.len();
                    let (&stream_id, exchange) = exchanges.iter_mut().nth(pick).unwrap();
                    server.skip_credit_pause(stream_id);
                    exchange.is_admitted = true;
                }
            }
        }
    }
    server.set_credit_paused(false);
    let mut quiet_rounds = 0;
    for _ in 0..MUX_PAIR_MAX_ROUNDS {
        let client_len = client.poll_write(&mut out);
        to_server.extend_from_slice(&out[..client_len]);
        let chunk = std::mem::take(&mut to_server);
        take_server_events(&mut exchanges, feed_honest(&mut server, &chunk, now));
        consume_server_reads(&mut server, &mut exchanges, now);
        let server_len = server.poll_write(&mut out);
        to_client.extend_from_slice(&out[..server_len]);
        let chunk = std::mem::take(&mut to_client);
        take_client_events(
            &mut responses,
            &mut client_unread,
            feed_honest(&mut client, &chunk, now),
        );
        for &stream_id in requests.keys() {
            let count = client_unread.insert(stream_id, 0).unwrap_or(0);
            client.handle_bytes_consumed(stream_id, count, MUX_MAX_RESP_STREAM_CREDIT, false, now);
        }
        if client_len > 0 || server_len > 0 {
            quiet_rounds = 0;
        } else {
            quiet_rounds += 1;
            if quiet_rounds > 3 {
                break;
            }
        }
    }
    let empty = Flow::default();
    for (stream_id, sent) in &requests {
        let got = exchanges.get(stream_id).map_or(&empty, |exchange| &exchange.got);
        assert_eq!(got.headers, sent.headers, "request headers of stream {stream_id}");
        assert_eq!(got.data.len(), sent.data.len(), "request bytes of stream {stream_id}");
        assert!(got.data == sent.data, "request bytes of stream {stream_id}");
        assert_eq!(got.fin, sent.fin, "request FIN of stream {stream_id}");
    }
    for (stream_id, exchange) in &exchanges {
        let got = responses.get(stream_id).unwrap_or(&empty);
        assert_eq!(
            got.headers, exchange.sent.headers,
            "response headers of stream {stream_id}"
        );
        assert_eq!(
            got.data.len(),
            exchange.sent.data.len(),
            "response bytes of stream {stream_id}"
        );
        assert!(got.data == exchange.sent.data, "response bytes of stream {stream_id}");
        assert_eq!(got.fin, exchange.sent.fin, "response FIN of stream {stream_id}");
    }
}

struct Input<'a>(&'a [u8]);

impl Input<'_> {
    fn take_byte(&mut self) -> Option<u8> {
        let (&byte, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(byte)
    }

    fn take_u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes([self.take_byte()?, self.take_byte()?]))
    }

    fn take(&mut self, len: usize) -> &[u8] {
        let (taken, rest) = self.0.split_at(len.min(self.0.len()));
        self.0 = rest;
        taken
    }

    fn pick_stream(&mut self, known: &[u32]) -> u32 {
        let byte = self.take_byte().unwrap_or(0);
        if known.is_empty() || byte & 0x80 != 0 {
            u32::from(byte & 0x7F)
        } else {
            known[usize::from(byte) % known.len()]
        }
    }
}

#[derive(Default)]
struct Flow {
    headers: Vec<Vec<u8>>,
    data: Vec<u8>,
    fin: bool,
}

#[derive(Default)]
struct ServerExchange {
    got: Flow,
    unread: u32,
    sent: Flow,
    is_admitted: bool,
}

fn check_mux_output(out: &[u8], role: MuxRole) {
    let mut at = 0;
    while at < out.len() {
        let header = MuxFrameHeader::from_le_bytes(out[at..at + 8].try_into().unwrap());
        let payload_len = match header.kind() {
            MUX_KIND_DATA => {
                assert!((1..=MUX_MAX_DATA_PAYLOAD).contains(&header.field()));
                header.field() as usize
            }
            MUX_KIND_HEADERS => {
                let max = match role {
                    MuxRole::Client => MAX_REQUEST_HEADERS_BYTES,
                    MuxRole::Server => MAX_RESPONSE_HEADERS_BYTES,
                };
                assert!((1..=max).contains(&header.field()));
                header.field() as usize
            }
            MUX_KIND_CREDIT => {
                assert_ne!(header.field(), 0);
                assert!(header.stream_id != 0 || role == MuxRole::Server);
                0
            }
            MUX_KIND_PING | MUX_KIND_PONG => {
                assert_eq!((header.stream_id, header.field()), (0, 0));
                0
            }
            MUX_KIND_FIN | MUX_KIND_RESET | MUX_KIND_STOP => {
                assert_ne!(header.stream_id, 0);
                0
            }
            kind => panic!("the mux wrote the unknown kind {kind}"),
        };
        at += 8 + payload_len;
        assert!(at <= out.len());
    }
}

fn build_pattern(stream_id: u32, at: usize, len: usize) -> Vec<u8> {
    (at..at + len)
        .map(|index| (index as u32).wrapping_mul(31).wrapping_add(stream_id) as u8)
        .collect()
}

fn feed_honest(mux: &mut TcpMux, bytes: &[u8], now: Instant) -> Vec<MuxEvent> {
    mux.feed_bytes(bytes, now)
        .unwrap_or_else(|error| panic!("an honest peer gets {error:?}"))
}

fn take_server_events(exchanges: &mut BTreeMap<u32, ServerExchange>, events: Vec<MuxEvent>) {
    for event in events {
        match event {
            MuxEvent::Headers { stream_id, payload } => {
                let exchange = exchanges.entry(stream_id).or_default();
                exchange.unread += payload.len() as u32;
                exchange.got.headers.push(payload);
            }
            MuxEvent::Data { stream_id, payload } => {
                let exchange = exchanges.get_mut(&stream_id).expect("data on an open stream");
                exchange.unread += payload.len() as u32;
                exchange.got.data.extend_from_slice(&payload);
            }
            MuxEvent::Fin { stream_id } => exchanges.get_mut(&stream_id).unwrap().got.fin = true,
            other => panic!("the server sees {other:?} from an honest client"),
        }
    }
}

fn take_client_events(responses: &mut HashMap<u32, Flow>, unread: &mut HashMap<u32, u32>, events: Vec<MuxEvent>) {
    for event in events {
        match event {
            MuxEvent::Headers { stream_id, payload } => {
                responses.entry(stream_id).or_default().headers.push(payload);
            }
            MuxEvent::Data { stream_id, payload } => {
                *unread.entry(stream_id).or_default() += payload.len() as u32;
                responses.entry(stream_id).or_default().data.extend_from_slice(&payload);
            }
            MuxEvent::Fin { stream_id } => responses.entry(stream_id).or_default().fin = true,
            other => panic!("the client sees {other:?} from an honest server"),
        }
    }
}

fn consume_server_reads(server: &mut TcpMux, exchanges: &mut BTreeMap<u32, ServerExchange>, now: Instant) {
    for (&stream_id, exchange) in exchanges.iter_mut() {
        let count = std::mem::take(&mut exchange.unread);
        let window = if exchange.is_admitted {
            MUX_MAX_REQ_STREAM_CREDIT
        } else {
            MUX_INITIAL_REQ_STREAM_CREDIT
        };
        server.handle_bytes_consumed(stream_id, count, window, false, now);
    }
}

fn consume_client_reads(client: &mut TcpMux, unread: &mut HashMap<u32, u32>, now: Instant) {
    for (&stream_id, count) in unread.iter_mut() {
        client.handle_bytes_consumed(stream_id, std::mem::take(count), MUX_MAX_RESP_STREAM_CREDIT, false, now);
    }
}

#[cfg(test)]
mod tests;
