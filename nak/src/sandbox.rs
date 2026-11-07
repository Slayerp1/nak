use core::hint::cold_path;
use core::mem::size_of;
use core::ptr::NonNull;
use std::io;

use ed25519_dalek::{Signature, VerifyingKey};
use nak_abi::{HeaderError, NakHeader, OS_PAGE_BYTES, SectionLayout, signed_message_parts};

use crate::layout::ArenaBounds;

const HEADER_BYTES: usize = size_of::<NakHeader>();

/// Size of each of the Lower and Upper Guard Pages around the 4 GB Arena.
// @SECURITY: Covers the full signed 12-bit `rv32im` load/store immediate (`-2048 ..= +2047`), so a
// future JIT can emit `base + imm` without bounds checks and still land inside the reservation.
const GUARD_BYTES: usize = 64 * 1024;
const ARENA_BYTES: usize = 1 << 32;
const TOTAL_RESERVE_BYTES: usize = ARENA_BYTES + 2 * GUARD_BYTES;
const _: () = assert!(usize::BITS == 64, "the 4 GB Arena requires a 64-bit host");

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
        code: &bytes[HEADER_BYTES..code_end],
        rodata: &bytes[code_end..rodata_end],
        data: &bytes[rodata_end..],
    })
}

/// Runtime guest faults; each one terminates only the offending view.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SandboxTrap {
    MemoryAccessViolation {
        addr: u32,
        size: u32,
        is_write: bool,
    },
}

/// One guest instance's 4 GB Arena, reserved `PAGE_NOACCESS` / `PROT_NONE` with only the sections
/// of its `SectionLayout` committed.
pub struct MmuSandbox {
    alloc_base: NonNull<u8>,
    arena_base: NonNull<u8>,
    layout: SectionLayout,
}

impl MmuSandbox {
    pub fn new(image: &VerifiedNak<'_>) -> io::Result<Self> {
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

    /// Host-trusted section bounds for the Layout Solver (never read back from guest memory).
    pub fn bounds(&self) -> ArenaBounds {
        let l = &self.layout;
        ArenaBounds {
            rodata_offset: l.rodata_offset,
            rodata_size: l.rodata_size,
            data_offset: l.data_offset,
            data_bss_size: l.data_bss_size,
            frame_arena_offset: l.frame_arena_offset,
            frame_arena_size: l.frame_arena_size,
            heap_offset: l.heap_offset,
            heap_size: l.heap_size,
        }
    }

    /// Layer 1 software check: `[addr, addr + size)` must lie entirely inside ONE section, using
    /// exact (not page-rounded) sizes, before any host pointer is formed.
    #[inline(always)]
    fn check(&self, addr: u32, size: u32, is_write: bool) -> Result<*mut u8, SandboxTrap> {
        // @SECURITY: `u64` math so `0xFFFF_FFFE + 4` cannot wrap back into a valid section.
        let start = addr as u64;
        let end = start + size as u64;
        let within =
            |offset: u32, len: u32| start >= offset as u64 && end <= (offset as u64) + (len as u64);
        let l = &self.layout;
        // @PERF: Stack first: compiled guests hit spills and locals far more than any other section.
        let allowed = within(l.stack_offset, l.stack_top - l.stack_offset)
            || within(l.data_offset, l.data_bss_size)
            || within(l.frame_arena_offset, l.frame_arena_size)
            || within(l.heap_offset, l.heap_size)
            || (!is_write && within(l.rodata_offset, l.rodata_size));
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

    #[inline(always)]
    pub fn load<const N: usize>(&self, addr: u32) -> Result<[u8; N], SandboxTrap> {
        let ptr = self.check(addr, N as u32, false)?;
        // @SAFETY: `check` proved all `N` bytes are committed and readable. `[u8; N]` has alignment 1,
        // so the unaligned addresses `rv32im` allows (and LLVM emits) are sound on the Host.
        Ok(unsafe { ptr.cast::<[u8; N]>().read() })
    }

    #[inline(always)]
    pub fn store<const N: usize>(&mut self, addr: u32, bytes: [u8; N]) -> Result<(), SandboxTrap> {
        let ptr = self.check(addr, N as u32, true)?;
        // @SAFETY: `check` proved all `N` bytes are committed and writable; alignment 1 as in `load`.
        unsafe { ptr.cast::<[u8; N]>().write(bytes) };
        Ok(())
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

/// Page protection actually enforced by the OS MMU (Layer 2), queried only by tests.
#[cfg(test)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Protection {
    Unmapped,
    NoAccess,
    ReadOnly,
    ReadWrite,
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
mod tests {
    use super::*;
    use core::mem::offset_of;
    use ed25519_dalek::{Signer, SigningKey};
    use nak_abi::{ARENA_CODE_OFFSET, NAK_ABI_VERSION, NAK_MAGIC, NAK_SIGNED_HEADER_BYTES};

    const TEST_KEY: [u8; 32] = [0x15; 32];

    fn test_header(code_size: u32, rodata_size: u32, data_size: u32) -> NakHeader {
        NakHeader {
            magic: NAK_MAGIC,
            abi_version: NAK_ABI_VERSION,
            code_size,
            rodata_size,
            data_size,
            stack_size: OS_PAGE_BYTES,
            frame_arena_size: OS_PAGE_BYTES,
            pubkey: SigningKey::from_bytes(&TEST_KEY).verifying_key().to_bytes(),
            ..bytemuck::Zeroable::zeroed()
        }
    }

    /// Writes the signature over `signed_message_parts(image)` exactly as `nak-pack` does.
    fn resign(image: &mut [u8]) {
        let message = signed_message_parts(image).concat();
        let signature = SigningKey::from_bytes(&TEST_KEY).sign(&message);
        image[NAK_SIGNED_HEADER_BYTES..HEADER_BYTES].copy_from_slice(&signature.to_bytes());
    }

    fn signed_image(header: NakHeader, payload: &[u8]) -> Vec<u8> {
        let mut image = bytemuck::bytes_of(&header).to_vec();
        image.extend_from_slice(payload);
        resign(&mut image);
        image
    }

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
        let cases: [(&str, Vec<u8>, NakVerifyError); 10] = [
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
    fn host_protection(sandbox: &MmuSandbox, offset: i64) -> Protection {
        os::query(sandbox.arena_base.as_ptr().wrapping_offset(offset as isize))
    }

    #[test]
    fn mmu_sandbox_isolates_sections_guards_and_commits_empty_optional_sections_on_windows() {
        const NOP: [u8; 4] = [0x13, 0, 0, 0];

        // Zero-length .rodata / .data / .bss / heap must not reach `VirtualAlloc(.., 0, ..)`.
        let empty_image = signed_image(test_header(4, 0, 0), &NOP);
        let empty = MmuSandbox::new(&verify_nak(&empty_image).unwrap()).expect("empty sections");
        let e = empty.layout;
        assert_eq!(
            host_protection(&empty, e.rodata_offset as i64),
            Protection::NoAccess
        );
        assert_eq!(
            host_protection(&empty, e.heap_offset as i64),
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

        let mav = |addr: u32, size: u32, is_write: bool| {
            Some(SandboxTrap::MemoryAccessViolation {
                addr,
                size,
                is_write,
            })
        };
        let rodata_tail = l.rodata_offset + 3;
        let bss_tail = l.data_offset + 6;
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
                ".rodata exact size",
                mem.load::<4>(rodata_tail).err(),
                mav(rodata_tail, 4, false),
            ),
            (
                ".bss exact size",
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

        let unaligned = l.stack_offset + 1;
        mem.store(unaligned, 0xDEAD_BEEFu32.to_le_bytes()).unwrap();
        assert_eq!(mem.load::<4>(unaligned), Ok(0xDEAD_BEEFu32.to_le_bytes()));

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
                host_protection(&mem, offset),
                expected,
                "{name} at {offset:#x}"
            );
        }
    }
}
