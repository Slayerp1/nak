#![no_main]

// `nak-host` builds a binary, so `job.rs` compiles here from source beside the four types of `net` it names.
#[allow(dead_code)]
#[path = "../../nak-host/src/net"]
mod net {
    pub(crate) mod job;

    pub(crate) mod connection {
        #[derive(Copy, Clone, Debug)]
        pub(crate) enum StreamKey {
            Tcp(u32),
        }
    }

    #[derive(Clone, Debug)]
    pub(crate) enum LoadError {
        Truncated,
        NotFound,
        Catalog,
        Protocol(String),
    }

    pub(crate) enum LoadPayload {
        Image(Result<(), LoadError>),
        Symbol(Option<Vec<u8>>),
    }

    pub(crate) struct LoadResult {
        pub(crate) ticket: u64,
        pub(crate) payload: LoadPayload,
    }
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| net::job::fuzz::play_job(data));
