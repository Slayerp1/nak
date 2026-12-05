//! Host operating system boundary for opening non-blocking client TCP sockets.
//! Sizes the Windows receive buffer ahead of the handshake while leaving Linux receive buffer autotuning untouched.
#![forbid(unsafe_code)]

pub(crate) use os::connect_tcp_socket;

#[cfg(windows)]
mod os {
    use std::io::{self, ErrorKind};
    use std::net::SocketAddr;

    use mio::net::TcpStream;
    use socket2::{Domain, Protocol, Socket, Type};

    use nak_abi::wire::CLIENT_MAX_STREAM_WINDOW;

    /// Opens a TCP connection whose receive buffer holds `CLIENT_MAX_STREAM_WINDOW`, set before the SYN so its window
    /// scale reaches it. A mux window past the receive buffer closes the TCP window, and Windows reopens it about 10 ms
    /// after the reader drains it. A Winsock that refuses the size keeps its default buffer.
    pub(crate) fn connect_tcp_socket(address: SocketAddr) -> io::Result<TcpStream> {
        let socket = Socket::new(
            Domain::for_address(address),
            Type::STREAM,
            Some(Protocol::TCP),
        )?;
        socket.set_nonblocking(true)?;
        let _ = socket.set_recv_buffer_size(CLIENT_MAX_STREAM_WINDOW as usize);
        match socket.connect(&address.into()) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
        }
        Ok(TcpStream::from_std(socket.into()))
    }

    #[cfg(test)]
    mod tests {
        use std::net::{Ipv4Addr, TcpListener};

        use socket2::SockRef;

        use super::*;

        // Catches a client socket on Windows whose receive buffer stays at its default, so a load window past it closes
        // the TCP window and each reopening waits about 10 ms
        #[test]
        fn a_tcp_client_socket_on_windows_holds_the_largest_stream_window_in_its_receive_buffer() {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let socket = connect_tcp_socket(listener.local_addr().unwrap()).unwrap();
            let (_accepted, _) = listener.accept().unwrap();
            let size = SockRef::from(&socket).recv_buffer_size().unwrap();
            assert_eq!(size, CLIENT_MAX_STREAM_WINDOW as usize);
        }
    }
}

#[cfg(target_os = "linux")]
mod os {
    use std::io;
    use std::net::SocketAddr;

    use mio::net::TcpStream;

    /// Opens a TCP connection. Linux grows its receive buffer with the window, which a set size would stop.
    pub(crate) fn connect_tcp_socket(address: SocketAddr) -> io::Result<TcpStream> {
        TcpStream::connect(address)
    }
}
