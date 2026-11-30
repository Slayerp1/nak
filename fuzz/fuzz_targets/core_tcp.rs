#![no_main]

use std::sync::LazyLock;

use nakd::fuzz::TcpCore;

static CORE: LazyLock<TcpCore> = LazyLock::new(TcpCore::new);

libfuzzer_sys::fuzz_target!(|data: &[u8]| CORE.play(data));
