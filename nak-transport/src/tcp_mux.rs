//! Sans-IO credit-based stream multiplexer for `nak/1` over a single TLS-on-TCP byte stream.
//! Enforces `HEADERS`-first stream opening, connection and stream credit bounds, and fatal failure on protocol errors.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::time::{Duration, Instant};

use bytes::Bytes;

use nak_abi::wire::{
    ERR_BUSY, MAX_REQUEST_HEADERS_BYTES, MAX_RESPONSE_HEADERS_BYTES, MUX_INITIAL_REQ_CONN_CREDIT,
    MUX_INITIAL_REQ_STREAM_CREDIT, MUX_KIND_CREDIT, MUX_KIND_DATA, MUX_KIND_FIN, MUX_KIND_HEADERS, MUX_KIND_PING,
    MUX_KIND_PONG, MUX_KIND_RESET, MUX_KIND_STOP, MUX_MAX_DATA_PAYLOAD, MUX_MAX_FIELD, MUX_MAX_REQ_STREAM_CREDIT,
    MUX_MAX_RESP_STREAM_CREDIT, MUX_MAX_STREAMS, MUX_WRITE_SLICE_BYTES, MuxFrameHeader,
};

use crate::{IDLE_TIMEOUT, KEEP_ALIVE_INTERVAL};

/// Minimum `poll_write` buffer capacity (fits a maximum-size opening `HEADERS` plus its trailing control frames).
pub const MIN_WRITE_ROOM: usize = FRAME_HEADER_BYTES + MAX_REQUEST_HEADERS_BYTES as usize + OPENING_TAIL_BYTES;
const FRAME_HEADER_BYTES: usize = size_of::<MuxFrameHeader>();
/// Space reserved after a client's opening `HEADERS` for its initial `CREDIT` and optional `STOP` frames.
const OPENING_TAIL_BYTES: usize = 2 * FRAME_HEADER_BYTES;
const MAX_RESPONSE_HEADERS: u8 = 2;
const MAX_CONTROL_FRAMES: usize = 16 * MUX_MAX_STREAMS;
/// The time after the last grant of a stream when a grant is due at one payload, below half of its window.
const CREDIT_STEP_INTERVAL: Duration = Duration::from_millis(10);

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MuxRole {
    Client,
    Server,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MuxEvent {
    /// The first `HEADERS` on a stream opens it on the server.
    Headers {
        stream_id: u32,
        payload: Vec<u8>,
    },
    Data {
        stream_id: u32,
        payload: Vec<u8>,
    },
    Fin {
        stream_id: u32,
    },
    Reset {
        stream_id: u32,
        code: u32,
    },
    /// Peer sent `STOP` and unsent data was dropped. The stream keeps its slot until `reset_send` replies with `code`.
    Stopped {
        stream_id: u32,
        code: u32,
    },
}

/// Fatal connection error requiring the caller to close the TCP connection.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MuxError {
    /// Peer sent a disallowed frame, requiring `close_notify` and immediate TCP socket closure.
    Protocol(&'static str),
    IdleTimeout,
}

impl fmt::Display for MuxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Protocol(reason) => write!(f, "protocol error, {reason}"),
            Self::IdleTimeout => f.write_str("the connection timed out while idle"),
        }
    }
}

#[rustfmt::skip]
pub struct TcpMux {
    role           : MuxRole,
    streams        : HashMap<u32, MuxStream>,
    /// Highest stream id whose opening `HEADERS` was sent (client) or read (server).
    max_seen_id    : u32,
    next_stream_id : u32,
    /// Client streams waiting to emit their opening `HEADERS` frame, ordered by stream id.
    unopened       : VecDeque<UnopenedStream>,
    conn_credit    : ConnCredit,
    pending_pong   : bool,
    pending_ping   : bool,
    /// Tier 0 `CREDIT`, `STOP`, and `RESET` frames of opened streams.
    control        : VecDeque<MuxFrameHeader>,
    ready          : VecDeque<u32>,
    /// Client streams waiting for connection credit in FIFO order.
    credit_waiters : VecDeque<u32>,
    inbound        : Vec<u8>,
    partial_since  : Option<Instant>,
    last_activity  : Instant,
    next_ping_at   : Option<Instant>,
    /// Sorted stream ids whose send half was reset by the latest `handle_timeout` returning `Ok(true)`.
    reset_sends    : Vec<u32>,
}

impl TcpMux {
    pub fn new(role: MuxRole, now: Instant) -> Self {
        Self::with_conn_window(role, now, MUX_INITIAL_REQ_CONN_CREDIT)
    }

    /// Queues a new client stream (`headers` packs the request header, slug, route, and metadata).
    /// Returns `None` on servers, at `MUX_MAX_STREAMS`, or when `headers.len()` is outside `1..=MAX_REQUEST_HEADERS_BYTES`.
    pub fn open_stream(&mut self, headers: Vec<u8>, initial_resp_credit: u32, fin_after_headers: bool) -> Option<u32> {
        let is_valid = self.role == MuxRole::Client
            && self.streams.len() < MUX_MAX_STREAMS
            && (1..=MAX_REQUEST_HEADERS_BYTES as usize).contains(&headers.len());
        if !is_valid {
            return None;
        }
        let stream_id = self.next_stream_id;
        self.next_stream_id = stream_id.checked_add(1)?;
        let credit = initial_resp_credit.min(MUX_MAX_RESP_STREAM_CREDIT);
        let mut stream = MuxStream::new(MUX_INITIAL_REQ_STREAM_CREDIT, credit, self.last_activity);
        stream.is_opening_sent = false;
        stream.opening_credit = credit;
        let headers_len = headers.len();
        self.unopened.push_back(UnopenedStream {
            stream_id,
            headers_len: headers_len as u32,
        });
        stream.outgoing.push_back(Outgoing::Headers(headers));
        stream.is_fin_queued = fin_after_headers;
        self.streams.insert(stream_id, stream);
        self.schedule(stream_id);
        Some(stream_id)
    }

    /// Queues `DATA` and optional `FIN` (requires the initial response `HEADERS` to be queued first on the server).
    pub fn send_data(&mut self, stream_id: u32, bytes: Bytes, fin: bool) {
        let Some(stream) = self.streams.get_mut(&stream_id) else {
            return;
        };
        if stream.send != SendHalf::Open || stream.is_fin_queued {
            return;
        }
        let is_before_response = self.role == MuxRole::Server && stream.response_headers == 0;
        debug_assert!(
            !is_before_response,
            "a server stream sends DATA before its response HEADERS"
        );
        if is_before_response {
            return;
        }
        if !bytes.is_empty() {
            stream.outgoing.push_back(Outgoing::Data { bytes, sent: 0 });
        }
        stream.is_fin_queued = fin;
        self.schedule(stream_id);
    }

    pub fn send_headers(&mut self, stream_id: u32, headers: Vec<u8>) {
        let Some(stream) = self.streams.get_mut(&stream_id) else {
            return;
        };
        let is_valid = self.role == MuxRole::Server
            && stream.send == SendHalf::Open
            && !stream.is_fin_queued
            && stream.response_headers < MAX_RESPONSE_HEADERS
            && (1..=MAX_RESPONSE_HEADERS_BYTES as usize).contains(&headers.len());
        if !is_valid {
            return;
        }
        stream.response_headers += 1;
        stream.outgoing.push_back(Outgoing::Headers(headers));
        self.schedule(stream_id);
    }

    /// Returns `true` once `stream_id` has emitted its `FIN` frame.
    pub fn has_sent_fin(&self, stream_id: u32) -> bool {
        self.streams
            .get(&stream_id)
            .is_some_and(|stream| stream.send == SendHalf::FinSent)
    }

    pub fn queued_send_len(&self, stream_id: u32) -> usize {
        self.streams.get(&stream_id).map_or(0, MuxStream::unsent_len)
    }

    pub fn buffered_bytes(&self) -> usize {
        self.inbound.len()
    }

    pub fn partial_frame_since(&self) -> Option<Instant> {
        self.partial_since
    }

    pub fn has_pending_write(&self) -> bool {
        self.pending_pong
            || self.pending_ping
            || self.conn_credit.pending > 0
            || !self.control.is_empty()
            || !self.ready.is_empty()
    }

    pub fn is_credit_paused(&self) -> bool {
        self.conn_credit.is_paused
    }

    pub fn last_activity(&self) -> Instant {
        self.last_activity
    }

    /// Pauses or resumes server request `CREDIT` replenishment while global memory is over cap. A resume returns the
    /// connection credit, and the stream credit waits for `handle_bytes_consumed`, since the owner of a stream knows
    /// its window.
    pub fn set_credit_paused(&mut self, is_paused: bool) {
        if self.role != MuxRole::Server || self.conn_credit.is_paused == is_paused {
            return;
        }
        self.conn_credit.is_paused = is_paused;
        if is_paused {
            return;
        }
        self.conn_credit.return_bytes(0, false);
    }

    pub fn grant_credit(&mut self, stream_id: u32, delta: u32) {
        if self.role != MuxRole::Client {
            return;
        }
        let Some(stream) = self.streams.get_mut(&stream_id) else {
            return;
        };
        if stream.recv != RecvHalf::Open {
            return;
        }
        let delta = delta.min(MUX_MAX_RESP_STREAM_CREDIT - (stream.recv_window + stream.recv_unconsumed));
        stream.recv_window += delta;
        queue_credit(stream_id, stream, delta, &mut self.control);
    }

    /// Marks `count` delivered bytes as consumed (including request `HEADERS` on the server) and replenishes stream
    /// credit toward `desired_window`. A grant is due at half the window, at the smaller of half the window and
    /// `MUX_MAX_DATA_PAYLOAD` once `CREDIT_STEP_INTERVAL` passed at `now` since the last grant of the stream, when the
    /// peer window is empty, or with `force_flush`. A server stream grants at most `MUX_INITIAL_REQ_STREAM_CREDIT`, and
    /// a stream marked with `skip_credit_pause` at most `MUX_MAX_REQ_STREAM_CREDIT`.
    pub fn handle_bytes_consumed(
        &mut self,
        stream_id: u32,
        count: u32,
        desired_window: u32,
        force_flush: bool,
        now: Instant,
    ) {
        let Some(stream) = self.streams.get_mut(&stream_id) else {
            return;
        };
        let count = count.min(stream.recv_unconsumed);
        stream.recv_unconsumed -= count;
        self.conn_credit.return_bytes(count, stream.skips_credit_pause);
        if stream.recv != RecvHalf::Open || (self.conn_credit.is_paused && !stream.skips_credit_pause) {
            return;
        }
        let cap = match self.role {
            MuxRole::Client => MUX_MAX_RESP_STREAM_CREDIT,
            MuxRole::Server if stream.skips_credit_pause => MUX_MAX_REQ_STREAM_CREDIT,
            MuxRole::Server => MUX_INITIAL_REQ_STREAM_CREDIT,
        };
        replenish_stream_credit(
            stream_id,
            stream,
            desired_window.min(cap),
            force_flush,
            now,
            &mut self.control,
        );
    }

    /// Marks `stream_id` so consumed bytes still return connection and stream credit while request credit is paused,
    /// used for streams whose incoming bytes fill memory already reserved by the server, and lifts its stream credit to
    /// `MUX_MAX_REQ_STREAM_CREDIT`.
    pub fn skip_credit_pause(&mut self, stream_id: u32) {
        if let Some(stream) = self.streams.get_mut(&stream_id) {
            stream.skips_credit_pause = true;
        }
    }

    /// Sends `STOP` on the receive half and discards incoming data within granted credit until `FIN` or `RESET`.
    pub fn stop_recv(&mut self, stream_id: u32, code: u32) {
        let Some(stream) = self.streams.get_mut(&stream_id) else {
            return;
        };
        if stream.recv != RecvHalf::Open {
            return;
        }
        stream.recv = RecvHalf::StoppedWaitingPeer;
        self.conn_credit.return_bytes(stream.recv_unconsumed, true);
        stream.recv_unconsumed = 0;
        if stream.is_opening_sent {
            self.control.push_back(build_frame(stream_id, MUX_KIND_STOP, code));
        } else {
            stream.recv_window = 0;
            stream.opening_credit = 0;
            stream.opening_stop = Some(code);
        }
    }

    /// Resets the send half of a stream with `code` (including in reply to `Stopped`).
    /// Client streams whose opening `HEADERS` frame has not been emitted yet are dropped without sending a frame.
    pub fn reset_send(&mut self, stream_id: u32, code: u32) {
        let Some(stream) = self.streams.get_mut(&stream_id) else {
            return;
        };
        if !matches!(stream.send, SendHalf::Open | SendHalf::Stopped) {
            return;
        }
        if !stream.is_opening_sent {
            self.streams.remove(&stream_id);
            self.unopened.retain(|unopened| unopened.stream_id != stream_id);
            self.ready.retain(|&ready| ready != stream_id);
            self.credit_waiters.retain(|&waiter| waiter != stream_id);
            self.wake_credit_waiters();
            if let Some(next) = self.unopened.front() {
                self.schedule(next.stream_id);
            }
            return;
        }
        stream.outgoing.clear();
        stream.data_blocked_since = None;
        stream.is_fin_queued = false;
        stream.send = SendHalf::ResetSent;
        self.control.push_back(build_frame(stream_id, MUX_KIND_RESET, code));
        self.remove_if_closed(stream_id);
    }

    pub fn set_keep_alive(&mut self, is_active: bool, now: Instant) {
        self.next_ping_at = match (is_active, self.next_ping_at) {
            (true, Some(at)) => Some(at),
            (true, None) => Some(now + KEEP_ALIVE_INTERVAL),
            (false, _) => None,
        };
    }

    /// Feeds decrypted peer bytes (which may split frames) and returns all completed stream events.
    pub fn feed_bytes(&mut self, bytes: &[u8], now: Instant) -> Result<Vec<MuxEvent>, MuxError> {
        if !bytes.is_empty() {
            self.last_activity = now;
        }
        let mut inbound = std::mem::take(&mut self.inbound);
        inbound.extend_from_slice(bytes);
        let mut events = Vec::new();
        let mut unread = inbound.as_slice();
        while let Some((header_bytes, rest)) = unread.split_first_chunk::<FRAME_HEADER_BYTES>() {
            let header = MuxFrameHeader::from_le_bytes(header_bytes);
            let payload_len = self.validate_frame_header(&header)?;
            let Some((payload, after)) = rest.split_at_checked(payload_len) else {
                break;
            };
            self.handle_frame(header, payload, &mut events)?;
            unread = after;
        }
        let at = inbound.len() - unread.len();
        inbound.drain(..at);
        if inbound.is_empty() {
            self.partial_since = None;
        } else if at > 0 || self.partial_since.is_none() {
            self.partial_since = Some(now);
        }
        self.inbound = inbound;
        // @INVARIANT Incoming frames shrink `conn_credit.recv`, so flush owed connection credit if under one max HEADERS
        self.conn_credit.return_bytes(0, false);
        if self.control.len() > MAX_CONTROL_FRAMES {
            return Err(MuxError::Protocol("peer left too many control frames unread"));
        }
        Ok(events)
    }

    pub fn active_streams(&self) -> usize {
        self.streams.len()
    }

    pub fn poll_write(&mut self, out: &mut [u8]) -> usize {
        self.poll_write_at(out, self.last_activity)
    }

    pub fn poll_timeout(&self) -> Option<Instant> {
        let idle_at = self.last_activity + IDLE_TIMEOUT;
        let stall_at = self.find_data_stall_deadline();
        [Some(idle_at), self.next_ping_at, stall_at].into_iter().flatten().min()
    }

    /// Fails the connection when the peer stays silent for `IDLE_TIMEOUT`, or resets with `ERR_BUSY` each stream whose
    /// send half waited on flow-control credit for `IDLE_TIMEOUT` (recording their sorted ids in [`TcpMux::reset_sends`]
    /// and returning `Ok(true)`).
    pub fn handle_timeout(&mut self, now: Instant) -> Result<bool, MuxError> {
        if now >= self.last_activity + IDLE_TIMEOUT {
            return Err(MuxError::IdleTimeout);
        }
        if let Some(ping_at) = self.next_ping_at
            && now >= ping_at
        {
            self.pending_ping = true;
            self.next_ping_at = Some(now + KEEP_ALIVE_INTERVAL);
        }
        if self.find_data_stall_deadline().is_some_and(|at| now >= at) {
            self.reset_stalled_sends(now);
            return Ok(true);
        }
        Ok(false)
    }

    /// Stream ids sorted in ascending order whose send half was reset with `ERR_BUSY` by the latest `handle_timeout`
    /// returning `Ok(true)`.
    pub fn reset_sends(&self) -> &[u32] {
        &self.reset_sends
    }

    /// A mux whose connection credit starts at `window`, so a test or a fuzz target reaches the end of the connection
    /// credit with a few streams. Both sides of a pair take the same window.
    #[cfg(any(test, fuzzing))]
    pub(crate) fn with_small_conn_window(role: MuxRole, now: Instant, window: u32) -> Self {
        Self::with_conn_window(role, now, window)
    }

    /// Whether the stream is still in the table, since a stream with both halves closed leaves it and returns its
    /// unread connection credit.
    #[cfg(any(test, fuzzing))]
    pub(crate) fn holds_stream(&self, stream_id: u32) -> bool {
        self.streams.contains_key(&stream_id)
    }

    pub(crate) fn touch_activity(&mut self, now: Instant) {
        self.last_activity = now;
    }

    pub(crate) fn poll_write_at(&mut self, out: &mut [u8], now: Instant) -> usize {
        assert!(out.len() >= MIN_WRITE_ROOM);
        let mut written = 0;
        for (is_pending, kind) in [
            (&mut self.pending_pong, MUX_KIND_PONG),
            (&mut self.pending_ping, MUX_KIND_PING),
        ] {
            if *is_pending && out.len() - written >= FRAME_HEADER_BYTES {
                written += write_frame(out, written, build_frame(0, kind, 0), &[]);
                *is_pending = false;
            }
        }
        if self.conn_credit.pending > 0 && out.len() - written >= FRAME_HEADER_BYTES {
            let frame = build_frame(0, MUX_KIND_CREDIT, self.conn_credit.pending);
            written += write_frame(out, written, frame, &[]);
            self.conn_credit.pending = 0;
        }
        while let Some(&frame) = self.control.front() {
            if out.len() - written < FRAME_HEADER_BYTES {
                return written;
            }
            written += write_frame(out, written, frame, &[]);
            self.control.pop_front();
        }
        while let Some(stream_id) = self.ready.pop_front() {
            let Some(stream) = self.streams.get_mut(&stream_id) else {
                continue;
            };
            stream.is_queued = false;
            #[expect(
                clippy::indexing_slicing,
                reason = "each frame written above checked its room in out"
            )]
            let slice = self.write_slice(stream_id, &mut out[written..], now);
            written += slice.written;
            match slice.next {
                SliceEnd::MoreReady => self.schedule(stream_id),
                SliceEnd::OutOfRoom => self.schedule_first(stream_id),
                SliceEnd::WaitsForConnCredit => {
                    if let Some(stream) = self.streams.get_mut(&stream_id) {
                        stream.is_queued = true;
                        self.credit_waiters.push_back(stream_id);
                    }
                }
                SliceEnd::Idle => {}
            }
            // @INVARIANT Schedule the next unopened stream only after handling the current stream so credit waiters are
            // queued once
            if let Some(next) = self.unopened.front() {
                self.schedule(next.stream_id);
            }
            if slice.next == SliceEnd::OutOfRoom {
                break;
            }
        }
        written
    }

    fn with_conn_window(role: MuxRole, now: Instant, window: u32) -> Self {
        Self {
            role,
            streams: HashMap::new(),
            max_seen_id: 0,
            next_stream_id: 1,
            unopened: VecDeque::new(),
            conn_credit: ConnCredit {
                is_server: role == MuxRole::Server,
                is_paused: false,
                window,
                send: window,
                recv: window,
                unreturned: 0,
                pending: 0,
            },
            pending_pong: false,
            pending_ping: false,
            control: VecDeque::new(),
            ready: VecDeque::new(),
            credit_waiters: VecDeque::new(),
            inbound: Vec::new(),
            partial_since: None,
            last_activity: now,
            next_ping_at: None,
            reset_sends: Vec::new(),
        }
    }

    #[cold]
    fn reset_stalled_sends(&mut self, now: Instant) {
        self.reset_sends.clear();
        let stalled = (self.streams.iter())
            .filter(|(_, stream)| (stream.data_blocked_since).is_some_and(|since| now >= since + IDLE_TIMEOUT))
            .map(|(&stream_id, _)| stream_id);
        self.reset_sends.extend(stalled);
        self.reset_sends.sort_unstable();
        let reset_sends = std::mem::take(&mut self.reset_sends);
        for &stream_id in &reset_sends {
            self.reset_send(stream_id, ERR_BUSY);
        }
        self.reset_sends = reset_sends;
    }

    fn find_data_stall_deadline(&self) -> Option<Instant> {
        self.streams
            .values()
            .filter_map(|stream| stream.data_blocked_since)
            .min()
            .map(|since| since + IDLE_TIMEOUT)
    }

    fn validate_frame_header(&self, header: &MuxFrameHeader) -> Result<usize, MuxError> {
        let field = header.field();
        let is_stream_zero = header.stream_id == 0;
        let max_headers = match self.role {
            MuxRole::Client => MAX_RESPONSE_HEADERS_BYTES,
            MuxRole::Server => MAX_REQUEST_HEADERS_BYTES,
        };
        match header.kind() {
            MUX_KIND_PING | MUX_KIND_PONG if !is_stream_zero => Err(MuxError::Protocol("PING or PONG off stream 0")),
            MUX_KIND_PING | MUX_KIND_PONG | MUX_KIND_FIN if field != 0 => {
                Err(MuxError::Protocol("a FIN, PING or PONG with a value"))
            }
            MUX_KIND_PING | MUX_KIND_PONG => Ok(0),
            MUX_KIND_CREDIT if field == 0 => Err(MuxError::Protocol("a CREDIT of 0")),
            MUX_KIND_CREDIT if is_stream_zero && self.role == MuxRole::Server => {
                Err(MuxError::Protocol("a CREDIT on stream 0 from the client"))
            }
            _ if is_stream_zero && header.kind() != MUX_KIND_CREDIT => {
                Err(MuxError::Protocol("a stream frame on stream 0"))
            }
            MUX_KIND_FIN | MUX_KIND_RESET | MUX_KIND_STOP | MUX_KIND_CREDIT => Ok(0),
            MUX_KIND_DATA if (1..=MUX_MAX_DATA_PAYLOAD).contains(&field) => Ok(field as usize),
            MUX_KIND_HEADERS if (1..=max_headers).contains(&field) => Ok(field as usize),
            MUX_KIND_DATA | MUX_KIND_HEADERS => Err(MuxError::Protocol("a payload length off its range")),
            _ => Err(MuxError::Protocol("an unknown frame kind")),
        }
    }

    fn handle_frame(
        &mut self,
        header: MuxFrameHeader,
        payload: &[u8],
        events: &mut Vec<MuxEvent>,
    ) -> Result<(), MuxError> {
        let stream_id = header.stream_id;
        let field = header.field();
        match header.kind() {
            MUX_KIND_PING => self.pending_pong = true,
            MUX_KIND_PONG => {}
            MUX_KIND_CREDIT if stream_id == 0 => {
                self.conn_credit.send = self
                    .conn_credit
                    .send
                    .checked_add(field)
                    .filter(|&credit| credit <= self.conn_credit.window)
                    .ok_or(MuxError::Protocol("a connection CREDIT past the window"))?;
                self.wake_credit_waiters();
            }
            MUX_KIND_HEADERS if self.role == MuxRole::Server => {
                self.open_peer_stream(stream_id, payload)?;
                events.push(MuxEvent::Headers {
                    stream_id,
                    payload: payload.to_vec(),
                });
            }
            MUX_KIND_HEADERS => {
                let stream = find_stream(&mut self.streams, self.max_seen_id, stream_id)?
                    .ok_or(MuxError::Protocol("HEADERS after close"))?;
                if matches!(stream.recv, RecvHalf::FinRecv | RecvHalf::ResetRecv) {
                    return Err(MuxError::Protocol("HEADERS after FIN"));
                }
                if stream.response_headers == MAX_RESPONSE_HEADERS {
                    return Err(MuxError::Protocol("a third response HEADERS"));
                }
                stream.response_headers += 1;
                if self.role == MuxRole::Client && stream.response_headers == 1 {
                    stream.last_credit_at = self.last_activity;
                }
                if stream.recv == RecvHalf::Open {
                    events.push(MuxEvent::Headers {
                        stream_id,
                        payload: payload.to_vec(),
                    });
                }
            }
            MUX_KIND_DATA => {
                let is_client = self.role == MuxRole::Client;
                let stream = find_stream(&mut self.streams, self.max_seen_id, stream_id)?
                    .ok_or(MuxError::Protocol("DATA after close"))?;
                if matches!(stream.recv, RecvHalf::FinRecv | RecvHalf::ResetRecv) {
                    return Err(MuxError::Protocol("DATA after FIN"));
                }
                if is_client && stream.response_headers == 0 {
                    return Err(MuxError::Protocol("DATA before HEADERS"));
                }
                let len = payload.len() as u32;
                if len > stream.recv_window {
                    return Err(MuxError::Protocol("DATA past the stream credit"));
                }
                stream.recv_window -= len;
                if !is_client {
                    if len > self.conn_credit.recv {
                        return Err(MuxError::Protocol("DATA past the connection credit"));
                    }
                    self.conn_credit.recv -= len;
                }
                if stream.recv == RecvHalf::Open {
                    stream.recv_unconsumed += len;
                    events.push(MuxEvent::Data {
                        stream_id,
                        payload: payload.to_vec(),
                    });
                } else {
                    self.conn_credit.return_bytes(len, true);
                }
            }
            MUX_KIND_FIN => {
                let is_client = self.role == MuxRole::Client;
                let stream = find_stream(&mut self.streams, self.max_seen_id, stream_id)?
                    .ok_or(MuxError::Protocol("FIN after close"))?;
                if matches!(stream.recv, RecvHalf::FinRecv | RecvHalf::ResetRecv) {
                    return Err(MuxError::Protocol("FIN after FIN"));
                }
                if is_client && stream.response_headers == 0 {
                    return Err(MuxError::Protocol("FIN before HEADERS"));
                }
                if stream.recv == RecvHalf::Open {
                    events.push(MuxEvent::Fin { stream_id });
                }
                stream.recv = RecvHalf::FinRecv;
                self.remove_if_closed(stream_id);
            }
            MUX_KIND_RESET => {
                let Some(stream) = find_stream(&mut self.streams, self.max_seen_id, stream_id)? else {
                    return Ok(());
                };
                if !matches!(stream.recv, RecvHalf::Open | RecvHalf::StoppedWaitingPeer) {
                    return Ok(());
                }
                if stream.recv == RecvHalf::Open {
                    events.push(MuxEvent::Reset { stream_id, code: field });
                }
                stream.recv = RecvHalf::ResetRecv;
                self.conn_credit.return_bytes(stream.recv_unconsumed, true);
                stream.recv_unconsumed = 0;
                self.remove_if_closed(stream_id);
            }
            MUX_KIND_STOP => {
                let Some(stream) = find_stream(&mut self.streams, self.max_seen_id, stream_id)? else {
                    return Ok(());
                };
                if stream.send != SendHalf::Open {
                    return Ok(());
                }
                // @SECURITY Retain the stream slot until the caller replies with `RESET` (RFC 9000 section 3.5) to bound
                // active slots
                stream.outgoing.clear();
                stream.data_blocked_since = None;
                stream.is_fin_queued = false;
                stream.send = SendHalf::Stopped;
                events.push(MuxEvent::Stopped { stream_id, code: field });
            }
            MUX_KIND_CREDIT => {
                let send_cap = match self.role {
                    MuxRole::Client => MUX_MAX_REQ_STREAM_CREDIT,
                    MuxRole::Server => MUX_MAX_RESP_STREAM_CREDIT,
                };
                let Some(stream) = find_stream(&mut self.streams, self.max_seen_id, stream_id)? else {
                    return Ok(());
                };
                if stream.send != SendHalf::Open {
                    return Ok(());
                }
                stream.send_credit = stream
                    .send_credit
                    .checked_add(field)
                    .filter(|&credit| credit <= send_cap)
                    .ok_or(MuxError::Protocol("a stream CREDIT past the window"))?;
                stream.data_blocked_since = None;
                self.schedule(stream_id);
            }
            _ => return Err(MuxError::Protocol("an unknown frame kind")),
        }
        Ok(())
    }

    fn open_peer_stream(&mut self, stream_id: u32, headers: &[u8]) -> Result<(), MuxError> {
        if stream_id <= self.max_seen_id {
            return Err(MuxError::Protocol("HEADERS on a stream that opened before"));
        }
        if self.streams.len() >= MUX_MAX_STREAMS {
            return Err(MuxError::Protocol("a stream past MUX_MAX_STREAMS"));
        }
        let len = headers.len() as u32;
        if len > self.conn_credit.recv {
            return Err(MuxError::Protocol("HEADERS past the connection credit"));
        }
        self.conn_credit.recv -= len;
        let mut stream = MuxStream::new(0, MUX_INITIAL_REQ_STREAM_CREDIT - len, self.last_activity);
        stream.recv_unconsumed = len;
        self.streams.insert(stream_id, stream);
        self.max_seen_id = stream_id;
        Ok(())
    }

    fn write_slice(&mut self, stream_id: u32, out: &mut [u8], now: Instant) -> Slice {
        let is_client = self.role == MuxRole::Client;
        let Some(stream) = self.streams.get_mut(&stream_id) else {
            return Slice::new(0, SliceEnd::Idle);
        };
        let opening = self.unopened.front().map(|unopened| unopened.stream_id);
        if !stream.is_opening_sent && opening != Some(stream_id) {
            return Slice::new(0, SliceEnd::Idle);
        }
        let budget = out.len().min(MUX_WRITE_SLICE_BYTES);
        let mut written = 0;
        while let Some(item) = stream.outgoing.front_mut() {
            // @INVARIANT `HEADERS` frames cannot be split, so reserve connection credit for the next queued opening `HEADERS`
            let reserved = match self.unopened.front() {
                Some(next) if next.stream_id != stream_id => next.headers_len,
                _ => 0,
            };
            let conn_credit = if is_client {
                self.conn_credit.send.saturating_sub(reserved)
            } else {
                u32::MAX
            };
            match item {
                Outgoing::Headers(headers) => {
                    let len = headers.len();
                    let tail = if stream.is_opening_sent { 0 } else { OPENING_TAIL_BYTES };
                    if written + FRAME_HEADER_BYTES + len + tail > out.len() {
                        return Slice::new(written, SliceEnd::OutOfRoom);
                    }
                    if is_client && (len as u32 > conn_credit || len as u32 > stream.send_credit) {
                        return Slice::new(written, SliceEnd::WaitsForConnCredit);
                    }
                    let frame = build_frame(stream_id, MUX_KIND_HEADERS, len as u32);
                    written += write_frame(out, written, frame, headers);
                    if is_client {
                        stream.send_credit -= len as u32;
                        self.conn_credit.send -= len as u32;
                    }
                    stream.outgoing.pop_front();
                    if !stream.is_opening_sent {
                        // @INVARIANT Emit initial `CREDIT` and `STOP` right after opening `HEADERS` so frames cannot
                        // precede stream creation
                        stream.is_opening_sent = true;
                        self.max_seen_id = stream_id;
                        self.unopened.pop_front();
                        if stream.opening_credit > 0 && stream.recv == RecvHalf::Open {
                            let frame = build_frame(stream_id, MUX_KIND_CREDIT, stream.opening_credit);
                            written += write_frame(out, written, frame, &[]);
                        }
                        if let Some(code) = stream.opening_stop.take() {
                            written += write_frame(out, written, build_frame(stream_id, MUX_KIND_STOP, code), &[]);
                        }
                    }
                }
                Outgoing::Data { bytes, sent } => {
                    let room = budget.saturating_sub(written + FRAME_HEADER_BYTES);
                    let allowed = (bytes.len() - *sent)
                        .min(room)
                        .min(MUX_MAX_DATA_PAYLOAD as usize)
                        .min(stream.send_credit as usize)
                        .min(conn_credit as usize);
                    if allowed == 0 {
                        let end = if room == 0 {
                            if written == 0 {
                                SliceEnd::OutOfRoom
                            } else {
                                SliceEnd::MoreReady
                            }
                        } else if stream.send_credit == 0 {
                            // @SECURITY Track flow-control stalls per stream on `DATA` frames so cycling one active stream
                            // or sending `PING` frames cannot hold 127 stalled streams open past `IDLE_TIMEOUT`
                            if !is_client {
                                stream.data_blocked_since.get_or_insert(now);
                            }
                            SliceEnd::Idle
                        } else {
                            SliceEnd::WaitsForConnCredit
                        };
                        return Slice::new(written, end);
                    }
                    let frame = build_frame(stream_id, MUX_KIND_DATA, allowed as u32);
                    #[expect(clippy::indexing_slicing, reason = "allowed is at most the unsent bytes")]
                    let payload = &bytes[*sent..*sent + allowed];
                    written += write_frame(out, written, frame, payload);
                    *sent += allowed;
                    stream.send_credit -= allowed as u32;
                    if is_client {
                        self.conn_credit.send -= allowed as u32;
                    } else {
                        stream.data_blocked_since = (*sent < bytes.len() && stream.send_credit == 0).then_some(now);
                    }
                    if *sent == bytes.len() {
                        stream.outgoing.pop_front();
                    }
                }
            }
            if written >= budget {
                break;
            }
        }
        if !stream.outgoing.is_empty() {
            return Slice::new(written, SliceEnd::MoreReady);
        }
        if stream.is_fin_queued {
            if out.len() - written < FRAME_HEADER_BYTES {
                return Slice::new(written, SliceEnd::OutOfRoom);
            }
            written += write_frame(out, written, build_frame(stream_id, MUX_KIND_FIN, 0), &[]);
            stream.is_fin_queued = false;
            stream.send = SendHalf::FinSent;
            self.remove_if_closed(stream_id);
        }
        Slice::new(written, SliceEnd::Idle)
    }

    fn schedule(&mut self, stream_id: u32) {
        if let Some(stream) = self.streams.get_mut(&stream_id)
            && !stream.is_queued
            && stream.has_output()
        {
            stream.is_queued = true;
            self.ready.push_back(stream_id);
        }
    }

    fn schedule_first(&mut self, stream_id: u32) {
        if let Some(stream) = self.streams.get_mut(&stream_id) {
            stream.is_queued = true;
            self.ready.push_front(stream_id);
        }
    }

    fn wake_credit_waiters(&mut self) {
        for waiter in std::mem::take(&mut self.credit_waiters) {
            if let Some(stream) = self.streams.get_mut(&waiter) {
                stream.is_queued = false;
                self.schedule(waiter);
            }
        }
    }

    // Returns any remaining unconsumed request credit to the client when removing a closed stream.
    fn remove_if_closed(&mut self, stream_id: u32) {
        let Some(stream) = self.streams.get(&stream_id) else {
            return;
        };
        let is_send_closed = matches!(stream.send, SendHalf::FinSent | SendHalf::ResetSent);
        let is_recv_closed = matches!(stream.recv, RecvHalf::FinRecv | RecvHalf::ResetRecv);
        if !is_send_closed || !is_recv_closed {
            return;
        }
        let unconsumed = stream.recv_unconsumed;
        self.streams.remove(&stream_id);
        self.conn_credit.return_bytes(unconsumed, true);
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum SendHalf {
    Open,
    Stopped,
    FinSent,
    ResetSent,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum RecvHalf {
    Open,
    FinRecv,
    ResetRecv,
    /// Local side sent `STOP` and discards incoming data until the peer sends `FIN` or `RESET`.
    StoppedWaitingPeer,
}

struct UnopenedStream {
    stream_id: u32,
    headers_len: u32,
}

#[rustfmt::skip]
struct ConnCredit {
    is_server  : bool,
    is_paused  : bool,
    window     : u32,
    /// Remaining request bytes the client may send.
    send       : u32,
    /// Remaining request bytes the server still accepts from the client.
    recv       : u32,
    /// Consumed or dropped request bytes waiting for a server connection `CREDIT`.
    unreturned : u32,
    pending    : u32,
}

impl ConnCredit {
    // @INVARIANT `HEADERS` frames cannot split, so replenish connection credit whenever `recv` drops below one max HEADERS
    fn return_bytes(&mut self, count: u32, skips_pause: bool) {
        if !self.is_server {
            return;
        }
        if self.is_paused {
            // Bytes that do not add memory return at once, and the parked bytes of other streams stay parked
            if skips_pause {
                self.pending += count;
                self.recv += count;
            } else {
                self.unreturned += count;
            }
            return;
        }
        self.unreturned += count;
        let is_due = self.unreturned >= self.window / 2 || self.recv < MAX_REQUEST_HEADERS_BYTES;
        if self.unreturned > 0 && is_due {
            self.pending += self.unreturned;
            self.recv += self.unreturned;
            self.unreturned = 0;
        }
    }
}

#[rustfmt::skip]
struct MuxStream {
    send               : SendHalf,
    recv               : RecvHalf,
    /// True once the opening `HEADERS` frame has been emitted (always true on the server).
    is_opening_sent    : bool,
    outgoing           : VecDeque<Outgoing>,
    data_blocked_since : Option<Instant>,
    is_fin_queued      : bool,
    /// Remaining bytes this side may send (request bytes on the client, response body on the server).
    send_credit        : u32,
    opening_credit     : u32,
    opening_stop       : Option<u32>,
    /// Credited bytes this side granted that the peer has not yet sent.
    recv_window        : u32,
    /// Credited bytes `feed_bytes` delivered that the caller has not yet consumed.
    recv_unconsumed    : u32,
    /// Count of response `HEADERS` frames sent (server) or received (client).
    response_headers   : u8,
    is_queued          : bool,
    skips_credit_pause : bool,
    /// The time of the last grant of the stream, or of the first response `HEADERS` of a client stream.
    last_credit_at     : Instant,
}

impl MuxStream {
    fn new(send_credit: u32, recv_window: u32, last_credit_at: Instant) -> Self {
        Self {
            send: SendHalf::Open,
            recv: RecvHalf::Open,
            is_opening_sent: true,
            outgoing: VecDeque::new(),
            data_blocked_since: None,
            is_fin_queued: false,
            send_credit,
            opening_credit: 0,
            opening_stop: None,
            recv_window,
            recv_unconsumed: 0,
            response_headers: 0,
            is_queued: false,
            skips_credit_pause: false,
            last_credit_at,
        }
    }

    fn has_output(&self) -> bool {
        self.send == SendHalf::Open && (!self.outgoing.is_empty() || self.is_fin_queued)
    }

    fn unsent_len(&self) -> usize {
        self.outgoing.iter().map(Outgoing::unsent_len).sum()
    }
}

enum Outgoing {
    Headers(Vec<u8>),
    Data { bytes: Bytes, sent: usize },
}

impl Outgoing {
    fn unsent_len(&self) -> usize {
        match self {
            Self::Headers(headers) => headers.len(),
            Self::Data { bytes, sent } => bytes.len() - sent,
        }
    }
}

struct Slice {
    written: usize,
    next: SliceEnd,
}

impl Slice {
    fn new(written: usize, next: SliceEnd) -> Self {
        Self { written, next }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum SliceEnd {
    MoreReady,
    /// Output buffer is full, keeping this stream at the front of `ready` for the next `poll_write`.
    OutOfRoom,
    WaitsForConnCredit,
    Idle,
}

#[expect(
    clippy::expect_used,
    reason = "every caller passes a frame kind constant of the mux, each under 16"
)]
fn build_frame(stream_id: u32, kind: u8, field: u32) -> MuxFrameHeader {
    MuxFrameHeader::new(stream_id, kind, field.min(MUX_MAX_FIELD)).expect("a mux kind fits 4 bits")
}

#[expect(
    clippy::indexing_slicing,
    reason = "every caller checked room in out for the frame from start"
)]
fn write_frame(out: &mut [u8], start: usize, header: MuxFrameHeader, payload: &[u8]) -> usize {
    let payload_at = start + FRAME_HEADER_BYTES;
    out[start..payload_at].copy_from_slice(&header.to_le_bytes());
    out[payload_at..payload_at + payload.len()].copy_from_slice(payload);
    FRAME_HEADER_BYTES + payload.len()
}

/// Looks up an opened stream by id, returning `None` if closed or `Err` if not yet opened.
fn find_stream(
    streams: &mut HashMap<u32, MuxStream>,
    max_seen_id: u32,
    stream_id: u32,
) -> Result<Option<&mut MuxStream>, MuxError> {
    match streams.get_mut(&stream_id) {
        Some(stream) if stream.is_opening_sent => Ok(Some(stream)),
        None if stream_id <= max_seen_id => Ok(None),
        _ => Err(MuxError::Protocol("a frame on a stream that was not opened")),
    }
}

fn replenish_stream_credit(
    stream_id: u32,
    stream: &mut MuxStream,
    desired: u32,
    force_flush: bool,
    now: Instant,
    control: &mut VecDeque<MuxFrameHeader>,
) {
    let delta = desired.saturating_sub(stream.recv_window + stream.recv_unconsumed);
    let half = (desired / 2).max(1);
    let is_step_due = delta >= half.min(MUX_MAX_DATA_PAYLOAD)
        && now.saturating_duration_since(stream.last_credit_at) >= CREDIT_STEP_INTERVAL;
    let is_due = delta >= half || is_step_due || stream.recv_window == 0 || force_flush;
    if delta > 0 && is_due {
        stream.recv_window += delta;
        stream.last_credit_at = now;
        queue_credit(stream_id, stream, delta, control);
    }
}

/// Queues stream `CREDIT` in Tier 0 if opened, or folds it into `opening_credit` beforehand.
fn queue_credit(stream_id: u32, stream: &mut MuxStream, delta: u32, control: &mut VecDeque<MuxFrameHeader>) {
    if delta == 0 {
        return;
    }
    if stream.is_opening_sent {
        control.push_back(build_frame(stream_id, MUX_KIND_CREDIT, delta));
    } else {
        stream.opening_credit += delta;
    }
}

#[cfg(test)]
mod tests;
