#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| nak_transport::fuzz::play_mux_pair(data));
