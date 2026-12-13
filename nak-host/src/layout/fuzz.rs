#[cfg(test)]
use nak_abi::nak_file::NakHeader;
use nak_abi::nak_file::SectionLayout;

use super::*;
use crate::sandbox::guest_programs::test_header;
use crate::scale::{MAX_SCALE_PERMILLE, MIN_SCALE_PERMILLE};

const MAX_ARENA_BYTES: usize = 4 << 20;
const ARENA_ALIGN: usize = 64;
const PRIMITIVE_CAPACITY: usize = 1024;
const WRITE_HEADER_BYTES: usize = 6;
const PENDING_PATH: EncodedId = EncodedId {
    entry: [0; 2],
    generation: 1 << 63 | 1,
};

pub(crate) fn play_pass0(data: &[u8]) -> bool {
    let Some((head, mut writes)) = data.split_first_chunk::<30>() else {
        return false;
    };
    let word = |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
    let half = |at: usize| u16::from_le_bytes([head[at], head[at + 1]]);
    let viewport = [half(0), half(2)];
    let scale_permille = half(4).clamp(MIN_SCALE_PERMILLE, MAX_SCALE_PERMILLE);
    let mut header = test_header(word(6), word(10), word(14));
    header.bss_size = word(18);
    header.frame_arena_size = word(22);
    header.heap_size = word(26);
    let Ok(layout) = SectionLayout::from_header(&header) else {
        return false;
    };
    let len = layout.heap_offset as usize + layout.heap_size as usize;
    if len > MAX_ARENA_BYTES {
        return false;
    }
    let mut buffer = vec![0u8; len + ARENA_ALIGN];
    let start = buffer.as_ptr().align_offset(ARENA_ALIGN);
    let memory = &mut buffer[start..start + len];
    while let Some((write, rest)) = writes.split_first_chunk::<WRITE_HEADER_BYTES>() {
        let offset = u32::from_le_bytes([write[0], write[1], write[2], write[3]]) as usize;
        let (bytes, tail) = rest.split_at(rest.len().min(usize::from(u16::from_le_bytes([write[4], write[5]]))));
        if let Some(target) = memory.get_mut(offset..offset + bytes.len()) {
            target.copy_from_slice(bytes);
        }
        writes = tail;
    }
    let arena = GuestArena::from_slice(memory, &header);
    let mut frame = CapturedFrame::default();
    let mut images = EncodedImages::default();
    images.start_frame(0);
    if (frame.capture_and_validate_pass0(&arena, viewport, &mut images, &mut SqeList::default())).is_err() {
        return false;
    }
    let mut solver = LayoutSolver::new();
    solver.set_scale(scale_permille);
    solver.swap_frame(&mut frame);
    solver.bind_path_pictures(|_| (PENDING_PATH, 0));
    let mut primitives = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let [view_w, view_h] = viewport.map(i32::from);
    solver.solve(
        ClipRect::from_viewport(0, 0, view_w, view_h),
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut primitives,
    );
    true
}

#[cfg(test)]
pub(crate) fn build_pass0_input(viewport: [u16; 2], scale_permille: u16, header: &NakHeader, arena: &[u8]) -> Vec<u8> {
    let sizes = [
        header.code_size,
        header.rodata_size,
        header.data_size,
        header.bss_size,
        header.frame_arena_size,
        header.heap_size,
    ];
    let mut input: Vec<u8> = (viewport.into_iter().chain([scale_permille]))
        .flat_map(u16::to_le_bytes)
        .chain(sizes.into_iter().flat_map(u32::to_le_bytes))
        .collect();
    let mut at = 0;
    while at < arena.len() {
        let Some(start) = arena[at..].iter().position(|&byte| byte != 0).map(|skip| at + skip) else {
            break;
        };
        let end = (start + usize::from(u16::MAX)).min(arena.len());
        let end = (start..end)
            .step_by(16)
            .find(|&from| arena[from..(from + 16).min(end)].iter().all(|&byte| byte == 0))
            .unwrap_or(end);
        input.extend((start as u32).to_le_bytes());
        input.extend(((end - start) as u16).to_le_bytes());
        input.extend(&arena[start..end]);
        at = end;
    }
    input
}
