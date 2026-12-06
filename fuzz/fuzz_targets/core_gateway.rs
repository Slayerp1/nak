#![no_main]

use std::sync::LazyLock;

use nakd::fuzz::GatewayCore;

static CORE: LazyLock<GatewayCore> = LazyLock::new(GatewayCore::new);

libfuzzer_sys::fuzz_target!(|data: &[u8]| CORE.play(data));
