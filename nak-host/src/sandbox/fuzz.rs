#![expect(clippy::expect_used, reason = "a fuzz harness reports a finding by panicking")]

#[cfg(all(test, target_arch = "x86_64"))]
use std::fs;
#[cfg(all(test, target_arch = "x86_64"))]
use std::path::Path;

use super::guest_programs::*;
#[cfg(target_arch = "x86_64")]
use super::interpreter::Cpu;
#[cfg(target_arch = "x86_64")]
use super::jit::NativeCode;
#[cfg(target_arch = "x86_64")]
use super::random_program::{Random, generate_program, sign_generated_program};
use super::*;
use nak_abi::frame::FrameContext;
use nak_abi::nak_file::{MIN_FRAME_ARENA_BYTES, NakHeader, OS_PAGE_BYTES, STACK_TOP, SectionLayout};

const RENDER_FUEL: u32 = 100_000;
const RENDER_CALLS: usize = 2;
const VIEW_W: u16 = 1280;
const VIEW_H: u16 = 800;
#[cfg(target_arch = "x86_64")]
const ENGINE_FUEL: u32 = 2_000;
#[cfg(target_arch = "x86_64")]
const MAX_RAW_WORDS: usize = 4096;
#[cfg(target_arch = "x86_64")]
const MAX_SAMPLE_SLICE: u32 = 16;
#[cfg(target_arch = "x86_64")]
const MAX_SAMPLE_STOPS: u32 = 4;
const MAX_EXTRA_PAGES: u32 = 16;
const MMU_SECTION_COUNT: usize = 5;
#[cfg(test)]
const SEED_GUESTS: [&str; 3] = ["hello", "counter", "clock"];
#[cfg(all(test, target_arch = "x86_64"))]
const GENERATED_SEEDS: u64 = 8;
#[cfg(test)]
const PASS0_GUESTS: [&str; 6] = ["responsive", "fluid", "form", "hello", "pictures_by_bytes", "paragraph"];

pub(crate) fn play_nak(data: &[u8]) {
    let _ = verify_nak(data);
    let Some(header) = data.get(..size_of::<NakHeader>()) else {
        return;
    };
    let mut header: NakHeader = bytemuck::pod_read_unaligned(header);
    header.pubkey = test_header(0, 0, 0).pubkey;
    let mut image = data.to_vec();
    image[..size_of::<NakHeader>()].copy_from_slice(bytemuck::bytes_of(&header));
    resign(&mut image);
    let Ok(nak) = verify_nak(&image) else {
        return;
    };
    let Ok(mut instance) = NakInstance::new(&nak) else {
        return;
    };
    let context = FrameContext {
        viewport_width: VIEW_W,
        viewport_height: VIEW_H,
        ..FrameContext::default()
    };
    for _ in 0..RENDER_CALLS {
        if instance.run_render_within(context, &[], RENDER_FUEL).is_err() {
            return;
        }
    }
}

#[cfg(target_arch = "x86_64")]
pub(crate) fn compare_engines(data: &[u8]) {
    let Some((&mode, rest)) = data.split_first() else {
        return;
    };
    let mut random = Random::from_bytes(rest);
    let words = if mode.is_multiple_of(2) {
        let words: Vec<u32> = (rest.chunks(4).take(MAX_RAW_WORDS))
            .map(|chunk| {
                let mut word = [0; 4];
                word[..chunk.len()].copy_from_slice(chunk);
                u32::from_le_bytes(word)
            })
            .collect();
        if words.is_empty() {
            return;
        }
        words
    } else {
        generate_program(&mut random)
    };
    let image = sign_generated_program(&words);
    let Ok(nak) = verify_nak(&image) else {
        return;
    };
    let ranking = random.shuffle_registers();
    let Ok(native) = NativeCode::build(&nak, move |_| ranking) else {
        return;
    };
    let interpreted = run_engine(&nak, ENGINE_FUEL, Cpu::call);
    let boundary = match interpreted.result {
        Ok(executed) => executed,
        Err(GuestFault {
            trap: SandboxTrap::OutOfFuel { .. },
            ..
        }) => ENGINE_FUEL,
        Err(_) => find_trap_fuel(&nak),
    };
    let mut fuels = vec![
        0,
        1,
        boundary.saturating_sub(1),
        boundary,
        ENGINE_FUEL,
        random.draw_below(boundary + 1),
    ];
    fuels.sort_unstable();
    fuels.dedup();
    for fuel in fuels {
        let expected = (fuel != ENGINE_FUEL).then(|| run_engine(&nak, fuel, Cpu::call));
        assert_eq!(
            run_engine(&nak, fuel, |cpu, mem, a0, fuel| native.call(cpu, mem, a0, fuel)),
            *expected.as_ref().unwrap_or(&interpreted),
            "fuel {fuel}"
        );
    }
    let slice = 1 + random.draw_below(MAX_SAMPLE_SLICE);
    let stop_after = random.draw_below(MAX_SAMPLE_STOPS);
    let mut taken = 0;
    let sampled = run_engine(&nak, ENGINE_FUEL, |cpu, mem, a0, fuel| {
        let mut slice_remaining = slice;
        native.call_sampled(cpu, mem, a0, fuel, slice, &mut slice_remaining, |_, _, _| {
            taken += 1;
            taken <= stop_after
        })
    });
    assert_eq!(
        sampled, interpreted,
        "sampled with slice {slice} and {stop_after} samples"
    );
}

pub(crate) fn play_mmu(data: &[u8]) {
    let [
        rodata_low,
        rodata_high,
        data_low,
        data_high,
        bss_low,
        bss_high,
        heap_pages,
        stack_pages,
        arena_pages,
        ops @ ..,
    ] = data
    else {
        return;
    };
    let rodata_size = u32::from(u16::from_le_bytes([*rodata_low, *rodata_high]));
    let data_size = u32::from(u16::from_le_bytes([*data_low, *data_high]));
    let mut header = test_header(4, rodata_size, data_size);
    header.bss_size = u32::from(u16::from_le_bytes([*bss_low, *bss_high]));
    header.heap_size = u32::from(*heap_pages) * OS_PAGE_BYTES;
    header.stack_size = (1 + u32::from(*stack_pages) % MAX_EXTRA_PAGES) * OS_PAGE_BYTES;
    header.frame_arena_size = MIN_FRAME_ARENA_BYTES + u32::from(*arena_pages) % MAX_EXTRA_PAGES * OS_PAGE_BYTES;
    let sections = (0..rodata_size + data_size).map(|byte| (byte * 0x9D) as u8);
    let payload: Vec<u8> = ret().to_le_bytes().into_iter().chain(sections).collect();
    let image = signed_image(header, &payload);
    let nak = verify_nak(&image).expect("the image of the fuzz body verifies");
    let mut mem = MmuSandbox::new(&nak).expect("the sandbox of the fuzz body reserves its Arena");
    let mut model = build_mmu_model(&mem.layout, &nak);
    let mut ops = ops;
    while let [kind, a0, a1, a2, a3, rest @ ..] = ops {
        let address = find_mmu_address(&model, *kind, [*a0, *a1, *a2, *a3]);
        let size = 1 << (kind >> 2 & 3);
        ops = match kind % 4 {
            0 => {
                check_mmu_load(&mem, &model, address, size);
                rest
            }
            1 => {
                let (value, tail) = rest.split_at(rest.len().min(size));
                check_mmu_store(&mut mem, &mut model, address, value);
                tail
            }
            _ => {
                let Some((&len, rest)) = rest.split_first() else {
                    return;
                };
                let (stored, tail) = rest.split_at(rest.len().min(usize::from(len)));
                let result = mem.store_bytes(address, stored);
                assert_eq!(result, write_model(&mut model, address, stored), "copy at {address:#x}");
                tail
            }
        };
    }
}

#[cfg(target_arch = "x86_64")]
fn find_trap_fuel(nak: &VerifiedNak<'_>) -> u32 {
    let fuels: Vec<u32> = (0..=ENGINE_FUEL).collect();
    fuels.partition_point(|&fuel| {
        matches!(
            run_engine(nak, fuel, Cpu::call).result,
            Err(GuestFault {
                trap: SandboxTrap::OutOfFuel { .. },
                ..
            })
        )
    }) as u32
}

#[cfg(test)]
pub(crate) fn build_nak_seeds() -> Vec<(String, Vec<u8>)> {
    crate::pipeline::build_guests();
    (SEED_GUESTS.iter())
        .map(|name| {
            let packed = nak_pack::pack(&crate::pipeline::read_guest_elf(name), &TEST_KEY).unwrap();
            (name.to_string(), packed.image)
        })
        .collect()
}

#[cfg(test)]
#[cfg(target_arch = "x86_64")]
pub(crate) fn build_engine_seeds() -> Vec<(String, Vec<u8>)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("riscv-tests");
    let images = ["rv32ui", "rv32um"]
        .iter()
        .flat_map(|suite| fs::read_dir(root.join(suite)).unwrap())
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "nak"))
        .map(|path| {
            let image = fs::read(&path).unwrap();
            let nak = verify_nak(&image).unwrap();
            let name = path.file_stem().unwrap().to_string_lossy().into_owned();
            (name, [&[0][..], nak.envelope.code].concat())
        });
    let generated =
        (0..GENERATED_SEEDS).map(|seed| (format!("generated_{seed}"), [&[1][..], &seed.to_le_bytes()].concat()));
    images.chain(generated).collect()
}

#[cfg(test)]
pub(crate) fn build_mmu_seeds() -> Vec<(String, Vec<u8>)> {
    let sizes = [0x00, 0x10, 0x00, 0x08, 0x00, 0x10, 2, 1, 1];
    let ops: Vec<u8> = (0..2 * MMU_SECTION_COUNT as u8)
        .flat_map(|base| {
            let [low, high] = if base < MMU_SECTION_COUNT as u8 { 0_i16 } else { -4 }.to_le_bytes();
            let kind = base << 4 | 2 << 2;
            [kind, low, high, 0, 0, kind | 1, low, high, 0, 0, 0x5A, 0x5A, 0x5A, 0x5A]
        })
        .chain([2 | 5 << 4, 0xFC, 0xFF, 0, 0, 8])
        .chain([0xAA; 8])
        .collect();
    vec![("sections".to_string(), [&sizes[..], &ops].concat())]
}

#[cfg(test)]
pub(crate) fn build_pass0_seeds() -> Vec<(String, Vec<u8>)> {
    crate::pipeline::build_guests();
    (PASS0_GUESTS.iter())
        .map(|name| {
            let packed = nak_pack::pack(&crate::pipeline::read_guest_elf(name), &TEST_KEY).unwrap();
            let nak = verify_nak(&packed.image).unwrap();
            let mut instance = NakInstance::new(&nak).unwrap();
            if instance.uses_jit() {
                instance.switch_engine();
            }
            let context = FrameContext {
                viewport_width: VIEW_W,
                viewport_height: VIEW_H,
                ..FrameContext::default()
            };
            instance.run_render(context, &[]).unwrap();
            let l = instance.mem.layout;
            let mut arena = vec![0; (l.heap_offset + l.heap_size) as usize];
            let view = instance.view();
            let sections = [
                (l.rodata_offset, l.rodata_size),
                (l.data_offset, l.data_bss_size),
                (l.frame_arena_offset, l.frame_arena_size),
                (l.heap_offset, l.heap_size),
            ];
            for (offset, size) in sections {
                let bytes = view.slice(offset, size, l.frame_arena_size).unwrap();
                arena[offset as usize..(offset + size) as usize].copy_from_slice(bytes);
            }
            let input = crate::layout::fuzz::build_pass0_input([VIEW_W, VIEW_H], 1000, &nak.envelope.header, &arena);
            assert!(
                crate::layout::fuzz::play_pass0(&input),
                "Pass 0 takes the frame of {name}"
            );
            (name.to_string(), input)
        })
        .collect()
}

struct MmuSection {
    offset: u32,
    bytes: Vec<u8>,
    is_writable: bool,
}

fn build_mmu_model(l: &SectionLayout, nak: &VerifiedNak<'_>) -> [MmuSection; MMU_SECTION_COUNT] {
    let section = |offset: u32, len: u32, init: &[u8], is_writable| {
        let mut bytes = vec![0; len as usize];
        bytes[..init.len()].copy_from_slice(init);
        MmuSection {
            offset,
            bytes,
            is_writable,
        }
    };
    let rodata_pages = l.rodata_size.next_multiple_of(OS_PAGE_BYTES);
    let data_pages = l.data_bss_size.next_multiple_of(OS_PAGE_BYTES);
    let model = [
        section(l.rodata_offset, rodata_pages, nak.envelope.rodata, false),
        section(l.data_offset, data_pages, nak.envelope.data, true),
        section(l.stack_offset, l.stack_top - l.stack_offset, &[], true),
        section(l.frame_arena_offset, l.frame_arena_size, &[], true),
        section(l.heap_offset, l.heap_size, &[], true),
    ];
    let mut ranges: Vec<[u64; 2]> = (model.iter())
        .map(|section| {
            [
                u64::from(section.offset),
                u64::from(section.offset) + section.bytes.len() as u64,
            ]
        })
        .collect();
    ranges.sort_unstable();
    let is_apart = ranges.windows(2).all(|pair| pair[0][1] <= pair[1][0]);
    let is_aligned = model.iter().all(|section| section.offset.is_multiple_of(OS_PAGE_BYTES));
    let is_inside = ranges.last().is_some_and(|&[_, end]| end <= u64::from(STACK_TOP));
    assert!(
        is_apart && is_aligned && is_inside,
        "the sections of the layout: {ranges:x?}"
    );
    model
}

fn find_mmu_address(model: &[MmuSection; MMU_SECTION_COUNT], kind: u8, [a0, a1, a2, a3]: [u8; 4]) -> u32 {
    let delta = i32::from(i16::from_le_bytes([a0, a1]));
    let base = usize::from(kind >> 4);
    match model.get(base % MMU_SECTION_COUNT) {
        Some(section) if base < MMU_SECTION_COUNT => section.offset.wrapping_add_signed(delta),
        Some(section) if base < 2 * MMU_SECTION_COUNT => {
            (section.offset + section.bytes.len() as u32).wrapping_add_signed(delta)
        }
        _ => u32::from_le_bytes([a0, a1, a2, a3]),
    }
}

fn find_model_range(model: &[MmuSection], address: u32, size: u32, is_write: bool) -> Option<(usize, usize)> {
    let start = u64::from(address);
    let end = start + u64::from(size);
    (model.iter().enumerate()).find_map(|(index, section)| {
        let section_start = u64::from(section.offset);
        let section_end = section_start + section.bytes.len() as u64;
        let is_inside = start >= section_start && end <= section_end && (section.is_writable || !is_write);
        is_inside.then(|| (index, (start - section_start) as usize))
    })
}

fn read_model(model: &[MmuSection], address: u32, size: usize) -> Result<Vec<u8>, SandboxTrap> {
    let (index, at) =
        find_model_range(model, address, size as u32, false).ok_or(SandboxTrap::MemoryAccessViolation {
            address,
            size: size as u32,
            is_write: false,
        })?;
    Ok(model[index].bytes[at..at + size].to_vec())
}

fn write_model(model: &mut [MmuSection], address: u32, bytes: &[u8]) -> Result<(), SandboxTrap> {
    let size = bytes.len() as u32;
    let (index, at) = find_model_range(model, address, size, true).ok_or(SandboxTrap::MemoryAccessViolation {
        address,
        size,
        is_write: true,
    })?;
    model[index].bytes[at..at + bytes.len()].copy_from_slice(bytes);
    Ok(())
}

fn check_mmu_load(mem: &MmuSandbox, model: &[MmuSection], address: u32, size: usize) {
    let actual = match size {
        1 => mem.load::<1>(address).map(Vec::from),
        2 => mem.load::<2>(address).map(Vec::from),
        4 => mem.load::<4>(address).map(Vec::from),
        _ => mem.load::<8>(address).map(Vec::from),
    };
    assert_eq!(
        actual,
        read_model(model, address, size),
        "load of {size} at {address:#x}"
    );
}

fn check_mmu_store(mem: &mut MmuSandbox, model: &mut [MmuSection], address: u32, value: &[u8]) {
    let mut bytes = [0; 8];
    bytes[..value.len()].copy_from_slice(value);
    let actual = match value.len() {
        1 => mem.store::<1>(address, [bytes[0]]),
        2 => mem.store::<2>(address, [bytes[0], bytes[1]]),
        4 => mem.store::<4>(address, [bytes[0], bytes[1], bytes[2], bytes[3]]),
        8 => mem.store::<8>(address, bytes),
        _ => return,
    };
    assert_eq!(
        actual,
        write_model(model, address, value),
        "store of {} at {address:#x}",
        value.len()
    );
}
