#![no_main]

// `nak-host` builds a binary, so its address module compiles here from its source file.
#[allow(dead_code)]
#[path = "../../nak-host/src/net"]
mod net {
    pub(crate) mod address;
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| net::address::fuzz::check_address(data));
