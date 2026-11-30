#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| nak_abi::fuzz::check_wire_headers(data));
