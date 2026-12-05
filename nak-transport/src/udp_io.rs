//! Shared `mio` and `quinn-udp` non-blocking socket helpers for `nakd` and the `nak` client.
//! Wraps `UdpSocketState` in `try_io` to re-arm Windows readiness, splits GRO batches, and disables GSO on send errors.

use std::io::{self, ErrorKind, IoSliceMut};
use std::net::{IpAddr, SocketAddr};

use bytes::BytesMut;
use mio::event::{Event, Source};
use mio::net::UdpSocket;
use mio::{Interest, Registry, Token};
use quinn_udp::{BATCH_SIZE, RecvMeta, UdpSockRef, UdpSocketState};

pub use quinn_udp::BATCH_SIZE as UDP_RECV_BATCH_SIZE;

pub const UDP_RECV_BUFFER_SIZE: usize = UDP_RECV_SLICE_SIZE * BATCH_SIZE;
pub const MAX_TRANSMIT_SEGMENTS: usize = 10;
const UDP_RECV_SLICE_SIZE: usize = 64 * 1024;
const UDP_SOCKET_BUFFER_SIZE: usize = 2 << 20;
const DATAGRAM_SLOTS: usize = 256;
const WSAENETRESET: i32 = 10052;
#[cfg(windows)]
const ERROR_INVALID_PARAMETER: i32 = 87;
#[cfg(windows)]
const WSAEINVAL: i32 = 10022;
#[cfg(windows)]
const WSAEMSGSIZE: i32 = 10040;
#[cfg(windows)]
const WSAENOPROTOOPT: i32 = 10042;
#[cfg(windows)]
const WSAEOPNOTSUPP: i32 = 10045;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum UdpRecvOutcome {
    Drained,
    BudgetReached,
    Failed,
}

#[rustfmt::skip]
pub struct UdpPort {
    socket         : UdpSocket,
    state          : UdpSocketState,
    local          : SocketAddr,
    gso_segments   : usize,
    blocked        : Option<(quinn_proto::Transmit, Vec<u8>)>,
    is_write_armed : bool,
    datagram_slots : DatagramSlots,
}

impl UdpPort {
    pub fn new(mut socket: UdpSocket, registry: &Registry, token: Token) -> io::Result<Self> {
        let state = UdpSocketState::new(UdpSockRef::from(&socket))?;
        // Raise OS UDP buffers from the 64 KiB Windows default to hold the datagrams between two reads of the thread
        let _ = state.set_send_buffer_size(UdpSockRef::from(&socket), UDP_SOCKET_BUFFER_SIZE);
        let _ = state.set_recv_buffer_size(UdpSockRef::from(&socket), UDP_SOCKET_BUFFER_SIZE);
        let local = socket.local_addr()?;
        let gso_segments = state.max_gso_segments();
        registry.register(&mut socket, token, Interest::READABLE)?;
        Ok(Self {
            socket,
            state,
            local,
            gso_segments,
            blocked: None,
            is_write_armed: false,
            datagram_slots: DatagramSlots::new(),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    pub fn max_datagrams(&self) -> usize {
        self.gso_segments.clamp(1, MAX_TRANSMIT_SEGMENTS)
    }

    /// Whether the kernel refused the option that keeps the datagrams of this port from fragmenting, so an endpoint
    /// on it does not run MTU discovery, as `quinn` passes `!may_fragment()` to `Endpoint::new`.
    pub fn may_fragment(&self) -> bool {
        self.state.may_fragment()
    }

    pub fn has_blocked(&self) -> bool {
        self.blocked.is_some()
    }

    /// Reads up to `max_batches` kernel receive batches before yielding so line-rate UDP bursts cannot starve timers or TCP.
    pub fn receive_bounded(
        &mut self,
        recv_buffer: &mut [u8],
        max_batches: usize,
        mut on_datagram: impl FnMut(
            SocketAddr,
            Option<IpAddr>,
            Option<quinn_proto::EcnCodepoint>,
            BytesMut,
        ),
    ) -> UdpRecvOutcome {
        let mut slices: Vec<IoSliceMut<'_>> = recv_buffer
            .chunks_mut(UDP_RECV_SLICE_SIZE)
            .map(IoSliceMut::new)
            .collect();
        let mut metas = [RecvMeta::default(); BATCH_SIZE];
        let mut batches = 0;
        while batches < max_batches {
            let received = self.socket.try_io(|| {
                self.state
                    .recv(UdpSockRef::from(&self.socket), &mut slices, &mut metas)
            });
            let count = match received {
                Ok(count) => count,
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    return UdpRecvOutcome::Drained;
                }
                Err(error) if is_lost_datagram(&error) => continue,
                Err(_) => return UdpRecvOutcome::Failed,
            };
            batches += 1;
            for (meta, slice) in metas.iter().zip(&slices).take(count) {
                let ecn = meta
                    .ecn
                    .and_then(|ecn| quinn_proto::EcnCodepoint::from_bits(ecn as u8));
                let slots = &mut self.datagram_slots;
                split_datagrams(&slice[..meta.len], meta.stride, slots, |datagram| {
                    on_datagram(meta.addr, meta.dst_ip, ecn, datagram);
                });
            }
        }
        UdpRecvOutcome::BudgetReached
    }

    /// Sends one transmit or stores it as blocked on `WouldBlock`, returning `false` when blocked.
    pub fn send(&mut self, transmit: quinn_proto::Transmit, bytes: &[u8]) -> bool {
        if let Some(seg) = transmit
            .segment_size
            .filter(|&seg| self.gso_segments == 1 && seg > 0 && seg < bytes.len())
        {
            return self.send_segments(&transmit, bytes, seg);
        }
        match self.try_send(&transmit, bytes) {
            Ok(()) => true,
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                self.blocked = Some((transmit, bytes.to_vec()));
                false
            }
            Err(error) => {
                // @INVARIANT `quinn-udp 0.6.3` on Windows enables USO at bind time without resetting `max_gso_segments`
                // when an adapter rejects segmented sends, so fall back to single datagrams on GSO errors
                if self.is_gso_error(&error)
                    && let Some(seg) = transmit
                        .segment_size
                        .filter(|&seg| seg > 0 && seg < bytes.len())
                {
                    self.gso_segments = 1;
                    return self.send_segments(&transmit, bytes, seg);
                }
                true
            }
        }
    }

    pub fn flush_blocked(&mut self) {
        if let Some((transmit, bytes)) = self.blocked.take() {
            let _ = self.send(transmit, &bytes);
        }
    }

    pub fn rearm(&mut self, registry: &Registry, token: Token) {
        rearm_writable(
            registry,
            &mut self.socket,
            token,
            &mut self.is_write_armed,
            self.blocked.is_some(),
        );
    }

    fn is_gso_error(&self, error: &io::Error) -> bool {
        #[cfg(unix)]
        {
            self.state.max_gso_segments() == 1 || error.kind() == ErrorKind::InvalidInput
        }
        #[cfg(windows)]
        {
            error.kind() == ErrorKind::InvalidInput
                || matches!(
                    error.raw_os_error(),
                    Some(
                        ERROR_INVALID_PARAMETER
                            | WSAEINVAL
                            | WSAEMSGSIZE
                            | WSAENOPROTOOPT
                            | WSAEOPNOTSUPP
                    )
                )
        }
        #[cfg(not(any(unix, windows)))]
        {
            error.kind() == ErrorKind::InvalidInput
        }
    }

    fn send_segments(
        &mut self,
        transmit: &quinn_proto::Transmit,
        bytes: &[u8],
        seg: usize,
    ) -> bool {
        let mut offset = 0;
        while offset < bytes.len() {
            let chunk = &bytes[offset..(offset + seg).min(bytes.len())];
            let single = quinn_proto::Transmit {
                destination: transmit.destination,
                ecn: transmit.ecn,
                size: chunk.len(),
                segment_size: None,
                src_ip: transmit.src_ip,
            };
            match self.try_send(&single, chunk) {
                Ok(()) => offset += chunk.len(),
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    let rest = &bytes[offset..];
                    let remaining = quinn_proto::Transmit {
                        destination: transmit.destination,
                        ecn: transmit.ecn,
                        size: rest.len(),
                        segment_size: (rest.len() > seg).then_some(seg),
                        src_ip: transmit.src_ip,
                    };
                    self.blocked = Some((remaining, rest.to_vec()));
                    return false;
                }
                Err(_) => break,
            }
        }
        true
    }

    fn try_send(&self, transmit: &quinn_proto::Transmit, bytes: &[u8]) -> io::Result<()> {
        let udp_transmit = quinn_udp::Transmit {
            destination: transmit.destination,
            ecn: transmit
                .ecn
                .and_then(|ecn| quinn_udp::EcnCodepoint::from_bits(ecn as u8)),
            contents: bytes,
            segment_size: transmit.segment_size,
            src_ip: transmit.src_ip,
        };
        self.socket.try_io(|| {
            self.state
                .try_send(UdpSockRef::from(&self.socket), &udp_transmit)
        })
    }
}

pub fn event_runs_read(event: &Event) -> bool {
    event.is_readable() || event.is_read_closed() || event.is_error()
}

pub fn event_runs_write(event: &Event) -> bool {
    event.is_writable() || event.is_write_closed() || event.is_error()
}

pub fn rearm_writable(
    registry: &Registry,
    source: &mut impl Source,
    token: Token,
    is_write_armed: &mut bool,
    wants_writable: bool,
) {
    if *is_write_armed != wants_writable
        && registry
            .reregister(source, token, build_interest(wants_writable))
            .is_ok()
    {
        *is_write_armed = wants_writable;
    }
}

/// The buffers of received datagrams, a ring of `DATAGRAM_SLOTS` that each hold one datagram at a time.
struct DatagramSlots {
    slots: Vec<DatagramSlot>,
    next: usize,
}

struct DatagramSlot {
    buffer: BytesMut,
    size: usize,
}

impl DatagramSlots {
    fn new() -> Self {
        let slots = (0..DATAGRAM_SLOTS)
            .map(|_| DatagramSlot {
                buffer: BytesMut::new(),
                size: 0,
            })
            .collect();
        Self { slots, next: 0 }
    }

    /// @SECURITY Copies `datagram` into a buffer that does not hold another datagram and less than twice its length,
    /// since `quinn-proto` keeps the `BytesMut` of a STREAM frame in its assembler and counts it at the length of its
    /// datagram. A slot takes its buffer back once `quinn-proto` dropped the datagram in it, so a GRO batch of 64 KiB
    /// costs one allocation per datagram only while the datagrams before it are held.
    fn copy(&mut self, datagram: &[u8]) -> BytesMut {
        let slot = &mut self.slots[self.next];
        self.next = (self.next + 1) % DATAGRAM_SLOTS;
        let len = datagram.len();
        let is_reusable = (len..2 * len).contains(&slot.size) && slot.buffer.try_reclaim(slot.size);
        if !is_reusable {
            slot.buffer = BytesMut::with_capacity(len);
            slot.size = slot.buffer.capacity();
        }
        slot.buffer.extend_from_slice(datagram);
        slot.buffer.split()
    }
}

fn build_interest(wants_writable: bool) -> Interest {
    if wants_writable {
        Interest::READABLE | Interest::WRITABLE
    } else {
        Interest::READABLE
    }
}

fn split_datagrams(
    batch: &[u8],
    stride: usize,
    slots: &mut DatagramSlots,
    mut on_datagram: impl FnMut(BytesMut),
) {
    for datagram in batch.chunks(stride.max(1)) {
        on_datagram(slots.copy(datagram));
    }
}

fn is_lost_datagram(error: &io::Error) -> bool {
    error.kind() == ErrorKind::ConnectionReset
        || (cfg!(windows) && error.raw_os_error() == Some(WSAENETRESET))
}

#[cfg(test)]
mod tests;
