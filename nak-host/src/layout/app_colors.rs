use core::array;
use core::mem;

use nak_abi::element::{
    EXT_ACTIVE_FIELDS_SHIFT, EXT_ACTIVE_PAINT, EXT_BORDER_SIDES_MASK, EXT_HOVER_FIELDS_SHIFT, EXT_HOVER_PAINT,
    EXT_PAINT_BLOCK_WORDS, UiElement,
};
use nak_abi::frame::DEFAULT_SCALE_PERMILLE;
use nak_ui::{Palette, blend_opaque, calculate_contrast, move_to_contrast, with_alpha};

use super::{CapturedFrame, is_overlay, is_pixels, is_top_layer, paint_fields, read_ext_mask, takes_pointer};
use crate::renderer::CLEAR_RGBA;
use crate::scroll::SCROLL_BITS;

const REST: usize = 0;
const HOVER: usize = 1;
const ACTIVE: usize = 2;
const OPAQUE: u32 = 0xFF;
const TABLE_SLOT_BITS: u32 = 10;
/// Maximum distinct colors per frame that run contrast walks. Later colors only map onto the theme scale.
const MAX_NEW_COLORS: u32 = 16_384;
/// Maximum distinct text colors tracked when choosing the app text endpoint.
const MAX_TEXT_COLORS: usize = 32;
/// Minimum share (`1 / TEXT_END_SHARE`) of readable text bytes required for a text-end candidate.
const TEXT_END_SHARE: u64 = 20;
/// Minimum luma gap between the app page and text endpoints so saturated low-luma hues do not collapse the scale.
const TEXT_END_LUMA: f32 = 48.0;
const BAR_CONTRAST: u32 = 200;
const MARK_CONTRAST: u32 = 300;
const TEXT_CONTRAST: u32 = 450;
/// Contrast ceiling below which two fills look merged.
const MERGED_CONTRAST: u32 = 102;
/// Maximum hue channel spread that still counts as neutral gray.
const GRAY_RANGE: f32 = 40.0;
/// Hue spread past `GRAY_RANGE` over which fills blend from gray to strong (or tile).
const STRONG_SPAN: f32 = 60.0;
const TILE_SPAN: f32 = 20.0;

type Rgb = [f32; 3];
/// The fill, the border and the text of an element.
type Colors = [u32; 3];

/// Translated hover and active colors for an element whose ext record stays untouched.
#[derive(Clone, Copy)]
pub(super) struct TranslatedPaint {
    pub(super) index: u32,
    pub(super) hover: Colors,
    pub(super) active: Colors,
}

/// Per-guest translation state kept across frames (scale endpoints and color lookup table).
#[rustfmt::skip]
#[derive(Default)]
pub struct AppColors {
    ends        : Ends,
    /// Highest-contrast readable text color seen for the current app page, or `None` before one appears.
    app_text    : Option<u32>,
    text_colors : Vec<TextColor>,
    nodes       : Vec<Node>,
    pictures    : Vec<u32>,
    /// One entry per node in a frame with pictures, and empty in any other frame.
    containers  : Vec<Container>,
    surfaces    : Vec<Surface>,
    table       : Vec<TableSlot>,
    /// Distinct colors computed so far in this frame, capped at `MAX_NEW_COLORS`.
    new_colors  : u32,
}

impl CapturedFrame {
    /// Translates the colors of a logical-pixel frame after Pass 0 to match `palette`.
    // @SECURITY A hostile frame can give every element distinct colors. Contrast walks stop after `MAX_NEW_COLORS`
    // (at most three walks of 32 mixes each), parent climbs visit each node once, and all indices are Pass 0 checked.
    pub fn translate_colors(&mut self, palette: &Palette, colors: &mut AppColors) {
        let Some(root) = self.elements.first_mut() else {
            return;
        };
        root.0.bg_color = blend_opaque(u32::from_be_bytes(CLEAR_RGBA), root.0.bg_color, root.0.bg_color as u8);
        colors.find_ends(self.elements(), palette);
        for index in 0..self.elements.len() {
            self.translate_element(index, palette, colors);
        }
    }

    fn translate_element(&mut self, index: usize, palette: &Palette, colors: &mut AppColors) {
        let element = self.elements()[index];
        let node = colors.nodes[index];
        // A top layer lies over the page, whatever its anchor lies on.
        let mut under = if index == 0 || is_top_layer(element.layout_flags) {
            Node::default().surfaces
        } else {
            colors.nodes[element.parent_index as usize].surfaces
        };
        if lies_over_pictures(&element) && colors.follows_picture(index, element.parent_index) {
            let over_picture = Surface {
                keeps_colors: true,
                ..colors.surfaces[under[REST] as usize]
            };
            under = [colors.push_surface(over_picture); 3];
        }

        let fill_part = if node.keeps_fill {
            Part::Kept
        } else if node.holds_text {
            Part::Tile
        } else {
            Part::Fill
        };
        let at_rest = colors.translate_box(read_colors(&element), under[REST], fill_part);
        let mask = read_ext_mask(&self.ext_words, element.ext_index);
        let has_paint = (mask & (EXT_HOVER_PAINT | EXT_ACTIVE_PAINT)) != 0;
        colors.nodes[index].surfaces = [at_rest.surface; 3];
        let translated = &mut self.elements[index].0;
        [translated.bg_color, translated.border_color, translated.text_color] = at_rest.colors;
        if has_paint || at_rest.is_lost || under != [under[REST]; 3] {
            self.translate_states(index, &element, fill_part, under, at_rest, palette, colors);
        }
    }

    // Translates hover/active states and adds a 1 px border when a pointer control merges into its background.
    // @PERF Kept out of line because computing three boxes for unpainted elements doubles frame translation time.
    #[cold]
    #[inline(never)]
    fn translate_states(
        &mut self,
        index: usize,
        element: &UiElement,
        fill_part: Part,
        under: [u32; 3],
        at_rest: TranslatedBox,
        palette: &Palette,
        colors: &mut AppColors,
    ) {
        let rest_surface = colors.surfaces[at_rest.surface as usize];
        let states = self.read_states(element, read_colors);
        let mut boxes = [at_rest; 3];
        for state in [HOVER, ACTIVE] {
            if rest_surface.keeps_colors {
                boxes[state].colors = states[state];
                continue;
            }
            // Unpainted child text keeps its rest color, so a new fill keeps to the side that color was picked for.
            let holds_unpainted_text = fill_part == Part::Tile && element.text_len == 0;
            let part = if !holds_unpainted_text || states[state][0] == element.bg_color {
                fill_part
            } else if rest_surface.is_tile {
                Part::Kept
            } else {
                Part::Moved
            };
            boxes[state] = colors.translate_box(states[state], under[state], part);
        }

        let mask = read_ext_mask(&self.ext_words, element.ext_index);
        let has_lost_edge = at_rest.is_lost
            && element.border_width == 0
            && takes_pointer(element)
            && (element.layout_flags & SCROLL_BITS) == 0
            && (mask & EXT_BORDER_SIDES_MASK) == 0;
        if has_lost_edge {
            let borders = self.read_states(element, |painted| (painted.border_width, painted.border_color));
            for (translated, border) in boxes.iter_mut().zip(borders) {
                if border == borders[REST] {
                    translated.colors[1] = with_alpha(palette.border, element.bg_color as u8);
                }
            }
            let translated = &mut self.elements[index].0;
            translated.border_width = 1;
            translated.border_color = boxes[REST].colors[1];
        }
        if (mask & (EXT_HOVER_PAINT | EXT_ACTIVE_PAINT)) != 0 {
            self.translated_paints.push(TranslatedPaint {
                index: index as u32,
                hover: boxes[HOVER].colors,
                active: boxes[ACTIVE].colors,
            });
        }
        colors.nodes[index].surfaces = boxes.map(|translated| translated.surface);
    }

    // Reads `element` at rest, hovered, and pressed using author-written paint blocks.
    fn read_states<T>(&self, element: &UiElement, read: impl Fn(&UiElement) -> T) -> [T; 3] {
        let mask = read_ext_mask(&self.ext_words, element.ext_index);
        let mut painted = *element;
        let mut block_start = element.ext_index as usize;
        [
            (0, 0),
            (EXT_HOVER_PAINT, EXT_HOVER_FIELDS_SHIFT),
            (EXT_ACTIVE_PAINT, EXT_ACTIVE_FIELDS_SHIFT),
        ]
        .map(|(paint, fields_shift)| {
            if (mask & paint) != 0 {
                let block = &self.ext_words[block_start..];
                paint_fields(&mut painted, mask >> fields_shift, block, DEFAULT_SCALE_PERMILLE, None);
                block_start += EXT_PAINT_BLOCK_WORDS;
            }
            read(&painted)
        })
    }
}

impl AppColors {
    // Finds scale endpoints, marks nodes holding text and lists the pictures. `app_text` only upgrades to higher contrast so
    // transient muted frames keep the scale steady, and resets whenever the root page color changes.
    fn find_ends(&mut self, elements: &[UiElement], palette: &Palette) {
        self.nodes.clear();
        self.nodes.resize(elements.len(), Node::default());
        self.text_colors.clear();
        self.pictures.clear();
        self.new_colors = 0;
        for (index, element) in elements.iter().enumerate() {
            if is_pixels(element.layout_flags) {
                self.pictures.push(index as u32);
                continue;
            }
            if element.text_len == 0 || element.text_color as u8 == 0 {
                continue;
            }
            self.count_text(element);
            let mut at = index;
            while !mem::replace(&mut self.nodes[at].holds_text, true)
                && at != 0
                && (elements[at].bg_color & OPAQUE) != OPAQUE
                && !is_top_layer(elements[at].layout_flags)
            {
                at = elements[at].parent_index as usize;
            }
        }

        self.mark_pictures(elements);

        let app_page = elements[0].bg_color;
        if app_page != self.ends.app_page {
            self.app_text = None;
        }
        let measure = |rgba: u32| calculate_contrast(rgba, app_page);
        let page_luma = calculate_luma(to_rgb(app_page));
        self.text_colors.retain(|text| {
            let luma = calculate_luma(to_rgb(text.rgba));
            measure(text.rgba) >= MARK_CONTRAST && (luma - page_luma).abs() >= TEXT_END_LUMA
        });
        let all_bytes: u64 = self.text_colors.iter().map(|text| text.bytes).sum();
        self.app_text = (self.text_colors.iter())
            .filter(|text| text.bytes * TEXT_END_SHARE >= all_bytes)
            .map(|text| text.rgba)
            .chain(self.app_text)
            .max_by_key(|&rgba| measure(rgba));
        let [white, black] = [u32::MAX, OPAQUE];
        let ends = Ends {
            app_page,
            app_text: (self.app_text).unwrap_or(if measure(white) > measure(black) { white } else { black }),
            page: palette.bg,
            text: palette.text,
        };
        if ends != self.ends {
            self.ends = ends;
            self.table.clear();
            self.table.resize(1 << TABLE_SLOT_BITS, TableSlot::default());
        }
        // Surface 0 is the root page, matching `Node::default()`.
        self.surfaces.clear();
        self.push_surface(Surface {
            app: app_page,
            user: palette.bg,
            ..Surface::default()
        });
    }

    fn count_text(&mut self, element: &UiElement) {
        let (rgba, bytes) = (element.text_color, u64::from(element.text_len));
        if (rgba & OPAQUE) != OPAQUE {
            return;
        }
        if let Some(text) = self.text_colors.iter_mut().find(|text| text.rgba == rgba) {
            text.bytes += bytes;
        } else if self.text_colors.len() < MAX_TEXT_COLORS {
            self.text_colors.push(TextColor { rgba, bytes });
        }
    }

    // Marks the container of each picture, so later overlays stay raw, and the fills behind such overlays. A wrapper that
    // holds only the picture counts as the picture. A picture can have children, and a top layer belongs to no container.
    fn mark_pictures(&mut self, elements: &[UiElement]) {
        self.containers.clear();
        if self.pictures.is_empty() {
            return;
        }
        self.containers.resize(elements.len(), Container::default());
        for (index, element) in elements.iter().enumerate().skip(1) {
            if is_top_layer(element.layout_flags) {
                continue;
            }
            let container = &mut self.containers[element.parent_index as usize];
            container.children += 1;
            if is_overlay(element.layout_flags) && (element.bg_color & OPAQUE) != OPAQUE {
                container.last_overlay = index as u32;
            }
        }
        for &picture in &self.pictures {
            let mut child = picture;
            let container = loop {
                if child == 0 || is_top_layer(elements[child as usize].layout_flags) {
                    break None;
                }
                let parent = elements[child as usize].parent_index;
                let flags = elements[parent as usize].layout_flags;
                if self.containers[parent as usize].children != 1 || is_pixels(flags) || is_top_layer(flags) {
                    break Some(&mut self.containers[parent as usize]);
                }
                child = parent;
            };
            let Some(container) = container else {
                continue;
            };
            if container.first_picture == 0 {
                container.first_picture = child;
            }
            if container.last_overlay > child {
                let mut at = picture;
                while at != child {
                    self.nodes[at as usize].keeps_fill = true;
                    at = elements[at as usize].parent_index;
                }
                self.nodes[child as usize].keeps_fill = true;
            }
        }
    }

    fn follows_picture(&self, index: usize, parent_index: u32) -> bool {
        let container = self.containers.get(parent_index as usize);
        container.is_some_and(|container| (1..index as u32).contains(&container.first_picture))
    }

    // `fill_part` applies to opaque fills. A translucent fill is `Part::Fill` unless `fill_part` is `Kept` or `Moved`.
    fn translate_box(&mut self, [bg, border, text]: Colors, under: u32, fill_part: Part) -> TranslatedBox {
        let mut on = self.surfaces[under as usize];
        let is_opaque = (bg & OPAQUE) == OPAQUE;
        if on.keeps_colors && !is_opaque {
            return TranslatedBox {
                colors: [bg, border, text],
                surface: under,
                is_lost: false,
            };
        }
        let (mut fill, mut surface, mut is_lost) = (bg, under, false);
        if bg as u8 != 0 {
            let part = if is_opaque || matches!(fill_part, Part::Kept | Part::Moved) {
                fill_part
            } else {
                Part::Fill
            };
            let found = self.find_color(bg, on, part);
            fill = with_alpha(found.rgba, bg as u8);
            is_lost = found.is_lost;
            let is_on_tile = on.is_tile && !is_opaque;
            on = found.surface;
            on.is_tile |= is_on_tile;
            surface = self.push_surface(on);
        }
        let text_part = if on.is_tile { Part::TileText } else { Part::Text };
        let [border, text] = [(border, Part::Line), (text, text_part)].map(|(rgba, part)| match rgba as u8 {
            0 => rgba,
            alpha => with_alpha(self.find_color(rgba, on, part).rgba, alpha),
        });
        TranslatedBox {
            colors: [fill, border, text],
            surface,
            is_lost,
        }
    }

    // @PERF Most lookups hit the table. Outlining `Ends::translate` keeps this helper small enough to inline.
    #[inline]
    fn find_color(&mut self, rgba: u32, on: Surface, part: Part) -> Translated {
        let key = [rgba, on.app & !OPAQUE | part as u32, on.user];
        let mixed = (key[0] ^ key[1].rotate_left(11) ^ key[2].rotate_left(22)).wrapping_mul(0x9E37_79B1);
        let slot = (mixed >> (u32::BITS - TABLE_SLOT_BITS)) as usize;
        if self.table[slot].key == key {
            return self.table[slot].found;
        }
        if self.new_colors == MAX_NEW_COLORS {
            let part = if part == Part::Kept { part } else { Part::Moved };
            return self.ends.translate(rgba, on, part);
        }
        self.new_colors += 1;
        let found = self.ends.translate(rgba, on, part);
        self.table[slot] = TableSlot { key, found };
        found
    }

    fn push_surface(&mut self, surface: Surface) -> u32 {
        if self.surfaces.last() != Some(&surface) {
            self.surfaces.push(surface);
        }
        self.surfaces.len() as u32 - 1
    }
}

// App page-to-text scale and the user theme scale that replaces it.
#[derive(Clone, Copy, Default, PartialEq)]
struct Ends {
    app_page: u32,
    app_text: u32,
    page: u32,
    text: u32,
}

impl Ends {
    #[cold]
    #[inline(never)]
    fn translate(&self, written: u32, on: Surface, part: Part) -> Translated {
        let (rgba, alpha) = (written | OPAQUE, written as u8);
        let color = to_rgb(rgba);
        let [app_page, app_text, page, text] = [self.app_page, self.app_text, self.page, self.text].map(to_rgb);
        let [page_luma, text_luma] = [app_page, app_text].map(calculate_luma);
        let place = ((calculate_luma(color) - page_luma) / (text_luma - page_luma)).clamp(0.0, 1.0);
        let offset = find_offset(color, mix(app_page, app_text, place));
        let moved = to_rgba(add_offset(mix(page, text, place), offset));
        let translated = match part {
            Part::Kept => rgba,
            Part::Moved => moved,
            _ => self.keep_contrast(rgba, moved, offset, on, part),
        };
        let [app, user] = [(on.app, rgba), (on.user, translated)].map(|(base, tint)| blend_opaque(base, tint, alpha));
        Translated {
            rgba: translated,
            surface: Surface {
                app,
                user,
                is_tile: part == Part::Kept || part == Part::Tile && find_strength(offset, TILE_SPAN) > 0.0,
                keeps_colors: false,
            },
            is_lost: matches!(part, Part::Fill | Part::Tile)
                && app != on.app
                && calculate_contrast(user, on.user) < MERGED_CONTRAST,
        }
    }

    // Adjusts `moved` toward original `rgba` by hue strength while preserving contrast on `on.user`.
    fn keep_contrast(&self, rgba: u32, mut moved: u32, offset: Rgb, on: Surface, part: Part) -> u32 {
        let reads = |rgba: u32, least: u32| calculate_contrast(rgba, on.user) >= least;
        let had = calculate_contrast(rgba, on.app);
        let [text_contrast, page_contrast] = [self.text, self.page].map(|end| calculate_contrast(end, on.user));
        let far = if text_contrast >= page_contrast {
            self.text
        } else {
            self.page
        };
        if had >= MARK_CONTRAST && !reads(moved, MARK_CONTRAST) {
            moved = move_to_contrast(rgba, far, on.user, MARK_CONTRAST);
        }
        let strength = find_strength(offset, STRONG_SPAN);
        let keep = |least: u32| {
            if strength == 0.0 {
                return moved;
            }
            let kept = move_to_contrast(rgba, far, on.user, had.min(least));
            to_rgba(mix(to_rgb(moved), to_rgb(kept), strength))
        };
        let text_least = had.min(TEXT_CONTRAST);
        match part {
            Part::Kept | Part::Moved => moved,
            Part::Fill => keep(BAR_CONTRAST),
            Part::Line => keep(MARK_CONTRAST),
            Part::Text => move_to_contrast(keep(MARK_CONTRAST), far, on.user, text_least),
            Part::Tile => to_rgba(mix(to_rgb(moved), to_rgb(rgba), find_strength(offset, TILE_SPAN))),
            Part::TileText if reads(rgba, text_least) => rgba,
            Part::TileText => move_to_contrast(moved, far, on.user, text_least),
        }
    }
}

#[derive(Clone, Copy)]
struct TranslatedBox {
    colors: Colors,
    /// Surface index behind this element's content.
    surface: u32,
    is_lost: bool,
}

struct TextColor {
    rgba: u32,
    bytes: u64,
}

#[derive(Clone, Copy, Default)]
struct Node {
    /// Content surface indices for rest, hover, and active states in `AppColors::surfaces`.
    surfaces: [u32; 3],
    /// Whether this element's opaque fill holds visible text.
    holds_text: bool,
    /// Whether this picture (or its wrapper) keeps its author fill behind a following overlay.
    keeps_fill: bool,
}

#[derive(Clone, Copy, Default)]
struct Container {
    /// Children other than top layers.
    children: u32,
    /// First picture (or wrapper of one) and last non-opaque overlay among them, or 0 if none.
    first_picture: u32,
    last_overlay: u32,
}

// Effective background behind a color, both as emitted by the app and after translation.
#[derive(Clone, Copy, Default, PartialEq)]
struct Surface {
    app: u32,
    user: u32,
    /// Fill that keeps the color of the author, and with it the text on it as far as it reads.
    is_tile: bool,
    keeps_colors: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Part {
    Fill,
    Tile,
    Line,
    Text,
    TileText,
    /// Mapped onto the user scale without contrast walks.
    Moved,
    /// Kept exactly as emitted by the author.
    Kept,
}

#[derive(Clone, Copy, Default)]
struct Translated {
    rgba: u32,
    /// Resulting fill surface after alpha compositing against the surface behind it.
    surface: Surface,
    /// Whether a fill distinct from its background merged visually after translation.
    is_lost: bool,
}

// Alpha-0 colors skip table lookups, so empty zero keys never collide with real entries.
#[derive(Clone, Copy, Default)]
struct TableSlot {
    key: [u32; 3],
    found: Translated,
}

const fn lies_over_pictures(element: &UiElement) -> bool {
    is_overlay(element.layout_flags) && !is_top_layer(element.layout_flags)
}

const fn read_colors(element: &UiElement) -> Colors {
    [element.bg_color, element.border_color, element.text_color]
}

// How far the hue `offset` is past gray, from 0 to 1 over `span`
fn find_strength(offset: Rgb, span: f32) -> f32 {
    let range = offset.into_iter().fold(f32::MIN, f32::max) - offset.into_iter().fold(f32::MAX, f32::min);
    ((range - GRAY_RANGE) / span).clamp(0.0, 1.0)
}

// Projects `color` relative to neutral gray, stripping only the tint shared with `on_app`.
fn find_offset(color: Rgb, on_app: Rgb) -> Rgb {
    let [hue, tint] = [color, on_app].map(|rgb| rgb.map(|channel| channel - calculate_luma(rgb)));
    let dot = |first: Rgb, second: Rgb| -> f32 { first.into_iter().zip(second).map(|(a, b)| a * b).sum() };
    let size = dot(tint, tint);
    let share = if size > 0.0 {
        (dot(hue, tint) / size).clamp(0.0, 1.0)
    } else {
        0.0
    };
    array::from_fn(|channel| hue[channel] - share * tint[channel])
}

// Scales `offset` just enough so `base + offset` stays within 0..=255 on every channel.
fn add_offset(base: Rgb, offset: Rgb) -> Rgb {
    let room = base.into_iter().zip(offset).fold(1.0, |room: f32, (base, offset)| {
        let edge = if offset > 0.0 { 255.0 - base } else { base };
        if offset == 0.0 {
            room
        } else {
            room.min(edge / offset.abs())
        }
    });
    array::from_fn(|channel| base[channel] + offset[channel] * room)
}

fn calculate_luma([red, green, blue]: Rgb) -> f32 {
    (red * 54.0 + green * 183.0 + blue * 19.0) / 256.0
}

fn mix(from: Rgb, to: Rgb, place: f32) -> Rgb {
    array::from_fn(|channel| from[channel] + (to[channel] - from[channel]) * place)
}

fn to_rgb(rgba: u32) -> Rgb {
    let [red, green, blue, _] = rgba.to_be_bytes().map(f32::from);
    [red, green, blue]
}

fn to_rgba(rgb: Rgb) -> u32 {
    let [red, green, blue] = rgb.map(|channel| channel.round() as u8);
    u32::from_be_bytes([red, green, blue, u8::MAX])
}
