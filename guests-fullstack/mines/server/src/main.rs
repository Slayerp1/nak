#![forbid(unsafe_code)]

#[path = "../../shared/proto.rs"]
#[allow(dead_code)]
mod proto;

#[path = "../../../studio/server/src/flags.rs"]
mod flags;

#[path = "../../../studio/server/src/limits.rs"]
mod limits;

mod games;

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use nakd::{Reply, Router};

use crate::flags::take_flag_value;
use crate::games::Games;
use crate::proto::{BEST_PATH, FINISH_PATH, NAME_PATH, NEW_PATH, SIZE_PARAM};

const DATA_FLAG: &str = "--data";
const SEED_FLAG: &str = "--seed";
const USAGE: &str = "mines-server: the games and best times of Mines, the backend of nakd --upstream.\n\
                     \n\
                     USAGE\n\
                       mines-server --data <dir> --listen <addr> [--seed <n>]\n\
                     \n\
                     MINES OPTIONS\n\
                           --data <dir>     Folder of the database of best times (required)\n\
                           --seed <n>       Places the mines of every game from this seed, for tests\n";

fn main() -> ExitCode {
    let mut args: Vec<OsString> = std::env::args_os().collect();
    let asks_help = args.iter().any(|a| a == "-h" || a == "--help");
    if asks_help {
        print!("{USAGE}\nThe options of the listener follow.\n\n");
    }
    let seed =
        match take_flag_value(&mut args, SEED_FLAG).map(|value| value.to_str().and_then(|text| text.parse().ok())) {
            Some(None) => {
                eprintln!("mines-server: {SEED_FLAG} takes a whole number");
                return ExitCode::from(2);
            }
            seed => seed.flatten(),
        };
    let data_dir = take_flag_value(&mut args, DATA_FLAG);
    // Help and the version open no database
    if asks_help || args.iter().any(|a| a == "-V" || a == "--version") {
        return nakd::run_backend(args, Router::new());
    }
    let Some(data_dir) = data_dir.map(PathBuf::from) else {
        eprintln!("mines-server: {DATA_FLAG} <dir> is required\n\n{USAGE}");
        return ExitCode::from(2);
    };
    match Games::open(&data_dir, seed) {
        Ok(games) => nakd::run_backend(args, create_router(Arc::new(games))),
        Err(error) => {
            eprintln!(
                "mines-server: cannot open the database in {}: {error}",
                data_dir.display()
            );
            ExitCode::FAILURE
        }
    }
}

fn create_router(games: Arc<Games>) -> Router {
    let (new_games, finished_games, named_games) = (Arc::clone(&games), Arc::clone(&games), Arc::clone(&games));
    Router::new()
        .action(NEW_PATH, move |req| {
            Ok(Reply::bytes(new_games.start(
                req.peer_ip(),
                req.body(),
                Instant::now(),
            )?))
        })
        .action(FINISH_PATH, move |req| {
            Ok(Reply::bytes(finished_games.finish(req.body(), Instant::now())?))
        })
        .action(NAME_PATH, move |req| {
            named_games.name(req.body(), Instant::now())?;
            Ok(Reply::bytes(Vec::new()))
        })
        .query(BEST_PATH, move |req| {
            let size = req.query_param(SIZE_PARAM).and_then(|size| size.parse().ok());
            Ok(Reply::bytes(games.read_best(size)?))
        })
}
