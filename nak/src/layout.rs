use core::hint::cold_path;
use core::mem::size_of;
use nak_abi::{
    ALIGN_CENTER_CROSS, ALIGN_CENTER_MAIN, FRAME_ELEMENTS_OFFSET, FrameContext, GpuPrimitive,
    LAYOUT_COL, LAYOUT_EXPAND_H, LAYOUT_EXPAND_W, LAYOUT_RGBA_BUFFER, LAYOUT_ROW, LAYOUT_WRAP,
    MAX_FRAME_ARENA_SIZE, PRIM_KIND_BOX, PRIM_KIND_GLYPH_GRAY, PRIM_KIND_ICON_RGBA, UiElement,
};

/// Maximum 24-bit byte offset addressable by `GpuPrimitive::kind_and_offset` (16 MB).
pub const MAX_ATLAS_BYTE_OFFSET: u64 = 0x0100_0000;

/// Validated section boundaries inside an instance's 4 GB Arena.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ArenaBounds {
    pub rodata_offset: u32,
    pub rodata_size: u32,
    pub data_offset: u32,
    pub data_bss_size: u32,
    pub frame_arena_offset: u32,
    pub frame_arena_size: u32,
    pub heap_offset: u32,
    pub heap_size: u32,
}

impl ArenaBounds {
    fn validate_frame(
        &self,
        arena_len: usize,
        element_count: u32,
        frame_bytes_used: u32,
    ) -> Result<(), LayoutError> {
        let len = arena_len as u64;
        let rodata_end = (self.rodata_offset as u64) + (self.rodata_size as u64);
        let data_end = (self.data_offset as u64) + (self.data_bss_size as u64);
        let frame_end = (self.frame_arena_offset as u64) + (self.frame_arena_size as u64);
        let heap_end = (self.heap_offset as u64) + (self.heap_size as u64);

        if rodata_end > len
            || data_end > len
            || frame_end > len
            || heap_end > len
            || (self.frame_arena_size as usize) < size_of::<FrameContext>()
            || (self.frame_arena_offset as usize) % align_of::<FrameContext>() != 0
        {
            cold_path();
            return Err(LayoutError::ArenaBoundsOutOfRange);
        }

        let elements_bytes = (element_count as u64) * (size_of::<UiElement>() as u64);
        let used_total =
            (FRAME_ELEMENTS_OFFSET as u64) + elements_bytes + (frame_bytes_used as u64);
        if used_total > (self.frame_arena_size as u64) {
            cold_path();
            return Err(LayoutError::FrameArenaOverlap {
                element_count,
                frame_bytes_used,
                frame_arena_size: self.frame_arena_size,
            });
        }
        Ok(())
    }

    #[inline]
    fn contains_slice(&self, start: u64, end: u64, frame_bytes_used: u32) -> bool {
        if start > end {
            return false;
        }
        let rodata_start = self.rodata_offset as u64;
        let rodata_end = rodata_start + (self.rodata_size as u64);
        let data_start = self.data_offset as u64;
        let data_end = data_start + (self.data_bss_size as u64);
        let frame_end = (self.frame_arena_offset as u64) + (self.frame_arena_size as u64);
        let frame_tail_start = frame_end.saturating_sub(frame_bytes_used as u64);
        let heap_start = self.heap_offset as u64;
        let heap_end = heap_start + (self.heap_size as u64);

        // @SECURITY: The Call Stack is deliberately excluded: its bytes are dead once `render()`
        // returns, so a slice there could only reference stale or attacker-recycled memory.
        (start >= rodata_start && end <= rodata_end)
            || (start >= data_start && end <= data_end)
            || (start >= frame_tail_start && end <= frame_end)
            || (start >= heap_start && end <= heap_end)
    }
}

/// Signed integer clip rectangle in device pixels (min inclusive, max exclusive).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ClipRect {
    pub min_x: i32,
    pub min_y: i32,
    pub max_x: i32,
    pub max_y: i32,
}

impl ClipRect {
    #[inline]
    pub const fn from_viewport(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self {
            min_x: x,
            min_y: y,
            max_x: if w > 0 { x + w } else { x },
            max_y: if h > 0 { y + h } else { y },
        }
    }

    // @INVARIANT: Contraction mapping on `[self.min, self.max]`. When `self` is rooted at a
    // viewport inside `[0 .. u16::MAX]`, `intersect` never produces negative or `> u16::MAX`
    // coordinates even if `other` has negative `scroll_y` coordinates or `800,000 px` column heights.
    #[inline]
    pub fn intersect(self, other: Self) -> Self {
        let min_x = self.min_x.max(other.min_x).min(self.max_x);
        let min_y = self.min_y.max(other.min_y).min(self.max_y);
        let max_x = self.max_x.min(other.max_x).max(min_x);
        let max_y = self.max_y.min(other.max_y).max(min_y);
        Self {
            min_x,
            min_y,
            max_x,
            max_y,
        }
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.min_x >= self.max_x || self.min_y >= self.max_y
    }

    #[inline]
    pub const fn contains(self, px: i32, py: i32) -> bool {
        px >= self.min_x && px < self.max_x && py >= self.min_y && py < self.max_y
    }

    #[inline]
    pub fn pack_min(self) -> u32 {
        GpuPrimitive::pack_xy(self.min_x as u16, self.min_y as u16)
    }

    #[inline]
    pub fn pack_max(self) -> u32 {
        GpuPrimitive::pack_xy(self.max_x as u16, self.max_y as u16)
    }
}

/// Subpixel-hinted glyph metrics returned by the 1D Font Atlas.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct GlyphMetrics {
    pub advance_26_6: i32,
    pub bearing_x: i16,
    pub bearing_y: i16,
    pub width: u16,
    pub height: u16,
    pub atlas_offset: u32,
}

/// Interface between the 5-Pass Layout Solver and the 1D BDA Font & Icon Atlas.
pub trait FontAtlas {
    fn glyph_metrics(&self, ch: char, font_size: u16, subpixel_phase: u8) -> GlyphMetrics;
    fn line_height(&self, font_size: u16) -> i32;
    fn ascent(&self, font_size: u16) -> i32;
    fn alloc_rgba_aligned(&mut self, rgba_bytes: &[u8]) -> Result<u32, LayoutError>;
}

/// Errors raised when an untrusted `.nak` binary violates Pass 0 or Pass 4 invariants.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayoutError {
    ArenaBoundsOutOfRange,
    FrameArenaOverlap {
        element_count: u32,
        frame_bytes_used: u32,
        frame_arena_size: u32,
    },
    InvalidRootParent(u32),
    InvalidParentIdx {
        index: usize,
        parent_idx: u32,
    },
    ConflictingAxisFlags {
        index: usize,
        flags: u32,
    },
    TextSliceOutOfBounds {
        index: usize,
        offset: u32,
        len: u32,
    },
    InvalidUtf8 {
        index: usize,
    },
    TextScratchOverflow,
    InvalidRgbaBuffer {
        index: usize,
        src_w: u32,
        src_h: u32,
        offset: u32,
        len: u32,
    },
    MissingArenaForRgbaBuffer {
        index: usize,
    },
    AtlasOverflow {
        requested_bytes: u32,
    },
}

// @PERF: Kept flat and zero-initializable (`Default`) so Passes 1..4 perform zero heap allocations.
// @INVARIANT: Because Pass 0 guarantees Root (`0`) has no parent and every child has index `i > 0`,
// `0` is an unambiguous empty sentinel for `first_child` and `next_sibling`.
#[derive(Copy, Clone, Debug, Default)]
struct LayoutNodeScratch {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    inner_w: i32,
    inner_h: i32,
    used_child_w: i32,
    used_child_h: i32,
    max_child_w: i32,
    max_child_h: i32,
    remaining_free_w: i32,
    remaining_free_h: i32,
    remaining_expand_w_count: i32,
    remaining_expand_h_count: i32,
    child_count: i32,
    cursor_x: i32,
    cursor_y: i32,
    line_w: i32,
    line_max_h: i32,
    line_items: u32,
    first_child: u32,
    next_sibling: u32,
    clip_rect: ClipRect,
}

/// Resolved output from a 5-Pass Layout solve.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct LayoutSolveResult {
    pub hot_id: u64,
    pub emitted_primitives: usize,
}

/// Host-side 5-Pass Clay-style Layout Solver.
#[derive(Default)]
pub struct LayoutSolver {
    elements: Vec<UiElement>,
    snap_text_offsets: Vec<u32>,
    text_scratch: Vec<u8>,
    scratch: Vec<LayoutNodeScratch>,
}

impl LayoutSolver {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn elements(&self) -> &[UiElement] {
        &self.elements
    }

    /// Reads `FrameContext` once with `read_volatile`, snapshots active `UiElement`s into private
    /// Host memory, and executes Pass 0 (topological DAG validation and UTF-8 string snapshot).
    pub fn capture_and_validate_pass0(
        &mut self,
        arena: &[u8],
        bounds: &ArenaBounds,
    ) -> Result<(), LayoutError> {
        bounds.validate_frame(arena.len(), 0, 0)?;

        // @SECURITY: One-shot volatile read of `FrameContext` prevents TOCTOU races on
        // `element_count` and `frame_bytes_used` when the Output Region is `MAP_SHARED`.
        // @SAFETY: `validate_frame` verified `frame_arena_offset + 64 <= arena.len()` and 64B alignment.
        let ctx = unsafe {
            let ctx_ptr =
                arena.as_ptr().add(bounds.frame_arena_offset as usize) as *const FrameContext;
            core::ptr::read_volatile(ctx_ptr)
        };
        bounds.validate_frame(arena.len(), ctx.element_count, ctx.frame_bytes_used)?;

        let elem_count_usize = ctx.element_count as usize;
        self.elements.clear();
        self.elements.reserve(elem_count_usize);

        let elems_byte_start = (bounds.frame_arena_offset + FRAME_ELEMENTS_OFFSET) as usize;
        // @SECURITY: Copy `UiElement`s into private Host memory via volatile reads so the guest
        // cannot mutate `parent_idx`, `layout_flags`, or `text_len` between Passes 0 and 4.
        // @SAFETY: `validate_frame` verified `elems_byte_start + elem_count_usize * 56 <= arena.len()`,
        // and `FRAME_ELEMENTS_OFFSET` (64) is 8-byte aligned for `UiElement`.
        unsafe {
            let src_ptr = arena.as_ptr().add(elems_byte_start) as *const UiElement;
            for i in 0..elem_count_usize {
                self.elements.push(core::ptr::read_volatile(src_ptr.add(i)));
            }
        }

        self.validate_pass0_internal(arena, bounds, ctx.frame_bytes_used)
    }

    /// Snapshots an in-memory slice of `UiElement`s and runs Pass 0 validation against `arena`.
    pub fn capture_from_elements(
        &mut self,
        elements: &[UiElement],
        arena: &[u8],
        bounds: &ArenaBounds,
        frame_bytes_used: u32,
    ) -> Result<(), LayoutError> {
        bounds.validate_frame(arena.len(), elements.len() as u32, frame_bytes_used)?;
        self.elements.clear();
        self.elements.extend_from_slice(elements);
        self.validate_pass0_internal(arena, bounds, frame_bytes_used)
    }

    /// Pass 0 (Forward $0 \dots N$): Validates topological DAG order, axis flags, and slice bounds,
    /// snapshotting UTF-8 strings into Host-private `text_scratch`.
    fn validate_pass0_internal(
        &mut self,
        arena: &[u8],
        bounds: &ArenaBounds,
        frame_bytes_used: u32,
    ) -> Result<(), LayoutError> {
        let n = self.elements.len();
        self.snap_text_offsets.clear();
        self.snap_text_offsets.resize(n, 0);
        self.text_scratch.clear();

        for i in 0..n {
            let elem = &self.elements[i];

            // @INVARIANT: Root (`i == 0`) must have `parent_idx == u32::MAX`; every node `i > 0`
            // must satisfy `parent_idx < i` so the tree is a topological DAG without cycles.
            if i == 0 {
                if elem.parent_idx != u32::MAX {
                    cold_path();
                    return Err(LayoutError::InvalidRootParent(elem.parent_idx));
                }
            } else if (elem.parent_idx as usize) >= i {
                cold_path();
                return Err(LayoutError::InvalidParentIdx {
                    index: i,
                    parent_idx: elem.parent_idx,
                });
            }

            if (elem.layout_flags & (LAYOUT_ROW | LAYOUT_COL)) == (LAYOUT_ROW | LAYOUT_COL) {
                cold_path();
                return Err(LayoutError::ConflictingAxisFlags {
                    index: i,
                    flags: elem.layout_flags,
                });
            }

            if (elem.layout_flags & LAYOUT_RGBA_BUFFER) != 0 {
                // @SECURITY: Require `src_w > 0 && src_h > 0`, 4-byte alignment, and exact byte
                // length `src_w * src_h * 4 == text_len` so `uber_ui.slang` never reads out-of-bounds
                // BDA memory when `p.bg_color == 0` or a dimension is zero.
                let src_w = elem.bg_color & 0xFFFF;
                let src_h = elem.bg_color >> 16;
                let expected_bytes = (src_w as u64) * (src_h as u64) * 4;
                let start = elem.text_offset as u64;
                let end = start + (elem.text_len as u64);

                if src_w == 0
                    || src_h == 0
                    || (elem.text_offset & 3) != 0
                    || expected_bytes != (elem.text_len as u64)
                    || !bounds.contains_slice(start, end, frame_bytes_used)
                {
                    cold_path();
                    return Err(LayoutError::InvalidRgbaBuffer {
                        index: i,
                        src_w,
                        src_h,
                        offset: elem.text_offset,
                        len: elem.text_len,
                    });
                }
            } else if elem.text_len > 0 {
                let start = elem.text_offset as u64;
                let end = start + (elem.text_len as u64);
                if !bounds.contains_slice(start, end, frame_bytes_used) {
                    cold_path();
                    return Err(LayoutError::TextSliceOutOfBounds {
                        index: i,
                        offset: elem.text_offset,
                        len: elem.text_len,
                    });
                }

                // @SECURITY: Cap total snapshotted UTF-8 bytes per frame to `MAX_FRAME_ARENA_SIZE`
                // so a malicious `.nak` cannot alias 10,000 elements onto a single multi-MB string
                // to trigger a multi-GB glyph-shaping DoS across Passes 1, 3, and 4.
                let len_usize = elem.text_len as usize;
                if self.text_scratch.len() + len_usize > (MAX_FRAME_ARENA_SIZE as usize) {
                    cold_path();
                    return Err(LayoutError::TextScratchOverflow);
                }

                let raw_slice = &arena[start as usize..end as usize];
                if core::str::from_utf8(raw_slice).is_err() {
                    cold_path();
                    return Err(LayoutError::InvalidUtf8 { index: i });
                }

                let snap_offset = self.text_scratch.len() as u32;
                self.text_scratch.extend_from_slice(raw_slice);
                self.snap_text_offsets[i] = snap_offset;
            }
        }

        Ok(())
    }

    #[inline]
    fn element_text(&self, i: usize) -> &str {
        let elem = &self.elements[i];
        if elem.text_len == 0 || (elem.layout_flags & LAYOUT_RGBA_BUFFER) != 0 {
            return "";
        }
        let start = self.snap_text_offsets[i] as usize;
        let end = start + (elem.text_len as usize);
        // @SAFETY: `self.text_scratch[start..end]` was validated via `core::str::from_utf8` in Pass 0.
        unsafe { core::str::from_utf8_unchecked(&self.text_scratch[start..end]) }
    }

    /// Executes Passes 1, 2, 3, and 4 over the validated snapshot in `O(N)` time with zero heap
    /// allocations (once `scratch` is warm), writing visible `GpuPrimitive`s into `out_primitives`.
    pub fn solve(
        &mut self,
        view_rect: ClipRect,
        scroll_y: i32,
        mouse_x: i32,
        mouse_y: i32,
        arena: Option<&[u8]>,
        atlas: &mut impl FontAtlas,
        out_primitives: &mut Vec<GpuPrimitive>,
    ) -> Result<LayoutSolveResult, LayoutError> {
        let n = self.elements.len();
        let start_prim_len = out_primitives.len();
        if n == 0 {
            return Ok(LayoutSolveResult {
                hot_id: 0,
                emitted_primitives: 0,
            });
        }

        let viewport_w = (view_rect.max_x - view_rect.min_x).max(0);
        let viewport_h = (view_rect.max_y - view_rect.min_y).max(0);

        self.scratch.clear();
        self.scratch.resize(n, LayoutNodeScratch::default());

        // =========================================================================
        // PASS 1: Intrinsic Widths & Intrusive Sibling List (Reverse: N - 1 ..= 0)
        // =========================================================================
        for i in (0..n).rev() {
            let elem = self.elements[i];
            let flags = elem.layout_flags;
            let is_row = (flags & LAYOUT_ROW) != 0;
            let is_wrap = (flags & LAYOUT_WRAP) != 0;
            let pad_h = (elem.padding[1] as i32) + (elem.padding[3] as i32);
            let gap = elem.gap as i32;

            let child_content_w = if is_row && !is_wrap {
                self.scratch[i].used_child_w + (self.scratch[i].child_count - 1).max(0) * gap
            } else {
                self.scratch[i].max_child_w
            };

            let text_w = if (flags & LAYOUT_RGBA_BUFFER) != 0 {
                (elem.bg_color & 0xFFFF) as i32
            } else if elem.text_len > 0 {
                let mut max_w = 0i32;
                for_each_text_line(
                    self.element_text(i),
                    elem.font_size.max(1),
                    None,
                    atlas,
                    |_, w_px| max_w = max_w.max(w_px),
                );
                max_w
            } else {
                0
            };

            let w = if elem.width > 0 {
                elem.width as i32
            } else {
                child_content_w.max(text_w) + pad_h
            };
            self.scratch[i].w = w;

            if i > 0 {
                let p = elem.parent_idx as usize;
                // @INVARIANT: Iterating in reverse (`N - 1` down to `1`) and prepending `i` to
                // `scratch[p].first_child` constructs the forward sibling list (`c_1 -> c_k`).
                // Because `i >= 1`, `0` serves as the empty-list sentinel without a custom reset.
                self.scratch[i].next_sibling = self.scratch[p].first_child;
                self.scratch[p].first_child = i as u32;
                self.scratch[p].child_count += 1;
                self.scratch[p].used_child_w += w;
                self.scratch[p].max_child_w = self.scratch[p].max_child_w.max(w);
                if (flags & LAYOUT_EXPAND_W) != 0 {
                    self.scratch[p].remaining_expand_w_count += 1;
                }
            }
        }

        // =========================================================================
        // PASS 2: Final Widths & `LAYOUT_EXPAND_W` Grow (Forward: 0 .. N)
        // =========================================================================
        for i in 0..n {
            let elem = self.elements[i];
            let flags = elem.layout_flags;

            if i == 0 {
                if elem.width == 0 || (flags & LAYOUT_EXPAND_W) != 0 {
                    self.scratch[0].w = viewport_w;
                }
            } else if (flags & LAYOUT_EXPAND_W) != 0 {
                let p = elem.parent_idx as usize;
                let p_flags = self.elements[p].layout_flags;
                if (p_flags & LAYOUT_ROW) != 0 && (p_flags & LAYOUT_WRAP) == 0 {
                    // @INVARIANT: `w[i]` was already included in `scratch[p].used_child_w` during
                    // Pass 1, so `w[i] += share` preserves both intrinsic min width and pixel sum.
                    let count = self.scratch[p].remaining_expand_w_count;
                    if count > 0 {
                        let share = self.scratch[p].remaining_free_w / count;
                        self.scratch[i].w += share;
                        self.scratch[p].remaining_free_w -= share;
                        self.scratch[p].remaining_expand_w_count -= 1;
                    }
                } else {
                    self.scratch[i].w = self.scratch[i].w.max(self.scratch[p].inner_w);
                }
            }

            let pad_h = (elem.padding[1] as i32) + (elem.padding[3] as i32);
            let inner_w = (self.scratch[i].w - pad_h).max(0);
            self.scratch[i].inner_w = inner_w;
            let total_gaps_w = (self.scratch[i].child_count - 1).max(0) * (elem.gap as i32);
            self.scratch[i].remaining_free_w =
                (inner_w - self.scratch[i].used_child_w - total_gaps_w).max(0);
        }

        // =========================================================================
        // PASS 3: Wrap & Intrinsic Heights (Reverse: N - 1 ..= 0)
        // =========================================================================
        for i in (0..n).rev() {
            let elem = self.elements[i];
            let flags = elem.layout_flags;
            let is_row = (flags & LAYOUT_ROW) != 0;
            let is_wrap = (flags & LAYOUT_WRAP) != 0;
            let pad_v = (elem.padding[0] as i32) + (elem.padding[2] as i32);
            let gap = elem.gap as i32;
            let inner_w = self.scratch[i].inner_w;

            let child_content_h = if is_row && is_wrap {
                // Walk the intrusive forward child list (`c_1 -> c_k`, sentinel `0`) using the
                // exact same greedy line-break rule as Pass 4.
                let mut line_w = 0i32;
                let mut line_max_h = 0i32;
                let mut line_items = 0u32;
                let mut wrapped_h = 0i32;

                let mut c = self.scratch[i].first_child;
                while c != 0 {
                    let c_idx = c as usize;
                    let cw = self.scratch[c_idx].w;
                    let ch = self.scratch[c_idx].h;
                    if line_items > 0 && line_w + gap + cw > inner_w {
                        wrapped_h += line_max_h + gap;
                        line_w = cw;
                        line_max_h = ch;
                        line_items = 1;
                    } else {
                        if line_items > 0 {
                            line_w += gap;
                        }
                        line_w += cw;
                        line_max_h = line_max_h.max(ch);
                        line_items += 1;
                    }
                    c = self.scratch[c_idx].next_sibling;
                }
                if line_items > 0 {
                    wrapped_h += line_max_h;
                }
                wrapped_h
            } else if is_row {
                self.scratch[i].max_child_h
            } else {
                self.scratch[i].used_child_h + (self.scratch[i].child_count - 1).max(0) * gap
            };

            let text_h = if (flags & LAYOUT_RGBA_BUFFER) != 0 {
                (elem.bg_color >> 16) as i32
            } else if elem.text_len > 0 {
                let font_size = elem.font_size.max(1);
                let wrap_limit = if is_wrap { Some(inner_w) } else { None };
                let mut lines = 0i32;
                for_each_text_line(
                    self.element_text(i),
                    font_size,
                    wrap_limit,
                    atlas,
                    |_, _| {
                        lines += 1;
                    },
                );
                lines * atlas.line_height(font_size)
            } else {
                0
            };

            let h = if elem.height > 0 {
                elem.height as i32
            } else {
                child_content_h.max(text_h) + pad_v
            };
            self.scratch[i].h = h;

            if i > 0 {
                let p = elem.parent_idx as usize;
                self.scratch[p].used_child_h += h;
                self.scratch[p].max_child_h = self.scratch[p].max_child_h.max(h);
                if (flags & LAYOUT_EXPAND_H) != 0 {
                    self.scratch[p].remaining_expand_h_count += 1;
                }
            }
        }

        // =========================================================================
        // PASS 4: Final Heights, Alignment, Culling, Hit-Testing & VRAM Emit (0 .. N)
        // =========================================================================
        let mut hot_id = 0u64;

        for i in 0..n {
            let elem = self.elements[i];
            let flags = elem.layout_flags;

            // Step 4A: Finalize `h[i]` (`LAYOUT_EXPAND_H`).
            if i == 0 {
                if elem.height == 0 || (flags & LAYOUT_EXPAND_H) != 0 {
                    self.scratch[0].h = viewport_h;
                }
            } else if (flags & LAYOUT_EXPAND_H) != 0 {
                let p = elem.parent_idx as usize;
                let p_flags = self.elements[p].layout_flags;
                if (p_flags & LAYOUT_ROW) == 0 {
                    let count = self.scratch[p].remaining_expand_h_count;
                    if count > 0 {
                        let share = self.scratch[p].remaining_free_h / count;
                        self.scratch[i].h += share;
                        self.scratch[p].remaining_free_h -= share;
                        self.scratch[p].remaining_expand_h_count -= 1;
                    }
                } else if (p_flags & LAYOUT_WRAP) == 0 {
                    self.scratch[i].h = self.scratch[i].h.max(self.scratch[p].inner_h);
                }
            }

            // Step 4B: Position `(x[i], y[i])` and advance parent cursor.
            let parent_clip = if i == 0 {
                self.scratch[0].x = view_rect.min_x;
                self.scratch[0].y = view_rect.min_y;
                view_rect
            } else {
                let p = elem.parent_idx as usize;
                let p_elem = self.elements[p];
                let p_flags = p_elem.layout_flags;
                let p_gap = p_elem.gap as i32;
                let p_is_row = (p_flags & LAYOUT_ROW) != 0;
                let p_is_wrap = (p_flags & LAYOUT_WRAP) != 0;
                let p_align_cross = (p_flags & ALIGN_CENTER_CROSS) != 0;

                let cw = self.scratch[i].w;
                let ch = self.scratch[i].h;

                if p_is_row && p_is_wrap {
                    let p_inner_start_x = self.scratch[p].x + (p_elem.padding[3] as i32);
                    if self.scratch[p].line_items > 0
                        && self.scratch[p].line_w + p_gap + cw > self.scratch[p].inner_w
                    {
                        self.scratch[p].cursor_x = p_inner_start_x;
                        self.scratch[p].cursor_y += self.scratch[p].line_max_h + p_gap;
                        self.scratch[p].line_w = 0;
                        self.scratch[p].line_max_h = 0;
                        self.scratch[p].line_items = 0;
                    }
                    if self.scratch[p].line_items > 0 {
                        self.scratch[p].cursor_x += p_gap;
                        self.scratch[p].line_w += p_gap;
                    }
                    self.scratch[i].x = self.scratch[p].cursor_x;
                    self.scratch[i].y = self.scratch[p].cursor_y;
                    self.scratch[p].cursor_x += cw;
                    self.scratch[p].line_w += cw;
                    self.scratch[p].line_max_h = self.scratch[p].line_max_h.max(ch);
                    self.scratch[p].line_items += 1;
                } else if p_is_row {
                    let cross_off = if p_align_cross {
                        (self.scratch[p].inner_h - ch).max(0) / 2
                    } else {
                        0
                    };
                    self.scratch[i].x = self.scratch[p].cursor_x;
                    self.scratch[i].y = self.scratch[p].cursor_y + cross_off;
                    self.scratch[p].cursor_x += cw + p_gap;
                } else {
                    let cross_off = if p_align_cross {
                        (self.scratch[p].inner_w - cw).max(0) / 2
                    } else {
                        0
                    };
                    self.scratch[i].x = self.scratch[p].cursor_x + cross_off;
                    self.scratch[i].y = self.scratch[p].cursor_y;
                    self.scratch[p].cursor_y += ch + p_gap;
                }

                self.scratch[p].clip_rect
            };

            // Step 4C: Initialize `scratch[i]` for `i`'s own children.
            let pad_top = elem.padding[0] as i32;
            let pad_bottom = elem.padding[2] as i32;
            let pad_left = elem.padding[3] as i32;

            let inner_h = (self.scratch[i].h - (pad_top + pad_bottom)).max(0);
            self.scratch[i].inner_h = inner_h;

            let total_gaps_h = (self.scratch[i].child_count - 1).max(0) * (elem.gap as i32);
            self.scratch[i].remaining_free_h =
                (inner_h - self.scratch[i].used_child_h - total_gaps_h).max(0);

            let mut start_x = self.scratch[i].x + pad_left;
            let mut start_y = self.scratch[i].y + pad_top;
            if i == 0 {
                start_y = start_y.saturating_sub(scroll_y);
            }

            if (flags & ALIGN_CENTER_MAIN) != 0 {
                let is_row = (flags & LAYOUT_ROW) != 0;
                let is_wrap = (flags & LAYOUT_WRAP) != 0;
                if is_row && !is_wrap && self.scratch[i].remaining_expand_w_count == 0 {
                    start_x += self.scratch[i].remaining_free_w / 2;
                } else if !is_row && self.scratch[i].remaining_expand_h_count == 0 {
                    start_y += self.scratch[i].remaining_free_h / 2;
                }
            }
            self.scratch[i].cursor_x = start_x;
            self.scratch[i].cursor_y = start_y;

            let x = self.scratch[i].x;
            let y = self.scratch[i].y;
            let w = self.scratch[i].w;
            let h = self.scratch[i].h;

            // @INVARIANT: Element `i`'s own box/icon primitive clips against `parent_clip` (so its
            // outer SDF drop shadow is not sliced off by its own bounds), whereas `i`'s glyphs,
            // descendant children, and hit-testing clip against `self_clip`.
            let self_clip = parent_clip.intersect(ClipRect::from_viewport(x, y, w, h));
            self.scratch[i].clip_rect = self_clip;

            // Step 4D: Painter's-Order Hit-Testing (`hot_id`).
            if elem.id != 0 && !self_clip.is_empty() && self_clip.contains(mouse_x, mouse_y) {
                hot_id = elem.id;
            }

            // Step 4E: Viewport Culling & `GpuPrimitive` Emission.
            if w > 0 && h > 0 && !parent_clip.is_empty() {
                let is_rgba_buf = (flags & LAYOUT_RGBA_BUFFER) != 0;
                let has_visible_box = is_rgba_buf
                    || (elem.bg_color & 0xFF) != 0
                    || (elem.border_width > 0 && (elem.border_color & 0xFF) != 0)
                    || elem.shadow_blur > 0;

                if has_visible_box {
                    let shadow_pad = (elem.shadow_blur as i32) * 2;
                    let expanded_box = ClipRect::from_viewport(
                        x - shadow_pad,
                        y - shadow_pad,
                        w + shadow_pad * 2,
                        h + shadow_pad * 2,
                    );

                    if !parent_clip.intersect(expanded_box).is_empty() {
                        let (kind, atlas_offset) = if is_rgba_buf {
                            let Some(arena_bytes) = arena else {
                                cold_path();
                                return Err(LayoutError::MissingArenaForRgbaBuffer { index: i });
                            };
                            let start = elem.text_offset as usize;
                            let end = start + (elem.text_len as usize);
                            (
                                PRIM_KIND_ICON_RGBA,
                                atlas.alloc_rgba_aligned(&arena_bytes[start..end])?,
                            )
                        } else {
                            (PRIM_KIND_BOX, 0)
                        };

                        out_primitives.push(GpuPrimitive {
                            pos: [x as f32, y as f32],
                            size: [w as f32, h as f32],
                            bg_color: elem.bg_color,
                            border_color: elem.border_color,
                            radius: elem.corner_radius as f32,
                            shadow_blur: elem.shadow_blur as f32,
                            clip_min_xy: parent_clip.pack_min(),
                            clip_max_xy: parent_clip.pack_max(),
                            kind_and_offset: GpuPrimitive::pack_kind_and_offset(kind, atlas_offset),
                            border_width: elem.border_width as f32,
                        });
                    }
                }
            }

            // Step 4F: Emit `PRIM_KIND_GLYPH_GRAY` instances for visible text.
            if elem.text_len > 0
                && (flags & LAYOUT_RGBA_BUFFER) == 0
                && (elem.text_color & 0xFF) != 0
                && !self_clip.is_empty()
            {
                let font_size = elem.font_size.max(1);
                let line_h = atlas.line_height(font_size);
                let ascent = atlas.ascent(font_size);
                let inner_w = self.scratch[i].inner_w;
                let wrap_limit = if (flags & LAYOUT_WRAP) != 0 {
                    Some(inner_w)
                } else {
                    None
                };
                let center_h = (flags & (ALIGN_CENTER_MAIN | ALIGN_CENTER_CROSS)) != 0
                    && elem.width > 0
                    || ((flags & LAYOUT_ROW) != 0 && (flags & ALIGN_CENTER_MAIN) != 0)
                    || ((flags & LAYOUT_ROW) == 0 && (flags & ALIGN_CENTER_CROSS) != 0);
                let center_v = ((flags & LAYOUT_ROW) != 0 && (flags & ALIGN_CENTER_CROSS) != 0)
                    || ((flags & LAYOUT_ROW) == 0 && (flags & ALIGN_CENTER_MAIN) != 0);

                let text = self.element_text(i);
                let mut total_lines = 0i32;
                if center_v {
                    for_each_text_line(text, font_size, wrap_limit, atlas, |_, _| {
                        total_lines += 1;
                    });
                }
                let base_y_offset = if center_v {
                    (inner_h - total_lines * line_h).max(0) / 2
                } else {
                    0
                };

                let text_origin_x = x + pad_left;
                let text_origin_y = (if i == 0 {
                    (y + pad_top).saturating_sub(scroll_y)
                } else {
                    y + pad_top
                }) + base_y_offset;
                let clip_min_packed = self_clip.pack_min();
                let clip_max_packed = self_clip.pack_max();
                let text_color = elem.text_color;

                let mut line_idx = 0i32;
                for_each_text_line(text, font_size, wrap_limit, atlas, |line_str, line_w_px| {
                    let line_top_y = text_origin_y + line_idx * line_h;
                    let line_bottom_y = line_top_y + line_h;
                    line_idx += 1;

                    if line_bottom_y <= self_clip.min_y || line_top_y >= self_clip.max_y {
                        return;
                    }

                    let line_start_x = if center_h {
                        text_origin_x + (inner_w - line_w_px).max(0) / 2
                    } else {
                        text_origin_x
                    };
                    let baseline_y = line_top_y + ascent;
                    let mut pen_x_26_6 = 0i32;

                    for ch in line_str.chars() {
                        let phase = ((pen_x_26_6 >> 4) & 3) as u8;
                        let m = atlas.glyph_metrics(ch, font_size, phase);
                        let gx = line_start_x + (pen_x_26_6 >> 6) + (m.bearing_x as i32);
                        let gy = baseline_y - (m.bearing_y as i32);
                        pen_x_26_6 += m.advance_26_6;

                        if m.width > 0 && m.height > 0 {
                            let gw = m.width as i32;
                            let gh = m.height as i32;
                            if !self_clip
                                .intersect(ClipRect::from_viewport(gx, gy, gw, gh))
                                .is_empty()
                            {
                                out_primitives.push(GpuPrimitive {
                                    pos: [gx as f32, gy as f32],
                                    size: [gw as f32, gh as f32],
                                    bg_color: text_color,
                                    border_color: 0,
                                    radius: 0.0,
                                    shadow_blur: 0.0,
                                    clip_min_xy: clip_min_packed,
                                    clip_max_xy: clip_max_packed,
                                    kind_and_offset: GpuPrimitive::pack_kind_and_offset(
                                        PRIM_KIND_GLYPH_GRAY,
                                        m.atlas_offset,
                                    ),
                                    border_width: 0.0,
                                });
                            }
                        }
                    }
                });
            }
        }

        Ok(LayoutSolveResult {
            hot_id,
            emitted_primitives: out_primitives.len() - start_prim_len,
        })
    }
}

// @INVARIANT: Passes 1, 3, and 4 all use `for_each_text_line` with the identical `26.6` fixed-point
// advance accumulator (`(pen_x_26_6 + 63) >> 6`) so subpixel advances (`0.25 px`, `0.50 px`, `0.75 px`)
// never cause Pass 4 glyph positions to diverge from Pass 1/3 box widths or line-break points.
fn for_each_text_line<'a>(
    text: &'a str,
    font_size: u16,
    max_width_px: Option<i32>,
    atlas: &impl FontAtlas,
    mut on_line: impl FnMut(&'a str, i32),
) {
    for para in text.split('\n') {
        let Some(limit_px) = max_width_px else {
            let mut pen_x_26_6 = 0i32;
            for ch in para.chars() {
                let phase = ((pen_x_26_6 >> 4) & 3) as u8;
                pen_x_26_6 += atlas.glyph_metrics(ch, font_size, phase).advance_26_6;
            }
            on_line(para, (pen_x_26_6 + 63) >> 6);
            continue;
        };

        if para.is_empty() {
            on_line("", 0);
            continue;
        }

        let limit_px = limit_px.max(1);
        let mut rem = para;
        while !rem.is_empty() {
            let mut line_pen_26_6 = 0i32;
            let mut last_break_trim_end: Option<(usize, i32)> = None;
            let mut last_break_next_start: usize = 0;
            let mut prev_was_space = false;
            let mut split_at: Option<(usize, i32, usize)> = None;

            for (byte_idx, ch) in rem.char_indices() {
                let ch_len = ch.len_utf8();
                let phase = ((line_pen_26_6 >> 4) & 3) as u8;
                let adv = atlas.glyph_metrics(ch, font_size, phase).advance_26_6;
                let next_pen = line_pen_26_6 + adv;
                let next_px = (next_pen + 63) >> 6;

                if byte_idx > 0 && next_px > limit_px {
                    if let Some((trim_end, trim_pen)) = last_break_trim_end {
                        split_at = Some((trim_end, (trim_pen + 63) >> 6, last_break_next_start));
                    } else {
                        split_at = Some((byte_idx, (line_pen_26_6 + 63) >> 6, byte_idx));
                    }
                    break;
                }

                if ch == ' ' {
                    if !prev_was_space {
                        last_break_trim_end = Some((byte_idx, line_pen_26_6));
                    }
                    last_break_next_start = byte_idx + ch_len;
                    prev_was_space = true;
                } else {
                    prev_was_space = false;
                }
                line_pen_26_6 = next_pen;
            }

            if let Some((emit_end, width_px, next_start)) = split_at {
                on_line(&rem[..emit_end], width_px);
                rem = &rem[next_start..];
            } else {
                on_line(rem, (line_pen_26_6 + 63) >> 6);
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nak_abi::ARENA_CODE_OFFSET;

    #[derive(Clone, Debug)]
    struct DeterministicAtlas {
        cursor_bytes: u32,
        capacity_bytes: u32,
    }

    impl Default for DeterministicAtlas {
        fn default() -> Self {
            Self {
                cursor_bytes: 1024,
                capacity_bytes: 4 * 1024 * 1024,
            }
        }
    }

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

        fn alloc_rgba_aligned(&mut self, rgba_bytes: &[u8]) -> Result<u32, LayoutError> {
            let aligned_start = (self.cursor_bytes as u64 + 3) & !3;
            let end = aligned_start + (rgba_bytes.len() as u64);
            if end > (self.capacity_bytes as u64).min(MAX_ATLAS_BYTE_OFFSET) {
                return Err(LayoutError::AtlasOverflow {
                    requested_bytes: rgba_bytes.len() as u32,
                });
            }
            self.cursor_bytes = end as u32;
            Ok(aligned_start as u32)
        }
    }

    fn test_bounds() -> (Vec<u8>, ArenaBounds) {
        let bounds = ArenaBounds {
            rodata_offset: ARENA_CODE_OFFSET,
            rodata_size: 4096,
            data_offset: 0,
            data_bss_size: 0,
            frame_arena_offset: 0x0000_2000,
            frame_arena_size: 64 * 1024,
            heap_offset: 0x0001_2000,
            heap_size: 16 * 1024,
        };
        let arena = vec![0u8; (bounds.heap_offset + bounds.heap_size) as usize];
        (arena, bounds)
    }

    // Catches Pass 0 security boundary bypasses: cycle-forming `parent_idx >= i`, conflicting
    // row/col flags, double-ended frame arena overlap, `u32` addition overflow on `text_offset`,
    // and zero-dimension `LAYOUT_RGBA_BUFFER` attacks.
    #[test]
    fn pass0_rejects_malformed_dag_arena_overlap_and_rgba_bypasses() {
        let (mut arena, bounds) = test_bounds();
        let mut solver = LayoutSolver::new();

        // 1. Root with `parent_idx != u32::MAX` must fail.
        assert_eq!(
            solver.capture_from_elements(&[UiElement::default()], &arena, &bounds, 0),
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
            solver.capture_from_elements(&cycle, &arena, &bounds, 0),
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
            solver.capture_from_elements(&bad_axis, &arena, &bounds, 0),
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
            solver.capture_from_elements(&root_only, &arena, &bounds, bounds.frame_arena_size),
            Err(LayoutError::FrameArenaOverlap {
                element_count: 1,
                frame_bytes_used: bounds.frame_arena_size,
                frame_arena_size: bounds.frame_arena_size,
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
            solver.capture_from_elements(&overflow_text, &arena, &bounds, 0),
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
            text_offset: bounds.rodata_offset,
            width: 320,
            height: 200,
            ..Default::default()
        }];
        assert_eq!(
            solver.capture_from_elements(&zero_rgba, &arena, &bounds, 0),
            Err(LayoutError::InvalidRgbaBuffer {
                index: 0,
                src_w: 0,
                src_h: 0,
                offset: bounds.rodata_offset,
                len: 0,
            })
        );

        // 7. Valid `LAYOUT_RGBA_BUFFER` (`4x2` pixels = 32 bytes, 4B-aligned in `.rodata`) succeeds
        // and emits `PRIM_KIND_ICON_RGBA` with 4-byte-aligned `atlas_offset`.
        arena[bounds.rodata_offset as usize..(bounds.rodata_offset as usize + 32)].fill(0xFF);
        let valid_rgba = [UiElement {
            parent_idx: u32::MAX,
            layout_flags: LAYOUT_RGBA_BUFFER,
            bg_color: 4 | (2 << 16),
            border_color: 0xCBA6F7FF,
            border_width: 2,
            corner_radius: 8,
            text_offset: bounds.rodata_offset,
            text_len: 32,
            width: 320,
            height: 200,
            ..Default::default()
        }];
        solver
            .capture_from_elements(&valid_rgba, &arena, &bounds, 0)
            .unwrap();
        let mut atlas = DeterministicAtlas::default();
        let mut prims = Vec::new();
        solver
            .solve(
                ClipRect::from_viewport(0, 0, 800, 600),
                0,
                0,
                0,
                Some(&arena),
                &mut atlas,
                &mut prims,
            )
            .unwrap();
        assert_eq!(prims.len(), 1);
        assert_eq!(prims[0].kind_and_offset >> 24, PRIM_KIND_ICON_RGBA);
        assert_eq!((prims[0].kind_and_offset & 0x00FF_FFFF) & 3, 0);
        assert_eq!(prims[0].bg_color, 4 | (2 << 16));
        assert_eq!(prims[0].border_color, 0xCBA6F7FF);
    }

    // Catches pixel loss in `LAYOUT_EXPAND_W` / `LAYOUT_EXPAND_H` when integer division has a
    // non-zero remainder (`100 / 3`) or when an expanding child already has non-zero intrinsic
    // size from its own children, and verifies cross-axis expand (`LAYOUT_EXPAND_W` in `LAYOUT_COL`).
    #[test]
    fn pass2_and_pass4_conserve_exact_pixels_across_main_and_cross_axes() {
        let (arena, bounds) = test_bounds();
        let mut solver = LayoutSolver::new();
        let mut atlas = DeterministicAtlas::default();
        let mut prims = Vec::new();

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

        solver
            .capture_from_elements(&elements, &arena, &bounds, 0)
            .unwrap();
        solver
            .solve(
                ClipRect::from_viewport(0, 0, 1000, 600),
                0,
                0,
                0,
                None,
                &mut atlas,
                &mut prims,
            )
            .unwrap();

        // Conservation law: sum of the 4 row children's widths + horizontal padding (26) + 3 gaps (21) == 1000.
        let (w1, w2, w4, w5) = (
            prims[1].size[0] as i32,
            prims[2].size[0] as i32,
            prims[4].size[0] as i32,
            prims[5].size[0] as i32,
        );
        assert_eq!(w1 + w2 + w4 + w5 + 26 + 3 * 7, 1000);
        assert!(w2 >= 80);

        // Cross-axis expand law: all `LAYOUT_EXPAND_H` children take `inner_h = 600 - 20 = 580`.
        for idx in [1, 2, 4, 5] {
            assert_eq!(prims[idx].size[1] as i32, 580);
        }
    }

    // Catches Pass 3 vs Pass 4 line-break divergence and verifies 0-guest-cycle window resize
    // reflow (`1000x600` -> `500x600` -> `300x600`) on a single captured snapshot (`arena: None`).
    #[test]
    fn zero_guest_cycle_resize_reflows_wrapped_rows_and_text() {
        let (arena, bounds) = test_bounds();
        let mut solver = LayoutSolver::new();
        let mut atlas = DeterministicAtlas::default();
        let mut prims = Vec::new();

        let elements = [
            UiElement {
                parent_idx: u32::MAX,
                layout_flags: LAYOUT_COL,
                bg_color: 0x11111BFF,
                ..Default::default()
            },
            UiElement {
                parent_idx: 0,
                layout_flags: LAYOUT_ROW | LAYOUT_WRAP | LAYOUT_EXPAND_W,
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
        solver
            .capture_from_elements(&elements, &arena, &bounds, 0)
            .unwrap();

        // 1. Wide viewport (`1000x600`): 1 row of height `100 px`; footer at `y = 100`, `width = 1000`.
        prims.clear();
        solver
            .solve(
                ClipRect::from_viewport(0, 0, 1000, 600),
                0,
                0,
                0,
                None,
                &mut atlas,
                &mut prims,
            )
            .unwrap();
        assert_eq!(
            (prims[1].size, prims[4].pos, prims[5].pos, prims[5].size[0]),
            ([1000.0, 100.0], [500.0, 0.0], [0.0, 100.0], 1000.0)
        );

        // 2. Medium resize (`500x600`): forward order packs (`300x20` + `200x100` -> row 1 height 100)
        // and wraps `300x100` onto row 2 (`y = 100`), growing height to `200 px` and pushing footer to `y = 200`.
        prims.clear();
        solver
            .solve(
                ClipRect::from_viewport(0, 0, 500, 600),
                0,
                0,
                0,
                None,
                &mut atlas,
                &mut prims,
            )
            .unwrap();
        assert_eq!(
            (prims[1].size, prims[4].pos, prims[5].pos, prims[5].size[0]),
            ([500.0, 200.0], [0.0, 100.0], [0.0, 200.0], 500.0)
        );

        // 3. Narrow resize (`300x600`): all 3 children stack onto 3 rows (`20 + 100 + 100 = 220 px`),
        // pushing the footer down to `y = 220`, `width = 300`.
        prims.clear();
        solver
            .solve(
                ClipRect::from_viewport(0, 0, 300, 600),
                0,
                0,
                0,
                None,
                &mut atlas,
                &mut prims,
            )
            .unwrap();
        assert_eq!(prims[1].size, [300.0, 220.0]);
        assert_eq!(
            (prims[3].pos, prims[4].pos, prims[5].pos, prims[5].size[0]),
            ([0.0, 20.0], [0.0, 120.0], [0.0, 220.0], 300.0)
        );

        // Multi-space text wrapping preserves intermediate words ("a b") and re-measures from phase 0,
        // falling back to character-boundary wrapping when a single word exceeds `limit_px`.
        let mut lines = Vec::new();
        for_each_text_line("a b cdefg", 10, Some(32), &atlas, |s, w| lines.push((s, w)));
        assert_eq!(lines, vec![("a b", 18), ("cdefg", 30)]);

        lines.clear();
        for_each_text_line("a b cdefg", 10, Some(28), &atlas, |s, w| lines.push((s, w)));
        assert_eq!(lines, vec![("a b", 18), ("cdef", 24), ("g", 6)]);
    }

    // Catches `u16` coordinate overflow (`800,000 px > 65,535`), negative `scroll_y` underflow,
    // viewport culling leaks, and click-through hit-testing on clipped elements across 10,000 cards.
    #[test]
    fn ten_thousand_cards_scroll_culling_and_clipped_hit_testing() {
        let (_arena, bounds) = test_bounds();
        let mut solver = LayoutSolver::new();
        let mut atlas = DeterministicAtlas::default();

        let total_cards = 10_000usize;
        let mut elements = Vec::with_capacity(total_cards + 1);
        elements.push(UiElement {
            parent_idx: u32::MAX,
            layout_flags: LAYOUT_COL,
            bg_color: 0x11111BFF,
            ..Default::default()
        });
        for idx in 1..=total_cards {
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

        let big_bounds = ArenaBounds {
            frame_arena_size: 1024 * 1024,
            heap_offset: 0x0010_2000,
            ..bounds
        };
        let big_arena = vec![0u8; (big_bounds.heap_offset + big_bounds.heap_size) as usize];
        solver
            .capture_from_elements(&elements, &big_arena, &big_bounds, 0)
            .unwrap();

        let mut prims = Vec::new();
        // Scroll down to `scroll_y = 400_000 px` (card #5001 at `y = 0`, well beyond `u16::MAX = 65,535`).
        let res = solver
            .solve(
                ClipRect::from_viewport(0, 0, 1000, 800),
                400_000,
                500,
                10,
                None,
                &mut atlas,
                &mut prims,
            )
            .unwrap();

        // Root + 12 visible/shadow-touching cards = 13 primitives (9,988 off-screen cards culled!).
        assert_eq!(res.emitted_primitives, 13);
        // Mouse at `(500, 10)` hits card #5001 (`y = 0..80`), NOT card #5000 (`y = -80..0`).
        assert_eq!(res.hot_id, 5001);
    }
}
