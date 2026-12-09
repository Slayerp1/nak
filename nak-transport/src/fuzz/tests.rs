use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::{env, fs};

use super::*;

const CORPUS_VARIABLE: &str = "NAK_FUZZ_CORPUS";

type FuzzTarget<'a> = (&'a str, &'a dyn Fn(&[u8]));

#[test]
fn every_corpus_input_passes_the_fuzz_targets_of_nak_transport() {
    replay_corpus(&[
        ("delegation", &check_delegation),
        ("update_manifest", &check_update_manifest),
        ("mux_single", &play_mux),
        ("mux_pair", &play_mux_pair),
    ]);
}

/// A missing or empty folder fails, so a renamed target is not skipped.
fn replay_corpus(targets: &[FuzzTarget]) {
    let Some(corpus) = env::var_os(CORPUS_VARIABLE) else {
        println!("{CORPUS_VARIABLE} is not set, so the corpus is not replayed");
        return;
    };
    for &(target, check) in targets {
        let folder = Path::new(&corpus).join(target);
        let entries =
            fs::read_dir(&folder).unwrap_or_else(|error| panic!("{} cannot be read: {error}", folder.display()));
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
