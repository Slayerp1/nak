#![expect(clippy::unwrap_used, reason = "a generated program has a valid header")]

use super::guest_programs::*;
use super::interpreter::{
    A0, EBREAK, ECALL, OP_BRANCH, OP_IMM, OP_JALR, OP_LOAD, OP_MISC_MEM, OP_REG, OP_STORE, OP_SYSTEM, RA, SP, UNIMP,
};
use nak_abi::nak_file::SectionLayout;

const PROLOGUE_REGISTERS: u32 = 16;
const PROLOGUE_WORDS: u32 = 2 * PROLOGUE_REGISTERS;
const MAX_BODY_WORDS: u32 = 48;
const RODATA_BYTES: u32 = 3_000;
const DATA_BYTES: u32 = 1_000;
const GP: usize = 3;
const TP: usize = 4;
const SPECIAL_VALUES: [u32; 5] = [0, 1, u32::MAX, 0x7FFF_FFFF, 0x8000_0000];
const SPECIAL_IMMEDIATES: [i32; 5] = [0, 1, -1, 2047, -2048];
const PAIRED_AUIPC_IMMEDIATES: [u32; 4] = [0, 0, 1, 0xF_FFFF];
const R_OPERATIONS: [Op; 18] = [
    ADD, SUB, SLL, SLT, SLTU, XOR, SRL, SRA, OR, AND, MUL, MULH, MULHSU, MULHU, DIV, DIVU, REM, REMU,
];
const I_OPERATIONS: [Op; 6] = [ADDI, SLTI, SLTIU, XORI, ORI, ANDI];
const LOADS: [Op; 5] = [LB, LH, LW, LBU, LHU];
const STORES: [u32; 3] = [SB, SH, SW];
const BRANCHES: [u32; 6] = [BEQ, BNE, BLT, BGE, BLTU, BGEU];
const SYSTEM_WORDS: [u32; 6] = [ECALL, EBREAK, UNIMP, 0, 0x0000_000F, 0x0000_100F];
const OPCODES: [u32; 8] = [
    OP_LOAD,
    OP_MISC_MEM,
    OP_IMM,
    OP_STORE,
    OP_REG,
    OP_BRANCH,
    OP_JALR,
    OP_SYSTEM,
];

pub(crate) fn generate_program(random: &mut Random<'_>) -> Vec<u32> {
    let len = PROLOGUE_WORDS + 4 + random.draw_below(MAX_BODY_WORDS - 4) + 1;
    let mut words = Vec::with_capacity(len as usize);
    let l = SectionLayout::from_header(&test_header(4 * len, RODATA_BYTES, DATA_BYTES)).unwrap();
    words.extend(li(GP, l.rodata_offset + RODATA_BYTES));
    words.extend(li(TP, l.data_offset + DATA_BYTES));
    for _ in 2..PROLOGUE_REGISTERS {
        let rd = 5 + random.draw_below(27) as usize;
        words.extend(li(if rd == A0 { T4 } else { rd }, random.draw_value()));
    }
    while words.len() + 1 < len as usize {
        let index = words.len() as i32;
        match random.draw_below(20) {
            0..=3 => {
                let rd = random.draw_destination();
                words.push(r(
                    random.pick(&R_OPERATIONS),
                    rd,
                    random.draw_source(rd),
                    random.draw_source(rd),
                ));
            }
            4..=6 => {
                let rd = random.draw_destination();
                words.push(i(
                    random.pick(&I_OPERATIONS),
                    rd,
                    random.draw_source(rd),
                    random.draw_immediate(),
                ));
            }
            7 => words.push(generate_shift(random)),
            8 => words.push(u(
                random.pick(&[LUI, AUIPC]),
                random.draw_destination(),
                random.draw() >> 12,
            )),
            9..=11 => words.push(generate_access(random, |random, base, offset| {
                let rd = match random.draw_below(4) {
                    0 if !matches!(base, SP | A0) => base,
                    _ => random.draw_destination(),
                };
                i(random.pick(&LOADS), rd, base, offset)
            })),
            12..=14 => words.push(generate_access(random, |random, base, offset| {
                s(random.pick(&STORES), base, random.draw_register(), offset)
            })),
            15 | 16 => words.push(b(
                random.pick(&BRANCHES),
                random.draw_register(),
                random.draw_register(),
                draw_jump_offset(random, index, len),
            )),
            17 => words.push(j(random.pick(&[ZERO, RA, T0]), draw_jump_offset(random, index, len))),
            18 if words.len() + 2 < len as usize => {
                let base = T0 + random.draw_below(5) as usize;
                let target = random.draw_below(len + 2) as i32 - 1;
                let offset = 4 * (target - index) + random.pick(&[0, 0, 1, 2]);
                let upper = PAIRED_AUIPC_IMMEDIATES[(target & 3) as usize];
                words.push(u(AUIPC, base, upper));
                words.push(i(JALR, random.draw_destination(), base, offset));
            }
            _ if random.draw_below(4) == 0 => words.push(draw_odd_word(random)),
            _ => words.push(i(
                ADDI,
                random.draw_destination(),
                random.draw_register(),
                random.draw_immediate(),
            )),
        }
    }
    words.push(ret());
    words
}

pub(crate) fn sign_generated_program(words: &[u32]) -> Vec<u8> {
    let code = words.iter().flat_map(|word| word.to_le_bytes());
    let sections = (0..RODATA_BYTES + DATA_BYTES).map(|byte| (byte * 0x9D) as u8);
    let header = test_header(4 * words.len() as u32, RODATA_BYTES, DATA_BYTES);
    signed_image(header, &code.chain(sections).collect::<Vec<u8>>())
}

pub(crate) struct Random<'a> {
    state: u64,
    bytes: &'a [u8],
}

impl<'a> Random<'a> {
    #[cfg(test)]
    pub(crate) const fn new(seed: u64) -> Self {
        Self {
            state: seed,
            bytes: &[],
        }
    }

    pub(crate) const fn from_bytes(bytes: &'a [u8]) -> Self {
        Self { state: 0, bytes }
    }

    pub(crate) fn draw(&mut self) -> u32 {
        if let Some((word, rest)) = self.bytes.split_first_chunk() {
            self.bytes = rest;
            return u32::from_le_bytes(*word);
        }
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) >> 32) as u32
    }

    pub(crate) fn draw_below(&mut self, bound: u32) -> u32 {
        ((u64::from(self.draw()) * u64::from(bound)) >> 32) as u32
    }

    pub(crate) fn shuffle_registers(&mut self) -> Vec<usize> {
        let mut registers: Vec<usize> = (1..32).collect();
        for end in (1..registers.len()).rev() {
            registers.swap(end, self.draw_below(end as u32 + 1) as usize);
        }
        registers
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.draw_below(items.len() as u32) as usize]
    }

    fn draw_value(&mut self) -> u32 {
        if self.draw_below(2) == 0 {
            self.pick(&SPECIAL_VALUES)
        } else {
            self.draw()
        }
    }

    fn draw_immediate(&mut self) -> i32 {
        if self.draw_below(2) == 0 {
            self.pick(&SPECIAL_IMMEDIATES)
        } else {
            self.draw_below(4096) as i32 - 2048
        }
    }

    fn draw_register(&mut self) -> usize {
        self.draw_below(32) as usize
    }

    fn draw_source(&mut self, rd: usize) -> usize {
        if self.draw_below(3) == 0 {
            rd
        } else {
            self.draw_register()
        }
    }

    fn draw_destination(&mut self) -> usize {
        let rd = self.draw_register();
        if matches!(rd, RA | SP | A0) && self.draw_below(8) != 0 {
            T0 + self.draw_below(5) as usize
        } else {
            rd
        }
    }
}

fn generate_shift(random: &mut Random<'_>) -> u32 {
    let shamt = random.draw_below(32) as i32;
    let rd = random.draw_destination();
    let rs1 = random.draw_source(rd);
    match random.draw_below(3) {
        0 => i(SLLI, rd, rs1, shamt),
        1 => i(SRLI, rd, rs1, shamt),
        _ => i(SRAI, rd, rs1, 0x400 | shamt),
    }
}

fn generate_access(random: &mut Random<'_>, build: impl FnOnce(&mut Random<'_>, usize, i32) -> u32) -> u32 {
    match random.draw_below(20) {
        0..=6 => {
            let offset = -1 - random.draw_below(2048) as i32;
            build(random, SP, offset)
        }
        7..=13 => {
            let offset = random.draw_below(2048) as i32;
            build(random, A0, offset)
        }
        14..=16 => {
            let base = random.pick(&[GP, TP]);
            let offset = random.draw_immediate();
            build(random, base, offset)
        }
        _ => {
            let base = random.draw_register();
            let offset = random.draw_immediate();
            build(random, base, offset)
        }
    }
}

fn draw_jump_offset(random: &mut Random<'_>, index: i32, len: u32) -> i32 {
    let target = random.draw_below(len + 2) as i32 - 1;
    4 * (target - index) + random.pick(&[0, 0, 0, 2])
}

fn draw_odd_word(random: &mut Random<'_>) -> u32 {
    match random.draw_below(3) {
        0 => random.draw(),
        1 => random.pick(&SYSTEM_WORDS),
        _ => random.pick(&OPCODES) | (random.draw() & !0x7F),
    }
}
