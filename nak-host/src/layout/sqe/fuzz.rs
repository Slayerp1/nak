#![expect(clippy::expect_used, reason = "a fuzz harness reports a finding by panicking")]

use nak_abi::ABI_VERSION;
use nak_abi::frame::FrameContext;
use nak_abi::nak_file::{MIN_FRAME_ARENA_BYTES, NAK_MAGIC, NakHeader, OS_PAGE_BYTES, SectionLayout};
use nak_abi::queue::MAX_SQES;
#[cfg(test)]
use nak_abi::queue::Sqe;
use nak_abi::wire::MAX_SQE_SEND_BYTES_PER_FRAME;

use super::*;

const SECTION_BYTES: u32 = 4 * OS_PAGE_BYTES;
const ARENA_ALIGN: usize = 64;

/// The body of the `host_sqe` fuzz target. The input fills the readable sections of a guest and names a list of `Sqe`s
/// in them. Pass 0 either refuses the frame with an empty list, or copies exactly the bytes each `Sqe` names, within the
/// byte budget of a frame. Returns whether Pass 0 took the list.
pub(crate) fn play_sqes(data: &[u8]) -> bool {
    let [
        count_low,
        count_high,
        place,
        tail_low,
        tail_high,
        input_low,
        input_high,
        rest @ ..,
    ] = data
    else {
        return false;
    };
    let header = build_header();
    let layout = SectionLayout::from_header(&header).expect("a valid header of the fuzz body");
    let len = (layout.heap_offset + layout.heap_size) as usize;
    let mut buffer = vec![0u8; len + ARENA_ALIGN];
    let start = buffer.as_ptr().align_offset(ARENA_ALIGN);
    let memory = &mut buffer[start..start + len];
    let frame_arena_end = layout.frame_arena_offset + layout.frame_arena_size;
    let sections = [
        (layout.rodata_offset, layout.rodata_size),
        (layout.data_offset, layout.data_bss_size),
        (layout.frame_arena_offset, layout.frame_arena_size),
        (layout.heap_offset, layout.heap_size),
    ];
    if !rest.is_empty() {
        for (offset, size) in sections {
            let section = &mut memory[offset as usize..(offset + size) as usize];
            for (at, byte) in section.iter_mut().enumerate() {
                *byte = rest[at % rest.len()];
            }
        }
    }
    let frame_bytes_used = u32::from(u16::from_le_bytes([*tail_low, *tail_high])) * 8;
    let budget = layout.frame_arena_size / 4;
    let host_input_bytes = (u32::from(u16::from_le_bytes([*input_low, *input_high])) * 8).min(budget);
    let sqe_offset = match place % 4 {
        0 => layout.data_offset,
        1 => layout.rodata_offset,
        2 => frame_arena_end.saturating_sub(frame_bytes_used),
        _ => layout.heap_offset + u32::from(*place) * 8,
    };
    let sqe_count = u16::from_le_bytes([*count_low, *count_high]) % (MAX_SQES as u16 + 2);
    let context = FrameContext {
        sqe_offset,
        sqe_count,
        frame_bytes_used,
        ..FrameContext::default()
    };
    let memory = &*memory;
    let arena = GuestArena::from_slice(memory, &header).with_host_input_bytes(host_input_bytes);
    let readable_tail = arena.calculate_readable_tail(frame_bytes_used);
    let mut list = SqeList::default();
    if let Err(error) = capture_sqes(&arena, &context, readable_tail, &mut list) {
        assert!(list.is_empty(), "a refused frame leaves no Sqe behind");
        let is_unnamed = matches!(
            error,
            LayoutError::InvalidSqe {
                reason: SqeRefusal::Unnamed,
                ..
            }
        );
        assert!(!is_unnamed, "a refused request names the rule it breaks");
        return false;
    }
    let mut sent = 0u64;
    for entry in list.iter_mut() {
        let sqe = entry.sqe;
        let [path_len, meta_len] = calculate_copied_lens(&sqe);
        let send_len = if sends_request(&sqe) { sqe.send_len as usize } else { 0 };
        let copies = [
            (sqe.path_offset, path_len, entry.path),
            (sqe.meta_offset, meta_len, entry.meta),
            (sqe.send_offset, send_len, &entry.body[..]),
        ];
        for (ptr, len, copied) in copies {
            assert_eq!(copied.len(), len, "a copy holds the length its Sqe names");
            let source = &memory[ptr as usize..ptr as usize + len];
            assert_eq!(copied, source, "a copy holds the bytes its Sqe names");
            sent += len as u64;
        }
    }
    assert!(
        sent <= u64::from(MAX_SQE_SEND_BYTES_PER_FRAME),
        "the copies of a frame stay within its byte budget"
    );
    true
}

#[cfg(test)]
pub(crate) fn find_layout() -> SectionLayout {
    SectionLayout::from_header(&build_header()).expect("a valid header of the fuzz body")
}

#[cfg(test)]
pub(crate) fn build_input(sqes: &[Sqe], bytes: &[u8]) -> Vec<u8> {
    let mut input = vec![0; 7];
    input[..2].copy_from_slice(&(sqes.len() as u16).to_le_bytes());
    input.extend_from_slice(bytemuck::cast_slice(sqes));
    input.extend_from_slice(bytes);
    input
}

fn build_header() -> NakHeader {
    NakHeader {
        magic: NAK_MAGIC,
        abi_version: ABI_VERSION,
        code_size: 4,
        rodata_size: SECTION_BYTES,
        data_size: SECTION_BYTES,
        stack_size: OS_PAGE_BYTES,
        frame_arena_size: MIN_FRAME_ARENA_BYTES,
        heap_size: SECTION_BYTES,
        ..bytemuck::Zeroable::zeroed()
    }
}
