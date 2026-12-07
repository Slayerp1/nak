use std::ffi::{OsStr, OsString};
use std::net::IpAddr;
use std::path::Path;
use std::process::ExitCode;

use super::{
    Action, Console, SERVE, USAGE_EXIT_CODE, format_backend_help, format_help, parse_backend_options,
    parse_binary_name, parse_options, run_on,
};
use crate::router::Router;
use crate::startup::{BackendOptions, KeyFiles, ServeOptions, ServerLimits};

#[test]
fn a_dash_argument_is_a_flag_and_not_the_folder_or_a_value() {
    assert!(matches!(parse(&["-v"]), Err(message) if message == "unknown option '-v'"));
    assert!(matches!(parse(&["--port", "-1", "dist"]), Err(message) if message == "--port requires a value"));
    assert!(
        matches!(parse(&["./-v", "--key", "dev.key"]), Ok(Action::Serve(options)) if options.target.as_os_str() == "./-v")
    );
}

#[test]
fn help_and_version_win_over_any_error_and_a_flag_counts_once() {
    assert!(matches!(parse(&["--port", "--help"]), Ok(Action::PrintHelp)));
    assert!(matches!(parse(&["a", "b", "-V"]), Ok(Action::PrintVersion)));
    assert!(
        matches!(parse(&["--port", "1", "--port", "2", "dist"]), Err(message) if message == "cannot pass --port more than once")
    );
}

#[test]
fn a_router_served_as_a_backend_takes_its_listener_and_its_caps_from_flags() {
    let parse = |args: &[&str]| parse_backend_options(args.iter().map(OsString::from).collect());
    let Ok(Action::Serve(options)) = parse(&[
        "--listen",
        "127.0.0.1:9701",
        "--max-memory",
        "64",
        "--max-memory-per-ip",
        "32",
    ]) else {
        panic!("a listener with a memory cap serves");
    };
    let defaults = BackendOptions::new("127.0.0.1:9701");
    assert_eq!(
        options,
        BackendOptions {
            max_memory_bytes: 64 << 20,
            max_memory_per_ip_bytes: Some(32 << 20),
            ..defaults.clone()
        }
    );
    let Ok(Action::Serve(options)) = parse(&["--listen", "127.0.0.1:9701"]) else {
        panic!("a listener without other flags serves");
    };
    assert_eq!(options, defaults);
    assert!(matches!(parse(&["studio.nak", "--help"]), Ok(Action::PrintHelp)));
    let past_memory = usize::MAX.to_string();
    for (args, fragment) in [
        (&[][..], "missing --listen <addr>"),
        (
            &["--listen", "127.0.0.1:9701", "studio.nak"],
            "unexpected argument 'studio.nak'",
        ),
        (
            &["--listen", "127.0.0.1:9701", "--key", "dev.key"],
            "unknown option '--key'",
        ),
        (
            &["--listen", "127.0.0.1:9701", "--max-connections", "0"],
            "must be greater than 0",
        ),
        (
            &["--listen", "127.0.0.1:9701", "--max-memory-per-ip", "0"],
            "--max-memory-per-ip must be greater than 0",
        ),
        (
            &[
                "--listen",
                "127.0.0.1:9701",
                "--max-memory-per-ip",
                "8",
                "--max-memory-per-ip",
                "9",
            ],
            "cannot pass --max-memory-per-ip more than once",
        ),
        (
            &["--listen", "127.0.0.1:9701", "--max-memory-per-ip", &past_memory],
            "--max-memory-per-ip exceeds maximum addressable memory",
        ),
    ] {
        let error = parse(args).err().unwrap_or_else(|| panic!("{args:?}"));
        assert!(error.contains(fragment), "{args:?} {error}");
    }
}

#[test]
fn every_description_of_the_backend_help_starts_at_one_column() {
    let help = format_backend_help("nakd-backend", false);
    let flags = [
        "--listen ",
        "-h, ",
        "-V, ",
        "--max-memory ",
        "--max-memory-per-ip ",
        "--max-connections ",
    ];
    let columns: Vec<usize> = flags
        .iter()
        .map(|flag| {
            let line = help
                .lines()
                .find(|line| line.trim_start().starts_with(flag))
                .unwrap_or_else(|| panic!("missing {flag} in {help}"));
            let start = line.find(flag).unwrap();
            let gap = start + line[start..].find("  ").unwrap();
            line.len() - line[gap..].trim_start().len()
        })
        .collect();
    assert!(
        columns.iter().all(|&column| column == columns[0]),
        "{flags:?} {columns:?}"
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
            &["dist", "--key", "a", "--delegation", "c", "--server-key", "s"],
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
fn the_upstream_flag_repeats_and_keeps_its_texts_for_the_startup_checks() {
    let Ok(Action::Serve(options)) = parse(&[
        "dist",
        "--key",
        "dev.key",
        "--upstream",
        "127.0.0.1:9001",
        "--upstream",
        "chat:/api=unix:/run/chat.sock",
        "--static",
        "/assets",
        "--static",
        "gallery:/photos",
    ]) else {
        panic!("two upstreams parse");
    };
    assert_eq!(options.upstreams, ["127.0.0.1:9001", "chat:/api=unix:/run/chat.sock"]);
    assert_eq!(options.statics, ["/assets", "gallery:/photos"]);
    assert!(
        matches!(parse(&["dist", "--key", "k", "--upstream"]), Err(message) if message == "--upstream requires a value")
    );
    let help = format_help("nakd", false);
    for item in [
        "--upstream <spec>",
        "addr, /prefix=addr, slug=addr, or slug:/prefix=addr",
        "Without a prefix, every request of the app goes to the upstream",
        "Plain nak/1 over TCP or a Unix socket",
        "--static <[slug:]/prefix>",
    ] {
        assert!(help.contains(item), "missing {item} in help");
    }
}

#[test]
fn limits_flags_default_cleanly_override_independently_and_refuse_zero() {
    let help = format_help("nakd", false);
    for item in [
        "LIMITS\n",
        "--max-memory <MiB>",
        "--max-connections <N>",
        "--max-connections-per-ip <N>",
        "--max-handshakes-per-ip <N>",
        "--max-upstream-sockets <N>        Maximum concurrent upstream sockets (default: --max-connections, at least 1024)",
    ] {
        assert!(help.contains(item), "missing {item} in help");
    }

    let Ok(Action::Serve(defaults)) = parse(&["dist", "--key", "dev.key"]) else {
        panic!("default limits parse");
    };
    assert_eq!(defaults.limits, ServerLimits::default());

    let Ok(Action::Serve(single)) = parse(&["dist", "--key", "dev.key", "--max-memory", "64"]) else {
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
        "--max-upstream-sockets",
        "8192",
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
            max_upstream_sockets: Some(8192),
        }
    );

    for flag in [
        "--max-memory",
        "--max-connections",
        "--max-connections-per-ip",
        "--max-handshakes-per-ip",
        "--max-upstream-sockets",
    ] {
        let expected = format!("{flag} must be greater than 0");
        assert_eq!(
            parse(&["dist", "--key", "dev.key", flag, "0"]).err(),
            Some(expected),
            "{flag}"
        );
    }
    let sockets = |args: &[&str]| parse(&[&["dist", "--key", "dev.key"][..], args].concat()).err();
    assert_eq!(
        sockets(&["--max-upstream-sockets", "many"]),
        Some("--max-upstream-sockets expects a positive socket count, got 'many'".to_owned())
    );
    assert_eq!(
        sockets(&["--max-upstream-sockets", "64", "--max-upstream-sockets", "128"]),
        Some("cannot pass --max-upstream-sockets more than once".to_owned())
    );
}

#[test]
fn the_name_of_the_binary_comes_from_its_first_argument_into_the_usage_and_the_version() {
    let folder = Path::new("target").join("release");
    assert_eq!(parse_binary_name(Some(folder.join("nakd.exe").into())), "nakd");
    assert_eq!(parse_binary_name(Some(folder.join("my-app").into())), "my-app");
    assert_eq!(parse_binary_name(None), "nakd");

    let (code, _, err) = run(&[folder.join("nakd.exe").as_os_str(), OsStr::new("--port")]);
    assert_eq!(code, ExitCode::from(USAGE_EXIT_CODE));
    assert!(
        err.contains(
            "
  nakd [options] <dir | file.nak>
"
        ),
        "{err}"
    );
    assert!(err.contains("Run 'nakd --help'"), "{err}");

    let (code, out, _) = run(&["my-app", "--version"]);
    assert_eq!(code, ExitCode::SUCCESS);
    assert_eq!(
        out,
        format!(
            "my-app (nakd {})
",
            env!("CARGO_PKG_VERSION")
        )
    );
    let (_, help, _) = run(&["my-app", "--help"]);
    assert!(help.starts_with("my-app (nakd "), "{help}");
    assert!(
        help.contains(
            "
  my-app [options] <dir | file.nak>
"
        ),
        "{help}"
    );
}

#[test]
fn an_app_strips_a_flag_of_the_app_before_run_and_nakd_reads_the_rest() {
    let args = ["my-app", "--theme", "dark", "./missing-folder", "--key", "dev.key"];
    let (code, _, err) = run(&args);
    assert_eq!(code, ExitCode::from(USAGE_EXIT_CODE));
    assert!(err.contains("unknown option '--theme'"), "{err}");

    let mut stripped = args.to_vec();
    let at = stripped.iter().position(|&arg| arg == "--theme").unwrap();
    stripped.drain(at..at + 2);
    let (code, _, err) = run(&stripped);
    assert_eq!(code, ExitCode::FAILURE);
    assert!(err.contains("cannot read ./missing-folder"), "{err}");
}

fn run(args: &[impl AsRef<OsStr>]) -> (ExitCode, String, String) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_on(
        &SERVE,
        args.iter().map(|arg| arg.as_ref().to_owned()),
        Router::new(),
        &mut Console {
            out: &mut out,
            err: &mut err,
            has_out_colors: false,
            has_err_colors: false,
        },
    );
    (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

fn parse(args: &[&str]) -> Result<Action<ServeOptions>, String> {
    parse_options(args.iter().map(OsString::from).collect())
}
