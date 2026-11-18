//! Trust boundary around an untrusted `.nak` guest.
//! Verifies the Ed25519 signature and `JALR` jump table before loading, reserves an isolated virtual address space with lower and upper guard pages, runs each call on the JIT where the host has it and on the interpreter otherwise under one exact instruction limit, installs the fault handler that turns a fault in native code into an exit, and exposes guest output through volatile reads on `GuestArena`.

use core::fmt;
use core::hint::cold_path;
use core::marker::PhantomData;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicBool, Ordering};
use std::io;
use std::path::PathBuf;
use std::sync::OnceLock;

use ed25519_dalek::{Signature, VerifyingKey};

use interpreter::Cpu;
use nak_abi::{
    FRAME_ELEMENTS_OFFSET, FrameContext, HeaderError, NakHeader, OS_PAGE_BYTES, SectionLayout,
    TEXT_INPUT_HEADER_BYTES, UiElement, signed_message_parts,
};

mod interpreter;
#[cfg(target_arch = "x86_64")]
mod jit;
#[cfg(test)]
pub(crate) mod test_support;

const HEADER_BYTES: usize = size_of::<NakHeader>();

/// Size of each of the Lower and Upper Guard Pages around the 4 GB Arena.
// @SECURITY Covers the full signed 12-bit `rv32im` load/store immediate (`-2048 ..= +2047`), so the
// JIT emits `base + imm` without bounds checks and still lands inside the reservation.
const GUARD_BYTES: usize = 64 * 1024;
const ARENA_BYTES: usize = 1 << 32;
const TOTAL_RESERVE_BYTES: usize = ARENA_BYTES + 2 * GUARD_BYTES;
const _: () = assert!(usize::BITS == 64, "the 4 GB Arena requires a 64-bit host");

/// Return address the Host plants in `ra`; a guest `ret` to it ends the call.
// @SECURITY: Never a valid code target (far above `.text`), so only `JALR` can reach it and only
// the Host can plant it.
const RETURN_SENTINEL_PC: u32 = 0xFFFF_FFFC;

/// Instruction budget of one `render()` call after initialization.
pub const MAX_FRAME_INSTRUCTIONS: u32 = 35_000_000;
/// Instruction budget of the first `render()` call of each `NakInstance`, where a guest runs its initialization.
pub const MAX_FIRST_FRAME_INSTRUCTIONS: u32 = 160_000_000;

static IS_INTERPRETER_REQUESTED: AtomicBool = AtomicBool::new(false);
static CRASH_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Load-time rejection reasons for an untrusted `.nak` image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NakVerifyError {
    TooShort { len: usize },
    Header(HeaderError),
    LengthMismatch { expected: u64, actual: u64 },
    InvalidPubkey,
    BadSignature,
}

/// A `.nak` image whose header caps, exact payload length, and Ed25519 signature were verified.
// @SECURITY: Fields are private so `verify_nak` is the only constructor of this type.
pub struct VerifiedNak<'a> {
    layout: SectionLayout,
    #[cfg(target_arch = "x86_64")]
    signature: [u8; 64],
    code: &'a [u8],
    rodata: &'a [u8],
    data: &'a [u8],
}

/// Parses and verifies an untrusted `.nak` image straight from a network buffer of any alignment.
pub fn verify_nak(bytes: &[u8]) -> Result<VerifiedNak<'_>, NakVerifyError> {
    if bytes.len() < HEADER_BYTES {
        return Err(NakVerifyError::TooShort { len: bytes.len() });
    }
    // @SECURITY: `pod_read_unaligned` copies out of the buffer; `bytemuck::from_bytes` would panic
    // (remote DoS) because network buffers are not aligned to `NakHeader`'s `align(32)`.
    let header: NakHeader = bytemuck::pod_read_unaligned(&bytes[..HEADER_BYTES]);
    let layout = SectionLayout::from_header(&header).map_err(NakVerifyError::Header)?;

    let code_end = HEADER_BYTES + header.code_size as usize;
    let rodata_end = code_end + header.rodata_size as usize;
    let expected = (rodata_end as u64) + (header.data_size as u64);
    if bytes.len() as u64 != expected {
        return Err(NakVerifyError::LengthMismatch {
            expected,
            actual: bytes.len() as u64,
        });
    }

    let key =
        VerifyingKey::from_bytes(&header.pubkey).map_err(|_| NakVerifyError::InvalidPubkey)?;
    let signature = Signature::from_bytes(&header.signature);
    // @PERF: One contiguous copy of the payload per load; `verify_stream` (feature `hazmat`) skips
    // the small-order checks of `verify_strict`, so streaming is not an option.
    let message = signed_message_parts(bytes).concat();
    // @SECURITY: `verify_strict` rejects small-order public keys (weak keys) and small-order `R`,
    // closing the forgery paths that plain `verify` leaves open.
    key.verify_strict(&message, &signature)
        .map_err(|_| NakVerifyError::BadSignature)?;

    Ok(VerifiedNak {
        layout,
        #[cfg(target_arch = "x86_64")]
        signature: header.signature,
        code: &bytes[HEADER_BYTES..code_end],
        rodata: &bytes[code_end..rodata_end],
        data: &bytes[rodata_end..],
    })
}

pub fn request_interpreter() {
    IS_INTERPRETER_REQUESTED.store(true, Ordering::Relaxed);
}

pub fn set_crash_dir(dir: PathBuf) {
    let _ = CRASH_DIR.set(dir);
}

/// Runtime guest faults; each one terminates only the offending view.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SandboxTrap {
    MemoryAccessViolation {
        addr: u32,
        size: u32,
        is_write: bool,
    },
    InvalidCodeTarget(u32),
    IllegalInstruction(u32),
    /// `UNIMP`, `EBREAK`, or a `0x0000_0000` word (including the code padding).
    GuestPanic,
    /// `ECALL` with this `a7`; Horizon 0 exposes no syscalls.
    UnsupportedSyscall(u32),
    OutOfFuel {
        instruction_limit: u32,
    },
}

impl fmt::Display for SandboxTrap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MemoryAccessViolation {
                addr,
                size,
                is_write,
            } => write!(
                f,
                "MemoryAccessViolation {{ addr: 0x{addr:08x}, size: 0x{size:08x}, is_write: {is_write} }}"
            ),
            Self::InvalidCodeTarget(target) => write!(f, "InvalidCodeTarget(0x{target:08x})"),
            Self::OutOfFuel { .. } => f.write_str("OutOfFuel"),
            _ => write!(f, "{self:?}"),
        }
    }
}

/// A trap plus the guest `pc` of the instruction that raised it.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct GuestFault {
    pub pc: u32,
    pub trap: SandboxTrap,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct RenderFuel {
    pub instructions: u32,
    pub instruction_limit: u32,
}

/// The first trap is sticky. Every later `run_render` returns it until the shell replaces the instance.
pub struct NakInstance {
    cpu: Cpu,
    mem: MmuSandbox,
    #[cfg(target_arch = "x86_64")]
    native: Option<jit::NativeCode>,
    is_jit_chosen: bool,
    fault: Option<GuestFault>,
    has_rendered: bool,
}

impl NakInstance {
    pub fn new(image: &VerifiedNak<'_>) -> io::Result<Self> {
        Ok(Self {
            cpu: Cpu::new(image),
            mem: MmuSandbox::new(image)?,
            #[cfg(target_arch = "x86_64")]
            native: Self::translate(image),
            is_jit_chosen: true,
            fault: None,
            has_rendered: false,
        })
    }

    pub fn uses_jit(&self) -> bool {
        self.is_jit_chosen && self.has_native_code()
    }

    #[cfg(target_arch = "x86_64")]
    pub fn has_native_code(&self) -> bool {
        self.native.is_some()
    }

    #[cfg(not(target_arch = "x86_64"))]
    pub fn has_native_code(&self) -> bool {
        false
    }

    pub fn switch_engine(&mut self) {
        self.is_jit_chosen = !self.is_jit_chosen;
    }

    pub fn write_text_input(&mut self, address: u32, text: &str) {
        let header = (text.len() as u32).to_le_bytes();
        let bytes_address = address + TEXT_INPUT_HEADER_BYTES as u32;
        // @INVARIANT Pass 0 of the last frame checked the whole buffer at address inside .data + .bss or the heap, and text fits its capacity
        self.mem
            .store(address, header)
            .and_then(|()| self.mem.store_bytes(bytes_address, text.as_bytes()))
            .expect("the text fits the buffer Pass 0 checked");
    }

    pub fn view(&self) -> GuestArena<'_> {
        self.mem.view()
    }

    /// The first call runs under `MAX_FIRST_FRAME_INSTRUCTIONS` and every later call under `MAX_FRAME_INSTRUCTIONS`.
    pub fn run_render(&mut self, ctx: FrameContext) -> Result<RenderFuel, GuestFault> {
        if let Some(fault) = self.fault {
            cold_path();
            return Err(fault);
        }
        let l = self.mem.layout;
        // @SECURITY Only the input fields of the caller pass and the Host's layout fills the section fields, so line 2 and every reserved field reach the guest as 0 and an old FrameContext passed again hands no stale output to a guest that does not write it
        let ctx = FrameContext {
            viewport_w: ctx.viewport_w,
            viewport_h: ctx.viewport_h,
            mouse_x: ctx.mouse_x,
            mouse_y: ctx.mouse_y,
            hot_id: ctx.hot_id,
            clicked_id: ctx.clicked_id,
            timestamp_us: ctx.timestamp_us,
            scroll_y: ctx.scroll_y,
            input_flags: ctx.input_flags,
            buttons: ctx.buttons,
            typed_len: ctx.typed_len,
            hover_ids: ctx.hover_ids,
            focused_field: ctx.focused_field,
            typed: ctx.typed,
            frame_arena_offset: l.frame_arena_offset,
            frame_arena_size: l.frame_arena_size,
            heap_offset: l.heap_offset,
            heap_size: l.heap_size,
            ..FrameContext::default()
        };
        let ctx_bytes = bytemuck::cast::<FrameContext, [u8; size_of::<FrameContext>()]>(ctx);
        self.mem
            .store(l.frame_arena_offset, ctx_bytes)
            .expect("the FrameContext lies inside the committed Frame Arena");
        let instruction_limit = if self.has_rendered {
            MAX_FRAME_INSTRUCTIONS
        } else {
            MAX_FIRST_FRAME_INSTRUCTIONS
        };
        self.has_rendered = true;
        let result = self
            .call_guest(l.frame_arena_offset, instruction_limit)
            .map(|instructions| RenderFuel {
                instructions,
                instruction_limit,
            });
        if let Err(fault) = result {
            cold_path();
            self.fault = Some(fault);
        }
        result
    }

    fn call_guest(&mut self, a0: u32, fuel: u32) -> Result<u32, GuestFault> {
        #[cfg(target_arch = "x86_64")]
        if self.is_jit_chosen
            && let Some(native) = &self.native
        {
            return native.call(&mut self.cpu, &mut self.mem, a0, fuel);
        }
        self.cpu.call(&mut self.mem, a0, fuel)
    }

    #[cfg(target_arch = "x86_64")]
    fn translate(image: &VerifiedNak<'_>) -> Option<jit::NativeCode> {
        if IS_INTERPRETER_REQUESTED.load(Ordering::Relaxed) {
            return None;
        }
        jit::NativeCode::new(image)
            .inspect_err(|error| eprintln!("nak: the JIT is off for this guest: {error}"))
            .ok()
    }
}

/// One guest instance's 4 GB Arena, reserved `PAGE_NOACCESS` / `PROT_NONE` with only the sections
/// of its `SectionLayout` committed.
struct MmuSandbox {
    alloc_base: NonNull<u8>,
    arena_base: NonNull<u8>,
    layout: SectionLayout,
}

// @SAFETY The reservation behind `alloc_base` and `arena_base` is owned by this sandbox and by no other pointer, so a move to another thread hands over the whole Arena and every access runs on the thread that holds the sandbox
unsafe impl Send for MmuSandbox {}

impl MmuSandbox {
    fn new(image: &VerifiedNak<'_>) -> io::Result<Self> {
        let alloc_base = os::reserve(TOTAL_RESERVE_BYTES)?;
        // @INVARIANT: `Self` is built before any commit so an early `?` still releases the
        // reservation through `Drop`.
        let sandbox = Self {
            alloc_base,
            // @SAFETY: `GUARD_BYTES < TOTAL_RESERVE_BYTES`, so the offset stays inside the reservation.
            arena_base: unsafe { alloc_base.add(GUARD_BYTES) },
            layout: image.layout,
        };
        let l = image.layout;
        // @SAFETY: Every range comes from a validated `SectionLayout` (page-aligned offsets, whole
        // layout below `2^27`), so each one is page-aligned and inside the 4 GB Arena.
        unsafe {
            sandbox.commit_section(
                l.rodata_offset,
                l.rodata_size.next_multiple_of(OS_PAGE_BYTES),
                image.rodata,
                true,
            )?;
            sandbox.commit_section(
                l.data_offset,
                l.data_bss_size.next_multiple_of(OS_PAGE_BYTES),
                image.data,
                false,
            )?;
            sandbox.commit_section(l.stack_offset, l.stack_top - l.stack_offset, &[], false)?;
            sandbox.commit_section(l.frame_arena_offset, l.frame_arena_size, &[], false)?;
            sandbox.commit_section(l.heap_offset, l.heap_size, &[], false)?;
        }
        Ok(sandbox)
    }

    /// Borrowing the sandbox for the view guarantees the guest is not running while the solver reads.
    fn view(&self) -> GuestArena<'_> {
        GuestArena {
            base: self.arena_base,
            layout: self.layout,
            _mem: PhantomData,
        }
    }

    #[inline(always)]
    fn load<const N: usize>(&self, addr: u32) -> Result<[u8; N], SandboxTrap> {
        let ptr = self.check(addr, N as u32, false)?;
        // @SAFETY: `check` proved all `N` bytes are committed and readable. `[u8; N]` has alignment 1,
        // so the unaligned addresses `rv32im` allows (and LLVM emits) are sound on the Host.
        Ok(unsafe { ptr.cast::<[u8; N]>().read() })
    }

    #[inline(always)]
    fn store<const N: usize>(&mut self, addr: u32, bytes: [u8; N]) -> Result<(), SandboxTrap> {
        let ptr = self.check(addr, N as u32, true)?;
        // @SAFETY: `check` proved all `N` bytes are committed and writable; alignment 1 as in `load`.
        unsafe { ptr.cast::<[u8; N]>().write(bytes) };
        Ok(())
    }

    fn store_bytes(&mut self, addr: u32, bytes: &[u8]) -> Result<(), SandboxTrap> {
        let size = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
        let ptr = self.check(addr, size, true)?;
        // @SAFETY `check` proved all `size` bytes are committed and writable, and `bytes` lives in Host memory outside the Arena
        unsafe { ptr.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len()) };
        Ok(())
    }

    /// Commits `[offset, offset + len)` read-write (zero-filled by the OS), copies `init` to its
    /// start, and optionally seals it read-only before any guest instruction runs.
    ///
    /// # Safety
    /// The range must be page-aligned, inside the Arena, and `init.len() <= len`.
    unsafe fn commit_section(
        &self,
        offset: u32,
        len: u32,
        init: &[u8],
        read_only: bool,
    ) -> io::Result<()> {
        // @PERF: Windows fails `VirtualAlloc` / `VirtualProtect` with `ERROR_INVALID_PARAMETER`
        // for `dwSize == 0`, so empty optional sections must skip the syscalls entirely.
        if len == 0 {
            return Ok(());
        }
        let len = len as usize;
        // @SAFETY: Caller guarantees the range lies inside the reservation; `init` fits in it.
        unsafe {
            let addr = self.arena_base.as_ptr().add(offset as usize);
            os::commit_rw(addr, len)?;
            core::ptr::copy_nonoverlapping(init.as_ptr(), addr, init.len());
            if read_only {
                os::protect_readonly(addr, len)?;
            }
        }
        Ok(())
    }

    /// Layer 1 software check. `[addr, addr + size)` must lie entirely inside ONE section, with
    /// `.rodata` and `.data + .bss` rounded up to whole pages as committed, before any host pointer is formed.
    #[inline(always)]
    fn check(&self, addr: u32, size: u32, is_write: bool) -> Result<*mut u8, SandboxTrap> {
        let l = &self.layout;
        let data_bss_pages = l.data_bss_size.next_multiple_of(OS_PAGE_BYTES);
        let rodata_pages = l.rodata_size.next_multiple_of(OS_PAGE_BYTES);
        // @PERF: Stack first: compiled guests hit spills and locals far more than any other section.
        let allowed = is_inside(addr, size, l.stack_offset, l.stack_top - l.stack_offset)
            || is_inside(addr, size, l.data_offset, data_bss_pages)
            || is_inside(addr, size, l.frame_arena_offset, l.frame_arena_size)
            || is_inside(addr, size, l.heap_offset, l.heap_size)
            || (!is_write && is_inside(addr, size, l.rodata_offset, rodata_pages));
        if !allowed {
            cold_path();
            return Err(SandboxTrap::MemoryAccessViolation {
                addr,
                size,
                is_write,
            });
        }
        // @SAFETY: `addr < 2^27` inside a committed section, well within the reservation.
        Ok(unsafe { self.arena_base.as_ptr().add(addr as usize) })
    }
}

impl Drop for MmuSandbox {
    fn drop(&mut self) {
        // @SAFETY: `alloc_base` is the exact pointer returned by `os::reserve(TOTAL_RESERVE_BYTES)`
        // (never `arena_base`), released exactly once here.
        let released = unsafe { os::release(self.alloc_base.as_ptr(), TOTAL_RESERVE_BYTES) };
        // A failure means wrong arguments (a deterministic Host bug that the first debug test
        // catches); aborting every tab under `panic = "abort"` would be worse than leaking VA.
        debug_assert!(
            released,
            "Arena release failed: {}",
            io::Error::last_os_error()
        );
    }
}

/// Every range it hands out was checked against the `SectionLayout`, so no slice spans an uncommitted page.
pub struct GuestArena<'a> {
    base: NonNull<u8>,
    layout: SectionLayout,
    _mem: PhantomData<&'a [u8]>,
}

impl<'a> GuestArena<'a> {
    pub fn read_frame_context(&self) -> FrameContext {
        // @SAFETY `base` and `frame_arena_offset` are page aligned and the Frame Arena is committed, so the `FRAME_CONTEXT_BYTES` bytes are readable through a 64-byte aligned pointer.
        unsafe {
            self.locate(self.layout.frame_arena_offset)
                .cast::<FrameContext>()
                .read_volatile()
        }
    }

    /// `false` when `count` elements and the `frame_bytes_used` tail would overlap in the Frame Arena.
    pub fn read_elements(
        &self,
        count: u32,
        frame_bytes_used: u32,
        out: &mut Vec<UiElement>,
    ) -> bool {
        if !self.frame_fits(count, frame_bytes_used) {
            cold_path();
            return false;
        }
        out.clear();
        out.reserve(count as usize);
        let first = self
            .locate(self.layout.frame_arena_offset + FRAME_ELEMENTS_OFFSET)
            .cast::<UiElement>();
        // @SECURITY One volatile copy per element, so a guest sharing the Output Region cannot change `parent_idx` or `text_len` between Pass 0 and Pass 4.
        // @SAFETY `frame_fits` proved every element lies inside the committed Frame Arena, and the 256-byte header keeps the 8-byte alignment of `UiElement`.
        for i in 0..count as usize {
            out.push(unsafe { first.add(i).read_volatile() });
        }
        true
    }

    /// Readable sections are `.rodata`, `.data + .bss`, the last `frame_bytes_used` bytes of the Frame Arena, and the heap.
    pub fn slice(&self, offset: u32, len: u32, frame_bytes_used: u32) -> Option<&'a [u8]> {
        let l = &self.layout;
        let tail = frame_bytes_used.min(l.frame_arena_size);
        let tail_offset = l.frame_arena_offset + l.frame_arena_size - tail;
        // @SECURITY The Call Stack is excluded. Its bytes are dead once `render()` returns, so a slice there could only reference stale or attacker-recycled memory.
        let allowed = is_inside(offset, len, l.rodata_offset, l.rodata_size)
            || is_inside(offset, len, l.data_offset, l.data_bss_size)
            || is_inside(offset, len, tail_offset, tail)
            || is_inside(offset, len, l.heap_offset, l.heap_size);
        if !allowed {
            cold_path();
            return None;
        }
        // @SAFETY The range lies inside one committed section and the borrow keeps the guest from running while the slice lives.
        Some(unsafe { core::slice::from_raw_parts(self.locate(offset), len as usize) })
    }

    /// Readable sections that outlive the frame and that the guest writes, `.data + .bss` and the heap.
    pub fn slice_persistent(&self, offset: u32, len: u32) -> Option<&'a [u8]> {
        let l = &self.layout;
        let is_persistent = is_inside(offset, len, l.data_offset, l.data_bss_size)
            || is_inside(offset, len, l.heap_offset, l.heap_size);
        is_persistent.then(|| self.slice(offset, len, 0)).flatten()
    }

    fn frame_fits(&self, count: u32, frame_bytes_used: u32) -> bool {
        let used = (FRAME_ELEMENTS_OFFSET as u64)
            + (count as u64) * (size_of::<UiElement>() as u64)
            + (frame_bytes_used as u64);
        used <= self.layout.frame_arena_size as u64
    }

    fn locate(&self, offset: u32) -> *const u8 {
        self.base.as_ptr().wrapping_add(offset as usize)
    }
}

#[inline(always)]
fn is_inside(addr: u32, size: u32, section_offset: u32, section_len: u32) -> bool {
    // @SECURITY `u64` math, so `0xFFFF_FFFE + 4` cannot wrap back into a valid section.
    let start = addr as u64;
    let end = start + size as u64;
    start >= section_offset as u64 && end <= (section_offset as u64) + (section_len as u64)
}

#[cfg(windows)]
mod os {
    use core::ptr::NonNull;
    use std::io;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE,
        VirtualAlloc, VirtualFree, VirtualProtect,
    };

    pub(super) fn reserve(len: usize) -> io::Result<NonNull<u8>> {
        // @SAFETY: A fresh `MEM_RESERVE` at an OS-chosen address touches no existing memory.
        let ptr = unsafe { VirtualAlloc(core::ptr::null(), len, MEM_RESERVE, PAGE_NOACCESS) };
        NonNull::new(ptr.cast()).ok_or_else(io::Error::last_os_error)
    }

    pub(super) unsafe fn commit_rw(addr: *mut u8, len: usize) -> io::Result<()> {
        // @SAFETY: Caller guarantees `[addr, addr + len)` is inside our own reservation.
        let ptr = unsafe { VirtualAlloc(addr.cast(), len, MEM_COMMIT, PAGE_READWRITE) };
        if ptr.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub(super) unsafe fn protect_readonly(addr: *mut u8, len: usize) -> io::Result<()> {
        let mut old = 0;
        // @SAFETY: Caller guarantees `[addr, addr + len)` is committed inside our reservation.
        let ok = unsafe { VirtualProtect(addr.cast(), len, PAGE_READONLY, &mut old) };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub(super) unsafe fn release(alloc_base: *mut u8, _len: usize) -> bool {
        // @SAFETY: `MEM_RELEASE` requires the original `VirtualAlloc` base and `dwSize == 0`.
        unsafe { VirtualFree(alloc_base.cast(), 0, MEM_RELEASE) != 0 }
    }

    #[cfg(target_arch = "x86_64")]
    pub(super) mod native_code {
        use std::io;
        use std::sync::OnceLock;

        use windows_sys::Win32::Foundation::EXCEPTION_ACCESS_VIOLATION;
        use windows_sys::Win32::System::Diagnostics::Debug::{
            AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH,
            EXCEPTION_POINTERS, FlushInstructionCache,
        };
        use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READ, VirtualProtect};
        use windows_sys::Win32::System::Threading::GetCurrentProcess;

        use crate::sandbox::jit::{FAULT_EXIT_PC, claim_fault};

        static FAULT_HANDLER_INSTALLED: OnceLock<bool> = OnceLock::new();

        pub(in crate::sandbox) unsafe fn protect_executable(
            addr: *mut u8,
            len: usize,
        ) -> io::Result<()> {
            let mut old = 0;
            // @SAFETY Caller guarantees `[addr, addr + len)` is committed inside our reservation
            let is_executable =
                unsafe { VirtualProtect(addr.cast(), len, PAGE_EXECUTE_READ, &mut old) } != 0;
            if is_executable
                && unsafe { FlushInstructionCache(GetCurrentProcess(), addr.cast(), len) } != 0
            {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        }

        pub(in crate::sandbox) fn install_fault_handler() -> bool {
            *FAULT_HANDLER_INSTALLED.get_or_init(|| {
                // @SAFETY The handler has the signature the system expects and lives as long as the process
                !unsafe { AddVectoredExceptionHandler(1, Some(redirect_native_fault)) }.is_null()
            })
        }

        unsafe extern "system" fn redirect_native_fault(info: *mut EXCEPTION_POINTERS) -> i32 {
            // @SAFETY The system passes exception and context records that stay valid until the handler returns
            let (record, context) =
                unsafe { (&*(*info).ExceptionRecord, &mut *(*info).ContextRecord) };
            let ip = context.Rip as usize;
            if record.ExceptionCode == EXCEPTION_ACCESS_VIOLATION
                && let Some(epilogue) = claim_fault(ip, record.ExceptionInformation[1])
            {
                context.Rax = FAULT_EXIT_PC;
                context.Rdx = ip as u64;
                context.Rip = epilogue as u64;
                return EXCEPTION_CONTINUE_EXECUTION;
            }
            EXCEPTION_CONTINUE_SEARCH
        }
    }

    #[cfg(test)]
    pub(super) fn query(addr: *const u8) -> super::Protection {
        use super::Protection;
        use windows_sys::Win32::System::Memory::{
            MEM_FREE, MEMORY_BASIC_INFORMATION, VirtualQuery,
        };

        // @SAFETY: `VirtualQuery` only inspects the address space and writes into `info`.
        let info = unsafe {
            let mut info: MEMORY_BASIC_INFORMATION = core::mem::zeroed();
            VirtualQuery(
                addr.cast(),
                &mut info,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            );
            info
        };
        match (info.State, info.Protect) {
            (MEM_FREE, _) => Protection::Unmapped,
            (MEM_RESERVE, _) | (MEM_COMMIT, PAGE_NOACCESS) => Protection::NoAccess,
            (MEM_COMMIT, PAGE_READONLY) => Protection::ReadOnly,
            (MEM_COMMIT, PAGE_READWRITE) => Protection::ReadWrite,
            other => panic!("unexpected Arena page state/protection {other:?}"),
        }
    }
}

#[cfg(unix)]
mod os {
    use core::ptr::NonNull;
    use std::io;

    pub(super) fn reserve(len: usize) -> io::Result<NonNull<u8>> {
        // @SAFETY: A fresh anonymous `PROT_NONE` mapping at an OS-chosen address touches no
        // existing memory; `MAP_NORESERVE` keeps the 4 GB out of the commit charge.
        let ptr = unsafe {
            libc::mmap(
                core::ptr::null_mut(),
                len,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        NonNull::new(ptr.cast()).ok_or_else(io::Error::last_os_error)
    }

    pub(super) unsafe fn commit_rw(addr: *mut u8, len: usize) -> io::Result<()> {
        // @SAFETY: Caller guarantees `[addr, addr + len)` is page-aligned inside our own mapping.
        unsafe { protect(addr, len, libc::PROT_READ | libc::PROT_WRITE) }
    }

    pub(super) unsafe fn protect_readonly(addr: *mut u8, len: usize) -> io::Result<()> {
        // @SAFETY: Caller guarantees `[addr, addr + len)` is page-aligned inside our own mapping.
        unsafe { protect(addr, len, libc::PROT_READ) }
    }

    unsafe fn protect(addr: *mut u8, len: usize, prot: libc::c_int) -> io::Result<()> {
        // @SAFETY: Caller guarantees `[addr, addr + len)` is page-aligned inside our own mapping.
        let rc = unsafe { libc::mprotect(addr.cast(), len, prot) };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub(super) unsafe fn release(alloc_base: *mut u8, len: usize) -> bool {
        // @SAFETY: `[alloc_base, alloc_base + len)` is exactly the mapping returned by `reserve`.
        unsafe { libc::munmap(alloc_base.cast(), len) == 0 }
    }

    #[cfg(target_arch = "x86_64")]
    pub(super) mod native_code {
        use std::io;
        use std::sync::OnceLock;

        use crate::sandbox::jit::{FAULT_EXIT_PC, claim_fault};

        type SignalAction =
            unsafe extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut libc::c_void);
        type SignalHandler = unsafe extern "C" fn(libc::c_int);

        const SEGV_MAPERR: libc::c_int = 1;
        const SEGV_ACCERR: libc::c_int = 2;

        static PREVIOUS_SEGV_ACTION: OnceLock<Option<libc::sigaction>> = OnceLock::new();

        pub(in crate::sandbox) unsafe fn protect_executable(
            addr: *mut u8,
            len: usize,
        ) -> io::Result<()> {
            // @SAFETY Caller guarantees `[addr, addr + len)` is page aligned inside our mapping
            unsafe { super::protect(addr, len, libc::PROT_READ | libc::PROT_EXEC) }
        }

        pub(in crate::sandbox) fn install_fault_handler() -> bool {
            PREVIOUS_SEGV_ACTION
                .get_or_init(|| {
                    // @SAFETY An all zero sigaction is an empty action with an empty mask, and the handler matches the `SA_SIGINFO` signature
                    let mut action: libc::sigaction = unsafe { core::mem::zeroed() };
                    action.sa_sigaction =
                        redirect_native_fault as SignalAction as libc::sighandler_t;
                    action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
                    let mut previous: libc::sigaction = unsafe { core::mem::zeroed() };
                    let is_installed =
                        unsafe { libc::sigaction(libc::SIGSEGV, &action, &mut previous) } == 0;
                    is_installed.then_some(previous)
                })
                .is_some()
        }

        unsafe extern "C" fn redirect_native_fault(
            signal: libc::c_int,
            info: *mut libc::siginfo_t,
            context: *mut libc::c_void,
        ) {
            // @SAFETY With `SA_SIGINFO` the kernel passes a siginfo_t and a ucontext_t that stay valid until the handler returns
            let (code, addr) = unsafe { ((*info).si_code, (*info).si_addr().addr()) };
            let gregs = unsafe { &mut (*context.cast::<libc::ucontext_t>()).uc_mcontext.gregs };
            let ip = gregs[libc::REG_RIP as usize] as usize;
            if matches!(code, SEGV_MAPERR | SEGV_ACCERR)
                && let Some(epilogue) = claim_fault(ip, addr)
            {
                gregs[libc::REG_RAX as usize] = FAULT_EXIT_PC as libc::greg_t;
                gregs[libc::REG_RDX as usize] = ip as libc::greg_t;
                gregs[libc::REG_RIP as usize] = epilogue as libc::greg_t;
                return;
            }
            let previous = PREVIOUS_SEGV_ACTION
                .get()
                .and_then(Option::as_ref)
                .filter(|p| !matches!(p.sa_sigaction, libc::SIG_DFL | libc::SIG_IGN));
            match previous {
                // @SAFETY `signal` with `SIG_DFL` is async signal safe
                None => unsafe {
                    libc::signal(signal, libc::SIG_DFL);
                },
                Some(p) => {
                    // @SAFETY `sa_sigaction` holds the previous handler, which takes three arguments exactly when `SA_SIGINFO` is set
                    let handler = core::ptr::with_exposed_provenance::<()>(p.sa_sigaction);
                    if p.sa_flags & libc::SA_SIGINFO != 0 {
                        unsafe {
                            core::mem::transmute::<*const (), SignalAction>(handler)(
                                signal, info, context,
                            )
                        }
                    } else {
                        unsafe { core::mem::transmute::<*const (), SignalHandler>(handler)(signal) }
                    }
                }
            }
        }
    }

    #[cfg(test)]
    pub(super) fn query(addr: *const u8) -> super::Protection {
        use super::Protection;

        let addr = addr as usize;
        let maps = std::fs::read_to_string("/proc/self/maps").expect("read /proc/self/maps");
        for line in maps.lines() {
            let mut fields = line.split_whitespace();
            let (Some(range), Some(perms)) = (fields.next(), fields.next()) else {
                continue;
            };
            let Some((lo, hi)) = range.split_once('-') else {
                continue;
            };
            let lo = usize::from_str_radix(lo, 16).expect("maps start");
            let hi = usize::from_str_radix(hi, 16).expect("maps end");
            if (lo..hi).contains(&addr) {
                return match &perms[..3] {
                    "---" => Protection::NoAccess,
                    "r--" => Protection::ReadOnly,
                    "rw-" => Protection::ReadWrite,
                    other => panic!("unexpected Arena page permissions {other}"),
                };
            }
        }
        Protection::Unmapped
    }
}

#[cfg(test)]
impl<'a> GuestArena<'a> {
    pub(crate) fn from_slice(bytes: &'a [u8], header: &NakHeader) -> Self {
        let layout = SectionLayout::from_header(header).expect("valid test header");
        let heap_end = (layout.heap_offset as usize) + (layout.heap_size as usize);
        assert!(
            heap_end <= bytes.len(),
            "the test buffer must reach heap_end"
        );
        assert!(
            bytes
                .as_ptr()
                .addr()
                .is_multiple_of(align_of::<FrameContext>()),
            "the test buffer must be 64-byte aligned like a page-aligned Arena"
        );
        Self {
            base: NonNull::from(bytes).cast(),
            layout,
            _mem: PhantomData,
        }
    }
}

/// Page protection actually enforced by the OS MMU (Layer 2), queried only by tests.
#[cfg(test)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Protection {
    Unmapped,
    NoAccess,
    ReadOnly,
    ReadWrite,
}

#[cfg(test)]
mod tests {
    use core::mem::offset_of;
    use std::time::Instant;

    use super::interpreter::A0;
    use super::test_support::*;
    use super::*;
    use crate::layout::tests::{DeterministicAtlas, PRIMITIVE_CAPACITY};
    use crate::layout::{ClipRect, LayoutSolver};
    use crate::measure::measure;
    use nak_abi::{
        ARENA_CODE_OFFSET, FRAME_HOVER_IDS, FRAME_TYPED_BYTES, GpuPrimitive, LAYOUT_COL,
        NAK_SIGNED_HEADER_BYTES, PRIM_KIND_GLYPH_GRAY,
    };

    const MEASURED_SANDBOXES: u64 = 1_000;

    #[test]
    fn header_verifier_rejects_bad_signatures_unaligned_buffers_and_cap_bypasses() {
        let code = [0x13u8, 0, 0, 0, 0x67, 0x80, 0, 0]; // nop; ret
        let rodata = b"hello";
        let data = [1u8, 2, 3, 4];
        let payload = [&code[..], rodata, &data].concat();
        let base = test_header(8, 5, 4);
        let image = signed_image(base, &payload);

        // An odd buffer address must verify: `from_bytes` would panic on `align(32)`.
        let mut shifted = vec![0u8];
        shifted.extend_from_slice(&image);
        let verified = verify_nak(&shifted[1..]).expect("valid image at an odd address");
        assert_eq!(verified.layout, SectionLayout::from_header(&base).unwrap());
        assert_eq!(
            (verified.code, verified.rodata, verified.data),
            (&code[..], &rodata[..], &data[..])
        );

        let flipped = |offset: usize, mask: u8| {
            let mut img = image.clone();
            img[offset] ^= mask;
            img
        };
        let resigned = |mutate: fn(&mut NakHeader)| {
            let mut header = base;
            mutate(&mut header);
            signed_image(header, &payload)
        };
        let mut trailing = image.clone();
        trailing.push(0);
        resign(&mut trailing);

        let heap_size_byte1 = offset_of!(NakHeader, heap_size) + 1;
        let cases: [(&str, Vec<u8>, NakVerifyError); 11] = [
            (
                "truncated header",
                image[..HEADER_BYTES - 1].to_vec(),
                NakVerifyError::TooShort {
                    len: HEADER_BYTES - 1,
                },
            ),
            (
                "signature bit flip",
                flipped(NAK_SIGNED_HEADER_BYTES + 7, 0x01),
                NakVerifyError::BadSignature,
            ),
            // heap_size 0 -> 4096 still passes the caps, so only header coverage can reject it.
            (
                "unsigned heap_size flip",
                flipped(heap_size_byte1, 0x10),
                NakVerifyError::BadSignature,
            ),
            (
                ".data payload bit flip",
                flipped(image.len() - 1, 0x01),
                NakVerifyError::BadSignature,
            ),
            (
                "signed nonzero flags",
                resigned(|h| h.flags = 1),
                NakVerifyError::Header(HeaderError::UnsupportedFlags(1)),
            ),
            (
                "u32 wrap of code + rodata",
                resigned(|h| (h.code_size, h.rodata_size) = (0xFFFF_F000, 0x2000)),
                NakVerifyError::Header(HeaderError::CodeRodataTooLarge),
            ),
            (
                "misaligned entry",
                resigned(|h| h.entry_offset = 2),
                NakVerifyError::Header(HeaderError::InvalidEntryOffset(2)),
            ),
            (
                "entry == code_size",
                resigned(|h| h.entry_offset = 8),
                NakVerifyError::Header(HeaderError::InvalidEntryOffset(8)),
            ),
            (
                "heap not page multiple",
                resigned(|h| h.heap_size = 4097),
                NakVerifyError::Header(HeaderError::InvalidHeapSize(4097)),
            ),
            (
                "stack below 1 page",
                resigned(|h| h.stack_size = 0),
                NakVerifyError::Header(HeaderError::InvalidStackSize(0)),
            ),
            (
                "signed trailing byte",
                trailing,
                NakVerifyError::LengthMismatch {
                    expected: image.len() as u64,
                    actual: image.len() as u64 + 1,
                },
            ),
        ];
        for (name, bytes, expected) in cases {
            assert_eq!(verify_nak(&bytes).err(), Some(expected), "{name}");
        }
    }

    /// Layer 2: protection the OS MMU enforces at `arena_base + offset` (negative = Lower Guard).
    fn query_host_protection(sandbox: &MmuSandbox, offset: i64) -> Protection {
        os::query(sandbox.arena_base.as_ptr().wrapping_offset(offset as isize))
    }

    #[test]
    fn mmu_sandbox_isolates_sections_guards_and_commits_empty_optional_sections() {
        const NOP: [u8; 4] = [0x13, 0, 0, 0];

        // Zero-length .rodata / .data / .bss / heap must not reach `VirtualAlloc(.., 0, ..)`. Unix `mprotect` accepts a zero length, so only Windows proves the guard.
        let empty_image = signed_image(test_header(4, 0, 0), &NOP);
        let empty = MmuSandbox::new(&verify_nak(&empty_image).unwrap()).expect("empty sections");
        let e = empty.layout;
        assert_eq!(
            query_host_protection(&empty, e.rodata_offset as i64),
            Protection::NoAccess
        );
        assert_eq!(
            query_host_protection(&empty, e.heap_offset as i64),
            Protection::NoAccess
        );
        drop(empty);

        let mut header = test_header(4, 5, 4);
        header.bss_size = 4;
        header.heap_size = OS_PAGE_BYTES;
        let image = signed_image(header, &[&NOP[..], b"hello", &[1, 2, 3, 4]].concat());
        let mut mem = MmuSandbox::new(&verify_nak(&image).unwrap()).unwrap();
        let l = mem.layout;
        let frame_end = l.frame_arena_offset + l.frame_arena_size;

        assert_eq!(mem.load::<4>(l.rodata_offset), Ok(*b"hell"));
        assert_eq!(mem.load::<8>(l.data_offset), Ok([1, 2, 3, 4, 0, 0, 0, 0]));
        assert_eq!(
            mem.load::<4>(l.rodata_offset + OS_PAGE_BYTES - 4),
            Ok([0; 4])
        );
        assert_eq!(mem.store(l.data_offset + OS_PAGE_BYTES - 4, [0; 4]), Ok(()));

        let mav = |addr: u32, size: u32, is_write: bool| {
            Some(SandboxTrap::MemoryAccessViolation {
                addr,
                size,
                is_write,
            })
        };
        let rodata_tail = l.rodata_offset + OS_PAGE_BYTES - 2;
        let bss_tail = l.data_offset + OS_PAGE_BYTES - 2;
        let below_stack = l.stack_offset - 4;
        let straddle = frame_end - 2;
        let layer1 = [
            ("Null Page", mem.load::<4>(0).err(), mav(0, 4, false)),
            (
                ".text VMA",
                mem.load::<4>(ARENA_CODE_OFFSET).err(),
                mav(ARENA_CODE_OFFSET, 4, false),
            ),
            (
                ".rodata write",
                mem.store(l.rodata_offset, [0]).err(),
                mav(l.rodata_offset, 1, true),
            ),
            (
                ".rodata page end",
                mem.load::<4>(rodata_tail).err(),
                mav(rodata_tail, 4, false),
            ),
            (
                ".bss page end",
                mem.store(bss_tail, [0; 4]).err(),
                mav(bss_tail, 4, true),
            ),
            (
                "Stack Overflow",
                mem.store(below_stack, [0; 4]).err(),
                mav(below_stack, 4, true),
            ),
            (
                "Stack Underflow",
                mem.load::<4>(l.stack_top).err(),
                mav(l.stack_top, 4, false),
            ),
            (
                "Frame-to-Heap straddle",
                mem.store(straddle, [0; 4]).err(),
                mav(straddle, 4, true),
            ),
            (
                "u32 wrap",
                mem.load::<4>(u32::MAX - 1).err(),
                mav(u32::MAX - 1, 4, false),
            ),
        ];
        for (name, trap, expected) in layer1 {
            assert_eq!(trap, expected, "{name}");
        }

        use Protection::*;
        let page = OS_PAGE_BYTES as i64;
        let layer2 = [
            (-(GUARD_BYTES as i64), NoAccess, "Lower Guard start"),
            (-1, NoAccess, "Lower Guard end"),
            (0, NoAccess, "Null Page"),
            (ARENA_CODE_OFFSET as i64, NoAccess, ".text VMA"),
            (l.rodata_offset as i64, ReadOnly, ".rodata"),
            (l.data_offset as i64 - 1, NoAccess, "guard below .data"),
            (l.data_offset as i64, ReadWrite, ".data"),
            (l.stack_offset as i64 - 1, NoAccess, "guard below stack"),
            (l.stack_offset as i64, ReadWrite, "stack bottom"),
            (l.stack_top as i64, NoAccess, "guard above stack"),
            (l.frame_arena_offset as i64, ReadWrite, "frame arena"),
            (frame_end as i64, NoAccess, "guard above frame arena"),
            (l.heap_offset as i64, ReadWrite, "heap"),
            (l.heap_offset as i64 + page, NoAccess, "above heap"),
            (ARENA_BYTES as i64 - 1, NoAccess, "Arena end"),
            (ARENA_BYTES as i64, NoAccess, "Upper Guard start"),
            (
                (ARENA_BYTES + GUARD_BYTES) as i64 - 1,
                NoAccess,
                "Upper Guard end",
            ),
        ];
        for (offset, expected, name) in layer2 {
            assert_eq!(
                query_host_protection(&mem, offset),
                expected,
                "{name} at {offset:#x}"
            );
        }
    }

    #[test]
    fn end_to_end_guest_render_writes_ui_elements_and_terminates_infinite_loops_on_fuel() {
        let text = b"hello";
        let template_words = (2 * size_of::<UiElement>() / 4) as u32;
        let program_words = 14u32;
        let header = test_header(program_words * 4, text.len() as u32, template_words * 4);
        let l = SectionLayout::from_header(&header).unwrap();

        let templates = [
            UiElement {
                parent_idx: u32::MAX,
                layout_flags: LAYOUT_COL,
                bg_color: 0x1111_1BFF,
                ..Default::default()
            },
            UiElement {
                parent_idx: 0,
                text_offset: l.rodata_offset,
                text_len: text.len() as u32,
                font_size: 10,
                text_color: 0xFFFF_FFFF,
                ..Default::default()
            },
        ];
        let child_bg_color = (FRAME_ELEMENTS_OFFSET as usize
            + size_of::<UiElement>()
            + offset_of!(UiElement, bg_color)) as i32;
        // Copies both templates from `.data` into the element array and stores the `heap_offset` read from `a0` into the child's `bg_color`.
        let program = [
            i(LW, T0, A0, offset_of!(FrameContext, heap_offset) as i32),
            u(LUI, T1, l.data_offset >> 12),
            i(ADDI, T2, A0, FRAME_ELEMENTS_OFFSET as i32),
            i(ADDI, T3, ZERO, template_words as i32),
            i(LW, T4, T1, 0),
            s(SW, T2, T4, 0),
            i(ADDI, T1, T1, 4),
            i(ADDI, T2, T2, 4),
            i(ADDI, T3, T3, -1),
            b(BNE, T3, ZERO, -20),
            s(SW, A0, T0, child_bg_color),
            i(ADDI, T1, ZERO, 2),
            s(SW, A0, T1, offset_of!(FrameContext, element_count) as i32),
            ret(),
        ];
        assert_eq!(program.len() as u32, program_words);
        let code: Vec<u8> = program.iter().flat_map(|w| w.to_le_bytes()).collect();
        let payload = [&code[..], text, bytemuck::bytes_of(&templates)].concat();
        let image = signed_image(header, &payload);
        let mut instance = NakInstance::new(&verify_nak(&image).unwrap()).unwrap();

        let stale: FrameContext = bytemuck::cast([u8::MAX; size_of::<FrameContext>()]);
        assert_eq!(
            instance.run_render(stale).map(|fuel| fuel.instructions),
            Ok(4 + 6 * template_words + 4)
        );

        let arena = instance.view();
        assert_eq!(
            arena.read_frame_context(),
            FrameContext {
                viewport_w: u16::MAX,
                viewport_h: u16::MAX,
                mouse_x: -1,
                mouse_y: -1,
                hot_id: u64::MAX,
                clicked_id: u64::MAX,
                timestamp_us: u64::MAX,
                scroll_y: -1,
                input_flags: u32::MAX,
                buttons: u32::MAX,
                typed_len: u32::MAX,
                hover_ids: [u64::MAX; FRAME_HOVER_IDS],
                focused_field: u64::MAX,
                typed: [u8::MAX; FRAME_TYPED_BYTES],
                frame_arena_offset: l.frame_arena_offset,
                frame_arena_size: l.frame_arena_size,
                heap_offset: l.heap_offset,
                heap_size: l.heap_size,
                element_count: 2,
                ..FrameContext::default()
            },
            "the inputs pass, the Host's layout replaces the section fields, and every output and reserved field reaches the guest as 0"
        );
        let mut solver = LayoutSolver::new();
        solver.capture_and_validate_pass0(&arena).unwrap();
        assert_eq!(solver.elements()[0], templates[0]);
        assert_eq!(
            solver.elements()[1],
            UiElement {
                bg_color: l.heap_offset,
                ..templates[1]
            },
            "the guest must see the Host's heap_offset, never the caller's"
        );
        assert_eq!(
            arena.slice(l.rodata_offset, text.len() as u32, 0),
            Some(&text[..])
        );

        let atlas = DeterministicAtlas;
        let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        let solved = solver.solve(
            ClipRect::from_viewport(0, 0, 800, 600),
            0,
            0,
            0,
            0,
            None,
            None,
            &atlas,
            &mut prims,
        );
        // The page-aligned `heap_offset` has alpha 0, so the child paints glyphs and no box.
        assert_eq!(solved.emitted_primitives, 1 + text.len());
        assert_eq!(prims[0].size, [800.0, 600.0]);
        assert!(
            prims[1..solved.emitted_primitives]
                .iter()
                .all(|p| p.kind_and_offset >> 24 == PRIM_KIND_GLYPH_GRAY)
        );

        let hang = signed_image(test_header(4, 0, 0), &j(ZERO, 0).to_le_bytes());
        let mut instance = NakInstance::new(&verify_nak(&hang).unwrap()).unwrap();
        let fault = Err(GuestFault {
            pc: ARENA_CODE_OFFSET,
            trap: SandboxTrap::OutOfFuel {
                instruction_limit: MAX_FIRST_FRAME_INSTRUCTIONS,
            },
        });
        let started = Instant::now();
        assert_eq!(instance.run_render(FrameContext::default()), fault);
        let first_call = started.elapsed();
        let started = Instant::now();
        assert_eq!(instance.run_render(FrameContext::default()), fault);
        let second_call = started.elapsed();
        assert!(
            second_call < first_call / 10,
            "a sticky fault must return without running the guest again ({second_call:?} vs {first_call:?})"
        );
        println!("OutOfFuel after {MAX_FIRST_FRAME_INSTRUCTIONS} instructions in {first_call:?}");
    }

    #[test]
    #[ignore]
    fn measure_sandbox_creation() {
        let code = [0x13u8, 0, 0, 0, 0x67, 0x80, 0, 0];
        let bytes = signed_image(
            test_header(8, 5, 4),
            &[&code[..], b"hello", &[1, 2, 3, 4]].concat(),
        );
        let image = verify_nak(&bytes).unwrap();
        measure("MmuSandbox::new and drop", "creation", || {
            for _ in 0..MEASURED_SANDBOXES {
                drop(MmuSandbox::new(&image).unwrap());
            }
            MEASURED_SANDBOXES
        });
    }
}
