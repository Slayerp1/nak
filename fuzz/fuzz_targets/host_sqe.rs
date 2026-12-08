#![no_main]

// `nak-host` builds a binary, so the Pass 0 capture of `Sqe`s compiles here from source. `GuestArena` reads a slice of
// the Host here, with the readable sections of `find_readable` in `sandbox.rs`.
#[allow(dead_code)]
#[path = "../../nak-host/src/layout"]
mod layout {
    pub(crate) mod sqe;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) enum LayoutError {
        InvalidSqeList {
            sqe_offset: u32,
            sqe_count: u32,
        },
        InvalidSqe {
            index: usize,
            op: u16,
            reason: sqe::SqeRefusal,
        },
        SqeBytesOverflow,
    }
}

mod sandbox {
    use nak_abi::nak_file::{NakHeader, SectionLayout};
    use nak_abi::queue::{MAX_SQES, Sqe};

    pub(crate) struct GuestArena<'a> {
        bytes: &'a [u8],
        layout: SectionLayout,
        host_input_bytes: u32,
    }

    pub(crate) struct AppendError;

    impl<'a> GuestArena<'a> {
        pub(crate) fn from_slice(bytes: &'a [u8], header: &NakHeader) -> Self {
            let layout = SectionLayout::from_header(header).expect("a valid header");
            Self {
                bytes,
                layout,
                host_input_bytes: 0,
            }
        }

        pub(crate) fn with_host_input_bytes(self, host_input_bytes: u32) -> Self {
            Self {
                host_input_bytes,
                ..self
            }
        }

        pub(crate) fn calculate_readable_tail(&self, frame_bytes_used: u32) -> u32 {
            let tail = u64::from(frame_bytes_used) + u64::from(self.host_input_bytes);
            tail.min(u64::from(self.layout.frame_arena_size)) as u32
        }

        pub(crate) fn read_sqes(&self, offset: u32, count: u32, readable_tail: u32, out: &mut Vec<Sqe>) -> bool {
            out.clear();
            let len = count.saturating_mul(size_of::<Sqe>() as u32);
            let is_valid = offset & 7 == 0 && count <= MAX_SQES && self.is_readable(offset, len, readable_tail);
            if is_valid {
                let start = offset as usize;
                let bytes = &self.bytes[start..start + len as usize];
                out.extend(
                    bytes
                        .chunks_exact(size_of::<Sqe>())
                        .map(bytemuck::pod_read_unaligned::<Sqe>),
                );
            }
            is_valid
        }

        pub(crate) fn is_readable(&self, offset: u32, len: u32, readable_tail: u32) -> bool {
            let l = &self.layout;
            let tail = readable_tail.min(l.frame_arena_size);
            let tail_offset = l.frame_arena_offset + l.frame_arena_size - tail;
            is_inside(offset, len, l.rodata_offset, l.rodata_size)
                || is_inside(offset, len, l.data_offset, l.data_bss_size)
                || is_inside(offset, len, tail_offset, tail)
                || is_inside(offset, len, l.heap_offset, l.heap_size)
        }

        pub(crate) fn is_heap(&self, offset: u32, len: u32) -> bool {
            is_inside(offset, len, self.layout.heap_offset, self.layout.heap_size)
        }

        pub(crate) fn append_slice(
            &self,
            offset: u32,
            len: u32,
            readable_tail: u32,
            max_out: usize,
            out: &mut Vec<u8>,
        ) -> Result<(), AppendError> {
            if !self.is_readable(offset, len, readable_tail) || out.len() + len as usize > max_out {
                return Err(AppendError);
            }
            out.extend_from_slice(&self.bytes[offset as usize..(offset + len) as usize]);
            Ok(())
        }
    }

    fn is_inside(offset: u32, len: u32, start: u32, size: u32) -> bool {
        let end = u64::from(offset) + u64::from(len);
        offset >= start && end <= u64::from(start) + u64::from(size)
    }
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    layout::sqe::fuzz::play_sqes(data);
});
