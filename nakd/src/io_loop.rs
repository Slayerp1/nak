//! Non-blocking `mio` event loop driving UDP sockets and TCP listeners across all bound addresses for one `ServerCore`.
//! Runs UDP sends and receives inside `mio` `try_io` so Windows re-arms readiness after `WouldBlock`.

use std::any::Any;
use std::collections::{HashMap, VecDeque};
use std::io::{self, ErrorKind, Read};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use mio::net::{TcpListener, TcpStream, UdpSocket};
use mio::{Events, Interest, Poll, Registry, Token, Waker};
use socket2::{Domain, Protocol, Socket, Type};

use nak_transport::{
    SystemClock, UDP_RECV_BUFFER_SIZE, UdpPort, event_runs_read, event_runs_write, rearm_writable,
};

use crate::core::{ServerConfigs, ServerCore, TcpId, TcpState};
use crate::startup::Site;

const WAKER: Token = Token(0);
const FIRST_UDP: usize = 1;
const FIRST_LISTENER: usize = 1 << 16;
const FIRST_STREAM: usize = 1 << 20;
const EVENT_CAPACITY: usize = 256;
const LISTEN_BACKLOG: i32 = 1024;
const BIND_ATTEMPTS: usize = 64;
const TCP_READ_BUFFER_SIZE: usize = 64 * 1024;
const TCP_READ_BUDGET: usize = TCP_READ_BUFFER_SIZE;
const RETRY_PAUSE: Duration = Duration::from_millis(100);

pub struct Server {
    port: u16,
    stop: Arc<AtomicBool>,
    waker: Arc<Waker>,
    thread: Option<JoinHandle<io::Result<()>>>,
}

impl Server {
    /// Binds TCP and UDP sockets on every address in `site` and spawns the I/O thread.
    /// When `site.port` is `0`, TCP binds first to pick an available ephemeral port and UDP binds to that same port.
    pub fn start(site: &Site) -> Result<Self, String> {
        let configs = ServerConfigs::build(site, Arc::new(SystemClock))?;
        let sockets = bind_sockets(&site.binds, site.port).map_err(|error| match error.kind() {
            ErrorKind::AddrInUse => format!(
                "port {} is already in use (choose another port with --port <N>): {error}",
                site.port
            ),
            _ => format!("cannot bind port {}: {error}", site.port),
        })?;
        let port = sockets.port;
        let poll = Poll::new().map_err(|error| error.to_string())?;
        let waker =
            Arc::new(Waker::new(poll.registry(), WAKER).map_err(|error| error.to_string())?);
        let stop = Arc::new(AtomicBool::new(false));
        let core = ServerCore::new(site.catalog.clone(), &configs);
        let io_loop =
            IoLoop::new(poll, sockets, core, stop.clone()).map_err(|error| error.to_string())?;
        let thread = thread::Builder::new()
            .name("nakd-io".to_owned())
            .spawn(move || io_loop.run())
            .map_err(|error| format!("failed to spawn I/O thread: {error}"))?;
        Ok(Self {
            port,
            stop,
            waker,
            thread: Some(thread),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn wait(mut self) -> Result<(), String> {
        match self.thread.take() {
            Some(thread) => read_join(thread.join()),
            None => Ok(()),
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.waker.wake();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Sockets {
    udp: Vec<UdpSocket>,
    tcp: Vec<TcpListener>,
    port: u16,
}

struct TcpLink {
    socket: TcpStream,
    id: TcpId,
    is_write_armed: bool,
    is_read_queued: bool,
}

#[rustfmt::skip]
struct IoLoop {
    poll                : Poll,
    udp                 : Vec<UdpPort>,
    listeners           : Vec<TcpListener>,
    links               : HashMap<Token, TcpLink>,
    ready_reads         : VecDeque<Token>,
    core                : ServerCore,
    recv_buffer         : Vec<u8>,
    send_buffer         : Vec<u8>,
    tcp_buffer          : Vec<u8>,
    accept_paused_until : Option<Instant>,
    udp_paused_until    : Option<Instant>,
    stop                : Arc<AtomicBool>,
}

impl IoLoop {
    fn new(
        poll: Poll,
        sockets: Sockets,
        core: ServerCore,
        stop: Arc<AtomicBool>,
    ) -> io::Result<Self> {
        let mut udp = Vec::new();
        for (index, socket) in sockets.udp.into_iter().enumerate() {
            udp.push(UdpPort::new(
                socket,
                poll.registry(),
                Token(FIRST_UDP + index),
            )?);
        }
        let mut listeners = Vec::new();
        for (index, mut listener) in sockets.tcp.into_iter().enumerate() {
            poll.registry().register(
                &mut listener,
                Token(FIRST_LISTENER + index),
                Interest::READABLE,
            )?;
            listeners.push(listener);
        }
        Ok(Self {
            poll,
            udp,
            listeners,
            links: HashMap::new(),
            ready_reads: VecDeque::new(),
            core,
            recv_buffer: vec![0; UDP_RECV_BUFFER_SIZE],
            send_buffer: Vec::new(),
            tcp_buffer: vec![0; TCP_READ_BUFFER_SIZE],
            accept_paused_until: None,
            udp_paused_until: None,
            stop,
        })
    }

    fn run(mut self) -> io::Result<()> {
        let mut events = Events::with_capacity(EVENT_CAPACITY);
        loop {
            let now = Instant::now();
            let timeout = self
                .next_deadline(now)
                .map(|at| at.saturating_duration_since(now));
            match self.poll.poll(&mut events, timeout) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
            if self.stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            self.run_turn(&events, Instant::now(), TCP_READ_BUDGET);
        }
    }

    fn run_turn(&mut self, events: &Events, now: Instant, read_budget: usize) {
        self.resume_paused(now);
        for event in events.iter() {
            let runs_read = event_runs_read(event);
            let runs_write = event_runs_write(event);
            match event.token() {
                WAKER => {}
                Token(index) if index < FIRST_LISTENER => {
                    self.serve_udp(index - FIRST_UDP, runs_read, runs_write, now);
                }
                Token(index) if index < FIRST_STREAM => {
                    if self.accept_paused_until.is_none() {
                        self.accept(index - FIRST_LISTENER, now);
                    }
                }
                token => self.queue_link(token, runs_read, runs_write),
            }
        }
        self.drain_reads_with(now, read_budget);
        self.core.handle_timeout(now);
        self.flush_udp(now);
        self.flush_links();
    }

    fn next_deadline(&self, now: Instant) -> Option<Instant> {
        if !self.ready_reads.is_empty() {
            return Some(now);
        }
        [
            self.core.poll_timeout(),
            self.accept_paused_until,
            self.udp_paused_until,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn resume_paused(&mut self, now: Instant) {
        if self.accept_paused_until.is_some_and(|at| now >= at) {
            self.accept_paused_until = None;
            for listener in 0..self.listeners.len() {
                self.accept(listener, now);
                if self.accept_paused_until.is_some() {
                    break;
                }
            }
        }
        if self.udp_paused_until.is_some_and(|at| now >= at) {
            self.udp_paused_until = None;
            for port in 0..self.udp.len() {
                self.receive(port, now);
                if self.udp_paused_until.is_some() {
                    break;
                }
            }
        }
    }

    fn serve_udp(&mut self, port: usize, runs_read: bool, runs_write: bool, now: Instant) {
        if runs_read && self.udp_paused_until.is_none() {
            self.receive(port, now);
        }
        if runs_write {
            self.udp[port].flush_blocked();
        }
    }

    fn receive(&mut self, port: usize, now: Instant) {
        let Self {
            udp,
            core,
            recv_buffer,
            udp_paused_until,
            ..
        } = self;
        let drained = udp[port].receive(recv_buffer, |addr, dst_ip, ecn, datagram| {
            core.handle_datagram(now, addr, dst_ip, ecn, datagram);
        });
        if !drained {
            *udp_paused_until = Some(now + RETRY_PAUSE);
        }
    }

    fn flush_udp(&mut self, now: Instant) {
        if !self.udp.iter().any(UdpPort::has_blocked) {
            let max_datagrams = self
                .udp
                .iter()
                .map(UdpPort::max_datagrams)
                .min()
                .unwrap_or(1);
            while let Some(transmit) =
                self.core
                    .poll_transmit(now, max_datagrams, &mut self.send_buffer)
            {
                let port = pick_port(&self.udp, &transmit);
                let bytes = &self.send_buffer[..transmit.size];
                if !self.udp[port].send(transmit, bytes) {
                    break;
                }
            }
        }
        for (index, port) in self.udp.iter_mut().enumerate() {
            port.rearm(self.poll.registry(), Token(FIRST_UDP + index));
        }
    }

    fn accept(&mut self, listener: usize, now: Instant) {
        self.accept_from(listener, now, TcpListener::accept);
    }

    fn accept_from(
        &mut self,
        listener: usize,
        now: Instant,
        mut next_socket: impl FnMut(&TcpListener) -> io::Result<(TcpStream, SocketAddr)>,
    ) {
        loop {
            let (mut socket, _) = match next_socket(&self.listeners[listener]) {
                Ok(accepted) => accepted,
                Err(error) if error.kind() == ErrorKind::WouldBlock => return,
                Err(error) if is_skipped_accept_error(&error) => continue,
                Err(_) => {
                    self.accept_paused_until = Some(now + RETRY_PAUSE);
                    return;
                }
            };
            let id = self.core.accept_tcp(now);
            let token = link_token(id);
            let registered = socket.set_nodelay(true).and_then(|()| {
                self.poll
                    .registry()
                    .register(&mut socket, token, Interest::READABLE)
            });
            if registered.is_err() {
                self.core.handle_tcp_eof(id);
                continue;
            }
            self.links.insert(
                token,
                TcpLink {
                    socket,
                    id,
                    is_write_armed: false,
                    is_read_queued: false,
                },
            );
        }
    }

    fn queue_link(&mut self, token: Token, runs_read: bool, runs_write: bool) {
        if runs_write {
            self.flush_one_link(token);
        }
        if runs_read {
            self.enqueue_read(token);
        }
    }

    fn enqueue_read(&mut self, token: Token) {
        if let Some(link) = self.links.get_mut(&token)
            && !link.is_read_queued
        {
            link.is_read_queued = true;
            self.ready_reads.push_back(token);
        }
    }

    fn drain_reads_with(&mut self, now: Instant, budget: usize) {
        for _ in 0..self.ready_reads.len() {
            let Some(token) = self.ready_reads.pop_front() else {
                break;
            };
            let Some(link) = self.links.get_mut(&token) else {
                continue;
            };
            link.is_read_queued = false;
            if self.read_link(token, now, budget) {
                self.enqueue_read(token);
            }
        }
    }

    /// Reads up to `budget` bytes from `token`, returning `true` when the budget stopped the loop before `WouldBlock`.
    fn read_link(&mut self, token: Token, now: Instant, budget: usize) -> bool {
        let Some(link) = self.links.get_mut(&token) else {
            return false;
        };
        let mut total_read = 0;
        while total_read < budget {
            let room = (budget - total_read).min(self.tcp_buffer.len());
            match link.socket.read(&mut self.tcp_buffer[..room]) {
                Ok(0) => break,
                Ok(len) => {
                    total_read += len;
                    if !self
                        .core
                        .handle_tcp_bytes(link.id, &self.tcp_buffer[..len], now)
                    {
                        return false;
                    }
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => return false,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        if total_read >= budget {
            return true;
        }
        self.core.handle_tcp_eof(link.id);
        if let Some(mut link) = self.links.remove(&token) {
            let _ = self.poll.registry().deregister(&mut link.socket);
        }
        false
    }

    fn flush_one_link(&mut self, token: Token) {
        if let Some(mut link) = self.links.remove(&token)
            && flush_link(&mut self.core, self.poll.registry(), token, &mut link)
        {
            self.links.insert(token, link);
        }
    }

    fn flush_links(&mut self) {
        while let Some(id) = self.core.poll_ready_tcp() {
            self.flush_one_link(link_token(id));
        }
    }
}

fn link_token(id: TcpId) -> Token {
    Token(
        FIRST_STREAM
            .checked_add(id.0)
            .expect("TCP connection id fits in mio Token"),
    )
}

fn flush_link(
    core: &mut ServerCore,
    registry: &Registry,
    token: Token,
    link: &mut TcpLink,
) -> bool {
    let state = core.poll_tcp_bytes(link.id, &mut link.socket);
    if state == TcpState::Closed {
        let _ = registry.deregister(&mut link.socket);
        return false;
    }
    rearm_writable(
        registry,
        &mut link.socket,
        token,
        &mut link.is_write_armed,
        state == TcpState::Blocked,
    );
    true
}

fn is_skipped_accept_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::Interrupted | ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset
    )
}

fn read_join(joined: thread::Result<io::Result<()>>) -> Result<(), String> {
    match joined {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(format!("I/O loop failed: {error}")),
        Err(payload) => Err(format!(
            "I/O thread panicked: {}",
            read_panic_message(&*payload)
        )),
    }
}

fn read_panic_message(payload: &(dyn Any + Send)) -> &str {
    if let Some(message) = payload.downcast_ref::<&str>() {
        message
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message
    } else {
        "non-string panic payload"
    }
}

/// Selects the UDP socket matching `transmit.src_ip`, falling back to a wildcard or same-family socket.
fn pick_port(ports: &[UdpPort], transmit: &quinn_proto::Transmit) -> usize {
    let is_v6 = transmit.destination.is_ipv6();
    let find = |is_match: &dyn Fn(&UdpPort) -> bool| ports.iter().position(is_match);
    find(&|port| Some(port.local_addr().ip()) == transmit.src_ip)
        .or_else(|| {
            find(&|port| {
                port.local_addr().is_ipv6() == is_v6 && port.local_addr().ip().is_unspecified()
            })
        })
        .or_else(|| find(&|port| port.local_addr().is_ipv6() == is_v6))
        .unwrap_or(0)
}

fn bind_sockets(binds: &[IpAddr], port: u16) -> io::Result<Sockets> {
    let attempts = if port == 0 { BIND_ATTEMPTS } else { 1 };
    let mut last_error = None;
    for _ in 0..attempts {
        match bind_all(binds, port) {
            Ok(sockets) => return Ok(sockets),
            // Windows rejects binds in excluded port ranges with `PermissionDenied`, so ephemeral port 0 retries on both errors
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::AddrInUse | ErrorKind::PermissionDenied
                ) =>
            {
                last_error = Some(error)
            }
            Err(error) => return Err(error),
        }
    }
    Err(last_error.unwrap_or_else(|| io::Error::from(ErrorKind::AddrInUse)))
}

fn bind_all(binds: &[IpAddr], port: u16) -> io::Result<Sockets> {
    // Binding TCP first on port 0 lets Windows skip Hyper-V excluded TCP port ranges without probing blocked UDP ports
    let mut tcp = Vec::new();
    let mut port = port;
    for &ip in binds {
        let listener = bind_tcp(SocketAddr::new(ip, port))?;
        port = listener.local_addr()?.port();
        tcp.push(listener);
    }
    let mut udp = Vec::new();
    for &ip in binds {
        udp.push(bind_udp(SocketAddr::new(ip, port))?);
    }
    Ok(Sockets { udp, tcp, port })
}

fn bind_udp(address: SocketAddr) -> io::Result<UdpSocket> {
    let socket = Socket::new(
        Domain::for_address(address),
        Type::DGRAM,
        Some(Protocol::UDP),
    )?;
    // Linux defaults IPv6 sockets to dual-stack, which causes `AddrInUse` when binding both wildcard IPv4 and IPv6
    if address.is_ipv6() {
        socket.set_only_v6(true)?;
    }
    socket.set_nonblocking(true)?;
    socket.bind(&address.into())?;
    Ok(UdpSocket::from_std(socket.into()))
}

fn bind_tcp(address: SocketAddr) -> io::Result<TcpListener> {
    let socket = Socket::new(
        Domain::for_address(address),
        Type::STREAM,
        Some(Protocol::TCP),
    )?;
    if address.is_ipv6() {
        socket.set_only_v6(true)?;
    }
    #[cfg(unix)]
    socket.set_reuse_address(true)?;
    socket.set_nonblocking(true)?;
    socket.bind(&address.into())?;
    socket.listen(LISTEN_BACKLOG)?;
    Ok(TcpListener::from_std(socket.into()))
}

#[cfg(test)]
mod tests;
