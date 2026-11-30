//! Single pass `x86_64` JIT compiler that translates guest `.text` ahead of execution when a `NakInstance` is created.
//! Isolates executable code from its read only instruction table behind a guard page, charges fuel per basic block, claims only memory faults inside the Arena reservation, and hands every exit to the interpreter at the exact guest `pc`.

use core::arch::naked_asm;
use core::cell::Cell;
use core::cmp::Reverse;
use core::mem::offset_of;
use core::ptr::NonNull;
use std::env;
use std::fs::{DirBuilder, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use super::interpreter::{
    Cpu, OP_AUIPC, OP_BRANCH, OP_IMM, OP_JAL, OP_JALR, OP_LOAD, OP_LUI, OP_MISC_MEM, OP_REG,
    OP_STORE, decode_opcode, find_target_index, funct3, funct7, imm_b, imm_i, imm_j, imm_s, imm_u,
    rd, rs1, rs2,
};
use super::os::{self, native_code};
use super::{CRASH_DIR, GuestFault, MmuSandbox, SandboxTrap, TOTAL_RESERVE_BYTES, VerifiedNak};
use crate::data_dir::{CRASH_REPORT_PREFIX, CRASH_REPORT_SUFFIX};
use crate::os::files::{restrict_dir_to_owner, restrict_file_to_owner};
use nak_abi::nak_file::{ARENA_CODE_OFFSET, OS_PAGE_SIZE};
use x86_64::{Encoder, GuestRegister, HostRegister, PINNED_COUNT};

mod x86_64;

// @INVARIANT Every normal exit writes `eax` last, and a 32 bit write clears the upper half of `rax`, so the all ones value comes only from the fault handler
pub(super) const FAULT_EXIT_PC: u64 = u64::MAX;
const REGISTER_BLOCK_BYTES: usize = 128;
const PAGE_BYTES: usize = OS_PAGE_SIZE as usize;
const MAX_NATIVE_CODE_BYTES: usize = 1 << 30;
const LOOP_WEIGHT: u64 = 10;
const FRAME_SETUP_MASK: u32 = 0x800F_FFFF;
const FRAME_SETUP: u32 = 0x8001_0113;
const FETCH_BLOCK_BYTES: usize = 64;
const MAX_KEPT_LOOP_INSTRUCTIONS: u32 = 9;
const SAMPLE_WEIGHT: u64 = 65_536;
// @INVARIANT `jump_through_table` reads `count` at entry + 4 and scales the index by 8
const _: () = assert!(offset_of!(TableEntry, count) == 4 && size_of::<TableEntry>() == 8);
const ISSUES_URL: &str = "https://github.com/nak-labs/nak/issues";
const REPORTED_CODE_BYTES: usize = 64;
const REPORTED_SIGNATURE_BYTES: usize = 8;

thread_local! {
    static NATIVE_RUN: Cell<Option<NativeRun>> = const { Cell::new(None) };
    static FAULT_ADDRESS: Cell<usize> = const { Cell::new(0) };
}

#[rustfmt::skip]
pub(super) struct NativeCode {
    base         : NonNull<u8>,
    len          : usize,
    code_bytes   : usize,
    code_len     : u32,
    entry_offset : usize,
    table_offset : usize,
    table_len    : usize,
    epilogue     : usize,
    pinned_mask  : u32,
    static_ranks : [u8; 32],
    signature    : [u8; 64],
}

// @SAFETY The code region behind `base` is owned by this value and by no other pointer, and a run sets `NATIVE_RUN` and reads `FAULT_ADDRESS` on the thread that calls it, so a move to another thread hands over the code with its fault state
unsafe impl Send for NativeCode {}

impl NativeCode {
    pub(super) fn new(image: &VerifiedNak<'_>) -> io::Result<Self> {
        Self::build(image, rank_registers)
    }

    pub(super) fn pinned_mask(&self) -> u32 {
        self.pinned_mask
    }

    pub(super) fn rebuild(
        &self,
        words: &[u32],
        entry_pc: u32,
        ranking: &[usize],
    ) -> io::Result<Self> {
        Self::build_from_words(words, entry_pc, self.signature, ranking, self.static_ranks)
    }

    pub(super) fn rank_from_uses(&self, uses: &[u64; 32]) -> Vec<usize> {
        let mut ranking: Vec<usize> = (1..32).collect();
        ranking.sort_by_key(|&register| (Reverse(uses[register]), self.static_ranks[register]));
        ranking
    }

    pub(super) fn call(
        &self,
        cpu: &mut Cpu,
        mem: &mut MmuSandbox,
        a0: u32,
        fuel: u32,
    ) -> Result<u32, GuestFault> {
        cpu.reset_registers(mem, a0);
        let mut native_fuel = i64::from(fuel);
        let exit = self.run(&mut cpu.regs, &mut native_fuel, mem);
        if exit.pc == FAULT_EXIT_PC {
            return self.recover_from_fault(cpu, mem, exit.fault_ip, native_fuel, fuel);
        }
        let pc = exit.pc as u32;
        let remaining = self.calculate_fuel_left(pc, native_fuel);
        cpu.resume(mem, pc, remaining, fuel)
    }

    /// Runs one guest call in slices of `slice` instructions, with the fuel and the faults of `call`, and hands
    /// `on_sample` the code and the `(index, count)` of the block where each slice ends. Once `on_sample` returns `false`
    /// the rest of the call runs in one piece.
    pub(super) fn call_sampled(
        &self,
        cpu: &mut Cpu,
        mem: &mut MmuSandbox,
        a0: u32,
        fuel: u32,
        slice: u32,
        slice_remaining: &mut u32,
        mut on_sample: impl FnMut(&[u32], u32, u32) -> bool,
    ) -> Result<u32, GuestFault> {
        let mut take_sample = |words: &[u32], index: u32, count: u32| {
            if on_sample(words, index, count) {
                slice
            } else {
                u32::MAX
            }
        };
        cpu.reset_registers(mem, a0);
        let mut frame_remaining = fuel;
        let mut pc = mem.layout.entry_pc;
        let table = self.get_table();
        loop {
            let Some(index) = find_target_index(pc, self.code_len) else {
                return cpu.resume(mem, pc, frame_remaining, fuel);
            };
            let entry = table[index as usize];
            if frame_remaining < entry.count {
                return cpu.resume(mem, pc, frame_remaining, fuel);
            }
            if *slice_remaining < entry.count {
                *slice_remaining = take_sample(cpu.code_words(), index, entry.count);
            }
            let budget = frame_remaining.min((*slice_remaining).max(entry.count));
            let mut native_fuel = i64::from(budget) - i64::from(entry.count);
            // @SECURITY `entry.code_offset` comes from the read-only jump table after checking
            // that `pc` is aligned inside `.text`, keeping mid-frame re-entry inside translated code
            let exit = self.run_at(
                &mut cpu.regs,
                &mut native_fuel,
                mem,
                entry.code_offset as usize,
            );
            if exit.pc == FAULT_EXIT_PC {
                let adjusted_fuel = native_fuel + i64::from(frame_remaining - budget);
                return self.recover_from_fault(cpu, mem, exit.fault_ip, adjusted_fuel, fuel);
            }
            let exit_pc = exit.pc as u32;
            let executed = budget - self.calculate_fuel_left(exit_pc, native_fuel);
            let frame_before = frame_remaining;
            frame_remaining -= executed;
            // @INVARIANT Every block checks fuel before executing, so `native_fuel < 0` holds
            // exclusively on a fuel exhaustion exit (slice expiry when `budget < frame_before`)
            if native_fuel < 0 && budget < frame_before {
                let exit_index = (exit_pc - ARENA_CODE_OFFSET) / 4;
                let exit_count = table[exit_index as usize].count;
                *slice_remaining = take_sample(cpu.code_words(), exit_index, exit_count);
                pc = exit_pc;
                continue;
            }
            *slice_remaining = (*slice_remaining).saturating_sub(executed);
            let result = cpu.resume(mem, exit_pc, frame_remaining, fuel);
            if let Ok(instructions) = result {
                let tail = instructions.saturating_sub(fuel - frame_remaining);
                *slice_remaining = (*slice_remaining).saturating_sub(tail);
            }
            if *slice_remaining == 0 {
                *slice_remaining = slice;
            }
            return result;
        }
    }

    fn build(image: &VerifiedNak<'_>, rank: impl FnOnce(&[u32]) -> Vec<usize>) -> io::Result<Self> {
        let words: Vec<u32> = image
            .envelope
            .code
            .as_chunks::<4>()
            .0
            .iter()
            .map(|word| u32::from_le_bytes(*word))
            .collect();
        let ranking = rank(&words);
        Self::build_from_words(
            &words,
            image.envelope.layout.entry_pc,
            image.envelope.header.signature,
            &ranking,
            calculate_ranks(&ranking),
        )
    }

    fn build_from_words(
        words: &[u32],
        entry_pc: u32,
        signature: [u8; 64],
        ranking: &[usize],
        static_ranks: [u8; 32],
    ) -> io::Result<Self> {
        if !native_code::install_fault_handler() {
            return Err(io::Error::other(
                "the native code fault handler is not installed",
            ));
        }
        let pinned_mask = calculate_pinned_mask(ranking);
        let entry = (entry_pc - ARENA_CODE_OFFSET) / 4;
        let translator = Translator::translate_words(words, entry, ranking);
        let code = translator.encoder.get_code();
        // @SECURITY Every rel32 jump and every `rip` relative reference must reach across the whole region
        if code.len() > MAX_NATIVE_CODE_BYTES {
            return Err(io::Error::other("the native code exceeds 1 GB"));
        }
        let table = translator.entries.as_slice();
        let code_bytes = code.len().next_multiple_of(PAGE_BYTES);
        let table_offset = calculate_table_offset(code.len());
        let table_bytes = size_of_val(table).next_multiple_of(PAGE_BYTES);
        let native = Self {
            base: os::reserve(table_offset + table_bytes)?,
            len: table_offset + table_bytes,
            code_bytes,
            code_len: words.len() as u32,
            entry_offset: translator.labels[entry as usize],
            table_offset,
            table_len: table.len(),
            epilogue: translator.epilogue,
            pinned_mask,
            static_ranks,
            signature,
        };
        // @SAFETY Code and table stay inside the reservation just made, the code below `code_bytes` and the table from `table_offset`, with the guard page between them left reserved
        unsafe {
            let base = native.base.as_ptr();
            os::commit_rw(base, code_bytes)?;
            base.copy_from_nonoverlapping(code.as_ptr(), code.len());
            native_code::protect_executable(base, code_bytes)?;
            let table_start = base.add(table_offset);
            os::commit_rw(table_start, table_bytes)?;
            table_start.copy_from_nonoverlapping(table.as_ptr().cast(), size_of_val(table));
            os::protect_readonly(table_start, table_bytes)?;
        }
        Ok(native)
    }

    fn run(&self, regs: &mut [u32; 32], fuel: &mut i64, mem: &mut MmuSandbox) -> NativeExit {
        self.run_at(regs, fuel, mem, self.entry_offset)
    }

    fn run_at(
        &self,
        regs: &mut [u32; 32],
        fuel: &mut i64,
        mem: &mut MmuSandbox,
        target_offset: usize,
    ) -> NativeExit {
        let code_start = self.base.as_ptr().addr();
        NATIVE_RUN.set(Some(NativeRun {
            code_start,
            code_bytes: self.code_bytes,
            reservation_start: mem.alloc_base.as_ptr().addr(),
            epilogue: code_start + self.epilogue,
        }));
        // @SAFETY The region holds code that touches only the register block and the reservation of `mem`, and a fault in it returns through the epilogue while `NATIVE_RUN` is set
        // @SAFETY `target_offset` is `entry_offset`, whose block charges its own fuel, or the `code_offset` of an instruction of the table whose `count` the caller has taken from `fuel`
        let exit = unsafe {
            enter_native_code(
                regs,
                fuel,
                mem.arena_base.as_ptr(),
                self.base.as_ptr(),
                self.base.as_ptr().add(target_offset),
            )
        };
        NATIVE_RUN.set(None);
        exit
    }

    // @INVARIANT Every exit has charged the whole block of `pc`, so adding back the instructions from `pc` to the block end gives the fuel left before `pc`
    fn calculate_fuel_left(&self, pc: u32, native_fuel: i64) -> u32 {
        let count = self.get_table()[((pc - ARENA_CODE_OFFSET) / 4) as usize].count;
        u32::try_from(native_fuel + i64::from(count))
            .expect("the native code hands back fuel inside the budget of the call")
    }

    fn recover_from_fault(
        &self,
        cpu: &mut Cpu,
        mem: &mut MmuSandbox,
        fault_ip: u64,
        native_fuel: i64,
        fuel: u32,
    ) -> Result<u32, GuestFault> {
        let regs_at_fault = cpu.regs;
        if let Some(index) = self.find_fault_index(fault_ip) {
            let pc = ARENA_CODE_OFFSET + 4 * index as u32;
            let result = cpu.resume(mem, pc, 1, fuel);
            if matches!(result, Err(GuestFault { pc: trap_pc, trap: SandboxTrap::MemoryAccessViolation { .. } }) if trap_pc == pc)
            {
                return result;
            }
        }
        abort_with_report(&self.format_crash_report(
            mem,
            cpu,
            &regs_at_fault,
            fault_ip,
            native_fuel,
        ))
    }

    fn format_crash_report(
        &self,
        mem: &MmuSandbox,
        cpu: &Cpu,
        regs_at_fault: &[u32; 32],
        fault_ip: u64,
        native_fuel: i64,
    ) -> String {
        let index = self.find_fault_index(fault_ip);
        let pc = index.map(|index| ARENA_CODE_OFFSET + 4 * index as u32);
        let word = index.and_then(|index| cpu.code.get(index));
        let fuel = native_fuel + index.map_or(0, |index| i64::from(self.get_table()[index].count));
        let fault_offset = FAULT_ADDRESS.get() as i64 - mem.arena_base.as_ptr().addr() as i64;
        let sign = if fault_offset < 0 { "-" } else { "" };
        let offset = fault_ip as usize - self.base.as_ptr().addr();
        let start = offset
            .saturating_sub(REPORTED_CODE_BYTES / 2)
            .min(self.code_bytes - REPORTED_CODE_BYTES);
        // @SAFETY The window lies inside the committed code pages, which stay readable for the life of `self`
        let code = unsafe {
            core::slice::from_raw_parts(self.base.as_ptr().add(start), REPORTED_CODE_BYTES)
        };
        let mut lines = vec![
            format!("nak {}", env!("CARGO_PKG_VERSION")),
            format!("os {} {}", env::consts::OS, env::consts::ARCH),
            format!("cpu {}", read_cpu_name()),
            format!(
                "guest signature {}",
                format_hex(&self.signature[..REPORTED_SIGNATURE_BYTES])
            ),
            format!(
                "pc {}",
                pc.map_or("unknown".into(), |pc| format!("{pc:#010x}"))
            ),
            format!(
                "word {}",
                word.map_or("unknown".into(), |word| format!("{word:#010x}"))
            ),
            format!(
                "fault address {sign}{:#x} from the Arena base",
                fault_offset.unsigned_abs()
            ),
            format!("fuel {fuel}"),
            format!("native code from offset {start:#x} with the fault at {offset:#x}"),
        ];
        lines.extend(
            (start..)
                .step_by(16)
                .zip(code.chunks(16))
                .map(|(at, row)| format!("{at:#x} {}", format_hex(row))),
        );
        lines.extend(
            (0..)
                .zip(regs_at_fault)
                .map(|(x, value)| format!("x{x} {value:#010x}")),
        );
        lines.join("\n")
    }

    fn find_fault_index(&self, fault_ip: u64) -> Option<usize> {
        let offset = fault_ip as usize - self.base.as_ptr().addr();
        self.get_table()
            .partition_point(|entry| entry.code_offset as usize <= offset)
            .checked_sub(1)
    }

    fn get_table(&self) -> &[TableEntry] {
        // @SAFETY `new` committed `table_len` entries at the page aligned `table_offset` and sealed them read only for the life of `self`
        unsafe {
            core::slice::from_raw_parts(
                self.base.as_ptr().add(self.table_offset).cast(),
                self.table_len,
            )
        }
    }
}

impl Drop for NativeCode {
    fn drop(&mut self) {
        // @SAFETY `base` and `len` are exactly the reservation of `new`, released once here
        let released = unsafe { os::release(self.base.as_ptr(), self.len) };
        debug_assert!(
            released,
            "native code release failed: {}",
            io::Error::last_os_error()
        );
    }
}

// @SECURITY A fault belongs to the guest only while `NATIVE_RUN` is set, with the instruction pointer inside the code region and the address inside the Arena reservation
// @SECURITY Every other fault goes to the next handler, so a host bug stays a crash of the host
pub(super) fn claim_fault(ip: usize, addr: usize) -> Option<usize> {
    let run = NATIVE_RUN.get()?;
    let is_native_access = ip.wrapping_sub(run.code_start) < run.code_bytes
        && addr.wrapping_sub(run.reservation_start) < TOTAL_RESERVE_BYTES;
    is_native_access.then(|| {
        NATIVE_RUN.set(None);
        FAULT_ADDRESS.set(addr);
        run.epilogue
    })
}

// A slice ends in a block with a chance in proportion to its length times how often it runs, so each instruction of the
// sampled block weighs `SAMPLE_WEIGHT / L` and the uses add up to how often each register is used
pub(super) fn sample_block_uses(words: &[u32], index: u32, count: u32, uses: &mut [u64; 32]) {
    let start = index as usize;
    let end = (start + count.max(1) as usize).min(words.len());
    let weight = SAMPLE_WEIGHT / (end - start).max(1) as u64;
    for register in words[start..end]
        .iter()
        .filter_map(|&insn| read_operands(insn))
        .flatten()
    {
        uses[register] += weight;
    }
}

pub(super) fn calculate_pinned_mask(ranking: &[usize]) -> u32 {
    ranking
        .iter()
        .take(PINNED_COUNT)
        .fold(0, |mask, &register| mask | (1 << register))
}

#[repr(C)]
struct NativeExit {
    pc: u64,
    fault_ip: u64,
}

#[derive(Copy, Clone)]
struct NativeRun {
    code_start: usize,
    code_bytes: usize,
    reservation_start: usize,
    epilogue: usize,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct TableEntry {
    code_offset: u32,
    count: u32,
}

#[rustfmt::skip]
#[derive(Default)]
struct Translator {
    encoder          : Encoder,
    registers        : [GuestRegister; 32],
    is_block_start   : Vec<bool>,
    loop_lengths     : Vec<u32>,
    labels           : Vec<usize>,
    entries          : Vec<TableEntry>,
    jumps            : Vec<Fixup>,
    exits            : Vec<Fixup>,
    charges          : Vec<Fixup>,
    table_references : Vec<usize>,
    code_len         : u32,
    epilogue         : usize,
    fuel_exit        : usize,
    aligned_until    : u32,
}

impl Translator {
    fn translate_words(words: &[u32], entry: u32, ranking: &[usize]) -> Self {
        let code_len = words.len() as u32;
        let registers = GuestRegister::pin(ranking);
        let mut encoder = Encoder::default();
        encoder.emit_prologue(&registers);
        let epilogue = encoder.get_position();
        encoder.emit_epilogue(&registers);
        let fuel_exit = encoder.get_position();
        let fuel_exit_table = encoder.exit_through_table(epilogue);
        let mut translator = Self {
            encoder,
            registers,
            is_block_start: mark_block_starts(words, entry),
            loop_lengths: calculate_loop_lengths(words),
            labels: Vec::with_capacity(words.len()),
            entries: Vec::with_capacity(calculate_table_len(code_len)),
            jumps: Vec::new(),
            exits: Vec::new(),
            charges: Vec::new(),
            table_references: vec![fuel_exit_table],
            code_len,
            epilogue,
            fuel_exit,
            aligned_until: 0,
        };
        for index in 0..code_len {
            translator.keep_loop_in_one_block(words, index);
            translator.emit_instruction(words, index);
        }
        translator.finish();
        translator
    }

    // @PERF Loop throughput depends on 64-byte cache-line alignment, so loops of up to nine instructions that fit in one
    // 64-byte block are aligned to a boundary. Nested loops inside an already aligned loop are skipped.
    fn keep_loop_in_one_block(&mut self, words: &[u32], start: u32) {
        let length = self.loop_lengths[start as usize];
        if length == 0 || length > MAX_KEPT_LOOP_INSTRUCTIONS || start < self.aligned_until {
            return;
        }
        let mut scratch = Self {
            registers: self.registers,
            is_block_start: core::mem::take(&mut self.is_block_start),
            code_len: self.code_len,
            ..Self::default()
        };
        for index in start..start + length {
            scratch.emit_instruction(words, index);
        }
        self.is_block_start = scratch.is_block_start;
        if scratch.encoder.get_position() <= FETCH_BLOCK_BYTES {
            self.encoder.align(FETCH_BLOCK_BYTES);
            self.aligned_until = start + length;
        }
    }

    fn emit_instruction(&mut self, words: &[u32], index: u32) {
        self.labels.push(self.encoder.get_position());
        if self.is_block_start[index as usize] {
            let at = self.encoder.charge_fuel();
            self.charges.push(Fixup { at, index });
            self.jump_to_exit_if(x86_64::LESS, index);
        }
        // @INVARIANT Entries are pushed in pc order at growing positions, so `code_offset` never decreases and `partition_point` finds the instruction of a fault
        self.entries.push(TableEntry {
            code_offset: self.encoder.get_position() as u32,
            count: 0,
        });
        if !self.lower(words, index) {
            self.is_block_start[index as usize + 1] = true;
            self.jump_to_exit(index);
        }
    }

    fn lower(&mut self, words: &[u32], index: u32) -> bool {
        let insn = words[index as usize];
        let pc = ARENA_CODE_OFFSET + 4 * index;
        match decode_opcode(insn) {
            OP_LUI => self.write_immediate(rd(insn), imm_u(insn)),
            OP_AUIPC => self.lower_auipc(words, index, pc),
            OP_JAL => self.lower_jal(insn, index, pc),
            OP_JALR => return self.lower_jalr(insn, index, pc),
            OP_BRANCH => return self.lower_branch(insn, index, pc),
            OP_LOAD => return self.lower_load(insn),
            OP_STORE => return self.lower_store(insn),
            OP_IMM => return self.lower_op_imm(insn),
            OP_REG => return self.lower_op(insn),
            OP_MISC_MEM if funct3(insn) == 0 => {}
            _ => return false,
        }
        true
    }

    // @INVARIANT The jalr of a joined pair still gets its code right after the jump, where a jalr from elsewhere lands through the table, so the entries stay in pc order
    fn lower_auipc(&mut self, words: &[u32], index: u32, pc: u32) {
        let auipc = words[index as usize];
        let value = pc.wrapping_add(imm_u(auipc));
        let is_one_block = !self.is_block_start[index as usize + 1];
        match find_paired_jump_target(words, index).filter(|_| is_one_block) {
            Some(target) => {
                let jalr = words[index as usize + 1];
                if rd(jalr) != rd(auipc) {
                    self.write_immediate(rd(auipc), value);
                }
                self.link_and_jump(rd(jalr), pc.wrapping_add(8), target);
            }
            None => self.write_immediate(rd(auipc), value),
        }
    }

    fn lower_jal(&mut self, insn: u32, index: u32, pc: u32) {
        match find_target_index(pc.wrapping_add(imm_j(insn)), self.code_len) {
            Some(target) => self.link_and_jump(rd(insn), pc.wrapping_add(4), target),
            None => self.jump_to_exit(index),
        }
    }

    fn lower_jalr(&mut self, insn: u32, index: u32, pc: u32) -> bool {
        if funct3(insn) != 0 {
            return false;
        }
        self.encoder
            .copy(x86_64::ACCUMULATOR, self.registers[rs1(insn)]);
        self.encoder
            .combine_immediate(x86_64::ACCUMULATOR, x86_64::ADD, imm_i(insn));
        self.encoder
            .combine_immediate(x86_64::ACCUMULATOR, x86_64::AND, !1);
        for at in self.encoder.check_jump_target(4 * self.code_len) {
            self.exits.push(Fixup { at, index });
        }
        self.write_immediate(rd(insn), pc.wrapping_add(4));
        let table_mask = calculate_table_len(self.code_len) as u32 - 1;
        let table = self.encoder.jump_through_table(table_mask, self.fuel_exit);
        self.table_references.push(table);
        true
    }

    fn lower_branch(&mut self, insn: u32, index: u32, pc: u32) -> bool {
        let condition = match funct3(insn) {
            0 => x86_64::EQUAL,
            1 => x86_64::NOT_EQUAL,
            4 => x86_64::LESS,
            5 => x86_64::GREATER_OR_EQUAL,
            6 => x86_64::BELOW,
            7 => x86_64::ABOVE_OR_EQUAL,
            _ => return false,
        };
        let left = self.encoder.copy_unless_pinned(self.registers[rs1(insn)]);
        self.encoder
            .combine(left, x86_64::COMPARE, self.registers[rs2(insn)]);
        match find_target_index(pc.wrapping_add(imm_b(insn)), self.code_len) {
            Some(target) => {
                let at = self.encoder.jump_if(condition);
                self.jumps.push(Fixup { at, index: target });
            }
            None => self.jump_to_exit_if(condition, index),
        }
        true
    }

    fn lower_load(&mut self, insn: u32) -> bool {
        let width = match funct3(insn) {
            0 | 4 => 1,
            1 | 5 => 2,
            2 => 4,
            _ => return false,
        };
        let base = self.registers[rs1(insn)];
        // @INVARIANT A faulting load writes no register, so a pinned rd keeps the value the interpreter sees before the instruction
        let target = self.registers[rd(insn)].get_host();
        self.encoder.load(
            target.unwrap_or(x86_64::ACCUMULATOR),
            width,
            funct3(insn) & 4 == 0,
            base,
            imm_i(insn),
        );
        if target.is_none() && rd(insn) != 0 {
            self.encoder.copy_from_accumulator(self.registers[rd(insn)]);
        }
        true
    }

    fn lower_store(&mut self, insn: u32) -> bool {
        let width = match funct3(insn) {
            0 => 1,
            1 => 2,
            2 => 4,
            _ => return false,
        };
        let [base, value] = [rs1(insn), rs2(insn)].map(|x| self.registers[x]);
        self.encoder.store(width, base, imm_s(insn), value);
        true
    }

    fn lower_op_imm(&mut self, insn: u32) -> bool {
        let imm = imm_i(insn);
        let shamt = imm & 31;
        match (funct3(insn), funct7(insn)) {
            (0, _) => self.compute_in_place(insn, |encoder, target| {
                if imm != 0 {
                    encoder.combine_immediate(target, x86_64::ADD, imm);
                }
            }),
            (2, _) => self.compute(insn, |encoder| {
                encoder.combine_immediate(x86_64::ACCUMULATOR, x86_64::COMPARE, imm);
                encoder.set_if(x86_64::LESS);
            }),
            (3, _) => self.compute(insn, |encoder| {
                encoder.combine_immediate(x86_64::ACCUMULATOR, x86_64::COMPARE, imm);
                encoder.set_if(x86_64::BELOW);
            }),
            (4, _) => self.compute_in_place(insn, |encoder, target| {
                encoder.combine_immediate(target, x86_64::XOR, imm)
            }),
            (6, _) => self.compute_in_place(insn, |encoder, target| {
                encoder.combine_immediate(target, x86_64::OR, imm)
            }),
            (7, _) => self.compute_in_place(insn, |encoder, target| {
                encoder.combine_immediate(target, x86_64::AND, imm)
            }),
            (1, 0x00) => self.compute_in_place(insn, |encoder, target| {
                encoder.shift_immediate(target, x86_64::SHIFT_LEFT, shamt)
            }),
            (5, 0x00) => self.compute_in_place(insn, |encoder, target| {
                encoder.shift_immediate(target, x86_64::SHIFT_RIGHT, shamt)
            }),
            (5, 0x20) => self.compute_in_place(insn, |encoder, target| {
                encoder.shift_immediate(target, x86_64::SHIFT_RIGHT_ARITHMETIC, shamt);
            }),
            _ => return false,
        }
        true
    }

    fn lower_op(&mut self, insn: u32) -> bool {
        let source = self.registers[rs2(insn)];
        match (funct7(insn), funct3(insn)) {
            (0x00, 0) => self.combine_in_place(insn, true, |encoder, target, operand| {
                encoder.combine(target, x86_64::ADD, operand)
            }),
            (0x20, 0) => self.combine_in_place(insn, false, |encoder, target, operand| {
                encoder.combine(target, x86_64::SUB, operand)
            }),
            (0x00, 1) => self.compute(insn, |encoder| {
                encoder.shift_by_register(x86_64::SHIFT_LEFT, source)
            }),
            (0x00, 2) => self.compute(insn, |encoder| {
                encoder.combine(x86_64::ACCUMULATOR, x86_64::COMPARE, source);
                encoder.set_if(x86_64::LESS);
            }),
            (0x00, 3) => self.compute(insn, |encoder| {
                encoder.combine(x86_64::ACCUMULATOR, x86_64::COMPARE, source);
                encoder.set_if(x86_64::BELOW);
            }),
            (0x00, 4) => self.combine_in_place(insn, true, |encoder, target, operand| {
                encoder.combine(target, x86_64::XOR, operand)
            }),
            (0x00, 5) => self.compute(insn, |encoder| {
                encoder.shift_by_register(x86_64::SHIFT_RIGHT, source)
            }),
            (0x20, 5) => self.compute(insn, |encoder| {
                encoder.shift_by_register(x86_64::SHIFT_RIGHT_ARITHMETIC, source);
            }),
            (0x00, 6) => self.combine_in_place(insn, true, |encoder, target, operand| {
                encoder.combine(target, x86_64::OR, operand)
            }),
            (0x00, 7) => self.combine_in_place(insn, true, |encoder, target, operand| {
                encoder.combine(target, x86_64::AND, operand)
            }),
            (0x01, 0) => self.combine_in_place(insn, true, |encoder, target, operand| {
                encoder.multiply(target, operand)
            }),
            (0x01, funct3) => self.compute(insn, |encoder| lower_m(encoder, funct3, source)),
            _ => return false,
        }
        true
    }

    fn compute(&mut self, insn: u32, operation: impl FnOnce(&mut Encoder)) {
        if rd(insn) != 0 {
            self.encoder
                .copy(x86_64::ACCUMULATOR, self.registers[rs1(insn)]);
            operation(&mut self.encoder);
            self.encoder.copy_from_accumulator(self.registers[rd(insn)]);
        }
    }

    fn compute_in_place(&mut self, insn: u32, operation: impl FnOnce(&mut Encoder, HostRegister)) {
        let [rd, rs1] = [rd(insn), rs1(insn)];
        match self.registers[rd].get_host() {
            Some(host) => {
                if rd != rs1 {
                    self.encoder.copy(host, self.registers[rs1]);
                }
                operation(&mut self.encoder, host);
            }
            None => self.compute(insn, |encoder| operation(encoder, x86_64::ACCUMULATOR)),
        }
    }

    // @INVARIANT Copying rs1 into a pinned rd that is also rs2 would destroy rs2 before the operation reads it, so that shape takes rs1 as the operand of a commutative operation and goes through eax for sub
    fn combine_in_place(
        &mut self,
        insn: u32,
        is_commutative: bool,
        operation: impl FnOnce(&mut Encoder, HostRegister, GuestRegister),
    ) {
        let [rd, rs1, rs2] = [rd(insn), rs1(insn), rs2(insn)];
        let [first, second] = [rs1, rs2].map(|x| self.registers[x]);
        let is_rs2_overwritten = rd == rs2 && rd != rs1;
        match self.registers[rd].get_host() {
            Some(host) if is_rs2_overwritten && is_commutative => {
                operation(&mut self.encoder, host, first)
            }
            Some(_) if is_rs2_overwritten => self.compute(insn, |encoder| {
                operation(encoder, x86_64::ACCUMULATOR, second)
            }),
            _ => self.compute_in_place(insn, |encoder, target| operation(encoder, target, second)),
        }
    }

    fn write_immediate(&mut self, rd: usize, value: u32) {
        if rd != 0 {
            self.encoder.move_immediate(self.registers[rd], value);
        }
    }

    fn link_and_jump(&mut self, rd: usize, link: u32, target: u32) {
        self.write_immediate(rd, link);
        let at = self.encoder.jump();
        self.jumps.push(Fixup { at, index: target });
    }

    fn jump_to_exit(&mut self, index: u32) {
        let at = self.encoder.jump();
        self.exits.push(Fixup { at, index });
    }

    fn jump_to_exit_if(&mut self, condition: u8, index: u32) {
        let at = self.encoder.jump_if(condition);
        self.exits.push(Fixup { at, index });
    }

    fn finish(&mut self) {
        let end = TableEntry {
            code_offset: self.encoder.get_position() as u32,
            count: 0,
        };
        self.encoder
            .exit_at(ARENA_CODE_OFFSET + 4 * self.code_len, self.epilogue);
        self.is_block_start[self.code_len as usize] = true;
        let mut count = 0;
        for (entry, &ends_block) in self.entries.iter_mut().zip(&self.is_block_start[1..]).rev() {
            count = if ends_block { 1 } else { count + 1 };
            entry.count = count;
        }
        self.entries.resize(calculate_table_len(self.code_len), end);
        let mut stub_index = u32::MAX;
        let mut stub = 0;
        for exit in &self.exits {
            if exit.index != stub_index {
                stub_index = exit.index;
                stub = self.encoder.get_position();
                self.encoder
                    .exit_at(ARENA_CODE_OFFSET + 4 * exit.index, self.epilogue);
            }
            self.encoder.patch_relative(exit.at, stub);
        }
        for jump in &self.jumps {
            self.encoder
                .patch_relative(jump.at, self.labels[jump.index as usize]);
        }
        for charge in &self.charges {
            self.encoder
                .patch_value(charge.at, self.entries[charge.index as usize].count);
        }
        let table = calculate_table_offset(self.encoder.get_position());
        for &at in &self.table_references {
            self.encoder.patch_relative(at, table);
        }
    }
}

struct Fixup {
    at: usize,
    index: u32,
}

fn mark_block_starts(words: &[u32], entry: u32) -> Vec<bool> {
    let code_len = words.len() as u32;
    let mut is_block_start = vec![false; words.len() + 1];
    is_block_start[entry as usize] = true;
    for (index, &insn) in (0..).zip(words) {
        if let Some(target) = find_paired_jump_target(words, index) {
            is_block_start[target as usize] = true;
        }
        let pc = ARENA_CODE_OFFSET + 4 * index;
        let target = match decode_opcode(insn) {
            OP_JAL => Some(pc.wrapping_add(imm_j(insn))),
            OP_BRANCH => Some(pc.wrapping_add(imm_b(insn))),
            OP_JALR => None,
            _ => continue,
        };
        is_block_start[index as usize + 1] = true;
        if let Some(target) = target.and_then(|target| find_target_index(target, code_len)) {
            is_block_start[target as usize] = true;
        }
    }
    is_block_start
}

fn calculate_loop_lengths(words: &[u32]) -> Vec<u32> {
    let code_len = words.len() as u32;
    let mut loop_lengths = vec![0; words.len()];
    for (index, &insn) in (0..).zip(words) {
        if let Some(start) = find_loop_start(insn, index, code_len) {
            let length = &mut loop_lengths[start as usize];
            *length = (*length).max(index - start + 1);
        }
    }
    loop_lengths
}

fn find_paired_jump_target(words: &[u32], index: u32) -> Option<u32> {
    let at = index as usize;
    let [auipc, jalr]: [u32; 2] = words.get(at..at + 2)?.try_into().ok()?;
    let is_pair = decode_opcode(auipc) == OP_AUIPC
        && rd(auipc) != 0
        && decode_opcode(jalr) == OP_JALR
        && funct3(jalr) == 0
        && rs1(jalr) == rd(auipc);
    let pc = ARENA_CODE_OFFSET + 4 * index;
    let target = pc.wrapping_add(imm_u(auipc)).wrapping_add(imm_i(jalr)) & !1;
    find_target_index(target, words.len() as u32).filter(|_| is_pair)
}

fn rank_registers(words: &[u32]) -> Vec<usize> {
    let mut uses = [0; 32];
    for (&insn, weight) in words.iter().zip(calculate_loop_weights(words)) {
        for register in read_operands(insn).into_iter().flatten() {
            uses[register] += weight;
        }
    }
    let mut ranking: Vec<usize> = (1..32).collect();
    ranking.sort_by_key(|&register| Reverse(uses[register]));
    ranking
}

fn calculate_ranks(ranking: &[usize]) -> [u8; 32] {
    let mut ranks = [0; 32];
    for (rank, &register) in ranking.iter().enumerate() {
        ranks[register] = rank as u8;
    }
    ranks
}

fn read_operands(insn: u32) -> Option<[usize; 3]> {
    match decode_opcode(insn) {
        OP_LUI | OP_AUIPC | OP_JAL => Some([rd(insn), 0, 0]),
        OP_JALR | OP_LOAD | OP_IMM => Some([rd(insn), rs1(insn), 0]),
        OP_BRANCH | OP_STORE => Some([rs1(insn), rs2(insn), 0]),
        OP_REG => Some([rd(insn), rs1(insn), rs2(insn)]),
        _ => None,
    }
}

fn calculate_loop_weights(words: &[u32]) -> Vec<u64> {
    let code_len = words.len() as u32;
    let mut depth_changes = vec![0i64; words.len() + 1];
    let mut frames_end = 0;
    for (index, &insn) in (0..).zip(words) {
        if insn & FRAME_SETUP_MASK == FRAME_SETUP {
            frames_end = index + 1;
        }
        // @PERF With linker relaxation a tail call is a jal x0 back over the addi sp, sp, -N that sets up the frame of an earlier function
        let is_tail_call = |start: u32| decode_opcode(insn) == OP_JAL && start < frames_end;
        let start = find_loop_start(insn, index, code_len).filter(|&start| !is_tail_call(start));
        if let Some(start) = start {
            depth_changes[start as usize] += 1;
            depth_changes[index as usize + 1] -= 1;
        }
    }
    // @PERF A backward jump from a cold block spans everything it skips, so scaling weight exponentially with nesting
    // depth over-weighted cold blocks by 1000x over hot loops. Using a flat weight for all instructions inside any loop
    // measured 14% faster on dashboard without regressing any DOOM benchmark.
    let mut depth = 0;
    depth_changes[..words.len()]
        .iter()
        .map(|change| {
            depth += change;
            if depth > 0 { LOOP_WEIGHT } else { 1 }
        })
        .collect()
}

fn find_loop_start(insn: u32, index: u32, code_len: u32) -> Option<u32> {
    let pc = ARENA_CODE_OFFSET + 4 * index;
    let target = match decode_opcode(insn) {
        // @PERF A jal that writes a link register is a call to an earlier function and closes no loop
        OP_JAL if rd(insn) == 0 => pc.wrapping_add(imm_j(insn)),
        OP_BRANCH => pc.wrapping_add(imm_b(insn)),
        _ => return None,
    };
    find_target_index(target, code_len).filter(|&target| target <= index)
}

fn lower_m(encoder: &mut Encoder, funct3: u32, source: GuestRegister) {
    match funct3 {
        1 => encoder.multiply_high(true, source, true),
        2 => encoder.multiply_high(true, source, false),
        3 => encoder.multiply_high(false, source, false),
        _ => encoder.divide(source, funct3 & 1 == 0, funct3 & 2 != 0),
    }
}

fn calculate_table_len(code_len: u32) -> usize {
    (code_len as usize + 1).next_power_of_two()
}

fn calculate_table_offset(code_bytes: usize) -> usize {
    code_bytes.next_multiple_of(PAGE_BYTES) + PAGE_BYTES
}

fn read_cpu_name() -> String {
    let bytes: Vec<u8> = (0x8000_0002..=0x8000_0004)
        .flat_map(|leaf| {
            let registers = core::arch::x86_64::__cpuid(leaf);
            [registers.eax, registers.ebx, registers.ecx, registers.edx]
        })
        .flat_map(u32::to_le_bytes)
        .collect();
    String::from_utf8_lossy(&bytes)
        .trim_matches(['\0', ' '])
        .to_owned()
}

fn abort_with_report(report: &str) -> ! {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let process_id = std::process::id();
    let file_name = format!("{CRASH_REPORT_PREFIX}{seconds}-{process_id}{CRASH_REPORT_SUFFIX}");
    let written = CRASH_DIR
        .get()
        .and_then(|dir| write_report(dir, &file_name, report).ok())
        .map_or_else(|| write_report(&env::temp_dir(), &file_name, report), Ok);
    let message = match written {
        Ok(path) => format!(
            "nak has crashed. A report was written to {}. Please attach this file to a bug report at {ISSUES_URL}.",
            path.display()
        ),
        Err(error) => format!("nak has crashed and {error}\n{report}"),
    };
    crate::os::startup::report_failure(&message, |_| eprintln!("{message}"));
    std::process::abort()
}

fn write_report(dir: &Path, file_name: &str, report: &str) -> Result<PathBuf, String> {
    let path = dir.join(file_name);
    // @SECURITY The name is predictable inside a shared temp folder, so the report never follows a planted symlink or replaces a file
    restrict_dir_to_owner(DirBuilder::new().recursive(true))
        .create(dir)
        .and_then(|()| {
            restrict_file_to_owner(OpenOptions::new().write(true).create_new(true)).open(&path)
        })
        .and_then(|mut file| file.write_all(report.as_bytes()))
        .map_err(|error| format!("could not write the report to {}: {error}", path.display()))?;
    Ok(path)
}

fn format_hex(bytes: &[u8]) -> String {
    let pairs: Vec<String> = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    pairs.join(" ")
}

// @INVARIANT Translated code expects the continuation at `[rsp + 128]`, register `x` at `[rsp + 4*x]`, and the fuel
// and register pointers above the register block. Adding a push here shifts these offsets and breaks every exit.
#[unsafe(naked)]
unsafe extern "sysv64" fn enter_native_code(
    regs: *mut [u32; 32],
    fuel: *mut i64,
    arena: *mut u8,
    prologue: *const u8,
    target: *const u8,
) -> NativeExit {
    naked_asm!(
        "push rbx",
        "push rbp",
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        "push rdi",
        "push rsi",
        "lea rax, [rip + 2f]",
        "push rax",
        "sub rsp, {block}",
        "mov r15, rdx",
        "mov r14, qword ptr [rsi]",
        "mov r9, rcx",
        "mov rax, r8",
        "lea rsi, [rdi + 4]",
        "lea rdi, [rsp + 4]",
        "mov ecx, 31",
        "rep movsd",
        "mov dword ptr [rsp], 0",
        "jmp r9",
        "2:",
        "mov rcx, qword ptr [rsp + {block} + 8]",
        "mov qword ptr [rcx], r14",
        "mov rdi, qword ptr [rsp + {block} + 16]",
        "add rdi, 4",
        "lea rsi, [rsp + 4]",
        "mov ecx, 31",
        "rep movsd",
        "add rsp, {block} + 24",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop rbp",
        "pop rbx",
        "ret",
        block = const REGISTER_BLOCK_BYTES,
    )
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use super::*;
    use crate::pipeline::{build_guests, read_guest_elf};
    use crate::sandbox::interpreter::{A0, EBREAK, ECALL, OP_SYSTEM, RA, SP, UNIMP};
    use crate::sandbox::test_support::*;
    use crate::sandbox::{NakInstance, verify_nak};
    use nak_abi::frame::FrameContext;
    use nak_abi::nak_file::SectionLayout;
    use nak_ui::id;

    const FIXED_SEEDS: u64 = 300;
    const T5: usize = 30;
    const T6: usize = 31;
    const PROLOGUE_REGISTERS: u32 = 16;
    const PROLOGUE_WORDS: u32 = 2 * PROLOGUE_REGISTERS;
    const MAX_BODY_WORDS: u32 = 48;
    const RODATA_BYTES: u32 = 3_000;
    const DATA_BYTES: u32 = 1_000;
    const GP: usize = 3;
    const TP: usize = 4;
    const FUEL_CEILING: u32 = 2_000;
    const RANDOM_FUELS: usize = 8;
    const SPECIAL_VALUES: [u32; 5] = [0, 1, u32::MAX, 0x7FFF_FFFF, 0x8000_0000];
    const SPECIAL_IMMEDIATES: [i32; 5] = [0, 1, -1, 2047, -2048];
    const PAIRED_AUIPC_IMMEDIATES: [u32; 4] = [0, 0, 1, 0xF_FFFF];
    const R_OPERATIONS: [Op; 18] = [
        ADD, SUB, SLL, SLT, SLTU, XOR, SRL, SRA, OR, AND, MUL, MULH, MULHSU, MULHU, DIV, DIVU, REM,
        REMU,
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
    const ENDURANCE_SECONDS_VARIABLE: &str = "NAK_ENDURANCE_SECONDS";
    const ENDURANCE_SEED_VARIABLE: &str = "NAK_ENDURANCE_SEED";
    const DEFAULT_ENDURANCE_SECONDS: u64 = 60;
    const ENDURANCE_PROGRESS_INTERVAL: Duration = Duration::from_secs(60);
    const DOOM_VIEW_W: u16 = 1030;
    const DOOM_VIEW_H: u16 = 700;
    const DOOM_SHORT_CALLS: u64 = 3;
    const DOOM_TITLE_CALLS: u64 = 300;
    const DOOM_DEMO_CALLS: u64 = 5_000;
    const TIMEDEMO: u64 = id("timedemo");
    const GUEST_VIEW_W: u16 = 1280;
    const GUEST_VIEW_H: u16 = 800;
    const GUEST_CALLS: u64 = 2;
    const FRAME_US: u64 = 4_000;
    const START_US: u64 = 1_000_000;
    const MID_BLOCK_FUEL_CEILING: u32 = 400;
    const MID_BLOCK_SLICES: [u32; 7] = [1, 2, 3, 4, 5, 7, 13];
    const RANDOM_SLICES: [u32; 3] = [1, 7, 37];
    const SLICED_RANDOM_FUELS: usize = 2;
    const SAMPLE_STOPS: [u32; 3] = [u32::MAX, 0, 2];
    const HOT_LOOP_ITERATIONS: u32 = 600_000;
    const COLD_LOOP_WORDS: usize = 40;

    #[test]
    fn native_code_exits_at_the_end_of_text() {
        let fault = |trap| {
            Err(GuestFault {
                pc: ARENA_CODE_OFFSET + 4,
                trap,
            })
        };
        assert_eq!(
            run_program(&[NOP], 1).result,
            fault(SandboxTrap::OutOfFuel {
                instruction_limit: 1
            })
        );
        assert_eq!(
            run_program(&[NOP], 2).result,
            fault(SandboxTrap::GuestPanic)
        );
    }

    #[test]
    fn a_backward_jal_over_a_frame_setup_closes_no_loop() {
        for (insn, weight) in [(i(ADDI, SP, SP, -16), 1), (NOP, LOOP_WEIGHT)] {
            let words = [NOP, insn, j(ZERO, -8)];
            assert_eq!(calculate_loop_weights(&words)[0], weight);
        }
    }

    // Catches a weight that grows with every jump back around an instruction, which hands the pinned registers to a cold block that jumps back into a loop.
    #[test]
    fn an_instruction_inside_any_count_of_loops_weighs_the_same() {
        let words = [NOP, NOP, j(ZERO, -8), j(ZERO, -12), NOP];
        let inside = LOOP_WEIGHT;
        assert_eq!(
            calculate_loop_weights(&words),
            [inside, inside, inside, inside, 1]
        );
    }

    #[test]
    fn a_memory_fault_in_native_code_on_a_spawned_thread_returns_through_the_interpreter() {
        std::thread::spawn(|| {
            let program = [i(LW, T0, ZERO, 16), ret()];
            let image = sign_code(&program);
            let nak = verify_nak(&image).unwrap();
            let native = NativeCode::new(&nak).unwrap();
            let mut mem = MmuSandbox::new(&nak).unwrap();
            let mut fuel = 10;
            let exit = native.run(&mut [0; 32], &mut fuel, &mut mem);
            assert_eq!(exit.pc, FAULT_EXIT_PC);
            run_program(&program, 10);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn random_programs_with_fixed_seeds_agree_with_the_interpreter() {
        for seed in 0..FIXED_SEEDS {
            compare_random_program(seed);
        }
    }

    #[test]
    #[ignore]
    fn random_programs_agree_with_the_interpreter_for_the_whole_endurance_run() {
        let seconds = env::var(ENDURANCE_SECONDS_VARIABLE)
            .map_or(DEFAULT_ENDURANCE_SECONDS, |value| {
                value.parse().expect("whole seconds")
            });
        let first_seed = env::var(ENDURANCE_SEED_VARIABLE).map_or_else(
            |_| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos() as u64
            },
            |value| value.parse().expect("a u64 seed"),
        );
        println!("endurance run from seed {first_seed} for {seconds} s");
        let print_progress = |programs: u64, instructions: u64| {
            println!(
                "compared {programs} programs and {instructions} instructions from seed {first_seed}, next seed {}",
                first_seed.wrapping_add(programs)
            );
        };
        let started = Instant::now();
        let mut next_progress = ENDURANCE_PROGRESS_INTERVAL;
        let mut programs = 0;
        let mut instructions = 0;
        while started.elapsed() < Duration::from_secs(seconds) {
            if started.elapsed() >= next_progress {
                print_progress(programs, instructions);
                next_progress += ENDURANCE_PROGRESS_INTERVAL;
            }
            instructions += compare_random_program(first_seed.wrapping_add(programs));
            programs += 1;
        }
        print_progress(programs, instructions);
    }

    #[test]
    fn dashboard_and_showcase_run_the_same_instructions_and_write_the_same_frame_arena_on_both_engines()
     {
        build_guests();
        for name in ["dashboard", "showcase"] {
            let packed = nak_pack::pack(&read_guest_elf(name), &TEST_KEY).unwrap();
            let contexts = (0..GUEST_CALLS).map(|call| FrameContext {
                viewport_w: GUEST_VIEW_W,
                viewport_h: GUEST_VIEW_H,
                timestamp_us: START_US + call * FRAME_US,
                ..FrameContext::default()
            });
            compare_renders(&packed.image, contexts);
        }
    }

    #[test]
    fn the_first_doom_calls_agree_on_both_engines_where_the_image_exists() {
        let Some(image) = read_doom_image() else {
            return;
        };
        compare_renders(
            &image,
            (0..DOOM_SHORT_CALLS).map(|call| create_doom_context(call, 0, 0)),
        );
    }

    #[test]
    #[ignore]
    fn the_doom_timedemo_agrees_on_both_engines_call_by_call() {
        let Some(image) = read_doom_image() else {
            return;
        };
        let click = DOOM_TITLE_CALLS + 1;
        let contexts = (0..=click + DOOM_DEMO_CALLS).map(|call| match call {
            DOOM_TITLE_CALLS => create_doom_context(call, TIMEDEMO, 0),
            _ if call == click => create_doom_context(call, TIMEDEMO, TIMEDEMO),
            _ => create_doom_context(call, 0, 0),
        });
        compare_renders(&image, contexts);
    }

    // Catches a slice that resumes in the middle of a block with the wrong fuel or loses guest state there
    #[test]
    fn a_sliced_call_that_resumes_in_the_middle_of_a_block_agrees_with_the_interpreter() {
        let program = [
            i(ADDI, A3, ZERO, 50),
            u(AUIPC, T0, 0),
            i(ADDI, T0, T0, 16),
            i(JALR, ZERO, T0, 0),
            i(ADDI, A2, A2, 100),
            i(ADDI, A2, A2, 7),
            i(ADDI, A1, A1, 1),
            b(BLT, A1, A3, -24),
            i(LW, T1, ZERO, 16),
            ret(),
        ];
        let image = sign_code(&program);
        let nak = verify_nak(&image).unwrap();
        let native = NativeCode::new(&nak).unwrap();
        assert!(!mark_block_starts(&program, 0)[5]);
        for fuel in 0..=MID_BLOCK_FUEL_CEILING {
            compare_sliced_calls(&nak, &native, fuel, &MID_BLOCK_SLICES);
        }
    }

    // Catches a sliced call whose fuel, faults, registers or memory differ from the interpreter
    #[test]
    fn sliced_random_programs_agree_with_the_interpreter() {
        for seed in 0..FIXED_SEEDS {
            let mut random = Random { state: seed };
            let words = generate_program(&mut random);
            let image = sign_generated_program(&words);
            let nak = verify_nak(&image).unwrap();
            let ranking = random.shuffle_registers();
            let native = NativeCode::build(&nak, move |_| ranking).unwrap();
            compare_sliced_calls(&nak, &native, FUEL_CEILING, &RANDOM_SLICES);
            for _ in 0..SLICED_RANDOM_FUELS {
                let fuel = random.draw_below(FUEL_CEILING + 1);
                compare_sliced_calls(&nak, &native, fuel, &RANDOM_SLICES);
            }
        }
    }

    // Catches sampling that never moves the pinned registers to the loop that runs
    #[test]
    fn sampling_pins_the_registers_of_the_loop_that_runs() {
        let mut program = vec![i(ADDI, T0, ZERO, 0)];
        program.extend(li(T1, HOT_LOOP_ITERATIONS));
        let hot_loop = [
            r(ADD, A1, A1, A2),
            r(ADD, A3, A3, A4),
            r(ADD, A5, A5, A6),
            r(ADD, A7, A7, T2),
            r(ADD, T3, T3, T4),
            r(ADD, T5, T5, T6),
            i(ADDI, T0, T0, 1),
        ];
        program.extend(hot_loop);
        program.push(b(BLT, T0, T1, -4 * hot_loop.len() as i32));
        let cold_loop: Vec<u32> = (0..COLD_LOOP_WORDS)
            .map(|word| r(ADD, S1 + word % 2, S2 + word % 8, S10 + word % 2))
            .collect();
        program.push(j(ZERO, 4 * (cold_loop.len() as i32 + 2)));
        program.extend(&cold_loop);
        program.push(b(BNE, S1, ZERO, -4 * cold_loop.len() as i32));
        program.push(ret());
        let image = sign_code(&program);
        let nak = verify_nak(&image).unwrap();
        let mut instance = NakInstance::new(&nak).unwrap();
        let static_mask = instance.native.as_ref().unwrap().pinned_mask();
        for _ in 0..2 {
            instance.run_render(FrameContext::default(), &[]).unwrap();
        }
        let hot_mask = [A1, A2, A3, A4, A5, A6, A7, T0, T1, T2, T3, T4, T5, T6]
            .iter()
            .fold(0, |mask, &register| mask | (1 << register));
        let mask = instance.native.as_ref().unwrap().pinned_mask();
        assert_ne!(mask, static_mask);
        assert_eq!(mask & !hot_mask, 0);
    }

    fn compare_random_program(seed: u64) -> u64 {
        let mut random = Random { state: seed };
        let words = generate_program(&mut random);
        let image = sign_generated_program(&words);
        let nak = verify_nak(&image).unwrap();
        let ranking = random.shuffle_registers();
        let native = NativeCode::build(&nak, move |_| ranking).unwrap();
        let mut native_fuel = i64::from(FUEL_CEILING);
        let exit = native.run(
            &mut [0; 32],
            &mut native_fuel,
            &mut MmuSandbox::new(&nak).unwrap(),
        );
        let index = match exit.pc {
            FAULT_EXIT_PC => native.find_fault_index(exit.fault_ip).unwrap(),
            pc => (pc as usize - ARENA_CODE_OFFSET as usize) / 4,
        };
        assert!(
            native_fuel + i64::from(native.get_table()[index].count) < i64::from(FUEL_CEILING),
            "seed {seed} runs no instruction in the native code"
        );
        let fuels: Vec<u32> = (0..=FUEL_CEILING).collect();
        let executed = fuels.partition_point(|&fuel| {
            matches!(
                run_engine(&nak, fuel, Cpu::call).result,
                Err(GuestFault {
                    trap: SandboxTrap::OutOfFuel { .. },
                    ..
                })
            )
        });
        let executed = (executed as u32).min(FUEL_CEILING);
        let random_fuels: Vec<u32> = (0..RANDOM_FUELS)
            .map(|_| random.draw_below(executed + 1))
            .collect();
        let mut instructions = 0;
        for fuel in [0, 1, executed - 1, executed, FUEL_CEILING]
            .into_iter()
            .chain(random_fuels)
        {
            assert_eq!(
                run_engine(&nak, fuel, |cpu, mem, a0, fuel| native
                    .call(cpu, mem, a0, fuel)),
                run_engine(&nak, fuel, Cpu::call),
                "seed {seed} with fuel {fuel}"
            );
            instructions += u64::from(fuel.min(executed));
        }
        instructions
    }

    fn generate_program(random: &mut Random) -> Vec<u32> {
        let len = PROLOGUE_WORDS + 4 + random.draw_below(MAX_BODY_WORDS - 4) + 1;
        let mut words = Vec::with_capacity(len as usize);
        let l =
            SectionLayout::from_header(&test_header(4 * len, RODATA_BYTES, DATA_BYTES)).unwrap();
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
                17 => words.push(j(
                    random.pick(&[ZERO, RA, T0]),
                    draw_jump_offset(random, index, len),
                )),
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

    fn generate_shift(random: &mut Random) -> u32 {
        let shamt = random.draw_below(32) as i32;
        let rd = random.draw_destination();
        let rs1 = random.draw_source(rd);
        match random.draw_below(3) {
            0 => i(SLLI, rd, rs1, shamt),
            1 => i(SRLI, rd, rs1, shamt),
            _ => i(SRAI, rd, rs1, 0x400 | shamt),
        }
    }

    fn generate_access(
        random: &mut Random,
        build: impl FnOnce(&mut Random, usize, i32) -> u32,
    ) -> u32 {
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

    fn sign_generated_program(words: &[u32]) -> Vec<u8> {
        let code = words.iter().flat_map(|word| word.to_le_bytes());
        let sections = (0..RODATA_BYTES + DATA_BYTES).map(|byte| (byte * 0x9D) as u8);
        let header = test_header(4 * words.len() as u32, RODATA_BYTES, DATA_BYTES);
        signed_image(header, &code.chain(sections).collect::<Vec<u8>>())
    }

    fn draw_jump_offset(random: &mut Random, index: i32, len: u32) -> i32 {
        let target = random.draw_below(len + 2) as i32 - 1;
        4 * (target - index) + random.pick(&[0, 0, 0, 2])
    }

    fn draw_odd_word(random: &mut Random) -> u32 {
        match random.draw_below(3) {
            0 => random.draw(),
            1 => random.pick(&SYSTEM_WORDS),
            _ => random.pick(&OPCODES) | (random.draw() & !0x7F),
        }
    }

    fn compare_renders(image: &[u8], contexts: impl IntoIterator<Item = FrameContext>) {
        let nak = verify_nak(image).unwrap();
        let mut interpreted = NakInstance::new(&nak).unwrap();
        interpreted.native = None;
        let mut translated = NakInstance::new(&nak).unwrap();
        assert!(translated.native.is_some());
        let l = interpreted.mem.layout;
        let mut random = Random { state: 0 };
        for (call, ctx) in contexts.into_iter().enumerate() {
            translated.sampler.pending_ranking = Some(random.shuffle_registers());
            let expected = interpreted.run_render(ctx, &[]);
            let actual = translated.run_render(ctx, &[]);
            assert_eq!(actual, expected, "call {call}");
            assert!(
                is_same_section(
                    &interpreted,
                    &translated,
                    l.frame_arena_offset,
                    l.frame_arena_size
                ),
                "call {call} leaves a different Frame Arena"
            );
        }
        assert!(is_same_section(
            &interpreted,
            &translated,
            l.data_offset,
            l.data_bss_size
        ));
        assert!(is_same_section(
            &interpreted,
            &translated,
            l.heap_offset,
            l.heap_size
        ));
    }

    fn compare_sliced_calls(nak: &VerifiedNak<'_>, native: &NativeCode, fuel: u32, slices: &[u32]) {
        let expected = run_engine(nak, fuel, Cpu::call);
        for &slice in slices {
            for stop_after in SAMPLE_STOPS {
                for carried in [slice, 1, 0] {
                    let mut taken = 0;
                    let actual = run_engine(nak, fuel, |cpu, mem, a0, fuel| {
                        let mut slice_remaining = carried;
                        native.call_sampled(
                            cpu,
                            mem,
                            a0,
                            fuel,
                            slice,
                            &mut slice_remaining,
                            |_, _, _| {
                                taken += 1;
                                taken <= stop_after
                            },
                        )
                    });
                    assert_eq!(
                        actual, expected,
                        "fuel {fuel} slice {slice} stop {stop_after} carried {carried}"
                    );
                }
            }
        }
    }

    fn is_same_section(left: &NakInstance, right: &NakInstance, offset: u32, len: u32) -> bool {
        let left = left.view();
        let right = right.view();
        let bytes = left.slice(offset, len, len);
        bytes.is_some() && bytes == right.slice(offset, len, len)
    }

    fn create_doom_context(call: u64, hot_id: u64, clicked_id: u64) -> FrameContext {
        FrameContext {
            viewport_w: DOOM_VIEW_W,
            viewport_h: DOOM_VIEW_H,
            timestamp_us: START_US + call * FRAME_US,
            hover_ids: [hot_id, 0, 0, 0, 0, 0],
            clicked_id,
            ..FrameContext::default()
        }
    }

    struct Random {
        state: u64,
    }

    impl Random {
        fn draw(&mut self) -> u32 {
            self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            ((z ^ (z >> 31)) >> 32) as u32
        }

        fn draw_below(&mut self, bound: u32) -> u32 {
            ((u64::from(self.draw()) * u64::from(bound)) >> 32) as u32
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

        fn shuffle_registers(&mut self) -> Vec<usize> {
            let mut registers: Vec<usize> = (1..32).collect();
            for end in (1..registers.len()).rev() {
                registers.swap(end, self.draw_below(end as u32 + 1) as usize);
            }
            registers
        }
    }
}
