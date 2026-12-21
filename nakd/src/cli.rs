#![forbid(unsafe_code)]

use std::env;
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::io::{self, BufRead, IsTerminal, Write};
use std::iter::Peekable;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::process::{self, ExitCode};
use std::str::FromStr;
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use std::vec;

use nak_abi::wire::{DEFAULT_DEV_PORT, DEFAULT_PORT};
use nak_transport::{Clock, SystemClock};

use crate::io_loop::Server;
use crate::log::write_line;
use crate::os::{SignalReader, block_terminal_stop, catch_stop_signal, open_signals};
use crate::router::Router;
use crate::startup::{
    BASE_UPSTREAM_SOCKETS, BackendOptions, DEFAULT_MAX_CONNECTIONS, DEFAULT_MAX_CONNECTIONS_PER_IP,
    DEFAULT_MAX_HANDSHAKES_PER_IP, DEFAULT_MAX_MEMORY_MIB, KeyFiles, ServeOptions, ServerLimits, Site, format_count,
};

const RELEASE_DATE: Option<&str> = match option_env!("NAK_RELEASE_DATE") {
    Some(date) if !date.is_empty() => Some(date),
    _ => None,
};
const BUILD_COMMIT: Option<&str> = match option_env!("NAK_COMMIT") {
    Some(commit) if !commit.is_empty() => Some(commit),
    _ => None,
};
const DAEMON_NAME: &str = "nakd";
const USAGE_EXIT_CODE: u8 = 2;
const DESCRIPTION: &str = "Serves signed .nak apps over nak://.";
const BACKEND_DESCRIPTION: &str = "Serves the routes of a Router to the nakd --upstream in front of it.";
const PUBLIC_NOTE: &str = "Every file inside the folder is public. Apps (.nak) load at startup and on reload.\n\
     Reload them with Enter in the terminal, or with SIGHUP on Linux and macOS when stdin is not a terminal.\n\
     Print a status line with 's' and Enter in the terminal, or with SIGUSR1 where SIGHUP reloads the apps.\n\
     Logs go to stdout. Under systemd, filter warnings with 'journalctl -u nakd -p warning'.";
const TERMINAL_PROMPT: &str = "Press Enter to reload the apps, or 's' and Enter for status";
/// Maximum time a blocking router handler can delay `SIGTERM` shutdown, kept below the 10s grace period of
/// `docker stop`.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_IP: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const ERROR_LABEL: &str = "error:";
const HEADING_STYLE: &str = "1";
const FLAG_STYLE: &str = "32";
const ERROR_STYLE: &str = "1;91";
const ANSI_TERMINAL_VARIABLES: [&str; 5] = ["TERM", "WT_SESSION", "COLORTERM", "TERM_PROGRAM", "TERMINAL_EMULATOR"];
const SERVE: Command<ServeOptions> = Command {
    parse: parse_options,
    format_help,
    format_usage,
    run: run_server,
};
const SERVE_BACKEND: Command<BackendOptions> = Command {
    parse: parse_backend_options,
    format_help: format_backend_help,
    format_usage: format_backend_usage,
    run: run_routes,
};

/// Runs the command line of `nakd` with the routes of `router` and returns its exit code. `args` holds `argv[0]`
/// first, whose file stem names the binary in the help and the version. An app that takes flags beyond those of
/// `nakd` strips them from `args` before it calls `run`.
///
/// When stdin is a terminal, pressing Enter runs `Server::reload_catalog` and `s` with Enter prints a status line.
/// Otherwise Linux and macOS install signal handlers (`SIGHUP` to reload, `SIGUSR1` for status, and `SIGTERM` to
/// stop). The first `SIGTERM` flushes any pending summary, stops the server, and returns `ExitCode::SUCCESS` so the
/// caller can finish `main`, exiting with code 0 after 5 seconds if a router handler stays blocked.
pub fn run(args: impl IntoIterator<Item = OsString>, router: Router) -> ExitCode {
    run_with_console(&SERVE, args, router)
}

/// Runs the command-line entry point for a standalone `Router` backend behind `nakd --upstream`, returning its process
/// `ExitCode`.
///
/// `args` must start with `argv[0]`, whose file stem names the binary in help and version output. Supported flags are
/// `--listen <addr>` (required loopback IP or `unix:/path`), `--max-memory <MiB>`, `--max-memory-per-ip <MiB>`,
/// `--max-connections <N>`, `-h`/`--help`, and `-V`/`--version`. Binaries with their own flags should strip them from
/// `args` before calling `run_backend`.
pub fn run_backend(args: impl IntoIterator<Item = OsString>, router: Router) -> ExitCode {
    run_with_console(&SERVE_BACKEND, args, router)
}

struct Command<O> {
    parse: fn(Vec<OsString>) -> Result<Action<O>, String>,
    format_help: fn(&str, bool) -> String,
    format_usage: fn(&str, bool) -> String,
    run: fn(&O, Router) -> Result<(), String>,
}

struct Console<'a> {
    out: &'a mut dyn Write,
    err: &'a mut dyn Write,
    has_out_colors: bool,
    has_err_colors: bool,
}

fn run_with_console<O>(command: &Command<O>, args: impl IntoIterator<Item = OsString>, router: Router) -> ExitCode {
    let mut stdout = io::stdout();
    let mut stderr = io::stderr();
    let has_out_colors = supports_colors(&stdout);
    let has_err_colors = supports_colors(&stderr);
    run_on(
        command,
        args,
        router,
        &mut Console {
            out: &mut stdout,
            err: &mut stderr,
            has_out_colors,
            has_err_colors,
        },
    )
}

fn run_on<O>(
    command: &Command<O>,
    args: impl IntoIterator<Item = OsString>,
    router: Router,
    console: &mut Console<'_>,
) -> ExitCode {
    let mut args = args.into_iter();
    let name = parse_binary_name(args.next());
    let options = match (command.parse)(args.collect()) {
        Ok(Action::Serve(options)) => options,
        Ok(Action::PrintHelp) => {
            let help = (command.format_help)(&name, console.has_out_colors);
            let _ = console.out.write_all(help.as_bytes());
            return ExitCode::SUCCESS;
        }
        Ok(Action::PrintVersion) => {
            let _ = writeln!(console.out, "{}", format_version(&name));
            return ExitCode::SUCCESS;
        }
        Err(message) => {
            let usage = (command.format_usage)(&name, console.has_err_colors);
            let report = format_usage_error(&name, &usage, &message, console.has_err_colors);
            let _ = console.err.write_all(report.as_bytes());
            return ExitCode::from(USAGE_EXIT_CODE);
        }
    };
    match (command.run)(&options, router) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            let label = paint(ERROR_LABEL, ERROR_STYLE, console.has_err_colors);
            let _ = writeln!(console.err, "{label} {message}");
            ExitCode::FAILURE
        }
    }
}

fn run_server(options: &ServeOptions, router: Router) -> Result<(), String> {
    let has_terminal = io::stdin().is_terminal();
    // Install signal handlers before slow startup work so an early signal is handled once the server is running
    let signals = match has_terminal {
        true => None,
        false => open_signals().map_err(|error| format!("cannot handle SIGHUP and SIGUSR1: {error}"))?,
    };
    let now = SystemClock.unix_secs().ok_or("system clock is set before 1970")?;
    let site = Site::prepare(options, now)?;
    for notice in site.notices() {
        write_line(notice);
    }
    let mode = if site.is_dev() { "dev" } else { "production" };
    let server = Arc::new(Server::start(&site, router)?);
    if signals.is_some() {
        catch_stop_signal().map_err(|error| format!("cannot handle SIGTERM: {error}"))?;
    }
    push_lines(&server, server.notices().to_vec());
    let links = site.format_links(server.port());
    server.log().push(format!(
        "Serving {} on port {} in {mode} mode",
        format_count(links.len(), "app"),
        server.port()
    ));
    push_lines(&server, links);
    // Release the startup catalog held by `site` so a reload can free it once swapped out
    drop(site);
    if has_terminal || signals.is_some() {
        let server = server.clone();
        thread::Builder::new()
            .name("nakd-control".to_owned())
            .spawn(move || match signals {
                Some(signals) => handle_signals(signals, &server),
                None => handle_terminal(&server),
            })
            .map_err(|error| format!("failed to spawn the control thread: {error}"))?;
    }
    if has_terminal {
        server.log().push(TERMINAL_PROMPT.to_owned());
    }
    server.wait()
}

/// Dispatches incoming signals until `SIGTERM` stops the server, exiting if a router handler blocks past `STOP_TIMEOUT`.
fn handle_signals(mut signals: SignalReader, server: &Server) {
    loop {
        let pending = signals.read();
        if pending.stop {
            server.request_stop();
            thread::sleep(STOP_TIMEOUT);
            if server.flush_summary_and_close_log() {
                process::exit(0);
            }
            return;
        }
        if pending.status {
            server.log().push(server.format_status());
        }
        if pending.reload {
            reload_apps(server);
        }
    }
}

/// Dispatches terminal lines until stdin reaches EOF or moves to the background.
fn handle_terminal(server: &Server) {
    block_terminal_stop();
    for line in io::stdin().lock().split(b'\n').map_while(Result::ok) {
        match line.trim_ascii() {
            b"" => reload_apps(server),
            b"s" => server.log().push(server.format_status()),
            _ => server.log().push(TERMINAL_PROMPT.to_owned()),
        }
    }
    server.log().push("The terminal no longer takes commands".to_owned());
}

fn reload_apps(server: &Server) {
    match server.reload_catalog() {
        Ok(lines) => push_lines(server, lines),
        Err(reason) => (server.log()).push(format!("warning: Reload refused, keeping served apps: {reason}")),
    }
}

fn run_routes(options: &BackendOptions, router: Router) -> Result<(), String> {
    let server = Server::start_backend(options, router)?;
    push_lines(&server, server.notices().to_vec());
    server.wait()
}

fn push_lines(server: &Server, lines: Vec<String>) {
    for line in lines {
        server.log().push(line);
    }
}

fn parse_binary_name(argv0: Option<OsString>) -> String {
    argv0
        .as_deref()
        .map(Path::new)
        .and_then(Path::file_stem)
        .and_then(OsStr::to_str)
        .unwrap_or(DAEMON_NAME)
        .to_owned()
}

enum Action<O> {
    Serve(O),
    PrintHelp,
    PrintVersion,
}

#[rustfmt::skip]
#[derive(Default)]
struct ParsedFlags {
    port                   : Option<u16>,
    binds                  : Vec<IpAddr>,
    key                    : Option<PathBuf>,
    delegation             : Option<PathBuf>,
    server_key             : Option<PathBuf>,
    max_memory_bytes       : Option<usize>,
    max_connections        : Option<usize>,
    max_connections_per_ip : Option<usize>,
    max_handshakes_per_ip  : Option<u32>,
    max_upstream_sockets   : Option<usize>,
    upstreams              : Vec<String>,
    statics                : Vec<String>,
    log_requests           : bool,
    target                 : Option<PathBuf>,
}

fn parse_options(args: Vec<OsString>) -> Result<Action<ServeOptions>, String> {
    let mut args = args.into_iter().peekable();
    let mut flags = ParsedFlags::default();
    let mut action = None;
    let mut first_error = None;
    while let Some(arg) = args.next() {
        let result = match arg.to_str() {
            Some("-h" | "--help") => {
                action.get_or_insert(Action::PrintHelp);
                Ok(())
            }
            Some("-V" | "--version") => {
                action.get_or_insert(Action::PrintVersion);
                Ok(())
            }
            Some(flag @ "--port") => parse_value(flag, &mut args, &mut flags.port, |arg| {
                parse_text(flag, "a port number", arg)
            }),
            Some(flag @ "--bind") => {
                let mut bind: Option<IpAddr> = None;
                parse_value(flag, &mut args, &mut bind, |arg| parse_text(flag, "an IP address", arg)).map(|()| {
                    if let Some(ip) = bind
                        && !flags.binds.contains(&ip)
                    {
                        flags.binds.push(ip);
                    }
                })
            }
            Some("--log-requests") => {
                flags.log_requests = true;
                Ok(())
            }
            Some(flag @ "--key") => parse_value(flag, &mut args, &mut flags.key, parse_path),
            Some(flag @ "--delegation") => parse_value(flag, &mut args, &mut flags.delegation, parse_path),
            Some(flag @ "--server-key") => parse_value(flag, &mut args, &mut flags.server_key, parse_path),
            Some(flag @ ("--upstream" | "--static")) => {
                let mut spec = None;
                parse_value(flag, &mut args, &mut spec, |arg| {
                    arg.into_string()
                        .map_err(|arg| format!("{flag} expects UTF-8 text, got '{}'", arg.display()))
                })
                .map(|()| {
                    let specs = if flag == "--upstream" {
                        &mut flags.upstreams
                    } else {
                        &mut flags.statics
                    };
                    specs.extend(spec);
                })
            }
            Some(flag @ "--max-memory") => parse_max_memory(flag, &mut args, &mut flags.max_memory_bytes),
            Some(flag @ "--max-connections") => parse_max_connections(flag, &mut args, &mut flags.max_connections),
            Some(flag @ "--max-connections-per-ip") => {
                parse_value(flag, &mut args, &mut flags.max_connections_per_ip, |arg| {
                    parse_nonzero(flag, "a positive per-IP connection count", arg)
                })
            }
            Some(flag @ "--max-handshakes-per-ip") => {
                parse_value(flag, &mut args, &mut flags.max_handshakes_per_ip, |arg| {
                    parse_nonzero(flag, "a positive per-IP handshake count", arg)
                })
            }
            Some(flag @ "--max-upstream-sockets") => {
                parse_value(flag, &mut args, &mut flags.max_upstream_sockets, |arg| {
                    parse_nonzero(flag, "a positive socket count", arg)
                })
            }
            _ if is_flag(&arg) => Err(format!("unknown option '{}'", arg.display())),
            _ if flags.target.is_some() => Err(format!(
                "unexpected extra argument '{}' (expected one folder or .nak file)",
                arg.display()
            )),
            _ => {
                flags.target = Some(PathBuf::from(arg));
                Ok(())
            }
        };
        if let Err(error) = result {
            first_error.get_or_insert(error);
        }
    }
    if let Some(action) = action {
        return Ok(action);
    }
    if let Some(error) = first_error {
        return Err(error);
    }
    let target = flags.target.ok_or("missing folder or .nak file to serve")?;
    let keys = match (flags.key, flags.delegation, flags.server_key) {
        (Some(key), None, None) => KeyFiles::Publisher(key),
        (None, Some(cert), Some(server_key)) => KeyFiles::Delegation { cert, server_key },
        (None, None, None) => {
            return Err(
                "pass --key <publisher.key> for local dev, or --delegation <cert.der> with --server-key <server.key>"
                    .to_owned(),
            );
        }
        (Some(_), _, _) => {
            return Err("cannot combine --key with --delegation or --server-key".to_owned());
        }
        (None, _, _) => {
            return Err("--delegation and --server-key must be passed together".to_owned());
        }
    };
    if flags.binds.is_empty() {
        flags.binds.push(DEFAULT_IP);
    }
    let defaults = ServerLimits::default();
    let limits = ServerLimits {
        max_memory_bytes: flags.max_memory_bytes.unwrap_or(defaults.max_memory_bytes),
        max_connections: flags.max_connections.unwrap_or(defaults.max_connections),
        max_connections_per_ip: flags.max_connections_per_ip.unwrap_or(defaults.max_connections_per_ip),
        max_handshakes_per_ip: flags.max_handshakes_per_ip.unwrap_or(defaults.max_handshakes_per_ip),
        max_upstream_sockets: flags.max_upstream_sockets.or(defaults.max_upstream_sockets),
    };
    Ok(Action::Serve(ServeOptions {
        target,
        binds: flags.binds,
        port: flags.port,
        keys,
        limits,
        upstreams: flags.upstreams,
        statics: flags.statics,
        log_requests: flags.log_requests,
    }))
}

fn parse_backend_options(args: Vec<OsString>) -> Result<Action<BackendOptions>, String> {
    let mut args = args.into_iter().peekable();
    let mut listen = None;
    let mut max_memory_bytes = None;
    let mut max_memory_per_ip_bytes = None;
    let mut max_connections = None;
    let mut action = None;
    let mut first_error = None;
    while let Some(arg) = args.next() {
        let result = match arg.to_str() {
            Some("-h" | "--help") => {
                action.get_or_insert(Action::PrintHelp);
                Ok(())
            }
            Some("-V" | "--version") => {
                action.get_or_insert(Action::PrintVersion);
                Ok(())
            }
            Some(flag @ "--listen") => parse_value(flag, &mut args, &mut listen, |arg| {
                arg.into_string()
                    .map_err(|arg| format!("{flag} expects UTF-8 text, got '{}'", arg.display()))
            }),
            Some(flag @ "--max-memory") => parse_max_memory(flag, &mut args, &mut max_memory_bytes),
            Some(flag @ "--max-memory-per-ip") => parse_max_memory(flag, &mut args, &mut max_memory_per_ip_bytes),
            Some(flag @ "--max-connections") => parse_max_connections(flag, &mut args, &mut max_connections),
            _ if is_flag(&arg) => Err(format!("unknown option '{}'", arg.display())),
            _ => Err(format!(
                "unexpected argument '{}' (the routes are served from the Router, and the command line takes flags)",
                arg.display()
            )),
        };
        if let Err(error) = result {
            first_error.get_or_insert(error);
        }
    }
    if let Some(action) = action {
        return Ok(action);
    }
    if let Some(error) = first_error {
        return Err(error);
    }
    let listen =
        listen.ok_or("missing --listen <addr>, the loopback address or unix:/path that nakd --upstream connects to")?;
    let mut options = BackendOptions::new(listen);
    options.max_memory_bytes = max_memory_bytes.unwrap_or(options.max_memory_bytes);
    options.max_memory_per_ip_bytes = max_memory_per_ip_bytes;
    options.max_connections = max_connections.unwrap_or(options.max_connections);
    Ok(Action::Serve(options))
}

fn parse_value<T>(
    flag: &str,
    args: &mut Peekable<vec::IntoIter<OsString>>,
    value: &mut Option<T>,
    parse: impl FnOnce(OsString) -> Result<T, String>,
) -> Result<(), String> {
    let arg = args
        .next_if(|next| !is_flag(next))
        .ok_or_else(|| format!("{flag} requires a value"))?;
    match value.replace(parse(arg)?) {
        Some(_) => Err(format!("cannot pass {flag} more than once")),
        None => Ok(()),
    }
}

fn parse_max_memory(
    flag: &str,
    args: &mut Peekable<vec::IntoIter<OsString>>,
    memory_bytes: &mut Option<usize>,
) -> Result<(), String> {
    parse_value(flag, args, memory_bytes, |arg| {
        let mib: usize = parse_nonzero(flag, "a positive MiB limit", arg)?;
        mib.checked_mul(1 << 20)
            .ok_or_else(|| format!("{flag} exceeds maximum addressable memory"))
    })
}

fn parse_max_connections(
    flag: &str,
    args: &mut Peekable<vec::IntoIter<OsString>>,
    max_connections: &mut Option<usize>,
) -> Result<(), String> {
    parse_value(flag, args, max_connections, |arg| {
        parse_nonzero(flag, "a positive connection count", arg)
    })
}

fn parse_path(arg: OsString) -> Result<PathBuf, String> {
    Ok(PathBuf::from(arg))
}

fn parse_text<T: FromStr>(flag: &str, expected: &str, arg: OsString) -> Result<T, String> {
    arg.to_str()
        .and_then(|text| text.parse().ok())
        .ok_or_else(|| format!("{flag} expects {expected}, got '{}'", arg.display()))
}

fn parse_nonzero<T: FromStr + Default + PartialEq>(flag: &str, expected: &str, arg: OsString) -> Result<T, String> {
    let parsed = parse_text::<T>(flag, expected, arg)?;
    if parsed == T::default() {
        return Err(format!("{flag} must be greater than 0"));
    }
    Ok(parsed)
}

fn is_flag(arg: &OsStr) -> bool {
    arg.as_encoded_bytes().starts_with(b"-")
}

fn supports_colors(stream: &impl IsTerminal) -> bool {
    stream.is_terminal()
        && !is_set("NO_COLOR")
        && env::var_os("TERM").is_none_or(|term| term != "dumb")
        && (cfg!(not(windows)) || ANSI_TERMINAL_VARIABLES.into_iter().any(is_set))
}

fn is_set(variable: &str) -> bool {
    env::var_os(variable).is_some_and(|value| !value.is_empty())
}

fn format_help(binary: &str, has_colors: bool) -> String {
    let flag = |name: &str| paint(name, FLAG_STYLE, has_colors);
    let mut help = format!(
        "{}\n{DESCRIPTION}\n\n{}\n{PUBLIC_NOTE}\n\n",
        format_version(binary),
        format_usage(binary, has_colors)
    );
    let _ = writeln!(help, "{}", paint("OPTIONS", HEADING_STYLE, has_colors));
    let _ = writeln!(
        help,
        "      {} <N>                  Port to listen on (default: {DEFAULT_DEV_PORT} for loopback binds and LAN binds with --key, {DEFAULT_PORT} otherwise)",
        flag("--port")
    );
    let _ = writeln!(
        help,
        "      {} <ip>                 IP address to listen on, repeatable (default: {DEFAULT_IP})",
        flag("--bind")
    );
    let _ = writeln!(
        help,
        "      {} <publisher.key>       Publisher key for local/LAN dev mode (signs an in-memory delegation)",
        flag("--key")
    );
    let _ = writeln!(
        help,
        "      {} <cert.der>     Delegation certificate from 'nak-pack delegate' (requires {})",
        flag("--delegation"),
        flag("--server-key")
    );
    let _ = writeln!(
        help,
        "      {} <server.key>   Server TLS private key matching {}",
        flag("--server-key"),
        flag("--delegation")
    );
    let _ = writeln!(
        help,
        "      {} <spec>           Upstream server, repeatable (addr, /prefix=addr, slug=addr, or slug:/prefix=addr)",
        flag("--upstream")
    );
    let _ = writeln!(
        help,
        "                                  addr is IP:port or unix:/path. Without a prefix, every request of the app goes to the upstream"
    );
    let _ = writeln!(
        help,
        "                                  and its static files stay unserved, apart from any --static prefix of that app. With a prefix,"
    );
    let _ = writeln!(
        help,
        "                                  requests under it go to the upstream and files under it stay unserved."
    );
    let _ = writeln!(
        help,
        "                                  Plain nak/1 over TCP or a Unix socket (see nakd/README.md)"
    );
    let _ = writeln!(
        help,
        "      {} <[slug:]/prefix>   Prefix served from the folder of its app beside an unprefixed {} of that app, repeatable",
        flag("--static"),
        flag("--upstream")
    );
    let _ = writeln!(
        help,
        "                                  An app served from a one-file .nak takes its assets from the file and refuses it"
    );
    let _ = writeln!(
        help,
        "      {}              Log one line per request with client address, path, result, bytes, and timings",
        flag("--log-requests")
    );
    let _ = writeln!(
        help,
        "  {}, {}                      Print help",
        flag("-h"),
        flag("--help")
    );
    let _ = writeln!(
        help,
        "  {}, {}                   Print version",
        flag("-V"),
        flag("--version")
    );
    let _ = writeln!(help);
    let _ = writeln!(help, "{}", paint("LIMITS", HEADING_STYLE, has_colors));
    let _ = writeln!(
        help,
        "      {} <MiB>                Maximum memory of buffers and request windows in MiB, an eighth for the windows (default: {DEFAULT_MAX_MEMORY_MIB})",
        flag("--max-memory")
    );
    let _ = writeln!(
        help,
        "      {} <N>             Maximum concurrent connections (default: {DEFAULT_MAX_CONNECTIONS})",
        flag("--max-connections")
    );
    let _ = writeln!(
        help,
        "      {} <N>      Maximum concurrent connections per IP or /56 (default: {DEFAULT_MAX_CONNECTIONS_PER_IP})",
        flag("--max-connections-per-ip")
    );
    let _ = writeln!(
        help,
        "      {} <N>       Maximum handshakes per 10s per IP or /56 (default: {DEFAULT_MAX_HANDSHAKES_PER_IP})",
        flag("--max-handshakes-per-ip")
    );
    let _ = writeln!(
        help,
        "      {} <N>        Maximum concurrent upstream sockets (default: {}, at least {BASE_UPSTREAM_SOCKETS})",
        flag("--max-upstream-sockets"),
        flag("--max-connections")
    );
    help
}

fn format_backend_help(binary: &str, has_colors: bool) -> String {
    let flag = |name: &str| paint(name, FLAG_STYLE, has_colors);
    let mut help = format!(
        "{}\n{BACKEND_DESCRIPTION}\n\n{}\n",
        format_version(binary),
        format_backend_usage(binary, has_colors)
    );
    let _ = writeln!(help, "{}", paint("OPTIONS", HEADING_STYLE, has_colors));
    let _ = writeln!(
        help,
        "      {} <addr>            Address that nakd --upstream connects to (127.0.0.1:<port>, [::1]:<port> or unix:/path)",
        flag("--listen")
    );
    let _ = writeln!(
        help,
        "  {}, {}                     Print help",
        flag("-h"),
        flag("--help")
    );
    let _ = writeln!(
        help,
        "  {}, {}                  Print version",
        flag("-V"),
        flag("--version")
    );
    let _ = writeln!(help);
    let _ = writeln!(help, "{}", paint("LIMITS", HEADING_STYLE, has_colors));
    let _ = writeln!(
        help,
        "      {} <MiB>         Maximum memory of buffers and request windows in MiB, an eighth for the windows (default: {DEFAULT_MAX_MEMORY_MIB})",
        flag("--max-memory")
    );
    let _ = writeln!(
        help,
        "      {} <MiB>  Maximum buffer memory per IP or /56 in MiB (default: one eighth of {})",
        flag("--max-memory-per-ip"),
        flag("--max-memory")
    );
    let _ = writeln!(
        help,
        "      {} <N>      Maximum sockets of the gateway open at once (default: {DEFAULT_MAX_CONNECTIONS})",
        flag("--max-connections")
    );
    help
}

fn format_usage(binary: &str, has_colors: bool) -> String {
    format!(
        "{}\n  {binary} [options] <dir | file.nak>\n",
        paint("USAGE", HEADING_STYLE, has_colors)
    )
}

fn format_backend_usage(binary: &str, has_colors: bool) -> String {
    format!(
        "{}\n  {binary} --listen <addr> [options]\n",
        paint("USAGE", HEADING_STYLE, has_colors)
    )
}

fn format_usage_error(binary: &str, usage: &str, message: &str, has_colors: bool) -> String {
    format!(
        "{label} {message}\n\n{usage}\nRun '{binary} --help' for all options.\n",
        label = paint(ERROR_LABEL, ERROR_STYLE, has_colors),
    )
}

fn format_version(binary: &str) -> String {
    let version = env!("CARGO_PKG_VERSION");
    if binary != DAEMON_NAME {
        return format!("{binary} ({DAEMON_NAME} {version})");
    }
    match (RELEASE_DATE, BUILD_COMMIT) {
        (Some(date), _) => format!("{DAEMON_NAME} {version} ({date})"),
        (None, Some(commit)) => format!("{DAEMON_NAME} {version} (dev {commit})"),
        (None, None) => format!("{DAEMON_NAME} {version}"),
    }
}

fn paint(text: &str, style: &str, has_colors: bool) -> String {
    if has_colors {
        format!("\x1b[{style}m{text}\x1b[0m")
    } else {
        text.to_owned()
    }
}

#[cfg(test)]
mod tests;
