#![forbid(unsafe_code)]

use std::env;
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::io::{self, ErrorKind, IsTerminal, Write};
use std::iter::Peekable;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::str::FromStr;
use std::vec;

use nak_abi::{NAK_DEFAULT_PORT, RELEASE_DATE};
use nakd::{IO_TIMEOUT, MAX_ACTIVE_CONNECTIONS, Server};

const USAGE_EXIT_CODE: u8 = 2;
const DESCRIPTION: &str = "Serves the .nak apps of a folder over nak://.";
const DEFAULT_IP: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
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
    let (dir, address) = match parse_options(env::args_os().skip(1).collect()) {
        Ok(Action::Serve { dir, address }) => (dir, address),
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
    match serve(&dir, address) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            let label = paint(ERROR_LABEL, ERROR_STYLE, supports_colors(&io::stderr()));
            let _ = writeln!(io::stderr(), "{label} {message}");
            ExitCode::FAILURE
        }
    }
}

fn serve(dir: &Path, address: SocketAddr) -> Result<(), String> {
    let server = Server::bind(dir, address, MAX_ACTIVE_CONNECTIONS, IO_TIMEOUT).map_err(
        |error| match error.kind() {
            ErrorKind::AddrInUse => format!("{error}, pick another port with --port <N>"),
            _ => error.to_string(),
        },
    )?;
    server.serve()
}

enum Action {
    Serve { dir: PathBuf, address: SocketAddr },
    PrintHelp,
    PrintVersion,
}

fn parse_options(args: Vec<OsString>) -> Result<Action, String> {
    let mut args = args.into_iter().peekable();
    let mut port = None;
    let mut ip = None;
    let mut dir = None;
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
            Some(flag @ "--port") => read_value(flag, "a port number", &mut args, &mut port),
            Some(flag @ "--bind") => read_value(flag, "an IP address", &mut args, &mut ip),
            _ if is_flag(&arg) => Err(format!("unknown option '{}'", arg.display())),
            _ if dir.is_some() => Err(format!(
                "nakd serves one folder, and '{}' is a second",
                arg.display()
            )),
            _ => {
                dir = Some(PathBuf::from(arg));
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
    let dir = dir.ok_or("nakd needs the folder to serve")?;
    let address = SocketAddr::new(ip.unwrap_or(DEFAULT_IP), port.unwrap_or(NAK_DEFAULT_PORT));
    Ok(Action::Serve { dir, address })
}

fn read_value<T: FromStr>(
    flag: &str,
    expected: &str,
    args: &mut Peekable<vec::IntoIter<OsString>>,
    value: &mut Option<T>,
) -> Result<(), String> {
    let arg = args
        .next_if(|next| !is_flag(next))
        .ok_or_else(|| format!("{flag} needs a value"))?;
    let parsed = arg
        .to_str()
        .and_then(|text| text.parse().ok())
        .ok_or_else(|| format!("{flag} takes {expected}, got '{}'", arg.display()))?;
    match value.replace(parsed) {
        Some(_) => Err(format!("{flag} is given twice")),
        None => Ok(()),
    }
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
        "{}\n{DESCRIPTION}\n\n{}\n",
        format_version(),
        format_usage(has_colors)
    );
    let _ = writeln!(help, "{}", paint("OPTIONS", HEADING_STYLE, has_colors));
    let _ = writeln!(
        help,
        "      {} <N>     the port to listen on, {NAK_DEFAULT_PORT} by default",
        flag("--port")
    );
    let _ = writeln!(
        help,
        "      {} <ip>    the address to listen on, {DEFAULT_IP} by default",
        flag("--bind")
    );
    let _ = writeln!(
        help,
        "  {}, {}         print this help",
        flag("-h"),
        flag("--help")
    );
    let _ = writeln!(
        help,
        "  {}, {}      print the version",
        flag("-V"),
        flag("--version")
    );
    help
}

fn format_usage(has_colors: bool) -> String {
    format!(
        "{}\n  nakd [options] <dir>\n",
        paint("USAGE", HEADING_STYLE, has_colors)
    )
}

fn format_usage_error(message: &str, has_colors: bool) -> String {
    format!(
        "{label} {message}\n\n{usage}\nRun 'nakd --help' for every option.\n",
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

    use super::{Action, parse_options};

    fn parse(args: &[&str]) -> Result<Action, String> {
        parse_options(args.iter().map(OsString::from).collect())
    }

    #[test]
    fn a_dash_argument_is_a_flag_and_never_the_folder_or_a_value() {
        assert!(matches!(parse(&["-v"]), Err(message) if message == "unknown option '-v'"));
        assert!(
            matches!(parse(&["--port", "-1", "dist"]), Err(message) if message == "--port needs a value")
        );
        assert!(
            matches!(parse(&["./-v"]), Ok(Action::Serve { dir, .. }) if dir.as_os_str() == "./-v")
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
            matches!(parse(&["--port", "1", "--port", "2", "dist"]), Err(message) if message == "--port is given twice")
        );
    }
}
