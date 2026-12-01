use std::io::{Read, Write};
use std::net::TcpStream as StdTcpStream;

use bytes::Bytes;
use rustls::ServerConnection;

use nak_abi::nak_file::NakHeader;
use nak_abi::wire::{FLIGHT1_NAK_FOLLOWS, Flight1ResponseHeader};
use nak_transport::MuxEvent;

use super::*;

pub(super) const SERVER_KEY: [u8; 32] = [0x44; 32];
pub(super) const SECS_PER_DAY: u64 = 86_400;
pub(super) const RESPONSE_HEAD_LEN: usize = size_of::<Flight1ResponseHeader>() + SLUG.len();
const SLUG: &str = "app";
const IMAGE_LEN: usize = size_of::<NakHeader>();

#[rustfmt::skip]
pub(super) struct TcpPeer {
    pub(super) address : SocketAddr,
    listener           : TcpListener,
    config             : Arc<rustls::ServerConfig>,
    sessions           : Vec<TcpSession>,
    is_answering       : bool,
}

impl TcpPeer {
    pub(super) fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let cert = build_test_delegation(&TEST_KEY);
        let config = build_server_tls_config(cert, &SERVER_KEY, Arc::new(SystemClock)).unwrap();
        Self {
            address: listener.local_addr().unwrap(),
            listener,
            config,
            sessions: Vec::new(),
            is_answering: false,
        }
    }

    pub(super) fn serve(&mut self) {
        while let Ok((socket, _)) = self.listener.accept() {
            socket.set_nonblocking(true).unwrap();
            socket.set_nodelay(true).unwrap();
            let tls = ServerConnection::new(Arc::clone(&self.config)).unwrap();
            self.sessions.push(TcpSession {
                socket,
                link: TlsMux::new(tls, Instant::now()),
                held: Vec::new(),
            });
        }
        let is_answering = self.is_answering;
        for session in &mut self.sessions {
            session.read();
            if is_answering {
                session.answer_held(ResponsePart::WHOLE);
            }
            session.write();
        }
    }

    pub(super) fn held_len(&self) -> usize {
        self.sessions.iter().map(|session| session.held.len()).sum()
    }

    pub(super) fn session_count(&self) -> usize {
        self.sessions.len()
    }

    pub(super) fn has_sent_server_flight(&self) -> bool {
        self.sessions
            .iter()
            .any(|session| session.link.tls().alpn_protocol().is_some())
    }

    /// Answers every held request whole, and every later one as it arrives.
    pub(super) fn answer_all(&mut self) {
        self.is_answering = true;
        self.answer(ResponsePart::WHOLE);
    }

    pub(super) fn answer_heads(&mut self) {
        self.answer(ResponsePart::Head {
            nak_len: IMAGE_LEN as u32,
        });
    }

    /// A request without its head gets the head of an image of `IMAGE_LEN` before a body.
    pub(super) fn answer(&mut self, part: ResponsePart) {
        for session in &mut self.sessions {
            session.answer_held(part);
            session.write();
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub(super) enum ResponsePart {
    Head { nak_len: u32 },
    Body { len: usize, is_fin: bool },
}

impl ResponsePart {
    pub(super) const WHOLE_WITHOUT_FIN: Self = Self::Body {
        len: IMAGE_LEN,
        is_fin: false,
    };
    const WHOLE: Self = Self::Body {
        len: IMAGE_LEN,
        is_fin: true,
    };
}

pub(super) fn build_test_delegation(publisher_key: &[u8; 32]) -> Vec<u8> {
    let now_secs = SystemClock.unix_secs().unwrap();
    build_delegation(
        publisher_key,
        9,
        now_secs - 60,
        now_secs + SECS_PER_DAY,
        derive_pubkey(&SERVER_KEY),
        &[DelegationSan::Ipv4([127, 0, 0, 1])],
    )
    .unwrap()
}

struct TcpSession {
    socket: StdTcpStream,
    link: TlsMux,
    held: Vec<HeldRequest>,
}

impl TcpSession {
    fn read(&mut self) {
        let mut buffer = vec![0; TCP_READ_BUFFER_SIZE];
        let mut events = Vec::new();
        while let Ok(len) = self.socket.read(&mut buffer) {
            if len == 0
                || self
                    .link
                    .feed_tls(&buffer[..len], Instant::now(), &mut events)
                    .is_err()
            {
                break;
            }
        }
        for event in events {
            if let MuxEvent::Headers { stream_id, .. } = event {
                self.held.push(HeldRequest {
                    stream: stream_id,
                    has_head: false,
                });
            }
        }
    }

    fn answer_held(&mut self, part: ResponsePart) {
        let mux = self.link.mux_mut();
        for request in &mut self.held {
            if !request.has_head {
                let nak_len = match part {
                    ResponsePart::Head { nak_len } => nak_len,
                    ResponsePart::Body { .. } => IMAGE_LEN as u32,
                };
                mux.send_headers(request.stream, build_response_head(nak_len));
                request.has_head = true;
            }
            if let ResponsePart::Body { len, is_fin } = part {
                mux.send_data(request.stream, Bytes::from(vec![0; len]), is_fin);
            }
        }
        if matches!(part, ResponsePart::Body { is_fin: true, .. }) {
            self.held.clear();
        }
    }

    fn write(&mut self) {
        let mut scratch = vec![0; TLS_MUX_SCRATCH_SIZE];
        let _ = self.link.write_tls(&mut scratch, &mut self.socket);
        let _ = self.socket.flush();
    }
}

struct HeldRequest {
    stream: u32,
    has_head: bool,
}

fn build_response_head(nak_len: u32) -> Vec<u8> {
    let header = Flight1ResponseHeader {
        status: FLIGHT1_NAK_FOLLOWS,
        flags: 0,
        slug_len: SLUG.len() as u16,
        nak_len,
    };
    [&header.to_le_bytes()[..], SLUG.as_bytes()].concat()
}
