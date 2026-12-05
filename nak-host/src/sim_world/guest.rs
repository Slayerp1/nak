//! The two guests of `SimWorld`. `SdkGuest` runs the real `nak_sdk` on the CPU of the Host over a buffer that stands
//! for its memory, through the real Pass 0 capture, `GuestNet` and input region. `RawGuest` submits raw `Sqe`s to a
//! second `GuestNet`, as a C or Zig guest would.

use std::time::Instant;

use crate::console::ConsoleLog;
use crate::input_region::{Completion, InputQueue, write_input_region};
use crate::layout::{CacheAlignedElement, SqeList, capture_sqes};
use crate::net::CallResult;
use crate::sandbox::GuestArena;
use crate::sandbox::test_support::test_header;
use crate::view::{CallOrigin, GuestNet, RequestLog};
use nak_abi::frame::{FrameContext, HOST_INPUT_ALIGN, MAX_HOST_INPUT_DIVISOR};
use nak_abi::nak_file::{NakHeader, OS_PAGE_SIZE, SectionLayout};
use nak_abi::queue::{MAX_SQES, Sqe};

pub(super) const SDK_SQE_REFUSED: &str = "an Sqe of the SDK failed Pass 0";
pub(super) const SDK_REQUEST_ERROR: &str = "honest SDK use raised a RequestError";
pub(super) const WRITEBACK_OUT_OF_STEP: &str =
    "GuestNet held other unary writeback bytes than the bodies a frame carries";

const FRAME_ARENA_BYTES: u32 = 4 * 1024 * 1024;
const HEAP_BYTES: u32 = 24 * 1024 * 1024;
const DATA_BYTES: u32 = 256 * 1024;
const SQE_BYTES: u32 = size_of::<Sqe>() as u32;
const _: () = assert!(DATA_BYTES >= MAX_SQES * SQE_BYTES);

#[derive(Clone, Copy, Debug)]
pub(super) struct FrameOutput {
    pub(super) output_flags: u32,
    pub(super) wake_at_us: u64,
    pub(super) sqes: usize,
    pub(super) cqes: u32,
}

/// A guest of `nak_sdk` over guest memory held in a buffer of the Host. Its frames hand their `Sqe`s to the real
/// `capture_sqes` and `GuestNet::submit`, and the completions of `GuestNet` come back through `write_input_region` and
/// the heap writes a render job makes.
#[rustfmt::skip]
pub(super) struct SdkGuest {
    memory : Vec<CacheAlignedElement>,
    header : NakHeader,
    layout : SectionLayout,
    pub(super) net     : GuestNet,
    pub(super) log     : RequestLog,
    pub(super) console : ConsoleLog,
    sqes   : SqeList,
    input  : Vec<u8>,
    writes : Vec<Completion>,
    queue  : InputQueue,
}

impl SdkGuest {
    /// A guest whose statics of `nak_sdk` start cleared. The caller holds the lock of `SimWorld` over those statics.
    pub(super) fn new(origin: Option<CallOrigin>) -> Self {
        let mut header = test_header(4, 0, DATA_BYTES);
        header.frame_arena_size = FRAME_ARENA_BYTES;
        header.heap_size = HEAP_BYTES.next_multiple_of(OS_PAGE_SIZE);
        let layout = SectionLayout::from_header(&header).expect("a valid header of SimWorld");
        let len = (layout.heap_offset + layout.heap_size) as usize;
        let memory =
            vec![CacheAlignedElement::default(); len.div_ceil(size_of::<CacheAlignedElement>())];
        nak_sdk::host_sim::reset_statics();
        Self {
            memory,
            header,
            layout,
            net: GuestNet::new(origin),
            log: RequestLog::default(),
            console: ConsoleLog::default(),
            sqes: SqeList::default(),
            input: Vec::new(),
            writes: Vec::new(),
            queue: InputQueue::default(),
        }
    }

    /// Runs one visible frame at `timestamp_us`, as a render job and its adoption do. The completions that fit go into
    /// the input region, their bodies into the heap, and the `Sqe`s of the frame go through Pass 0 into `GuestNet`.
    pub(super) fn run_frame(
        &mut self,
        now: Instant,
        timestamp_us: u64,
        render: impl FnOnce(&mut nak_sdk::Ui),
    ) -> FrameOutput {
        let arena_end = self.layout.frame_arena_offset + self.layout.frame_arena_size;
        let budget =
            (self.layout.frame_arena_size / MAX_HOST_INPUT_DIVISOR) & !(HOST_INPUT_ALIGN - 1);
        let mut context = FrameContext {
            timestamp_us,
            ..FrameContext::default()
        };
        write_input_region(
            None,
            &[],
            "",
            Some(&mut self.net),
            &mut self.writes,
            &mut self.queue,
            budget,
            arena_end,
            &mut context,
            &mut self.input,
        );
        check_writeback(&self.net, &self.writes);
        for write in self.writes.drain(..) {
            let at = write.recv_ptr as usize;
            assert!(
                at >= self.layout.heap_offset as usize
                    && at + write.body.len()
                        <= (self.layout.heap_offset + self.layout.heap_size) as usize,
                "a completion writes inside the heap"
            );
            bytes_mut(&mut self.memory)[at..at + write.body.len()].copy_from_slice(&write.body);
        }
        let host_input_bytes = self.input.len() as u32;
        let context = FrameContext {
            frame_arena_offset: self.layout.frame_arena_offset,
            frame_arena_size: self.layout.frame_arena_size,
            heap_offset: self.layout.heap_offset,
            heap_size: self.layout.heap_size,
            host_input_bytes,
            ..context
        };
        let ctx_at = self.layout.frame_arena_offset as usize;
        let input_at = (arena_end - host_input_bytes) as usize;
        let memory = bytes_mut(&mut self.memory);
        memory[ctx_at..ctx_at + size_of::<FrameContext>()]
            .copy_from_slice(bytemuck::bytes_of(&context));
        memory[input_at..input_at + self.input.len()].copy_from_slice(&self.input);
        let base = memory.as_mut_ptr();
        nak_sdk::host_sim::set_guest_memory(base.expose_provenance());
        let ctx = base.wrapping_add(ctx_at).cast::<FrameContext>();
        // @SAFETY ctx points at the FrameContext written above inside the buffer of guest memory, which lives across the
        // call, and the lock of SimWorld keeps every other user of the statics of the SDK out
        unsafe { nak_sdk::run_frame(ctx, |_, ui| render(ui)) };
        let memory = bytes_mut(&mut self.memory);
        let mut context: FrameContext =
            bytemuck::pod_read_unaligned(&memory[ctx_at..ctx_at + size_of::<FrameContext>()]);
        let mut published = [Sqe::default(); MAX_SQES as usize];
        let count = nak_sdk::host_sim::copy_sqe_list(context.sqe_count, &mut published);
        if count > 0 {
            let list_at = self.layout.data_offset as usize;
            let list = bytemuck::cast_slice(&published[..count]);
            memory[list_at..list_at + list.len()].copy_from_slice(list);
            context.sqe_offset = self.layout.data_offset;
        }
        let arena = GuestArena::from_slice(bytes(&self.memory), &self.header)
            .with_host_input_bytes(host_input_bytes);
        let readable_tail = arena.calculate_readable_tail(context.frame_bytes_used);
        if capture_sqes(&arena, &context, readable_tail, &mut self.sqes).is_err() {
            panic!("{SDK_SQE_REFUSED}");
        }
        self.net.return_written();
        for entry in self.sqes.iter_mut() {
            if let Err(error) = self
                .net
                .submit(entry, &mut self.log, &mut self.console, true, now)
            {
                panic!("{SDK_REQUEST_ERROR}: {error}");
            }
        }
        self.sqes.clear();
        self.net.start_waiting();
        FrameOutput {
            output_flags: context.output_flags,
            wake_at_us: context.wake_at_us,
            sqes: count,
            cqes: context.cqe_count,
        }
    }

    pub(super) fn finish_call(&mut self, ticket: u64, result: CallResult) -> bool {
        self.net
            .complete(ticket, result, &mut self.log, &mut self.console)
    }
}

pub(super) struct RawGuest {
    pub(super) net: GuestNet,
    pub(super) log: RequestLog,
    console: ConsoleLog,
}

impl RawGuest {
    pub(super) fn new(origin: Option<CallOrigin>) -> Self {
        Self {
            net: GuestNet::new(origin),
            log: RequestLog::default(),
            console: ConsoleLog::default(),
        }
    }

    pub(super) fn submit(
        &mut self,
        sqe: Sqe,
        path: &[u8],
        meta: &[u8],
        body: Vec<u8>,
        now: Instant,
    ) {
        let mut list = SqeList::default();
        list.push_call(sqe, path, meta, body);
        for entry in list.iter_mut() {
            if let Err(error) = self
                .net
                .submit(entry, &mut self.log, &mut self.console, true, now)
            {
                panic!("a raw Sqe of SimWorld raised a RequestError: {error}");
            }
        }
        self.net.start_waiting();
    }

    /// Takes every completion that waits, as the input region of a frame would, and ends their writeback as a returned
    /// render job does.
    pub(super) fn take_completions(&mut self) -> Vec<Completion> {
        let mut taken = Vec::new();
        let count = self.net.completions().len();
        self.net
            .drain_completions(count, |completion| taken.push(completion));
        check_writeback(&self.net, &taken);
        self.net.return_written();
        self.net.start_waiting();
        taken
    }

    pub(super) fn finish_call(&mut self, ticket: u64, result: CallResult) -> bool {
        self.net
            .complete(ticket, result, &mut self.log, &mut self.console)
    }
}

fn check_writeback(net: &GuestNet, writes: &[Completion]) {
    let unary: u64 = (writes.iter())
        .filter(|write| !write.from_stream)
        .map(|write| write.body.len() as u64)
        .sum();
    assert_eq!(net.in_flight_writeback(), unary, "{WRITEBACK_OUT_OF_STEP}");
}

fn bytes(memory: &[CacheAlignedElement]) -> &[u8] {
    bytemuck::cast_slice(memory)
}

fn bytes_mut(memory: &mut [CacheAlignedElement]) -> &mut [u8] {
    bytemuck::cast_slice_mut(memory)
}
