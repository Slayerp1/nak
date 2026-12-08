//! Sans-IO TLS 1.3 wrapper pairing a `rustls` connection with a `TcpMux` stream multiplexer.
//! Callers feed ciphertext read from the TCP socket and flush outgoing records via `write_tls`.

use std::io::{self, BufRead, ErrorKind, Write};
use std::time::Instant;

use rustls::Connection;

use nak_abi::wire::ALPN_NAK_1;

use crate::{IDLE_TIMEOUT, MIN_WRITE_ROOM, MuxError, MuxEvent, MuxRole, TcpMux};

pub const TLS_MUX_SCRATCH_BYTES: usize = 64 * 1024;
const TLS_RECORD_HEADER_BYTES: usize = 5;

const _: () = assert!(
    TLS_MUX_SCRATCH_BYTES >= MIN_WRITE_ROOM,
    "TLS_MUX_SCRATCH_BYTES must be at least MIN_WRITE_ROOM"
);

#[derive(Debug)]
pub enum TlsMuxError {
    /// Peer TLS records failed validation (`rustls` queued a fatal alert for the next `write_tls` call).
    Tls(rustls::Error),
    NoApplicationProtocol,
    Mux(MuxError),
    Closed,
    Io(io::Error),
}

#[rustfmt::skip]
pub struct TlsMux {
    tls                  : Connection,
    mux                  : TcpMux,
    framer               : RecordFramer,
    tls_buffered         : usize,
    partial_record_since : Option<Instant>,
    write_stall_since    : Option<Instant>,
    is_ready             : bool,
    is_closing           : bool,
}

impl TlsMux {
    pub fn new(tls: impl Into<Connection>, now: Instant) -> Self {
        let mut tls = tls.into();
        tls.set_buffer_limit(None);
        let role = match tls {
            Connection::Client(_) => MuxRole::Client,
            Connection::Server(_) => MuxRole::Server,
        };
        Self {
            tls,
            mux: TcpMux::new(role, now),
            framer: RecordFramer::default(),
            tls_buffered: 0,
            partial_record_since: None,
            write_stall_since: None,
            is_ready: false,
            is_closing: false,
        }
    }

    pub fn tls(&self) -> &Connection {
        &self.tls
    }

    pub fn mux(&self) -> &TcpMux {
        &self.mux
    }

    pub fn mux_mut(&mut self) -> &mut TcpMux {
        &mut self.mux
    }

    pub fn buffered_bytes(&self) -> usize {
        self.mux.buffered_bytes() + self.framer.buffered_bytes() + self.tls_buffered
    }

    /// Earliest start time of an incomplete post-handshake TLS record or incomplete mux frame.
    pub fn partial_since(&self) -> Option<Instant> {
        [self.partial_record_since, self.mux.partial_frame_since()]
            .into_iter()
            .flatten()
            .min()
    }

    /// Deadline after which a socket blocked in `WouldBlock` without draining a single ciphertext byte expires.
    pub fn write_stall_deadline(&self) -> Option<Instant> {
        self.write_stall_since.map(|since| since + IDLE_TIMEOUT)
    }

    pub fn is_ready(&self) -> bool {
        self.is_ready
    }

    pub fn is_closing(&self) -> bool {
        self.is_closing
    }

    pub fn has_unsent(&self) -> bool {
        self.tls.wants_write()
    }

    /// Feeds incoming TLS ciphertext and appends any decoded mux events (including events preceding an error).
    pub fn feed_tls(&mut self, bytes: &[u8], now: Instant, events: &mut Vec<MuxEvent>) -> Result<(), TlsMuxError> {
        if self.is_closing {
            return Ok(());
        }
        let fed = self.read_records(bytes, now, events);
        if fed.is_err() {
            self.is_closing = true;
        }
        fed
    }

    pub fn close(&mut self) {
        self.tls.send_close_notify();
        self.framer = RecordFramer::default();
        self.tls_buffered = 0;
        self.partial_record_since = None;
        self.write_stall_since = None;
        self.is_closing = true;
    }

    /// Flushes queued mux frames and TLS records to `out`, preserving buffered TLS records if `out` blocks.
    pub fn write_tls(&mut self, scratch: &mut [u8], out: &mut dyn Write) -> io::Result<()> {
        let mut unlimited = usize::MAX;
        let now = self.mux.last_activity();
        self.write_tls_bounded(scratch, out, now, &mut unlimited).map(|_| ())
    }

    /// Flushes up to `*budget` ciphertext bytes to `out`, returning `Ok(true)` when stopped by `*budget` with work left.
    pub fn write_tls_bounded(
        &mut self,
        scratch: &mut [u8],
        out: &mut dyn Write,
        now: Instant,
        budget: &mut usize,
    ) -> io::Result<bool> {
        loop {
            while self.tls.wants_write() {
                if *budget == 0 {
                    return Ok(true);
                }
                match self.tls.write_tls(out) {
                    Ok(0) => return Err(ErrorKind::WriteZero.into()),
                    Ok(written) => {
                        *budget = budget.saturating_sub(written);
                        self.tls_buffered = self.tls_buffered.saturating_sub(written);
                        self.write_stall_since = None;
                        if !self.is_closing {
                            // Outbound socket progress keeps slow multi-megabyte downloads alive past `IDLE_TIMEOUT`
                            self.mux.touch_activity(now);
                        }
                    }
                    Err(error) if error.kind() == ErrorKind::Interrupted => {}
                    Err(error) => {
                        if error.kind() == ErrorKind::WouldBlock && !self.is_closing {
                            self.write_stall_since.get_or_insert(now);
                        }
                        return Err(error);
                    }
                }
            }
            self.tls_buffered = 0;
            self.write_stall_since = None;
            if !self.is_ready || self.is_closing {
                return Ok(false);
            }
            if *budget == 0 {
                return Ok(self.mux.has_pending_write());
            }
            // @INVARIANT `poll_write` consumes mux frames permanently, so only pull another batch after `rustls` flushes
            // its current send buffer
            let len = self.mux.poll_write_at(scratch, now);
            if len == 0 {
                return Ok(false);
            }
            #[expect(clippy::indexing_slicing, reason = "poll_write_at returns at most scratch.len()")]
            self.tls.writer().write_all(&scratch[..len])?;
            self.tls_buffered = len;
        }
    }

    fn read_records(&mut self, bytes: &[u8], now: Instant, events: &mut Vec<MuxEvent>) -> Result<(), TlsMuxError> {
        let mut rest = bytes;
        while !rest.is_empty() {
            let was_ready = self.is_ready;
            let before = rest;
            let consumed = self.tls.read_tls(&mut rest).map_err(TlsMuxError::Io)?;
            if consumed == 0 {
                break;
            }
            #[expect(clippy::indexing_slicing, reason = "read_tls took the consumed bytes out of before")]
            let completed_record = self.framer.advance(&before[..consumed]);
            let io_state = self.tls.process_new_packets().map_err(TlsMuxError::Tls)?;
            self.tls_buffered = io_state.tls_bytes_to_write();
            if !self.is_ready && !self.tls.is_handshaking() {
                // @SECURITY Reject peers that fail to negotiate the `nak/1` ALPN protocol
                if self.tls.alpn_protocol() != Some(ALPN_NAK_1) {
                    return Err(TlsMuxError::NoApplicationProtocol);
                }
                self.is_ready = true;
                self.mux.touch_activity(now);
            }
            loop {
                let mut reader = self.tls.reader();
                let plaintext = match reader.fill_buf() {
                    Ok([]) => return Err(TlsMuxError::Closed),
                    Ok(plaintext) => plaintext,
                    Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                    Err(error) => return Err(TlsMuxError::Io(error)),
                };
                let len = plaintext.len();
                let fed = self.mux.feed_bytes(plaintext, now);
                reader.consume(len);
                events.extend(fed.map_err(TlsMuxError::Mux)?);
            }
            if self.framer.buffered_bytes() == 0 {
                self.partial_record_since = None;
            } else if self.is_ready {
                if completed_record || !was_ready {
                    self.partial_record_since = Some(now);
                } else {
                    self.partial_record_since.get_or_insert(now);
                }
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct RecordFramer {
    header: [u8; TLS_RECORD_HEADER_BYTES],
    header_len: u8,
    body_len: usize,
    body_read: usize,
}

impl RecordFramer {
    fn buffered_bytes(&self) -> usize {
        self.header_len as usize + self.body_read
    }

    fn advance(&mut self, mut bytes: &[u8]) -> bool {
        let mut completed_record = false;
        while let Some((&first, after_first)) = bytes.split_first() {
            if let Some(header_byte) = self.header.get_mut(self.header_len as usize) {
                *header_byte = first;
                self.header_len += 1;
                bytes = after_first;
                if (self.header_len as usize) == TLS_RECORD_HEADER_BYTES {
                    self.body_len = u16::from_be_bytes([self.header[3], self.header[4]]) as usize;
                    self.body_read = 0;
                    if self.body_len == 0 {
                        self.header_len = 0;
                        completed_record = true;
                    }
                }
            } else {
                let take = bytes.len().min(self.body_len - self.body_read);
                self.body_read += take;
                #[expect(clippy::indexing_slicing, reason = "take is at most bytes.len()")]
                let after_take = &bytes[take..];
                bytes = after_take;
                if self.body_read == self.body_len {
                    self.header_len = 0;
                    self.body_len = 0;
                    self.body_read = 0;
                    completed_record = true;
                }
            }
        }
        completed_record
    }
}
