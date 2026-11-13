use core::arch::naked_asm;
use core::cell::Cell;
use core::ptr::NonNull;
use std::io;

use super::os::{self, native_code};
use super::{MmuSandbox, TOTAL_RESERVE_BYTES};
use nak_abi::OS_PAGE_BYTES;

pub(super) const FAULT_EXIT_PC: u64 = u64::MAX;
const REGISTER_BLOCK_BYTES: usize = 128;

thread_local! {
    static NATIVE_RUN: Cell<Option<NativeRun>> = const { Cell::new(None) };
}

pub(super) struct NativeCode {
    base: NonNull<u8>,
    len: usize,
    epilogue: usize,
}

impl NativeCode {
    pub(super) fn new(code: &[u8], epilogue: usize) -> io::Result<Self> {
        if !native_code::install_fault_handler() {
            return Err(io::Error::other(
                "the native code fault handler is not installed",
            ));
        }
        let len = code.len().next_multiple_of(OS_PAGE_BYTES as usize);
        let native = Self {
            base: os::reserve(len)?,
            len,
            epilogue,
        };
        // @SAFETY The commit, the copy and the protection stay inside the `len` bytes just reserved, and `code.len() <= len`
        unsafe {
            os::commit_rw(native.base.as_ptr(), len)?;
            native
                .base
                .as_ptr()
                .copy_from_nonoverlapping(code.as_ptr(), code.len());
            native_code::protect_executable(native.base.as_ptr(), len)?;
        }
        Ok(native)
    }

    fn run(&self, regs: &mut [u32; 32], fuel: &mut i64, mem: &mut MmuSandbox) -> NativeExit {
        let code_start = self.base.as_ptr().addr();
        NATIVE_RUN.set(Some(NativeRun {
            code_start,
            code_len: self.len,
            reservation_start: mem.alloc_base.as_ptr().addr(),
            epilogue: code_start + self.epilogue,
        }));
        // @SAFETY The region holds code that touches only the register block and the reservation of `mem`, and a fault in it returns through the epilogue while `NATIVE_RUN` is set
        let exit =
            unsafe { enter_native_code(regs, fuel, mem.arena_base.as_ptr(), self.base.as_ptr()) };
        NATIVE_RUN.set(None);
        exit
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

pub(super) fn claim_fault(ip: usize, addr: usize) -> Option<usize> {
    let run = NATIVE_RUN.get()?;
    let is_native_access = ip.wrapping_sub(run.code_start) < run.code_len
        && addr.wrapping_sub(run.reservation_start) < TOTAL_RESERVE_BYTES;
    is_native_access.then(|| {
        NATIVE_RUN.set(None);
        run.epilogue
    })
}

#[repr(C)]
struct NativeExit {
    pc: u64,
    fault_ip: u64,
}

#[derive(Copy, Clone)]
struct NativeRun {
    code_start: usize,
    code_len: usize,
    reservation_start: usize,
    epilogue: usize,
}

#[unsafe(naked)]
unsafe extern "sysv64" fn enter_native_code(
    regs: *mut [u32; 32],
    fuel: *mut i64,
    arena: *mut u8,
    prologue: *const u8,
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
        "mov rax, rcx",
        "lea rsi, [rdi + 4]",
        "lea rdi, [rsp + 4]",
        "mov ecx, 31",
        "rep movsd",
        "mov dword ptr [rsp], 0",
        "jmp rax",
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
    use super::*;
    use crate::sandbox::interpreter::{Cpu, RA};
    use crate::sandbox::test_support::*;
    use crate::sandbox::{GuestFault, RETURN_SENTINEL_PC, SandboxTrap, verify_nak};
    use nak_abi::ARENA_CODE_OFFSET;

    #[test]
    fn native_code_on_a_spawned_thread_exits_and_faults_into_the_interpreter() {
        std::thread::spawn(|| {
            let ret_pc = ARENA_CODE_OFFSET + 4;
            let charge_block = [0x49, 0x83, 0xEE, 0x02];
            let read_a1 = [0x8B, 0x44, 0x24, (4 * A1) as u8];
            let load_word = [0x41, 0x8B, 0x04, 0x07];
            let write_t0 = [0x89, 0x44, 0x24, (4 * T0) as u8];
            let exit_at_ret = [&[0xB8][..], &ret_pc.to_le_bytes()].concat();
            let epilogue = [0xFF, 0xA4, 0x24, 0x80, 0, 0, 0];
            let code = [
                &charge_block[..],
                &read_a1,
                &load_word,
                &write_t0,
                &exit_at_ret,
                &epilogue,
            ]
            .concat();
            let native = NativeCode::new(&code, code.len() - epilogue.len()).unwrap();
            let load_ip = native.base.as_ptr().addr() + charge_block.len() + read_a1.len();

            let word = 0xDEAD_BEEF_u32;
            let program = [i(LW, T0, A1, 0), ret(), word];
            let payload: Vec<u8> = program.iter().flat_map(|w| w.to_le_bytes()).collect();
            let image = signed_image(test_header(8, 0, 4), &payload);
            let nak = verify_nak(&image).unwrap();
            let mut mem = MmuSandbox::new(&nak).unwrap();
            let mut cpu = Cpu::new(&nak);
            cpu.regs[RA] = RETURN_SENTINEL_PC;

            cpu.regs[A1] = mem.layout.data_offset;
            let mut fuel = 10;
            let exit = native.run(&mut cpu.regs, &mut fuel, &mut mem);
            assert_eq!((exit.pc, fuel, cpu.regs[T0]), (u64::from(ret_pc), 8, word));
            assert_eq!(cpu.resume(&mut mem, ret_pc, fuel as u32 + 1, 10), Ok(2));

            cpu.regs[A1] = 0x10;
            let mut fuel = 10;
            let exit = native.run(&mut cpu.regs, &mut fuel, &mut mem);
            assert_eq!(
                (exit.pc, exit.fault_ip, fuel),
                (FAULT_EXIT_PC, load_ip as u64, 8)
            );
            assert_eq!(
                cpu.resume(&mut mem, ARENA_CODE_OFFSET, fuel as u32 + 2, 10),
                Err(GuestFault {
                    pc: ARENA_CODE_OFFSET,
                    trap: SandboxTrap::MemoryAccessViolation {
                        addr: 0x10,
                        size: 4,
                        is_write: false,
                    },
                })
            );
        })
        .join()
        .unwrap();
    }
}
