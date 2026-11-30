//! The `x86_64` encoder of the JIT, the small subset of instructions the translator emits, written straight into a byte buffer.
//! Never sets `REX.W`, so every write to a guest register leaves its upper half zero, and its types (`GuestRegister`, `HostRegister`, `ArenaAddress`) keep the translator from naming `r14`, `r15` or `rsp` as a target or a guest memory operand other than `[r15 + base + disp]`.

use nak_abi::nak_file::ARENA_CODE_OFFSET;

use super::REGISTER_BLOCK_BYTES;

pub(super) const ADD: u8 = 0x03;
pub(super) const OR: u8 = 0x0B;
pub(super) const AND: u8 = 0x23;
pub(super) const SUB: u8 = 0x2B;
pub(super) const XOR: u8 = 0x33;
pub(super) const COMPARE: u8 = 0x3B;
pub(super) const BELOW: u8 = 0x2;
pub(super) const ABOVE_OR_EQUAL: u8 = 0x3;
pub(super) const EQUAL: u8 = 0x4;
pub(super) const NOT_EQUAL: u8 = 0x5;
pub(super) const LESS: u8 = 0xC;
pub(super) const GREATER_OR_EQUAL: u8 = 0xD;
pub(super) const SHIFT_LEFT: u8 = 4;
pub(super) const SHIFT_RIGHT: u8 = 5;
pub(super) const SHIFT_RIGHT_ARITHMETIC: u8 = 7;
pub(super) const ACCUMULATOR: HostRegister = HostRegister(RAX);
const RAX: u8 = 0;
const RCX: u8 = 1;
const RDX: u8 = 2;
const RBX: u8 = 3;
const RBP: u8 = 5;
const RSI: u8 = 6;
const RDI: u8 = 7;
const R15: u8 = 15;
// @PERF The first five need no REX prefix, so the most used guest registers get the shortest encodings
const PINNED_HOSTS: [u8; 11] = [RBX, RBP, RCX, RSI, RDI, 8, 9, 10, 11, 12, 13];
pub(super) const PINNED_COUNT: usize = PINNED_HOSTS.len();
const MOV_EDX_ECX: &[u8] = &[0x89, 0xCA];
const MOV_ECX_EDX: &[u8] = &[0x89, 0xD1];
const OPERAND_SIZE_16: &[u8] = &[0x66];
const MOVZX_EAX_AL: &[u8] = &[0x0F, 0xB6, 0xC0];
const MOVSXD_RAX_EAX: &[u8] = &[0x48, 0x63, 0xC0];
const MOVSXD_RDX_EDX: &[u8] = &[0x48, 0x63, 0xD2];
const IMUL_RAX_RDX: &[u8] = &[0x48, 0x0F, 0xAF, 0xC2];
const SHR_RAX_32: &[u8] = &[0x48, 0xC1, 0xE8, 0x20];
const CDQ: &[u8] = &[0x99];
const XOR_EDX_EDX: &[u8] = &[0x31, 0xD2];
const MOV_EAX_EDX: &[u8] = &[0x89, 0xD0];
const XOR_EAX_EAX: &[u8] = &[0x31, 0xC0];
const NEG_EAX: &[u8] = &[0xF7, 0xD8];
const OR_EAX_MINUS_1: &[u8] = &[0x83, 0xC8, 0xFF];
const JMP_REL32: &[u8] = &[0xE9];
const MOV_EAX_IMM32: &[u8] = &[0xB8];
const SUB_R14_IMM32: &[u8] = &[0x49, 0x81, 0xEE];
const JMP_AT_RSP_DISP32: &[u8] = &[0xFF, 0xA4, 0x24];
const LEA_EDX_AT_RAX_DISP32: &[u8] = &[0x8D, 0x90];
const TEST_DL_3: &[u8] = &[0xF6, 0xC2, 0x03];
const CMP_EDX_IMM32: &[u8] = &[0x81, 0xFA];
const SHR_EDX_2: &[u8] = &[0xC1, 0xEA, 0x02];
const AND_EDX_IMM32: &[u8] = &[0x81, 0xE2];
const LEA_RAX_AT_RAX_RDX_8: &[u8] = &[0x48, 0x8D, 0x04, 0xD0];
const MOV_EDX_AT_RAX_4: &[u8] = &[0x8B, 0x50, 0x04];
const SUB_R14_RDX: &[u8] = &[0x49, 0x29, 0xD6];
const MOV_EDX_AT_RAX: &[u8] = &[0x8B, 0x10];
const ADD_RAX_RDX: &[u8] = &[0x48, 0x01, 0xD0];
const JMP_RAX: &[u8] = &[0xFF, 0xE0];
const SUB_RAX_RDX: &[u8] = &[0x48, 0x29, 0xD0];
const SHR_EAX_1: &[u8] = &[0xD1, 0xE8];
const ADD_EAX_IMM32: &[u8] = &[0x05];
const NOPS: [&[u8]; 9] = [
    &[0x90],
    &[0x66, 0x90],
    &[0x0F, 0x1F, 0x00],
    &[0x0F, 0x1F, 0x40, 0x00],
    &[0x0F, 0x1F, 0x44, 0x00, 0x00],
    &[0x66, 0x0F, 0x1F, 0x44, 0x00, 0x00],
    &[0x0F, 0x1F, 0x80, 0x00, 0x00, 0x00, 0x00],
    &[0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00],
    &[0x66, 0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00],
];

#[derive(Default)]
pub(super) struct Encoder {
    code: Vec<u8>,
}

impl Encoder {
    pub(super) fn get_code(&self) -> &[u8] {
        &self.code
    }

    pub(super) fn get_position(&self) -> usize {
        self.code.len()
    }

    pub(super) fn align(&mut self, alignment: usize) {
        let mut padding = self.code.len().wrapping_neg() % alignment;
        while padding > 0 {
            let nop = NOPS[padding.min(NOPS.len()) - 1];
            self.code.extend_from_slice(nop);
            padding -= nop.len();
        }
    }

    pub(super) fn copy(&mut self, target: HostRegister, source: GuestRegister) {
        self.emit_guest_operand(&[0x8B], target.0, source);
    }

    pub(super) fn copy_unless_pinned(&mut self, operand: GuestRegister) -> HostRegister {
        operand.get_host().unwrap_or_else(|| {
            self.copy(ACCUMULATOR, operand);
            ACCUMULATOR
        })
    }

    pub(super) fn copy_from_accumulator(&mut self, target: GuestRegister) {
        self.emit_guest_operand(&[0x89], RAX, target);
    }

    pub(super) fn move_immediate(&mut self, target: GuestRegister, value: u32) {
        self.emit_guest_operand(&[0xC7], 0, target);
        self.code.extend_from_slice(&value.to_le_bytes());
    }

    pub(super) fn combine(&mut self, target: HostRegister, operation: u8, source: GuestRegister) {
        self.emit_guest_operand(&[operation], target.0, source);
    }

    pub(super) fn combine_immediate(&mut self, target: HostRegister, operation: u8, value: u32) {
        self.emit_rex(0, 0, target.0);
        let modrm = 0xC0 | (operation & 0x38) | (target.0 & 7);
        match i8::try_from(value as i32) {
            Ok(short) => self.code.extend_from_slice(&[0x83, modrm, short as u8]),
            Err(_) => {
                self.code.extend_from_slice(&[0x81, modrm]);
                self.code.extend_from_slice(&value.to_le_bytes());
            }
        }
    }

    pub(super) fn set_if(&mut self, condition: u8) {
        self.code.extend_from_slice(&[0x0F, 0x90 | condition, 0xC0]);
        self.code.extend_from_slice(MOVZX_EAX_AL);
    }

    pub(super) fn shift_immediate(&mut self, target: HostRegister, shift: u8, amount: u32) {
        self.emit_rex(0, 0, target.0);
        self.code
            .extend_from_slice(&[0xC1, 0xC0 | (shift << 3) | (target.0 & 7), amount as u8]);
    }

    // @INVARIANT The count must sit in cl and rcx may hold a pinned guest register, so edx keeps ecx across the shift
    pub(super) fn shift_by_register(&mut self, shift: u8, count: GuestRegister) {
        self.code.extend_from_slice(MOV_EDX_ECX);
        self.emit_guest_operand(&[0x8B], RCX, count);
        self.code.extend_from_slice(&[0xD3, 0xC0 | (shift << 3)]);
        self.code.extend_from_slice(MOV_ECX_EDX);
    }

    pub(super) fn multiply(&mut self, target: HostRegister, source: GuestRegister) {
        self.emit_guest_operand(&[0x0F, 0xAF], target.0, source);
    }

    pub(super) fn multiply_high(
        &mut self,
        is_accumulator_signed: bool,
        source: GuestRegister,
        is_source_signed: bool,
    ) {
        if is_accumulator_signed {
            self.code.extend_from_slice(MOVSXD_RAX_EAX);
        }
        self.emit_guest_operand(&[0x8B], RDX, source);
        if is_source_signed {
            self.code.extend_from_slice(MOVSXD_RDX_EDX);
        }
        self.code.extend_from_slice(IMUL_RAX_RDX);
        self.code.extend_from_slice(SHR_RAX_32);
    }

    pub(super) fn divide(
        &mut self,
        divisor: GuestRegister,
        is_signed: bool,
        wants_remainder: bool,
    ) {
        self.compare_guest_operand(divisor, 0);
        let by_zero = self.jump_if(EQUAL);
        let by_minus_one = is_signed.then(|| {
            self.compare_guest_operand(divisor, -1);
            self.jump_if(EQUAL)
        });
        self.code
            .extend_from_slice(if is_signed { CDQ } else { XOR_EDX_EDX });
        self.emit_guest_operand(&[0xF7], if is_signed { 7 } else { 6 }, divisor);
        if wants_remainder {
            self.code.extend_from_slice(MOV_EAX_EDX);
        }
        let divided = self.jump();
        let negated = by_minus_one.map(|at| {
            self.patch_relative(at, self.get_position());
            self.code.extend_from_slice(if wants_remainder {
                XOR_EAX_EAX
            } else {
                NEG_EAX
            });
            self.jump()
        });
        self.patch_relative(by_zero, self.get_position());
        if !wants_remainder {
            self.code.extend_from_slice(OR_EAX_MINUS_1);
        }
        self.patch_relative(divided, self.get_position());
        if let Some(at) = negated {
            self.patch_relative(at, self.get_position());
        }
    }

    pub(super) fn load(
        &mut self,
        target: HostRegister,
        width: u8,
        is_signed: bool,
        base: GuestRegister,
        offset: u32,
    ) {
        let address = self.locate_arena(base, offset);
        let opcode: &[u8] = match (width, is_signed) {
            (1, true) => &[0x0F, 0xBE],
            (1, false) => &[0x0F, 0xB6],
            (2, true) => &[0x0F, 0xBF],
            (2, false) => &[0x0F, 0xB7],
            _ => &[0x8B],
        };
        self.emit_arena_operand(opcode, target.0, address);
    }

    pub(super) fn store(
        &mut self,
        width: u8,
        base: GuestRegister,
        offset: u32,
        value: GuestRegister,
    ) {
        let source = match (value.index, value.host) {
            (0, _) => None,
            (_, Some(host)) => Some(host),
            (_, None) => {
                self.emit_guest_operand(&[0x8B], RDX, value);
                Some(RDX)
            }
        };
        let address = self.locate_arena(base, offset);
        if width == 2 {
            self.code.extend_from_slice(OPERAND_SIZE_16);
        }
        let is_byte = width == 1;
        match source {
            Some(source) => {
                // @INVARIANT A byte store from a pinned rbp, rsi or rdi reads bpl, sil or dil because `emit_arena_operand` always writes REX for r15, and without REX the same bytes read ch, dh or bh
                self.emit_arena_operand(&[if is_byte { 0x88 } else { 0x89 }], source, address);
            }
            None => {
                self.emit_arena_operand(&[if is_byte { 0xC6 } else { 0xC7 }], 0, address);
                self.code.resize(self.code.len() + usize::from(width), 0);
            }
        }
    }

    pub(super) fn jump(&mut self) -> usize {
        self.code.extend_from_slice(JMP_REL32);
        self.reserve_u32()
    }

    pub(super) fn jump_if(&mut self, condition: u8) -> usize {
        self.code.extend_from_slice(&[0x0F, 0x80 | condition]);
        self.reserve_u32()
    }

    pub(super) fn patch_relative(&mut self, at: usize, target: usize) {
        self.patch_value(at, target.wrapping_sub(at + 4) as u32);
    }

    pub(super) fn patch_value(&mut self, at: usize, value: u32) {
        self.code[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    pub(super) fn charge_fuel(&mut self) -> usize {
        self.code.extend_from_slice(SUB_R14_IMM32);
        self.reserve_u32()
    }

    pub(super) fn exit_at(&mut self, pc: u32, epilogue: usize) {
        self.code.extend_from_slice(MOV_EAX_IMM32);
        self.code.extend_from_slice(&pc.to_le_bytes());
        let at = self.jump();
        self.patch_relative(at, epilogue);
    }

    pub(super) fn emit_prologue(&mut self, registers: &[GuestRegister; 32]) {
        self.transfer_pinned(registers, 0x8B);
        self.code.extend_from_slice(JMP_RAX);
    }

    pub(super) fn emit_epilogue(&mut self, registers: &[GuestRegister; 32]) {
        self.transfer_pinned(registers, 0x89);
        self.code.extend_from_slice(JMP_AT_RSP_DISP32);
        self.code
            .extend_from_slice(&(REGISTER_BLOCK_BYTES as u32).to_le_bytes());
    }

    pub(super) fn check_jump_target(&mut self, guest_code_bytes: u32) -> [usize; 2] {
        self.code.extend_from_slice(LEA_EDX_AT_RAX_DISP32);
        self.code
            .extend_from_slice(&ARENA_CODE_OFFSET.wrapping_neg().to_le_bytes());
        self.code.extend_from_slice(TEST_DL_3);
        let misaligned = self.jump_if(NOT_EQUAL);
        // @SECURITY One unsigned compare of the offset from `.text` rejects a target below it, past it and `RETURN_SENTINEL_PC`
        self.code.extend_from_slice(CMP_EDX_IMM32);
        self.code.extend_from_slice(&guest_code_bytes.to_le_bytes());
        [misaligned, self.jump_if(ABOVE_OR_EQUAL)]
    }

    pub(super) fn jump_through_table(&mut self, table_mask: u32, fuel_exit: usize) -> usize {
        self.code.extend_from_slice(SHR_EDX_2);
        // @SECURITY The mask keeps a mispredicted bounds check from reading past the table (Spectre v1)
        self.code.extend_from_slice(AND_EDX_IMM32);
        self.code.extend_from_slice(&table_mask.to_le_bytes());
        let table = self.load_rip_relative_address(RAX);
        self.code.extend_from_slice(LEA_RAX_AT_RAX_RDX_8);
        self.code.extend_from_slice(MOV_EDX_AT_RAX_4);
        self.code.extend_from_slice(SUB_R14_RDX);
        let out_of_fuel = self.jump_if(LESS);
        self.patch_relative(out_of_fuel, fuel_exit);
        self.code.extend_from_slice(MOV_EDX_AT_RAX);
        let code = self.load_rip_relative_address(RAX);
        self.patch_relative(code, 0);
        self.code.extend_from_slice(ADD_RAX_RDX);
        self.code.extend_from_slice(JMP_RAX);
        table
    }

    pub(super) fn exit_through_table(&mut self, epilogue: usize) -> usize {
        let table = self.load_rip_relative_address(RDX);
        self.code.extend_from_slice(SUB_RAX_RDX);
        self.code.extend_from_slice(SHR_EAX_1);
        self.code.extend_from_slice(ADD_EAX_IMM32);
        self.code
            .extend_from_slice(&ARENA_CODE_OFFSET.to_le_bytes());
        let at = self.jump();
        self.patch_relative(at, epilogue);
        table
    }

    fn locate_arena(&mut self, base: GuestRegister, offset: u32) -> ArenaAddress {
        let disp = offset as i32;
        // @SECURITY The 64 KB Lower and Upper Guard Pages cover a 12-bit displacement, so `[r15 + base + disp]` with a zero-extended 32-bit base stays inside the reservation
        assert!(
            (-2048..2048).contains(&disp),
            "a guest access displacement is a 12-bit immediate"
        );
        let base = self.copy_unless_pinned(base).0;
        ArenaAddress { base, disp }
    }

    fn compare_guest_operand(&mut self, operand: GuestRegister, value: i8) {
        self.emit_guest_operand(&[0x83], 7, operand);
        self.code.extend_from_slice(&[value as u8]);
    }

    fn load_rip_relative_address(&mut self, target: u8) -> usize {
        self.code
            .extend_from_slice(&[0x48, 0x8D, 0x05 | (target << 3)]);
        self.reserve_u32()
    }

    fn reserve_u32(&mut self) -> usize {
        self.code.extend_from_slice(&[0; 4]);
        self.code.len() - 4
    }

    fn transfer_pinned(&mut self, registers: &[GuestRegister; 32], opcode: u8) {
        for register in registers {
            if let Some(host) = register.host {
                self.emit_frame_operand(&[opcode], host, register.index);
            }
        }
    }

    fn emit_guest_operand(&mut self, opcode: &[u8], register: u8, operand: GuestRegister) {
        match operand.host {
            Some(host) => {
                self.emit_rex(register, 0, host);
                self.code.extend_from_slice(opcode);
                self.code
                    .extend_from_slice(&[0xC0 | ((register & 7) << 3) | (host & 7)]);
            }
            None => self.emit_frame_operand(opcode, register, operand.index),
        }
    }

    fn emit_frame_operand(&mut self, opcode: &[u8], register: u8, index: u8) {
        self.emit_rex(register, 0, 0);
        self.code.extend_from_slice(opcode);
        self.code
            .extend_from_slice(&[0x44 | ((register & 7) << 3), 0x24, 4 * index]);
    }

    // @SECURITY The one encoding of a guest memory access, `[r15 + base + disp]` with scale 1
    fn emit_arena_operand(&mut self, opcode: &[u8], register: u8, address: ArenaAddress) {
        self.emit_rex(register, address.base, R15);
        self.code.extend_from_slice(opcode);
        let modrm = ((register & 7) << 3) | 0b100;
        let sib = ((address.base & 7) << 3) | (R15 & 7);
        match i8::try_from(address.disp) {
            Ok(0) => self.code.extend_from_slice(&[modrm, sib]),
            Ok(short) => self
                .code
                .extend_from_slice(&[0x40 | modrm, sib, short as u8]),
            Err(_) => {
                self.code.extend_from_slice(&[0x80 | modrm, sib]);
                self.code.extend_from_slice(&address.disp.to_le_bytes());
            }
        }
    }

    // @SECURITY Never sets REX.W, so every write to a pinned register is a 32-bit operation that leaves its upper half zero for `[r15 + base + disp]`
    fn emit_rex(&mut self, register: u8, index: u8, base: u8) {
        let rex = ((register >> 3) << 2) | ((index >> 3) << 1) | (base >> 3);
        if rex != 0 {
            self.code.extend_from_slice(&[0x40 | rex]);
        }
    }
}

#[derive(Copy, Clone, Default)]
pub(super) struct GuestRegister {
    index: u8,
    host: Option<u8>,
}

impl GuestRegister {
    pub(super) fn pin(ranking: &[usize]) -> [Self; 32] {
        let mut registers = core::array::from_fn(|index| Self {
            index: index as u8,
            host: None,
        });
        for (&index, &host) in ranking.iter().zip(&PINNED_HOSTS) {
            registers[index].host = Some(host);
        }
        registers
    }

    pub(super) fn get_host(self) -> Option<HostRegister> {
        self.host.map(HostRegister)
    }
}

// @SECURITY Built only here, from eax or a pinned register, so the translator never names r14, r15 or rsp as a target
#[derive(Copy, Clone)]
pub(super) struct HostRegister(u8);

#[derive(Copy, Clone)]
struct ArenaAddress {
    base: u8,
    disp: i32,
}
