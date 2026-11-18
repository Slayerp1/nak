use std::array;
use std::borrow::Cow;

use bytemuck::{Pod, Zeroable};

use super::*;
use crate::atlas::{Atlas, PIXELS};
use crate::measure::measure;
use crate::sandbox::test_support::test_header;
use nak_abi::{FRAME_ELEMENTS_OFFSET, NakHeader, SectionLayout};
use nak_ui::{Paint, Style, Theme, Tone, Variant, id, id_idx};

const MEASURED_FRAMES: u64 = 100;
const MEASURED_TEXT_LINE: &str = "the quick brown fox jumps over the lazy dog 0123456789";
const HOST_BUTTON: u64 = id("go");
const HOST_ROOT_BG: u32 = 0x1E1E_2EFF;
const HOST_TEXT_COLOR: u32 = 0xCDD6_F4FF;
const HOST_U32_VALUES: [u32; 4] = [0, 9, 10, u32::MAX];
const FIELD: u64 = id("field");
const OTHER_FIELD: u64 = id("other_field");
const CARD: u64 = id("card");
const CARD_BUTTON: u64 = id("card_button");
const ROW: u64 = id("row");
const OTHER_ROW: u64 = id("other_row");
const PRESS_ONLY: u64 = id("press_only");
const PICTURE: u64 = id("picture");
const TAB: u64 = id("tab");
const TAB_CLOSE: u64 = id("tab_close");
const OTHER_TAB: u64 = id("other_tab");
const OTHER_TAB_CLOSE: u64 = id("other_tab_close");
const PRIMARY_BUTTON: u64 = id("primary_button");
const OTHER_PRIMARY_BUTTON: u64 = id("other_primary_button");
const TOGGLE_ON: u64 = id("toggle_on");
const TOGGLE_OFF: u64 = id("toggle_off");
const PAINT_REST_BG: u32 = 0x3132_44FF;
const PAINT_HOVER_BG: u32 = 0x4547_5AFF;
const PAINT_ACTIVE_BG: u32 = 0x585B_70FF;
const PAINT_BORDER: u32 = 0x89B4_FAFF;
const NO_POINTER: [i32; 2] = [-1, -1];
const OTHER_THEME: Theme = Theme {
    primary_hover: PAINT_BORDER,
    ..Theme::MOCHA
};
pub(crate) const PRIMITIVE_CAPACITY: usize = 1024;

#[derive(Clone, Debug)]
pub(crate) struct DeterministicAtlas;

impl FontAtlas for DeterministicAtlas {
    fn glyph_metrics(&self, ch: char, font_size: u16, subpixel_phase: u8) -> GlyphMetrics {
        let fs = font_size.max(1) as i32;
        let is_space = ch.is_whitespace();
        GlyphMetrics {
            advance_26_6: fs * 38,
            bearing_x: 0,
            bearing_y: ((fs * 4) / 5) as i16,
            width: if is_space {
                0
            } else {
                ((fs * 6 + 9) / 10) as u16
            },
            height: if is_space { 0 } else { fs as u16 },
            atlas_offset: 64 + ((subpixel_phase as u32) & 3) * 16,
        }
    }

    fn line_height(&self, font_size: u16) -> i32 {
        (font_size.max(1) as i32 * 5 + 3) / 4
    }

    fn ascent(&self, font_size: u16) -> i32 {
        (font_size.max(1) as i32 * 4) / 5
    }
}

impl LayoutSolver {
    pub(crate) fn capture_and_validate_pass0(
        &mut self,
        arena: &GuestArena,
    ) -> Result<(), LayoutError> {
        let mut frame = mem::take(&mut self.frame);
        let result = frame.capture_and_validate_pass0(arena);
        self.swap_frame(&mut frame);
        result
    }

    pub(crate) fn raise_output_flags(&mut self, output_flags: u32) {
        self.frame.output_flags |= output_flags;
    }
}

#[repr(C, align(64))]
#[derive(Copy, Clone, Pod, Zeroable)]
struct Line([u8; 64]);

struct TestArena {
    lines: Vec<Line>,
    header: NakHeader,
    layout: SectionLayout,
    ext: [u32; 2],
}

impl TestArena {
    fn new() -> Self {
        let mut header = test_header(4, 4096, 64);
        header.frame_arena_size = 8 * 1024 * 1024;
        header.heap_size = 16 * 1024;
        let layout = SectionLayout::from_header(&header).unwrap();
        let len = (layout.heap_offset + layout.heap_size) as usize;
        Self {
            lines: vec![Line([0; 64]); len.div_ceil(64)],
            header,
            layout,
            ext: [0, 0],
        }
    }

    fn as_bytes_mut(&mut self) -> &mut [u8] {
        bytemuck::cast_slice_mut(&mut self.lines)
    }

    fn view(&self) -> GuestArena<'_> {
        GuestArena::from_slice(bytemuck::cast_slice(&self.lines), &self.header)
    }

    fn write_frame_header(&mut self, element_count: u32, frame_bytes_used: u32) {
        let [ext_offset, ext_count] = self.ext;
        let ctx = FrameContext {
            element_count,
            frame_bytes_used,
            ext_offset,
            ext_count,
            ..Default::default()
        };
        let start = self.layout.frame_arena_offset as usize;
        let end = start + FRAME_ELEMENTS_OFFSET as usize;
        self.as_bytes_mut()[start..end].copy_from_slice(bytemuck::bytes_of(&ctx));
    }

    fn capture(
        &mut self,
        solver: &mut LayoutSolver,
        elements: &[UiElement],
        frame_bytes_used: u32,
    ) -> Result<(), LayoutError> {
        self.write_frame_header(elements.len() as u32, frame_bytes_used);
        let start = (self.layout.frame_arena_offset + FRAME_ELEMENTS_OFFSET) as usize;
        let bytes: &[u8] = bytemuck::cast_slice(elements);
        self.as_bytes_mut()[start..start + bytes.len()].copy_from_slice(bytes);
        solver.capture_and_validate_pass0(&self.view())
    }

    fn write_words(&mut self, offset: u32, words: &[u32]) {
        let start = offset as usize;
        let bytes: &[u8] = bytemuck::cast_slice(words);
        self.as_bytes_mut()[start..start + bytes.len()].copy_from_slice(bytes);
    }

    fn write_text_input(&mut self, offset: u32, len: u32, bytes: &[u8]) {
        let start = offset as usize;
        let header_end = start + TEXT_INPUT_HEADER_BYTES;
        let memory = self.as_bytes_mut();
        memory[start..header_end].copy_from_slice(&len.to_le_bytes());
        memory[header_end..header_end + bytes.len()].copy_from_slice(bytes);
    }
}

fn measure_text_lines(name: &str, is_selected: bool) {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0, 0);
    ui.container(Style::new().col(), |ui| {
        for _ in 0..3_000 {
            let style = Style::new().font(16).text_color(HOST_TEXT_COLOR);
            ui.text(style, MEASURED_TEXT_LINE);
        }
    });
    let count = solver.elements().len();
    let selection = is_selected.then_some(TextSelection {
        anchor: TextPos {
            element_index: 1,
            byte_offset: 0,
        },
        focus: TextPos {
            element_index: count - 1,
            byte_offset: MEASURED_TEXT_LINE.len(),
        },
        element_count: count,
    });
    let viewport = ClipRect::from_viewport(0, 0, 1000, 60_000);
    let atlas = DeterministicAtlas;
    let mut prims = vec![GpuPrimitive::default(); 200_000];
    measure(name, "primitive", || {
        let mut emitted = 0;
        for _ in 0..MEASURED_FRAMES {
            solver.forget_solve();
            emitted += solver
                .solve(viewport, 0, -1, -1, 0, selection, None, &atlas, &mut prims)
                .emitted_primitives as u64;
        }
        emitted
    });
}

fn build_card_list(cards: usize) -> Vec<UiElement> {
    let mut elements = Vec::with_capacity(cards + 1);
    elements.push(UiElement {
        parent_idx: u32::MAX,
        layout_flags: LAYOUT_COL,
        bg_color: 0x11111BFF,
        ..Default::default()
    });
    for idx in 1..=cards {
        elements.push(UiElement {
            id: idx as u64,
            parent_idx: 0,
            layout_flags: LAYOUT_EXPAND_W,
            height: 80,
            bg_color: 0x1E1E2EFF,
            shadow_blur: 4,
            ..Default::default()
        });
    }
    elements
}

fn build_layout_tour(solver: &mut LayoutSolver) {
    let words = "word ".repeat(12);
    let text = Style::new().font(14).text_color(HOST_TEXT_COLOR);
    let mut ui = solver.begin_host_frame(0, 0);
    let field = ui.style_text_field(FIELD);
    let area = ui.style_text_area(OTHER_FIELD).h(32);
    ui.container(Style::new().col().pad(8).gap(8).bg(HOST_ROOT_BG), |ui| {
        ui.container(Style::new().row().expand_w().gap(8), |ui| {
            ui.node(Style::new().w(16).h(16).bg(HOST_ROOT_BG));
            ui.text(text.wrap().expand_w(), &words);
            let card = Style::new().row().pad(4).bg(HOST_ROOT_BG).id(CARD);
            ui.container(
                card.hover(Paint::new().border(PAINT_BORDER, 2).shadow(6)),
                |ui| {
                    ui.button(CARD_BUTTON, "go", Variant::Primary);
                },
            );
        });
        let wrap_row = Style::new().row().wrap().center_main().expand_w().gap(8);
        ui.container(wrap_row, |ui| {
            for width in [120, 90, 150, 60] {
                ui.node(Style::new().w(width).h(width / 3).bg(HOST_ROOT_BG));
            }
        });
        ui.container(Style::new().masonry().expand_w().gap(8), |ui| {
            for height in [40, 20, 30, 50] {
                ui.node(Style::new().w(100).expand_w().h(height).bg(HOST_ROOT_BG));
            }
        });
        ui.container(Style::new().col().center_cross().h(120).gap(4), |ui| {
            ui.node(Style::new().expand_h().w(50).bg(HOST_ROOT_BG));
            ui.text(text, "between");
            ui.node(Style::new().expand_h().w(30).bg(HOST_ROOT_BG));
        });
        ui.container(Style::new().row().center_cross().expand_w().gap(8), |ui| {
            ui.text(text, "name");
            ui.text_field_copy(field, "a field of one line");
        });
        ui.text_field_copy(area, &words);
        ui.rgba_buffer(Style::new(), &[], 64, 32);
        ui.container(Style::new().row().expand_w().gap(8), |ui| {
            for permille in [333, 250] {
                ui.node(Style::new().w_permille(permille).h(12).bg(HOST_ROOT_BG));
            }
            ui.node(Style::new().expand_w().h(12).bg(HOST_ROOT_BG));
        });
        let corner = Style::new().overlay().anchor_right().w(30).h(30);
        ui.node(corner.bg(HOST_ROOT_BG));
        let band = Style::new().overlay().anchor_center_y().expand_w().h(20);
        ui.node(band.bg(HOST_ROOT_BG));
        ui.container(Style::new().row().gap(8), |ui| {
            ui.text(text.wrap(), &words);
            ui.text(text, "end");
        });
    });
}

fn solve_painted(
    solver: &mut LayoutSolver,
    [mouse_x, mouse_y]: [i32; 2],
    pressed_id: u64,
) -> Vec<GpuPrimitive> {
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let viewport = ClipRect::from_viewport(0, 0, 400, 300);
    let solved = solver.solve(
        viewport,
        0,
        mouse_x,
        mouse_y,
        pressed_id,
        None,
        None,
        &DeterministicAtlas,
        &mut prims,
    );
    prims.truncate(solved.emitted_primitives);
    prims
}

fn collect_boxes(prims: &[GpuPrimitive]) -> Vec<GpuPrimitive> {
    let is_box = |prim: &&GpuPrimitive| prim.kind_and_offset >> 24 == PRIM_KIND_BOX;
    prims.iter().filter(is_box).copied().collect()
}

fn find_box(prims: &[GpuPrimitive], rect: NodeRect) -> GpuPrimitive {
    *prims
        .iter()
        .find(|prim| {
            prim.kind_and_offset >> 24 == PRIM_KIND_BOX
                && prim.pos == [rect.x as f32, rect.y as f32]
                && prim.size == [rect.w as f32, rect.h as f32]
        })
        .expect("the element draws a box")
}

fn calculate_center(solver: &LayoutSolver, index: usize) -> [i32; 2] {
    let rect = solver.get_node_rect(index);
    [rect.x + rect.w / 2, rect.y + rect.h / 2]
}

fn find_element(solver: &LayoutSolver, id: u64) -> usize {
    let elements = solver.elements();
    elements.iter().position(|elem| elem.id == id).unwrap()
}

fn find_text_hit(
    solver: &LayoutSolver,
    [mouse_x, mouse_y]: [i32; 2],
    extends_selection: bool,
) -> Option<(&str, usize)> {
    let hit = solver.hit_test_text_pos(
        mouse_x,
        mouse_y,
        extends_selection,
        false,
        &DeterministicAtlas,
    )?;
    let text = solver.get_element_text(hit.pos.element_index);
    Some((text, hit.pos.byte_offset))
}

fn assert_solves_like_a_new_solver(
    kept: &mut LayoutSolver,
    mut capture: impl FnMut(&mut LayoutSolver),
    capacity: usize,
    pointer: [i32; 2],
    solve: impl Fn(&mut LayoutSolver, [i32; 2], &mut [GpuPrimitive]) -> LayoutSolveResult,
) {
    let mut fresh = LayoutSolver::new();
    capture(&mut fresh);
    let mut kept_prims = vec![GpuPrimitive::default(); capacity];
    let mut fresh_prims = vec![GpuPrimitive::default(); capacity];
    assert_eq!(
        solve(kept, pointer, &mut kept_prims),
        solve(&mut fresh, pointer, &mut fresh_prims)
    );
    assert_eq!(kept_prims, fresh_prims);
    let [mouse_x, mouse_y] = pointer;
    let collect_state = |solver: &LayoutSolver| {
        let nodes = (0..solver.count_solved_nodes())
            .map(|index| (solver.get_node_rect(index), solver.get_node_clip(index)))
            .collect::<Vec<_>>();
        let field = (
            solver.get_field_scroll(),
            solver.get_field_max_scroll(),
            solver.get_caret_rect(),
        );
        let hit = (
            solver.hit_test(mouse_x, mouse_y),
            solver.hit_test_index(mouse_x, mouse_y),
        );
        (nodes, field, hit)
    };
    assert_eq!(collect_state(kept), collect_state(&fresh));
}

// Catches Pass 0 security boundary bypasses: cycle-forming `parent_idx >= i`, conflicting
// row/col flags, double-ended frame arena overlap, `u32` addition overflow on `text_offset`,
// and zero-dimension `LAYOUT_RGBA_BUFFER` attacks.
#[test]
fn pass0_rejects_malformed_dag_arena_overlap_and_rgba_bypasses() {
    let mut arena = TestArena::new();
    let layout = arena.layout;
    let mut solver = LayoutSolver::new();

    // 1. Root with `parent_idx != u32::MAX` must fail.
    assert_eq!(
        arena.capture(&mut solver, &[UiElement::default()], 0),
        Err(LayoutError::InvalidRootParent(0))
    );

    // 2. Child with `parent_idx >= i` (forward reference / self-cycle) must fail.
    let cycle = [
        UiElement {
            parent_idx: u32::MAX,
            ..Default::default()
        },
        UiElement {
            parent_idx: 1,
            ..Default::default()
        },
    ];
    assert_eq!(
        arena.capture(&mut solver, &cycle, 0),
        Err(LayoutError::InvalidParentIdx {
            index: 1,
            parent_idx: 1
        })
    );

    // 3. Simultaneous `LAYOUT_ROW | LAYOUT_COL` must fail.
    let bad_axis = [UiElement {
        parent_idx: u32::MAX,
        layout_flags: LAYOUT_ROW | LAYOUT_COL,
        ..Default::default()
    }];
    assert_eq!(
        arena.capture(&mut solver, &bad_axis, 0),
        Err(LayoutError::ConflictingAxisFlags {
            index: 0,
            flags: LAYOUT_ROW | LAYOUT_COL
        })
    );

    // 4. Double-ended Frame Arena overlap (`64 + element_count * 56 + frame_bytes_used > size`).
    let root_only = [UiElement {
        parent_idx: u32::MAX,
        ..Default::default()
    }];
    assert_eq!(
        arena.capture(&mut solver, &root_only, layout.frame_arena_size),
        Err(LayoutError::FrameArenaOverlap {
            element_count: 1,
            frame_bytes_used: layout.frame_arena_size,
        })
    );

    // 5. `u32` wrap-around on `text_offset + text_len` (`0xFFFF_FFF0 + 0x20`) must fail.
    let overflow_text = [UiElement {
        parent_idx: u32::MAX,
        text_offset: 0xFFFF_FFF0,
        text_len: 0x20,
        ..Default::default()
    }];
    assert_eq!(
        arena.capture(&mut solver, &overflow_text, 0),
        Err(LayoutError::TextSliceOutOfBounds {
            index: 0,
            offset: 0xFFFF_FFF0,
            len: 0x20
        })
    );

    // 6. `LAYOUT_RGBA_BUFFER` with `bg_color == 0` (`src_w = 0, src_h = 0, text_len = 0`)
    // must fail so `uber_ui.slang` never falls back to reading `p.size` words from `pc.atlas`.
    let zero_rgba = [UiElement {
        parent_idx: u32::MAX,
        layout_flags: LAYOUT_RGBA_BUFFER,
        text_offset: layout.rodata_offset,
        width: 320,
        height: 200,
        ..Default::default()
    }];
    assert_eq!(
        arena.capture(&mut solver, &zero_rgba, 0),
        Err(LayoutError::InvalidRgbaBuffer {
            index: 0,
            src_w: 0,
            src_h: 0,
            offset: layout.rodata_offset,
            len: 0,
        })
    );

    // 7. Valid `LAYOUT_RGBA_BUFFER` (`4x2` pixels = 32 bytes, 4B-aligned in `.rodata`) leaves a primitive
    // that draws nothing, and placing it writes `PRIM_KIND_ICON_RGBA` over its pixels at a 4-byte-aligned `atlas_offset`.
    let rodata = layout.rodata_offset as usize;
    arena.as_bytes_mut()[rodata..rodata + 32].fill(0xFF);
    let valid_rgba = [UiElement {
        parent_idx: u32::MAX,
        layout_flags: LAYOUT_RGBA_BUFFER,
        bg_color: 4 | (2 << 16),
        border_color: 0xCBA6F7FF,
        border_width: 2,
        corner_radius: 8,
        text_offset: layout.rodata_offset,
        text_len: 32,
        width: 320,
        height: 200,
        ..Default::default()
    }];
    arena.capture(&mut solver, &valid_rgba, 0).unwrap();
    let atlas = DeterministicAtlas;
    let stale = GpuPrimitive {
        size: [1.0, 1.0],
        ..GpuPrimitive::default()
    };
    let mut prims = vec![stale; PRIMITIVE_CAPACITY];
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
    assert_eq!(solved.emitted_primitives, 1);
    assert_eq!(prims[0], GpuPrimitive::default());
    let base = PIXELS.len() as u32;
    let mut dynamic = [0u8; 64];
    let mut slot = Atlas::new(&mut dynamic, base);
    let dropped = solver.place_images(&mut prims, |pixels| slot.alloc_rgba_aligned(pixels));
    assert_eq!(dropped, 0);
    assert_eq!(prims[0].kind_and_offset >> 24, PRIM_KIND_ICON_RGBA);
    let offset = prims[0].kind_and_offset & 0x00FF_FFFF;
    assert_eq!(offset & 3, 0);
    assert_eq!(dynamic[(offset - base) as usize..][..32], [0xFF; 32]);
    assert_eq!(prims[0].bg_color, 4 | (2 << 16));
    assert_eq!(prims[0].border_color, 0xCBA6F7FF);

    let text = |text_offset: u32, text_len: u32| UiElement {
        parent_idx: u32::MAX,
        text_offset,
        text_len,
        ..Default::default()
    };
    let rgba = |text_offset: u32, text_len: u32, src_w: u32, src_h: u32| UiElement {
        parent_idx: u32::MAX,
        layout_flags: LAYOUT_RGBA_BUFFER,
        bg_color: src_w | (src_h << 16),
        text_offset,
        text_len,
        ..Default::default()
    };
    let out_of_bounds = |offset: u32, len: u32| {
        Err(LayoutError::TextSliceOutOfBounds {
            index: 0,
            offset,
            len,
        })
    };
    let frame_end = layout.frame_arena_offset + layout.frame_arena_size;
    let bad_utf8 = layout.rodata_offset + 64;
    arena.as_bytes_mut()[bad_utf8 as usize..bad_utf8 as usize + 4].fill(0xFF);
    let slices = [
        (
            "text in the Call Stack",
            vec![text(layout.stack_offset, 4)],
            0,
            out_of_bounds(layout.stack_offset, 4),
        ),
        (
            "text in the guard page below .data",
            vec![text(layout.data_offset - 4, 4)],
            0,
            out_of_bounds(layout.data_offset - 4, 4),
        ),
        (
            "text one byte past the exact .rodata size",
            vec![text(layout.rodata_offset, 4097)],
            0,
            out_of_bounds(layout.rodata_offset, 4097),
        ),
        (
            "text one byte below the frame tail",
            vec![text(frame_end - 17, 16)],
            16,
            out_of_bounds(frame_end - 17, 16),
        ),
        (
            "text in the frame tail",
            vec![text(frame_end - 16, 16)],
            16,
            Ok(()),
        ),
        (
            "text in .data + .bss",
            vec![text(layout.data_offset, 64)],
            0,
            Ok(()),
        ),
        (
            "text in the heap",
            vec![text(layout.heap_offset, 8)],
            0,
            Ok(()),
        ),
        (
            "invalid UTF-8",
            vec![text(bad_utf8, 4)],
            0,
            Err(LayoutError::InvalidUtf8 { index: 0 }),
        ),
        (
            "misaligned RGBA buffer",
            vec![rgba(layout.rodata_offset + 2, 4, 1, 1)],
            0,
            Err(LayoutError::InvalidRgbaBuffer {
                index: 0,
                src_w: 1,
                src_h: 1,
                offset: layout.rodata_offset + 2,
                len: 4,
            }),
        ),
        (
            "RGBA length mismatch",
            vec![rgba(layout.rodata_offset, 8, 2, 2)],
            0,
            Err(LayoutError::InvalidRgbaBuffer {
                index: 0,
                src_w: 2,
                src_h: 2,
                offset: layout.rodata_offset,
                len: 8,
            }),
        ),
    ];
    for (name, elements, frame_bytes_used, expected) in slices {
        assert_eq!(
            arena.capture(&mut solver, &elements, frame_bytes_used),
            expected,
            "{name}"
        );
    }

    let tail = layout.frame_arena_size - FRAME_ELEMENTS_OFFSET - 17 * size_of::<UiElement>() as u32;
    let mut aliased = vec![text(frame_end - tail, tail)];
    aliased.extend((1..17).map(|_| UiElement {
        parent_idx: 0,
        ..text(frame_end - tail, tail)
    }));
    assert_eq!(
        arena.capture(&mut solver, &aliased, tail),
        Err(LayoutError::TextScratchOverflow),
        "17 elements aliasing the whole frame tail"
    );

    let pixel_bytes = 32 * 32 * 4;
    let picture = rgba(layout.rodata_offset, pixel_bytes, 32, 32);
    let mut pictures = vec![picture; (MAX_FRAME_ARENA_SIZE / pixel_bytes) as usize];
    pictures[1..]
        .iter_mut()
        .for_each(|element| element.parent_idx = 0);
    assert_eq!(
        arena.capture(&mut solver, &pictures, 0),
        Ok(()),
        "elements aliasing one buffer up to the pixel limit"
    );
    pictures.push(pictures[1]);
    assert_eq!(
        arena.capture(&mut solver, &pictures, 0),
        Err(LayoutError::RgbaScratchOverflow),
        "one element past the pixel limit"
    );

    let overlap = |element_count: u32, frame_bytes_used: u32| {
        Err(LayoutError::FrameArenaOverlap {
            element_count,
            frame_bytes_used,
        })
    };
    let count_fill = layout.frame_arena_size / size_of::<UiElement>() as u32;
    arena.write_frame_header(count_fill, 0);
    assert_eq!(
        solver.capture_and_validate_pass0(&arena.view()),
        overlap(count_fill, 0),
        "elements alone overflow the Frame Arena"
    );
    arena.write_frame_header(0x0492_4925, 0);
    assert_eq!(
        solver.capture_and_validate_pass0(&arena.view()),
        overlap(0x0492_4925, 0),
        "element_count * 56 wraps u32"
    );

    assert_eq!(
        arena.capture(&mut solver, &[text(layout.stack_offset, 5)], 0),
        out_of_bounds(layout.stack_offset, 5)
    );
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
    assert_eq!(
        solved.emitted_primitives, 0,
        "a failed Pass 0 leaves nothing to solve"
    );
}

// Catches a text input header that Pass 0 accepts outside .data + .bss and the heap, with a length past its capacity, or with a capacity past its section or one that wraps u32, a valid field whose text in the snapshot keeps its capacity, and a field of one line that keeps the line breaks its guest wrote or a field of many lines that loses them.
#[test]
fn pass0_rejects_a_text_input_header_outside_its_contract() {
    let mut arena = TestArena::new();
    let layout = arena.layout;
    let data = layout.data_offset;
    arena.write_text_input(data, 5, b"hello");
    arena.write_text_input(data + 16, 9, b"abcdefgh");
    arena.write_text_input(layout.heap_offset, 3, b"abc");
    arena.write_text_input(layout.heap_offset + 16, 4, b"a\nb\r");
    let field = |text_offset: u32, capacity: u32| UiElement {
        id: FIELD,
        parent_idx: u32::MAX,
        layout_flags: LAYOUT_TEXT_INPUT,
        text_offset,
        text_len: capacity,
        ..Default::default()
    };
    let frame_end = layout.frame_arena_offset + layout.frame_arena_size;
    let mut solver = LayoutSolver::new();
    for (element, frame_bytes_used) in [
        (field(layout.rodata_offset, 8), 0),
        (field(frame_end - 16, 8), 16),
        (field(data + 16, 8), 0),
        (field(data + 48, 16), 0),
        (field(data, u32::MAX - 3), 0),
    ] {
        assert_eq!(
            arena.capture(&mut solver, &[element], frame_bytes_used),
            Err(LayoutError::InvalidTextInput { index: 0 }),
            "{element:?}"
        );
    }

    let root = UiElement {
        parent_idx: u32::MAX,
        ..Default::default()
    };
    let in_data = UiElement {
        parent_idx: 0,
        ..field(data, 8)
    };
    let in_heap = UiElement {
        id: OTHER_FIELD,
        parent_idx: 0,
        ..field(layout.heap_offset, 8)
    };
    let with_breaks = |id, flags| UiElement {
        id,
        parent_idx: 0,
        layout_flags: LAYOUT_TEXT_INPUT | flags,
        ..field(layout.heap_offset + 16, 8)
    };
    let one_line = with_breaks(id("one_line"), 0);
    let lines = with_breaks(id("lines"), LAYOUT_WRAP);
    let elements = [root, in_data, in_heap, one_line, lines];
    assert_eq!(arena.capture(&mut solver, &elements, 0), Ok(()));
    let texts = [1, 2, 3, 4].map(|index| solver.get_element_text(index));
    assert_eq!(texts, ["hello", "abc", "ab", "a\nb\r"]);
}

// Catches a Tab that follows the order of the ids after the duplicate check sorts them, a Shift+Tab that steps forward, and a requested focus that names no text input of the frame.
#[test]
fn pass0_keeps_the_fields_in_tree_order_and_drops_a_focus_request_for_anything_else() {
    let mut arena = TestArena::new();
    let mut elements = [1, 3, 2].map(|id| UiElement {
        id,
        parent_idx: 0,
        layout_flags: LAYOUT_TEXT_INPUT,
        text_offset: arena.layout.data_offset,
        text_len: 4,
        ..Default::default()
    });
    elements[0].parent_idx = u32::MAX;
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, &elements, 0).unwrap();
    let steps = [false, true].map(|is_backward| solver.find_next_text_input(1, is_backward));
    assert_eq!(steps, [Some(3), Some(2)]);

    let request_focus = |arena: &mut TestArena, solver: &mut LayoutSolver, id: u64| {
        let start = arena.layout.frame_arena_offset as usize
            + core::mem::offset_of!(FrameContext, requested_focus);
        arena.as_bytes_mut()[start..start + 8].copy_from_slice(&id.to_le_bytes());
        solver.capture_and_validate_pass0(&arena.view()).unwrap();
        solver.get_requested_focus()
    };
    let kept = [3, 7].map(|id| request_focus(&mut arena, &mut solver, id));
    assert_eq!(kept, [3, 0]);
}

// Catches `i32` overflow in Passes 1..4 from guest-controlled `u16` fields, nested rows of expanding children whose preferred width doubles per level past `i64`, the losses of a row of 100,000 shrinking children past `i64` (a panic in debug builds), and the column of a fluid masonry card at the widest width and gap.
#[test]
fn passes_1_to_4_survive_u16_extremes_without_overflow() {
    let mut arena = TestArena::new();
    let layout = arena.layout;
    let mut solver = LayoutSolver::new();
    let atlas = DeterministicAtlas;
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let viewport = ClipRect::from_viewport(0, 0, 1000, 600);

    let chars = 863u32;
    let rodata = layout.rodata_offset as usize;
    arena.as_bytes_mut()[rodata..rodata + chars as usize].fill(b'a');
    let wide_text = [
        UiElement {
            parent_idx: u32::MAX,
            layout_flags: LAYOUT_ROW,
            bg_color: 0x1111_1BFF,
            ..Default::default()
        },
        UiElement {
            parent_idx: 0,
            text_offset: layout.rodata_offset,
            text_len: chars,
            font_size: u16::MAX,
            bg_color: 0x3132_44FF,
            ..Default::default()
        },
    ];
    arena.capture(&mut solver, &wide_text, 0).unwrap();
    solver.solve(viewport, 0, 0, 0, 0, None, None, &atlas, &mut prims);
    let advance_26_6 = (u16::MAX as i64) * 38;
    let expected_w = ((chars as i64) * advance_26_6 + 63) >> 6;
    assert_eq!(prims[1].size[0] as i64, expected_w);

    let mut wide_row = vec![UiElement {
        parent_idx: u32::MAX,
        layout_flags: LAYOUT_ROW,
        bg_color: 0x1111_1BFF,
        ..Default::default()
    }];
    wide_row.extend((0..32_769).map(|_| UiElement {
        parent_idx: 0,
        width: u16::MAX,
        height: 10,
        bg_color: 0x3132_44FF,
        ..Default::default()
    }));
    arena.capture(&mut solver, &wide_row, 0).unwrap();
    let solved = solver.solve(viewport, 0, 0, 0, 0, None, None, &atlas, &mut prims);
    assert_eq!(
        solved.emitted_primitives, 2,
        "root and first child visible, the rest culled"
    );

    let mut nested_rows = vec![UiElement {
        parent_idx: u32::MAX,
        layout_flags: LAYOUT_ROW,
        ..Default::default()
    }];
    for row in (0..120).step_by(2) {
        for layout_flags in [LAYOUT_EXPAND_W, LAYOUT_ROW | LAYOUT_EXPAND_W] {
            nested_rows.push(UiElement {
                parent_idx: row,
                layout_flags,
                ..Default::default()
            });
        }
    }
    nested_rows.push(UiElement {
        parent_idx: 120,
        width: u16::MAX,
        height: 10,
        ..Default::default()
    });
    arena.capture(&mut solver, &nested_rows, 0).unwrap();
    solver.solve(viewport, 0, 0, 0, 0, None, None, &atlas, &mut prims);
    assert_eq!(solver.get_node_rect(0).w, 1000);

    let mut shrinking_row = vec![UiElement {
        parent_idx: u32::MAX,
        layout_flags: LAYOUT_ROW,
        gap: u16::MAX,
        ..Default::default()
    }];
    shrinking_row.extend((0..100_000).map(|_| UiElement {
        parent_idx: 0,
        layout_flags: LAYOUT_WRAP,
        text_offset: layout.rodata_offset,
        text_len: 8,
        font_size: u16::MAX,
        padding: [0, u16::MAX, 0, u16::MAX],
        ..Default::default()
    }));
    arena.capture(&mut solver, &shrinking_row, 0).unwrap();
    solver.solve(viewport, 0, 0, 0, 0, None, None, &atlas, &mut prims);
    let min_w = 2 * i32::from(u16::MAX);
    assert!((1..=100_000).all(|index| solver.get_node_rect(index).w == min_w));

    let mut ui = solver.begin_host_frame(0, 0);
    ui.container(Style::new().masonry().gap(u16::MAX), |ui| {
        ui.node(Style::new().w(u16::MAX).expand_w().h(10));
    });
    solver.solve(viewport, 0, 0, 0, 0, None, None, &atlas, &mut prims);
    assert_eq!(solver.get_node_rect(1).w, i32::from(u16::MAX));
}

// Catches pixel loss in `LAYOUT_EXPAND_W` / `LAYOUT_EXPAND_H` when integer division has a
// non-zero remainder (`100 / 3`) or an expanding child whose content takes more than an equal
// share, and verifies cross-axis expand (`LAYOUT_EXPAND_W` in `LAYOUT_COL`).
#[test]
fn pass2_and_pass4_conserve_exact_pixels_across_main_and_cross_axes() {
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    let atlas = DeterministicAtlas;
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];

    let elements = [
        UiElement {
            parent_idx: u32::MAX,
            layout_flags: LAYOUT_ROW,
            padding: [10, 13, 10, 13],
            gap: 7,
            bg_color: 0x11111BFF,
            ..Default::default()
        },
        UiElement {
            parent_idx: 0,
            width: 100,
            layout_flags: LAYOUT_EXPAND_H,
            bg_color: 0x313244FF,
            ..Default::default()
        },
        UiElement {
            parent_idx: 0,
            layout_flags: LAYOUT_COL | LAYOUT_EXPAND_W | LAYOUT_EXPAND_H,
            bg_color: 0x45475AFF,
            ..Default::default()
        },
        UiElement {
            parent_idx: 2,
            width: 80,
            height: 30,
            bg_color: 0x585B70FF,
            ..Default::default()
        },
        UiElement {
            parent_idx: 0,
            layout_flags: LAYOUT_EXPAND_W | LAYOUT_EXPAND_H,
            bg_color: 0x313244FF,
            ..Default::default()
        },
        UiElement {
            parent_idx: 0,
            layout_flags: LAYOUT_EXPAND_W | LAYOUT_EXPAND_H,
            bg_color: 0x313244FF,
            ..Default::default()
        },
    ];

    arena.capture(&mut solver, &elements, 0).unwrap();
    solver.solve(
        ClipRect::from_viewport(0, 0, 1000, 600),
        0,
        0,
        0,
        0,
        None,
        None,
        &atlas,
        &mut prims,
    );

    // Conservation law: sum of the 4 row children's widths + horizontal padding (26) + 3 gaps (21) == 1000.
    let (w1, w2, w4, w5) = (
        prims[1].size[0] as i32,
        prims[2].size[0] as i32,
        prims[4].size[0] as i32,
        prims[5].size[0] as i32,
    );
    assert_eq!(w1 + w2 + w4 + w5 + 26 + 3 * 7, 1000);
    let shares = [w2, w4, w5];
    assert!(shares.iter().max().unwrap() - shares.iter().min().unwrap() <= 1);

    // Cross-axis expand law: all `LAYOUT_EXPAND_H` children take `inner_h = 600 - 20 = 580`.
    for idx in [1, 2, 4, 5] {
        assert_eq!(prims[idx].size[1] as i32, 580);
    }
}

// Catches Pass 3 vs Pass 4 line-break divergence and a short child off the middle of its line, and
// verifies 0-guest-cycle resize reflow (`1000x600` -> `500x600` -> `300x600`) on one snapshot.
#[test]
fn zero_guest_cycle_resize_reflows_wrapped_rows_and_text() {
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    let atlas = DeterministicAtlas;
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];

    let elements = [
        UiElement {
            parent_idx: u32::MAX,
            layout_flags: LAYOUT_COL,
            bg_color: 0x11111BFF,
            ..Default::default()
        },
        UiElement {
            parent_idx: 0,
            layout_flags: LAYOUT_ROW | LAYOUT_WRAP | LAYOUT_EXPAND_W | ALIGN_CENTER_CROSS,
            bg_color: 0x1E1E2EFF,
            ..Default::default()
        },
        UiElement {
            parent_idx: 1,
            width: 300,
            height: 20,
            bg_color: 0x313244FF,
            ..Default::default()
        },
        UiElement {
            parent_idx: 1,
            width: 200,
            height: 100,
            bg_color: 0x45475AFF,
            ..Default::default()
        },
        UiElement {
            parent_idx: 1,
            width: 300,
            height: 100,
            bg_color: 0x585B70FF,
            ..Default::default()
        },
        UiElement {
            parent_idx: 0,
            layout_flags: LAYOUT_EXPAND_W,
            height: 40,
            bg_color: 0xCBA6F7FF,
            ..Default::default()
        },
    ];

    // Capture once (simulating 1 guest `render()`), then pass `arena: None` across all resizes.
    arena.capture(&mut solver, &elements, 0).unwrap();

    // 1. Wide viewport (`1000x600`): 1 row of height `100 px`; footer at `y = 100`, `width = 1000`.
    solver.solve(
        ClipRect::from_viewport(0, 0, 1000, 600),
        0,
        0,
        0,
        0,
        None,
        None,
        &atlas,
        &mut prims,
    );
    assert_eq!(
        (prims[1].size, prims[4].pos, prims[5].pos, prims[5].size[0]),
        ([1000.0, 100.0], [500.0, 0.0], [0.0, 100.0], 1000.0)
    );
    assert_eq!(prims[2].pos, [0.0, 40.0]);

    // 2. Medium resize (`500x600`): forward order packs (`300x20` + `200x100` -> row 1 height 100)
    // and wraps `300x100` onto row 2 (`y = 100`), growing height to `200 px` and pushing footer to `y = 200`.
    solver.solve(
        ClipRect::from_viewport(0, 0, 500, 600),
        0,
        0,
        0,
        0,
        None,
        None,
        &atlas,
        &mut prims,
    );
    assert_eq!(
        (prims[1].size, prims[4].pos, prims[5].pos, prims[5].size[0]),
        ([500.0, 200.0], [0.0, 100.0], [0.0, 200.0], 500.0)
    );
    assert_eq!(prims[2].pos, [0.0, 40.0]);

    // 3. Narrow resize (`300x600`): all 3 children stack onto 3 rows (`20 + 100 + 100 = 220 px`),
    // pushing the footer down to `y = 220`, `width = 300`.
    solver.solve(
        ClipRect::from_viewport(0, 0, 300, 600),
        0,
        0,
        0,
        0,
        None,
        None,
        &atlas,
        &mut prims,
    );
    assert_eq!(prims[1].size, [300.0, 220.0]);
    assert_eq!(
        (prims[3].pos, prims[4].pos, prims[5].pos, prims[5].size[0]),
        ([0.0, 20.0], [0.0, 120.0], [0.0, 220.0], 300.0)
    );

    // Multi-space text wrapping preserves intermediate words ("a b") and re-measures from phase 0,
    // falling back to character-boundary wrapping when a single word exceeds `limit_px`.
    let mut lines = Vec::new();
    for_each_text_line("a b cdefg", 10, Some(32), true, &atlas, |s, w, off| {
        lines.push((s, w, off));
        ControlFlow::Continue(())
    });
    assert_eq!(lines, vec![("a b", 18, 0), ("cdefg", 30, 4)]);

    lines.clear();
    for_each_text_line("a b cdefg", 10, Some(28), true, &atlas, |s, w, off| {
        lines.push((s, w, off));
        ControlFlow::Continue(())
    });
    assert_eq!(lines, vec![("a b", 18, 0), ("cdef", 24, 4), ("g", 6, 8)]);
}

// Catches a solve at a scroll past the end of the content, which drew the cards above the viewport and hit tested the pointer where nothing was drawn.
#[test]
fn a_scroll_past_the_end_solves_at_the_end() {
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    let atlas = DeterministicAtlas;
    arena
        .capture(&mut solver, &build_card_list(100), 0)
        .unwrap();
    let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
    let mut at_end = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let mut past_end = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let content_h = solver
        .solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut at_end)
        .content_h;
    assert_eq!(content_h, 8_000);
    let end = solver.solve(
        viewport,
        content_h - 800,
        500,
        790,
        0,
        None,
        None,
        &atlas,
        &mut at_end,
    );
    let past = solver.solve(
        viewport,
        content_h + 5_000,
        500,
        790,
        0,
        None,
        None,
        &atlas,
        &mut past_end,
    );
    assert_eq!(end.hot_id, 100);
    assert_eq!(past.hot_id, end.hot_id);
    assert_eq!(past.emitted_primitives, end.emitted_primitives);
    assert_eq!(
        past_end[..past.emitted_primitives],
        at_end[..end.emitted_primitives]
    );
}

// Catches `u16` coordinate overflow (`800,000 px > 65,535`), negative `scroll_y` underflow,
// viewport culling leaks, and click-through hit-testing on clipped elements across 10,000 cards.
#[test]
fn ten_thousand_cards_scroll_culling_and_clipped_hit_testing() {
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    let atlas = DeterministicAtlas;
    let elements = build_card_list(10_000);

    arena.capture(&mut solver, &elements, 0).unwrap();

    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    // Scroll down to `scroll_y = 400_000 px` (card #5001 at `y = 0`, well beyond `u16::MAX = 65,535`).
    let res = solver.solve(
        ClipRect::from_viewport(0, 0, 1000, 800),
        400_000,
        500,
        10,
        0,
        None,
        None,
        &atlas,
        &mut prims,
    );

    // Root + 12 visible/shadow-touching cards = 13 primitives (9,988 off-screen cards culled!).
    assert_eq!(res.emitted_primitives, 13);
    // Mouse at `(500, 10)` hits card #5001 (`y = 0..80`), NOT card #5000 (`y = -80..0`).
    assert_eq!(res.hot_id, 5001);

    // A five-slot slice catches a write cursor that advances without writing or writes without advancing.
    let mut capped = [GpuPrimitive::default(); 5];
    let capped_res = solver.solve(
        ClipRect::from_viewport(0, 0, 1000, 800),
        400_000,
        500,
        10,
        0,
        None,
        None,
        &atlas,
        &mut capped,
    );
    assert_eq!(
        capped_res,
        LayoutSolveResult {
            hot_id: 5001,
            hot_index: Some(5001),
            is_hot_pressable: false,
            emitted_primitives: 5,
            dropped_primitives: 8,
            content_h: 800_000,
        }
    );
    assert_eq!(capped[..], prims[..5]);
}

// Catches an index hit test that skips id 0 elements or finds an element of a solve that was forgotten, swapped out or cleared, and a node rect or clip that misses the scroll offset.
#[test]
fn the_index_hit_test_finds_the_scrolled_card_and_an_element_without_an_id() {
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    let atlas = DeterministicAtlas;
    let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
    arena
        .capture(&mut solver, &build_card_list(10_000), 0)
        .unwrap();
    solver.solve(viewport, 400_000, 500, 10, 0, None, None, &atlas, &mut []);
    assert_eq!(solver.hit_test_index(500, 10), Some(5001));
    let card = solver.get_node_rect(5001);
    assert_eq!([card.y, card.h], [0, 80]);
    assert_eq!(
        solver.get_node_clip(5001),
        ClipRect::from_viewport(0, 0, 1000, 80)
    );
    solver.forget_solve();
    assert_eq!(solver.hit_test_index(500, 10), None);
    solver.solve(viewport, 400_000, 500, 10, 0, None, None, &atlas, &mut []);
    solver.swap_frame(&mut CapturedFrame::default());
    assert_eq!(solver.hit_test_index(500, 10), None);

    let mut ui = solver.begin_host_frame(0, 0);
    ui.container(Style::new().col().pad(10), |ui| {
        ui.node(Style::new().w(100).h(50));
    });
    assert_eq!(solver.hit_test_index(50, 30), None);
    solver.solve(viewport, 0, 50, 30, 0, None, None, &atlas, &mut []);
    assert_eq!(solver.hit_test(50, 30), 0);
    assert_eq!(solver.hit_test_index(50, 30), Some(1));
}

// Catches a short tree that reports the viewport as its content height after Pass 4A stretches the root, while the 10,000-card test pins the tall case at 800,000.
#[test]
fn a_short_tree_reports_its_own_height_while_its_root_stretches_to_the_viewport() {
    let mut solver = LayoutSolver::new();
    let atlas = DeterministicAtlas;
    let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
    let mut ui = solver.begin_host_frame(0, 0);
    ui.container(Style::new().col().pad(10).gap(4), |ui| {
        ui.node(Style::new().w(100).h(50));
        ui.node(Style::new().w(100).h(50));
    });
    let short = solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
    assert_eq!(short.content_h, 124);
    assert_eq!(solver.get_node_rect(0).h, 800);
}

// Catches an expanding child that takes its share of the parent height before the parent took its share, a share that loses the odd pixel, a root with a fixed height stretched to the viewport, a column that centers children that took all its free height, and a list of expanding nodes kept from the frame before.
#[test]
fn expanding_children_share_the_final_height_of_their_parent_down_the_tree() {
    let mut solver = LayoutSolver::new();
    let atlas = DeterministicAtlas;
    let viewport = ClipRect::from_viewport(0, 0, 400, 500);
    let node = |height| Style::new().w(10).h(height);
    for _ in 0..2 {
        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().col().h(300), |ui| {
            ui.node(node(40));
            let column = Style::new().col().center_main().expand_h().w(100);
            ui.container(column, |ui| {
                ui.node(node(10).expand_h());
                ui.node(node(10).expand_h());
                ui.node(node(3));
            });
            ui.node(node(10).expand_h());
            ui.container(Style::new().col().center_main().h(60), |ui| {
                ui.node(node(20));
            });
        });
        solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
        let spans: Vec<[i32; 2]> = (1..9)
            .map(|index| {
                let rect = solver.get_node_rect(index);
                [rect.y, rect.h]
            })
            .collect();
        assert_eq!(
            spans,
            [
                [0, 40],
                [40, 106],
                [40, 51],
                [91, 52],
                [143, 3],
                [146, 94],
                [240, 60],
                [260, 20]
            ]
        );
    }
}

#[test]
fn an_expanding_wrap_text_and_wrap_row_share_the_free_width_of_a_row_and_break_into_lines() {
    let mut solver = LayoutSolver::new();
    let atlas = DeterministicAtlas;
    let message = "word ".repeat(40);
    let mut ui = solver.begin_host_frame(0, 0);
    ui.container(Style::new().row().w(400).pad(8).gap(8), |ui| {
        ui.node(Style::new().w(16).h(16));
        ui.text(Style::new().wrap().expand_w().font(14), &message);
        ui.container(Style::new().row().wrap().expand_w().gap(8), |ui| {
            for _ in 0..4 {
                ui.node(Style::new().w(60).h(10));
            }
        });
        ui.node(Style::new().w(80).h(24));
    });
    let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
    solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
    let row = solver.get_node_rect(0);
    let [icon, text, cards, button] = [1, 2, 3, 8].map(|index| solver.get_node_rect(index));
    assert_eq!(icon.w + text.w + cards.w + button.w + 3 * 8 + 2 * 8, row.w);
    assert!(text.h > atlas.line_height(14));
    assert!(cards.h > 10);
    assert!(button.x + button.w <= row.x + row.w - 8);
}

#[test]
fn a_child_wider_than_its_parent_stops_at_the_parent_unless_it_sets_a_width_or_holds_pixels() {
    let mut solver = LayoutSolver::new();
    let atlas = DeterministicAtlas;
    let paragraph = "word ".repeat(200);
    let mut ui = solver.begin_host_frame(0, 0);
    ui.container(Style::new().col(), |ui| {
        ui.container(Style::new().col().expand_w(), |ui| {
            ui.node(Style::new().w(800).h(20));
            ui.text(Style::new().wrap().expand_w().font(14), &paragraph);
            ui.text(Style::new().wrap().font(14), &paragraph);
        });
        ui.container(Style::new().col().w(200), |ui| {
            ui.node(Style::new().w(300).expand_w().h(10));
        });
        ui.container(Style::new().col().w(100), |ui| {
            ui.container(Style::new().col(), |ui| {
                ui.rgba_buffer(Style::new(), &[], 160, 10);
            });
        });
    });
    let viewport = ClipRect::from_viewport(0, 0, 500, 800);
    solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
    let [section, filling, hugging, sized, frame, pixels] =
        [1, 3, 4, 6, 8, 9].map(|index| solver.get_node_rect(index));
    assert_eq!([section.w, filling.w, hugging.w], [500, 500, 500]);
    assert!(filling.h > atlas.line_height(14) && hugging.h > atlas.line_height(14));
    assert_eq!([sized.w, frame.w, pixels.w], [300, 100, 160]);
}

#[test]
fn a_row_without_a_width_gives_each_expanding_child_room_for_the_widest_one() {
    let mut solver = LayoutSolver::new();
    let atlas = DeterministicAtlas;
    let mut ui = solver.begin_host_frame(0, 0);
    ui.container(Style::new().col(), |ui| {
        ui.container(Style::new().row().pad(4).gap(8), |ui| {
            for width in [120, 40] {
                ui.container(Style::new().col().expand_w(), |ui| {
                    ui.node(Style::new().w(width).h(10));
                });
            }
        });
    });
    let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
    solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
    let [row, wide, wide_content, narrow, narrow_content] =
        [1, 2, 3, 4, 5].map(|index| solver.get_node_rect(index));
    assert_eq!(wide.w + narrow.w + 8 + 2 * 4, row.w);
    assert!(wide.w >= wide_content.w && narrow.w >= narrow_content.w);
}

// Catches a row that leaves the widths of its permille children in the free width of its expanding children, a share computed per child that loses the odd pixel, a permille child that drops the width its row wrote, and a permille above 1000 that is not cut to the whole row.
#[test]
fn a_row_hands_its_permille_children_their_shares_before_its_expanding_children_take_the_rest() {
    let mut solver = LayoutSolver::new();
    let atlas = DeterministicAtlas;
    let row = Style::new().row().w(1003 + 2 * 4).pad(4);
    let share = |permille| Style::new().w_permille(permille).h(10);
    let expanding = Style::new().expand_w().h(10);
    let mut ui = solver.begin_host_frame(0, 0);
    ui.container(Style::new().col(), |ui| {
        ui.container(row.gap(7), |ui| {
            ui.node(share(300));
            ui.node(expanding);
        });
        ui.container(row.gap(7), |ui| {
            ui.node(share(333));
            ui.node(share(333));
            ui.node(expanding);
        });
        ui.container(row, |ui| {
            for permille in [333, 333, 334] {
                ui.node(share(permille));
            }
        });
        ui.container(row, |ui| {
            ui.node(share(1500));
        });
    });
    let viewport = ClipRect::from_viewport(0, 0, 1200, 800);
    solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
    let widths = [2, 3, 5, 6, 7, 9, 10, 11, 13].map(|index| solver.get_node_rect(index).w);
    assert_eq!(widths, [300, 696, 333, 334, 322, 333, 334, 336, 1003]);
}

// Catches a permille child of a column, a wrap row or an overlay that takes the width of the row walk or counts in the free width of its row, an overlay above 1000 that is not cut to its parent, a root that ignores the flag, and a parent with no width that counts a permille child in its own width.
#[test]
fn a_permille_child_takes_its_share_of_the_inner_width_of_any_other_parent_and_the_root_of_the_viewport()
 {
    let mut solver = LayoutSolver::new();
    let atlas = DeterministicAtlas;
    let share = |permille| Style::new().w_permille(permille).h(10);
    let mut ui = solver.begin_host_frame(0, 0);
    ui.container(Style::new().col().w_permille(750), |ui| {
        ui.container(Style::new().col().w(403), |ui| {
            ui.node(share(250));
        });
        ui.container(Style::new().row().wrap().w(403), |ui| {
            ui.node(share(500));
        });
        ui.container(Style::new().row().w(403), |ui| {
            ui.node(Style::new().expand_w().h(10));
            ui.node(share(1500).overlay());
        });
        ui.container(Style::new().col(), |ui| {
            ui.node(Style::new().w(400).h(10));
            ui.node(share(500));
        });
    });
    let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
    solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
    let widths = [0, 2, 4, 6, 7, 10].map(|index| solver.get_node_rect(index).w);
    assert_eq!(widths, [750, 100, 201, 403, 403, 200]);
}

// Catches a row walk that skips a permille child of 0, which then keeps the width it got in an earlier solve because the scratch is never zeroed, and a permille child that keeps the width of an earlier size of its row.
#[test]
fn a_permille_child_of_a_row_follows_its_row_and_keeps_no_width_of_an_earlier_solve() {
    let mut solver = LayoutSolver::new();
    let atlas = DeterministicAtlas;
    let build_row = |solver: &mut LayoutSolver, permille| {
        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().row(), |ui| {
            ui.node(Style::new().w_permille(permille).h(10));
            ui.node(Style::new().expand_w().h(10));
        });
    };
    let solve_share = |solver: &mut LayoutSolver, view_w| {
        let viewport = ClipRect::from_viewport(0, 0, view_w, 800);
        solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
        solver.get_node_rect(1).w
    };
    build_row(&mut solver, 500);
    assert_eq!(solve_share(&mut solver, 1000), 500);
    assert_eq!(solve_share(&mut solver, 600), 300);
    build_row(&mut solver, 0);
    assert_eq!(solve_share(&mut solver, 600), 0);
}

// Catches an element with both the permille and the expand flag that counts as an expanding child of its row, so the real expanding child loses its width or a centered row stops centering.
#[test]
fn an_element_with_the_permille_and_the_expand_flag_is_a_permille_child_of_its_row() {
    let mut solver = LayoutSolver::new();
    let atlas = DeterministicAtlas;
    let fit = Style::new().w(100).h(10);
    let both = Style::new().w_permille(250).expand_w().h(10);
    let mut ui = solver.begin_host_frame(0, 0);
    ui.container(Style::new().col(), |ui| {
        ui.container(Style::new().row().w(400).gap(10), |ui| {
            ui.node(fit);
            ui.node(both);
            ui.node(Style::new().expand_w().h(10));
        });
        ui.container(Style::new().row().center_main().w(400).gap(10), |ui| {
            ui.node(fit);
            ui.node(both);
        });
    });
    let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
    solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
    let spans = [2, 3, 4, 6, 7].map(|index| {
        let rect = solver.get_node_rect(index);
        [rect.x, rect.w]
    });
    assert_eq!(
        spans,
        [[0, 100], [110, 100], [220, 180], [95, 100], [205, 100]]
    );
}

// Catches a row too narrow for a paragraph and a button that pushes the button past its edge, a button that gives up width to the paragraph, and a paragraph that keeps its shrunk width once its row fits again.
#[test]
fn a_paragraph_beside_a_button_in_a_narrow_row_wraps_and_leaves_the_button_whole() {
    let mut solver = LayoutSolver::new();
    let atlas = DeterministicAtlas;
    let mut ui = solver.begin_host_frame(0, 0);
    ui.container(Style::new().col(), |ui| {
        ui.container(Style::new().row().gap(8), |ui| {
            ui.text(Style::new().wrap().font(10), &"word ".repeat(10));
            ui.button(HOST_BUTTON, "Go", Variant::Secondary);
        });
    });
    let mut solve_row = |view_w| {
        let viewport = ClipRect::from_viewport(0, 0, view_w, 800);
        solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
        [1, 2, 3].map(|index| solver.get_node_rect(index))
    };
    let wide = solve_row(1000);
    let [row, text, button] = solve_row(200);
    assert_eq!(button.w, wide[2].w);
    assert_eq!(button.x + button.w, row.x + row.w);
    assert!(text.h > wide[1].h);
    assert_eq!(solve_row(1000), wide);
}

// Catches a running sum replaced by a product per child that loses the odd pixel, a column that sums the minimums of its children or counts its gaps, a row that shrinks below its summed minimum, a text with no wrap or a picture that shrinks, a deficit past the room that pushes a child below its minimum, a centered row in deficit that shifts its children or counts an overlay in its room, an expanding child that takes a negative share or counts in the room, and a permille child that loses its share.
#[test]
fn a_row_in_deficit_shrinks_each_fit_child_in_proportion_to_its_room_above_its_minimum() {
    let mut solver = LayoutSolver::new();
    let atlas = DeterministicAtlas;
    let wrap = Style::new().wrap().font(10);
    let long = "word ".repeat(10);
    let short = "word ".repeat(4);
    let node = |width| Style::new().w(width).h(10);
    let mut ui = solver.begin_host_frame(0, 0);
    ui.container(Style::new().col(), |ui| {
        ui.container(Style::new().row().w(306).pad(3).gap(7), |ui| {
            ui.container(Style::new().col().pad(5).gap(6), |ui| {
                ui.text(wrap, &long);
                ui.node(node(40));
                ui.node(node(20));
            });
            ui.container(Style::new().row().pad(5).gap(4), |ui| {
                ui.text(wrap, &short);
                ui.node(node(20));
            });
        });
        ui.container(Style::new().row().center_main().w(200).gap(8), |ui| {
            ui.text(Style::new().font(10), "label");
            ui.text(wrap, &long);
            ui.node(Style::new().overlay().w(40).h(10));
        });
        ui.container(Style::new().row().w(50).gap(8), |ui| {
            ui.text(wrap.pad(2), &long);
            ui.node(node(60));
        });
        ui.container(Style::new().row().w(330).gap(8), |ui| {
            ui.container(Style::new().col().expand_w(), |ui| {
                ui.text(wrap, &long);
                ui.node(node(30));
            });
            ui.text(wrap, &long);
            ui.text(wrap, &short);
        });
        ui.container(Style::new().row().w(200).gap(8), |ui| {
            ui.node(Style::new().w_permille(500).h(10));
            ui.text(wrap, &long);
            ui.rgba_buffer(Style::new(), &[], 30, 10);
        });
    });
    let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
    solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
    let widths = [2, 6, 7, 10, 11, 14, 15, 17, 20, 21, 23, 24, 25]
        .map(|index| solver.get_node_rect(index).w);
    assert_eq!(
        widths,
        [193, 100, 66, 30, 162, 4, 60, 0, 225, 89, 100, 54, 30]
    );
    assert_eq!(solver.get_node_rect(10).x, 0);
}

// Catches a row walk that skips a row in deficit where no child has room, which leaves its children the widths of an earlier frame because the scratch is never zeroed, and a Pass 1 that keeps the minimum widths measured for the frame before.
#[test]
fn a_row_in_deficit_keeps_no_width_and_no_minimum_of_an_earlier_frame() {
    let mut solver = LayoutSolver::new();
    let atlas = DeterministicAtlas;
    let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
    let wrapping = ([Style::new().wrap(); 2], [46, 46]);
    let fixed = ([Style::new().w(70), Style::new().w(50)], [70, 50]);
    for (children, widths) in [wrapping, fixed, wrapping] {
        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().col(), |ui| {
            ui.container(Style::new().row().w(100).gap(8), |ui| {
                for child in children {
                    ui.text(child.font(10), "word word word");
                }
            });
        });
        solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
        assert_eq!([2, 3].map(|index| solver.get_node_rect(index).w), widths);
    }
}

// Catches parts joined out of order, a number in the middle that loses its digits, and an empty part that moves the offset of the next text.
#[test]
fn a_host_text_of_three_parts_with_a_number_in_the_middle_and_an_empty_part_lands_as_one_text() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0, 0);
    let text_style = Style::new().font(16).text_color(HOST_TEXT_COLOR);
    ui.container(Style::new().col(), |ui| {
        ui.text(text_style, ("cards: ", 10_000, ""));
        ui.text(text_style, "after");
    });
    let texts: Vec<&str> = (0..3).map(|index| solver.get_element_text(index)).collect();
    assert_eq!(texts, ["", "cards: 10000", "after"]);
}

// Catches a wrong offset into text_scratch, a wrong current_parent after a container closes, and a button that turns into a container plus a text.
#[test]
fn a_host_frame_built_with_nak_ui_lands_in_the_solver_with_its_parents_texts_and_one_element_per_button()
 {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0, 0);
    let text_style = Style::new().font(16).text_color(HOST_TEXT_COLOR);
    ui.container(Style::new().col().pad(8).gap(4).bg(HOST_ROOT_BG), |ui| {
        ui.container(Style::new().col().gap(4), |ui| {
            ui.text(text_style, "first");
            ui.text(text_style, "second");
        });
        ui.text(text_style, format_args!("count {}", 42));
        ui.button(HOST_BUTTON, "Go", Variant::Secondary);
    });
    assert_eq!(ui.get_element_count(), 6);

    let parents: Vec<u32> = solver
        .elements()
        .iter()
        .map(|element| element.parent_idx)
        .collect();
    assert_eq!(parents, [u32::MAX, 0, 1, 1, 0, 0]);
    let texts: Vec<&str> = (0..6).map(|index| solver.get_element_text(index)).collect();
    assert_eq!(texts, ["", "", "first", "second", "count 42", "Go"]);
    assert_eq!(solver.elements()[5].id, HOST_BUTTON);
    let glyphs: usize = texts
        .iter()
        .map(|text| text.chars().filter(|ch| !ch.is_whitespace()).count())
        .sum();

    let atlas = DeterministicAtlas;
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let solved = solver.solve(
        ClipRect::from_viewport(0, 0, 400, 300),
        0,
        0,
        0,
        0,
        None,
        None,
        &atlas,
        &mut prims,
    );
    assert_eq!(solved.emitted_primitives, 2 + glyphs);
}

// Catches an overlay that still takes space in its parent's flow, moves an in-flow sibling, or lands away from its anchored corner.
#[test]
fn overlays_leave_the_flow_untouched_and_land_at_the_inner_origin_the_center_and_the_bottom_right_corner()
 {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0, 0);
    let root = Style::new()
        .row()
        .center_main()
        .w(400)
        .h(300)
        .pad(10)
        .gap(8)
        .bg(HOST_ROOT_BG);
    ui.container(root, |ui| {
        ui.node(Style::new().overlay().expand_w().h(20).bg(HOST_ROOT_BG));
        ui.node(Style::new().w(100).h(50).bg(HOST_ROOT_BG));
        let centered = Style::new()
            .col()
            .center_main()
            .gap(4)
            .overlay()
            .anchor_center()
            .w(100)
            .h(60)
            .bg(HOST_ROOT_BG);
        ui.container(centered, |ui| {
            ui.node(Style::new().w(40).h(20).bg(HOST_ROOT_BG));
            ui.node(Style::new().overlay().expand_h().w(20).bg(HOST_ROOT_BG));
        });
        ui.node(
            Style::new()
                .overlay()
                .anchor_right()
                .anchor_bottom()
                .w(40)
                .h(30)
                .bg(HOST_ROOT_BG),
        );
    });

    let atlas = DeterministicAtlas;
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let solved = solver.solve(
        ClipRect::from_viewport(0, 0, 400, 300),
        0,
        0,
        0,
        0,
        None,
        None,
        &atlas,
        &mut prims,
    );
    assert_eq!(solved.emitted_primitives, 7);
    let boxes: Vec<[[f32; 2]; 2]> = prims[..7]
        .iter()
        .map(|prim| [prim.pos, prim.size])
        .collect();
    assert_eq!(
        boxes,
        [
            [[0.0, 0.0], [400.0, 300.0]],
            [[10.0, 10.0], [380.0, 20.0]],
            [[150.0, 10.0], [100.0, 50.0]],
            [[150.0, 120.0], [100.0, 60.0]],
            [[150.0, 140.0], [40.0, 20.0]],
            [[150.0, 120.0], [20.0, 60.0]],
            [[350.0, 260.0], [40.0, 30.0]],
        ]
    );
}

// Catches a masonry card placed under a taller column, a card placed without the container's content origin, a container height measured by the row wrap rule, and a block of columns off the middle.
#[test]
fn masonry_packs_cards_into_the_shortest_column_reflows_on_resize_and_centers_its_columns() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0, 0);
    ui.container(Style::new().masonry().center_main().pad(5).gap(10), |ui| {
        for height in [100, 60, 80, 50] {
            ui.node(Style::new().w(100).h(height));
        }
    });
    let atlas = DeterministicAtlas;
    let viewport = |width| ClipRect::from_viewport(0, 0, width, 400);
    let read_positions = |solver: &LayoutSolver| {
        [1, 2, 3, 4].map(|index| {
            let rect = solver.get_node_rect(index);
            [rect.x, rect.y]
        })
    };

    let solved = solver.solve(viewport(220), 0, -1, -1, 0, None, None, &atlas, &mut []);
    assert_eq!(solved.content_h, 170);
    assert_eq!(
        read_positions(&solver),
        [[5, 5], [115, 5], [115, 75], [5, 115]]
    );
    let solved = solver.solve(viewport(330), 0, -1, -1, 0, None, None, &atlas, &mut []);
    assert_eq!(solved.content_h, 130);
    assert_eq!(
        read_positions(&solver),
        [[5, 5], [115, 5], [225, 5], [115, 75]]
    );
    let wide = viewport(600);
    solver.solve(wide, 0, -1, -1, 0, None, None, &atlas, &mut []);
    let [first, .., last] = [1, 2, 3, 4].map(|index| solver.get_node_rect(index));
    assert!(read_positions(&solver).iter().all(|&[_, y]| y == 5));
    assert!((first.x - 5).abs_diff(600 - 5 - (last.x + last.w)) <= 1);
}

// Catches a fluid card that keeps its own width or takes the whole masonry, a column width that counts one gap too many, a count of columns that wants a gap after the last column, a card below its width in a masonry narrower than one column, a card text that keeps its lines on a resize, and an overlay of a masonry that takes a column width.
#[test]
fn fluid_masonry_cards_share_the_inner_width_in_as_many_columns_as_fit_and_wrap_their_text_again() {
    let mut solver = LayoutSolver::new();
    let atlas = DeterministicAtlas;
    let card = Style::new().col().w(100).expand_w();
    let mut ui = solver.begin_host_frame(0, 0);
    ui.container(Style::new().col(), |ui| {
        ui.container(Style::new().masonry().expand_w().pad(5).gap(10), |ui| {
            ui.container(card, |ui| {
                ui.text(Style::new().wrap().expand_w().font(10), &"word ".repeat(8));
            });
            for height in [60, 80, 50] {
                ui.node(card.h(height));
            }
            ui.node(Style::new().overlay().w(50).expand_w().h(4));
        });
    });
    let mut solve_at = |view_w| {
        let viewport = ClipRect::from_viewport(0, 0, view_w, 800);
        let solved = solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
        let cards = [2, 4, 5, 6].map(|index| {
            let rect = solver.get_node_rect(index);
            [rect.x, rect.w]
        });
        let [text_card, overlay] = [2, 7].map(|index| solver.get_node_rect(index));
        (cards, text_card.h, solved.content_h, overlay.w)
    };
    let three_columns = [[5, 101], [116, 101], [227, 101], [5, 101]];
    assert_eq!(solve_at(335), (three_columns, 39, 109, 325));
    let two_columns = [[5, 125], [140, 125], [5, 125], [140, 125]];
    assert_eq!(solve_at(270), (two_columns, 26, 130, 260));
    assert_eq!(solve_at(90), ([[5, 100]; 4], 39, 269, 80));
}

// Catches more than 16 columns, a division by zero for an expanding child with no width in a masonry with no gap, and a column width given to a child of a column with a stray masonry bit or of a wrap row with no masonry flag.
#[test]
fn a_fluid_masonry_stops_at_sixteen_columns_and_only_a_masonry_child_with_a_width_takes_a_column() {
    let mut solver = LayoutSolver::new();
    let atlas = DeterministicAtlas;
    let fluid = Style::new().w(20).expand_w().h(10);
    let mut ui = solver.begin_host_frame(0, 0);
    ui.container(Style::new().col(), |ui| {
        ui.container(Style::new().masonry().w(1000).gap(4), |ui| {
            for _ in 0..17 {
                ui.node(fluid);
            }
        });
        ui.container(Style::new().masonry().w(300), |ui| {
            ui.node(Style::new().expand_w().h(10));
            ui.node(Style::new().expand_w().h(10));
        });
        for parent in [Style::new().masonry().col(), Style::new().row().wrap()] {
            ui.container(parent.w(300).gap(10), |ui| {
                ui.node(fluid);
            });
        }
    });
    let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
    solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
    let rect = |index| solver.get_node_rect(index);
    assert!((2..19).all(|index| rect(index).w == 58));
    assert_eq!([rect(17).x, rect(18).x, rect(18).y], [930, 0, 14]);
    assert_eq!([20, 21, 23, 25].map(|index| rect(index).w), [300; 4]);
    assert_eq!(rect(21).y - rect(20).y, 10);
}

// Catches a text hit on the wrong byte of a wrapped line, a press on a button under a transparent overlay that starts a selection, a press on empty space that starts one, a drag that stops over a button or above the text, a backward drag that copies nothing, a highlight box drawn over its glyphs, and a selection that outlives a change in the element count.
#[test]
fn text_selection_hits_wrapped_lines_skips_buttons_and_highlights_before_the_glyphs() {
    let mut solver = LayoutSolver::new();
    let atlas = DeterministicAtlas;
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let style = Style::new().font(10).text_color(HOST_TEXT_COLOR);
    let mut ui = solver.begin_host_frame(0, 0);
    ui.container(Style::new().col().w(36), |ui| {
        ui.text(style.wrap().w(36), "hello world");
        ui.container(Style::new().row(), |ui| {
            ui.text(style, "ok");
            ui.button(HOST_BUTTON, "Skip", Variant::Secondary);
        });
        ui.text(style, "καλημέρα");
        ui.node(Style::new().overlay().w(36).h(100));
    });
    let viewport = ClipRect::from_viewport(0, 0, 200, 200);
    solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut prims);
    let hit = |x, y, extends_selection| {
        let pos = solver
            .hit_test_text_pos(x, y, extends_selection, false, &atlas)?
            .pos;
        Some([pos.element_index, pos.byte_offset])
    };
    assert_eq!(hit(12, 4, false), Some([1, 2]));
    assert_eq!(hit(6, 18, false), Some([1, 7]));
    assert_eq!(hit(150, 18, false), Some([1, 11]));
    assert_eq!(hit(20, 30, false), None);
    assert_eq!(hit(20, 30, true), Some([3, 2]));
    assert_eq!(hit(12, 62, false), Some([5, "κα".len()]));
    assert_eq!(hit(4, 190, false), None);
    assert_eq!(hit(4, 190, true), Some([5, "καλημέρα".len()]));
    assert_eq!(hit(4, -5, true), Some([1, 0]));

    let selection = TextSelection {
        anchor: TextPos {
            element_index: 5,
            byte_offset: "κα".len(),
        },
        focus: TextPos {
            element_index: 1,
            byte_offset: 7,
        },
        element_count: 7,
    };
    assert_eq!(
        solver.collect_selected_text(selection).as_deref(),
        Some("orld\nok\nκα")
    );
    let solved = solver.solve(
        viewport,
        0,
        -1,
        -1,
        0,
        Some(selection),
        None,
        &atlas,
        &mut prims,
    );
    let boxes: Vec<usize> = (0..solved.emitted_primitives)
        .filter(|&index| prims[index].bg_color == SELECTION_COLOR)
        .collect();
    let placed: Vec<[f32; 4]> = boxes
        .iter()
        .map(|&index| {
            [prims[index].pos, prims[index].size]
                .concat()
                .try_into()
                .unwrap()
        })
        .collect();
    assert_eq!(
        placed,
        [
            [6.0, 13.0, 24.0, 13.0],
            [0.0, 26.0, 12.0, 13.0],
            [0.0, 58.0, 12.0, 13.0]
        ]
    );
    assert!(
        boxes
            .iter()
            .all(|&index| prims[index + 1].kind_and_offset >> 24 == PRIM_KIND_GLYPH_GRAY)
    );

    let stale = TextSelection {
        element_count: 8,
        ..selection
    };
    let solved = solver.solve(
        viewport,
        0,
        -1,
        -1,
        0,
        Some(stale),
        None,
        &atlas,
        &mut prims,
    );
    assert!(
        prims[..solved.emitted_primitives]
            .iter()
            .all(|prim| prim.bg_color != SELECTION_COLOR)
    );
    assert_eq!(solver.collect_selected_text(stale), None);
}

// Catches an icon of the shared set that a press selects as text, the icons added last included
#[test]
fn a_press_on_an_icon_starts_no_selection() {
    let style = Style::new().font(10).text_color(HOST_TEXT_COLOR);
    let icons: Vec<String> = (0..ICON_COUNT)
        .filter_map(|offset| char::from_u32(ICON_CLOSE as u32 + offset))
        .map(String::from)
        .collect();
    let mut solver = LayoutSolver::new();
    let atlas = DeterministicAtlas;
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let mut ui = solver.begin_host_frame(0, 0);
    ui.container(Style::new().col(), |ui| {
        for icon in &icons {
            ui.text(style, icon.as_str());
        }
    });
    let viewport = ClipRect::from_viewport(0, 0, 200, 200);
    solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut prims);
    for index in 1..=icons.len() {
        let rect = solver.get_node_rect(index);
        let hit = solver.hit_test_text_pos(rect.x + 1, rect.y + 1, false, false, &atlas);
        assert!(
            hit.is_none(),
            "the icon of element {index} starts a selection"
        );
    }
}

// Catches a drag through the empty space of a card that jumps to a text of the card beside it at the same height, a press there that starts a selection in that card, a drag between cards or past the last one that lands in another column, a transparent overlay or a hollow frame with a text that keeps a drag away from the text under it, an `overlay_at` box that reaches back to the corner of its parent and wins over the pane under the pointer, a text whose lines the clip hides that takes the hit from the visible text before it, and a drag past the short last row of a grid that jumps back to the row above.
#[test]
fn a_text_hit_resolves_inside_the_box_under_the_pointer() {
    let style = Style::new().font(10).text_color(HOST_TEXT_COLOR);
    let card = Style::new().col().w(60).gap(8).bg(PAINT_REST_BG);
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0, 0);
    ui.container(Style::new().row().gap(12), |ui| {
        ui.container(card, |ui| {
            ui.node(Style::new().h(2));
            ui.text(style, "left");
        });
        ui.container(card, |ui| {
            ui.text(style, "mid");
        });
        ui.container(card, |ui| {
            ui.text(style, "top");
            ui.text(style, "low");
        });
    });
    solve_painted(&mut solver, NO_POINTER, 0);
    assert_eq!(find_text_hit(&solver, [150, 16], true), Some(("top", 3)));
    assert_eq!(find_text_hit(&solver, [150, 16], false), None);
    assert_eq!(find_text_hit(&solver, [140, 5], true), Some(("top", 0)));
    assert_eq!(find_text_hit(&solver, [250, 16], true), Some(("top", 3)));

    let mut ui = solver.begin_host_frame(0, 0);
    ui.container(Style::new().col(), |ui| {
        ui.node(Style::new().h(30));
        ui.text(style, "page");
        let frame = Style::new().overlay().w(200).h(100).border(PAINT_BORDER, 1);
        ui.container(frame, |ui| {
            ui.text(style, "fps");
        });
    });
    solve_painted(&mut solver, NO_POINTER, 0);
    assert_eq!(find_text_hit(&solver, [5, 35], false), Some(("page", 1)));
    assert_eq!(find_text_hit(&solver, [100, 60], true), Some(("page", 4)));

    let mut ui = solver.begin_host_frame(0, 0);
    ui.container(Style::new().col(), |ui| {
        ui.overlay_at(0, 0, |ui| {
            ui.container(Style::new().col().w(100).h(50), |ui| {
                ui.text(style, "left");
            });
        });
        ui.overlay_at(100, 0, |ui| {
            ui.container(Style::new().col().w(100).h(100), |ui| {
                ui.text(style, "right");
            });
        });
    });
    solve_painted(&mut solver, NO_POINTER, 0);
    assert_eq!(find_text_hit(&solver, [20, 60], true), Some(("left", 4)));

    let mut ui = solver.begin_host_frame(0, 0);
    ui.container(Style::new().col(), |ui| {
        ui.container(Style::new().col().h(30), |ui| {
            ui.text(style, "head");
            ui.text(style.pad(20), "tail");
        });
    });
    solve_painted(&mut solver, NO_POINTER, 0);
    assert_eq!(find_text_hit(&solver, [5, 25], true), Some(("head", 4)));
    assert_eq!(find_text_hit(&solver, [5, 25], false), None);
    assert_eq!(find_text_hit(&solver, [5, 40], true), Some(("head", 4)));

    let tile = Style::new().col().w(60).h(40).bg(PAINT_REST_BG);
    let mut ui = solver.begin_host_frame(0, 0);
    ui.container(Style::new().col(), |ui| {
        ui.container(Style::new().row().wrap().w(210).gap(12), |ui| {
            for text in ["c0", "c1", "c2", "c3"] {
                ui.container(tile, |ui| {
                    ui.text(style, text);
                });
            }
        });
    });
    solve_painted(&mut solver, NO_POINTER, 0);
    assert_eq!(find_text_hit(&solver, [160, 60], true), Some(("c3", 2)));
    assert_eq!(find_text_hit(&solver, [160, 110], true), Some(("c3", 2)));
}

// Catches a field whose long text widens the row it expands in, an empty field with no height, a caret left outside the box at the end of a long text, glyphs or a caret painted over the padding, a press on the padding that misses the field, and a solve into an empty slice that drops the scroll of the field.
#[test]
fn a_focused_field_fills_its_row_scrolls_to_its_caret_and_paints_inside_its_padding() {
    let long_text = "0123456789".repeat(20);
    let mut solver = LayoutSolver::new();
    let atlas = DeterministicAtlas;
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let mut ui = solver.begin_host_frame(0, 0);
    let field = ui.style_text_field(FIELD);
    let empty = ui.style_text_field(OTHER_FIELD).h(0);
    ui.container(Style::new().col().w(300), |ui| {
        ui.container(Style::new().row().w(300).gap(8), |ui| {
            ui.node(Style::new().w(50).h(20));
            ui.text_field_copy(field, &long_text);
            ui.node(Style::new().w(40).h(20));
        });
        ui.text_field_copy(empty, "");
    });
    let focus = FocusedField {
        id: FIELD,
        caret: long_text.len(),
        anchor: long_text.len(),
        scroll_x: 0,
        scroll_y: 0,
        follows_caret: true,
    };
    let viewport = ClipRect::from_viewport(0, 0, 800, 600);
    let solved = solver.solve(
        viewport,
        0,
        -1,
        -1,
        0,
        None,
        Some(focus),
        &atlas,
        &mut prims,
    );
    let [label, field, button, empty] = [2, 3, 4, 5].map(|index| solver.get_node_rect(index));
    assert_eq!(label.w + field.w + button.w + 2 * 8, 300);
    let [top, _, bottom, _] = solver.elements()[5].padding.map(i32::from);
    let line_h = atlas.line_height(solver.elements()[5].font_size);
    assert_eq!(empty.h, top + line_h + bottom);

    let [top, right, bottom, left] = solver.elements()[3].padding.map(i32::from);
    let inner_right = field.x + field.w - right;
    let inner_clip = [
        GpuPrimitive::pack_xy((field.x + left) as u16, (field.y + top) as u16),
        GpuPrimitive::pack_xy(inner_right as u16, (field.y + field.h - bottom) as u16),
    ];
    let caret_w = CARET_WIDTH_PX as f32;
    let emitted = &prims[..solved.emitted_primitives];
    let caret = emitted
        .iter()
        .find(|prim| prim.kind_and_offset >> 24 == PRIM_KIND_BOX && prim.size[0] == caret_w)
        .unwrap();
    assert!(caret.pos[0] + caret_w <= inner_right as f32);
    let glyphs = emitted
        .iter()
        .filter(|prim| prim.kind_and_offset >> 24 == PRIM_KIND_GLYPH_GRAY);
    assert!(
        glyphs
            .chain([caret])
            .all(|prim| [prim.clip_min_xy, prim.clip_max_xy] == inner_clip)
    );
    assert_eq!(
        solver.hit_test(field.x + left / 2, field.y + field.h / 2),
        FIELD
    );
    let scroll = solver.get_field_scroll();
    solver.solve(viewport, 0, -1, -1, 0, None, Some(focus), &atlas, &mut []);
    assert_eq!(solver.get_field_scroll(), scroll);
}

// Catches a default write_text_u32 that drops a digit, writes them in reverse, or mishandles zero and the largest value.
#[test]
fn a_host_page_writes_each_number_as_its_decimal() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0, 0);
    ui.container(Style::new().col(), |ui| {
        for value in HOST_U32_VALUES {
            ui.text(Style::new(), value);
        }
    });
    let texts: Vec<&str> = (1..solver.elements().len())
        .map(|index| solver.get_element_text(index))
        .collect();
    assert_eq!(texts, HOST_U32_VALUES.map(|value| value.to_string()));
}

#[test]
fn a_host_page_writes_a_string_a_cow_and_format_arguments_as_given() {
    let mut solver = LayoutSolver::new();
    let owned = String::from("owned");
    let borrowed: Cow<'_, str> = Cow::Borrowed("borrowed");
    let copied: Cow<'_, str> = Cow::Owned(String::from("copied"));
    let mut ui = solver.begin_host_frame(0, 0);
    ui.container(Style::new().col(), |ui| {
        ui.text(Style::new(), &owned);
        ui.text(Style::new(), &borrowed);
        ui.text(Style::new(), &copied);
        ui.text(Style::new(), format_args!("count {} of {}", 3, 7));
    });
    let texts: Vec<&str> = (1..solver.elements().len())
        .map(|index| solver.get_element_text(index))
        .collect();
    assert_eq!(texts, ["owned", "borrowed", "copied", "count 3 of 7"]);
}

#[test]
fn a_progress_bar_always_writes_its_fill_and_draws_it_only_past_zero_width() {
    for (permille, drawn) in [(0, 1), (500, 2)] {
        let mut solver = LayoutSolver::new();
        let mut ui = solver.begin_host_frame(0, 0);
        ui.progress_bar(permille, Tone::Success);
        assert_eq!(ui.get_element_count(), 2);
        let atlas = DeterministicAtlas;
        let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        let viewport = ClipRect::from_viewport(0, 0, 1000, 800);
        let solved = solver.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut prims);
        assert_eq!(solved.emitted_primitives, drawn, "permille {permille}");
    }
}

// Catches an ext_idx that Pass 0 accepts at or past the end of the table, with an unknown bit or no component in its mask, or with a record that runs past the table, and a table that is unaligned, longer than 4,095 words or outside the readable tail that still lends its records to the elements.
#[test]
fn pass0_rejects_an_ext_record_outside_its_contract_and_a_table_it_cannot_read() {
    let mut arena = TestArena::new();
    let layout = arena.layout;
    let frame_end = layout.frame_arena_offset + layout.frame_arena_size;
    let frame_bytes_used = (MAX_EXT_WORDS + 2) * 4;
    let table = frame_end - frame_bytes_used;
    arena.write_words(table, &vec![0; (MAX_EXT_WORDS + 2) as usize]);
    let hover_bg = EXT_HOVER_PAINT | EXT_PAINT_BG << EXT_HOVER_FIELDS_SHIFT;
    let rejected = Err(LayoutError::InvalidElementExt { index: 2 });
    let mut solver = LayoutSolver::new();
    for (offset, mask, ext_count, ext_idx, expected) in [
        (table, hover_bg, 5, 1, Ok(())),
        (table, hover_bg, 5, 6, rejected.clone()),
        (
            table,
            hover_bg | (EXT_MASK_BITS + 1),
            5,
            1,
            rejected.clone(),
        ),
        (
            table,
            EXT_PAINT_BG << EXT_HOVER_FIELDS_SHIFT,
            5,
            1,
            rejected.clone(),
        ),
        (table, hover_bg | EXT_ACTIVE_PAINT, 5, 1, rejected.clone()),
        (table + 1, hover_bg, 5, 1, rejected.clone()),
        (table, hover_bg, MAX_EXT_WORDS + 1, 1, rejected.clone()),
        (layout.stack_offset, hover_bg, 5, 1, rejected.clone()),
    ] {
        arena.write_words(table, &[0; 5]);
        arena.write_words(offset, &[mask, PAINT_HOVER_BG, 0, 0, 0]);
        arena.ext = [offset, ext_count];
        let root = UiElement {
            parent_idx: u32::MAX,
            ..Default::default()
        };
        let plain = UiElement {
            parent_idx: 0,
            ..Default::default()
        };
        let painted = UiElement {
            layout_flags: ext_idx << EXT_IDX_SHIFT,
            ..plain
        };
        let result = arena.capture(&mut solver, &[root, plain, painted], frame_bytes_used);
        assert_eq!(result, expected, "{offset} {mask:#x} {ext_count} {ext_idx}");
    }
}

// Catches a card that loses its hover while the pointer is on a child with or without an id, a hover that needs the owner to be the hot element, a chain without the ancestors of the hot element, a hover block read at the field shift of the active block, an active paint with no press, after a drag off the pressed button or under the hover fields it does not name, and a paint that outlives the pointer.
#[test]
fn a_card_lights_under_its_children_and_its_button_shows_its_active_paint_only_while_pressed_under_the_pointer()
 {
    let build = |solver: &mut LayoutSolver| {
        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().col().pad(8), |ui| {
            let card = Style::new()
                .col()
                .pad(8)
                .gap(8)
                .radius(10)
                .bg(PAINT_REST_BG);
            let lit = Paint::new().border(PAINT_BORDER, 2).shadow(6);
            ui.container(card.id(CARD).hover(lit), |ui| {
                let line = Style::new().font(14).text_color(HOST_TEXT_COLOR);
                ui.text(line, "a line of text");
                let button = line.id(CARD_BUTTON).pad(4).bg(PAINT_REST_BG);
                let hover = Paint::new().bg(PAINT_HOVER_BG).border(PAINT_BORDER, 1);
                let active = Paint::new().bg(PAINT_ACTIVE_BG);
                ui.text(button.hover(hover).active(active), "go");
            });
        });
    };
    let mut solver = LayoutSolver::new();
    build(&mut solver);
    let rest: [GpuPrimitive; 2] = collect_boxes(&solve_painted(&mut solver, NO_POINTER, 0))
        .try_into()
        .unwrap();
    let [card, button] = rest;
    let lit_card = GpuPrimitive {
        border_color: PAINT_BORDER,
        border_width: 2.0,
        shadow_blur: 6.0,
        ..card
    };
    let hovered_button = GpuPrimitive {
        bg_color: PAINT_HOVER_BG,
        border_color: PAINT_BORDER,
        border_width: 1.0,
        ..button
    };
    let pressed_button = GpuPrimitive {
        bg_color: PAINT_ACTIVE_BG,
        ..hovered_button
    };
    let on_text = calculate_center(&solver, 2);
    let on_button = calculate_center(&solver, 3);
    for (pointer, pressed_id, expected) in [
        (on_button, 0, [lit_card, hovered_button]),
        (on_text, 0, [lit_card, button]),
        (on_button, CARD_BUTTON, [lit_card, pressed_button]),
        (on_text, CARD_BUTTON, [lit_card, button]),
        (NO_POINTER, CARD_BUTTON, rest),
    ] {
        let boxes = collect_boxes(&solve_painted(&mut solver, pointer, pressed_id));
        assert_eq!(boxes, expected, "{pointer:?} {pressed_id}");
    }
    let mut at_rest = LayoutSolver::new();
    build(&mut at_rest);
    assert_eq!(
        bytemuck::cast_slice::<GpuPrimitive, u8>(&solve_painted(&mut solver, NO_POINTER, 0)),
        bytemuck::cast_slice::<GpuPrimitive, u8>(&solve_painted(&mut at_rest, NO_POINTER, 0))
    );
}

#[test]
fn a_pressed_paint_on_the_hot_element_or_on_a_child_it_owns_makes_it_pressable_and_a_hover_alone_does_not()
 {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0, 0);
    ui.container(Style::new().col().pad(8).gap(8), |ui| {
        ui.button(PRESS_ONLY, "go", Variant::Secondary);
        ui.toggle(ROW, "Live", true);
        let text = Style::new().font(14).text_color(HOST_TEXT_COLOR);
        let lit = Paint::new().bg(PAINT_HOVER_BG);
        ui.text(text.id(CARD).hover(lit), "hover only");
        ui.text(text, "plain");
        ui.tab_pill(TAB, TAB_CLOSE, "tab", 160, false, None);
    });
    solve_painted(&mut solver, NO_POINTER, 0);
    let points = [1, 3, 5, 6, 7, 9, 10].map(|index| calculate_center(&solver, index));
    let found = points.map(|[mouse_x, mouse_y]| {
        let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        let viewport = ClipRect::from_viewport(0, 0, 400, 300);
        let atlas = DeterministicAtlas;
        let solved = solver.solve(
            viewport, 0, mouse_x, mouse_y, 0, None, None, &atlas, &mut prims,
        );
        solved.is_hot_pressable
    });
    assert_eq!(found, [true, true, true, false, false, false, true]);
}

// Catches an owner taken as the element itself, which leaves a track with no id dark under the label of its row, an element with no id that lights under another owner, an element with no owner that lights, an active block read past the record when no hover block comes before it, an active paint that shows under the pointer with no press, a baked Style that names no record, a table that takes a record again where an equal one lies after another record, and a paint that names another record than the equal one it found.
#[test]
fn an_element_with_no_id_lights_with_its_nearest_ancestor_with_an_id_and_with_no_other() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0, 0);
    ui.container(Style::new().col().pad(8).gap(8), |ui| {
        let block = Style::new().w(40).h(20).bg(PAINT_REST_BG);
        let lit = Paint::new().bg(PAINT_HOVER_BG);
        let pressed = Paint::new().bg(PAINT_ACTIVE_BG);
        let press_only = ui.bake(block.id(PRESS_ONLY).active(pressed));
        let track = ui.bake(block.hover(lit));
        for row in [ROW, OTHER_ROW] {
            ui.container(Style::new().row().gap(8).id(row), |ui| {
                ui.node(track);
                ui.text(Style::new().font(14).text_color(HOST_TEXT_COLOR), "label");
            });
        }
        ui.node(block.hover(lit));
        ui.node(press_only);
    });
    assert_eq!(solver.frame.ext_words.len(), 10);
    let [baked, found] = [2, 7].map(|index| solver.elements()[index].layout_flags >> EXT_IDX_SHIFT);
    assert_eq!([baked, found], [6, 6]);
    let rest = collect_boxes(&solve_painted(&mut solver, NO_POINTER, 0));
    let [track, other_track, ownerless, press_only] = rest[..] else {
        panic!("four boxes, {rest:?}");
    };
    let on_label = calculate_center(&solver, 3);
    let lit_track = GpuPrimitive {
        bg_color: PAINT_HOVER_BG,
        ..track
    };
    assert_eq!(
        collect_boxes(&solve_painted(&mut solver, on_label, 0)),
        [lit_track, other_track, ownerless, press_only]
    );
    let on_press_only = calculate_center(&solver, 8);
    assert_eq!(
        collect_boxes(&solve_painted(&mut solver, on_press_only, 0)),
        rest
    );
    let pressed = GpuPrimitive {
        bg_color: PAINT_ACTIVE_BG,
        ..press_only
    };
    assert_eq!(
        collect_boxes(&solve_painted(&mut solver, on_press_only, PRESS_ONLY)),
        [track, other_track, ownerless, pressed]
    );
}

// Catches a picture that takes the bg of its hover into the word that holds the size of its pixels, and a placement that builds the picture from the element at rest.
#[test]
fn a_picture_under_the_pointer_takes_its_hover_border_and_keeps_its_size_word() {
    let mut arena = TestArena::new();
    let layout = arena.layout;
    let frame_end = layout.frame_arena_offset + layout.frame_arena_size;
    let pixels = frame_end - 16;
    let table = pixels - 20;
    arena.write_words(pixels, &[0xFF; 4]);
    let fields = EXT_PAINT_BG | EXT_PAINT_BORDER_COLOR | EXT_PAINT_BORDER_WIDTH;
    let mask = EXT_HOVER_PAINT | fields << EXT_HOVER_FIELDS_SHIFT;
    let width_word = u32::from_le_bytes([0, 0, 3, 0]);
    arena.write_words(table, &[mask, PAINT_HOVER_BG, PAINT_BORDER, 0, width_word]);
    arena.ext = [table, 5];
    let size_word = 2 | 2 << 16;
    let elements = [
        UiElement {
            parent_idx: u32::MAX,
            layout_flags: LAYOUT_COL,
            padding: [8; 4],
            ..Default::default()
        },
        UiElement {
            id: PICTURE,
            parent_idx: 0,
            layout_flags: LAYOUT_RGBA_BUFFER | 1 << EXT_IDX_SHIFT,
            text_offset: pixels,
            text_len: 16,
            width: 20,
            height: 20,
            bg_color: size_word,
            ..Default::default()
        },
    ];
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, &elements, 36).unwrap();
    let mut place = |pointer| {
        let mut prims = solve_painted(&mut solver, pointer, 0);
        assert_eq!(solver.place_images(&mut prims, |_| Some(0)), 0);
        prims
            .into_iter()
            .find(|prim| prim.kind_and_offset >> 24 == PRIM_KIND_ICON_RGBA)
            .unwrap()
    };
    let rest = place(NO_POINTER);
    assert_eq!(rest.bg_color, size_word);
    let on_picture = [18, 18];
    let lit = GpuPrimitive {
        border_color: PAINT_BORDER,
        border_width: 3.0,
        ..rest
    };
    assert_eq!(place(on_picture), lit);
}

// Catches a paint that follows the owners of an earlier frame, which Pass 1 of a new frame with as many elements drops.
#[test]
fn each_frame_paints_by_its_own_owners_while_the_ids_move_between_its_elements() {
    let mut solver = LayoutSolver::new();
    let mut lit = Vec::new();
    for [root, row, child] in [[0, ROW, 0], [0, 0, PRESS_ONLY], [CARD, 0, 0]] {
        let mut ui = solver.begin_host_frame(0, 0);
        ui.container(Style::new().col().pad(8).id(root), |ui| {
            ui.container(Style::new().row().pad(4).id(row), |ui| {
                let block = Style::new().w(40).h(20).bg(PAINT_REST_BG).id(child);
                ui.node(block.hover(Paint::new().bg(PAINT_HOVER_BG)));
            });
        });
        solve_painted(&mut solver, NO_POINTER, 0);
        let on_child = calculate_center(&solver, 2);
        let boxes = collect_boxes(&solve_painted(&mut solver, on_child, 0));
        lit.push(boxes[0].bg_color);
    }
    assert_eq!(lit, [PAINT_HOVER_BG; 3]);
}

// Catches an active tab that changes under the pointer, a button or a toggle with no id that lights with the ancestor that owns it, a button around a pressed button that keeps its hover paint, an inactive tab that darkens under its pressed close button, a component that takes the kept paint of another variant or of the other state of a toggle, and a button that keeps the paint of the theme set before it.
#[test]
fn each_component_names_the_paint_of_its_variant_and_of_the_theme_it_was_built_with() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0, 0);
    ui.container(Style::new().row().wrap().gap(8).id(ROW), |ui| {
        ui.tab_pill(TAB, TAB_CLOSE, "active", 160, true, None);
        ui.tab_pill(OTHER_TAB, OTHER_TAB_CLOSE, "other", 160, false, None);
        let frame = ui.style_button(CARD, Variant::Secondary).row().h(40).pad(4);
        ui.container(frame, |ui| {
            ui.button(CARD_BUTTON, "in", Variant::Ghost);
        });
        let off = ui.style_button(0, Variant::Secondary);
        ui.text(off, "off");
        ui.toggle(0, "", false);
        ui.button(PRIMARY_BUTTON, "go", Variant::Primary);
        ui.toggle(TOGGLE_ON, "", true);
        ui.toggle(TOGGLE_OFF, "", false);
        ui.theme = &OTHER_THEME;
        ui.button(OTHER_PRIMARY_BUTTON, "go", Variant::Primary);
    });
    let rest = solve_painted(&mut solver, NO_POINTER, 0);
    let [tab, other_tab, other_close] =
        [TAB, OTHER_TAB, OTHER_TAB_CLOSE].map(|id| find_element(&solver, id));
    let on_tab = calculate_center(&solver, tab + 1);
    assert_eq!(solve_painted(&mut solver, on_tab, 0), rest);
    let on_close = calculate_center(&solver, other_close);
    let [tab_rect, close_rect] = [other_tab, other_close].map(|index| solver.get_node_rect(index));
    let hovered = solve_painted(&mut solver, on_close, 0);
    let pressed = solve_painted(&mut solver, on_close, OTHER_TAB_CLOSE);
    let [hovered_tab, pressed_tab, pressed_close] = [
        find_box(&hovered, tab_rect),
        find_box(&pressed, tab_rect),
        find_box(&pressed, close_rect),
    ];
    let theme = Theme::MOCHA;
    assert_eq!(hovered_tab.bg_color, theme.surface_hover);
    assert_eq!(pressed_tab.bg_color, theme.surface_hover);
    assert_eq!(pressed_close.bg_color, theme.surface_active);
    let [frame, frame_button] = [CARD, CARD_BUTTON].map(|id| find_element(&solver, id));
    let on_frame_button = calculate_center(&solver, frame_button);
    let pressed = solve_painted(&mut solver, on_frame_button, CARD_BUTTON);
    let pressed_frame = find_box(&pressed, solver.get_node_rect(frame));
    assert_eq!(pressed_frame.bg_color, theme.surface_active);
    let [primary, track_on, track_off, other_primary] = [
        find_element(&solver, PRIMARY_BUTTON),
        find_element(&solver, TOGGLE_ON) + 1,
        find_element(&solver, TOGGLE_OFF) + 1,
        find_element(&solver, OTHER_PRIMARY_BUTTON),
    ];
    let hover_bgs = [primary, track_on, track_off, other_primary].map(|index| {
        let rect = solver.get_node_rect(index);
        let on_element = calculate_center(&solver, index);
        find_box(&solve_painted(&mut solver, on_element, 0), rect).bg_color
    });
    let expected = [
        theme.primary_hover,
        theme.primary_hover,
        theme.surface_active,
        OTHER_THEME.primary_hover,
    ];
    assert_eq!(hover_bgs, expected);
}

// Catches hover ids that start above the element under the pointer, come outermost first, take an element with no id, keep an id past the sixth or stay set with the pointer outside.
#[test]
fn the_hover_ids_are_the_id_under_the_pointer_and_its_nearest_five_ancestors_with_one() {
    let mut solver = LayoutSolver::new();
    let ids: [u64; 8] = array::from_fn(|depth| id_idx("level", depth as u32));
    let mut ui = solver.begin_host_frame(0, 0);
    fn write_level(ui: &mut Ui<&mut LayoutSolver>, ids: &[u64]) {
        let Some((&id, inner)) = ids.split_first() else {
            ui.node(Style::new().w(20).h(20).bg(PAINT_REST_BG));
            return;
        };
        ui.container(Style::new().col().pad(4).id(id), |ui| {
            ui.container(Style::new().col().pad(4), |ui| write_level(ui, inner));
        });
    }
    write_level(&mut ui, &ids);
    solve_painted(&mut solver, NO_POINTER, 0);
    let innermost = solver.elements().len() - 1;
    let [x, y] = calculate_center(&solver, innermost);
    let nearest_first: [u64; FRAME_HOVER_IDS] = array::from_fn(|slot| ids[7 - slot]);
    assert_eq!(solver.find_hover_ids(x, y), nearest_first);
    let on_second_level = [solver.get_node_rect(2).x + 1, solver.get_node_rect(2).y + 1];
    assert_eq!(
        solver.find_hover_ids(on_second_level[0], on_second_level[1]),
        [ids[1], ids[0], 0, 0, 0, 0]
    );
    assert_eq!(solver.find_hover_ids(-1, -1), [0; FRAME_HOVER_IDS]);
}

// Catches an is_hovered that reads only the id under the pointer, answers for the id 0, or leaves the wake unasked, and a frame of the Host that hands its hot id to no hover id.
#[test]
fn is_hovered_reads_every_hover_id_and_asks_for_the_wake() {
    let mut solver = LayoutSolver::new();
    let frame = FrameContext {
        hover_ids: [CARD_BUTTON, CARD, 0, 0, 0, 0],
        ..FrameContext::default()
    };
    let mut ui = Ui::new(&mut solver, &frame);
    assert!(!ui.has_requested_hover_wake());
    let hovered = [CARD_BUTTON, CARD, ROW, 0].map(|id| ui.is_hovered(id));
    assert_eq!(hovered, [true, true, false, false]);
    assert!(ui.has_requested_hover_wake());
    assert!(solver.begin_host_frame(ROW, 0).is_hovered(ROW));
}

// Catches a solve that skips measure, place or the field scroll while its inputs changed, or keeps a size, a position, a caret, a field scroll, a hit or a hover chain from an earlier solve of the same frame.
#[test]
fn every_solve_of_a_kept_frame_lays_out_like_a_new_solver_of_the_same_inputs() {
    let mut kept = LayoutSolver::new();
    build_layout_tour(&mut kept);
    let atlas = DeterministicAtlas;
    let wide = ClipRect::from_viewport(0, 0, 640, 200);
    let narrow = ClipRect::from_viewport(0, 0, 280, 200);
    let short = ClipRect::from_viewport(0, 0, 280, 150);
    let moved = ClipRect::from_viewport(30, 20, 280, 150);
    let pointer = [100, 100];
    let other_pointer = [60, 110];
    let mut probe = LayoutSolver::new();
    build_layout_tour(&mut probe);
    probe.solve(wide, 0, -1, -1, 0, None, None, &atlas, &mut []);
    let on_button = calculate_center(&probe, find_element(&probe, CARD_BUTTON));
    let on_card = calculate_center(&probe, find_element(&probe, CARD));
    let on_card = [
        on_card[0],
        probe.get_node_rect(find_element(&probe, CARD)).y + 1,
    ];
    let selection = TextSelection {
        anchor: TextPos {
            element_index: 3,
            byte_offset: 5,
        },
        focus: TextPos {
            element_index: 19,
            byte_offset: 2,
        },
        element_count: kept.elements().len(),
    };
    let focus = FocusedField {
        id: OTHER_FIELD,
        caret: 5,
        anchor: 1,
        scroll_x: 0,
        scroll_y: 0,
        follows_caret: true,
    };
    let moved_caret = FocusedField {
        caret: 50,
        anchor: 50,
        ..focus
    };
    let scrolled = FocusedField {
        scroll_y: 13,
        follows_caret: false,
        ..focus
    };
    let mut check = |capacity: usize,
                     view_rect: ClipRect,
                     scroll_y: i32,
                     pointer: [i32; 2],
                     selection: Option<TextSelection>,
                     focused_field: Option<FocusedField>,
                     pressed_id: u64| {
        assert_solves_like_a_new_solver(
            &mut kept,
            build_layout_tour,
            capacity,
            pointer,
            |solver, [mouse_x, mouse_y], prims| {
                solver.solve(
                    view_rect,
                    scroll_y,
                    mouse_x,
                    mouse_y,
                    pressed_id,
                    selection,
                    focused_field,
                    &atlas,
                    prims,
                )
            },
        );
    };
    let full = PRIMITIVE_CAPACITY;
    let end = 10_000;
    check(full, wide, 0, pointer, None, None, 0);
    check(full, wide, 0, pointer, None, None, 0);
    check(full, wide, 0, on_button, None, None, 0);
    check(full, wide, 0, on_button, None, None, CARD_BUTTON);
    check(full, wide, 0, on_card, None, None, CARD_BUTTON);
    check(full, narrow, 0, on_card, None, None, CARD_BUTTON);
    check(full, narrow, 0, pointer, None, None, 0);
    check(full, short, 0, pointer, None, None, 0);
    check(full, moved, 0, pointer, None, None, 0);
    check(full, moved, 60, pointer, None, None, 0);
    check(full, moved, end, pointer, None, None, 0);
    check(full, moved, end, pointer, None, None, 0);
    check(full, moved, end, other_pointer, None, None, 0);
    check(full, moved, end, other_pointer, Some(selection), None, 0);
    check(full, moved, end, other_pointer, None, Some(focus), 0);
    check(full, moved, end, other_pointer, None, Some(moved_caret), 0);
    check(full, moved, end, other_pointer, None, Some(scrolled), 0);
    check(0, moved, end, other_pointer, None, Some(moved_caret), 0);
    check(full, moved, end, other_pointer, None, Some(moved_caret), 0);
    check(5, moved, end, other_pointer, None, Some(scrolled), 0);
    check(full, moved, end, other_pointer, None, Some(scrolled), 0);
}

// Catches a new frame with as many elements that keeps the widths, the child lists, the widest child or an expand count of the frame it replaced.
#[test]
fn a_frame_that_replaces_one_with_as_many_elements_lays_out_like_it_does_in_a_new_solver() {
    let node = |parent_idx, layout_flags, width, height| UiElement {
        parent_idx,
        layout_flags,
        width,
        height,
        bg_color: HOST_ROOT_BG,
        ..Default::default()
    };
    let root = node(u32::MAX, LAYOUT_COL, 0, 0);
    let row_frame = [
        root,
        node(0, LAYOUT_ROW, 0, 0),
        node(1, LAYOUT_EXPAND_H, 60, 20),
        node(1, 0, 60, 30),
        node(0, 0, 70, 10),
    ];
    let column_frame = [
        root,
        node(0, LAYOUT_COL | ALIGN_CENTER_MAIN, 0, 100),
        node(1, 0, 40, 20),
        node(1, 0, 40, 30),
        node(0, 0, 50, 10),
    ];
    let mut arena = TestArena::new();
    let mut kept = LayoutSolver::new();
    let atlas = DeterministicAtlas;
    let viewport = ClipRect::from_viewport(0, 0, 400, 300);
    arena.capture(&mut kept, &row_frame, 0).unwrap();
    kept.solve(viewport, 0, -1, -1, 0, None, None, &atlas, &mut []);
    arena.capture(&mut kept, &column_frame, 0).unwrap();
    assert_solves_like_a_new_solver(
        &mut kept,
        |solver| arena.capture(solver, &column_frame, 0).unwrap(),
        PRIMITIVE_CAPACITY,
        [-1, -1],
        |solver, [mouse_x, mouse_y], prims| {
            solver.solve(viewport, 0, mouse_x, mouse_y, 0, None, None, &atlas, prims)
        },
    );
}

// Catches a solve that composes a preedit with the widths or the minimum widths of the solve before it, a solve after a preedit that keeps the widths of the composed text, and an empty field sized by its text that squeezes a preedit into the width of its caret or shrinks in a row in deficit.
#[test]
fn a_solve_with_a_preedit_and_the_solve_after_it_lay_out_like_a_new_solver() {
    let build_field_row = |solver: &mut LayoutSolver, text: &str| {
        let mut ui = solver.begin_host_frame(0, 0);
        let field = Style::new().id(FIELD).font(14).pad(4);
        ui.container(Style::new().col(), |ui| {
            ui.container(Style::new().row().gap(8).bg(HOST_ROOT_BG), |ui| {
                ui.text_field_copy(field.text_color(HOST_TEXT_COLOR), text);
                ui.node(Style::new().w(20).h(10).bg(HOST_ROOT_BG));
                ui.text(Style::new().wrap().font(14), &"word ".repeat(20));
            });
        });
    };
    let atlas = DeterministicAtlas;
    let viewport = ClipRect::from_viewport(0, 0, 400, 300);
    let focus_at = |caret| FocusedField {
        id: FIELD,
        caret,
        anchor: caret,
        scroll_x: 0,
        scroll_y: 0,
        follows_caret: true,
    };
    let mut kept = LayoutSolver::new();
    build_field_row(&mut kept, "abc");
    for preedit in ["", "xyz", ""] {
        assert_solves_like_a_new_solver(
            &mut kept,
            |solver| build_field_row(solver, "abc"),
            PRIMITIVE_CAPACITY,
            [-1, -1],
            |solver, [mouse_x, mouse_y], prims| {
                solver.set_preedit(preedit);
                let focus = Some(focus_at(3));
                solver.solve(viewport, 0, mouse_x, mouse_y, 0, None, focus, &atlas, prims)
            },
        );
    }

    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let mut solve_field_w = |text: &str, preedit| {
        let mut solver = LayoutSolver::new();
        build_field_row(&mut solver, text);
        solver.set_preedit(preedit);
        let focus = Some(focus_at(text.len()));
        solver.solve(viewport, 0, -1, -1, 0, None, focus, &atlas, &mut prims);
        solver.get_node_rect(2).w
    };
    assert_eq!(solve_field_w("", "xyz"), solve_field_w("xyz", ""));
}

#[test]
#[ignore]
fn measure_layout_pass0_on_ten_thousand_cards() {
    let elements = build_card_list(10_000);
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, &elements, 0).unwrap();
    let view = arena.view();
    measure("layout Pass 0, 10,000 cards", "element", || {
        for _ in 0..MEASURED_FRAMES {
            solver.capture_and_validate_pass0(&view).unwrap();
        }
        MEASURED_FRAMES * elements.len() as u64
    });
}

#[test]
#[ignore]
fn measure_layout_solve_on_ten_thousand_cards() {
    let elements = build_card_list(10_000);
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, &elements, 0).unwrap();
    let atlas = DeterministicAtlas;
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    measure("layout Passes 1..4, 10,000 cards", "element", || {
        for _ in 0..MEASURED_FRAMES {
            solver.forget_solve();
            solver.solve(
                ClipRect::from_viewport(0, 0, 1000, 800),
                400_000,
                500,
                10,
                0,
                None,
                None,
                &atlas,
                &mut prims,
            );
        }
        MEASURED_FRAMES * elements.len() as u64
    });
}

#[test]
#[ignore]
fn measure_layout_solve_on_ten_thousand_fluid_cards() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0, 0);
    ui.container(Style::new().masonry().gap(8), |ui| {
        let card = Style::new().col().w(200).expand_w().pad(8).bg(HOST_ROOT_BG);
        let text = Style::new().wrap().expand_w().font(14);
        for _ in 0..10_000 {
            ui.container(card, |ui| {
                ui.text(text.text_color(HOST_TEXT_COLOR), MEASURED_TEXT_LINE);
            });
        }
    });
    let elements = solver.elements().len() as u64;
    let atlas = DeterministicAtlas;
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let mut solve = |solver: &mut LayoutSolver, view_w, scroll_y| {
        let viewport = ClipRect::from_viewport(0, 0, view_w, 800);
        solver.solve(
            viewport, scroll_y, -1, -1, 0, None, None, &atlas, &mut prims,
        )
    };
    let scrolls = [0, solve(&mut solver, 1000, 0).content_h / 2];
    measure("layout Passes 1..4, 10,000 fluid cards", "element", || {
        for _ in 0..MEASURED_FRAMES {
            solver.forget_solve();
            solve(&mut solver, 1000, 0);
        }
        MEASURED_FRAMES * elements
    });
    let name = "layout place and emit, 10,000 fluid cards, top and middle";
    measure(name, "element", || {
        for frame in 0..MEASURED_FRAMES {
            solve(&mut solver, 1000, scrolls[(frame % 2) as usize]);
        }
        MEASURED_FRAMES * elements
    });
    let name = "layout Passes 2..4, 10,000 fluid cards, 1000 and 999 px";
    measure(name, "element", || {
        for frame in 0..MEASURED_FRAMES {
            solve(&mut solver, 1000 - (frame % 2) as i32, 0);
        }
        MEASURED_FRAMES * elements
    });
}

#[test]
#[ignore]
fn measure_layout_solve_on_three_thousand_text_lines() {
    measure_text_lines("layout Passes 1..4, 3,000 text lines", false);
}

#[test]
#[ignore]
fn measure_layout_solve_on_three_thousand_selected_text_lines() {
    measure_text_lines("layout Passes 1..4, 3,000 selected text lines", true);
}
