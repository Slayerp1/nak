//! Sans-IO TLS 1.3 wrapper pairing a `rustls` connection with a `TcpMux` stream multiplexer.
//! Callers feed ciphertext read from the TCP socket and flush outgoing records via `write_tls`.

use std::io::{self, BufRead, ErrorKind, Write};
use std::time::Instant;

use rustls::Connection;

use nak_abi::wire::ALPN_NAK_1;

use crate::{MIN_WRITE_ROOM, MuxError, MuxEvent, MuxRole, TcpMux};

pub const TLS_MUX_SCRATCH_SIZE: usize = 64 * 1024;

const _: () = assert!(
    TLS_MUX_SCRATCH_SIZE >= MIN_WRITE_ROOM,
    "TLS_MUX_SCRATCH_SIZE must be at least MIN_WRITE_ROOM"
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
    tls_buffered         : usize,
    partial_record_since : Option<Instant>,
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
            tls_buffered: 0,
            partial_record_since: None,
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
        self.mux.buffered_bytes() + self.tls_buffered
    }

    /// Earliest start time of an incomplete post-handshake TLS record or incomplete mux frame.
    pub fn partial_since(&self) -> Option<Instant> {
        [self.partial_record_since, self.mux.partial_frame_since()]
            .into_iter()
            .flatten()
            .min()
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
    pub fn feed_tls(
        &mut self,
        bytes: &[u8],
        now: Instant,
        events: &mut Vec<MuxEvent>,
    ) -> Result<(), TlsMuxError> {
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
        self.tls_buffered = 0;
        self.partial_record_since = None;
        self.is_closing = true;
    }

    /// Flushes queued mux frames and TLS records to `out`, preserving buffered TLS records if `out` blocks.
    pub fn write_tls(&mut self, scratch: &mut [u8], out: &mut dyn Write) -> io::Result<()> {
        loop {
            while self.tls.wants_write() {
                match self.tls.write_tls(out) {
                    Ok(0) => return Err(ErrorKind::WriteZero.into()),
                    Ok(written) => self.tls_buffered = self.tls_buffered.saturating_sub(written),
                    Err(error) if error.kind() == ErrorKind::Interrupted => {}
                    Err(error) => return Err(error),
                }
            }
            self.tls_buffered = 0;
            if !self.is_ready || self.is_closing {
                return Ok(());
            }
            // @INVARIANT `poll_write` consumes mux frames permanently, so only pull another batch after `rustls` flushes
            // its current send buffer
            let len = self.mux.poll_write(scratch);
            if len == 0 {
                return Ok(());
            }
            self.tls.writer().write_all(&scratch[..len])?;
            self.tls_buffered = len;
        }
    }

    fn read_records(
        &mut self,
        bytes: &[u8],
        now: Instant,
        events: &mut Vec<MuxEvent>,
    ) -> Result<(), TlsMuxError> {
        let mut rest = bytes;
        while !rest.is_empty() {
            let was_ready = self.is_ready;
            self.tls.read_tls(&mut rest).map_err(TlsMuxError::Io)?;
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
            let mut has_plaintext = false;
            loop {
                let mut reader = self.tls.reader();
                let plaintext = match reader.fill_buf() {
                    Ok([]) => return Err(TlsMuxError::Closed),
                    Ok(plaintext) => plaintext,
                    Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                    Err(error) => return Err(TlsMuxError::Io(error)),
                };
                has_plaintext = true;
                let len = plaintext.len();
                let fed = self.mux.feed_bytes(plaintext, now);
                reader.consume(len);
                events.extend(fed.map_err(TlsMuxError::Mux)?);
            }
            if has_plaintext {
                self.partial_record_since = None;
            } else if was_ready && io_state.tls_bytes_to_write() == 0 {
                self.partial_record_since.get_or_insert(now);
            }
        }
        Ok(())
    }
}
