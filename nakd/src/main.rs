#![forbid(unsafe_code)]

use std::env;
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::io::{self, IsTerminal, Write};
use std::iter::Peekable;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::process::ExitCode;
use std::str::FromStr;
use std::vec;

use nak_abi::RELEASE_DATE;
use nak_abi::wire::{DEFAULT_DEV_PORT, DEFAULT_PORT};
use nak_transport::{Clock, SystemClock};
use nakd::{
    DEFAULT_MAX_CONNECTIONS, DEFAULT_MAX_CONNECTIONS_PER_IP, DEFAULT_MAX_HANDSHAKES_PER_IP,
    DEFAULT_MAX_MEMORY_MIB, KeyFiles, ServeOptions, Server, ServerLimits, Site,
};

const USAGE_EXIT_CODE: u8 = 2;
const DESCRIPTION: &str = "Serves signed .nak apps over nak://.";
const PUBLIC_NOTE: &str = "Every file inside the folder is public.";
const DEFAULT_IP: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const LOG_PREFIX: &str = "[nakd]";
const ERROR_LABEL: &str = "error:";
const HEADING_STYLE: &str = "1";
const FLAG_STYLE: &str = "32";
const ERROR_STYLE: &str = "1;91";
const ANSI_TERMINAL_VARIABLES: [&str; 5] = [
    "TERM",
    "WT_SESSION",
    "COLORTERM",
    "TERM_PROGRAM",
    "TERMINAL_EMULATOR",
];

fn main() -> ExitCode {
    let options = match parse_options(env::args_os().skip(1).collect()) {
        Ok(Action::Serve(options)) => options,
        Ok(Action::PrintHelp) => {
            let mut stdout = io::stdout();
            let _ = stdout.write_all(format_help(supports_colors(&stdout)).as_bytes());
            return ExitCode::SUCCESS;
        }
        Ok(Action::PrintVersion) => {
            let _ = writeln!(io::stdout(), "{}", format_version());
            return ExitCode::SUCCESS;
        }
        Err(message) => {
            let mut stderr = io::stderr();
            let report = format_usage_error(&message, supports_colors(&stderr));
            let _ = stderr.write_all(report.as_bytes());
            return ExitCode::from(USAGE_EXIT_CODE);
        }
    };
    match serve(&options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            let label = paint(ERROR_LABEL, ERROR_STYLE, supports_colors(&io::stderr()));
            let _ = writeln!(io::stderr(), "{label} {message}");
            ExitCode::FAILURE
        }
    }
}

fn serve(options: &ServeOptions) -> Result<(), String> {
    let now = SystemClock
        .unix_secs()
        .ok_or("system clock is set before 1970")?;
    let site = Site::prepare(options, now)?;
    for notice in site.notices() {
        println!("{LOG_PREFIX} {notice}");
    }
    let mode = if site.is_dev() { "dev" } else { "production" };
    let server = Server::start(&site)?;
    for notice in server.notices() {
        println!("{LOG_PREFIX} {notice}");
    }
    let links = site.format_links(server.port());
    let plural = if links.len() == 1 { "" } else { "s" };
    println!(
        "{LOG_PREFIX} Serving {} app{plural} on port {} in {mode} mode",
        links.len(),
        server.port()
    );
    for link in &links {
        println!("{LOG_PREFIX} {link}");
    }
    server.wait()
}

enum Action {
    Serve(ServeOptions),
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
    target                 : Option<PathBuf>,
}

fn parse_options(args: Vec<OsString>) -> Result<Action, String> {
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
            Some(flag @ "--port") => read_value(flag, &mut args, &mut flags.port, |arg| {
                parse_text(flag, "a port number", arg)
            }),
            Some(flag @ "--bind") => {
                let mut bind: Option<IpAddr> = None;
                read_value(flag, &mut args, &mut bind, |arg| {
                    parse_text(flag, "an IP address", arg)
                })
                .map(|()| {
                    if let Some(ip) = bind
                        && !flags.binds.contains(&ip)
                    {
                        flags.binds.push(ip);
                    }
                })
            }
            Some(flag @ "--key") => read_value(flag, &mut args, &mut flags.key, read_path),
            Some(flag @ "--delegation") => {
                read_value(flag, &mut args, &mut flags.delegation, read_path)
            }
            Some(flag @ "--server-key") => {
                read_value(flag, &mut args, &mut flags.server_key, read_path)
            }
            Some(flag @ "--max-memory") => {
                read_value(flag, &mut args, &mut flags.max_memory_bytes, |arg| {
                    let mib: usize = parse_nonzero(flag, "a positive MiB limit", arg)?;
                    mib.checked_mul(1 << 20)
                        .ok_or_else(|| format!("{flag} exceeds maximum addressable memory"))
                })
            }
            Some(flag @ "--max-connections") => {
                read_value(flag, &mut args, &mut flags.max_connections, |arg| {
                    parse_nonzero(flag, "a positive connection count", arg)
                })
            }
            Some(flag @ "--max-connections-per-ip") => {
                read_value(flag, &mut args, &mut flags.max_connections_per_ip, |arg| {
                    parse_nonzero(flag, "a positive per-IP connection count", arg)
                })
            }
            Some(flag @ "--max-handshakes-per-ip") => {
                read_value(flag, &mut args, &mut flags.max_handshakes_per_ip, |arg| {
                    parse_nonzero(flag, "a positive per-IP handshake count", arg)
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
        max_connections_per_ip: flags
            .max_connections_per_ip
            .unwrap_or(defaults.max_connections_per_ip),
        max_handshakes_per_ip: flags
            .max_handshakes_per_ip
            .unwrap_or(defaults.max_handshakes_per_ip),
    };
    Ok(Action::Serve(ServeOptions {
        target,
        binds: flags.binds,
        port: flags.port,
        keys,
        limits,
    }))
}

fn read_value<T>(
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

fn read_path(arg: OsString) -> Result<PathBuf, String> {
    Ok(PathBuf::from(arg))
}

fn parse_text<T: FromStr>(flag: &str, expected: &str, arg: OsString) -> Result<T, String> {
    arg.to_str()
        .and_then(|text| text.parse().ok())
        .ok_or_else(|| format!("{flag} expects {expected}, got '{}'", arg.display()))
}

fn parse_nonzero<T: FromStr + Default + PartialEq>(
    flag: &str,
    expected: &str,
    arg: OsString,
) -> Result<T, String> {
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

fn format_help(has_colors: bool) -> String {
    let flag = |name: &str| paint(name, FLAG_STYLE, has_colors);
    let mut help = format!(
        "{}\n{DESCRIPTION}\n\n{}\n{PUBLIC_NOTE}\n\n",
        format_version(),
        format_usage(has_colors)
    );
    let _ = writeln!(help, "{}", paint("OPTIONS", HEADING_STYLE, has_colors));
    let _ = writeln!(
        help,
        "      {} <N>                  Port to listen on (default: {DEFAULT_DEV_PORT} for local/LAN binds, {DEFAULT_PORT} for public/wildcard binds)",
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
        "      {} <MiB>                Maximum server buffer memory in MiB (default: {DEFAULT_MAX_MEMORY_MIB})",
        flag("--max-memory")
    );
    let _ = writeln!(
        help,
        "      {} <N>             Maximum concurrent connections (default: {DEFAULT_MAX_CONNECTIONS})",
        flag("--max-connections")
    );
    let _ = writeln!(
        help,
        "      {} <N>      Maximum concurrent connections per IP or /64 (default: {DEFAULT_MAX_CONNECTIONS_PER_IP})",
        flag("--max-connections-per-ip")
    );
    let _ = writeln!(
        help,
        "      {} <N>       Maximum handshakes per 10s per IP or /64 (default: {DEFAULT_MAX_HANDSHAKES_PER_IP})",
        flag("--max-handshakes-per-ip")
    );
    help
}

fn format_usage(has_colors: bool) -> String {
    format!(
        "{}\n  nakd [options] <dir | file.nak>\n",
        paint("USAGE", HEADING_STYLE, has_colors)
    )
}

fn format_usage_error(message: &str, has_colors: bool) -> String {
    format!(
        "{label} {message}\n\n{usage}\nRun 'nakd --help' for all options.\n",
        label = paint(ERROR_LABEL, ERROR_STYLE, has_colors),
        usage = format_usage(has_colors),
    )
}

fn format_version() -> String {
    let version = env!("CARGO_PKG_VERSION");
    match RELEASE_DATE {
        Some(date) => format!("nakd {version} ({date})"),
        None => format!("nakd {version}"),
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
mod tests {
    use std::ffi::OsString;
    use std::net::IpAddr;

    use nakd::{KeyFiles, ServerLimits};

    use super::{Action, format_help, parse_options};

    fn parse(args: &[&str]) -> Result<Action, String> {
        parse_options(args.iter().map(OsString::from).collect())
    }

    #[test]
    fn a_dash_argument_is_a_flag_and_not_the_folder_or_a_value() {
        assert!(matches!(parse(&["-v"]), Err(message) if message == "unknown option '-v'"));
        assert!(
            matches!(parse(&["--port", "-1", "dist"]), Err(message) if message == "--port requires a value")
        );
        assert!(
            matches!(parse(&["./-v", "--key", "dev.key"]), Ok(Action::Serve(options)) if options.target.as_os_str() == "./-v")
        );
    }

    #[test]
    fn help_and_version_win_over_any_error_and_a_flag_counts_once() {
        assert!(matches!(
            parse(&["--port", "--help"]),
            Ok(Action::PrintHelp)
        ));
        assert!(matches!(parse(&["a", "b", "-V"]), Ok(Action::PrintVersion)));
        assert!(
            matches!(parse(&["--port", "1", "--port", "2", "dist"]), Err(message) if message == "cannot pass --port more than once")
        );
    }

    #[test]
    fn the_keys_come_as_one_key_or_as_a_delegation_with_its_server_key() {
        let Ok(Action::Serve(options)) = parse(&["dist", "--key", "dev.key"]) else {
            panic!("a publisher key serves");
        };
        assert!(matches!(options.keys, KeyFiles::Publisher(path) if path.as_os_str() == "dev.key"));
        assert_eq!(options.binds, ["127.0.0.1".parse::<IpAddr>().unwrap()]);
        let Ok(Action::Serve(options)) = parse(&[
            "dist",
            "--bind",
            "0.0.0.0",
            "--bind",
            "::",
            "--delegation",
            "cert.der",
            "--server-key",
            "server.key",
        ]) else {
            panic!("a delegation with its server key serves");
        };
        assert!(matches!(options.keys, KeyFiles::Delegation { .. }));
        assert_eq!(
            options.binds,
            ["0.0.0.0".parse::<IpAddr>().unwrap(), "::".parse().unwrap()]
        );
        for (args, fragment) in [
            (&["dist"][..], "--key <publisher.key>"),
            (
                &[
                    "dist",
                    "--key",
                    "a",
                    "--delegation",
                    "c",
                    "--server-key",
                    "s",
                ],
                "cannot combine --key",
            ),
            (&["dist", "--delegation", "c"], "must be passed together"),
        ] {
            assert!(
                matches!(parse(args), Err(ref error) if error.contains(fragment)),
                "{args:?}"
            );
        }
    }

    #[test]
    fn limits_flags_default_cleanly_override_independently_and_refuse_zero() {
        let help = format_help(false);
        for item in [
            "LIMITS\n",
            "--max-memory <MiB>",
            "--max-connections <N>",
            "--max-connections-per-ip <N>",
            "--max-handshakes-per-ip <N>",
        ] {
            assert!(help.contains(item), "missing {item} in help");
        }

        let Ok(Action::Serve(defaults)) = parse(&["dist", "--key", "dev.key"]) else {
            panic!("default limits parse");
        };
        assert_eq!(defaults.limits, ServerLimits::default());

        let Ok(Action::Serve(single)) = parse(&["dist", "--key", "dev.key", "--max-memory", "64"])
        else {
            panic!("single limit flag parses");
        };
        assert_eq!(
            single.limits,
            ServerLimits {
                max_memory_bytes: 64 << 20,
                ..ServerLimits::default()
            }
        );

        let Ok(Action::Serve(custom)) = parse(&[
            "dist",
            "--key",
            "dev.key",
            "--max-memory",
            "128",
            "--max-connections",
            "2048",
            "--max-connections-per-ip",
            "32",
            "--max-handshakes-per-ip",
            "96",
        ]) else {
            panic!("custom limits parse");
        };
        assert_eq!(
            custom.limits,
            ServerLimits {
                max_memory_bytes: 128 << 20,
                max_connections: 2048,
                max_connections_per_ip: 32,
                max_handshakes_per_ip: 96,
            }
        );

        for flag in [
            "--max-memory",
            "--max-connections",
            "--max-connections-per-ip",
            "--max-handshakes-per-ip",
        ] {
            let expected = format!("{flag} must be greater than 0");
            assert_eq!(
                parse(&["dist", "--key", "dev.key", flag, "0"]).err(),
                Some(expected),
                "{flag}"
            );
        }
    }
}
