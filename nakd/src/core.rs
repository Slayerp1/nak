//! Sans-IO `nak/1` server state machine driving `quinn-proto` QUIC and the TLS-over-TCP credit mux on one I/O thread.
//! Callers supply `now` on every event so tests can drive the core deterministically without sockets or timers.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::hash::Hash;
use std::io::{ErrorKind, Write};
use std::mem;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use quinn_proto::{
    Connection, ConnectionHandle, DatagramEvent, Dir, EcnCodepoint, Endpoint, EndpointConfig,
    Event, ReadError, StreamEvent, StreamId, Transmit, VarInt, WriteError,
};
use rustls::ServerConnection;

use nak_abi::wire::{
    CONTENT_BYTES, CONTENT_UTF8, ERR_BODY_IGNORED, ERR_CANCELLED, ERR_PROTOCOL,
    FLIGHT1_CATALOG_FOLLOWS, FLIGHT1_NAK_FOLLOWS, FLIGHT1_NOT_FOUND, Flight1RequestHeader,
    Flight1ResponseHeader, MAX_REQUEST_HEADERS_BYTES, MAX_SQE_META_PAIRS,
    MUX_INITIAL_REQ_STREAM_CREDIT, OUTCOME_GATEWAY_ERROR, OUTCOME_OK, REQ_FLAG_0RTT, RequestHeader,
    ResponseHeader, TRANSPORT_ERR_INVALID_ARG, TRANSPORT_ERR_NOT_FOUND, WIRE_OP_FETCH_SYM,
    WIRE_OP_LIST_APPS, WIRE_OP_OPEN_APP, is_valid_slug, validate_flight1_request_header,
    validate_meta_bytes, validate_request_header,
};
use nak_transport::{
    Clock, MuxEvent, ServerSessionStore, TLS_MUX_SCRATCH_SIZE, TlsMux, TlsMuxError,
    build_server_quic_config, build_server_tls_config,
};

use crate::catalog::{Catalog, Route};
use crate::startup::Site;

const RESPONSE_CHUNK_SIZE: usize = 64 * 1024;
const TIMER_FLOOR: Duration = Duration::from_millis(1);
const FLIGHT1_REQUEST_SIZE: usize = size_of::<Flight1RequestHeader>();
const REQUEST_SIZE: usize = size_of::<RequestHeader>();

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct TcpId(pub(crate) usize);

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum TimerTarget {
    Quic(usize),
    Tcp(usize),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum TcpState {
    Open,
    Blocked,
    /// Connection was removed from the core and its socket should close.
    Closed,
}

/// Shared endpoint, QUIC, and TLS configurations across server I/O threads (reset key, token log, and ticket store).
#[derive(Clone)]
pub(crate) struct ServerConfigs {
    pub(crate) endpoint: Arc<EndpointConfig>,
    pub(crate) quic: Arc<quinn_proto::ServerConfig>,
    pub(crate) tcp: Arc<rustls::ServerConfig>,
}

impl ServerConfigs {
    pub(crate) fn build(site: &Site, clock: Arc<dyn Clock>) -> Result<Self, String> {
        let sessions = Arc::new(ServerSessionStore::new(site.not_after, clock.clone()));
        let quic = build_server_quic_config(
            site.cert_der.clone(),
            &site.server_seed,
            sessions,
            clock.clone(),
        )
        .map_err(|error| format!("failed to build QUIC config: {error}"))?;
        let tcp = build_server_tls_config(site.cert_der.clone(), &site.server_seed, clock)
            .map_err(|error| format!("failed to build TLS config: {error}"))?;
        Ok(Self {
            endpoint: Arc::new(EndpointConfig::default()),
            quic,
            tcp,
        })
    }
}

#[rustfmt::skip]
pub(crate) struct ServerCore {
    catalog          : Arc<Catalog>,
    tcp_config       : Arc<rustls::ServerConfig>,
    endpoint         : Endpoint,
    quic             : HashMap<ConnectionHandle, QuicPeer>,
    next_quic_gen    : u64,
    /// Active QUIC connections with pending transmits, rotated one batch per `poll_transmit` call for fairness.
    ready_quic       : VecDeque<(ConnectionHandle, u64)>,
    tcp              : HashMap<TcpId, TcpPeer>,
    next_tcp_id      : usize,
    ready_tcp        : VecDeque<TcpId>,
    timers           : BTreeSet<(Instant, TimerTarget)>,
    endpoint_replies : VecDeque<(Transmit, Vec<u8>)>,
    scratch          : Box<[u8]>,
}

impl ServerCore {
    pub(crate) fn new(catalog: Arc<Catalog>, configs: &ServerConfigs) -> Self {
        Self {
            catalog,
            tcp_config: configs.tcp.clone(),
            endpoint: Endpoint::new(
                configs.endpoint.clone(),
                Some(configs.quic.clone()),
                true,
                None,
            ),
            quic: HashMap::new(),
            next_quic_gen: 0,
            ready_quic: VecDeque::new(),
            tcp: HashMap::new(),
            next_tcp_id: 0,
            ready_tcp: VecDeque::new(),
            timers: BTreeSet::new(),
            endpoint_replies: VecDeque::new(),
            scratch: vec![0; TLS_MUX_SCRATCH_SIZE].into_boxed_slice(),
        }
    }

    pub(crate) fn handle_datagram(
        &mut self,
        now: Instant,
        remote: SocketAddr,
        local_ip: Option<IpAddr>,
        ecn: Option<EcnCodepoint>,
        data: BytesMut,
    ) {
        let mut buffer = Vec::new();
        match self
            .endpoint
            .handle(now, remote, local_ip, ecn, data, &mut buffer)
        {
            Some(DatagramEvent::NewConnection(incoming)) => {
                let mut reply = Vec::new();
                match self.endpoint.accept(incoming, now, &mut reply, None) {
                    Ok((handle, connection)) => {
                        let generation = self.next_quic_gen;
                        self.next_quic_gen += 1;
                        self.quic.insert(
                            handle,
                            QuicPeer {
                                connection,
                                exchanges: HashMap::new(),
                                generation,
                                queued_tx: false,
                                armed_deadline: None,
                            },
                        );
                        self.drive_quic(handle, now);
                    }
                    Err(error) => {
                        if let Some(transmit) = error.response {
                            self.endpoint_replies.push_back((transmit, reply));
                        }
                    }
                }
            }
            Some(DatagramEvent::ConnectionEvent(handle, event)) => {
                if let Some(peer) = self.quic.get_mut(&handle) {
                    peer.connection.handle_event(event);
                    self.drive_quic(handle, now);
                }
            }
            Some(DatagramEvent::Response(transmit)) => {
                self.endpoint_replies.push_back((transmit, buffer));
            }
            None => {}
        }
    }

    pub(crate) fn poll_transmit(
        &mut self,
        now: Instant,
        max_datagrams: usize,
        buffer: &mut Vec<u8>,
    ) -> Option<Transmit> {
        buffer.clear();
        if let Some((transmit, bytes)) = self.endpoint_replies.pop_front() {
            buffer.extend_from_slice(&bytes);
            return Some(transmit);
        }
        while let Some((handle, generation)) = self.ready_quic.pop_front() {
            let Some(peer) = self.quic.get_mut(&handle) else {
                continue;
            };
            if peer.generation != generation {
                continue;
            }
            let transmit = peer.connection.poll_transmit(now, max_datagrams, buffer);
            if transmit.is_some() {
                self.ready_quic.push_back((handle, generation));
            } else {
                peer.queued_tx = false;
            }
            // @INVARIANT `quinn-proto` updates PTO and pacing deadlines inside `poll_transmit`
            self.sync_quic_timer(handle, None);
            if let Some(transmit) = transmit {
                return Some(transmit);
            }
        }
        None
    }

    pub(crate) fn accept_tcp(&mut self, now: Instant) -> TcpId {
        let tls = ServerConnection::new(self.tcp_config.clone())
            .expect("a config built by build_server_tls_config opens a connection");
        let id = TcpId(self.next_tcp_id);
        self.next_tcp_id += 1;
        let link = TlsMux::new(tls, now);
        let deadline = link.mux().poll_timeout();
        self.tcp.insert(
            id,
            TcpPeer {
                link,
                exchanges: HashMap::new(),
                queued_flush: false,
                armed_deadline: deadline,
            },
        );
        if let Some(at) = deadline {
            self.timers.insert((at, TimerTarget::Tcp(id.0)));
        }
        id
    }

    pub(crate) fn handle_tcp_bytes(&mut self, id: TcpId, bytes: &[u8], now: Instant) -> bool {
        let Some(peer) = self.tcp.get_mut(&id) else {
            return false;
        };
        let mut events = Vec::new();
        let fed = peer.link.feed_tls(bytes, now, &mut events);
        let mut has_violation = false;
        for event in events {
            if peer.handle_event(event, &self.catalog).is_err() {
                peer.close();
                has_violation = true;
                break;
            }
        }
        if !has_violation {
            match fed {
                Ok(()) => {}
                // rustls already queued the fatal alert record, which flushes on the next poll without sending close_notify
                Err(TlsMuxError::Tls(_)) => peer.exchanges.clear(),
                Err(_) => peer.close(),
            }
        }
        let is_open = !peer.link.is_closing();
        self.sync_tcp_timer(id);
        self.enqueue_tcp(id);
        is_open
    }

    pub(crate) fn handle_tcp_eof(&mut self, id: TcpId) {
        self.remove_tcp(id);
    }

    pub(crate) fn poll_ready_tcp(&mut self) -> Option<TcpId> {
        while let Some(id) = self.ready_tcp.pop_front() {
            match self.tcp.get_mut(&id) {
                Some(peer) if peer.queued_flush => {
                    peer.queued_flush = false;
                    return Some(id);
                }
                Some(_) => {}
                // Yield removed connections (such as idle timeouts) so `IoLoop` closes and deregisters their socket
                None => return Some(id),
            }
        }
        None
    }

    pub(crate) fn poll_tcp_bytes(&mut self, id: TcpId, socket: &mut dyn Write) -> TcpState {
        let Some(peer) = self.tcp.get_mut(&id) else {
            return TcpState::Closed;
        };
        peer.queued_flush = false;
        let written = loop {
            let has_refilled = !peer.link.is_closing() && peer.refill_responses();
            match peer.link.write_tls(&mut self.scratch, socket) {
                Ok(()) if has_refilled => {}
                written => break written,
            }
        };
        // @SECURITY Drop closing connections immediately if the socket blocks or errors so a stalled peer cannot pin state
        let state = match written {
            Ok(()) if !peer.link.is_closing() => TcpState::Open,
            Err(error) if error.kind() == ErrorKind::WouldBlock && !peer.link.is_closing() => {
                TcpState::Blocked
            }
            _ => TcpState::Closed,
        };
        if state == TcpState::Closed {
            self.remove_tcp(id);
        }
        state
    }

    pub(crate) fn poll_timeout(&self) -> Option<Instant> {
        self.timers.first().map(|&(at, _)| at)
    }

    pub(crate) fn handle_timeout(&mut self, now: Instant) {
        // @INVARIANT `quinn-proto` advances `last_ack_eliciting` inside `poll_transmit`, so floor post-timeout deadlines
        // to `now + 1 ms` so each peer runs at most once per tick and blocked UDP sockets sleep between retries
        let floor = now.checked_add(TIMER_FLOOR);
        while let Some(&(at, target)) = self.timers.first() {
            if at > now {
                break;
            }
            self.timers.pop_first();
            match target {
                TimerTarget::Quic(index) => {
                    let handle = ConnectionHandle(index);
                    if let Some(peer) = self.quic.get_mut(&handle) {
                        peer.armed_deadline = None;
                        peer.connection.handle_timeout(now);
                        self.drive_quic_with_floor(handle, now, floor);
                    }
                }
                TimerTarget::Tcp(raw_id) => {
                    let id = TcpId(raw_id);
                    let Some(peer) = self.tcp.get_mut(&id) else {
                        continue;
                    };
                    peer.armed_deadline = None;
                    if peer.link.is_closing() {
                        continue;
                    }
                    if peer.link.mux_mut().handle_timeout(now).is_err() {
                        let was_queued = peer.queued_flush;
                        self.tcp.remove(&id);
                        if !was_queued {
                            self.ready_tcp.push_back(id);
                        }
                    } else {
                        self.sync_tcp_timer(id);
                    }
                }
            }
        }
    }

    fn drive_quic(&mut self, handle: ConnectionHandle, now: Instant) {
        self.drive_quic_with_floor(handle, now, None);
    }

    fn drive_quic_with_floor(
        &mut self,
        handle: ConnectionHandle,
        now: Instant,
        floor: Option<Instant>,
    ) {
        loop {
            let Some(peer) = self.quic.get_mut(&handle) else {
                return;
            };
            while let Some(event) = peer.connection.poll() {
                if peer.handle_event(event, &self.catalog).is_err() {
                    peer.connection
                        .close(now, VarInt::from_u32(ERR_PROTOCOL), Bytes::new());
                    peer.exchanges.clear();
                }
            }
            let mut has_replies = false;
            while let Some(event) = peer.connection.poll_endpoint_events() {
                let is_drained = event.is_drained();
                if let Some(reply) = self.endpoint.handle_event(handle, event) {
                    peer.connection.handle_event(reply);
                    has_replies = true;
                }
                if is_drained {
                    if let Some(removed) = self.quic.remove(&handle)
                        && let Some(at) = removed.armed_deadline
                    {
                        self.timers.remove(&(at, TimerTarget::Quic(handle.0)));
                    }
                    return;
                }
            }
            if !has_replies {
                if let Some(peer) = self.quic.get_mut(&handle)
                    && !peer.queued_tx
                {
                    peer.queued_tx = true;
                    self.ready_quic.push_back((handle, peer.generation));
                }
                self.sync_quic_timer(handle, floor);
                return;
            }
        }
    }

    fn enqueue_tcp(&mut self, id: TcpId) {
        if let Some(peer) = self.tcp.get_mut(&id)
            && !peer.queued_flush
        {
            peer.queued_flush = true;
            self.ready_tcp.push_back(id);
        }
    }

    fn remove_tcp(&mut self, id: TcpId) {
        if let Some(removed) = self.tcp.remove(&id)
            && let Some(at) = removed.armed_deadline
        {
            self.timers.remove(&(at, TimerTarget::Tcp(id.0)));
        }
    }

    fn sync_quic_timer(&mut self, handle: ConnectionHandle, floor: Option<Instant>) {
        let Some(peer) = self.quic.get_mut(&handle) else {
            return;
        };
        let next = peer
            .connection
            .poll_timeout()
            .map(|at| floor.map_or(at, |min| at.max(min)));
        update_timer(
            &mut self.timers,
            &mut peer.armed_deadline,
            next,
            TimerTarget::Quic(handle.0),
        );
    }

    fn sync_tcp_timer(&mut self, id: TcpId) {
        let Some(peer) = self.tcp.get_mut(&id) else {
            return;
        };
        let next = (!peer.link.is_closing())
            .then(|| peer.link.mux().poll_timeout())
            .flatten();
        update_timer(
            &mut self.timers,
            &mut peer.armed_deadline,
            next,
            TimerTarget::Tcp(id.0),
        );
    }
}

fn update_timer(
    timers: &mut BTreeSet<(Instant, TimerTarget)>,
    armed: &mut Option<Instant>,
    next: Option<Instant>,
    target: TimerTarget,
) {
    if *armed == next {
        return;
    }
    if let Some(old) = *armed {
        timers.remove(&(old, target));
    }
    if let Some(at) = next {
        timers.insert((at, target));
    }
    *armed = next;
}

#[derive(Debug)]
struct Violation;

#[rustfmt::skip]
struct QuicPeer {
    connection     : Connection,
    exchanges      : HashMap<StreamId, Exchange>,
    generation     : u64,
    queued_tx      : bool,
    armed_deadline : Option<Instant>,
}

impl QuicPeer {
    fn handle_event(&mut self, event: Event, catalog: &Catalog) -> Result<(), Violation> {
        match event {
            Event::Stream(StreamEvent::Opened { dir: Dir::Bi }) => {
                while let Some(id) = self.connection.streams().accept(Dir::Bi) {
                    // @SECURITY Server connections drop 1-RTT packets during the handshake, so streams opened while
                    // handshaking arrived in 0-RTT
                    let is_early = self.connection.is_handshaking();
                    self.exchanges.insert(id, Exchange::new(is_early));
                    self.read_stream(id, catalog)?;
                }
            }
            Event::Stream(StreamEvent::Readable { id }) => self.read_stream(id, catalog)?,
            Event::Stream(StreamEvent::Writable { id }) => self.write_stream(id),
            Event::Stream(StreamEvent::Stopped { id, error_code }) => {
                let _ = self.connection.send_stream(id).reset(error_code);
                if let Some(exchange) = self.exchanges.get_mut(&id) {
                    exchange.end_send();
                }
                forget_if_done(&mut self.exchanges, id);
            }
            _ => {}
        }
        Ok(())
    }

    fn read_stream(&mut self, id: StreamId, catalog: &Catalog) -> Result<(), Violation> {
        let Some(exchange) = self.exchanges.get_mut(&id) else {
            return Ok(());
        };
        let mut recv = self.connection.recv_stream(id);
        let Ok(mut chunks) = recv.read(true) else {
            return Ok(());
        };
        let mut parsed = None;
        let mut outcome = Ok(());
        loop {
            match chunks.next(usize::MAX) {
                Ok(Some(chunk)) => match exchange.take(&chunk.bytes, false, catalog) {
                    Ok(Some(taken)) => parsed = Some(taken),
                    Ok(None) => {}
                    Err(violation) => {
                        outcome = Err(violation);
                        break;
                    }
                },
                Ok(None) => {
                    exchange.is_recv_done = true;
                    if exchange.expected_len != Some(exchange.received) {
                        outcome = Err(Violation);
                    }
                    break;
                }
                Err(ReadError::Blocked) => break,
                Err(ReadError::Reset(_)) => {
                    exchange.is_recv_done = true;
                    break;
                }
            }
        }
        let _ = chunks.finalize();
        outcome?;
        if exchange.is_recv_done && exchange.expected_len.is_none() {
            let _ = self
                .connection
                .send_stream(id)
                .reset(VarInt::from_u32(ERR_CANCELLED));
            exchange.end_send();
        }
        if let Some(parsed) = parsed {
            if parsed.stops_body && !exchange.is_recv_done {
                let _ = self
                    .connection
                    .recv_stream(id)
                    .stop(VarInt::from_u32(ERR_BODY_IGNORED));
                exchange.is_recv_done = true;
            }
            self.write_stream(id);
        }
        forget_if_done(&mut self.exchanges, id);
        Ok(())
    }

    fn write_stream(&mut self, id: StreamId) {
        let Some(exchange) = self.exchanges.get_mut(&id) else {
            return;
        };
        let Some(response) = &mut exchange.response else {
            return;
        };
        let mut send = self.connection.send_stream(id);
        // @INVARIANT `quinn-proto` emits `Writable` only after returning `Blocked`, so partial writes loop until `Blocked`
        loop {
            let mut parts = [mem::take(&mut response.head), mem::take(&mut response.body)];
            let written = send.write_chunks(&mut parts);
            [response.head, response.body] = parts;
            let is_sent = response.head.is_empty() && response.body.is_empty();
            match written {
                Ok(_) if is_sent => {
                    let _ = send.finish();
                    exchange.end_send();
                    break;
                }
                Ok(_) => {}
                Err(WriteError::Blocked) => return,
                Err(WriteError::Stopped(code)) => {
                    let _ = send.reset(code);
                    exchange.end_send();
                    break;
                }
                Err(WriteError::ClosedStream) => {
                    exchange.end_send();
                    break;
                }
            }
        }
        forget_if_done(&mut self.exchanges, id);
    }
}

struct TcpPeer {
    link: TlsMux,
    exchanges: HashMap<u32, Exchange>,
    queued_flush: bool,
    armed_deadline: Option<Instant>,
}

impl TcpPeer {
    fn close(&mut self) {
        self.link.close();
        self.exchanges.clear();
    }

    // @INVARIANT Each payload is copied into the stream request buffer and credited back on stream 0 immediately
    fn handle_event(&mut self, event: MuxEvent, catalog: &Catalog) -> Result<(), Violation> {
        match event {
            MuxEvent::Headers { stream_id, payload } => {
                self.exchanges.insert(stream_id, Exchange::new(false));
                self.take(stream_id, &payload, catalog)?;
            }
            MuxEvent::Data { stream_id, payload } => self.take(stream_id, &payload, catalog)?,
            MuxEvent::Fin { stream_id } => {
                let Some(exchange) = self.exchanges.get_mut(&stream_id) else {
                    return Ok(());
                };
                if exchange.expected_len != Some(exchange.received) {
                    return Err(Violation);
                }
                exchange.is_recv_done = true;
                forget_if_done(&mut self.exchanges, stream_id);
            }
            MuxEvent::Reset { stream_id, .. } => {
                let Some(exchange) = self.exchanges.get_mut(&stream_id) else {
                    return Ok(());
                };
                exchange.is_recv_done = true;
                if exchange.expected_len.is_none() {
                    self.link.mux_mut().reset_send(stream_id, ERR_CANCELLED);
                    exchange.end_send();
                }
                forget_if_done(&mut self.exchanges, stream_id);
            }
            MuxEvent::Stopped { stream_id, code } => {
                // Catalog responses are synchronous, so the handler is already finished and we reply with RESET now
                self.link.mux_mut().reset_send(stream_id, code);
                if let Some(exchange) = self.exchanges.get_mut(&stream_id) {
                    exchange.end_send();
                }
                forget_if_done(&mut self.exchanges, stream_id);
            }
        }
        Ok(())
    }

    fn take(&mut self, stream_id: u32, bytes: &[u8], catalog: &Catalog) -> Result<(), Violation> {
        let mux = self.link.mux_mut();
        mux.on_bytes_consumed(
            stream_id,
            bytes.len() as u32,
            MUX_INITIAL_REQ_STREAM_CREDIT,
            false,
        );
        let Some(exchange) = self.exchanges.get_mut(&stream_id) else {
            return Ok(());
        };
        if let Some(parsed) = exchange.take(bytes, true, catalog)? {
            if let Some(response) = &mut exchange.response {
                mux.send_headers(stream_id, mem::take(&mut response.head).to_vec());
            }
            if parsed.stops_body && !exchange.is_recv_done {
                mux.stop_recv(stream_id, ERR_BODY_IGNORED);
                exchange.is_recv_done = true;
            }
        }
        forget_if_done(&mut self.exchanges, stream_id);
        Ok(())
    }

    fn refill_responses(&mut self) -> bool {
        let mux = self.link.mux_mut();
        let mut has_queued = false;
        for (&stream_id, exchange) in &mut self.exchanges {
            let Some(response) = &mut exchange.response else {
                continue;
            };
            let mut is_sent = false;
            while !is_sent && mux.queued_send_len(stream_id) < RESPONSE_CHUNK_SIZE {
                let len = response.body.len().min(RESPONSE_CHUNK_SIZE);
                let chunk = response.body.split_to(len);
                is_sent = response.body.is_empty();
                mux.send_data(stream_id, chunk, is_sent);
                has_queued = true;
            }
            if is_sent {
                exchange.end_send();
            }
        }
        self.exchanges.retain(|_, exchange| !exchange.is_done());
        has_queued
    }
}

#[rustfmt::skip]
struct Exchange {
    request      : Vec<u8>,
    received     : usize,
    expected_len : Option<usize>,
    is_early     : bool,
    response     : Option<Response>,
    is_recv_done : bool,
    is_send_done : bool,
}

impl Exchange {
    fn new(is_early: bool) -> Self {
        Self {
            request: Vec::new(),
            received: 0,
            expected_len: None,
            is_early,
            response: None,
            is_recv_done: false,
            is_send_done: false,
        }
    }

    fn take(
        &mut self,
        bytes: &[u8],
        is_tcp: bool,
        catalog: &Catalog,
    ) -> Result<Option<Parsed>, Violation> {
        self.received += bytes.len();
        if let Some(expected) = self.expected_len {
            return if self.received > expected {
                Err(Violation)
            } else {
                Ok(None)
            };
        }
        let room = MAX_REQUEST_HEADERS_BYTES as usize - self.request.len();
        self.request
            .extend_from_slice(&bytes[..bytes.len().min(room)]);
        let Some(request) = parse_request(&self.request, self.is_early, is_tcp)? else {
            return Ok(None);
        };
        let expected = request.head_len + request.body_len;
        if self.received > expected {
            return Err(Violation);
        }
        self.expected_len = Some(expected);
        if !self.is_send_done {
            self.response = Some(answer(&request.op, catalog));
        }
        let parsed = Parsed {
            stops_body: request.body_len > 0,
        };
        self.request = Vec::new();
        Ok(Some(parsed))
    }

    fn end_send(&mut self) {
        self.response = None;
        self.is_send_done = true;
    }

    fn is_done(&self) -> bool {
        self.is_send_done && self.is_recv_done
    }
}

struct Parsed {
    stops_body: bool,
}

struct Response {
    head: Bytes,
    body: Bytes,
}

impl Response {
    fn flight1(status: u8, slug: &str, body: Bytes) -> Self {
        let header = Flight1ResponseHeader {
            status,
            flags: 0,
            slug_len: slug.len() as u16,
            nak_len: body.len() as u32,
        };
        Self {
            head: [&header.to_le_bytes()[..], slug.as_bytes()].concat().into(),
            body,
        }
    }

    fn unary(content_type: u16, body: Bytes) -> Self {
        let header = ResponseHeader {
            outcome: OUTCOME_OK,
            reserved: 0,
            content_type,
            code: 0,
            body_len_hint: body.len() as u32,
        };
        Self {
            head: header.to_le_bytes().to_vec().into(),
            body,
        }
    }

    fn gateway_error(code: u32) -> Self {
        let header = ResponseHeader {
            outcome: OUTCOME_GATEWAY_ERROR,
            reserved: 0,
            content_type: CONTENT_BYTES,
            code,
            body_len_hint: 0,
        };
        Self {
            head: header.to_le_bytes().to_vec().into(),
            body: Bytes::new(),
        }
    }
}

struct Request<'a> {
    head_len: usize,
    body_len: usize,
    op: Op<'a>,
}

enum Op<'a> {
    OpenApp { path: &'a str },
    ListApps,
    FetchSym { slug: &'a [u8] },
    Unserved { is_meta_valid: bool },
}

/// Parses a stream's opening request once its header, slug, route, and metadata have arrived.
/// On 0-RTT streams, `REQ_FLAG_0RTT` is ORed in so header validation rejects non-0-RTT operations.
fn parse_request(
    bytes: &[u8],
    is_early: bool,
    is_tcp: bool,
) -> Result<Option<Request<'_>>, Violation> {
    let Some(&op) = bytes.get(1) else {
        return Ok(None);
    };
    let early_flag = if is_early { REQ_FLAG_0RTT } else { 0 };
    if op == WIRE_OP_OPEN_APP {
        let Some(head) = bytes.first_chunk::<FLIGHT1_REQUEST_SIZE>() else {
            return Ok(None);
        };
        let header = Flight1RequestHeader::from_le_bytes(head);
        if is_tcp && header.flags & REQ_FLAG_0RTT != 0 {
            return Err(Violation);
        }
        let flags = header.flags | early_flag;
        validate_flight1_request_header(&Flight1RequestHeader { flags, ..header })
            .map_err(|_| Violation)?;
        let head_len = FLIGHT1_REQUEST_SIZE + usize::from(header.path_len);
        let Some(path) = bytes.get(FLIGHT1_REQUEST_SIZE..head_len) else {
            return Ok(None);
        };
        return Ok(Some(Request {
            head_len,
            body_len: 0,
            op: Op::OpenApp {
                path: read_path(path)?,
            },
        }));
    }
    let Some(head) = bytes.first_chunk::<REQUEST_SIZE>() else {
        return Ok(None);
    };
    let header = RequestHeader::from_le_bytes(head);
    if is_tcp && header.flags & REQ_FLAG_0RTT != 0 {
        return Err(Violation);
    }
    let flags = header.flags | early_flag;
    validate_request_header(&RequestHeader { flags, ..header }).map_err(|_| Violation)?;
    let slug_end = REQUEST_SIZE + usize::from(header.slug_len);
    let path_end = slug_end + usize::from(header.path_len);
    let head_len = path_end + usize::from(header.meta_len);
    if bytes.len() < head_len {
        return Ok(None);
    }
    let slug = &bytes[REQUEST_SIZE..slug_end];
    if !is_valid_slug(slug) {
        return Err(Violation);
    }
    let op = match header.wire_op {
        WIRE_OP_LIST_APPS => Op::ListApps,
        WIRE_OP_FETCH_SYM => Op::FetchSym { slug },
        _ => {
            read_path(&bytes[slug_end..path_end])?;
            let meta = &bytes[path_end..head_len];
            Op::Unserved {
                is_meta_valid: validate_meta_bytes(meta, MAX_SQE_META_PAIRS, true).is_ok(),
            }
        }
    };
    Ok(Some(Request {
        head_len,
        body_len: header.body_len as usize,
        op,
    }))
}

fn read_path(bytes: &[u8]) -> Result<&str, Violation> {
    core::str::from_utf8(bytes)
        .ok()
        .filter(|path| path.starts_with('/'))
        .ok_or(Violation)
}

fn answer(op: &Op<'_>, catalog: &Catalog) -> Response {
    match op {
        Op::OpenApp { path } => match catalog.route(path) {
            Route::App(app) => Response::flight1(FLIGHT1_NAK_FOLLOWS, &app.slug, app.image.clone()),
            Route::Catalog => {
                Response::flight1(FLIGHT1_CATALOG_FOLLOWS, "", catalog.body().clone())
            }
            Route::NotFound => Response::flight1(FLIGHT1_NOT_FOUND, "", Bytes::new()),
        },
        Op::ListApps => Response::unary(CONTENT_BYTES, catalog.body().clone()),
        Op::FetchSym { slug } => match catalog.find_app(slug).and_then(|app| app.symbols.clone()) {
            Some(table) => Response::unary(CONTENT_UTF8, table),
            None => Response::gateway_error(TRANSPORT_ERR_NOT_FOUND),
        },
        Op::Unserved {
            is_meta_valid: true,
        } => Response::gateway_error(TRANSPORT_ERR_NOT_FOUND),
        Op::Unserved {
            is_meta_valid: false,
        } => Response::gateway_error(TRANSPORT_ERR_INVALID_ARG),
    }
}

fn forget_if_done<K: Eq + Hash>(exchanges: &mut HashMap<K, Exchange>, id: K) {
    if exchanges.get(&id).is_some_and(Exchange::is_done) {
        exchanges.remove(&id);
    }
}

#[cfg(test)]
mod tests;
