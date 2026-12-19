//! Trust boundary around an untrusted `.nak` guest.
//! Verifies the Ed25519 signature, reserves a guard-paged virtual address space, executes each call under an exact
//! instruction limit (JIT when available, interpreter fallback) with runtime `JALR` target checks, and converts native
//! faults into clean exits. Guest output reaches the Host only through copies made by `copy_from_guest` for `GuestArena`.

use core::fmt;
use core::hint::cold_path;
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicBool, Ordering};
use std::io;

use sha2::{Digest, Sha256};

use crate::layout::CacheAlignedElement;
use crate::scale::resolve_scale_permille;
use interpreter::{Cpu, FP, RA, SP};
use nak_abi::ABI_VERSION;
use nak_abi::element::{MAX_EXT_WORDS, TEXT_INPUT_HEADER_BYTES, UiElement};
use nak_abi::frame::{FRAME_ELEMENTS_OFFSET, FrameContext, HOST_INPUT_ALIGN, MAX_HOST_INPUT_DIVISOR};
use nak_abi::nak_file::{
    AssetIndexRecord, EnvelopeError, HeaderError, NakEnvelope, OS_PAGE_BYTES, SYM_HASH_BYTES, SectionLayout,
    parse_nak_envelope, refuse_newer_abi,
};
use nak_abi::queue::{MAX_SQES, Sqe};
use nak_abi::rotation::{ChainError, LOCAL_VIEWER_KEY, PublisherIdentity, holds_local_viewer_key};
use nak_transport::{ManifestCheckError, verify_signed_manifest};

#[cfg(any(test, fuzzing))]
pub(crate) mod fuzz;
#[cfg(any(test, fuzzing))]
pub(crate) mod guest_programs;
mod interpreter;
#[cfg(target_arch = "x86_64")]
mod jit;
#[cfg(all(any(test, fuzzing), target_arch = "x86_64"))]
mod random_program;
#[cfg(test)]
pub(crate) mod test_support;

/// Size of each of the Lower and Upper Guard Pages around the 4 GB Arena.
// @SECURITY Covers the full signed 12-bit `rv32im` load/store immediate (`-2048 ..= +2047`), so the
// JIT emits `base + imm` without bounds checks and still lands inside the reservation.
const GUARD_BYTES: usize = 64 * 1024;
const ARENA_BYTES: usize = 1 << 32;
const TOTAL_RESERVE_BYTES: usize = ARENA_BYTES + 2 * GUARD_BYTES;
const _: () = assert!(usize::BITS == 64, "the 4 GB Arena requires a 64-bit host");
const COMPARED_CHUNK_BYTES: usize = 4096;
/// The shortest copy that `copy_from_guest` hands to the AVX loads where the CPU has them.
#[cfg(all(target_arch = "x86_64", not(miri)))]
const WIDE_COPY_MIN_BYTES: usize = 4096;

/// Return address the Host plants in `ra`; a guest `ret` to it ends the call.
// @SECURITY Never a valid code target (far above `.text`), so only `JALR` reaches it, and a guest that jumps there
// itself only ends its own call.
const RETURN_SENTINEL_PC: u32 = 0xFFFF_FFFC;
const MAX_FAULT_CALLERS: usize = 8;
const FRAME_ALIGN: u32 = 16;
const FRAME_RECORD_BYTES: u32 = 8;
// A prime slice keeps the samples off the period of any guest loop
#[cfg(target_arch = "x86_64")]
const SAMPLE_SLICE: u32 = 16_381;
#[cfg(target_arch = "x86_64")]
const SAMPLE_WINDOW: u32 = 240;
#[cfg(target_arch = "x86_64")]
const SAMPLE_MIN_SLEEP: u64 = 16_000_000;
#[cfg(target_arch = "x86_64")]
const SAMPLE_MAX_SLEEP: u64 = 512_000_000;
#[cfg(target_arch = "x86_64")]
const SAMPLE_MIN_GAIN_PERCENT: u64 = 5;

/// Instruction budget of one `render()` call, the first one of an instance and a hidden one included.
pub const MAX_FRAME_INSTRUCTIONS: u32 = 160_000_000;

static IS_INTERPRETER_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Load-time rejection reasons for an untrusted `.nak` image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NakVerifyError {
    Envelope(EnvelopeError),
    InvalidPubkey,
    BadSignature,
    InvalidKeyChain(ChainError),
    LocalViewerKey,
}

impl NakVerifyError {
    pub fn needs_newer_nak(&self) -> bool {
        match self {
            Self::Envelope(EnvelopeError::Header(HeaderError::UnsupportedAbiVersion(version))) => {
                *version > ABI_VERSION
            }
            Self::Envelope(
                EnvelopeError::Header(HeaderError::UnsupportedFlags(_)) | EnvelopeError::UnsupportedCriticalTag(_),
            ) => true,
            _ => false,
        }
    }
}

impl fmt::Display for NakVerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Envelope(error) => error.fmt(f),
            Self::InvalidPubkey => f.write_str("its publisher key is not a valid Ed25519 key"),
            Self::BadSignature => f.write_str("its signature does not match its contents"),
            Self::InvalidKeyChain(error) => write!(f, "its key chain {error}"),
            Self::LocalViewerKey => f.write_str("its key is the public key of the viewer inside nak"),
        }
    }
}

/// A `.nak` image whose envelope, header caps, TLV records and Ed25519 signature were verified.
// @SECURITY The fields are private, so `verify_nak` and `verify_viewer` are the only constructors of this type.
pub struct VerifiedNak<'a> {
    envelope: NakEnvelope<'a>,
    identity: PublisherIdentity,
}

impl VerifiedNak<'_> {
    pub fn title(&self) -> Option<&str> {
        self.envelope.title
    }

    pub fn description(&self) -> Option<&str> {
        self.envelope.description
    }

    pub fn identity(&self) -> PublisherIdentity {
        self.identity
    }

    /// Whether the image carries the record that asks a server for the reply of its route behind it.
    pub fn prefetches_route(&self) -> bool {
        self.envelope.prefetches_route
    }

    /// Whether the app declares that it reads best in app mode.
    pub fn prefers_app_mode(&self) -> bool {
        self.envelope.prefers_app_mode
    }

    pub fn sym_hash(&self) -> Option<[u8; SYM_HASH_BYTES]> {
        self.envelope.sym_hash.copied()
    }

    pub fn asset_index(&self) -> Option<AssetIndexRecord> {
        self.envelope.asset_index
    }
}

/// Parses and verifies an untrusted `.nak` image straight from a network buffer of any alignment.
// @SECURITY Anyone can sign with the viewer's public key, so external images holding it anywhere in their key chain
// are refused rather than accepted as the viewer or sharing any viewer-keyed state
pub fn verify_nak(bytes: &[u8]) -> Result<VerifiedNak<'_>, NakVerifyError> {
    let verified = verify_signature(bytes)?;
    let VerifiedNak { envelope, identity } = &verified;
    if holds_local_viewer_key(envelope.key_chain, &identity.active) {
        return Err(NakVerifyError::LocalViewerKey);
    }
    Ok(verified)
}

/// Verifies the embedded Markdown viewer image and requires an unrotated [`LOCAL_VIEWER_KEY`] signature.
pub fn verify_viewer(bytes: &[u8]) -> Result<VerifiedNak<'_>, NakVerifyError> {
    let verified = verify_signature(bytes)?;
    if verified.identity != PublisherIdentity::unrotated(LOCAL_VIEWER_KEY) {
        return Err(NakVerifyError::BadSignature);
    }
    Ok(verified)
}

pub fn request_interpreter() {
    IS_INTERPRETER_REQUESTED.store(true, Ordering::Relaxed);
}

/// Puts the `SIGSEGV` handler of native code back in front once a Vulkan device exists, when native code installed it
/// before and a layer or driver loaded with the device put another handler over it.
pub fn restore_fault_handler() {
    #[cfg(all(unix, target_arch = "x86_64", not(miri)))]
    os::native_code::restore_fault_handler();
}

/// Runtime guest faults; each one terminates only the offending view.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SandboxTrap {
    MemoryAccessViolation {
        address: u32,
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
                address,
                size,
                is_write,
            } => write!(
                f,
                "the app {} {size} {} at 0x{address:08x}, outside its memory",
                if *is_write { "wrote" } else { "read" },
                if *size == 1 { "byte" } else { "bytes" }
            ),
            Self::InvalidCodeTarget(target) => write!(f, "the app jumped to 0x{target:08x}, which is not code"),
            Self::IllegalInstruction(word) => {
                write!(f, "the app ran the instruction 0x{word:08x}, which nak does not run")
            }
            Self::GuestPanic => f.write_str("the app panicked"),
            Self::UnsupportedSyscall(number) => {
                write!(
                    f,
                    "the app asked for the system call {number}, which nak does not offer"
                )
            }
            Self::OutOfFuel { instruction_limit } => {
                write!(f, "one render() of the app ran past {instruction_limit} instructions")
            }
        }
    }
}

/// A trap plus the guest `pc` of the instruction that raised it.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct GuestFault {
    pub pc: u32,
    pub trap: SandboxTrap,
}

#[derive(Default)]
pub struct FaultCallers {
    pub pcs: Vec<u32>,
    pub leaf_call_target: Option<u32>,
}

/// The first trap is sticky. Every later `run_render` returns it until the shell replaces the instance.
#[rustfmt::skip]
pub struct NakInstance {
    cpu              : Cpu,
    mem              : MmuSandbox,
    #[cfg(target_arch = "x86_64")]
    native           : Option<jit::NativeCode>,
    #[cfg(target_arch = "x86_64")]
    sampler          : Sampler,
    is_jit_chosen    : bool,
    fault            : Option<GuestFault>,
    fault_callers    : FaultCallers,
    has_rendered     : bool,
    host_input_bytes : u32,
}

impl NakInstance {
    pub fn new(image: &VerifiedNak<'_>) -> io::Result<Self> {
        Ok(Self {
            cpu: Cpu::new(image),
            mem: MmuSandbox::new(image)?,
            #[cfg(target_arch = "x86_64")]
            native: Self::translate(image),
            #[cfg(target_arch = "x86_64")]
            sampler: Sampler::new(),
            is_jit_chosen: true,
            fault: None,
            fault_callers: FaultCallers::default(),
            has_rendered: false,
            host_input_bytes: 0,
        })
    }

    pub fn uses_jit(&self) -> bool {
        self.is_jit_chosen && self.has_native_code()
    }

    #[cfg(target_arch = "x86_64")]
    pub fn has_native_code(&self) -> bool {
        self.native.is_some()
    }

    /// Whether `render()` ran once, the opening frame of the guest.
    pub fn has_rendered(&self) -> bool {
        self.has_rendered
    }

    pub fn fault_callers(&self) -> &FaultCallers {
        &self.fault_callers
    }

    #[cfg(not(target_arch = "x86_64"))]
    pub fn has_native_code(&self) -> bool {
        false
    }

    pub fn switch_engine(&mut self) {
        self.is_jit_chosen = !self.is_jit_chosen;
    }

    /// Pass 0 of the frame reads the input region with the length the Host wrote, never the length the guest leaves in
    /// its `FrameContext`.
    pub fn view(&self) -> GuestArena<'_> {
        self.mem.view(self.host_input_bytes)
    }

    /// Copies a completion payload to `offset` in the guest heap. Out-of-bounds ranges record a sticky `GuestFault` like
    /// `run_render` so worker threads cannot panic and abort the process.
    pub fn store_heap_bytes(&mut self, offset: u32, bytes: &[u8]) -> Result<(), GuestFault> {
        if bytes.is_empty() {
            return Ok(());
        }
        let l = self.mem.layout;
        let size = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
        let stored = if is_inside(offset, size, l.heap_offset, l.heap_size) {
            self.mem.store_bytes(offset, bytes)
        } else {
            Err(SandboxTrap::MemoryAccessViolation {
                address: offset,
                size,
                is_write: true,
            })
        };
        stored.map_err(|trap| *self.fault.insert(GuestFault { pc: 0, trap }))
    }

    /// The most bytes `run_render` takes as the input region of a frame.
    pub fn calculate_input_budget(&self) -> u32 {
        let budget = self.mem.layout.frame_arena_size / MAX_HOST_INPUT_DIVISOR;
        budget & !(HOST_INPUT_ALIGN - 1)
    }

    /// The guest address right past the Frame Arena, where the input region ends.
    pub fn calculate_arena_end(&self) -> u32 {
        let l = self.mem.layout;
        l.frame_arena_offset + l.frame_arena_size
    }

    /// Runs one `render()` under `MAX_FRAME_INSTRUCTIONS` and returns the instructions it ran. `input` is the
    /// input region, which ends at `calculate_arena_end`, at most `calculate_input_budget` bytes and a multiple of
    /// `HOST_INPUT_ALIGN`.
    pub fn run_render(&mut self, context: FrameContext, input: &[u8]) -> Result<u32, GuestFault> {
        self.run_render_within(context, input, MAX_FRAME_INSTRUCTIONS)
    }

    fn run_render_within(
        &mut self,
        context: FrameContext,
        input: &[u8],
        instruction_limit: u32,
    ) -> Result<u32, GuestFault> {
        if let Some(fault) = self.fault {
            cold_path();
            return Err(fault);
        }
        let l = self.mem.layout;
        let host_input_bytes = input.len() as u32;
        assert!(
            host_input_bytes <= self.calculate_input_budget() && host_input_bytes.is_multiple_of(HOST_INPUT_ALIGN),
            "the input region fits the budget of the Frame Arena"
        );
        // @SECURITY Only the input fields of the caller pass and the Host's layout fills the section fields, so line 2
        // and every reserved field reach the guest as 0 and an old FrameContext passed again hands no stale output to
        // a guest that does not write it
        let context = FrameContext {
            viewport_width: context.viewport_width,
            viewport_height: context.viewport_height,
            scale_permille: resolve_scale_permille(context.scale_permille),
            modifiers: context.modifiers,
            pointer_x: context.pointer_x,
            pointer_y: context.pointer_y,
            input_flags: context.input_flags,
            pressed_id: context.pressed_id,
            clicked_id: context.clicked_id,
            focused_id: context.focused_id,
            timestamp_us: context.timestamp_us,
            frame_arena_offset: l.frame_arena_offset,
            frame_arena_size: l.frame_arena_size,
            heap_offset: l.heap_offset,
            heap_size: l.heap_size,
            hover_ids: context.hover_ids,
            route_offset: context.route_offset,
            route_len: context.route_len,
            events_offset: context.events_offset,
            events_count: context.events_count,
            watch_offset: context.watch_offset,
            watch_count: context.watch_count,
            cqe_offset: context.cqe_offset,
            cqe_count: context.cqe_count,
            scancodes_down: context.scancodes_down,
            wall_clock_ms: context.wall_clock_ms,
            host_input_bytes,
            env_flags: context.env_flags,
            ..FrameContext::default()
        };
        let context_bytes = bytemuck::cast::<FrameContext, [u8; size_of::<FrameContext>()]>(context);
        #[expect(
            clippy::expect_used,
            reason = "the load of the image committed the whole Frame Arena"
        )]
        self.mem
            .store(l.frame_arena_offset, context_bytes)
            .and_then(|()| {
                self.mem
                    .store_bytes(self.calculate_arena_end() - host_input_bytes, input)
            })
            .expect("the FrameContext and the input region lie inside the committed Frame Arena");
        self.host_input_bytes = host_input_bytes;
        self.has_rendered = true;
        let result = self.call_guest(l.frame_arena_offset, instruction_limit);
        if let Err(fault) = result {
            cold_path();
            self.fault = Some(fault);
            self.fault_callers = self.collect_fault_callers(fault.pc);
        }
        result
    }

    fn call_guest(&mut self, a0: u32, fuel: u32) -> Result<u32, GuestFault> {
        #[cfg(target_arch = "x86_64")]
        if self.is_jit_chosen
            && let Some(native) = &mut self.native
        {
            // The ranking of the last window of samples is compiled at the start of the next call, so the frame that
            // took the samples does not pay for the translation too
            if let Some(ranking) = self.sampler.pending_ranking.take()
                && let Ok(code) = native.rebuild(self.cpu.code_words(), self.mem.layout.entry_pc, &ranking)
            {
                *native = code;
            }
            let sampler = &mut self.sampler;
            if sampler.sleep_remaining > 0 {
                let result = native.call(&mut self.cpu, &mut self.mem, a0, fuel);
                if let Ok(instructions) = result {
                    sampler.sleep_remaining = sampler.sleep_remaining.saturating_sub(u64::from(instructions));
                }
                return result;
            }
            let result = native.call_sampled(
                &mut self.cpu,
                &mut self.mem,
                a0,
                fuel,
                SAMPLE_SLICE,
                &mut sampler.slice_remaining,
                |words, index, count| {
                    jit::sample_block_uses(words, index, count, &mut sampler.uses);
                    sampler.samples += 1;
                    sampler.samples < SAMPLE_WINDOW
                },
            );
            if result.is_ok() && sampler.samples >= SAMPLE_WINDOW {
                sampler.finish_window(native);
            }
            return result;
        }
        self.cpu.call(&mut self.mem, a0, fuel)
    }

    // @SECURITY The registers and the stack are written by the guest, so each frame record is read through the bounds
    // of `MmuSandbox::load` and counts only when it lies inside the stack at or above the stack pointer and the frame
    // before it and its return address follows a call in .text
    fn collect_fault_callers(&self, fault_pc: u32) -> FaultCallers {
        let registers = &self.cpu.registers;
        let mut pcs = Vec::new();
        let (mut frame, mut floor) = (registers[FP], registers[SP]);
        while pcs.len() < MAX_FAULT_CALLERS
            && let Some(record) = self.read_frame_record(frame, floor)
        {
            pcs.push(record.call_pc);
            floor = frame;
            frame = record.next_frame;
        }
        let return_pc = registers[RA];
        let leaf_call_pc = return_pc.wrapping_sub(4);
        let leaf_call_target = self.cpu.find_call_target(leaf_call_pc);
        let is_leaf_call = return_pc != fault_pc
            && leaf_call_pc != fault_pc
            && pcs.first() != Some(&leaf_call_pc)
            && self.cpu.is_call_at(leaf_call_pc)
            && leaf_call_target.is_none_or(|target| target <= fault_pc);
        if !is_leaf_call {
            return FaultCallers {
                pcs,
                leaf_call_target: None,
            };
        }
        pcs.insert(0, leaf_call_pc);
        pcs.truncate(MAX_FAULT_CALLERS);
        FaultCallers { pcs, leaf_call_target }
    }

    fn read_frame_record(&self, frame: u32, floor: u32) -> Option<FrameRecord> {
        let l = &self.mem.layout;
        let record = frame.checked_sub(FRAME_RECORD_BYTES)?;
        let is_on_stack = frame.is_multiple_of(FRAME_ALIGN)
            && record >= floor
            && is_inside(record, FRAME_RECORD_BYTES, l.stack_offset, l.stack_top - l.stack_offset);
        if !is_on_stack {
            return None;
        }
        let next_frame = u32::from_le_bytes(self.mem.load(record).ok()?);
        let call_pc = u32::from_le_bytes(self.mem.load(record + 4).ok()?).wrapping_sub(4);
        self.cpu
            .is_call_at(call_pc)
            .then_some(FrameRecord { call_pc, next_frame })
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

struct FrameRecord {
    call_pc: u32,
    next_frame: u32,
}

#[cfg(target_arch = "x86_64")]
#[rustfmt::skip]
struct Sampler {
    slice_remaining : u32,
    sleep_remaining : u64,
    sleep_period    : u64,
    samples         : u32,
    uses            : [u64; 32],
    pending_ranking : Option<Vec<usize>>,
}

#[cfg(target_arch = "x86_64")]
impl Sampler {
    fn new() -> Self {
        Self {
            slice_remaining: SAMPLE_SLICE,
            sleep_remaining: 0,
            sleep_period: SAMPLE_MIN_SLEEP,
            samples: 0,
            uses: [0; 32],
            pending_ranking: None,
        }
    }

    // A new ranking is compiled only when its eleven pinned registers cover at least `SAMPLE_MIN_GAIN_PERCENT` of all
    // sampled uses more than the pinned registers of `native`
    fn finish_window(&mut self, native: &jit::NativeCode) {
        let ranking = native.rank_from_uses(&self.uses);
        let total: u64 = self.uses[1..].iter().sum();
        let pinned = self.calculate_coverage(native.pinned_mask());
        let ranked = self.calculate_coverage(jit::calculate_pinned_mask(&ranking));
        if ranked > pinned && (ranked - pinned) * 100 >= total * SAMPLE_MIN_GAIN_PERCENT {
            self.pending_ranking = Some(ranking);
            self.sleep_period = SAMPLE_MIN_SLEEP;
        } else {
            self.sleep_period = (self.sleep_period * 2).min(SAMPLE_MAX_SLEEP);
        }
        self.sleep_remaining = self.sleep_period;
        self.slice_remaining = SAMPLE_SLICE;
        self.samples = 0;
        self.uses = [0; 32];
    }

    fn calculate_coverage(&self, mask: u32) -> u64 {
        (1..32)
            .filter(|&register| mask & (1 << register) != 0)
            .map(|register| self.uses[register])
            .sum()
    }
}

/// One guest instance's 4 GB Arena, reserved `PAGE_NOACCESS` / `PROT_NONE` with only the sections
/// of its `SectionLayout` committed.
struct MmuSandbox {
    alloc_base: NonNull<u8>,
    arena_base: NonNull<u8>,
    layout: SectionLayout,
}

// @SAFETY The reservation behind `alloc_base` and `arena_base` is owned by this sandbox and by no other pointer,
// so a move to another thread hands over the whole Arena and every access runs on the thread that holds the sandbox
unsafe impl Send for MmuSandbox {}

impl MmuSandbox {
    fn new(image: &VerifiedNak<'_>) -> io::Result<Self> {
        let alloc_base = os::reserve(TOTAL_RESERVE_BYTES)?;
        // @INVARIANT `Self` is built before any commit, so an early `?` still releases the reservation through `Drop`.
        let sandbox = Self {
            alloc_base,
            // @SAFETY `GUARD_BYTES < TOTAL_RESERVE_BYTES`, so the offset stays inside the reservation.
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
                l.rodata_size.next_multiple_of(OS_PAGE_BYTES),
                image.envelope.rodata,
                true,
            )?;
            sandbox.commit_section(
                l.data_offset,
                l.data_bss_size.next_multiple_of(OS_PAGE_BYTES),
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
    fn view(&self, host_input_bytes: u32) -> GuestArena<'_> {
        GuestArena {
            base: self.arena_base,
            layout: self.layout,
            host_input_bytes,
            _mem: PhantomData,
        }
    }

    #[inline(always)]
    fn load<const N: usize>(&self, address: u32) -> Result<[u8; N], SandboxTrap> {
        let ptr = self.translate_address(address, N as u32, false)?;
        // @SAFETY `translate_address` proved all `N` bytes are committed and readable. An array of `N` bytes has
        // alignment 1, so the unaligned addresses `rv32im` allows (and LLVM emits) are sound on the Host.
        Ok(unsafe { ptr.cast::<[u8; N]>().read() })
    }

    #[inline(always)]
    fn store<const N: usize>(&mut self, address: u32, bytes: [u8; N]) -> Result<(), SandboxTrap> {
        let ptr = self.translate_address(address, N as u32, true)?;
        // @SAFETY `translate_address` proved all `N` bytes are committed and writable, with alignment 1 as in `load`.
        unsafe { ptr.cast::<[u8; N]>().write(bytes) };
        Ok(())
    }

    fn store_bytes(&mut self, address: u32, bytes: &[u8]) -> Result<(), SandboxTrap> {
        let size = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
        let ptr = self.translate_address(address, size, true)?;
        // @SAFETY `translate_address` proved all `size` bytes are committed and writable, and `bytes` lives in Host
        // memory outside the Arena
        unsafe { ptr.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len()) };
        Ok(())
    }

    /// Commits `[offset, offset + len)` read-write (zero-filled by the OS), copies `init` to its
    /// start, and optionally seals it read-only before any guest instruction runs.
    ///
    /// # Safety
    /// The range must be page-aligned, inside the Arena, and `init.len() <= len`.
    unsafe fn commit_section(&self, offset: u32, len: u32, init: &[u8], read_only: bool) -> io::Result<()> {
        // Windows fails `VirtualAlloc` / `VirtualProtect` with `ERROR_INVALID_PARAMETER` for `dwSize == 0`, so empty
        // optional sections skip the syscalls entirely.
        if len == 0 {
            return Ok(());
        }
        let len = len as usize;
        // @SAFETY The caller guarantees the range lies inside the reservation, and `init` fits in it.
        unsafe {
            let address = self.arena_base.as_ptr().add(offset as usize);
            os::commit_rw(address, len)?;
            core::ptr::copy_nonoverlapping(init.as_ptr(), address, init.len());
            if read_only {
                os::protect_readonly(address, len)?;
            }
        }
        Ok(())
    }

    /// Layer 1 software check. `[address, address + size)` must lie entirely inside ONE section, with
    /// `.rodata` and `.data + .bss` rounded up to whole pages as committed, before any host pointer is formed.
    #[inline(always)]
    fn translate_address(&self, address: u32, size: u32, is_write: bool) -> Result<*mut u8, SandboxTrap> {
        let l = &self.layout;
        let data_bss_pages = l.data_bss_size.next_multiple_of(OS_PAGE_BYTES);
        let rodata_pages = l.rodata_size.next_multiple_of(OS_PAGE_BYTES);
        // @PERF Stack first, because compiled guests hit spills and locals far more than any other section.
        let allowed = is_inside(address, size, l.stack_offset, l.stack_top - l.stack_offset)
            || is_inside(address, size, l.data_offset, data_bss_pages)
            || is_inside(address, size, l.frame_arena_offset, l.frame_arena_size)
            || is_inside(address, size, l.heap_offset, l.heap_size)
            || (!is_write && is_inside(address, size, l.rodata_offset, rodata_pages));
        if !allowed {
            cold_path();
            return Err(SandboxTrap::MemoryAccessViolation {
                address,
                size,
                is_write,
            });
        }
        // @SAFETY `address` lies inside a committed section below `STACK_TOP`, so the pointer stays inside the
        // reservation of `TOTAL_RESERVE_BYTES`.
        Ok(unsafe { self.arena_base.as_ptr().add(address as usize) })
    }
}

impl Drop for MmuSandbox {
    fn drop(&mut self) {
        // @SAFETY `alloc_base` is the exact pointer `os` returned for the reservation of `TOTAL_RESERVE_BYTES`
        // (the base below `arena_base`), released exactly once here.
        let released = unsafe { os::release(self.alloc_base.as_ptr(), TOTAL_RESERVE_BYTES) };
        // A failure means wrong arguments, a deterministic Host bug that the first debug test catches. A panic here
        // would end every tab through the panic hook, which is worse than leaking VA.
        debug_assert!(released, "Arena release failed: {}", io::Error::last_os_error());
    }
}

/// Copies guest bytes into Host memory, each range checked against the `SectionLayout` first, and hands out no
/// reference into guest memory.
pub struct GuestArena<'a> {
    base: NonNull<u8>,
    layout: SectionLayout,
    host_input_bytes: u32,
    _mem: PhantomData<&'a [u8]>,
}

impl<'a> GuestArena<'a> {
    pub fn read_frame_context(&self) -> FrameContext {
        let mut context = MaybeUninit::<FrameContext>::uninit();
        // @SAFETY The Frame Arena is committed and starts with the `FRAME_CONTEXT_BYTES` bytes of the FrameContext, and
        // any bytes make a valid `FrameContext`.
        unsafe {
            copy_from_guest(
                context.as_mut_ptr().cast(),
                self.locate(self.layout.frame_arena_offset),
                size_of::<FrameContext>(),
            );
            context.assume_init()
        }
    }

    /// `ElementsRead::Overlap` when `count` elements, the `frame_bytes_used` tail and the input region would overlap in
    /// the Frame Arena.
    /// Otherwise loads each element once from the guest, checks its bytes against `check` in the registers that hold it,
    /// stores it into `out` and hands it there to `visitor`, in order.
    pub fn read_elements<V: ElementVisitor>(
        &self,
        count: u32,
        frame_bytes_used: u32,
        check: &ElementCheck,
        out: &mut Vec<CacheAlignedElement>,
        visitor: &mut V,
    ) -> ElementsRead<V::Error> {
        if !self.frame_fits(count, frame_bytes_used) {
            cold_path();
            return ElementsRead::Overlap;
        }
        let count = count as usize;
        out.clear();
        out.reserve(count);
        visitor.start(count);
        let first = self.locate(self.layout.frame_arena_offset + FRAME_ELEMENTS_OFFSET);
        // @SECURITY One load of each element, which the check reads in its registers and the visitor in the snapshot, so a
        // guest sharing the Frame Arena cannot change a value between its check and its use, or `parent_index` and
        // `text_len` between Pass 0 and Pass 4.
        // @SAFETY `frame_fits` proved every element lies inside the committed Frame Arena, and `out` has room for `count`
        // elements.
        unsafe { visit_elements(self, first, count, check, out, visitor) }
    }

    pub fn frame_arena_size(&self) -> u32 {
        self.layout.frame_arena_size
    }

    /// The bytes at the top of the Frame Arena that Pass 0 reads, the `frame_bytes_used` of the guest and the input region of the
    /// Host, summed in `u64` and cut to the Frame Arena.
    pub fn calculate_readable_tail(&self, frame_bytes_used: u32) -> u32 {
        let tail = (frame_bytes_used as u64) + (self.host_input_bytes as u64);
        tail.min(self.layout.frame_arena_size as u64) as u32
    }

    /// Replaces `out` with the `count` words at `offset` in a readable section, and leaves it empty and returns
    /// `false` when the table is unaligned, longer than `MAX_EXT_WORDS` or outside the readable sections.
    pub fn read_ext_words(&self, offset: u32, count: u32, readable_tail: u32, out: &mut Vec<u32>) -> bool {
        out.clear();
        let len = count.saturating_mul(size_of::<u32>() as u32);
        let src = ((offset & 3) == 0 && count <= MAX_EXT_WORDS)
            .then(|| self.find_readable(offset, len, readable_tail))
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

    /// Copies `count` `Sqe` entries from `offset` into `out`, clearing `out` and returning `false` when `offset` is not
    /// 8-byte aligned, `count` exceeds `MAX_SQES`, or the slice lies outside a single readable section.
    pub fn read_sqes(&self, offset: u32, count: u32, readable_tail: u32, out: &mut Vec<Sqe>) -> bool {
        out.clear();
        let len = count.saturating_mul(size_of::<Sqe>() as u32);
        let src = ((offset & 7) == 0 && count <= MAX_SQES)
            .then(|| self.find_readable(offset, len, readable_tail))
            .flatten();
        let Some(src) = src else {
            cold_path();
            return false;
        };
        out.reserve(count as usize);
        // @SAFETY `find_readable` proved the `len` bytes lie inside one committed section, `out` has room for `count`
        // requests, and any bytes make a valid `Sqe`.
        unsafe {
            copy_from_guest(out.as_mut_ptr().cast(), src, len as usize);
            out.set_len(count as usize);
        }
        true
    }

    pub fn is_readable(&self, offset: u32, len: u32, readable_tail: u32) -> bool {
        self.find_readable(offset, len, readable_tail).is_some()
    }

    pub fn is_heap(&self, offset: u32, len: u32) -> bool {
        is_inside(offset, len, self.layout.heap_offset, self.layout.heap_size)
    }

    /// Whether the `len` bytes at `offset` lie in `.data + .bss` or the heap, the sections of a text input buffer.
    pub fn is_persistent(&self, offset: u32, len: u32) -> bool {
        self.find_persistent(offset, len).is_some()
    }

    /// Appends the `len` bytes at `offset` to `out`. The readable sections are `.rodata`, `.data + .bss`, the last
    /// `readable_tail` bytes of the Frame Arena from `calculate_readable_tail`, and the heap.
    #[inline(always)]
    pub fn append_slice(
        &self,
        offset: u32,
        len: u32,
        readable_tail: u32,
        max_out: usize,
        out: &mut Vec<u8>,
    ) -> Result<(), AppendError> {
        let Some(src) = self.find_readable(offset, len, readable_tail) else {
            cold_path();
            return Err(AppendError::InvalidRange);
        };
        append_from_guest(src, len as usize, max_out, out)
    }

    /// Copies the first `out.len()` of the `len` bytes at `offset` once all `len` lie in the sections `append_slice` reads.
    pub fn read_prefix(&self, offset: u32, len: u32, readable_tail: u32, out: &mut [u8]) -> Option<usize> {
        let Some(src) = self.find_readable(offset, len, readable_tail) else {
            cold_path();
            return None;
        };
        let copied = (len as usize).min(out.len());
        // @SAFETY `find_readable` proved the `len` bytes lie inside one committed section, and `out` holds `copied` bytes
        unsafe { copy_from_guest(out.as_mut_ptr(), src, copied) };
        Some(copied)
    }

    /// Whether the `len` bytes at `offset` lie in `.rodata`, which the guest cannot write.
    pub fn is_rodata(&self, offset: u32, len: u32) -> bool {
        is_inside(offset, len, self.layout.rodata_offset, self.layout.rodata_size)
    }

    pub fn rodata_size(&self) -> u32 {
        self.layout.rodata_size
    }

    /// Whether the `len` bytes at `offset` lie in the sections `append_slice` reads and equal `expected`.
    pub fn is_equal(&self, offset: u32, len: u32, readable_tail: u32, expected: &[u8]) -> bool {
        let src = (expected.len() == len as usize)
            .then(|| self.find_readable(offset, len, readable_tail))
            .flatten();
        let Some(src) = src else {
            return false;
        };
        // @SECURITY The bytes are compared in the guest memory, and a guest that writes them during the compare can change
        // only the answer. Pass 0 takes the size of the copy on an equal answer and copies again on another
        let mut chunk = [0; COMPARED_CHUNK_BYTES];
        let starts = (0..).step_by(COMPARED_CHUNK_BYTES);
        expected
            .chunks(COMPARED_CHUNK_BYTES)
            .zip(starts)
            .all(|(expected, start)| {
                // @SAFETY `find_readable` proved the `len` bytes lie inside one committed section, and the chunk of
                // `expected` holds at most the bytes of `chunk`
                unsafe { copy_from_guest(chunk.as_mut_ptr(), src.wrapping_add(start), expected.len()) };
                chunk[..expected.len()] == *expected
            })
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
            .checked_add(TEXT_INPUT_HEADER_BYTES as u32)
            .filter(|_| (offset & 3) == 0 && capacity > 0)
            .and_then(|field_bytes| self.find_persistent(offset, field_bytes));
        let Some(field) = field else {
            cold_path();
            return Err(AppendError::InvalidRange);
        };
        let mut header = [0; TEXT_INPUT_HEADER_BYTES];
        // @SAFETY `find_persistent` proved the header and the `capacity` bytes after it lie inside one committed section
        unsafe { copy_from_guest(header.as_mut_ptr(), field, TEXT_INPUT_HEADER_BYTES) };
        let len = u32::from_le_bytes(header);
        if len > capacity {
            cold_path();
            return Err(AppendError::InvalidRange);
        }
        append_from_guest(field.wrapping_add(TEXT_INPUT_HEADER_BYTES), len as usize, max_out, out)
    }

    pub(crate) fn frame_fits(&self, count: u32, frame_bytes_used: u32) -> bool {
        let used = (FRAME_ELEMENTS_OFFSET as u64)
            + (count as u64) * (size_of::<UiElement>() as u64)
            + (frame_bytes_used as u64)
            + (self.host_input_bytes as u64);
        used <= self.layout.frame_arena_size as u64
    }

    #[inline(always)]
    fn find_readable(&self, offset: u32, len: u32, readable_tail: u32) -> Option<*const u8> {
        let l = &self.layout;
        let tail = readable_tail.min(l.frame_arena_size);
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

/// The values of the bytes of a `UiElement` that Pass 0 refuses, one row of 64 bytes for each rule. A bit of
/// `refused_bits` is 0 in every element, and the bits of `ordered_fields` mark at most one field in each byte, whose
/// value is at most that byte of `highest_values`.
#[repr(C, align(64))]
pub struct ElementCheck {
    refused_bits: [u8; 64],
    ordered_fields: [u8; 64],
    highest_values: [u8; 64],
}

impl ElementCheck {
    /// Panics, at compile time in a `const`, on a byte with a refused bit inside its field, a highest value outside its
    /// field or two fields, and on a rule in the bytes 16 to 47 that the readers of 16 bytes leave out.
    pub const fn new(refused_bits: [u8; 64], ordered_fields: [u8; 64], highest_values: [u8; 64]) -> Self {
        let mut at = 0;
        while at < 64 {
            let field = ordered_fields[at] as u16;
            let run = if field == 0 { 0 } else { field >> field.trailing_zeros() };
            assert!(refused_bits[at] & ordered_fields[at] == 0);
            assert!(highest_values[at] & !ordered_fields[at] == 0);
            assert!(run & (run + 1) == 0);
            assert!(at < 16 || at >= 32 || refused_bits[at] == 0);
            assert!(at < 16 || at >= 48 || ordered_fields[at] == 0);
            at += 1;
        }
        Self {
            refused_bits,
            ordered_fields,
            highest_values,
        }
    }

    pub fn passes(&self, element: &UiElement) -> bool {
        let bytes = bytemuck::bytes_of(element);
        (0..size_of::<UiElement>()).all(|at| {
            (bytes[at] & self.refused_bits[at]) == 0 && (bytes[at] & self.ordered_fields[at]) <= self.highest_values[at]
        })
    }
}

/// Pass 0 over the elements of a frame, which `GuestArena::read_elements` hands each element to in the snapshot, right
/// after its load from the guest.
pub trait ElementVisitor {
    type Error;

    /// Runs once the `count` elements are known to lie inside the Frame Arena, before the first `visit`.
    fn start(&mut self, count: usize);

    /// Checks and copies what the element at `index` points at, and may change the element in the snapshot.
    fn visit(&mut self, arena: &GuestArena, index: usize, element: &mut UiElement) -> Result<(), Self::Error>;
}

/// What `GuestArena::read_elements` did with the elements of a frame.
pub enum ElementsRead<E> {
    /// The elements and the `frame_bytes_used` tail would overlap in the Frame Arena, so no element was read.
    Overlap,
    /// `ElementVisitor::visit` failed at `index`, and the snapshot holds the elements up to it.
    Failed { index: usize, error: E },
    /// Every element went through `ElementVisitor::visit` into the snapshot, with the largest value of each ordered field.
    Visited { is_supported: bool, largest: [u8; 64] },
}

fn verify_signature(bytes: &[u8]) -> Result<VerifiedNak<'_>, NakVerifyError> {
    let envelope = parse_nak_envelope(bytes).map_err(NakVerifyError::Envelope)?;
    refuse_newer_abi(&envelope.header).map_err(|error| NakVerifyError::Envelope(EnvelopeError::Header(error)))?;
    let payload_hash: [u8; 32] = Sha256::digest(envelope.payload).into();
    let identity = verify_signed_manifest(
        &envelope.header,
        &payload_hash,
        envelope.trailing_tlv,
        envelope.key_chain,
    )
    .map_err(|error| match error {
        ManifestCheckError::InvalidPublisherKey => NakVerifyError::InvalidPubkey,
        ManifestCheckError::BadSignature => NakVerifyError::BadSignature,
        ManifestCheckError::InvalidKeyChain(error) => NakVerifyError::InvalidKeyChain(error),
    })?;
    Ok(VerifiedNak { envelope, identity })
}

/// Appends the `len` guest bytes at `src` to `out` unless that takes `out` past `max_out` bytes.
#[inline(always)]
fn append_from_guest(src: *const u8, len: usize, max_out: usize, out: &mut Vec<u8>) -> Result<(), AppendError> {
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
fn is_inside(address: u32, size: u32, section_offset: u32, section_len: u32) -> bool {
    // @SECURITY `u64` math, so `0xFFFF_FFFE + 4` cannot wrap back into a valid section.
    let start = address as u64;
    let end = start + size as u64;
    start >= section_offset as u64 && end <= (section_offset as u64) + (section_len as u64)
}

/// The loads of the elements of one frame for `visit_with`, each element into the vector registers of the CPU, with the
/// check of their bytes gathered in those registers.
trait ElementReader {
    /// # Safety
    ///
    /// `index` is below the count of elements `visit_with` was handed, which lie inside the committed Frame Arena.
    unsafe fn read(&mut self, index: usize) -> CacheAlignedElement;

    /// Whether every element read so far passes the check.
    fn passes(&self) -> bool;

    fn largest(&self) -> [u8; 64];
}

/// Stores the `count` elements that `reader` loads into `out` and hands each one there to `visitor`.
///
/// # Safety
///
/// `reader` reads `count` elements inside the committed Frame Arena, and `out` has room for them.
// @PERF Loading each element once and validating its fields in registers made Pass 0 faster than the unchecked 56-byte
// element baseline (21% faster on 10,000 cards, 5% faster on dashboard). Copying the whole array first and looping over
// it read every element twice through L3 and ran 20% slower, and L1-sized chunks (128 to 512 elements) were slower still.
#[inline(always)]
unsafe fn visit_with<R: ElementReader, V: ElementVisitor>(
    mut reader: R,
    arena: &GuestArena,
    count: usize,
    out: &mut Vec<CacheAlignedElement>,
    visitor: &mut V,
) -> ElementsRead<V::Error> {
    let slots = out.as_mut_ptr();
    for index in 0..count {
        // @SAFETY `index < count`, and `out` has room for `count` elements. The visitor changes the element in its slot,
        // so the register that loaded it goes straight into the snapshot
        unsafe {
            let slot = slots.add(index);
            slot.write(reader.read(index));
            let visited = visitor.visit(arena, index, &mut (*slot).0);
            if let Err(error) = visited {
                cold_path();
                out.set_len(index + 1);
                return ElementsRead::Failed { index, error };
            }
        }
    }
    // @SAFETY The loop wrote all `count` elements
    unsafe { out.set_len(count) };
    ElementsRead::Visited {
        is_supported: reader.passes(),
        largest: reader.largest(),
    }
}

/// Hands the elements to `visitor` through the widest loads of the CPU, AVX-512 on a core that keeps its clock under
/// it, AVX2 on any other that has it, and SSE2 below that.
///
/// # Safety
///
/// The `count` elements at `first` lie inside the committed Frame Arena, and `out` has room for them.
#[cfg(all(target_arch = "x86_64", not(miri)))]
unsafe fn visit_elements<V: ElementVisitor>(
    arena: &GuestArena,
    first: *const u8,
    count: usize,
    check: &ElementCheck,
    out: &mut Vec<CacheAlignedElement>,
    visitor: &mut V,
) -> ElementsRead<V::Error> {
    // @SAFETY The caller proved the elements and `out`, and each reader runs only where the CPU has its instructions
    unsafe {
        if guest_loads::has_full_clock_avx512() {
            guest_loads::visit_avx512(arena, first, count, check, out, visitor)
        } else if is_x86_feature_detected!("avx2") {
            guest_loads::visit_avx2(arena, first, count, check, out, visitor)
        } else {
            guest_loads::visit_sse2(arena, first, count, check, out, visitor)
        }
    }
}

/// Hands the elements to `visitor` through the NEON loads.
///
/// # Safety
///
/// The `count` elements at `first` lie inside the committed Frame Arena, and `out` has room for them.
#[cfg(all(target_arch = "aarch64", not(miri)))]
unsafe fn visit_elements<V: ElementVisitor>(
    arena: &GuestArena,
    first: *const u8,
    count: usize,
    check: &ElementCheck,
    out: &mut Vec<CacheAlignedElement>,
    visitor: &mut V,
) -> ElementsRead<V::Error> {
    // @SAFETY The caller proved the elements and `out`
    unsafe { guest_loads::visit_neon(arena, first, count, check, out, visitor) }
}

/// Hands the elements to `visitor` one volatile read of a byte at a time, on hosts without the loads in `asm!` and under
/// Miri.
///
/// # Safety
///
/// The `count` elements at `first` lie inside the committed Frame Arena, and `out` has room for them.
#[cfg(any(miri, not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
unsafe fn visit_elements<V: ElementVisitor>(
    arena: &GuestArena,
    first: *const u8,
    count: usize,
    check: &ElementCheck,
    out: &mut Vec<CacheAlignedElement>,
    visitor: &mut V,
) -> ElementsRead<V::Error> {
    let reader = VolatileReader {
        first,
        check,
        seen_bits: [0; 64],
        largest: [0; 64],
    };
    // @SAFETY The caller proved the elements and `out`
    unsafe { visit_with(reader, arena, count, out, visitor) }
}

/// Copies the `len` guest bytes at `src` to `dst` through loads the compiler can neither merge nor elide, and forms no
/// reference to guest memory.
///
/// # Safety
///
/// `src .. src + len` is committed and readable, and `dst .. dst + len` is writable Host memory apart from it.
// @PERF Two overlapping moves below 64 bytes and four 16-byte loads per `asm!` block made dashboard Pass 0 33% faster
// than per-element volatile reads plus per-text `memcpy` (while `rep movsb` was 7% slower). Above 4 KB, AVX blocks
// match Windows `memcpy` on L2-resident buffers (154 GB/s vs 124 GB/s for 128-bit blocks).
#[cfg(all(any(target_arch = "x86_64", target_arch = "aarch64"), not(miri)))]
#[inline(always)]
unsafe fn copy_from_guest(dst: *mut u8, src: *const u8, len: usize) {
    use guest_loads::{Chunk16, load1, load2, load4, load8, load16, load64};

    // @SAFETY Every load and store below stays inside `[0 .. len)` of its buffer, which the caller proved valid.
    unsafe {
        let store16 = |at: usize, chunk: Chunk16| dst.add(at).cast::<Chunk16>().write_unaligned(chunk);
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

/// The element reader of the hosts without the loads in `asm!` and of Miri.
#[cfg(any(miri, not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
struct VolatileReader<'c> {
    first: *const u8,
    check: &'c ElementCheck,
    seen_bits: [u8; 64],
    largest: [u8; 64],
}

#[cfg(any(miri, not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
impl ElementReader for VolatileReader<'_> {
    unsafe fn read(&mut self, index: usize) -> CacheAlignedElement {
        let mut element = CacheAlignedElement::default();
        let len = size_of::<UiElement>();
        // @SAFETY The caller proved the element readable, and any bytes make a valid `UiElement`
        unsafe { copy_from_guest((&raw mut element).cast(), self.first.add(index * len), len) };
        let bytes = bytemuck::bytes_of(&element.0);
        for at in 0..len {
            self.seen_bits[at] |= bytes[at];
            self.largest[at] = self.largest[at].max(bytes[at] & self.check.ordered_fields[at]);
        }
        element
    }

    fn passes(&self) -> bool {
        let check = self.check;
        (0..size_of::<UiElement>()).all(|at| {
            (self.seen_bits[at] & check.refused_bits[at]) == 0 && self.largest[at] <= check.highest_values[at]
        })
    }

    fn largest(&self) -> [u8; 64] {
        self.largest
    }
}

// The readers of 16 bytes keep the ordered fields of bytes 0 to 15 and 48 to 63 alone, which `ElementCheck::new` allows
#[cfg(all(any(target_arch = "x86_64", target_arch = "aarch64"), not(miri)))]
fn join_largest_halves([first, last]: [[u8; 16]; 2]) -> [u8; 64] {
    let mut largest = [0; 64];
    largest[..16].copy_from_slice(&first);
    largest[48..].copy_from_slice(&last);
    largest
}

/// The loads of `copy_from_guest` in `asm!`, so LLVM sees no read of guest memory it could widen, repeat or drop.
/// Each one reads the bytes at `p` that its name counts, and its caller proves them readable.
#[cfg(all(target_arch = "x86_64", not(miri)))]
mod guest_loads {
    use core::arch::asm;
    use core::arch::x86_64::{
        __m128i, __m256i, __m512i, _mm_and_si128, _mm_cmpeq_epi8, _mm_load_si128, _mm_max_epu8, _mm_movemask_epi8,
        _mm_or_si128, _mm_setzero_si128, _mm_subs_epu8, _mm256_and_si256, _mm256_load_si256, _mm256_max_epu8,
        _mm256_or_si256, _mm256_setzero_si256, _mm256_subs_epu8, _mm256_testz_si256, _mm512_and_si512,
        _mm512_load_si512, _mm512_max_epu8, _mm512_or_si512, _mm512_setzero_si512, _mm512_subs_epu8,
        _mm512_ternarylogic_epi64, _mm512_test_epi64_mask,
    };

    use super::{
        CacheAlignedElement, ElementCheck, ElementReader, ElementVisitor, ElementsRead, GuestArena,
        join_largest_halves, visit_with,
    };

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

    /// Whether the CPU has AVX-512F and BW with BF16 and VBMI2, a Zen 4, a Sapphire Rapids or a later core.
    // @PERF The Intel cores from Skylake-SP to Rocket Lake lower their clock for milliseconds after 512-bit
    // instructions. Cooper Lake has BF16 without VBMI2, and Ice Lake, Tiger Lake and Rocket Lake have VBMI2 without
    // BF16, so the pair leaves all of them on AVX. The std detection reads `cpuid` once and caches the flags.
    #[inline(always)]
    pub(super) fn has_full_clock_avx512() -> bool {
        is_x86_feature_detected!("avx512f")
            && is_x86_feature_detected!("avx512bw")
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

    /// Hands the elements to `visitor` one zmm register each.
    ///
    /// # Safety
    ///
    /// As `visit_with`, on a CPU where `has_full_clock_avx512` holds.
    #[target_feature(enable = "avx512f,avx512bw")]
    pub(super) unsafe fn visit_avx512<V: ElementVisitor>(
        arena: &GuestArena,
        first: *const u8,
        count: usize,
        check: &ElementCheck,
        out: &mut Vec<CacheAlignedElement>,
        visitor: &mut V,
    ) -> ElementsRead<V::Error> {
        // @SAFETY The caller proved the elements, `out` and the CPU
        unsafe { visit_with(Avx512Reader::new(first, check), arena, count, out, visitor) }
    }

    /// Hands the elements to `visitor` two ymm registers each.
    ///
    /// # Safety
    ///
    /// As `visit_with`, on a CPU with AVX2.
    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn visit_avx2<V: ElementVisitor>(
        arena: &GuestArena,
        first: *const u8,
        count: usize,
        check: &ElementCheck,
        out: &mut Vec<CacheAlignedElement>,
        visitor: &mut V,
    ) -> ElementsRead<V::Error> {
        // @SAFETY The caller proved the elements, `out` and the CPU
        unsafe { visit_with(Avx2Reader::new(first, check), arena, count, out, visitor) }
    }

    /// Hands the elements to `visitor` four xmm registers each.
    ///
    /// # Safety
    ///
    /// As `visit_with`.
    pub(super) unsafe fn visit_sse2<V: ElementVisitor>(
        arena: &GuestArena,
        first: *const u8,
        count: usize,
        check: &ElementCheck,
        out: &mut Vec<CacheAlignedElement>,
        visitor: &mut V,
    ) -> ElementsRead<V::Error> {
        // @SAFETY The caller proved the elements and `out`
        unsafe { visit_with(Sse2Reader::new(first, check), arena, count, out, visitor) }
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

    /// The reader of `visit_avx512`, one element in one zmm register.
    #[rustfmt::skip]
    struct Avx512Reader<'c> {
        first     : *const u8,
        check     : &'c ElementCheck,
        seen_bits : __m512i,
        largest   : __m512i,
        ordered   : __m512i,
    }

    impl<'c> Avx512Reader<'c> {
        #[target_feature(enable = "avx512f")]
        fn new(first: *const u8, check: &'c ElementCheck) -> Self {
            // @SAFETY `ElementCheck` is aligned to 64 bytes
            let ordered = unsafe { _mm512_load_si512(check.ordered_fields.as_ptr().cast()) };
            Self {
                first,
                check,
                seen_bits: _mm512_setzero_si512(),
                largest: _mm512_setzero_si512(),
                ordered,
            }
        }
    }

    impl ElementReader for Avx512Reader<'_> {
        #[target_feature(enable = "avx512f,avx512bw")]
        #[inline]
        unsafe fn read(&mut self, index: usize) -> CacheAlignedElement {
            let element: __m512i;
            // @SAFETY The caller proved the element readable
            unsafe {
                asm!(
                    "vmovdqu64 {e}, zmmword ptr [{p}]",
                    p = in(reg) self.first.add(index * 64),
                    e = out(zmm_reg) element,
                    options(nostack, readonly, preserves_flags),
                );
            }
            self.seen_bits = _mm512_or_si512(self.seen_bits, element);
            self.largest = _mm512_max_epu8(self.largest, _mm512_and_si512(element, self.ordered));
            // @SAFETY Both are 64 bytes, and any bytes make a valid `UiElement`
            unsafe { core::mem::transmute::<__m512i, CacheAlignedElement>(element) }
        }

        fn passes(&self) -> bool {
            // @SAFETY The reader exists only inside `visit_avx512`, on a CPU with AVX-512F and BW
            unsafe { passes_avx512(self.seen_bits, self.largest, self.check) }
        }

        fn largest(&self) -> [u8; 64] {
            // @SAFETY The register is 64 bytes in memory, and any bytes make a valid array
            unsafe { (&raw const self.largest).cast::<[u8; 64]>().read() }
        }
    }

    #[target_feature(enable = "avx512f,avx512bw")]
    fn passes_avx512(seen_bits: __m512i, largest: __m512i, check: &ElementCheck) -> bool {
        // @SAFETY `ElementCheck` is aligned to 64 bytes
        let (refused, highest) = unsafe {
            (
                _mm512_load_si512(check.refused_bits.as_ptr().cast()),
                _mm512_load_si512(check.highest_values.as_ptr().cast()),
            )
        };
        let over = _mm512_subs_epu8(largest, highest);
        let failed = _mm512_ternarylogic_epi64::<0xF8>(over, seen_bits, refused);
        _mm512_test_epi64_mask(failed, failed) == 0
    }

    /// The reader of `visit_avx2`, one element in two ymm registers.
    #[rustfmt::skip]
    struct Avx2Reader<'c> {
        first     : *const u8,
        check     : &'c ElementCheck,
        seen_bits : [__m256i; 2],
        largest   : [__m256i; 2],
        ordered   : [__m256i; 2],
    }

    impl<'c> Avx2Reader<'c> {
        #[target_feature(enable = "avx2")]
        fn new(first: *const u8, check: &'c ElementCheck) -> Self {
            let fields = check.ordered_fields.as_ptr();
            // @SAFETY `ElementCheck` is aligned to 64 bytes
            let ordered = unsafe {
                [
                    _mm256_load_si256(fields.cast()),
                    _mm256_load_si256(fields.add(32).cast()),
                ]
            };
            Self {
                first,
                check,
                seen_bits: [_mm256_setzero_si256(); 2],
                largest: [_mm256_setzero_si256(); 2],
                ordered,
            }
        }
    }

    impl ElementReader for Avx2Reader<'_> {
        #[target_feature(enable = "avx2")]
        #[inline]
        unsafe fn read(&mut self, index: usize) -> CacheAlignedElement {
            let (a, b): (__m256i, __m256i);
            // @SAFETY The caller proved the element readable
            unsafe {
                asm!(
                    "vmovdqu {a}, ymmword ptr [{p}]",
                    "vmovdqu {b}, ymmword ptr [{p} + 32]",
                    p = in(reg) self.first.add(index * 64),
                    a = out(ymm_reg) a,
                    b = out(ymm_reg) b,
                    options(nostack, readonly, preserves_flags),
                );
            }
            self.seen_bits = [
                _mm256_or_si256(self.seen_bits[0], a),
                _mm256_or_si256(self.seen_bits[1], b),
            ];
            self.largest = [
                _mm256_max_epu8(self.largest[0], _mm256_and_si256(a, self.ordered[0])),
                _mm256_max_epu8(self.largest[1], _mm256_and_si256(b, self.ordered[1])),
            ];
            // @SAFETY Both are 64 bytes, and any bytes make a valid `UiElement`
            unsafe { core::mem::transmute::<[__m256i; 2], CacheAlignedElement>([a, b]) }
        }

        fn passes(&self) -> bool {
            // @SAFETY The reader exists only inside `visit_avx2`, on a CPU with AVX2
            unsafe { passes_avx2(self.seen_bits, self.largest, self.check) }
        }

        fn largest(&self) -> [u8; 64] {
            // @SAFETY The two registers are 64 bytes in memory in order, and any bytes make a valid array
            unsafe { (&raw const self.largest).cast::<[u8; 64]>().read() }
        }
    }

    #[target_feature(enable = "avx2")]
    fn passes_avx2(seen_bits: [__m256i; 2], largest: [__m256i; 2], check: &ElementCheck) -> bool {
        let row = |bytes: &[u8; 64], at: usize| {
            // @SAFETY `ElementCheck` is aligned to 64 bytes, and `at` is 0 or 32
            unsafe { _mm256_load_si256(bytes.as_ptr().add(at).cast()) }
        };
        let failed = |half: usize| {
            let at = half * 32;
            _mm256_or_si256(
                _mm256_and_si256(seen_bits[half], row(&check.refused_bits, at)),
                _mm256_subs_epu8(largest[half], row(&check.highest_values, at)),
            )
        };
        let failed = _mm256_or_si256(failed(0), failed(1));
        _mm256_testz_si256(failed, failed) == 1
    }

    /// The reader of `visit_sse2`, one element in four xmm registers. `ElementCheck::new` keeps refused bits out of the
    /// second register and ordered fields out of the second and the third, so the reader checks the others.
    #[rustfmt::skip]
    struct Sse2Reader<'c> {
        first     : *const u8,
        check     : &'c ElementCheck,
        seen_bits : [__m128i; 3],
        largest   : [__m128i; 2],
        ordered   : [__m128i; 2],
    }

    impl<'c> Sse2Reader<'c> {
        fn new(first: *const u8, check: &'c ElementCheck) -> Self {
            let fields = check.ordered_fields.as_ptr();
            // @SAFETY `ElementCheck` is aligned to 64 bytes, and x86_64 always has SSE2
            unsafe {
                Self {
                    first,
                    check,
                    seen_bits: [_mm_setzero_si128(); 3],
                    largest: [_mm_setzero_si128(); 2],
                    ordered: [_mm_load_si128(fields.cast()), _mm_load_si128(fields.add(48).cast())],
                }
            }
        }
    }

    impl ElementReader for Sse2Reader<'_> {
        #[inline(always)]
        unsafe fn read(&mut self, index: usize) -> CacheAlignedElement {
            // @SAFETY The caller proved the element readable, x86_64 always has SSE2, and any bytes make a valid
            // `UiElement`
            unsafe {
                let [a, b, c, d] = load64(self.first.add(index * 64));
                self.seen_bits = [
                    _mm_or_si128(self.seen_bits[0], a),
                    _mm_or_si128(self.seen_bits[1], c),
                    _mm_or_si128(self.seen_bits[2], d),
                ];
                self.largest = [
                    _mm_max_epu8(self.largest[0], _mm_and_si128(a, self.ordered[0])),
                    _mm_max_epu8(self.largest[1], _mm_and_si128(d, self.ordered[1])),
                ];
                core::mem::transmute::<[__m128i; 4], CacheAlignedElement>([a, b, c, d])
            }
        }

        fn passes(&self) -> bool {
            let check = self.check;
            let row = |bytes: &[u8; 64], at: usize| {
                // @SAFETY `ElementCheck` is aligned to 64 bytes, and `at` is a multiple of 16 below 64
                unsafe { _mm_load_si128(bytes.as_ptr().add(at).cast()) }
            };
            // @SAFETY x86_64 always has SSE2
            unsafe {
                let refused = _mm_or_si128(
                    _mm_and_si128(self.seen_bits[0], row(&check.refused_bits, 0)),
                    _mm_or_si128(
                        _mm_and_si128(self.seen_bits[1], row(&check.refused_bits, 32)),
                        _mm_and_si128(self.seen_bits[2], row(&check.refused_bits, 48)),
                    ),
                );
                let over = _mm_or_si128(
                    _mm_subs_epu8(self.largest[0], row(&check.highest_values, 0)),
                    _mm_subs_epu8(self.largest[1], row(&check.highest_values, 48)),
                );
                let failed = _mm_or_si128(refused, over);
                _mm_movemask_epi8(_mm_cmpeq_epi8(failed, _mm_setzero_si128())) == 0xFFFF
            }
        }

        fn largest(&self) -> [u8; 64] {
            // @SAFETY Each register is 16 bytes in memory, and any bytes make a valid array
            join_largest_halves(unsafe { (&raw const self.largest).cast::<[[u8; 16]; 2]>().read() })
        }
    }
}

/// The loads of `copy_from_guest` in `asm!` over NEON registers, so LLVM sees no read of guest memory it could widen,
/// repeat or drop.
/// Each one reads the bytes at `p` that its name counts, and its caller proves them readable.
#[cfg(all(target_arch = "aarch64", not(miri)))]
mod guest_loads {
    use core::arch::aarch64::{uint8x16_t, vandq_u8, vdupq_n_u8, vld1q_u8, vmaxq_u8, vmaxvq_u8, vorrq_u8, vqsubq_u8};
    use core::arch::asm;

    use super::{
        CacheAlignedElement, ElementCheck, ElementReader, ElementVisitor, ElementsRead, GuestArena,
        join_largest_halves, visit_with,
    };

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
    /// Hands the elements to `visitor` four q registers each.
    ///
    /// # Safety
    ///
    /// As `visit_with`.
    pub(super) unsafe fn visit_neon<V: ElementVisitor>(
        arena: &GuestArena,
        first: *const u8,
        count: usize,
        check: &ElementCheck,
        out: &mut Vec<CacheAlignedElement>,
        visitor: &mut V,
    ) -> ElementsRead<V::Error> {
        // @SAFETY The caller proved the elements and `out`
        unsafe { visit_with(NeonReader::new(first, check), arena, count, out, visitor) }
    }

    /// The reader of `visit_neon`, one element in four q registers. `ElementCheck::new` keeps refused bits out of the
    /// second register and ordered fields out of the second and the third, so the reader checks the others.
    #[rustfmt::skip]
    struct NeonReader<'c> {
        first     : *const u8,
        check     : &'c ElementCheck,
        seen_bits : [uint8x16_t; 3],
        largest   : [uint8x16_t; 2],
        ordered   : [uint8x16_t; 2],
    }

    impl<'c> NeonReader<'c> {
        fn new(first: *const u8, check: &'c ElementCheck) -> Self {
            let fields = check.ordered_fields.as_ptr();
            // @SAFETY Both rows lie inside `ordered_fields`, and aarch64 always has NEON
            unsafe {
                Self {
                    first,
                    check,
                    seen_bits: [vdupq_n_u8(0); 3],
                    largest: [vdupq_n_u8(0); 2],
                    ordered: [vld1q_u8(fields), vld1q_u8(fields.add(48))],
                }
            }
        }
    }

    impl ElementReader for NeonReader<'_> {
        #[inline(always)]
        unsafe fn read(&mut self, index: usize) -> CacheAlignedElement {
            // @SAFETY The caller proved the element readable, aarch64 always has NEON, and any bytes make a valid
            // `UiElement`
            unsafe {
                let [a, b, c, d] = load64(self.first.add(index * 64));
                self.seen_bits = [
                    vorrq_u8(self.seen_bits[0], a),
                    vorrq_u8(self.seen_bits[1], c),
                    vorrq_u8(self.seen_bits[2], d),
                ];
                self.largest = [
                    vmaxq_u8(self.largest[0], vandq_u8(a, self.ordered[0])),
                    vmaxq_u8(self.largest[1], vandq_u8(d, self.ordered[1])),
                ];
                core::mem::transmute::<[uint8x16_t; 4], CacheAlignedElement>([a, b, c, d])
            }
        }

        fn passes(&self) -> bool {
            let check = self.check;
            // @SAFETY Every row lies inside its 64 bytes, and aarch64 always has NEON
            unsafe {
                let row = |bytes: &[u8; 64], at: usize| vld1q_u8(bytes.as_ptr().add(at));
                let refused = vorrq_u8(
                    vandq_u8(self.seen_bits[0], row(&check.refused_bits, 0)),
                    vorrq_u8(
                        vandq_u8(self.seen_bits[1], row(&check.refused_bits, 32)),
                        vandq_u8(self.seen_bits[2], row(&check.refused_bits, 48)),
                    ),
                );
                let over = vorrq_u8(
                    vqsubq_u8(self.largest[0], row(&check.highest_values, 0)),
                    vqsubq_u8(self.largest[1], row(&check.highest_values, 48)),
                );
                vmaxvq_u8(vorrq_u8(refused, over)) == 0
            }
        }

        fn largest(&self) -> [u8; 64] {
            // @SAFETY Each register is 16 bytes in memory, and any bytes make a valid array
            join_largest_halves(unsafe { (&raw const self.largest).cast::<[[u8; 16]; 2]>().read() })
        }
    }
}

#[cfg(all(windows, not(miri)))]
mod os {
    use core::ptr::NonNull;
    use std::io;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        VirtualProtect,
    };

    pub(super) fn reserve(len: usize) -> io::Result<NonNull<u8>> {
        // @SAFETY A fresh `MEM_RESERVE` at an OS-chosen address touches no existing memory.
        let ptr = unsafe { VirtualAlloc(core::ptr::null(), len, MEM_RESERVE, PAGE_NOACCESS) };
        NonNull::new(ptr.cast()).ok_or_else(io::Error::last_os_error)
    }

    pub(super) unsafe fn commit_rw(address: *mut u8, len: usize) -> io::Result<()> {
        // @SAFETY The caller guarantees `[address, address + len)` is inside our own reservation.
        let ptr = unsafe { VirtualAlloc(address.cast(), len, MEM_COMMIT, PAGE_READWRITE) };
        if ptr.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub(super) unsafe fn protect_readonly(address: *mut u8, len: usize) -> io::Result<()> {
        let mut old = 0;
        // @SAFETY The caller guarantees `[address, address + len)` is committed inside our reservation.
        let ok = unsafe { VirtualProtect(address.cast(), len, PAGE_READONLY, &mut old) };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub(super) unsafe fn release(alloc_base: *mut u8, _len: usize) -> bool {
        // @SAFETY `MEM_RELEASE` takes the original `VirtualAlloc` base and `dwSize == 0`.
        unsafe { VirtualFree(alloc_base.cast(), 0, MEM_RELEASE) != 0 }
    }

    #[cfg(target_arch = "x86_64")]
    pub(super) mod native_code {
        use std::io;
        use std::sync::OnceLock;

        use windows_sys::Win32::Foundation::EXCEPTION_ACCESS_VIOLATION;
        use windows_sys::Win32::System::Diagnostics::Debug::{
            AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
            FlushInstructionCache,
        };
        use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READ, VirtualProtect};
        use windows_sys::Win32::System::Threading::GetCurrentProcess;

        use crate::sandbox::jit::{FAULT_EXIT_PC, claim_fault};

        static FAULT_HANDLER_INSTALLED: OnceLock<bool> = OnceLock::new();

        pub(in crate::sandbox) unsafe fn protect_executable(address: *mut u8, len: usize) -> io::Result<()> {
            let mut old = 0;
            // @SAFETY Caller guarantees `[address, address + len)` is committed inside our reservation
            let is_executable = unsafe { VirtualProtect(address.cast(), len, PAGE_EXECUTE_READ, &mut old) } != 0;
            if is_executable && unsafe { FlushInstructionCache(GetCurrentProcess(), address.cast(), len) } != 0 {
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
            let (record, context) = unsafe { (&*(*info).ExceptionRecord, &mut *(*info).ContextRecord) };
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
        use windows_sys::Win32::System::Memory::{MEM_FREE, MEMORY_BASIC_INFORMATION, VirtualQuery};

        // @SAFETY `VirtualQuery` only inspects the address space and writes into `info`.
        let info = unsafe {
            let mut info: MEMORY_BASIC_INFORMATION = core::mem::zeroed();
            VirtualQuery(addr.cast(), &mut info, size_of::<MEMORY_BASIC_INFORMATION>());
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

#[cfg(all(unix, not(miri)))]
mod os {
    use core::ptr::NonNull;
    use std::io;

    pub(super) fn reserve(len: usize) -> io::Result<NonNull<u8>> {
        // @SAFETY A fresh anonymous `PROT_NONE` mapping at an OS-chosen address touches no existing memory, and
        // `MAP_NORESERVE` keeps the 4 GB out of the commit charge.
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

    pub(super) unsafe fn commit_rw(address: *mut u8, len: usize) -> io::Result<()> {
        // @SAFETY The caller guarantees `[address, address + len)` is page-aligned inside our own mapping.
        unsafe { protect(address, len, libc::PROT_READ | libc::PROT_WRITE) }
    }

    pub(super) unsafe fn protect_readonly(address: *mut u8, len: usize) -> io::Result<()> {
        // @SAFETY The caller guarantees `[address, address + len)` is page-aligned inside our own mapping.
        unsafe { protect(address, len, libc::PROT_READ) }
    }

    unsafe fn protect(address: *mut u8, len: usize, prot: libc::c_int) -> io::Result<()> {
        // @SAFETY The caller guarantees `[address, address + len)` is page-aligned inside our own mapping.
        let rc = unsafe { libc::mprotect(address.cast(), len, prot) };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub(super) unsafe fn release(alloc_base: *mut u8, len: usize) -> bool {
        // @SAFETY `[alloc_base, alloc_base + len)` is exactly the mapping `reserve` returned.
        unsafe { libc::munmap(alloc_base.cast(), len) == 0 }
    }

    #[cfg(target_arch = "x86_64")]
    pub(super) mod native_code {
        use core::cell::Cell;
        use core::sync::atomic::{AtomicPtr, Ordering};
        use std::io;
        use std::sync::{Mutex, PoisonError};

        use crate::sandbox::jit::{FAULT_EXIT_PC, claim_fault};

        type SignalAction = unsafe extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut libc::c_void);
        type SignalHandler = unsafe extern "C" fn(libc::c_int);

        const SEGV_MAPERR: libc::c_int = 1;
        const SEGV_ACCERR: libc::c_int = 2;

        static PREVIOUS_SEGV_ACTION: AtomicPtr<libc::sigaction> = AtomicPtr::new(core::ptr::null_mut());
        static INSTALL_LOCK: Mutex<()> = Mutex::new(());

        thread_local! {
            static IS_CHAINING: Cell<bool> = const { Cell::new(false) };
        }

        pub(in crate::sandbox) unsafe fn protect_executable(address: *mut u8, len: usize) -> io::Result<()> {
            // @SAFETY Caller guarantees `[address, address + len)` is page aligned inside our mapping
            unsafe { super::protect(address, len, libc::PROT_READ | libc::PROT_EXEC) }
        }

        pub(in crate::sandbox) fn install_fault_handler() -> bool {
            let _lock = INSTALL_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
            put_handler_in_front()
        }

        pub(in crate::sandbox) fn restore_fault_handler() {
            let _lock = INSTALL_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
            if !PREVIOUS_SEGV_ACTION.load(Ordering::Acquire).is_null() {
                put_handler_in_front();
            }
        }

        fn put_handler_in_front() -> bool {
            // @SAFETY An all zero sigaction is an empty action with an empty mask, and the handler matches the
            // `SA_SIGINFO` signature
            let mut action: libc::sigaction = unsafe { core::mem::zeroed() };
            action.sa_sigaction = redirect_native_fault as SignalAction as libc::sighandler_t;
            action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
            let mut replaced: libc::sigaction = unsafe { core::mem::zeroed() };
            if unsafe { libc::sigaction(libc::SIGSEGV, &action, &mut replaced) } != 0 {
                return false;
            }
            if replaced.sa_sigaction != action.sa_sigaction {
                PREVIOUS_SEGV_ACTION.store(Box::into_raw(Box::new(replaced)), Ordering::Release);
            }
            true
        }

        fn is_default_action(signal: libc::c_int) -> bool {
            // @SAFETY `sigaction` with a null new action only reads the current one, and it is async signal safe
            let mut current: libc::sigaction = unsafe { core::mem::zeroed() };
            unsafe {
                libc::sigaction(signal, core::ptr::null(), &mut current) == 0 && current.sa_sigaction == libc::SIG_DFL
            }
        }

        unsafe extern "C" fn redirect_native_fault(
            signal: libc::c_int,
            info: *mut libc::siginfo_t,
            context: *mut libc::c_void,
        ) {
            // @SAFETY With `SA_SIGINFO` the kernel passes a siginfo_t and a ucontext_t that stay valid until the handler returns
            let (code, address) = unsafe { ((*info).si_code, (*info).si_addr().addr()) };
            let gregs = unsafe { &mut (*context.cast::<libc::ucontext_t>()).uc_mcontext.gregs };
            let ip = gregs[libc::REG_RIP as usize] as usize;
            if matches!(code, SEGV_MAPERR | SEGV_ACCERR)
                && let Some(epilogue) = claim_fault(ip, address)
            {
                gregs[libc::REG_RAX as usize] = FAULT_EXIT_PC as libc::greg_t;
                gregs[libc::REG_RDX as usize] = ip as libc::greg_t;
                gregs[libc::REG_RIP as usize] = epilogue as libc::greg_t;
                return;
            }
            // A handler that a layer or driver put over ours and that chains back to it reaches here a second time,
            // and that pass ends the chain
            // @SAFETY A non null pointer is an action that `put_handler_in_front` leaked for the life of the process
            let previous = unsafe { PREVIOUS_SEGV_ACTION.load(Ordering::Acquire).as_ref() }
                .filter(|p| !IS_CHAINING.get() && !matches!(p.sa_sigaction, libc::SIG_DFL | libc::SIG_IGN));
            match previous {
                // @SAFETY `signal` with `SIG_DFL` is async signal safe
                None => unsafe {
                    libc::signal(signal, libc::SIG_DFL);
                },
                Some(p) => {
                    IS_CHAINING.set(true);
                    // @SAFETY `sa_sigaction` holds the previous handler, which takes three arguments exactly when
                    // `SA_SIGINFO` is set
                    let handler = core::ptr::with_exposed_provenance::<()>(p.sa_sigaction);
                    if p.sa_flags & libc::SA_SIGINFO != 0 {
                        unsafe { core::mem::transmute::<*const (), SignalAction>(handler)(signal, info, context) }
                    } else {
                        unsafe { core::mem::transmute::<*const (), SignalHandler>(handler)(signal) }
                    }
                    IS_CHAINING.set(false);
                }
            }
            // A sent signal (`si_code <= 0`) has no instruction that faults again, so the default action that this
            // handler or the previous one put back takes effect only through `raise`
            if code <= 0 && is_default_action(signal) {
                // @SAFETY `raise` is async signal safe, and the signal stays blocked until this handler returns
                unsafe { libc::raise(signal) };
            }
        }
    }

    #[cfg(test)]
    pub(super) fn query(address: *const u8) -> super::Protection {
        use super::Protection;

        let address = address as usize;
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
            if (lo..hi).contains(&address) {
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

#[cfg(miri)]
mod os {
    use core::ptr::NonNull;
    use std::alloc::{self, Layout};
    use std::io;

    use nak_abi::nak_file::OS_PAGE_BYTES;

    pub(super) fn reserve(len: usize) -> io::Result<NonNull<u8>> {
        let layout = find_layout(len)?;
        // @SAFETY `layout` has the nonzero size of a reservation
        NonNull::new(unsafe { alloc::alloc_zeroed(layout) }).ok_or_else(|| io::ErrorKind::OutOfMemory.into())
    }

    pub(super) unsafe fn commit_rw(_address: *mut u8, _len: usize) -> io::Result<()> {
        Ok(())
    }

    pub(super) unsafe fn protect_readonly(_address: *mut u8, _len: usize) -> io::Result<()> {
        Ok(())
    }

    pub(super) unsafe fn release(alloc_base: *mut u8, len: usize) -> bool {
        let Ok(layout) = find_layout(len) else {
            return false;
        };
        // @SAFETY `alloc_base` is the allocation `reserve` made with the same `len`
        unsafe { alloc::dealloc(alloc_base, layout) };
        true
    }

    fn find_layout(len: usize) -> io::Result<Layout> {
        match Layout::from_size_align(len, OS_PAGE_BYTES as usize) {
            Ok(layout) if len > 0 => Ok(layout),
            _ => Err(io::ErrorKind::InvalidInput.into()),
        }
    }

    #[cfg(target_arch = "x86_64")]
    pub(super) mod native_code {
        use std::io;

        pub(in crate::sandbox) unsafe fn protect_executable(_address: *mut u8, _len: usize) -> io::Result<()> {
            Err(io::ErrorKind::Unsupported.into())
        }

        pub(in crate::sandbox) fn install_fault_handler() -> bool {
            false
        }
    }
}

#[cfg(any(test, fuzzing))]
impl<'a> GuestArena<'a> {
    #[expect(
        clippy::expect_used,
        reason = "a test or a fuzz body builds the arena from a header it wrote"
    )]
    pub(crate) fn from_slice(bytes: &'a [u8], header: &nak_abi::nak_file::NakHeader) -> Self {
        let layout = SectionLayout::from_header(header).expect("valid test header");
        let heap_end = (layout.heap_offset as usize) + (layout.heap_size as usize);
        assert!(heap_end <= bytes.len(), "the test buffer must reach heap_end");
        assert!(
            bytes.as_ptr().addr().is_multiple_of(align_of::<FrameContext>()),
            "the test buffer must be 64-byte aligned like a page-aligned Arena"
        );
        Self {
            base: NonNull::from(bytes).cast(),
            layout,
            host_input_bytes: 0,
            _mem: PhantomData,
        }
    }

    /// The view of a frame whose Host wrote an input region of `host_input_bytes`.
    pub(crate) fn with_host_input_bytes(self, host_input_bytes: u32) -> Self {
        Self {
            host_input_bytes,
            ..self
        }
    }

    /// The bytes `append_slice` copies, read in place for a test that compares guest memory.
    #[cfg(test)]
    pub(crate) fn slice(&self, offset: u32, len: u32, frame_bytes_used: u32) -> Option<&'a [u8]> {
        let readable_tail = self.calculate_readable_tail(frame_bytes_used);
        let src = self.find_readable(offset, len, readable_tail)?;
        // @SAFETY The range lies inside one committed section and the borrow keeps the guest from running while the slice lives
        Some(unsafe { core::slice::from_raw_parts(src, len as usize) })
    }
}

/// Page protection actually enforced by the OS MMU (Layer 2), queried only by tests.
#[cfg(all(test, not(miri)))]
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
    use crate::encoded_images::EncodedImages;
    use crate::gpu_primitive::{GpuPrimitive, PRIM_KIND_GLYPH_GRAY};
    use crate::layout::DeterministicFonts;
    use crate::layout::tests::PRIMITIVE_CAPACITY;
    use crate::layout::{ClipRect, LayoutSolver};
    use crate::measure::measure;
    use nak_abi::element::CONTAINER_COL;
    use nak_abi::frame::FRAME_HOVER_IDS;
    use nak_abi::nak_file::ARENA_CODE_OFFSET;
    use nak_pack::viewer::read_viewer_image;
    use nak_pack::{build_rotated_key_file, parse_publisher_key_file};

    const MEASURED_SANDBOXES: u64 = 1_000;

    // Catches an image of another file that passes with the public key of the viewer as its only key, the first of its chain,
    // the one that signs today or one between them, and an image of another key that passes as the viewer
    #[test]
    fn only_the_image_inside_the_program_passes_with_the_key_of_the_viewer() {
        let viewer = *include_bytes!("../../nak-pack/viewer/viewer.seed");
        let plain = sign_code(&[NOP]);
        for seeds in [
            vec![viewer],
            vec![viewer, TEST_KEY],
            vec![TEST_KEY, viewer, [0x52; 32]],
            vec![TEST_KEY, viewer],
        ] {
            let mut key = parse_publisher_key_file(&seeds[0]).unwrap();
            for seed in &seeds[1..] {
                key = parse_publisher_key_file(&build_rotated_key_file(&key, seed).unwrap()).unwrap();
            }
            let image = rotate_image(&plain, &key);
            assert_eq!(verify_nak(&image).err(), Some(NakVerifyError::LocalViewerKey));
            assert_eq!(verify_viewer(&image).is_ok(), seeds == [viewer]);
        }
        assert!(verify_nak(&plain).is_ok());
        assert!(verify_viewer(&plain).is_err());
        assert!(verify_viewer(&read_viewer_image()).is_ok());
    }

    /// Layer 2: protection the OS MMU enforces at `arena_base + offset` (negative = Lower Guard).
    #[cfg(not(miri))]
    fn query_host_protection(sandbox: &MmuSandbox, offset: i64) -> Protection {
        os::query(sandbox.arena_base.as_ptr().wrapping_offset(offset as isize))
    }

    #[test]
    #[cfg(not(miri))]
    fn mmu_sandbox_isolates_sections_guards_and_commits_empty_optional_sections() {
        const NOP: [u8; 4] = [0x13, 0, 0, 0];

        // Zero-length .rodata / .data / .bss / heap must not reach `VirtualAlloc(.., 0, ..)`. Unix `mprotect` accepts
        // a zero length, so only Windows proves the guard.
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
        assert_eq!(mem.load::<4>(l.rodata_offset + OS_PAGE_BYTES - 4), Ok([0; 4]));
        assert_eq!(mem.store(l.data_offset + OS_PAGE_BYTES - 4, [0; 4]), Ok(()));

        let mav = |address: u32, size: u32, is_write: bool| {
            Some(SandboxTrap::MemoryAccessViolation {
                address,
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
            ((ARENA_BYTES + GUARD_BYTES) as i64 - 1, NoAccess, "Upper Guard end"),
        ];
        for (offset, expected, name) in layer2 {
            assert_eq!(query_host_protection(&mem, offset), expected, "{name} at {offset:#x}");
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
                parent_index: u32::MAX,
                layout_flags: CONTAINER_COL,
                bg_color: 0x1111_1BFF,
                ..Default::default()
            },
            UiElement {
                parent_index: 0,
                text_offset: l.rodata_offset,
                text_len: text.len() as u32,
                font_size: 10,
                text_color: 0xFFFF_FFFF,
                ..Default::default()
            },
        ];
        let child_bg_color =
            (FRAME_ELEMENTS_OFFSET as usize + size_of::<UiElement>() + offset_of!(UiElement, bg_color)) as i32;
        // Copies both templates from `.data` into the element array and stores the `heap_offset` read from `a0` into
        // the child's `bg_color`.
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
        assert_eq!(instance.run_render(stale, &[]), Ok(4 + 6 * template_words + 4));

        let arena = instance.view();
        assert_eq!(
            arena.read_frame_context(),
            FrameContext {
                viewport_width: u16::MAX,
                viewport_height: u16::MAX,
                scale_permille: u16::MAX,
                modifiers: u16::MAX,
                pointer_x: -1,
                pointer_y: -1,
                input_flags: u32::MAX,
                pressed_id: u64::MAX,
                clicked_id: u64::MAX,
                focused_id: u64::MAX,
                timestamp_us: u64::MAX,
                hover_ids: [u64::MAX; FRAME_HOVER_IDS],
                route_offset: u32::MAX,
                route_len: u32::MAX,
                events_offset: u32::MAX,
                events_count: u32::MAX,
                watch_offset: u32::MAX,
                watch_count: u32::MAX,
                cqe_offset: u32::MAX,
                cqe_count: u32::MAX,
                scancodes_down: [u64::MAX; 4],
                wall_clock_ms: u64::MAX,
                env_flags: u16::MAX,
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
        solver
            .capture_and_validate_pass0(
                &arena,
                [stale.viewport_width, stale.viewport_height],
                &mut EncodedImages::default(),
            )
            .unwrap();
        assert_eq!(solver.elements()[0], templates[0]);
        assert_eq!(
            solver.elements()[1],
            UiElement {
                bg_color: l.heap_offset,
                ..templates[1]
            },
            "the guest must see the Host's heap_offset, never the caller's"
        );
        assert_eq!(arena.slice(l.rodata_offset, text.len() as u32, 0), Some(&text[..]));

        let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        let solved = solver.solve(
            ClipRect::from_viewport(0, 0, 800, 600),
            &crate::scroll::ScrollStates::default(),
            0,
            0,
            0,
            None,
            None,
            &mut DeterministicFonts::default(),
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

    // Catches an element reader of this CPU that misses a refused bit or a value above its highest in some byte, refuses
    // a byte it should pass, hands back another largest value of an ordered field than the elements hold, or stores or
    // hands on an element other than the one it loaded.
    #[cfg(all(any(target_arch = "x86_64", target_arch = "aarch64"), not(miri)))]
    #[test]
    fn every_element_reader_checks_each_byte_like_the_scalar_check() {
        struct RecordingVisitor(Vec<UiElement>);

        impl ElementVisitor for RecordingVisitor {
            type Error = ();

            fn start(&mut self, count: usize) {
                self.0.clear();
                self.0.reserve(count);
            }

            fn visit(&mut self, _: &GuestArena, _: usize, element: &mut UiElement) -> Result<(), ()> {
                self.0.push(*element);
                Ok(())
            }
        }

        type Visit = unsafe fn(
            &GuestArena,
            *const u8,
            usize,
            &ElementCheck,
            &mut Vec<CacheAlignedElement>,
            &mut RecordingVisitor,
        ) -> ElementsRead<()>;

        let mut refused = [0; 64];
        let mut ordered = [0; 64];
        let mut highest = [0; 64];
        for at in (0..16).chain(32..64) {
            refused[at] = 0x80;
        }
        for at in (0..16).chain(48..64) {
            ordered[at] = 0x0C;
            highest[at] = 0x08;
        }
        let check = ElementCheck::new(refused, ordered, highest);
        let header = test_header(4, 0, 0);
        let layout = SectionLayout::from_header(&header).unwrap();
        let arena_len = (layout.heap_offset + layout.heap_size) as usize;
        let memory = vec![CacheAlignedElement::default(); arena_len.div_ceil(64)];
        let arena = GuestArena::from_slice(bytemuck::cast_slice(&memory), &header);
        #[cfg(target_arch = "x86_64")]
        let visits = {
            let mut visits: Vec<(&str, Visit)> = vec![("sse2", guest_loads::visit_sse2)];
            if is_x86_feature_detected!("avx2") {
                visits.push(("avx2", guest_loads::visit_avx2));
            }
            if guest_loads::has_full_clock_avx512() {
                visits.push(("avx512", guest_loads::visit_avx512));
            }
            visits
        };
        #[cfg(target_arch = "aarch64")]
        let visits: Vec<(&str, Visit)> = vec![("neon", guest_loads::visit_neon)];
        let base = CacheAlignedElement(bytemuck::cast([0x05u8; 64]));
        for at in 0..64 {
            for value in [0x05, 0x09, 0x0D, 0x85] {
                let mut odd = base;
                bytemuck::bytes_of_mut(&mut odd.0)[at] = value;
                let source = [base, odd, base];
                let expected = source.iter().all(|element| check.passes(&element.0));
                let mut expected_largest = [0u8; 64];
                for element in &source {
                    let bytes = bytemuck::bytes_of(&element.0);
                    for (k, largest) in expected_largest.iter_mut().enumerate() {
                        *largest = (*largest).max(bytes[k] & ordered[k]);
                    }
                }
                for &(name, visit) in &visits {
                    let mut out = Vec::with_capacity(source.len());
                    let mut visitor = RecordingVisitor(Vec::new());
                    visitor.start(source.len());
                    // @SAFETY The three elements lie inside `source`, `out` has room for them, and each reader is listed
                    // only where the CPU has its instructions
                    let read = unsafe {
                        visit(
                            &arena,
                            source.as_ptr().cast(),
                            source.len(),
                            &check,
                            &mut out,
                            &mut visitor,
                        )
                    };
                    let ElementsRead::Visited { is_supported, largest } = read else {
                        panic!("{name}: the visitor failed no element");
                    };
                    assert_eq!(is_supported, expected, "{name}: byte {at} at {value:#04x}");
                    assert_eq!(largest, expected_largest, "{name}: largest, byte {at} at {value:#04x}");
                    let stored: Vec<UiElement> = out.iter().map(|element| element.0).collect();
                    let loaded: Vec<UiElement> = source.iter().map(|element| element.0).collect();
                    assert_eq!(stored, loaded, "{name}: the stored elements");
                    assert_eq!(visitor.0, loaded, "{name}: the visited elements");
                }
            }
        }
    }

    // Catches a copy that drops, repeats or shifts a byte at a size class boundary of the loads of copy_from_guest or of
    // a block loop of the AVX loads, or writes a byte outside its destination.
    #[test]
    fn copy_from_guest_copies_every_length_exactly_and_writes_nothing_around_it() {
        let ladder = 0..=4 * 64;
        let wide_threshold = 4000..=4400;
        assert_copies(copy_from_guest, ladder.chain(wide_threshold));
        #[cfg(all(target_arch = "x86_64", not(miri)))]
        {
            if is_x86_feature_detected!("avx") {
                assert_copies(guest_loads::copy_blocks_avx, 128..=1100);
            }
            if is_x86_feature_detected!("avx512f") {
                assert_copies(guest_loads::copy_blocks_avx512, 256..=1300);
            }
        }
    }

    fn assert_copies(copy: unsafe fn(*mut u8, *const u8, usize), lens: impl Iterator<Item = usize>) {
        const GUARD: u8 = 0xAA;
        const MARGIN: usize = 16;
        let source: Vec<u8> = (0..4500u32).map(|byte| (byte * 0x9D + 7) as u8).collect();
        for len in lens {
            for start in 0..MARGIN {
                let mut destination = vec![GUARD; MARGIN + len + MARGIN];
                // @SAFETY Both ranges lie inside their vectors, and the caller passes a wide copy only where the CPU has it
                unsafe { copy(destination[MARGIN..].as_mut_ptr(), source[start..].as_ptr(), len) };
                let (head, rest) = destination.split_at(MARGIN);
                let (body, tail) = rest.split_at(len);
                assert_eq!(body, &source[start..start + len], "{len} bytes from offset {start}");
                assert!(
                    head.iter().chain(tail).all(|&byte| byte == GUARD),
                    "{len} bytes from offset {start}"
                );
            }
        }
    }

    // Catches a fault that a later run_render forgets, and a later run_render that runs the guest again before it
    // returns the fault.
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
        assert_eq!(instance.run_render(FrameContext::default(), &[]), fault);
        assert_eq!(instance.run_render(FrameContext::default(), &[]), fault);
        let runs = instance.view().slice(l.data_offset, 4, 0);
        assert_eq!(runs, Some(&1u32.to_le_bytes()[..]));
    }

    // Catches a walk of the callers at a fault that follows a loop of frame records the guest wrote, takes a record from
    // outside the stack, below the stack pointer or at a misaligned frame, counts a return address that follows a jump
    // without a link or an illegal JALR, drops a leaf call that entered the faulting code, keeps the ra of a call that
    // returned before the fault or that the first record repeats, or differs between the engines.
    #[test]
    fn a_forged_frame_chain_keeps_only_the_calls_that_entered_the_fault_on_both_engines() {
        const CODE_WORDS: u32 = 26;
        const RECORDS_BYTES: u32 = 64;
        let header = test_header(4 * CODE_WORDS, 0, RECORDS_BYTES);
        let l = SectionLayout::from_header(&header).unwrap();
        let at = |index: u32| ARENA_CODE_OFFSET + 4 * index;
        let (fault_pc, jump_pc, high_call_pc, low_call_pc, bad_jalr_pc, ret_pc) =
            (at(20), at(21), at(22), at(23), at(24), at(25));
        let stack = [i(ADDI, T1, SP, 0), NOP];
        let data = li(T1, l.data_offset);
        let frame_at_32 = i(ADDI, FP, T1, 32);
        let without_frame = i(ADDI, FP, ZERO, 0);
        let run = |record_return: u32, ra: u32, base: [u32; 2], frame: u32, before_fault: u32| {
            let [record_high, record_low] = li(T0, record_return);
            let [ra_high, ra_low] = li(RA, ra);
            let [ret_high, ret_low] = li(T3, ret_pc);
            let code = [
                i(ADDI, SP, SP, -(RECORDS_BYTES as i32)),
                record_high,
                record_low,
                ra_high,
                ra_low,
                base[0],
                base[1],
                frame,
                i(ADDI, T2, T1, 64),
                s(SW, T1, T2, 24),
                s(SW, T1, T0, 28),
                s(SW, T1, T2, 56),
                s(SW, T1, T0, 60),
                s(SW, SP, T2, -8),
                s(SW, SP, T0, -4),
                s(SW, SP, T2, 4),
                s(SW, SP, T0, 8),
                ret_high,
                ret_low,
                before_fault,
                UNIMP,
                j(ZERO, 0),
                j(RA, 0),
                j(RA, (ARENA_CODE_OFFSET as i32) - (low_call_pc as i32)),
                i((JALR.0, 1), RA, ZERO, 0),
                ret(),
            ];
            let payload = [code.map(u32::to_le_bytes).as_flattened(), &[0; RECORDS_BYTES as usize]].concat();
            let image = signed_image(header, &payload);
            let [jit, interpreter] = [false, true].map(|uses_interpreter| {
                let mut instance = NakInstance::new(&verify_nak(&image).unwrap()).unwrap();
                if uses_interpreter {
                    instance.switch_engine();
                }
                assert_eq!(
                    instance.uses_jit(),
                    cfg!(all(target_arch = "x86_64", not(miri))) && !uses_interpreter
                );
                let fault = instance.run_render(FrameContext::default(), &[]);
                assert_eq!(fault.map_err(|fault| fault.pc), Err(fault_pc));
                let callers = instance.fault_callers();
                (callers.pcs.clone(), callers.leaf_call_target)
            });
            assert_eq!(jit, interpreter);
            interpreter
        };
        let (low, high, jump) = (low_call_pc + 4, high_call_pc + 4, jump_pc + 4);
        let none = (vec![], None);
        assert_eq!(
            run(low, jump, stack, frame_at_32, NOP),
            (vec![low_call_pc; 2], None),
            "loop"
        );
        assert_eq!(run(low, jump, data, frame_at_32, NOP), none, "off the stack");
        assert_eq!(run(low, jump, stack, i(ADDI, FP, SP, 0), NOP), none, "below sp");
        assert_eq!(run(low, jump, stack, i(ADDI, FP, SP, 12), NOP), none, "misaligned");
        assert_eq!(run(jump, jump, stack, frame_at_32, NOP), none, "jump");
        assert_eq!(run(bad_jalr_pc + 4, jump, stack, frame_at_32, NOP), none, "JALR funct3");
        let leaf = (vec![low_call_pc], Some(ARENA_CODE_OFFSET));
        assert_eq!(run(low, low, stack, without_frame, NOP), leaf, "leaf");
        assert_eq!(
            run(low, low, stack, frame_at_32, NOP),
            (vec![low_call_pc; 2], None),
            "repeat"
        );
        assert_eq!(run(low, high, stack, without_frame, NOP), none, "callee past the fault");
        let returned = i(JALR, RA, T3, 0);
        assert_eq!(run(low, low, stack, without_frame, returned), none, "returned");
    }

    #[test]
    #[ignore]
    fn measure_sandbox_creation() {
        let code = [0x13u8, 0, 0, 0, 0x67, 0x80, 0, 0];
        let bytes = signed_image(test_header(8, 5, 4), &[&code[..], b"hello", &[1, 2, 3, 4]].concat());
        let image = verify_nak(&bytes).unwrap();
        measure("MmuSandbox::new and drop", "creation", || {
            for _ in 0..MEASURED_SANDBOXES {
                drop(MmuSandbox::new(&image).unwrap());
            }
            MEASURED_SANDBOXES
        });
    }
}
