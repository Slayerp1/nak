#![cfg_attr(not(test), allow(dead_code, reason = "a fuzz build uses part of the assembler"))]
#![expect(clippy::unwrap_used, reason = "a test or a fuzz body reports a finding by panicking")]

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::LazyLock;

use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};

use super::interpreter::{Cpu, OP_AUIPC, OP_BRANCH, OP_IMM, OP_JAL, OP_JALR, OP_LOAD, OP_LUI, OP_REG, OP_STORE, RA};
use super::{GuestFault, MmuSandbox, VerifiedNak};
use nak_abi::ABI_VERSION;
use nak_abi::nak_file::{MIN_FRAME_ARENA_BYTES, NAK_MAGIC, NakHeader, OS_PAGE_BYTES, SIG_DOMAIN, SIGNED_HEADER_BYTES};

pub(crate) const TEST_KEY: [u8; 32] = [0x15; 32];
pub(crate) const HEADER_BYTES: usize = size_of::<NakHeader>();
static TEST_SIGNING_KEY: LazyLock<SigningKey> = LazyLock::new(|| SigningKey::from_bytes(&TEST_KEY));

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
        pubkey: TEST_SIGNING_KEY.verifying_key().to_bytes(),
        ..bytemuck::Zeroable::zeroed()
    }
}

/// Writes the signature over the signed message of `image` as `nak-pack` does, also for a header the Host rejects,
/// as the owner of a hostile key would. The payload is the code, `.rodata` and `.data` the header names, cut at the end
/// of a shorter image, and the bytes after it are the trailing TLV.
pub(crate) fn resign(image: &mut [u8]) {
    sign_image(image, &TEST_SIGNING_KEY);
}

pub(crate) fn resign_with(image: &mut [u8], key: &[u8; 32]) {
    sign_image(image, &SigningKey::from_bytes(key));
}

pub(crate) fn signed_image(header: NakHeader, payload: &[u8]) -> Vec<u8> {
    let mut image = bytemuck::bytes_of(&header).to_vec();
    image.extend_from_slice(payload);
    resign(&mut image);
    image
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

fn sign_image(image: &mut [u8], signing_key: &SigningKey) {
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
    let signature = signing_key.sign(&message);
    image[SIGNED_HEADER_BYTES..HEADER_BYTES].copy_from_slice(&signature.to_bytes());
}
