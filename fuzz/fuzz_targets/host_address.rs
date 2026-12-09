#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| nak_host::fuzz::check_address(data));
