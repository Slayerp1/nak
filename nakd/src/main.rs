#![forbid(unsafe_code)]
#![warn(clippy::indexing_slicing)]

use std::env;
use std::process::ExitCode;

use nakd::Router;

fn main() -> ExitCode {
    nakd::run(env::args_os(), Router::new())
}
