//! The `rv32im` interpreter, the oracle and the fallback of the sandbox.
//! Runs one guest call instruction by instruction with an exact fuel count, takes over at the pc of every exit of the JIT, and holds the field decoders, the opcode names and the jump target check that the JIT shares.
// @SECURITY Guest instructions run in safe Rust, and every raw memory access goes through `MmuSandbox::load` and `store` in the parent module, which owns all `unsafe` of the sandbox
#![forbid(unsafe_code)]

use core::hint::cold_path;

use super::{GuestFault, MmuSandbox, RETURN_SENTINEL_PC, SandboxTrap, VerifiedNak};
use nak_abi::ARENA_CODE_OFFSET;

pub(super) const RA: usize = 1;
pub(super) const SP: usize = 2;
pub(super) const A0: usize = 10;
pub(super) const A7: usize = 17;
pub(super) const OP_LUI: u32 = 0x37;
pub(super) const OP_AUIPC: u32 = 0x17;
pub(super) const OP_JAL: u32 = 0x6F;
pub(super) const OP_JALR: u32 = 0x67;
pub(super) const OP_BRANCH: u32 = 0x63;
pub(super) const OP_LOAD: u32 = 0x03;
pub(super) const OP_STORE: u32 = 0x23;
pub(super) const OP_IMM: u32 = 0x13;
pub(super) const OP_REG: u32 = 0x33;
pub(super) const OP_MISC_MEM: u32 = 0x0F;
pub(super) const OP_SYSTEM: u32 = 0x73;
pub(super) const ECALL: u32 = 0x0000_0073;
pub(super) const EBREAK: u32 = 0x0010_0073;
pub(super) const UNIMP: u32 = 0xC000_1073;

/// `rv32im` interpreter state for one guest; memory is passed in separately for split borrows.
pub(super) struct Cpu {
    pub(super) regs: [u32; 32],
    pc: u32,
    /// Instruction words padded with `0x0000_0000` to `(code_len + 1).next_power_of_two()`.
    pub(super) code: Box<[u32]>,
    code_len: u32,
    code_mask: usize,
}

impl Cpu {
    pub(super) fn new(image: &VerifiedNak<'_>) -> Self {
        let words = image.code.as_chunks::<4>().0;
        // @SECURITY: The `+ 1` guarantees a `0x0000_0000` word after the last instruction, so
        // sequential fall-through always hits `GuestPanic`. Without it, a power-of-two `code_len`
        // would wrap through `code_mask` back to `code[0]`: an infinite loop with no jump at all.
        let mut code = vec![0u32; (words.len() + 1).next_power_of_two()].into_boxed_slice();
        for (dst, src) in code.iter_mut().zip(words) {
            *dst = u32::from_le_bytes(*src);
        }
        Self {
            regs: [0; 32],
            pc: 0,
            code_len: words.len() as u32,
            code_mask: code.len() - 1,
            code,
        }
    }

    /// Runs the guest entry point with `a0` until it returns to `RETURN_SENTINEL_PC`, traps, or
    /// executes `fuel` instructions. `Ok` carries the number of executed instructions.
    pub(super) fn call(
        &mut self,
        mem: &mut MmuSandbox,
        a0: u32,
        fuel: u32,
    ) -> Result<u32, GuestFault> {
        self.reset_registers(mem, a0);
        let entry_pc = mem.layout.entry_pc;
        self.resume(mem, entry_pc, fuel, fuel)
    }

    pub(super) fn resume(
        &mut self,
        mem: &mut MmuSandbox,
        pc: u32,
        mut remaining: u32,
        fuel: u32,
    ) -> Result<u32, GuestFault> {
        self.pc = pc;
        loop {
            if remaining == 0 {
                cold_path();
                return Err(GuestFault {
                    pc: self.pc,
                    trap: SandboxTrap::OutOfFuel {
                        instruction_limit: fuel,
                    },
                });
            }
            remaining -= 1;
            match self.step(mem) {
                // @INVARIANT: `self.pc` changes only after a successful `step`, so on a trap it
                // still points at the faulting instruction.
                Ok(Flow::Next(pc)) => self.pc = pc,
                Ok(Flow::Return) => return Ok(fuel - remaining),
                Err(trap) => {
                    cold_path();
                    return Err(GuestFault { pc: self.pc, trap });
                }
            }
        }
    }

    pub(super) fn reset_registers(&mut self, mem: &MmuSandbox, a0: u32) {
        self.regs = [0; 32];
        self.regs[RA] = RETURN_SENTINEL_PC;
        self.regs[SP] = mem.layout.stack_top;
        self.regs[A0] = a0;
    }

    #[inline(always)]
    fn step(&mut self, mem: &mut MmuSandbox) -> Result<Flow, SandboxTrap> {
        let pc = self.pc;
        // @INVARIANT: `pc` is either a `checked_target` or `+ 4` past a valid instruction, so its
        // index is `<= code_len` (at worst the padding word).
        // @SECURITY: The mask also keeps speculative fetches inside `code` (Spectre v1).
        let insn = self.code[(pc.wrapping_sub(ARENA_CODE_OFFSET) >> 2) as usize & self.code_mask];
        let next = pc.wrapping_add(4);
        match decode_opcode(insn) {
            OP_LUI => self.write_reg(rd(insn), imm_u(insn)),
            OP_AUIPC => self.write_reg(rd(insn), pc.wrapping_add(imm_u(insn))),
            OP_JAL => {
                let target = self.checked_target(pc.wrapping_add(imm_j(insn)))?;
                self.write_reg(rd(insn), next);
                return Ok(Flow::Next(target));
            }
            OP_JALR => return self.exec_jalr(insn, next),
            OP_BRANCH => return self.exec_branch(insn, pc, next),
            OP_LOAD => self.exec_load(mem, insn)?,
            OP_STORE => self.exec_store(mem, insn)?,
            OP_IMM => self.exec_op_imm(insn)?,
            OP_REG => self.exec_op(insn)?,
            OP_MISC_MEM if funct3(insn) == 0 => {}
            OP_SYSTEM => {
                return Err(match insn {
                    ECALL => SandboxTrap::UnsupportedSyscall(self.regs[A7]),
                    EBREAK | UNIMP => SandboxTrap::GuestPanic,
                    _ => SandboxTrap::IllegalInstruction(insn),
                });
            }
            _ if insn == 0 => return Err(SandboxTrap::GuestPanic),
            _ => return Err(SandboxTrap::IllegalInstruction(insn)),
        }
        Ok(Flow::Next(next))
    }

    #[inline(always)]
    fn write_reg(&mut self, rd: usize, val: u32) {
        if rd != 0 {
            self.regs[rd] = val;
        }
    }

    /// Every taken jump lands on an aligned instruction inside `.text` (never in the padding).
    #[inline(always)]
    fn checked_target(&self, target: u32) -> Result<u32, SandboxTrap> {
        if find_target_index(target, self.code_len).is_none() {
            cold_path();
            return Err(SandboxTrap::InvalidCodeTarget(target));
        }
        Ok(target)
    }

    #[inline(always)]
    fn exec_jalr(&mut self, insn: u32, next: u32) -> Result<Flow, SandboxTrap> {
        if funct3(insn) != 0 {
            return Err(SandboxTrap::IllegalInstruction(insn));
        }
        // @INVARIANT: The target is read from `rs1` before `rd` is written, because the canonical
        // far call `auipc ra, hi; jalr ra, ra, lo` uses the same register for both.
        let target = self.regs[rs1(insn)].wrapping_add(imm_i(insn)) & !1;
        if target == RETURN_SENTINEL_PC {
            return Ok(Flow::Return);
        }
        let target = self.checked_target(target)?;
        self.write_reg(rd(insn), next);
        Ok(Flow::Next(target))
    }

    #[inline(always)]
    fn exec_branch(&self, insn: u32, pc: u32, next: u32) -> Result<Flow, SandboxTrap> {
        let (a, b) = (self.regs[rs1(insn)], self.regs[rs2(insn)]);
        let taken = match funct3(insn) {
            0 => a == b,
            1 => a != b,
            4 => (a as i32) < (b as i32),
            5 => (a as i32) >= (b as i32),
            6 => a < b,
            7 => a >= b,
            _ => return Err(SandboxTrap::IllegalInstruction(insn)),
        };
        if taken {
            Ok(Flow::Next(
                self.checked_target(pc.wrapping_add(imm_b(insn)))?,
            ))
        } else {
            Ok(Flow::Next(next))
        }
    }

    #[inline(always)]
    fn exec_load(&mut self, mem: &MmuSandbox, insn: u32) -> Result<(), SandboxTrap> {
        let addr = self.regs[rs1(insn)].wrapping_add(imm_i(insn));
        let val = match funct3(insn) {
            0 => i8::from_le_bytes(mem.load(addr)?) as u32,
            1 => i16::from_le_bytes(mem.load(addr)?) as u32,
            2 => u32::from_le_bytes(mem.load(addr)?),
            4 => u8::from_le_bytes(mem.load(addr)?) as u32,
            5 => u16::from_le_bytes(mem.load(addr)?) as u32,
            _ => return Err(SandboxTrap::IllegalInstruction(insn)),
        };
        self.write_reg(rd(insn), val);
        Ok(())
    }

    #[inline(always)]
    fn exec_store(&self, mem: &mut MmuSandbox, insn: u32) -> Result<(), SandboxTrap> {
        let addr = self.regs[rs1(insn)].wrapping_add(imm_s(insn));
        let val = self.regs[rs2(insn)];
        match funct3(insn) {
            0 => mem.store(addr, [val as u8]),
            1 => mem.store(addr, (val as u16).to_le_bytes()),
            2 => mem.store(addr, val.to_le_bytes()),
            _ => Err(SandboxTrap::IllegalInstruction(insn)),
        }
    }

    #[inline(always)]
    fn exec_op_imm(&mut self, insn: u32) -> Result<(), SandboxTrap> {
        let a = self.regs[rs1(insn)];
        let imm = imm_i(insn);
        let shamt = imm & 31;
        // Shifts: `funct7` covers `imm[11:5]`, so a set `shamt[5]` (RV64 only) is illegal here.
        let val = match (funct3(insn), funct7(insn)) {
            (0, _) => a.wrapping_add(imm),
            (2, _) => ((a as i32) < (imm as i32)) as u32,
            (3, _) => (a < imm) as u32,
            (4, _) => a ^ imm,
            (6, _) => a | imm,
            (7, _) => a & imm,
            (1, 0x00) => a << shamt,
            (5, 0x00) => a >> shamt,
            (5, 0x20) => ((a as i32) >> shamt) as u32,
            _ => return Err(SandboxTrap::IllegalInstruction(insn)),
        };
        self.write_reg(rd(insn), val);
        Ok(())
    }

    #[inline(always)]
    fn exec_op(&mut self, insn: u32) -> Result<(), SandboxTrap> {
        let (a, b) = (self.regs[rs1(insn)], self.regs[rs2(insn)]);
        let val = match (funct7(insn), funct3(insn)) {
            (0x00, 0) => a.wrapping_add(b),
            (0x20, 0) => a.wrapping_sub(b),
            (0x00, 1) => a << (b & 31),
            (0x00, 2) => ((a as i32) < (b as i32)) as u32,
            (0x00, 3) => (a < b) as u32,
            (0x00, 4) => a ^ b,
            (0x00, 5) => a >> (b & 31),
            (0x20, 5) => ((a as i32) >> (b & 31)) as u32,
            (0x00, 6) => a | b,
            (0x00, 7) => a & b,
            (0x01, f3) => exec_m(f3, a, b),
            _ => return Err(SandboxTrap::IllegalInstruction(insn)),
        };
        self.write_reg(rd(insn), val);
        Ok(())
    }
}

pub(super) const fn decode_opcode(insn: u32) -> u32 {
    insn & 0x7F
}

pub(super) const fn rd(insn: u32) -> usize {
    ((insn >> 7) & 31) as usize
}

pub(super) const fn rs1(insn: u32) -> usize {
    ((insn >> 15) & 31) as usize
}

pub(super) const fn rs2(insn: u32) -> usize {
    ((insn >> 20) & 31) as usize
}

pub(super) const fn funct3(insn: u32) -> u32 {
    (insn >> 12) & 7
}

pub(super) const fn funct7(insn: u32) -> u32 {
    insn >> 25
}

pub(super) const fn imm_i(insn: u32) -> u32 {
    ((insn as i32) >> 20) as u32
}

pub(super) const fn imm_s(insn: u32) -> u32 {
    (((insn as i32) >> 20) as u32 & !31) | ((insn >> 7) & 31)
}

pub(super) const fn imm_b(insn: u32) -> u32 {
    (((insn as i32) >> 19) as u32 & !0xFFF)
        | ((insn << 4) & 0x800)
        | ((insn >> 20) & 0x7E0)
        | ((insn >> 7) & 0x1E)
}

pub(super) const fn imm_u(insn: u32) -> u32 {
    insn & 0xFFFF_F000
}

pub(super) const fn imm_j(insn: u32) -> u32 {
    (((insn as i32) >> 11) as u32 & !0xF_FFFF)
        | (insn & 0xF_F000)
        | ((insn >> 9) & 0x800)
        | ((insn >> 20) & 0x7FE)
}

pub(super) fn find_target_index(target: u32, code_len: u32) -> Option<u32> {
    let index = target.wrapping_sub(ARENA_CODE_OFFSET) >> 2;
    (target & 3 == 0 && target >= ARENA_CODE_OFFSET && index < code_len).then_some(index)
}

/// `M` extension with the RISC-V results for division by zero and `i32::MIN / -1` (no trap).
const fn exec_m(funct3: u32, a: u32, b: u32) -> u32 {
    let (sa, sb) = (a as i32, b as i32);
    match funct3 {
        0 => a.wrapping_mul(b),
        1 => ((sa as i64 * sb as i64) >> 32) as u32,
        2 => ((sa as i64 * b as i64) >> 32) as u32,
        3 => ((a as u64 * b as u64) >> 32) as u32,
        4 if b == 0 => u32::MAX,
        4 => sa.wrapping_div(sb) as u32,
        5 if b == 0 => u32::MAX,
        5 => a / b,
        6 if b == 0 => a,
        6 => sa.wrapping_rem(sb) as u32,
        _ if b == 0 => a,
        _ => a % b,
    }
}

enum Flow {
    Next(u32),
    Return,
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::*;
    use crate::measure::measure;
    use crate::sandbox::test_support::*;
    use crate::sandbox::verify_nak;

    const RISCV_TEST_IMAGES: usize = 49;
    const RISCV_TEST_FUEL: u32 = 100_000;
    const TESTNUM: usize = 3;

    /// The slowest of the three loops on the JIT times 0.016 s sizes `MAX_FRAME_INSTRUCTIONS`.
    fn measure_program(name: &str, program: &[u32]) {
        let image = sign_code(program);
        let nak = verify_nak(&image).unwrap();
        let (mut mem, mut cpu) = (MmuSandbox::new(&nak).unwrap(), Cpu::new(&nak));
        let a0 = mem.layout.frame_arena_offset;
        measure_engine(name, || cpu.call(&mut mem, a0, u32::MAX));
        #[cfg(target_arch = "x86_64")]
        {
            let native = crate::sandbox::jit::NativeCode::new(&nak).unwrap();
            measure_engine(&format!("{name} on the JIT"), || {
                native.call(&mut cpu, &mut mem, a0, u32::MAX)
            });
        }
    }

    fn measure_engine(name: &str, mut call: impl FnMut() -> Result<u32, GuestFault>) {
        let rate = measure(name, "instruction", || {
            u64::from(call().expect("the loop must return"))
        });
        if let Some(rate) = rate {
            println!("{name}: 16 ms holds {:.0} instructions", rate * 0.016);
        }
    }

    #[test]
    #[ignore]
    fn measure_interpreter_alu_loop() {
        let program = [
            &li(T0, 25_000_000)[..],
            &[i(ADDI, T0, T0, -1), b(BNE, T0, ZERO, -4), ret()],
        ]
        .concat();
        measure_program("interpreter ALU-only loop", &program);
    }

    #[test]
    #[ignore]
    fn measure_interpreter_load_store_loop() {
        let program = [
            &li(T0, 12_500_000)[..],
            &[
                s(SW, A0, T0, 0),
                i(LW, T1, A0, 0),
                i(ADDI, T0, T0, -1),
                b(BNE, T0, ZERO, -12),
                ret(),
            ],
        ]
        .concat();
        measure_program("interpreter load/store loop", &program);
    }

    #[test]
    #[ignore]
    fn measure_interpreter_unpredictable_branch_loop() {
        // The branch on the top bit of an LCG state mispredicts half the time, the floor for real code.
        let program = [
            &li(S1, 1_664_525)[..],
            &li(S2, 1_013_904_223)[..],
            &li(T0, 7_500_000)[..],
            &[
                i(ADDI, S0, ZERO, 1),
                r(MUL, S0, S0, S1),
                r(ADD, S0, S0, S2),
                i(SRLI, T1, S0, 31),
                b(BEQ, T1, ZERO, 8),
                r(SUB, S0, S0, S1),
                i(ADDI, T0, T0, -1),
                b(BNE, T0, ZERO, -24),
                ret(),
            ],
        ]
        .concat();
        measure_program("interpreter unpredictable branch loop", &program);
    }

    #[test]
    fn rv32im_executes_alu_mul_div_edge_cases_and_jalr_ra_ra_clobber() {
        // Words from `llvm-objdump` of LLVM's integrated assembler (`riscv32im`, `.option norvc`).
        let golden = [
            (r(ADD, A0, A1, A2), 0x00c5_8533, "add a0, a1, a2"),
            (r(SUB, T0, T1, T2), 0x4073_02b3, "sub t0, t1, t2"),
            (r(MULHSU, A0, A1, A2), 0x02c5_a533, "mulhsu a0, a1, a2"),
            (r(SRA, S0, S1, A5), 0x40f4_d433, "sra s0, s1, a5"),
            (i(ADDI, A0, A1, -2048), 0x8005_8513, "addi a0, a1, -2048"),
            (i(ADDI, A0, A1, 2047), 0x7ff5_8513, "addi a0, a1, 2047"),
            (i(SRAI, A0, A1, 0x400 | 31), 0x41f5_d513, "srai a0, a1, 31"),
            (i(LB, A0, SP, -1), 0xfff1_0503, "lb a0, -1(sp)"),
            (i(LHU, T1, A3, 2047), 0x7ff6_d303, "lhu t1, 2047(a3)"),
            (i(JALR, RA, RA, 12), 0x00c0_80e7, "jalr ra, 12(ra)"),
            (s(SW, SP, A0, -2048), 0x80a1_2023, "sw a0, -2048(sp)"),
            (s(SH, T0, A1, 2047), 0x7eb2_9fa3, "sh a1, 2047(t0)"),
            (b(BEQ, A0, A1, -4096), 0x80b5_0063, "beq a0, a1, -4096"),
            (b(BNE, A0, A1, 4094), 0x7eb5_1fe3, "bne a0, a1, 4094"),
            (b(BLTU, T0, T1, -2), 0xfe62_efe3, "bltu t0, t1, -2"),
            (u(LUI, A0, 0xFFFFF), 0xffff_f537, "lui a0, 0xfffff"),
            (u(AUIPC, RA, 0x80000), 0x8000_0097, "auipc ra, 0x80000"),
            (j(RA, -1_048_576), 0x8000_00ef, "jal ra, -1048576"),
            (j(ZERO, 1_048_574), 0x7fff_f06f, "jal zero, 1048574"),
            (j(RA, 2048), 0x0010_00ef, "jal ra, 2048"),
        ];
        for (ours, llvm, asm) in golden {
            assert_eq!(ours, llvm, "{asm}");
        }
        // The interpreter's own immediate decoders against the same LLVM words.
        let immediates = [
            (imm_i(0x8005_8513), -2048, "I min"),
            (imm_i(0x7ff5_8513), 2047, "I max"),
            (imm_s(0x80a1_2023), -2048, "S min"),
            (imm_s(0x7eb2_9fa3), 2047, "S max"),
            (imm_b(0x80b5_0063), -4096, "B min"),
            (imm_b(0x7eb5_1fe3), 4094, "B max"),
            (imm_b(0xfe62_efe3), -2, "B -2"),
            (imm_j(0x8000_00ef), -1_048_576, "J min"),
            (imm_j(0x7fff_f06f), 1_048_574, "J max"),
            (imm_j(0x0010_00ef), 2048, "J imm[11]"),
        ];
        for (decoded, expected, name) in immediates {
            assert_eq!(decoded as i32, expected, "{name}");
        }

        let pc = |index: u32| ARENA_CODE_OFFSET + 4 * index;

        let p1 = [
            u(LUI, T0, 0x80000),
            i(ADDI, T1, ZERO, -1),
            r(DIV, A0, T0, T1),
            r(REM, A1, T0, T1),
            r(DIV, A2, T0, ZERO),
            r(DIVU, A3, T0, ZERO),
            r(REM, A4, T0, ZERO),
            r(REMU, A5, T0, ZERO),
            i(ADDI, T2, ZERO, 2),
            r(MULH, A6, T2, T1),
            r(MULHSU, S2, T2, T1),
            r(MULHSU, S3, T1, T2),
            r(MULHU, S4, T1, T2),
            i(ADDI, ZERO, ZERO, 5),
            r(ADD, A7, ZERO, ZERO),
            u(LUI, T3, 0xDEADC),
            i(ADDI, T3, T3, -0x111),
            s(SW, SP, T3, -7),
            i(LB, S5, SP, -7),
            i(LHU, S6, SP, -7),
            i(LW, S7, SP, -7),
            r(MUL, S8, T3, T1),
            i(SRAI, S9, T0, 0x400 | 31),
            i(SRLI, S10, T0, 31),
            r(SLT, S11, T0, ZERO),
            r(SLTU, T4, T0, ZERO),
            ret(),
        ];
        let len = p1.len() as u32;
        let GuestRun { result, regs, .. } = run_program(&p1, len);
        assert_eq!(result, Ok(len), "fuel == instruction count must suffice");
        let expected = [
            (A0, 0x8000_0000, "i32::MIN / -1"),
            (A1, 0, "i32::MIN % -1"),
            (A2, u32::MAX, "DIV by 0"),
            (A3, u32::MAX, "DIVU by 0"),
            (A4, 0x8000_0000, "REM by 0 = rs1"),
            (A5, 0x8000_0000, "REMU by 0 = rs1"),
            (A6, u32::MAX, "MULH(2, -1)"),
            (S2, 1, "MULHSU(2, 0xFFFF_FFFF): rs2 unsigned"),
            (S3, u32::MAX, "MULHSU(-1, 2): rs1 signed"),
            (S4, 1, "MULHU(0xFFFF_FFFF, 2)"),
            (ZERO, 0, "x0 after addi zero, zero, 5"),
            (A7, 0, "add a7, zero, zero"),
            (
                S5,
                0xFFFF_FFEF,
                "LB sign-extends the little-endian low byte",
            ),
            (S6, 0xBEEF, "LHU zero-extends"),
            (S7, 0xDEAD_BEEF, "unaligned LW"),
            (S8, 0x2152_4111, "MUL wraps"),
            (S9, u32::MAX, "SRAI"),
            (S10, 1, "SRLI"),
            (S11, 1, "SLT is signed"),
            (T4, 0, "SLTU is unsigned"),
        ];
        for (reg, value, name) in expected {
            assert_eq!(regs[reg], value, "{name}");
        }
        assert_eq!(
            run_program(&p1, len - 1).result,
            Err(GuestFault {
                pc: pc(len - 1),
                trap: SandboxTrap::OutOfFuel {
                    instruction_limit: len - 1
                }
            }),
            "every instruction (including `ret`) costs exactly 1 fuel"
        );

        // Every arm P1 leaves untouched, with operands that give each wrong variant a different value.
        let p1b = [
            i(ADDI, T0, ZERO, -1),
            i(ADDI, T1, ZERO, 1),
            i(ADDI, T2, ZERO, 33),
            r(SLL, A0, T1, T2),
            r(SRL, A1, T0, T2),
            r(SRA, A2, T0, T2),
            r(XOR, A3, T0, T1),
            r(OR, A4, T1, T2),
            r(AND, A5, T0, T2),
            i(SLTI, A6, T0, 0),
            i(SLTIU, A7, T0, 0),
            i(XORI, S2, T0, 0x0F),
            i(ORI, S3, T1, 0x0E),
            i(ANDI, S4, T0, 0x0F),
            i(SLLI, S5, T1, 4),
            u(AUIPC, S6, 1),
            u(LUI, S7, 0xDEADC),
            i(ADDI, S7, S7, -0x111),
            s(SW, SP, S7, -8),
            s(SW, SP, T1, -4),
            s(SB, SP, T1, -8),
            s(SH, SP, T0, -6),
            i(LW, S8, SP, -8),
            i(LW, S9, SP, -4),
            i(LH, S10, SP, -6),
            i(LBU, S11, SP, -7),
            r(DIVU, T3, T0, T2),
            r(REMU, T4, T0, T2),
            b(BLT, T0, T1, 8),
            i(ORI, S0, S0, 1),
            b(BGE, T0, T1, 8),
            i(ORI, S0, S0, 2),
            b(BLTU, T0, T1, 8),
            i(ORI, S0, S0, 4),
            b(BGEU, T0, T1, 8),
            i(ORI, S0, S0, 8),
            ret(),
        ];
        let len = p1b.len() as u32;
        let GuestRun { result, regs, .. } = run_program(&p1b, len);
        assert_eq!(result, Ok(len - 2), "BLT and BGEU skip their markers");
        let expected = [
            (A0, 2, "SLL masks the shift amount to 5 bits"),
            (A1, 0x7FFF_FFFF, "SRL is logical"),
            (A2, u32::MAX, "SRA is arithmetic"),
            (A3, 0xFFFF_FFFE, "XOR"),
            (A4, 33, "OR"),
            (A5, 33, "AND"),
            (A6, 1, "SLTI is signed"),
            (A7, 0, "SLTIU is unsigned"),
            (S2, 0xFFFF_FFF0, "XORI"),
            (S3, 0x0F, "ORI"),
            (S4, 0x0F, "ANDI"),
            (S5, 16, "SLLI"),
            (S6, pc(15) + 0x1000, "AUIPC adds the shifted immediate"),
            (S8, 0xFFFF_BE01, "SB writes 1 byte and SH writes 2"),
            (S9, 1, "SH does not spill into the next word"),
            (S10, u32::MAX, "LH sign-extends"),
            (S11, 0xBE, "LBU zero-extends"),
            (T3, 0x07C1_F07C, "DIVU is unsigned"),
            (T4, 3, "REMU is unsigned"),
            (S0, 6, "BLT/BGE are signed, BLTU/BGEU unsigned"),
        ];
        for (reg, value, name) in expected {
            assert_eq!(regs[reg], value, "{name}");
        }

        // `jalr ra, ra, 12` must read `ra` before writing it: the wrong order jumps to 0x1018.
        let p2 = [
            i(ADDI, S0, RA, 0),
            u(AUIPC, RA, 0),
            i(JALR, RA, RA, 12),
            UNIMP,
            i(ADDI, A0, RA, 0),
            i(JALR, ZERO, S0, 0),
        ];
        let GuestRun { result, regs, .. } = run_program(&p2, 100);
        assert_eq!(result, Ok(5), "the UNIMP word is jumped over");
        assert_eq!(regs[A0], pc(3), "link register of jalr ra, ra, 12");

        use SandboxTrap::*;
        let fault = |index: u32, trap: SandboxTrap| {
            Err(GuestFault {
                pc: pc(index),
                trap,
            })
        };
        let slli_rv64 = i(SLLI, A0, A0, 32);
        let traps = [
            (
                "JALR outside .text",
                vec![u(LUI, T0, 0x80001), i(JALR, ZERO, T0, 0)],
                fault(1, InvalidCodeTarget(0x8000_1000)),
            ),
            (
                "misaligned JALR",
                vec![u(LUI, T0, 1), i(ADDI, T0, T0, 2), i(JALR, ZERO, T0, 0)],
                fault(2, InvalidCodeTarget(0x1002)),
            ),
            (
                "branch below .text",
                vec![b(BEQ, ZERO, ZERO, -8)],
                fault(0, InvalidCodeTarget(0xFF8)),
            ),
            (
                "JAL into the padding",
                vec![j(ZERO, 4)],
                fault(0, InvalidCodeTarget(0x1004)),
            ),
            ("UNIMP", vec![UNIMP], fault(0, GuestPanic)),
            ("EBREAK", vec![EBREAK], fault(0, GuestPanic)),
            ("zero word", vec![0], fault(0, GuestPanic)),
            (
                "ECALL",
                vec![i(ADDI, A7, ZERO, 7), ECALL],
                fault(1, UnsupportedSyscall(7)),
            ),
            (
                "F extension",
                vec![FLW_FT0_A0],
                fault(0, IllegalInstruction(FLW_FT0_A0)),
            ),
            (
                "RV64 shamt[5]",
                vec![slli_rv64],
                fault(0, IllegalInstruction(slli_rv64)),
            ),
            (
                "load from the Null Page",
                vec![i(LW, A0, ZERO, 0)],
                fault(
                    0,
                    MemoryAccessViolation {
                        addr: 0,
                        size: 4,
                        is_write: false,
                    },
                ),
            ),
            (
                "fall-through past a power-of-two code length",
                vec![NOP; 4],
                fault(4, GuestPanic),
            ),
        ];
        for (name, code, expected) in traps {
            assert_eq!(run_program(&code, 1_000).result, expected, "{name}");
        }
    }

    #[test]
    fn riscv_tests_rv32ui_and_rv32um_pass_on_both_engines() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("riscv-tests");
        let paths: Vec<_> = ["rv32ui", "rv32um"]
            .iter()
            .flat_map(|suite| fs::read_dir(root.join(suite)).unwrap())
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "nak"))
            .collect();
        assert_eq!(paths.len(), RISCV_TEST_IMAGES, "{}", root.display());
        let failures: Vec<String> = paths
            .iter()
            .filter_map(|path| {
                let image = fs::read(path).unwrap();
                let nak = verify_nak(&image).unwrap();
                let interpreted = run_engine(&nak, RISCV_TEST_FUEL, Cpu::call);
                #[cfg(target_arch = "x86_64")]
                {
                    let native = crate::sandbox::jit::NativeCode::new(&nak).unwrap();
                    let jit = run_engine(&nak, RISCV_TEST_FUEL, |cpu, mem, a0, fuel| {
                        native.call(cpu, mem, a0, fuel)
                    });
                    if jit != interpreted {
                        return Some(format!(
                            "{}: the JIT ended with {:?} at TESTNUM {} and the interpreter with {:?} at TESTNUM {}",
                            path.display(),
                            jit.result,
                            jit.regs[TESTNUM],
                            interpreted.result,
                            interpreted.regs[TESTNUM],
                        ));
                    }
                }
                (interpreted.result.is_err() || interpreted.regs[A0] != 0).then(|| {
                    format!(
                        "{}: {:?} with a0 {} at TESTNUM {}",
                        path.display(),
                        interpreted.result,
                        interpreted.regs[A0],
                        interpreted.regs[TESTNUM],
                    )
                })
            })
            .collect();
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
}
