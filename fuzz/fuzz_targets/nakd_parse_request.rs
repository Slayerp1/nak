#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| nakd::fuzz::check_request_head(data));
