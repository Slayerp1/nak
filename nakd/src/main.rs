#![forbid(unsafe_code)]

use std::env;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::process::ExitCode;

use nak_abi::NAK_DEFAULT_PORT;
use nakd::{IO_TIMEOUT, MAX_ACTIVE_CONNECTIONS, Server};

const USAGE: &str = "usage: nakd [--port <N>] [--bind <ip>] <dir>";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("nakd: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let mut port = NAK_DEFAULT_PORT;
    let mut ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut dir = None;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--port" => {
                port = args
                    .next()
                    .and_then(|value| value.parse().ok())
                    .ok_or(USAGE)?
            }
            "--bind" => {
                ip = args
                    .next()
                    .and_then(|value| value.parse().ok())
                    .ok_or(USAGE)?
            }
            _ if dir.is_none() && !arg.starts_with("--") => dir = Some(PathBuf::from(arg)),
            _ => return Err(USAGE.to_owned()),
        }
    }
    let dir = dir.ok_or(USAGE)?;
    let server = Server::bind(
        &dir,
        SocketAddr::new(ip, port),
        MAX_ACTIVE_CONNECTIONS,
        IO_TIMEOUT,
    )
    .map_err(|error| match error.kind() {
        ErrorKind::AddrInUse => format!("{error}, pick another port with --port <N>"),
        _ => error.to_string(),
    })?;
    server.serve()
}
