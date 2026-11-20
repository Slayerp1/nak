//! Trust boundary around an untrusted `.nak` guest.
//! Verifies the Ed25519 signature and `JALR` jump table before loading, reserves an isolated virtual address space with
//! lower and upper guard pages, runs each call on the JIT where the host has it and on the interpreter otherwise under one
//! exact instruction limit, and installs the fault handler that turns a fault in native code into an exit.
//! Guest output reaches the Host only as copies that `copy_from_guest` makes for `GuestArena`.

use core::fmt;
use core::hint::cold_path;
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicBool, Ordering};
use std::io;
use std::path::PathBuf;
use std::sync::OnceLock;

use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256};

use interpreter::Cpu;
use nak_abi::{
    EnvelopeError, FRAME_ELEMENTS_OFFSET, FrameContext, MAX_DESCRIPTION_SIZE, MAX_EXT_WORDS,
    MAX_TITLE_SIZE, NakEnvelope, OS_PAGE_SIZE, PAYLOAD_HASH_SIZE, SIG_DOMAIN, SIGNED_HEADER_SIZE,
    SIGNED_PREFIX_SIZE, SectionLayout, TEXT_INPUT_HEADER_SIZE, TLV_HEADER_SIZE, UiElement,
    parse_nak_envelope,
};

mod interpreter;
#[cfg(target_arch = "x86_64")]
mod jit;
#[cfg(test)]
pub(crate) mod test_support;

/// Size of each of the Lower and Upper Guard Pages around the 4 GB Arena.
// @SECURITY Covers the full signed 12-bit `rv32im` load/store immediate (`-2048 ..= +2047`), so the
// JIT emits `base + imm` without bounds checks and still lands inside the reservation.
const GUARD_BYTES: usize = 64 * 1024;
const ARENA_BYTES: usize = 1 << 32;
const TOTAL_RESERVE_BYTES: usize = ARENA_BYTES + 2 * GUARD_BYTES;
const _: () = assert!(usize::BITS == 64, "the 4 GB Arena requires a 64-bit host");
const SIGNED_MESSAGE_STACK_SIZE: usize = 1024;
/// The shortest copy that `copy_from_guest` hands to the AVX loads where the CPU has them.
#[cfg(all(target_arch = "x86_64", not(miri)))]
const WIDE_COPY_MIN_BYTES: usize = 4096;
const _: () = assert!(
    SIGNED_PREFIX_SIZE + 2 * TLV_HEADER_SIZE + MAX_TITLE_SIZE + MAX_DESCRIPTION_SIZE
        <= SIGNED_MESSAGE_STACK_SIZE,
    "the signed message of an app with the longest title and description fits the stack buffer"
);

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
    Envelope(EnvelopeError),
    InvalidPubkey,
    BadSignature,
}

/// A `.nak` image whose envelope, header caps, TLV records and Ed25519 signature were verified.
// @SECURITY The field is private, so `verify_nak` is the only constructor of this type.
pub struct VerifiedNak<'a> {
    envelope: NakEnvelope<'a>,
}

/// Parses and verifies an untrusted `.nak` image straight from a network buffer of any alignment.
pub fn verify_nak(bytes: &[u8]) -> Result<VerifiedNak<'_>, NakVerifyError> {
    let envelope = parse_nak_envelope(bytes).map_err(NakVerifyError::Envelope)?;
    let key = VerifyingKey::from_bytes(&envelope.header.pubkey)
        .map_err(|_| NakVerifyError::InvalidPubkey)?;
    let signature = Signature::from_bytes(&envelope.header.signature);
    // @PERF The message of an app with the longest title and description fits the stack, so a load allocates nothing for it
    let mut on_stack = [0; SIGNED_MESSAGE_STACK_SIZE];
    let mut on_heap = Vec::new();
    let message_len = SIGNED_PREFIX_SIZE + envelope.trailing_tlv.len();
    let message = match on_stack.get_mut(..message_len) {
        Some(message) => message,
        None => {
            cold_path();
            on_heap.resize(message_len, 0);
            &mut on_heap[..]
        }
    };
    let (domain, rest) = message.split_at_mut(SIG_DOMAIN.len());
    let (signed_header, rest) = rest.split_at_mut(SIGNED_HEADER_SIZE);
    let (payload_hash, trailing_tlv) = rest.split_at_mut(PAYLOAD_HASH_SIZE);
    domain.copy_from_slice(SIG_DOMAIN);
    signed_header.copy_from_slice(&bytes[..SIGNED_HEADER_SIZE]);
    payload_hash.copy_from_slice(&Sha256::digest(envelope.payload));
    trailing_tlv.copy_from_slice(envelope.trailing_tlv);
    // @SECURITY `verify_strict` rejects small-order public keys (weak keys) and small-order `R`,
    // closing the forgery paths that plain `verify` leaves open.
    key.verify_strict(message, &signature)
        .map_err(|_| NakVerifyError::BadSignature)?;
    Ok(VerifiedNak { envelope })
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
#[rustfmt::skip]
pub struct NakInstance {
    cpu           : Cpu,
    mem           : MmuSandbox,
    #[cfg(target_arch = "x86_64")]
    native        : Option<jit::NativeCode>,
    is_jit_chosen : bool,
    fault         : Option<GuestFault>,
    has_rendered  : bool,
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
        let bytes_address = address + TEXT_INPUT_HEADER_SIZE as u32;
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
            hover_id: ctx.hover_id,
            clicked_id: ctx.clicked_id,
            timestamp_us: ctx.timestamp_us,
            scroll_y: ctx.scroll_y,
            input_flags: ctx.input_flags,
            buttons: ctx.buttons,
            typed_len: ctx.typed_len,
            hover_ids: ctx.hover_ids,
            focused_id: ctx.focused_id,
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
            layout: image.envelope.layout,
        };
        let l = image.envelope.layout;
        // @SAFETY Every range comes from a validated `SectionLayout` with page aligned offsets, whose sections below the
        // stack end under `2^27` and whose stack fills `[stack_offset .. STACK_TOP)`, so each range is page aligned and
        // inside the 4 GB Arena of `TOTAL_RESERVE_BYTES`.
        unsafe {
            sandbox.commit_section(
                l.rodata_offset,
                l.rodata_size.next_multiple_of(OS_PAGE_SIZE),
                image.envelope.rodata,
                true,
            )?;
            sandbox.commit_section(
                l.data_offset,
                l.data_bss_size.next_multiple_of(OS_PAGE_SIZE),
                image.envelope.data,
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
        let data_bss_pages = l.data_bss_size.next_multiple_of(OS_PAGE_SIZE);
        let rodata_pages = l.rodata_size.next_multiple_of(OS_PAGE_SIZE);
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
        // @SAFETY `addr` lies inside a committed section below `STACK_TOP`, so the pointer stays inside the reservation
        // of `TOTAL_RESERVE_BYTES`.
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

/// Copies guest bytes into Host memory, each range checked against the `SectionLayout` first, and hands out no
/// reference into guest memory.
pub struct GuestArena<'a> {
    base: NonNull<u8>,
    layout: SectionLayout,
    _mem: PhantomData<&'a [u8]>,
}

impl<'a> GuestArena<'a> {
    pub fn read_frame_context(&self) -> FrameContext {
        let mut ctx = MaybeUninit::<FrameContext>::uninit();
        // @SAFETY The Frame Arena is committed and starts with the `FRAME_CONTEXT_SIZE` bytes of the FrameContext, and
        // any bytes make a valid `FrameContext`.
        unsafe {
            copy_from_guest(
                ctx.as_mut_ptr().cast(),
                self.locate(self.layout.frame_arena_offset),
                size_of::<FrameContext>(),
            );
            ctx.assume_init()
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
        let first = self.locate(self.layout.frame_arena_offset + FRAME_ELEMENTS_OFFSET);
        // @SECURITY One copy of the elements, so a guest sharing the Output Region cannot change `parent_idx` or
        // `text_len` between Pass 0 and Pass 4.
        // @SAFETY `frame_fits` proved every element lies inside the committed Frame Arena, `out` has room for `count`
        // elements, and any bytes make a valid `UiElement`.
        unsafe {
            let len = count as usize * size_of::<UiElement>();
            copy_from_guest(out.as_mut_ptr().cast(), first, len);
            out.set_len(count as usize);
        }
        true
    }

    /// Replaces `out` with the `count` words at `offset` in a readable section, and leaves it empty and returns
    /// `false` when the table is unaligned, longer than `MAX_EXT_WORDS` or outside the readable sections.
    pub fn read_ext_words(
        &self,
        offset: u32,
        count: u32,
        frame_bytes_used: u32,
        out: &mut Vec<u32>,
    ) -> bool {
        out.clear();
        let len = count.saturating_mul(size_of::<u32>() as u32);
        let src = ((offset & 3) == 0 && count <= MAX_EXT_WORDS)
            .then(|| self.find_readable(offset, len, frame_bytes_used))
            .flatten();
        let Some(src) = src else {
            cold_path();
            return false;
        };
        out.reserve(count as usize);
        // @SAFETY `find_readable` proved the `len` bytes lie inside one committed section, `out` has room for `count`
        // words, and any bytes make a valid `u32`.
        unsafe {
            copy_from_guest(out.as_mut_ptr().cast(), src, len as usize);
            out.set_len(count as usize);
        }
        true
    }

    /// Appends the `len` bytes at `offset` to `out`. The readable sections are `.rodata`, `.data + .bss`, the last
    /// `frame_bytes_used` bytes of the Frame Arena, and the heap.
    #[inline(always)]
    pub fn append_slice(
        &self,
        offset: u32,
        len: u32,
        frame_bytes_used: u32,
        max_out: usize,
        out: &mut Vec<u8>,
    ) -> Result<(), AppendError> {
        let Some(src) = self.find_readable(offset, len, frame_bytes_used) else {
            cold_path();
            return Err(AppendError::InvalidRange);
        };
        append_from_guest(src, len as usize, max_out, out)
    }

    /// Appends the text of the text input at `offset` to `out`. Its buffer holds a `u32` length and then `capacity`
    /// bytes in `.data + .bss` or the heap, the sections that outlive the frame.
    // @SECURITY The length is read once, so a guest sharing the buffer cannot change it between the check against the
    // capacity and the copy.
    pub fn append_text_input(
        &self,
        offset: u32,
        capacity: u32,
        max_out: usize,
        out: &mut Vec<u8>,
    ) -> Result<(), AppendError> {
        let field = capacity
            .checked_add(TEXT_INPUT_HEADER_SIZE as u32)
            .filter(|_| (offset & 3) == 0 && capacity > 0)
            .and_then(|field_bytes| self.find_persistent(offset, field_bytes));
        let Some(field) = field else {
            cold_path();
            return Err(AppendError::InvalidRange);
        };
        let mut header = [0; TEXT_INPUT_HEADER_SIZE];
        // @SAFETY `find_persistent` proved the header and the `capacity` bytes after it lie inside one committed section
        unsafe { copy_from_guest(header.as_mut_ptr(), field, TEXT_INPUT_HEADER_SIZE) };
        let len = u32::from_le_bytes(header);
        if len > capacity {
            cold_path();
            return Err(AppendError::InvalidRange);
        }
        append_from_guest(
            field.wrapping_add(TEXT_INPUT_HEADER_SIZE),
            len as usize,
            max_out,
            out,
        )
    }

    fn frame_fits(&self, count: u32, frame_bytes_used: u32) -> bool {
        let used = (FRAME_ELEMENTS_OFFSET as u64)
            + (count as u64) * (size_of::<UiElement>() as u64)
            + (frame_bytes_used as u64);
        used <= self.layout.frame_arena_size as u64
    }

    #[inline(always)]
    fn find_readable(&self, offset: u32, len: u32, frame_bytes_used: u32) -> Option<*const u8> {
        let l = &self.layout;
        let tail = frame_bytes_used.min(l.frame_arena_size);
        let tail_offset = l.frame_arena_offset + l.frame_arena_size - tail;
        // @SECURITY The Call Stack is excluded. Its bytes are dead once `render()` returns, so a read there could only
        // reach stale or attacker-recycled memory.
        let is_readable = is_inside(offset, len, l.rodata_offset, l.rodata_size)
            || is_inside(offset, len, l.data_offset, l.data_bss_size)
            || is_inside(offset, len, tail_offset, tail)
            || is_inside(offset, len, l.heap_offset, l.heap_size);
        is_readable.then(|| self.locate(offset))
    }

    fn find_persistent(&self, offset: u32, len: u32) -> Option<*const u8> {
        let l = &self.layout;
        let is_persistent = is_inside(offset, len, l.data_offset, l.data_bss_size)
            || is_inside(offset, len, l.heap_offset, l.heap_size);
        is_persistent.then(|| self.locate(offset))
    }

    fn locate(&self, offset: u32) -> *const u8 {
        self.base.as_ptr().wrapping_add(offset as usize)
    }
}

/// Why `GuestArena::append_slice` or `GuestArena::append_text_input` copied nothing.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AppendError {
    /// The bytes lie outside the sections the call reads, or the length of a text input passes its capacity.
    InvalidRange,
    /// The copy would take the output past its `max_out` bytes.
    OutputFull,
}

/// Appends the `len` guest bytes at `src` to `out` unless that takes `out` past `max_out` bytes.
#[inline(always)]
fn append_from_guest(
    src: *const u8,
    len: usize,
    max_out: usize,
    out: &mut Vec<u8>,
) -> Result<(), AppendError> {
    if out.len() + len > max_out {
        cold_path();
        return Err(AppendError::OutputFull);
    }
    out.reserve(len);
    // @SAFETY The caller proved the `len` bytes at `src` lie inside one committed section, and `out` has room for them
    unsafe {
        copy_from_guest(out.as_mut_ptr().add(out.len()), src, len);
        out.set_len(out.len() + len);
    }
    Ok(())
}

#[inline(always)]
fn is_inside(addr: u32, size: u32, section_offset: u32, section_len: u32) -> bool {
    // @SECURITY `u64` math, so `0xFFFF_FFFE + 4` cannot wrap back into a valid section.
    let start = addr as u64;
    let end = start + size as u64;
    start >= section_offset as u64 && end <= (section_offset as u64) + (section_len as u64)
}

/// Copies the `len` guest bytes at `src` to `dst` through loads the compiler can neither merge nor elide, and forms no
/// reference to guest memory.
///
/// # Safety
///
/// `src .. src + len` is committed and readable, and `dst .. dst + len` is writable Host memory apart from it.
// @PERF Two overlapping moves under 64 bytes, four 16 byte loads in one `asm!` per 64 bytes and the AVX blocks from
// 4 KB took Pass 0 of the dashboard 47 % down from one volatile read per element and a `memcpy` per text. `rep movsb`
// was 7 % slower, and the 128-bit blocks lost to the AVX of the Windows `memcpy` on a buffer that fits the L2 cache.
#[cfg(all(any(target_arch = "x86_64", target_arch = "aarch64"), not(miri)))]
#[inline(always)]
unsafe fn copy_from_guest(dst: *mut u8, src: *const u8, len: usize) {
    use guest_loads::{Chunk16, load1, load2, load4, load8, load16, load64};

    // @SAFETY Every load and store below stays inside `[0 .. len)` of its buffer, which the caller proved valid.
    unsafe {
        let store16 =
            |at: usize, chunk: Chunk16| dst.add(at).cast::<Chunk16>().write_unaligned(chunk);
        let copy64 = |at: usize| {
            let [a, b, c, d] = load64(src.add(at));
            store16(at, a);
            store16(at + 16, b);
            store16(at + 32, c);
            store16(at + 48, d);
        };
        // @PERF The short lengths come first. On the dashboard 78 % of the texts are under 16 bytes and 60 % are 4 to 7,
        // which reach their loads after three tests.
        if len < 16 {
            if len >= 4 {
                if len >= 8 {
                    let (a, b) = (load8(src), load8(src.add(len - 8)));
                    dst.cast::<u64>().write_unaligned(a);
                    dst.add(len - 8).cast::<u64>().write_unaligned(b);
                } else {
                    let (a, b) = (load4(src), load4(src.add(len - 4)));
                    dst.cast::<u32>().write_unaligned(a);
                    dst.add(len - 4).cast::<u32>().write_unaligned(b);
                }
            } else if len >= 2 {
                let (a, b) = (load2(src), load2(src.add(len - 2)));
                dst.cast::<u16>().write_unaligned(a);
                dst.add(len - 2).cast::<u16>().write_unaligned(b);
            } else if len == 1 {
                dst.write(load1(src));
            }
        } else if len < 64 {
            if len > 32 {
                let (a, b) = (load16(src), load16(src.add(16)));
                let (c, d) = (load16(src.add(len - 32)), load16(src.add(len - 16)));
                store16(0, a);
                store16(16, b);
                store16(len - 32, c);
                store16(len - 16, d);
            } else {
                let (a, b) = (load16(src), load16(src.add(len - 16)));
                store16(0, a);
                store16(len - 16, b);
            }
        } else {
            #[cfg(target_arch = "x86_64")]
            if len >= WIDE_COPY_MIN_BYTES && guest_loads::has_wide_loads() {
                guest_loads::copy_wide_blocks(dst, src, len);
                return;
            }
            let last = len - 64;
            let mut at = 0;
            while at < last {
                copy64(at);
                at += 64;
            }
            copy64(last);
        }
    }
}

/// Copies the `len` guest bytes at `src` to `dst` one volatile read at a time, on hosts without the loads in `asm!`
/// and under Miri.
///
/// # Safety
///
/// `src .. src + len` is committed and readable, and `dst .. dst + len` is writable Host memory apart from it.
#[cfg(any(miri, not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
#[inline(always)]
unsafe fn copy_from_guest(dst: *mut u8, src: *const u8, len: usize) {
    for at in 0..len {
        // @SAFETY `at < len`, so both bytes lie inside the ranges the caller proved valid
        unsafe { dst.add(at).write(src.add(at).read_volatile()) };
    }
}

/// The loads of `copy_from_guest` in `asm!`, so LLVM sees no read of guest memory it could widen, repeat or drop.
/// Each one reads the bytes at `p` that its name counts, and its caller proves them readable.
#[cfg(all(target_arch = "x86_64", not(miri)))]
mod guest_loads {
    use core::arch::asm;
    use core::arch::x86_64::{__m128i, __m256i, __m512i};

    pub(super) type Chunk16 = __m128i;

    /// Whether the CPU has the AVX loads of `copy_wide_blocks`. The detection runs once and is read from a cache after.
    #[inline(always)]
    pub(super) fn has_wide_loads() -> bool {
        is_x86_feature_detected!("avx")
    }

    /// Copies `len` bytes, at least 256, with AVX-512 on a CPU that keeps its clock under it and with AVX on any other.
    ///
    /// # Safety
    ///
    /// As `copy_from_guest`, on a CPU where `has_wide_loads` holds.
    pub(super) unsafe fn copy_wide_blocks(dst: *mut u8, src: *const u8, len: usize) {
        // @SAFETY The caller proved both ranges valid and the CPU has AVX, and AVX-512 is used only where it is detected
        unsafe {
            if has_full_clock_avx512() {
                copy_blocks_avx512(dst, src, len);
            } else {
                copy_blocks_avx(dst, src, len);
            }
        }
    }

    /// Whether the CPU has AVX-512F with BF16 and VBMI2, a Zen 4, a Sapphire Rapids or a later core.
    // @PERF The Intel cores from Skylake-SP to Rocket Lake lower their clock for milliseconds after 512-bit
    // instructions. Cooper Lake has BF16 without VBMI2, and Ice Lake, Tiger Lake and Rocket Lake have VBMI2 without
    // BF16, so the pair leaves all of them on AVX. The std detection reads `cpuid` once and caches the flags.
    #[inline(always)]
    fn has_full_clock_avx512() -> bool {
        is_x86_feature_detected!("avx512f")
            && is_x86_feature_detected!("avx512bf16")
            && is_x86_feature_detected!("avx512vbmi2")
    }

    /// Copies `len` bytes, at least 128, in blocks of 128 with the last block overlapping.
    ///
    /// # Safety
    ///
    /// As `copy_from_guest`, on a CPU with AVX.
    #[target_feature(enable = "avx")]
    pub(super) unsafe fn copy_blocks_avx(dst: *mut u8, src: *const u8, len: usize) {
        unsafe {
            let copy128 = |at: usize| {
                let (a, b, c, d): (__m256i, __m256i, __m256i, __m256i);
                asm!(
                    "vmovdqu {a}, ymmword ptr [{p}]",
                    "vmovdqu {b}, ymmword ptr [{p} + 32]",
                    "vmovdqu {c}, ymmword ptr [{p} + 64]",
                    "vmovdqu {d}, ymmword ptr [{p} + 96]",
                    p = in(reg) src.add(at),
                    a = out(ymm_reg) a,
                    b = out(ymm_reg) b,
                    c = out(ymm_reg) c,
                    d = out(ymm_reg) d,
                    options(nostack, readonly, preserves_flags),
                );
                let out = dst.add(at).cast::<__m256i>();
                out.write_unaligned(a);
                out.add(1).write_unaligned(b);
                out.add(2).write_unaligned(c);
                out.add(3).write_unaligned(d);
            };
            let last = len - 128;
            let mut at = 0;
            while at < last {
                copy128(at);
                at += 128;
            }
            copy128(last);
        }
    }

    /// Copies `len` bytes, at least 256, in blocks of 256 with the last block overlapping.
    ///
    /// # Safety
    ///
    /// As `copy_from_guest`, on a CPU with AVX-512F.
    #[target_feature(enable = "avx512f")]
    pub(super) unsafe fn copy_blocks_avx512(dst: *mut u8, src: *const u8, len: usize) {
        unsafe {
            let copy256 = |at: usize| {
                let (a, b, c, d): (__m512i, __m512i, __m512i, __m512i);
                asm!(
                    "vmovdqu64 {a}, zmmword ptr [{p}]",
                    "vmovdqu64 {b}, zmmword ptr [{p} + 64]",
                    "vmovdqu64 {c}, zmmword ptr [{p} + 128]",
                    "vmovdqu64 {d}, zmmword ptr [{p} + 192]",
                    p = in(reg) src.add(at),
                    a = out(zmm_reg) a,
                    b = out(zmm_reg) b,
                    c = out(zmm_reg) c,
                    d = out(zmm_reg) d,
                    options(nostack, readonly, preserves_flags),
                );
                let out = dst.add(at).cast::<__m512i>();
                out.write_unaligned(a);
                out.add(1).write_unaligned(b);
                out.add(2).write_unaligned(c);
                out.add(3).write_unaligned(d);
            };
            let last = len - 256;
            let mut at = 0;
            while at < last {
                copy256(at);
                at += 256;
            }
            copy256(last);
        }
    }

    #[inline(always)]
    pub(super) unsafe fn load64(p: *const u8) -> [Chunk16; 4] {
        let (a, b, c, d);
        unsafe {
            asm!(
                "movdqu {a}, xmmword ptr [{p}]",
                "movdqu {b}, xmmword ptr [{p} + 16]",
                "movdqu {c}, xmmword ptr [{p} + 32]",
                "movdqu {d}, xmmword ptr [{p} + 48]",
                p = in(reg) p,
                a = out(xmm_reg) a,
                b = out(xmm_reg) b,
                c = out(xmm_reg) c,
                d = out(xmm_reg) d,
                options(nostack, readonly, preserves_flags),
            );
        }
        [a, b, c, d]
    }

    #[inline(always)]
    pub(super) unsafe fn load16(p: *const u8) -> Chunk16 {
        let v;
        unsafe {
            asm!("movdqu {v}, xmmword ptr [{p}]", p = in(reg) p, v = out(xmm_reg) v,
                options(nostack, readonly, preserves_flags));
        }
        v
    }

    #[inline(always)]
    pub(super) unsafe fn load8(p: *const u8) -> u64 {
        let v;
        unsafe {
            asm!("mov {v}, qword ptr [{p}]", p = in(reg) p, v = out(reg) v,
                options(nostack, readonly, preserves_flags));
        }
        v
    }

    #[inline(always)]
    pub(super) unsafe fn load4(p: *const u8) -> u32 {
        let v;
        unsafe {
            asm!("mov {v:e}, dword ptr [{p}]", p = in(reg) p, v = out(reg) v,
                options(nostack, readonly, preserves_flags));
        }
        v
    }

    #[inline(always)]
    pub(super) unsafe fn load2(p: *const u8) -> u16 {
        let v: u32;
        unsafe {
            asm!("movzx {v:e}, word ptr [{p}]", p = in(reg) p, v = out(reg) v,
                options(nostack, readonly, preserves_flags));
        }
        v as u16
    }

    #[inline(always)]
    pub(super) unsafe fn load1(p: *const u8) -> u8 {
        let v: u32;
        unsafe {
            asm!("movzx {v:e}, byte ptr [{p}]", p = in(reg) p, v = out(reg) v,
                options(nostack, readonly, preserves_flags));
        }
        v as u8
    }
}

/// The loads of `copy_from_guest` in `asm!` over NEON registers, so LLVM sees no read of guest memory it could widen,
/// repeat or drop.
/// Each one reads the bytes at `p` that its name counts, and its caller proves them readable.
#[cfg(all(target_arch = "aarch64", not(miri)))]
mod guest_loads {
    use core::arch::aarch64::uint8x16_t;
    use core::arch::asm;

    pub(super) type Chunk16 = uint8x16_t;

    #[inline(always)]
    pub(super) unsafe fn load64(p: *const u8) -> [Chunk16; 4] {
        let (a, b, c, d);
        unsafe {
            asm!(
                "ldp {a:q}, {b:q}, [{p}]",
                "ldp {c:q}, {d:q}, [{p}, #32]",
                p = in(reg) p,
                a = out(vreg) a,
                b = out(vreg) b,
                c = out(vreg) c,
                d = out(vreg) d,
                options(nostack, readonly, preserves_flags),
            );
        }
        [a, b, c, d]
    }

    #[inline(always)]
    pub(super) unsafe fn load16(p: *const u8) -> Chunk16 {
        let v;
        unsafe {
            asm!("ldr {v:q}, [{p}]", p = in(reg) p, v = out(vreg) v,
                options(nostack, readonly, preserves_flags));
        }
        v
    }

    #[inline(always)]
    pub(super) unsafe fn load8(p: *const u8) -> u64 {
        let v;
        unsafe {
            asm!("ldr {v}, [{p}]", p = in(reg) p, v = out(reg) v,
                options(nostack, readonly, preserves_flags));
        }
        v
    }

    #[inline(always)]
    pub(super) unsafe fn load4(p: *const u8) -> u32 {
        let v: u32;
        unsafe {
            asm!("ldr {v:w}, [{p}]", p = in(reg) p, v = out(reg) v,
                options(nostack, readonly, preserves_flags));
        }
        v
    }

    #[inline(always)]
    pub(super) unsafe fn load2(p: *const u8) -> u16 {
        let v: u32;
        unsafe {
            asm!("ldrh {v:w}, [{p}]", p = in(reg) p, v = out(reg) v,
                options(nostack, readonly, preserves_flags));
        }
        v as u16
    }

    #[inline(always)]
    pub(super) unsafe fn load1(p: *const u8) -> u8 {
        let v: u32;
        unsafe {
            asm!("ldrb {v:w}, [{p}]", p = in(reg) p, v = out(reg) v,
                options(nostack, readonly, preserves_flags));
        }
        v as u8
    }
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
    pub(crate) fn from_slice(bytes: &'a [u8], header: &nak_abi::NakHeader) -> Self {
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

    /// The bytes `append_slice` copies, read in place for a test that compares guest memory.
    pub(crate) fn slice(&self, offset: u32, len: u32, frame_bytes_used: u32) -> Option<&'a [u8]> {
        let src = self.find_readable(offset, len, frame_bytes_used)?;
        // @SAFETY The range lies inside one committed section and the borrow keeps the guest from running while the slice lives
        Some(unsafe { core::slice::from_raw_parts(src, len as usize) })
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

    use super::test_support::*;
    use super::*;
    use crate::layout::tests::{DeterministicAtlas, PRIMITIVE_CAPACITY};
    use crate::layout::{ClipRect, LayoutSolver};
    use crate::measure::measure;
    use nak_abi::{
        ARENA_CODE_OFFSET, FRAME_HOVER_IDS, FRAME_TYPED_SIZE, GpuPrimitive, LAYOUT_COL,
        PRIM_KIND_GLYPH_GRAY,
    };

    const MEASURED_SANDBOXES: u64 = 1_000;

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
        header.heap_size = OS_PAGE_SIZE;
        let image = signed_image(header, &[&NOP[..], b"hello", &[1, 2, 3, 4]].concat());
        let mut mem = MmuSandbox::new(&verify_nak(&image).unwrap()).unwrap();
        let l = mem.layout;
        let frame_end = l.frame_arena_offset + l.frame_arena_size;

        assert_eq!(mem.load::<4>(l.rodata_offset), Ok(*b"hell"));
        assert_eq!(mem.load::<8>(l.data_offset), Ok([1, 2, 3, 4, 0, 0, 0, 0]));
        assert_eq!(
            mem.load::<4>(l.rodata_offset + OS_PAGE_SIZE - 4),
            Ok([0; 4])
        );
        assert_eq!(mem.store(l.data_offset + OS_PAGE_SIZE - 4, [0; 4]), Ok(()));

        let mav = |addr: u32, size: u32, is_write: bool| {
            Some(SandboxTrap::MemoryAccessViolation {
                addr,
                size,
                is_write,
            })
        };
        let rodata_tail = l.rodata_offset + OS_PAGE_SIZE - 2;
        let bss_tail = l.data_offset + OS_PAGE_SIZE - 2;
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
        let page = OS_PAGE_SIZE as i64;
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
    fn end_to_end_guest_render_writes_ui_elements() {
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
                hover_id: u64::MAX,
                clicked_id: u64::MAX,
                timestamp_us: u64::MAX,
                scroll_y: -1,
                input_flags: u32::MAX,
                buttons: u32::MAX,
                typed_len: u32::MAX,
                hover_ids: [u64::MAX; FRAME_HOVER_IDS],
                focused_id: u64::MAX,
                typed: [u8::MAX; FRAME_TYPED_SIZE],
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
    }

    // Catches a copy that drops, repeats or shifts a byte at a size class boundary of the loads of copy_from_guest or of
    // a block loop of the AVX loads, or writes a byte outside its destination.
    #[test]
    fn copy_from_guest_copies_every_length_exactly_and_writes_nothing_around_it() {
        let ladder = 0..=4 * 64;
        let wide_threshold = 4000..=4400;
        assert_copies(copy_from_guest, ladder.chain(wide_threshold));
        #[cfg(target_arch = "x86_64")]
        {
            if is_x86_feature_detected!("avx") {
                assert_copies(guest_loads::copy_blocks_avx, 128..=1100);
            }
            if is_x86_feature_detected!("avx512f") {
                assert_copies(guest_loads::copy_blocks_avx512, 256..=1300);
            }
        }
    }

    fn assert_copies(
        copy: unsafe fn(*mut u8, *const u8, usize),
        lens: impl Iterator<Item = usize>,
    ) {
        const GUARD: u8 = 0xAA;
        const MARGIN: usize = 16;
        let source: Vec<u8> = (0..4500u32).map(|byte| (byte * 0x9D + 7) as u8).collect();
        for len in lens {
            for start in 0..MARGIN {
                let mut destination = vec![GUARD; MARGIN + len + MARGIN];
                // @SAFETY Both ranges lie inside their vectors, and the caller passes a wide copy only where the CPU has it
                unsafe {
                    copy(
                        destination[MARGIN..].as_mut_ptr(),
                        source[start..].as_ptr(),
                        len,
                    )
                };
                let (head, rest) = destination.split_at(MARGIN);
                let (body, tail) = rest.split_at(len);
                assert_eq!(
                    body,
                    &source[start..start + len],
                    "{len} bytes from offset {start}"
                );
                assert!(
                    head.iter().chain(tail).all(|&byte| byte == GUARD),
                    "{len} bytes from offset {start}"
                );
            }
        }
    }

    // Catches a fault that a later run_render forgets, and a later run_render that runs the guest again before it returns the fault.
    #[test]
    fn a_fault_sticks_and_a_later_render_never_runs_the_guest_again() {
        let header = test_header(20, 0, 4);
        let l = SectionLayout::from_header(&header).unwrap();
        let code = [
            u(LUI, T0, l.data_offset >> 12),
            i(LW, T1, T0, 0),
            i(ADDI, T1, T1, 1),
            s(SW, T0, T1, 0),
            UNIMP,
        ];
        let payload = [code.map(u32::to_le_bytes).as_flattened(), &[0; 4]].concat();
        let image = signed_image(header, &payload);
        let mut instance = NakInstance::new(&verify_nak(&image).unwrap()).unwrap();
        let fault = Err(GuestFault {
            pc: ARENA_CODE_OFFSET + 16,
            trap: SandboxTrap::GuestPanic,
        });
        assert_eq!(instance.run_render(FrameContext::default()), fault);
        assert_eq!(instance.run_render(FrameContext::default()), fault);
        let runs = instance.view().slice(l.data_offset, 4, 0);
        assert_eq!(runs, Some(&1u32.to_le_bytes()[..]));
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
