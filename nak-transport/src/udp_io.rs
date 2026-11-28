//! Shared `mio` and `quinn-udp` non-blocking socket helpers for `nakd` and the `nak` client.
//! Wraps `UdpSocketState` in `try_io` to re-arm Windows readiness, splits GRO batches, and disables GSO on send errors.

use std::io::{self, ErrorKind, IoSliceMut};
use std::net::{IpAddr, SocketAddr};

use bytes::BytesMut;
use mio::event::{Event, Source};
use mio::net::UdpSocket;
use mio::{Interest, Registry, Token};
use quinn_udp::{BATCH_SIZE, RecvMeta, UdpSockRef, UdpSocketState};

pub const UDP_RECV_SLICE_SIZE: usize = 64 * 1024;
pub const UDP_RECV_BUFFER_SIZE: usize = UDP_RECV_SLICE_SIZE * BATCH_SIZE;

const MAX_TRANSMIT_SEGMENTS: usize = 10;
const UDP_SOCKET_BUFFER_SIZE: usize = 2 << 20;
const WSAENETRESET: i32 = 10052;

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
}

impl UdpPort {
    pub fn new(mut socket: UdpSocket, registry: &Registry, token: Token) -> io::Result<Self> {
        let state = UdpSocketState::new(UdpSockRef::from(&socket))?;
        // Raise OS UDP buffers from the 64 KiB Windows default to match the 2 MiB QUIC send window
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
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    pub fn max_datagrams(&self) -> usize {
        self.gso_segments.clamp(1, MAX_TRANSMIT_SEGMENTS)
    }

    pub fn has_blocked(&self) -> bool {
        self.blocked.is_some()
    }

    /// Drains incoming datagrams until `WouldBlock` and returns `false` only when an unexpected OS error stopped the drain.
    pub fn receive(
        &mut self,
        recv_buffer: &mut [u8],
        on_datagram: impl FnMut(SocketAddr, Option<IpAddr>, Option<quinn_proto::EcnCodepoint>, BytesMut),
    ) -> bool {
        self.receive_bounded(recv_buffer, usize::MAX, on_datagram) != UdpRecvOutcome::Failed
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
                let mut batch = BytesMut::from(&slice[..meta.len]);
                while !batch.is_empty() {
                    let datagram = batch.split_to(meta.stride.clamp(1, batch.len()));
                    on_datagram(meta.addr, meta.dst_ip, ecn, datagram);
                }
            }
        }
        UdpRecvOutcome::BudgetReached
    }

    /// Sends one transmit or stores it as blocked on `WouldBlock`, returning `false` when blocked.
    pub fn send(&mut self, transmit: quinn_proto::Transmit, bytes: &[u8]) -> bool {
        match self.try_send(&transmit, bytes) {
            Ok(()) => true,
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                self.blocked = Some((transmit, bytes.to_vec()));
                false
            }
            Err(_) => {
                // @INVARIANT Windows `quinn-udp` enables USO at bind time without resetting `max_gso_segments` when
                // an adapter rejects segmented sends, so fall back to single datagrams without dropping the flight
                if let Some(seg) = transmit
                    .segment_size
                    .filter(|&seg| seg > 0 && seg < bytes.len())
                {
                    self.gso_segments = 1;
                    for chunk in bytes.chunks(seg) {
                        let single = quinn_proto::Transmit {
                            destination: transmit.destination,
                            ecn: transmit.ecn,
                            size: chunk.len(),
                            segment_size: None,
                            src_ip: transmit.src_ip,
                        };
                        if let Err(error) = self.try_send(&single, chunk) {
                            if error.kind() == ErrorKind::WouldBlock {
                                self.blocked = Some((single, chunk.to_vec()));
                                return false;
                            }
                            break;
                        }
                    }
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

pub fn build_interest(wants_writable: bool) -> Interest {
    if wants_writable {
        Interest::READABLE | Interest::WRITABLE
    } else {
        Interest::READABLE
    }
}

pub fn is_lost_datagram(error: &io::Error) -> bool {
    error.kind() == ErrorKind::ConnectionReset
        || (cfg!(windows) && error.raw_os_error() == Some(WSAENETRESET))
}
