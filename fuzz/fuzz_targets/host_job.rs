#![no_main]

// `nak-host` builds a binary, so `job.rs` compiles here from source beside the types of `net` and `pins` it names.
#[allow(dead_code)]
#[path = "../../nak-host/src/net"]
mod net {
    pub(crate) mod job;
    pub(crate) mod utf8;

    use std::time::{Duration, Instant};

    use bytes::Bytes;

    pub(crate) use utf8::{MAX_UTF8_BYTES, find_whole_len};

    pub(crate) mod connection {
        #[derive(Copy, Clone, Debug, PartialEq, Eq)]
        pub(crate) enum StreamKey {
            Tcp(u32),
        }

        impl StreamKey {
            pub(crate) fn transport(self) -> nak_transport::Transport {
                nak_transport::Transport::Tcp
            }
        }
    }

    #[derive(Clone, Debug)]
    pub(crate) enum LoadError {
        Truncated,
        NotFound,
        Protocol(String),
    }

    #[rustfmt::skip]
    #[derive(Clone, Debug)]
    pub(crate) struct CallRequest {
        pub(crate) wire_op      : u8,
        pub(crate) flags        : u16,
        pub(crate) instance     : u64,
        pub(crate) slug         : String,
        pub(crate) path         : Bytes,
        pub(crate) meta         : Vec<u8>,
        pub(crate) body         : Bytes,
        pub(crate) content_type : u16,
        pub(crate) recv_len     : u32,
        pub(crate) timeout      : Duration,
        pub(crate) deadline     : Instant,
    }

    #[rustfmt::skip]
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub(crate) struct CallResult {
        pub(crate) outcome       : u8,
        pub(crate) code          : u32,
        pub(crate) content_type  : u16,
        pub(crate) body_len_hint : u32,
        pub(crate) flags         : u16,
        pub(crate) body          : Vec<u8>,
        pub(crate) rtt_us        : u64,
    }

    impl CallResult {
        pub(crate) fn fail(code: u32) -> Self {
            Self {
                outcome: nak_abi::queue::CQE_OUTCOME_TRANSPORT_ERROR,
                code,
                body_len_hint: u32::MAX,
                ..Self::default()
            }
        }
    }
}

#[allow(dead_code)]
mod pins {
    #[derive(Copy, Clone, Debug, PartialEq, Eq)]
    pub(crate) struct HostPin {
        pub(crate) genesis: [u8; 32],
        pub(crate) pinned_at: u64,
    }
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| net::job::fuzz::play_job(data));
