use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::{env, fs};

use super::*;

const CORPUS_VARIABLE: &str = "NAK_FUZZ_CORPUS";

type Target<'a> = (&'a str, &'a dyn Fn(&[u8]));

#[test]
fn every_corpus_input_passes_the_fuzz_targets_of_nakd() {
    let core = TcpCore::new();
    replay_corpus(&[
        ("nakd_parse_request", &check_request_head),
        ("nakd_response_reader", &play_upstream_response),
        ("nakd_flags_paths", &check_flags_and_paths),
        ("core_tcp", &|data| core.play(data)),
    ]);
}

/// A missing or empty folder fails, so a renamed target is not skipped.
fn replay_corpus(targets: &[Target]) {
    let Some(corpus) = env::var_os(CORPUS_VARIABLE) else {
        println!("{CORPUS_VARIABLE} is not set, so the corpus is not replayed");
        return;
    };
    for &(target, check) in targets {
        let folder = Path::new(&corpus).join(target);
        let entries = fs::read_dir(&folder)
            .unwrap_or_else(|error| panic!("{} cannot be read: {error}", folder.display()));
        let mut count = 0;
        for entry in entries {
            let path = entry.unwrap().path();
            let data = fs::read(&path).unwrap();
            let outcome = panic::catch_unwind(AssertUnwindSafe(|| check(&data)));
            assert!(outcome.is_ok(), "{target} fails on {}", path.display());
            count += 1;
        }
        assert!(count > 0, "{} is empty", folder.display());
    }
}
