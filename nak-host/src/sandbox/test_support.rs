//! Signed test images, a mini `rv32im` assembler and runs of one program on both engines, shared by the host tests.

#![cfg_attr(
    not(test),
    allow(
        dead_code,
        unused_imports,
        reason = "a fuzz build uses the signing helpers and the runs of one program only"
    )
)]
#![expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a test or a fuzz body reports a finding by panicking"
)]

use std::env;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::mem::offset_of;

use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};

pub(crate) use super::interpreter::{A0, A7, EBREAK, ECALL, RA, UNIMP};
use super::interpreter::{Cpu, OP_AUIPC, OP_BRANCH, OP_IMM, OP_JAL, OP_JALR, OP_LOAD, OP_LUI, OP_REG, OP_STORE};
#[cfg(all(target_arch = "x86_64", not(miri)))]
use super::jit::NativeCode;
use super::{GuestFault, MmuSandbox, VerifiedNak, verify_nak};
use crate::layout::TEXT_INPUT_LEAF;
use nak_abi::ABI_VERSION;
use nak_abi::element::{LEAF_KIND_MASK, UiElement};
use nak_abi::frame::{
    FRAME_ELEMENTS_OFFSET, FRAME_INPUT_TEXT_EDITED, FRAME_OUTPUT_HOLD, FRAME_OUTPUT_HOVER_WAKE,
    FRAME_OUTPUT_REQUEST_REDRAW, FrameContext,
};
use nak_abi::nak_file::{
    MIN_FRAME_ARENA_BYTES, NAK_MAGIC, NakHeader, OS_PAGE_BYTES, SIG_DOMAIN, SIGNED_HEADER_BYTES, SYM_HASH_BYTES,
    SectionLayout, TLV_TAG_DESCRIPTION, TLV_TAG_KEY_CHAIN, TLV_TAG_PREFETCH_ROUTE, TLV_TAG_SYM_HASH, TLV_TAG_TITLE,
};
use nak_abi::queue::{OP_CANCEL, OP_LOG_ERROR, OP_LOG_INFO, OP_LOG_WARNING, OP_NAVIGATE_ROUTE, OP_QUERY, Sqe};
use nak_pack::{PublisherKeyFile, build_rotated_key_file, parse_publisher_key_file};

pub(crate) const TEST_KEY: [u8; 32] = [0x15; 32];
pub(crate) const DATA_PICTURE: u32 = 1;
pub(crate) const RODATA_PICTURE: u32 = 2;
/// An ext word that the frame builders replace with the guest address of the title, the target of a link.
pub(crate) const TITLE_ADDRESS: u32 = 0xFFFF_FFF0;
pub(crate) const DOOM_IMAGE_VARIABLE: &str = "NAK_DOOM_IMAGE";
const HEADER_BYTES: usize = size_of::<NakHeader>();
const FIELD_STEPS_FLAG: i32 = 28;
const FIELD_STEPS_TABLE: usize = 32;
const STATIC_FIELD_BYTES: usize = 16;

// Mini `rv32im` assembler, cross-checked against LLVM golden words in `interpreter::tests`.
pub(crate) const ZERO: usize = 0;
pub(crate) const T0: usize = 5;
pub(crate) const T1: usize = 6;
pub(crate) const T2: usize = 7;
pub(crate) const S0: usize = 8;
pub(crate) const S1: usize = 9;
pub(crate) const A1: usize = 11;
pub(crate) const A2: usize = 12;
pub(crate) const A3: usize = 13;
pub(crate) const A4: usize = 14;
pub(crate) const A5: usize = 15;
pub(crate) const A6: usize = 16;
pub(crate) const S2: usize = 18;
pub(crate) const S3: usize = 19;
pub(crate) const S4: usize = 20;
pub(crate) const S5: usize = 21;
pub(crate) const S6: usize = 22;
pub(crate) const S7: usize = 23;
pub(crate) const S8: usize = 24;
pub(crate) const S9: usize = 25;
pub(crate) const S10: usize = 26;
pub(crate) const S11: usize = 27;
pub(crate) const T3: usize = 28;
pub(crate) const T4: usize = 29;

pub(crate) type Op = (u32, u32);
// R-type `(funct7, funct3)`.
pub(crate) const ADD: Op = (0x00, 0);
pub(crate) const SUB: Op = (0x20, 0);
pub(crate) const SLL: Op = (0x00, 1);
pub(crate) const SLT: Op = (0x00, 2);
pub(crate) const SLTU: Op = (0x00, 3);
pub(crate) const XOR: Op = (0x00, 4);
pub(crate) const SRL: Op = (0x00, 5);
pub(crate) const SRA: Op = (0x20, 5);
pub(crate) const OR: Op = (0x00, 6);
pub(crate) const AND: Op = (0x00, 7);
pub(crate) const MUL: Op = (0x01, 0);
pub(crate) const MULH: Op = (0x01, 1);
pub(crate) const MULHSU: Op = (0x01, 2);
pub(crate) const MULHU: Op = (0x01, 3);
pub(crate) const DIV: Op = (0x01, 4);
pub(crate) const DIVU: Op = (0x01, 5);
pub(crate) const REM: Op = (0x01, 6);
pub(crate) const REMU: Op = (0x01, 7);
// I-type `(opcode, funct3)`; `SRAI` also needs `0x400` in its immediate.
pub(crate) const ADDI: Op = (OP_IMM, 0);
pub(crate) const SLLI: Op = (OP_IMM, 1);
pub(crate) const SLTI: Op = (OP_IMM, 2);
pub(crate) const SLTIU: Op = (OP_IMM, 3);
pub(crate) const XORI: Op = (OP_IMM, 4);
pub(crate) const SRLI: Op = (OP_IMM, 5);
pub(crate) const SRAI: Op = (OP_IMM, 5);
pub(crate) const ORI: Op = (OP_IMM, 6);
pub(crate) const ANDI: Op = (OP_IMM, 7);
pub(crate) const LB: Op = (OP_LOAD, 0);
pub(crate) const LH: Op = (OP_LOAD, 1);
pub(crate) const LW: Op = (OP_LOAD, 2);
pub(crate) const LBU: Op = (OP_LOAD, 4);
pub(crate) const LHU: Op = (OP_LOAD, 5);
pub(crate) const JALR: Op = (OP_JALR, 0);
// S-type / B-type `funct3`, U-type opcodes.
pub(crate) const SB: u32 = 0;
pub(crate) const SH: u32 = 1;
pub(crate) const SW: u32 = 2;
pub(crate) const BEQ: u32 = 0;
pub(crate) const BNE: u32 = 1;
pub(crate) const BLT: u32 = 4;
pub(crate) const BGE: u32 = 5;
pub(crate) const BLTU: u32 = 6;
pub(crate) const BGEU: u32 = 7;
pub(crate) const LUI: u32 = OP_LUI;
pub(crate) const AUIPC: u32 = OP_AUIPC;
pub(crate) const NOP: u32 = 0x0000_0013;
pub(crate) const FLW_FT0_A0: u32 = 0x0005_2007;

pub(crate) fn test_header(code_size: u32, rodata_size: u32, data_size: u32) -> NakHeader {
    NakHeader {
        magic: NAK_MAGIC,
        abi_version: ABI_VERSION,
        code_size,
        rodata_size,
        data_size,
        stack_size: OS_PAGE_BYTES,
        frame_arena_size: MIN_FRAME_ARENA_BYTES,
        pubkey: SigningKey::from_bytes(&TEST_KEY).verifying_key().to_bytes(),
        ..bytemuck::Zeroable::zeroed()
    }
}

/// Sets `header.heap_size` on `image` and re-signs it.
pub(crate) fn set_heap_size(image: &mut [u8], heap_size: u32) {
    let mut header: NakHeader = bytemuck::pod_read_unaligned(&image[..size_of::<NakHeader>()]);
    header.heap_size = heap_size.next_multiple_of(OS_PAGE_BYTES);
    image[..size_of::<NakHeader>()].copy_from_slice(bytemuck::bytes_of(&header));
    resign(image);
}

/// Writes the signature over the signed message of `image` as `nak-pack` does, also for a header the Host rejects,
/// as the owner of a hostile key would. The payload is the code, `.rodata` and `.data` the header names, cut at the end
/// of a shorter image, and the bytes after it are the trailing TLV.
pub(crate) fn resign(image: &mut [u8]) {
    resign_with(image, &TEST_KEY);
}

pub(crate) fn resign_with(image: &mut [u8], key: &[u8; 32]) {
    let header: NakHeader = bytemuck::pod_read_unaligned(&image[..HEADER_BYTES]);
    let sections = header.code_size as u64 + header.rodata_size as u64 + header.data_size as u64;
    let rest = &image[HEADER_BYTES..];
    let (payload, trailing_tlv) = rest.split_at(sections.min(rest.len() as u64) as usize);
    let message = [
        &SIG_DOMAIN[..],
        &image[..SIGNED_HEADER_BYTES],
        &Sha256::digest(payload)[..],
        trailing_tlv,
    ]
    .concat();
    let signature = SigningKey::from_bytes(key).sign(&message);
    image[SIGNED_HEADER_BYTES..HEADER_BYTES].copy_from_slice(&signature.to_bytes());
}

/// An empty description leaves its record out.
pub(crate) fn build_listed_image(key: &[u8; 32], app_id: u8, title: &str, description: &str) -> Vec<u8> {
    let payload = ret().to_le_bytes();
    let mut header = test_header(payload.len() as u32, 0, 0);
    header.pubkey = SigningKey::from_bytes(key).verifying_key().to_bytes();
    header.app_id = [app_id; 16];
    let mut image = [bytemuck::bytes_of(&header), &payload[..]].concat();
    let records = [(TLV_TAG_TITLE, title), (TLV_TAG_DESCRIPTION, description)];
    for (tag, value) in records.into_iter().filter(|(_, value)| !value.is_empty()) {
        image.extend_from_slice(&tag.to_le_bytes());
        image.extend_from_slice(&(value.len() as u32).to_le_bytes());
        image.extend_from_slice(value.as_bytes());
    }
    resign_with(&mut image, key);
    image
}

pub(crate) fn build_rotated_key(rotations: u8) -> PublisherKeyFile {
    let mut key = parse_publisher_key_file(&TEST_KEY).unwrap();
    for rotation in 0..rotations {
        key = parse_publisher_key_file(&build_rotated_key_file(&key, &[0x40 + rotation; 32]).unwrap()).unwrap();
    }
    key
}

/// Signs `image` again with the key of `key` and its key chain as the last TLV record, when it has one.
pub(crate) fn rotate_image(image: &[u8], key: &PublisherKeyFile) -> Vec<u8> {
    let mut header: NakHeader = bytemuck::pod_read_unaligned(&image[..HEADER_BYTES]);
    header.pubkey = key.identity.active;
    let mut image = [bytemuck::bytes_of(&header), &image[HEADER_BYTES..]].concat();
    if let Some(chain) = key.key_chain() {
        image.extend_from_slice(&TLV_TAG_KEY_CHAIN.to_le_bytes());
        image.extend_from_slice(&(chain.len() as u32).to_le_bytes());
        image.extend_from_slice(chain);
    }
    resign_with(&mut image, &key.seed);
    image
}

pub(crate) fn add_sym_hash(mut image: Vec<u8>, table: &[u8]) -> Vec<u8> {
    image.extend_from_slice(&TLV_TAG_SYM_HASH.to_le_bytes());
    image.extend_from_slice(&(SYM_HASH_BYTES as u32).to_le_bytes());
    image.extend_from_slice(&Sha256::digest(table));
    resign(&mut image);
    image
}

/// The image `NAK_DOOM_IMAGE` names, or `None` with a line on stdout when the variable is not set. A path that cannot be
/// read fails the test, so a typo never turns a DOOM run into a skip.
pub(crate) fn read_doom_image() -> Option<Vec<u8>> {
    let Some(path) = env::var_os(DOOM_IMAGE_VARIABLE) else {
        println!("{DOOM_IMAGE_VARIABLE} is not set, so the doom run is skipped");
        return None;
    };
    let image =
        fs::read(&path).unwrap_or_else(|error| panic!("{DOOM_IMAGE_VARIABLE} names {}: {error}", path.display()));
    Some(image)
}

/// `image` with the empty record that asks a server for the reply of its route, signed again. The image holds records
/// of lower tags only.
pub(crate) fn add_prefetch_record(image: &[u8]) -> Vec<u8> {
    let tag = TLV_TAG_PREFETCH_ROUTE.to_le_bytes();
    let mut image = [image, &tag[..], &0u32.to_le_bytes()[..]].concat();
    resign(&mut image);
    image
}

pub(crate) fn signed_image(header: NakHeader, payload: &[u8]) -> Vec<u8> {
    let mut image = bytemuck::bytes_of(&header).to_vec();
    image.extend_from_slice(payload);
    resign(&mut image);
    image
}

pub(crate) fn counted_loop_image(iterations: u32) -> Vec<u8> {
    sign_code(&[&assemble_counted_loop(iterations)[..], &[ret()]].concat())
}

pub(crate) fn counted_output_loop_image(iterations: u32, output_flags: u32) -> Vec<u8> {
    assert!(output_flags < 2048, "one ADDI holds a 12-bit signed immediate");
    let offset = offset_of!(FrameContext, output_flags) as i32;
    let request = [i(ADDI, T1, ZERO, output_flags as i32), s(SW, A0, T1, offset), ret()];
    sign_code(&[&assemble_counted_loop(iterations)[..], &request].concat())
}

pub(crate) fn build_timed_redraw_image(output_flags: u32, redraw_at_us: u64) -> Vec<u8> {
    sign_code(&assemble_timed_redraw(output_flags, redraw_at_us))
}

/// A timed redraw after a loop of `iterations`, for a render that is still out on a worker when the test looks.
pub(crate) fn build_slow_timed_redraw_image(iterations: u32, redraw_at_us: u64) -> Vec<u8> {
    sign_code(
        &[
            &assemble_counted_loop(iterations)[..],
            &assemble_timed_redraw(0, redraw_at_us),
        ]
        .concat(),
    )
}

pub(crate) fn build_panic_image() -> Vec<u8> {
    sign_code(&[UNIMP])
}

pub(crate) fn build_panic_lines_image(entries: &[(u16, &str)]) -> Vec<u8> {
    let texts: Vec<u8> = entries.iter().flat_map(|(_, text)| text.bytes()).collect();
    let table_start = texts.len().next_multiple_of(size_of::<Sqe>());
    let data_size = (table_start + entries.len() * size_of::<Sqe>()) as u32;
    let assemble = |table_at: u32| {
        let [upper, lower] = li(T2, table_at);
        [
            upper,
            lower,
            s(SW, A0, T2, offset_of!(FrameContext, sqe_offset) as i32),
            i(ADDI, T2, ZERO, entries.len() as i32),
            s(SH, A0, T2, offset_of!(FrameContext, sqe_count) as i32),
            UNIMP,
        ]
    };
    let header = NakHeader {
        heap_size: OS_PAGE_BYTES,
        ..test_header((assemble(0).len() * 4) as u32, 0, data_size)
    };
    let layout = SectionLayout::from_header(&header).unwrap();
    let mut text_at = layout.data_offset;
    let table: Vec<Sqe> = (entries.iter().enumerate())
        .map(|(index, &(op, text))| {
            let is_log = matches!(op, OP_LOG_INFO | OP_LOG_WARNING | OP_LOG_ERROR);
            let recv = if op == OP_QUERY {
                [layout.heap_offset, 64]
            } else {
                [0, 0]
            };
            let sqe = Sqe {
                user_data: if is_log { 0 } else { index as u64 + 1 },
                op,
                path_offset: text_at,
                path_len: text.len() as u32,
                recv_offset: recv[0],
                recv_len: recv[1],
                ..Sqe::default()
            };
            text_at += text.len() as u32;
            sqe
        })
        .collect();
    let code: Vec<u8> = (assemble(layout.data_offset + table_start as u32).iter())
        .flat_map(|word| word.to_le_bytes())
        .collect();
    let mut data = texts;
    data.resize(table_start, 0);
    data.extend_from_slice(bytemuck::cast_slice(&table));
    signed_image(header, &[code, data].concat())
}

pub(crate) fn build_overlapping_frame_image() -> Vec<u8> {
    let offset = offset_of!(FrameContext, element_count) as i32;
    sign_code(&[i(ADDI, T1, ZERO, -1), s(SW, A0, T1, offset), ret()])
}

pub(crate) fn build_field_steps_image(rows: [[u64; 3]; 2]) -> Vec<u8> {
    let field = |name: usize| (FRAME_ELEMENTS_OFFSET as usize + name) as i32;
    let focus = offset_of!(FrameContext, requested_focus_id) as i32;
    let table: Vec<u8> = rows
        .as_flattened()
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    let data = [&[0u8; FIELD_STEPS_TABLE][..], &table].concat();
    let assemble = |data_offset: u32| {
        let [load_upper, add_lower] = li(T0, data_offset);
        let [flags_upper, flags_lower] = li(T3, TEXT_INPUT_LEAF);
        let row = FIELD_STEPS_TABLE as i32;
        [
            load_upper,
            add_lower,
            i(LW, T1, T0, FIELD_STEPS_FLAG),
            i(ADDI, T2, ZERO, 24),
            r(MUL, T1, T1, T2),
            r(ADD, T1, T1, T0),
            i(LW, T2, T1, row),
            s(SW, A0, T2, field(offset_of!(UiElement, id))),
            i(LW, T2, T1, row + 4),
            s(SW, A0, T2, field(offset_of!(UiElement, id)) + 4),
            i(ADDI, T2, ZERO, -1),
            s(SW, A0, T2, field(offset_of!(UiElement, parent_index))),
            flags_upper,
            flags_lower,
            s(SW, A0, T3, field(offset_of!(UiElement, layout_flags))),
            s(SW, A0, T0, field(offset_of!(UiElement, text_offset))),
            i(LW, T2, T1, row + 8),
            s(SW, A0, T2, field(offset_of!(UiElement, text_len))),
            i(LW, T2, T1, row + 16),
            s(SW, A0, T2, focus),
            i(LW, T2, T1, row + 20),
            s(SW, A0, T2, focus + 4),
            i(ADDI, T2, ZERO, 1),
            s(SW, A0, T2, offset_of!(FrameContext, element_count) as i32),
            s(SW, T0, T2, FIELD_STEPS_FLAG),
            ret(),
        ]
    };
    let code_size = (assemble(0).len() * 4) as u32;
    let header = test_header(code_size, 0, data.len() as u32);
    let layout = SectionLayout::from_header(&header).unwrap();
    let code: Vec<u8> = assemble(layout.data_offset)
        .iter()
        .flat_map(|word| word.to_le_bytes())
        .collect();
    signed_image(header, &[code, data].concat())
}

/// A guest whose `render()` copies `elements` from `.data` into its frame and names its View `title`, with every text input of
/// them on one empty buffer at the start of `.data` and every other text the first `text_len` bytes of `title`.
pub(crate) fn build_static_frame_image(elements: &[UiElement], title: &str) -> Vec<u8> {
    build_waking_frame_image(elements, title, 0)
}

/// A guest that writes `elements` in every frame, with each pixels leaf whose `text_offset` is `DATA_PICTURE` pointed at
/// `data_picture` in `.data` and each one whose `text_offset` is `RODATA_PICTURE` pointed at `rodata_picture` in
/// `.rodata`.
pub(crate) fn build_picture_frame_image(elements: &[UiElement], data_picture: &[u8], rodata_picture: &[u8]) -> Vec<u8> {
    assemble_picture_frame_image(elements, data_picture, rodata_picture, false, 0)
}

/// A guest that writes `elements` and the ext table `ext` in every frame, with the table at the start of `.rodata` and
/// `paths` after it, where each element with an ext record points `text_offset` bytes in.
pub(crate) fn build_ext_frame_image(elements: &[UiElement], ext: &[u32], paths: &[u8]) -> Vec<u8> {
    let words = size_of_val(elements) / 4;
    assert!(
        FRAME_ELEMENTS_OFFSET as usize + 4 * words <= 2048,
        "one SW holds a 12-bit signed offset"
    );
    let element_count = offset_of!(FrameContext, element_count) as i32;
    let ext_offset = offset_of!(FrameContext, ext_offset) as i32;
    let ext_count = offset_of!(FrameContext, ext_count) as i32;
    let assemble = |data_offset: u32, rodata_offset: u32| {
        let copy = (0..words as i32).flat_map(|word| {
            let target = FRAME_ELEMENTS_OFFSET as i32 + 4 * word;
            [i(LW, T2, T0, 4 * word), s(SW, A0, T2, target)]
        });
        let [load_table, add_table] = li(T1, rodata_offset);
        let [load_words, add_words] = li(T1, ext.len() as u32);
        li(T0, data_offset)
            .into_iter()
            .chain(copy)
            .chain([load_table, add_table, s(SW, A0, T1, ext_offset)])
            .chain([load_words, add_words, s(SW, A0, T1, ext_count)])
            .chain([i(ADDI, T2, ZERO, elements.len() as i32)])
            .chain([s(SW, A0, T2, element_count), ret()])
            .collect::<Vec<u32>>()
    };
    let rodata = [bytemuck::cast_slice(ext), paths].concat();
    let code_size = (assemble(0, 0).len() * 4) as u32;
    let header = test_header(code_size, rodata.len() as u32, size_of_val(elements) as u32);
    let layout = SectionLayout::from_header(&header).unwrap();
    let paths_at = layout.rodata_offset + size_of_val(ext) as u32;
    let frame: Vec<UiElement> = (elements.iter())
        .map(|&element| match element.ext_index {
            0 => element,
            _ => UiElement {
                text_offset: paths_at + element.text_offset,
                ..element
            },
        })
        .collect();
    let code: Vec<u8> = (assemble(layout.data_offset, layout.rodata_offset).iter())
        .flat_map(|word| word.to_le_bytes())
        .collect();
    signed_image(header, &[&code[..], &rodata, bytemuck::cast_slice(&frame)].concat())
}

/// The guest of `build_picture_frame_image` that leaves its last element out of every second frame, from its second frame
/// on.
pub(crate) fn build_blinking_picture_frame_image(elements: &[UiElement], data_picture: &[u8]) -> Vec<u8> {
    assemble_picture_frame_image(elements, data_picture, &[], true, 0)
}

/// The guest of `build_picture_frame_image` that asks for the next frame in every frame, as an animation does.
pub(crate) fn build_redrawing_picture_frame_image(elements: &[UiElement], data_picture: &[u8]) -> Vec<u8> {
    assemble_picture_frame_image(elements, data_picture, &[], false, FRAME_OUTPUT_REQUEST_REDRAW)
}

/// The guest of `build_static_frame_image` that also writes `wake_at_us` in every frame.
pub(crate) fn build_waking_frame_image(elements: &[UiElement], title: &str, wake_at_us: u64) -> Vec<u8> {
    let wake_at = offset_of!(FrameContext, wake_at_us) as i32;
    let stores = [(wake_at_us as u32, wake_at), ((wake_at_us >> 32) as u32, wake_at + 4)];
    build_storing_frame_image(elements, title, "", &stores, &[], &[])
}

/// The guest of `build_static_frame_image` whose frame names the ext table `ext_words`, which `.data` holds after `title`.
pub(crate) fn build_extended_frame_image(elements: &[UiElement], title: &str, ext_words: &[u32]) -> Vec<u8> {
    build_storing_frame_image(elements, title, "", &[], &[], ext_words)
}

/// The guest of `build_extended_frame_image` that asks for the focus of `focus_id` in every frame.
pub(crate) fn build_focusing_frame_image(
    elements: &[UiElement],
    title: &str,
    ext_words: &[u32],
    focus_id: u64,
) -> Vec<u8> {
    let focus_at = offset_of!(FrameContext, requested_focus_id) as i32;
    let stores = [(focus_id as u32, focus_at), ((focus_id >> 32) as u32, focus_at + 4)];
    build_storing_frame_image(elements, title, "", &stores, &[], ext_words)
}

/// Builds a static-element test image that sets `FRAME_OUTPUT_HOLD`, `wake_at_us`, and `requested_focus_id` on every
/// frame.
pub(crate) fn build_holding_frame_image(
    elements: &[UiElement],
    title: &str,
    wake_at_us: u64,
    focus_id: u64,
) -> Vec<u8> {
    let flags_at = offset_of!(FrameContext, output_flags) as i32;
    let wake_at = offset_of!(FrameContext, wake_at_us) as i32;
    let focus_at = offset_of!(FrameContext, requested_focus_id) as i32;
    let stores = [
        (FRAME_OUTPUT_HOLD, flags_at),
        (wake_at_us as u32, wake_at),
        ((wake_at_us >> 32) as u32, wake_at + 4),
        (focus_id as u32, focus_at),
        ((focus_id >> 32) as u32, focus_at + 4),
    ];
    build_storing_frame_image(elements, title, "", &stores, &[], &[])
}

/// The guest of `build_static_frame_image` that asks for a frame each time the ids under the pointer change.
pub(crate) fn build_hovering_frame_image(elements: &[UiElement], title: &str) -> Vec<u8> {
    let output_flags = offset_of!(FrameContext, output_flags) as i32;
    build_storing_frame_image(
        elements,
        title,
        "",
        &[(FRAME_OUTPUT_HOVER_WAKE, output_flags)],
        &[],
        &[],
    )
}

/// The guest of `build_static_frame_image` that also writes `scale_permille` over the scale in the `FrameContext` the Host
/// wrote for it.
pub(crate) fn build_rescaling_frame_image(elements: &[UiElement], scale_permille: u16) -> Vec<u8> {
    let scale_at = offset_of!(FrameContext, scale_permille) as i32;
    let stores = [(scale_permille.into(), scale_at)];
    build_storing_frame_image(elements, "", "", &stores, &[], &[])
}

/// The guest of `build_static_frame_image` that is valid for the viewport widths and the heights of `valid_ranges`, each
/// `[min, end]` as the `FrameContext` holds it.
pub(crate) fn build_ranged_frame_image(elements: &[UiElement], valid_ranges: [[u16; 2]; 2]) -> Vec<u8> {
    let [w, h] = valid_ranges.map(|[min, end]| u32::from(min) | u32::from(end) << 16);
    let stores = [
        (w, offset_of!(FrameContext, valid_w_min) as i32),
        (h, offset_of!(FrameContext, valid_h_min) as i32),
    ];
    build_storing_frame_image(elements, "", "", &stores, &[], &[])
}

/// The guest of `build_static_frame_image` that writes `viewport_width` over the width the Host wrote for it, 0 over
/// the height, and is valid for the widths of `valid_w`.
pub(crate) fn build_false_viewport_frame_image(
    elements: &[UiElement],
    viewport_width: u16,
    [min, end]: [u16; 2],
) -> Vec<u8> {
    let stores = [
        (
            u32::from(viewport_width),
            offset_of!(FrameContext, viewport_width) as i32,
        ),
        (
            u32::from(min) | u32::from(end) << 16,
            offset_of!(FrameContext, valid_w_min) as i32,
        ),
    ];
    build_storing_frame_image(elements, "", "", &stores, &[], &[])
}

/// The guest of `build_static_frame_image` that compares each axis of its viewport with its cut and is valid for `[0, cut)`
/// below it and for `[cut, 0)` from it on. An axis whose cut is 0 gets no range.
pub(crate) fn build_banded_frame_image(elements: &[UiElement], cuts: [u16; 2]) -> Vec<u8> {
    let axes = [
        (
            offset_of!(FrameContext, viewport_width),
            offset_of!(FrameContext, valid_w_min),
            offset_of!(FrameContext, valid_w_end),
        ),
        (
            offset_of!(FrameContext, viewport_height),
            offset_of!(FrameContext, valid_h_min),
            offset_of!(FrameContext, valid_h_end),
        ),
    ];
    let compares: Vec<u32> = (cuts.into_iter().zip(axes))
        .filter(|&(cut, _)| cut != 0)
        .flat_map(|(cut, (viewport, min, end))| {
            let [upper, lower] = li(T3, cut.into());
            [
                i(LHU, T2, A0, viewport as i32),
                upper,
                lower,
                b(BGEU, T2, T3, 8),
                s(SH, A0, T3, end as i32),
                b(BLTU, T2, T3, 8),
                s(SH, A0, T3, min as i32),
            ]
        })
        .collect();
    build_storing_frame_image(elements, "", "", &[], &compares, &[])
}

/// A guest whose `render()` writes a root and the requests `sqes` builds from the guest address of `paths` in `.data` and
/// the address of its heap of 16 KB, in every frame.
pub(crate) fn build_requesting_frame_image(paths: &[u8], sqes: impl Fn(u32, u32) -> Vec<Sqe>) -> Vec<u8> {
    build_flagged_requesting_frame_image(paths, 0, sqes)
}

/// The guest of `build_requesting_frame_image` that also writes `output_flags` in every frame.
pub(crate) fn build_flagged_requesting_frame_image(
    paths: &[u8],
    output_flags: u32,
    sqes: impl Fn(u32, u32) -> Vec<Sqe>,
) -> Vec<u8> {
    let table_start = paths.len().next_multiple_of(align_of::<Sqe>());
    let count = sqes(0, 0).len();
    let parent = (FRAME_ELEMENTS_OFFSET as usize + offset_of!(UiElement, parent_index)) as i32;
    let assemble = |table_at: u32| {
        let [upper, lower] = li(T2, table_at);
        let [flags_upper, flags_lower] = li(T2, output_flags);
        [
            i(ADDI, T2, ZERO, -1),
            s(SW, A0, T2, parent),
            i(ADDI, T2, ZERO, 1),
            s(SW, A0, T2, offset_of!(FrameContext, element_count) as i32),
            upper,
            lower,
            s(SW, A0, T2, offset_of!(FrameContext, sqe_offset) as i32),
            i(ADDI, T2, ZERO, count as i32),
            s(SH, A0, T2, offset_of!(FrameContext, sqe_count) as i32),
            flags_upper,
            flags_lower,
            s(SW, A0, T2, offset_of!(FrameContext, output_flags) as i32),
            ret(),
        ]
    };
    let data_size = (table_start + count * size_of::<Sqe>()) as u32;
    let mut header = test_header((assemble(0).len() * 4) as u32, 0, data_size);
    header.heap_size = 16 * 1024;
    let layout = SectionLayout::from_header(&header).unwrap();
    let table = sqes(layout.data_offset, layout.heap_offset);
    let code: Vec<u8> = assemble(layout.data_offset + table_start as u32)
        .iter()
        .flat_map(|word| word.to_le_bytes())
        .collect();
    let mut data = paths.to_vec();
    data.resize(table_start, 0);
    data.extend_from_slice(bytemuck::cast_slice(&table));
    signed_image(header, &[code, data].concat())
}

/// A guest whose `render()` writes `elements`, and navigates to `edited` in a frame with `FRAME_INPUT_TEXT_EDITED` and to
/// `clicked` in a frame with a click, a push when the View holds an activation. Its text inputs are empty.
pub(crate) fn build_navigating_input_image(elements: &[UiElement], edited: &[u8], clicked: &[u8]) -> Vec<u8> {
    let routes = [edited, clicked].concat();
    let table_start = (STATIC_FIELD_BYTES + routes.len()).next_multiple_of(align_of::<Sqe>());
    let data_size = (table_start + 2 * size_of::<Sqe>()) as u32;
    let context_field = |offset: usize| offset as i32;
    let assemble = |data_offset: u32| {
        let frame: Vec<UiElement> = (elements.iter())
            .map(|&element| match element.layout_flags & LEAF_KIND_MASK {
                TEXT_INPUT_LEAF => UiElement {
                    text_offset: data_offset,
                    text_len: (STATIC_FIELD_BYTES - 4) as u32,
                    ..element
                },
                _ => element,
            })
            .collect();
        let words: &[u32] = bytemuck::cast_slice(&frame);
        let mut code: Vec<u32> = (words.iter().enumerate())
            .flat_map(|(word, &value)| {
                let [upper, lower] = li(T2, value);
                [
                    upper,
                    lower,
                    s(SW, A0, T2, FRAME_ELEMENTS_OFFSET as i32 + 4 * word as i32),
                ]
            })
            .collect();
        code.extend([
            i(ADDI, T2, ZERO, elements.len() as i32),
            s(SW, A0, T2, context_field(offset_of!(FrameContext, element_count))),
        ]);
        let request = |table_at: u32| {
            let [upper, lower] = li(T2, table_at);
            [
                upper,
                lower,
                s(SW, A0, T2, context_field(offset_of!(FrameContext, sqe_offset))),
                i(ADDI, T2, ZERO, 1),
                s(SH, A0, T2, context_field(offset_of!(FrameContext, sqe_count))),
                ret(),
            ]
        };
        let skip = 4 * (request(0).len() as i32 + 1);
        let tables = [0, 1].map(|at| data_offset + (table_start + at * size_of::<Sqe>()) as u32);
        code.extend([
            i(LW, T3, A0, context_field(offset_of!(FrameContext, input_flags))),
            i(ANDI, T3, T3, FRAME_INPUT_TEXT_EDITED as i32),
            b(BEQ, T3, ZERO, skip),
        ]);
        code.extend(request(tables[0]));
        code.extend([
            i(LW, T3, A0, context_field(offset_of!(FrameContext, clicked_id))),
            b(BEQ, T3, ZERO, skip),
        ]);
        code.extend(request(tables[1]));
        code.push(ret());
        code
    };
    let header = test_header((assemble(0).len() * 4) as u32, 0, data_size);
    let layout = SectionLayout::from_header(&header).unwrap();
    let navigation = |at: usize, len: usize| Sqe {
        op: OP_NAVIGATE_ROUTE,
        path_offset: layout.data_offset + (STATIC_FIELD_BYTES + at) as u32,
        path_len: len as u32,
        ..Sqe::default()
    };
    let table = [navigation(0, edited.len()), navigation(edited.len(), clicked.len())];
    let code: Vec<u8> = (assemble(layout.data_offset).iter())
        .flat_map(|word| word.to_le_bytes())
        .collect();
    let mut data = vec![0u8; STATIC_FIELD_BYTES];
    data.extend_from_slice(&routes);
    data.resize(table_start, 0);
    data.extend_from_slice(bytemuck::cast_slice(&table));
    signed_image(header, &[code, data].concat())
}

/// A request of `op` with a path and a buffer, the fields the Host reads past Pass 0, which the View does not check again.
pub(crate) fn build_request(op: u16, user_data: u64) -> Sqe {
    match op {
        OP_CANCEL => Sqe {
            user_data,
            op,
            ..Sqe::default()
        },
        _ => Sqe {
            user_data,
            op,
            path_offset: 1,
            path_len: 2,
            recv_offset: 1,
            recv_len: 64,
            ..Sqe::default()
        },
    }
}

/// The guest of `build_static_frame_image` whose text inputs hold `field_text`, at most 12 bytes.
pub(crate) fn build_filled_field_image(elements: &[UiElement], title: &str, field_text: &str) -> Vec<u8> {
    build_storing_frame_image(elements, title, field_text, &[], &[], &[])
}

pub(super) fn run_program(code: &[u32], fuel: u32) -> GuestRun {
    let image = sign_code(code);
    let nak = verify_nak(&image).unwrap();
    let interpreted = run_engine(&nak, fuel, Cpu::call);
    #[cfg(all(target_arch = "x86_64", not(miri)))]
    {
        let native = NativeCode::new(&nak).unwrap();
        let compare = |fuel, expected: &GuestRun| {
            let actual = run_engine(&nak, fuel, |cpu, mem, a0, fuel| native.call(cpu, mem, a0, fuel));
            assert_eq!(&actual, expected, "native code with fuel {fuel}");
        };
        compare(fuel, &interpreted);
        if let Some(fuel) = interpreted.result.ok().and_then(|executed| executed.checked_sub(1)) {
            compare(fuel, &run_engine(&nak, fuel, Cpu::call));
        }
    }
    interpreted
}

pub(super) fn run_engine(
    nak: &VerifiedNak<'_>,
    fuel: u32,
    call_guest: impl FnOnce(&mut Cpu, &mut MmuSandbox, u32, u32) -> Result<u32, GuestFault>,
) -> GuestRun {
    let (mut mem, mut cpu) = (MmuSandbox::new(nak).unwrap(), Cpu::new(nak));
    let l = mem.layout;
    let pages = [l.stack_offset, l.frame_arena_offset];
    let pattern: Vec<u8> = (0..OS_PAGE_BYTES).map(|byte| (byte * 0x9D) as u8).collect();
    for offset in pages {
        mem.store_bytes(offset, &pattern).unwrap();
    }
    let result = call_guest(&mut cpu, &mut mem, l.frame_arena_offset, fuel);
    let mut memory = DefaultHasher::new();
    for offset in pages.into_iter().chain([l.data_offset]) {
        mem.load::<{ OS_PAGE_BYTES as usize }>(offset).ok().hash(&mut memory);
    }
    GuestRun {
        result,
        registers: cpu.registers,
        memory: memory.finish(),
    }
}

pub(crate) fn sign_code(code: &[u32]) -> Vec<u8> {
    let payload: Vec<u8> = code.iter().flat_map(|word| word.to_le_bytes()).collect();
    signed_image(test_header(payload.len() as u32, 0, 0), &payload)
}

pub(crate) const fn r((funct7, funct3): Op, rd: usize, rs1: usize, rs2: usize) -> u32 {
    funct7 << 25 | (rs2 as u32) << 20 | (rs1 as u32) << 15 | funct3 << 12 | (rd as u32) << 7 | OP_REG
}

pub(crate) const fn i((opcode, funct3): Op, rd: usize, rs1: usize, imm: i32) -> u32 {
    (imm as u32) << 20 | (rs1 as u32) << 15 | funct3 << 12 | (rd as u32) << 7 | opcode
}

pub(crate) const fn s(funct3: u32, rs1: usize, rs2: usize, imm: i32) -> u32 {
    let imm = imm as u32;
    (imm >> 5) << 25 | (rs2 as u32) << 20 | (rs1 as u32) << 15 | funct3 << 12 | (imm & 31) << 7 | OP_STORE
}

pub(crate) const fn b(funct3: u32, rs1: usize, rs2: usize, imm: i32) -> u32 {
    let imm = imm as u32;
    (imm >> 12 & 1) << 31
        | (imm >> 5 & 0x3F) << 25
        | (rs2 as u32) << 20
        | (rs1 as u32) << 15
        | funct3 << 12
        | (imm >> 1 & 0xF) << 8
        | (imm >> 11 & 1) << 7
        | OP_BRANCH
}

pub(crate) const fn u(opcode: u32, rd: usize, imm20: u32) -> u32 {
    imm20 << 12 | (rd as u32) << 7 | opcode
}

pub(crate) const fn j(rd: usize, imm: i32) -> u32 {
    let imm = imm as u32;
    (imm >> 20 & 1) << 31
        | (imm >> 1 & 0x3FF) << 21
        | (imm >> 11 & 1) << 20
        | (imm >> 12 & 0xFF) << 12
        | (rd as u32) << 7
        | OP_JAL
}

pub(crate) fn li(rd: usize, value: u32) -> [u32; 2] {
    let lo = ((value & 0xFFF) as i32) << 20 >> 20;
    let hi = value.wrapping_sub(lo as u32) >> 12;
    [u(LUI, rd, hi), i(ADDI, rd, rd, lo)]
}

pub(crate) const fn ret() -> u32 {
    i(JALR, ZERO, RA, 0)
}

#[derive(Debug, PartialEq)]
pub(super) struct GuestRun {
    pub(super) result: Result<u32, GuestFault>,
    pub(super) registers: [u32; 32],
    memory: u64,
}

fn assemble_picture_frame_image(
    elements: &[UiElement],
    data_picture: &[u8],
    rodata_picture: &[u8],
    blinks: bool,
    output_flags: u32,
) -> Vec<u8> {
    let words = size_of_val(elements) / 4;
    assert!(
        FRAME_ELEMENTS_OFFSET as usize + 4 * words <= 2048,
        "one SW holds a 12-bit signed offset"
    );
    let element_count = offset_of!(FrameContext, element_count) as i32;
    let flags_at = offset_of!(FrameContext, output_flags) as i32;
    let [load_flags, add_flags] = li(T1, output_flags);
    let toggle_at = (size_of_val(elements) + data_picture.len()).next_multiple_of(4);
    assert!(toggle_at < 2048, "one LW holds a 12-bit signed offset");
    let count: Vec<u32> = if blinks {
        let toggle_at = toggle_at as i32;
        vec![
            i(LW, T1, T0, toggle_at),
            i(XORI, T1, T1, 1),
            s(SW, T0, T1, toggle_at),
            i(ADDI, T2, T1, elements.len() as i32 - 1),
        ]
    } else {
        vec![i(ADDI, T2, ZERO, elements.len() as i32)]
    };
    let assemble = |data_offset: u32| {
        let copy = (0..words as i32).flat_map(|word| {
            let target = FRAME_ELEMENTS_OFFSET as i32 + 4 * word;
            [i(LW, T2, T0, 4 * word), s(SW, A0, T2, target)]
        });
        li(T0, data_offset)
            .into_iter()
            .chain(copy)
            .chain(count.iter().copied())
            .chain([load_flags, add_flags, s(SW, A0, T1, flags_at)])
            .chain([s(SW, A0, T2, element_count), ret()])
            .collect::<Vec<u32>>()
    };
    let data_size = (if blinks {
        toggle_at + 4
    } else {
        size_of_val(elements) + data_picture.len()
    }) as u32;
    let code_size = (assemble(0).len() * 4) as u32;
    let header = test_header(code_size, rodata_picture.len() as u32, data_size);
    let layout = SectionLayout::from_header(&header).unwrap();
    let data_picture_at = layout.data_offset + size_of_val(elements) as u32;
    let frame: Vec<UiElement> = (elements.iter())
        .map(|&element| match element.text_offset {
            DATA_PICTURE => UiElement {
                text_offset: data_picture_at,
                ..element
            },
            RODATA_PICTURE => UiElement {
                text_offset: layout.rodata_offset,
                ..element
            },
            _ => element,
        })
        .collect();
    let code: Vec<u8> = (assemble(layout.data_offset).iter())
        .flat_map(|word| word.to_le_bytes())
        .collect();
    let payload = [
        &code[..],
        rodata_picture,
        bytemuck::cast_slice(&frame),
        data_picture,
        &vec![0; data_size as usize - size_of_val(elements) - data_picture.len()],
    ];
    signed_image(header, &payload.concat())
}

fn assemble_timed_redraw(output_flags: u32, redraw_at_us: u64) -> Vec<u32> {
    let flags = offset_of!(FrameContext, output_flags) as i32;
    let redraw_at = offset_of!(FrameContext, redraw_at_us) as i32;
    let words = [
        (output_flags, flags),
        (redraw_at_us as u32, redraw_at),
        ((redraw_at_us >> 32) as u32, redraw_at + 4),
    ];
    words
        .into_iter()
        .flat_map(|(value, offset)| {
            let [upper, lower] = li(T1, value);
            [upper, lower, s(SW, A0, T1, offset)]
        })
        .chain([ret()])
        .collect()
}

fn assemble_counted_loop(iterations: u32) -> [u32; 4] {
    let [load_upper, add_lower] = li(T0, iterations);
    [load_upper, add_lower, i(ADDI, T0, T0, -1), b(BNE, T0, ZERO, -4)]
}

fn build_storing_frame_image(
    elements: &[UiElement],
    title: &str,
    field_text: &str,
    stores: &[(u32, i32)],
    code_before_return: &[u32],
    ext_words: &[u32],
) -> Vec<u8> {
    let field_len = (field_text.len() as u32).to_le_bytes();
    let field = [&field_len[..], field_text.as_bytes()].concat();
    assert!(field.len() <= STATIC_FIELD_BYTES, "the field text fits its buffer");
    let words = size_of_val(elements) / 4;
    assert!(
        FRAME_ELEMENTS_OFFSET as usize + 4 * words <= 2048,
        "one SW holds a 12-bit signed offset"
    );
    let element_count = offset_of!(FrameContext, element_count) as i32;
    let title_offset = offset_of!(FrameContext, title_offset) as i32;
    let title_len = offset_of!(FrameContext, title_len) as i32;
    let title_end = STATIC_FIELD_BYTES + 4 * words + title.len();
    let ext_start = if ext_words.is_empty() {
        title_end
    } else {
        title_end.next_multiple_of(4)
    };
    let ext_stores = |data_offset: u32| {
        let table = [
            (data_offset + ext_start as u32, offset_of!(FrameContext, ext_offset)),
            (ext_words.len() as u32, offset_of!(FrameContext, ext_count)),
        ];
        let count = if ext_words.is_empty() { 0 } else { table.len() };
        table.into_iter().take(count).flat_map(|(value, offset)| {
            let [upper, lower] = li(T2, value);
            [upper, lower, s(SW, A0, T2, offset as i32)]
        })
    };
    let assemble = |data_offset: u32| {
        let copy = (0..words as i32).flat_map(|word| {
            let source = STATIC_FIELD_BYTES as i32 + 4 * word;
            let target = FRAME_ELEMENTS_OFFSET as i32 + 4 * word;
            [i(LW, T2, T0, source), s(SW, A0, T2, target)]
        });
        let requested_title_at = match title.len() {
            0 => 0,
            _ => data_offset + (STATIC_FIELD_BYTES + 4 * words) as u32,
        };
        li(T0, data_offset)
            .into_iter()
            .chain(copy)
            .chain(li(T2, requested_title_at))
            .chain([s(SW, A0, T2, title_offset)])
            .chain(li(T2, title.len() as u32))
            .chain([
                s(SH, A0, T2, title_len),
                i(ADDI, T2, ZERO, elements.len() as i32),
                s(SW, A0, T2, element_count),
            ])
            .chain(stores.iter().flat_map(|&(value, offset)| {
                let [upper, lower] = li(T2, value);
                [upper, lower, s(SW, A0, T2, offset)]
            }))
            .chain(ext_stores(data_offset))
            .chain(code_before_return.iter().copied())
            .chain([ret()])
            .collect::<Vec<u32>>()
    };
    let data_size = (ext_start + size_of_val(ext_words)) as u32;
    let header = test_header((assemble(0).len() * 4) as u32, 0, data_size);
    let layout = SectionLayout::from_header(&header).unwrap();
    let title_at = layout.data_offset + (STATIC_FIELD_BYTES + 4 * words) as u32;
    let frame: Vec<UiElement> = elements
        .iter()
        .map(|&element| match element.layout_flags & LEAF_KIND_MASK {
            TEXT_INPUT_LEAF => UiElement {
                text_offset: layout.data_offset,
                text_len: (STATIC_FIELD_BYTES - 4) as u32,
                ..element
            },
            _ if element.text_len > 0 => UiElement {
                text_offset: title_at,
                ..element
            },
            _ => element,
        })
        .collect();
    let code: Vec<u8> = assemble(layout.data_offset)
        .iter()
        .flat_map(|word| word.to_le_bytes())
        .collect();
    let ext_words: Vec<u32> = (ext_words.iter())
        .map(|&word| if word == TITLE_ADDRESS { title_at } else { word })
        .collect();
    let data = [
        &field[..],
        &vec![0u8; STATIC_FIELD_BYTES - field.len()],
        bytemuck::cast_slice(&frame),
        title.as_bytes(),
        &vec![0u8; ext_start - title_end],
        bytemuck::cast_slice(&ext_words),
    ]
    .concat();
    signed_image(header, &[code, data].concat())
}
