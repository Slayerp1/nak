#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| nakd::fuzz::play_upstream_response(data));
