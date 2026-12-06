#![forbid(unsafe_code)]

#[path = "../../shared/proto.rs"]
#[allow(dead_code)]
mod proto;

mod bot;
mod filter;
mod limits;
mod live;
mod studio;

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use nakd::{CONTENT_BYTES, Reply, Router};

use crate::bot::BotMode;
use crate::filter::Filter;
use crate::live::{Limits, Live};
use crate::proto::{LIVE_PATH, WRITE_PATH};

const BUILTIN_WORDS: &str = include_str!("../../words.txt");
const DATA_FLAG: &str = "--data";
const APP_FLAG: &str = "--app";
const WORDS_FLAG: &str = "--words";
const BOT_FLAG: &str = "--bot";
const STUDIOS_PER_IP_FLAG: &str = "--studios-per-ip";
const WRITES_PER_SECOND_FLAG: &str = "--writes-per-second";
const DEFAULT_STUDIOS_PER_IP: u32 = 8;
const DEFAULT_WRITES_PER_SECOND: u32 = 40;
const CONNECTIONS_PER_IP_FLAG: &str = "--max-connections-per-ip";
const CONNECTIONS_PER_IP: &str = "16";
const SAVE_EVERY: Duration = Duration::from_millis(500);
const RESET_CHECK_EVERY: Duration = Duration::from_millis(250);
const SWEEP_EVERY: Duration = Duration::from_secs(1);
const USAGE: &str = "studio-server: the shared stream studio, nakd with the studio routes.\n\
                     \n\
                     USAGE\n\
                       studio-server --data <dir> [nakd options] <studio.nak>\n\
                       studio-server --data <dir> --app <slug> [nakd options] <folder>\n\
                       studio-server reset --data <dir>\n\
                     \n\
                     STUDIO OPTIONS\n\
                           --data <dir>                Folder that keeps the state of the studio across restarts (required)\n\
                           --app <slug>                Serve the studio as the app <slug> of a folder of apps\n\
                           --words <file>              Word list file for the text filter (defaults to built-in words.txt)\n\
                           --bot <mode>                Bot mode: cycle (default), calm, angry, chaos, storm, or storm:<rate>\n\
                           --studios-per-ip <N>        Open studios per IP address (default: 8)\n\
                           --writes-per-second <N>     Writes per second per IP address, with bursts of twice that (default: 40)\n\
                     \n\
                     COMMANDS\n\
                       reset               Clear the studio and its saved state, also on a running server\n";

fn main() -> ExitCode {
    let mut args: Vec<OsString> = std::env::args_os().collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print!("{USAGE}\nThe nakd options follow.\n\n");
    }
    let is_reset = args.get(1).is_some_and(|a| a == "reset");
    if is_reset {
        args.remove(1);
    }
    let data_dir = match take_flag_value(&mut args, DATA_FLAG) {
        Some(dir) => PathBuf::from(dir),
        None if args
            .iter()
            .any(|a| a == "-h" || a == "--help" || a == "-V" || a == "--version") =>
        {
            return nakd::run(args, Router::new());
        }
        None => {
            eprintln!("studio-server: {DATA_FLAG} <dir> is required\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    if is_reset {
        return run_reset(&data_dir);
    }
    if !args.iter().any(|a| a == CONNECTIONS_PER_IP_FLAG) {
        args.insert(1, CONNECTIONS_PER_IP.into());
        args.insert(1, CONNECTIONS_PER_IP_FLAG.into());
    }
    let bot_mode = match read_bot_mode(&mut args) {
        Ok(mode) => mode,
        Err(message) => {
            eprintln!("studio-server: {message}");
            return ExitCode::from(2);
        }
    };
    let limits = match read_limits(&mut args) {
        Ok(limits) => limits,
        Err(message) => {
            eprintln!("studio-server: {message}");
            return ExitCode::from(2);
        }
    };
    let words = match read_words(&mut args) {
        Ok(words) => words,
        Err(message) => {
            eprintln!("studio-server: {message}");
            return ExitCode::FAILURE;
        }
    };
    let live = match Live::open(data_dir.clone(), Filter::from_list(&words), limits) {
        Ok(live) => Arc::new(live),
        Err(error) => {
            eprintln!(
                "studio-server: cannot open the data folder {}: {error}",
                data_dir.display()
            );
            return ExitCode::FAILURE;
        }
    };
    let slug = take_flag_value(&mut args, APP_FLAG).map(|slug| slug.to_string_lossy().into_owned());
    start_background_work(&live, bot_mode);
    let routes = create_router(live);
    match slug {
        Some(slug) => nakd::run(args, Router::new().app(&slug, routes)),
        None => nakd::run(args, routes),
    }
}

fn create_router(live: Arc<Live>) -> Router {
    let snapshot_live = Arc::clone(&live);
    let write_live = Arc::clone(&live);
    Router::new()
        .query("/", move |_req| {
            Ok(Reply::new(CONTENT_BYTES, snapshot_live.create_snapshot()))
        })
        .action(WRITE_PATH, move |req| {
            write_live.write_from_visitor(req.peer_ip(), req.body())?;
            Ok(Reply::bytes(Vec::new()))
        })
        .stream(LIVE_PATH, CONTENT_BYTES, move |req, writer| {
            live.subscribe(req.peer_ip(), writer)
        })
}

fn start_background_work(live: &Arc<Live>, bot_mode: BotMode) {
    let bot_live = Arc::clone(live);
    std::thread::spawn(move || bot::run(bot_live, bot_mode));
    let keeper = Arc::clone(live);
    std::thread::spawn(move || keep_state(&keeper));
    let sweeper = Arc::clone(live);
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(SWEEP_EVERY);
            sweeper.sweep();
        }
    });
}

fn keep_state(live: &Live) {
    let mut since_save = Duration::ZERO;
    loop {
        std::thread::sleep(RESET_CHECK_EVERY);
        if live.apply_reset_request() {
            eprintln!("studio-server: the studio was reset");
        }
        since_save += RESET_CHECK_EVERY;
        if since_save >= SAVE_EVERY {
            since_save = Duration::ZERO;
            if let Err(error) = live.save_if_dirty() {
                eprintln!("studio-server: cannot save the studio: {error}");
            }
        }
    }
}

fn run_reset(data_dir: &Path) -> ExitCode {
    match live::request_reset(data_dir) {
        Ok(true) => {
            println!("The running server reset the studio and cleared its saved state.");
            ExitCode::SUCCESS
        }
        Ok(false) => {
            println!(
                "Cleared the saved state in {}. A running server did not answer within 2 s.",
                data_dir.display()
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("studio-server: cannot reset {}: {error}", data_dir.display());
            ExitCode::FAILURE
        }
    }
}

fn read_bot_mode(args: &mut Vec<OsString>) -> Result<BotMode, String> {
    let Some(value) = take_flag_value(args, BOT_FLAG) else {
        return Ok(BotMode::Cycle);
    };
    let Some(text) = value.to_str() else {
        return Err(format!("{BOT_FLAG} takes UTF-8 text"));
    };
    bot::parse_mode(text)
}

fn read_words(args: &mut Vec<OsString>) -> Result<String, String> {
    let Some(path) = take_flag_value(args, WORDS_FLAG) else {
        return Ok(BUILTIN_WORDS.to_string());
    };
    let path = PathBuf::from(path);
    fs::read_to_string(&path).map_err(|error| format!("cannot read word list {}: {error}", path.display()))
}

fn read_limits(args: &mut Vec<OsString>) -> Result<Limits, String> {
    let studios_per_ip = read_count(args, STUDIOS_PER_IP_FLAG, DEFAULT_STUDIOS_PER_IP)?;
    let writes_per_second = read_count(args, WRITES_PER_SECOND_FLAG, DEFAULT_WRITES_PER_SECOND)?;
    Ok(Limits {
        studios_per_ip: studios_per_ip as usize,
        writes_per_second,
    })
}

fn read_count(args: &mut Vec<OsString>, flag: &str, default: u32) -> Result<u32, String> {
    let Some(value) = take_flag_value(args, flag) else {
        return Ok(default);
    };
    match value.to_str().and_then(|text| text.parse::<u32>().ok()) {
        Some(count) if count > 0 => Ok(count),
        _ => Err(format!("{flag} takes a whole number above 0")),
    }
}

fn take_flag_value(args: &mut Vec<OsString>, flag: &str) -> Option<OsString> {
    let at = args.iter().position(|a| a == flag)?;
    if at + 1 >= args.len() {
        args.remove(at);
        return None;
    }
    let value = args.remove(at + 1);
    args.remove(at);
    Some(value)
}
