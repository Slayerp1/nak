#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| nak_host::fuzz::read_http_response(data));
