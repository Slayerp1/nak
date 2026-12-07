use std::collections::VecDeque;
use std::ops::Range;
use std::time::Instant;

use bytes::Bytes;
use quinn_proto::{Connection, ReadError, StreamId, VarInt, WriteError};
use sha2::{Digest, Sha256};

use nak_abi::nak_file::NakHeader;
use nak_abi::wire::{
    CONTENT_BYTES, CONTENT_UTF8, ERR_BUSY, FLIGHT1_HAS_ROUTE_PAYLOAD, FLIGHT1_NAK_FOLLOWS, FLIGHT1_NAK_UP_TO_DATE,
    FLIGHT1_NOT_FOUND, Flight1RequestHeader, Flight1ResponseHeader, OUTCOME_APP_ERROR, OUTCOME_GATEWAY_ERROR,
    OUTCOME_OK, RequestHeader, ResponseHeader, TRANSPORT_ERR_BUSY, TRANSPORT_ERR_REQUEST_TOO_LARGE, WIRE_OP_FETCH_SYM,
    WIRE_OP_OPEN_APP, WIRE_OP_STREAM,
};
use nak_transport::TcpMux;

pub(super) const KILL_REASON: &[u8] = b"the simulated server closes the connection";
const SLUG: &str = "app";
const APP_ERROR_CODE: u32 = 500;
const FLIGHT1_REQUEST_BYTES: usize = size_of::<Flight1RequestHeader>();
const REQUEST_HEAD_BYTES: usize = size_of::<RequestHeader>();

/// What the server does with a request once its handler runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    /// An `OK` head and `body` in pieces of `split` bytes, its length announced when `is_sized`, then the end.
    Ok {
        body: Vec<u8>,
        split: usize,
        is_sized: bool,
    },
    /// A Flight 1 app image followed on the same stream by a prefetched route reply, split into pieces of `split` bytes.
    AppAndRoute {
        image: Vec<u8>,
        route: Vec<u8>,
        split: usize,
        is_sized: bool,
    },
    /// An `OK` head and `body` in pieces of `split` bytes, with the stream left open.
    Open { body: Vec<u8>, split: usize },
    /// An `APP_ERROR` head with `body`.
    AppError { body: Vec<u8> },
    /// A gateway head with the transport `code` and `body_len_hint`.
    Gateway { code: u32, body_len_hint: u32 },
    /// A reset of the stream with `ERR_BUSY`, ahead of any byte of the answer or right after an `OK` head.
    BusyReset { after_head: bool },
    /// A handler that keeps running until the test answers it with `SimServer::answer_held`.
    Hold,
    /// The close of the whole connection, ahead of any byte of the answer or right after an `OK` head.
    Kill { after_head: bool },
}

impl Answer {
    /// An `OK` answer of `body` in one piece with its length announced.
    pub(crate) fn ok(body: &[u8]) -> Self {
        Self::Ok {
            body: body.to_vec(),
            split: body.len().max(1),
            is_sized: true,
        }
    }

    /// Whether the handler runs ahead of this answer, which the gateway refusals of `Busy` and of a body past the limit
    /// skip.
    pub(super) fn runs_handler(&self) -> bool {
        !matches!(
            self,
            Self::Gateway {
                code: TRANSPORT_ERR_BUSY | TRANSPORT_ERR_REQUEST_TOO_LARGE,
                ..
            }
        )
    }

    pub(super) fn format_label(&self) -> String {
        match self {
            Self::Ok { body, split, is_sized } => format!("ok {} bytes in {split} sized {is_sized}", body.len()),
            Self::AppAndRoute {
                image,
                route,
                split,
                is_sized,
            } => format!(
                "app {} bytes + route {} bytes in {split} sized {is_sized}",
                image.len(),
                route.len()
            ),
            Self::Open { body, split } => format!("open {} bytes in {split}", body.len()),
            Self::AppError { body } => format!("app error {} bytes", body.len()),
            Self::Gateway { code, body_len_hint } => format!("gateway {code} hint {body_len_hint}"),
            Self::BusyReset { after_head } => format!("busy reset after head {after_head}"),
            Self::Hold => "hold".to_owned(),
            Self::Kill { after_head } => format!("kill after head {after_head}"),
        }
    }
}

/// One request of a connection to the server, from its first byte to the end of its answer.
#[rustfmt::skip]
pub(super) struct Request {
    pub(super) serial : usize,
    pub(super) stream : ServerStream,
    pub(super) state  : RequestState,
    bytes             : Vec<u8>,
    head              : Option<RequestHead>,
    output            : VecDeque<Bytes>,
    ending            : Ending,
    /// Whether the first piece of `output` is the head of the answer, which TCP sends as `HEADERS`.
    has_head          : bool,
    /// Whether the ending must reach the client after the head, so it goes out one round after the last piece.
    follows_head      : bool,
    /// The round from which the ending may go out, set once the last piece of the answer left.
    ending_from       : Option<u64>,
}

impl Request {
    pub(super) fn new(serial: usize, stream: ServerStream) -> Self {
        Self {
            serial,
            stream,
            state: RequestState::Reading,
            bytes: Vec::new(),
            head: None,
            output: VecDeque::new(),
            ending: Ending::Fin,
            has_head: false,
            follows_head: false,
            ending_from: None,
        }
    }

    /// The name of the request once its head arrived, its path or `symbols/` and its slug.
    pub(super) fn find_name(&self) -> Option<&str> {
        self.head.as_ref().map(|head| head.name.as_str())
    }

    /// Whether the head and the whole body of the request arrived, so its handler may run.
    pub(super) fn is_whole(&self) -> bool {
        self.head.as_ref().is_some_and(|head| self.bytes.len() >= head.len)
    }

    pub(super) fn take_bytes(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
        if self.head.is_none() {
            self.head = parse_request_head(&self.bytes);
        }
    }

    pub(super) fn end(&mut self) {
        self.state = RequestState::Done;
    }

    /// Turns `answer` into the bytes of the answer and its ending, which the next writes send.
    pub(super) fn start(&mut self, answer: &Answer) {
        let kind = self.head.as_ref().map_or(RequestKind::Call, |head| head.kind);
        let cached_sha256 = self.head.as_ref().map_or([0; 32], |head| head.cached_sha256);
        let ok_head = || build_ok_head(kind, &[], false);
        let (head, body, split, ending) = match answer {
            Answer::Hold => {
                self.state = RequestState::Held;
                return;
            }
            Answer::Ok { body, split, .. } if kind == RequestKind::Load => {
                let (head, image) = build_image_answer(body, 0, &cached_sha256);
                (head, image, *split, Ending::Fin)
            }
            Answer::Ok { body, split, is_sized } => {
                (build_ok_head(kind, body, *is_sized), body.clone(), *split, Ending::Fin)
            }
            Answer::AppAndRoute {
                image,
                route,
                split,
                is_sized,
            } => {
                let (head, image) = build_image_answer(image, FLIGHT1_HAS_ROUTE_PAYLOAD, &cached_sha256);
                let hint = if *is_sized { route.len() as u32 } else { u32::MAX };
                let route_head = build_head(OUTCOME_OK, 0, hint, route);
                let mut body = Vec::with_capacity(image.len() + route_head.len() + route.len());
                body.extend_from_slice(&image);
                body.extend_from_slice(&route_head);
                body.extend_from_slice(route);
                (head, body, *split, Ending::Fin)
            }
            Answer::Open { body, split } => (build_ok_head(kind, body, false), body.clone(), *split, Ending::Open),
            Answer::AppError { body } => match kind {
                RequestKind::Load => (build_not_found(), Vec::new(), 1, Ending::Fin),
                _ => {
                    let head = build_head(OUTCOME_APP_ERROR, APP_ERROR_CODE, body.len() as u32, body);
                    (head, body.clone(), body.len().max(1), Ending::Fin)
                }
            },
            Answer::Gateway { code, body_len_hint } => match kind {
                RequestKind::Load => (build_not_found(), Vec::new(), 1, Ending::Fin),
                _ => {
                    let head = build_head(OUTCOME_GATEWAY_ERROR, *code, *body_len_hint, &[]);
                    (head, Vec::new(), 1, Ending::Fin)
                }
            },
            Answer::BusyReset { after_head } => {
                let head = if *after_head { ok_head() } else { Vec::new() };
                (head, Vec::new(), 1, Ending::Reset(ERR_BUSY))
            }
            Answer::Kill { after_head } => {
                let head = if *after_head { ok_head() } else { Vec::new() };
                (head, Vec::new(), 1, Ending::Kill)
            }
        };
        self.has_head = !head.is_empty();
        self.follows_head = self.has_head && matches!(ending, Ending::Reset(_) | Ending::Kill);
        self.ending_from = None;
        self.output.clear();
        if !head.is_empty() {
            self.output.push_back(Bytes::from(head));
        }
        let body = Bytes::from(body);
        let split = split.max(1);
        let mut at = 0;
        while at < body.len() {
            let end = (at + split).min(body.len());
            self.output.push_back(body.slice(at..end));
            at = end;
        }
        self.ending = ending;
        self.state = RequestState::Writing;
    }

    /// Reads what the QUIC stream `id` holds of the request and returns how many chunks it read.
    pub(super) fn read_quic(&mut self, connection: &mut Connection, id: StreamId) -> usize {
        let mut recv = connection.recv_stream(id);
        let Ok(mut chunks) = recv.read(true) else {
            return 0;
        };
        let mut moved = 0;
        loop {
            match chunks.next(usize::MAX) {
                Ok(Some(chunk)) => {
                    self.take_bytes(&chunk.bytes);
                    moved += 1;
                }
                Ok(None) | Err(ReadError::Blocked) => break,
                Err(ReadError::Reset(_)) => {
                    self.end();
                    break;
                }
            }
        }
        let _ = chunks.finalize();
        moved
    }

    /// Writes the answer on the QUIC stream `id` as far as its window lets it, then its ending, and returns how much
    /// moved.
    pub(super) fn write_quic(&mut self, connection: &mut Connection, id: StreamId, round: u64, now: Instant) -> usize {
        let mut moved = 0;
        while let Some(piece) = self.output.front_mut() {
            match connection.send_stream(id).write(piece) {
                Ok(written) => {
                    moved += 1;
                    let _ = piece.split_to(written);
                    if piece.is_empty() {
                        self.output.pop_front();
                    }
                }
                Err(WriteError::Blocked) => return moved,
                Err(WriteError::Stopped(_) | WriteError::ClosedStream) => {
                    self.end();
                    return moved;
                }
            }
        }
        if self.ending == Ending::Open || !self.may_end(round) {
            return moved;
        }
        match self.ending {
            Ending::Fin => {
                let _ = connection.send_stream(id).finish();
            }
            Ending::Open => {}
            Ending::Reset(code) => {
                let _ = connection.send_stream(id).reset(VarInt::from_u32(code));
            }
            Ending::Kill => {
                let reason = Bytes::from_static(KILL_REASON);
                connection.close(now, VarInt::from_u32(0), reason);
            }
        }
        // A stream returns its slot to the client once its receive half ends too
        let _ = connection.recv_stream(id).stop(VarInt::from_u32(0));
        self.end();
        moved + 1
    }

    /// Queues the answer on the TCP stream `id` of `mux`, whose credit paces it, and returns how much moved and whether
    /// the answer ends with the close of the connection.
    pub(super) fn write_tcp(&mut self, mux: &mut TcpMux, id: u32, round: u64) -> (usize, bool) {
        let mut moved = 0;
        if self.has_head
            && let Some(head) = self.output.pop_front()
        {
            mux.send_headers(id, head.to_vec());
            self.has_head = false;
            moved += 1;
        }
        let ends_with_data = self.ending == Ending::Fin;
        while let Some(piece) = self.output.pop_front() {
            let is_fin = ends_with_data && self.output.is_empty();
            mux.send_data(id, piece, is_fin);
            moved += 1;
            if is_fin {
                self.end();
                return (moved, false);
            }
        }
        if self.ending == Ending::Open || !self.may_end(round) {
            return (moved, false);
        }
        match self.ending {
            Ending::Fin => mux.send_data(id, Bytes::new(), true),
            Ending::Reset(code) => mux.reset_send(id, code),
            Ending::Open | Ending::Kill => {}
        }
        self.end();
        (moved + 1, self.ending == Ending::Kill)
    }

    /// Whether the ending of the answer may go out in `round`, the first time asked once the last piece left.
    fn may_end(&mut self, round: u64) -> bool {
        let delay = u64::from(self.follows_head);
        round >= *self.ending_from.get_or_insert(round + delay)
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum ServerStream {
    Quic(StreamId),
    Tcp(u32),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum RequestState {
    Reading,
    Held,
    Writing,
    Done,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum RequestKind {
    Load,
    Symbols,
    Call,
    Stream,
}

/// What follows the last byte of an answer.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Ending {
    Fin,
    Open,
    Reset(u32),
    Kill,
}

struct RequestHead {
    name: String,
    kind: RequestKind,
    /// The bytes of the head and of the body together.
    len: usize,
    cached_sha256: [u8; 32],
}

fn parse_request_head(bytes: &[u8]) -> Option<RequestHead> {
    let wire_op = *bytes.get(1)?;
    let read_text = |range: Range<usize>| -> Option<String> {
        bytes.get(range).map(|text| String::from_utf8_lossy(text).into_owned())
    };
    if wire_op == WIRE_OP_OPEN_APP {
        let header = Flight1RequestHeader::from_le_bytes(bytes.first_chunk()?);
        let len = FLIGHT1_REQUEST_BYTES + usize::from(header.path_len);
        let name = read_text(FLIGHT1_REQUEST_BYTES..len)?;
        let kind = RequestKind::Load;
        let cached_sha256 = header.cached_nak_sha256;
        return Some(RequestHead {
            name,
            kind,
            len,
            cached_sha256,
        });
    }
    let header = RequestHeader::from_le_bytes(bytes.first_chunk()?);
    let slug_end = REQUEST_HEAD_BYTES + usize::from(header.slug_len);
    let path_end = slug_end + usize::from(header.path_len);
    let meta_end = path_end + usize::from(header.meta_len);
    bytes.get(..meta_end)?;
    let (name, kind) = match wire_op {
        WIRE_OP_FETCH_SYM => {
            let slug = read_text(REQUEST_HEAD_BYTES..slug_end)?;
            (format!("symbols/{slug}"), RequestKind::Symbols)
        }
        WIRE_OP_STREAM => (read_text(slug_end..path_end)?, RequestKind::Stream),
        _ => (read_text(slug_end..path_end)?, RequestKind::Call),
    };
    let len = meta_end + header.body_len as usize;
    Some(RequestHead {
        name,
        kind,
        len,
        cached_sha256: [0; 32],
    })
}

/// The `OK` head of an answer of `body`, a Flight 1 head of an image for a load.
fn build_ok_head(kind: RequestKind, body: &[u8], is_sized: bool) -> Vec<u8> {
    match kind {
        RequestKind::Load => build_flight1_head(FLIGHT1_NAK_FOLLOWS, 0, body.len().max(size_of::<NakHeader>())),
        RequestKind::Symbols => build_head(OUTCOME_OK, 0, body.len() as u32, body),
        RequestKind::Call | RequestKind::Stream => {
            let hint = if is_sized { body.len() as u32 } else { u32::MAX };
            build_head(OUTCOME_OK, 0, hint, body)
        }
    }
}

fn build_image_answer(image: &[u8], flags: u8, cached_sha256: &[u8; 32]) -> (Vec<u8>, Vec<u8>) {
    let padded = pad_image(image);
    let (status, body) = match *cached_sha256 == <[u8; 32]>::from(Sha256::digest(&padded)) {
        true => (FLIGHT1_NAK_UP_TO_DATE, Vec::new()),
        false => (FLIGHT1_NAK_FOLLOWS, padded),
    };
    (build_flight1_head(status, flags, body.len()), body)
}

fn build_flight1_head(status: u8, flags: u8, nak_len: usize) -> Vec<u8> {
    let header = Flight1ResponseHeader {
        status,
        flags,
        slug_len: SLUG.len() as u16,
        nak_len: nak_len as u32,
    };
    [&header.to_le_bytes()[..], SLUG.as_bytes()].concat()
}

fn build_head(outcome: u8, code: u32, body_len_hint: u32, body: &[u8]) -> Vec<u8> {
    let is_text = !body.is_empty() && str::from_utf8(body).is_ok();
    let header = ResponseHeader {
        outcome,
        code,
        content_type: if is_text { CONTENT_UTF8 } else { CONTENT_BYTES },
        body_len_hint,
        ..ResponseHeader::default()
    };
    header.to_le_bytes().to_vec()
}

fn build_not_found() -> Vec<u8> {
    let header = Flight1ResponseHeader {
        status: FLIGHT1_NOT_FOUND,
        ..Flight1ResponseHeader::default()
    };
    header.to_le_bytes().to_vec()
}

/// The body of an image is at least as long as a `NakHeader`, which the Flight 1 head of a load requires.
fn pad_image(image: &[u8]) -> Vec<u8> {
    let mut padded = image.to_vec();
    padded.resize(image.len().max(size_of::<NakHeader>()), 0);
    padded
}
