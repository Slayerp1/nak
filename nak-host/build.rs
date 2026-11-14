use std::env;
use std::fs;
use std::iter;
use std::path::PathBuf;

use skrifa::instance::{LocationRef, Size};
use skrifa::metrics::GlyphMetrics;
use skrifa::outline::{
    DrawSettings, Engine, HintingInstance, HintingOptions, OutlinePen, SmoothMode, Target,
};
use skrifa::{FontRef, GlyphId, MetadataProvider, OutlineGlyphCollection};
use zeno::{
    Command, Format, Mask, Origin, PathBuilder, PathData, Placement, Stroke, Transform, Vector,
};

use nak_abi::{
    FONT_SIZES, ICON_CLOSE, ICON_COUNT, ICON_DEVTOOLS, ICON_MENU, ICON_NEW_VIEW, ICON_RELOAD,
    ICON_SPLIT, ICON_WARNING, MAX_ATLAS_SIZE,
};

const FONT_PATH: &str = "fonts/Inter-Regular.ttf";
const HINTING_OPTIONS: HintingOptions = HintingOptions {
    engine: Engine::Auto(None),
    target: Target::Smooth {
        mode: SmoothMode::Normal,
        symmetric_rendering: false,
        preserve_linear_metrics: true,
    },
};
const ASCII_FIRST: u32 = 0x20;
const ASCII_LAST: u32 = 0x7E;
const GREEK_FIRST: u32 = 0x370;
const GREEK_LAST: u32 = 0x3FF;
const ICONS: [(char, &str); ICON_COUNT as usize] = [
    (ICON_CLOSE, "M6 6 L18 18 M18 6 L6 18"),
    (ICON_MENU, "M4 7 H20 M4 12 H20 M4 17 H20"),
    (ICON_RELOAD, "M20 12 A8 8 0 1 1 17.7 6.3 L20 9 M20 4 V9 H15"),
    (ICON_SPLIT, "M12 4 V20 M4 4 H20 V20 H4 Z"),
    (
        ICON_DEVTOOLS,
        "M8 9 L4 12 L8 15 M16 9 L20 12 L16 15 M13 6 L11 18",
    ),
    (ICON_WARNING, "M12 4 L22 20 H2 Z M12 10 V14 M12 16 V18"),
    (ICON_NEW_VIEW, "M4 4 H20 V20 H4 Z M12 8 V16 M8 12 H16"),
];
const ICON_VIEWBOX: f32 = 24.0;
const ICON_STROKE_WIDTH: f32 = 2.0;
const ICON_ASCENT_EM: f32 = 7.0 / 8.0;
const PHASE_COUNT: u8 = 4;
const PHASE_STEP_PX: f32 = 0.25;
const UNITS_PER_PX_26_6: i32 = 64;
const ATLAS_WORD_BYTES: usize = 4;

fn main() {
    println!("cargo:rerun-if-changed={FONT_PATH}");
    let ttf = fs::read(FONT_PATH).expect("read the Inter font");
    let font = FontRef::new(&ttf).expect("parse the Inter font");
    let charmap = font.charmap();
    let outlines = font.outline_glyphs();
    let mut pixels = Vec::new();
    let mut glyph_table = Vec::new();
    let mut line_metrics = Vec::new();
    for (index, (codepoint, _)) in ICONS.into_iter().enumerate() {
        assert_eq!(
            codepoint as u32,
            ICON_CLOSE as u32 + index as u32,
            "ICONS lists the icon codepoints in slot order from ICON_CLOSE"
        );
    }
    for px in FONT_SIZES {
        let size = Size::new(f32::from(px));
        let metrics = font.metrics(size, LocationRef::default());
        line_metrics.push([
            metrics.ascent.round() as i32,
            (metrics.ascent - metrics.descent + metrics.leading).round() as i32,
        ]);
        let advances = font.glyph_metrics(size, LocationRef::default());
        let hinting =
            HintingInstance::new(&outlines, size, LocationRef::default(), HINTING_OPTIONS)
                .expect("create the autohinter instance");
        let notdef_start = glyph_table.len();
        let charset_glyph_ids = (ASCII_FIRST..=ASCII_LAST)
            .chain(GREEK_FIRST..=GREEK_LAST)
            .map(|codepoint| charmap.map(codepoint));
        for glyph_id in iter::once(Some(GlyphId::NOTDEF)).chain(charset_glyph_ids) {
            match glyph_id {
                Some(glyph_id) => bake_glyph(
                    &outlines,
                    &hinting,
                    &advances,
                    glyph_id,
                    &mut pixels,
                    &mut glyph_table,
                ),
                None => glyph_table
                    .extend_from_within(notdef_start..notdef_start + usize::from(PHASE_COUNT)),
            }
        }
        for (_, path) in ICONS {
            bake_icon(path, px, &mut pixels, &mut glyph_table);
        }
    }
    pixels.resize(pixels.len().next_multiple_of(ATLAS_WORD_BYTES), 0);
    assert!(
        pixels.len() <= MAX_ATLAS_SIZE as usize,
        "the baked atlas fits in MAX_ATLAS_SIZE"
    );
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("cargo sets OUT_DIR for build scripts"));
    fs::write(out.join("atlas.bin"), &pixels).expect("write atlas.bin");
    fs::write(
        out.join("atlas_table.rs"),
        build_table_source(&glyph_table, &line_metrics),
    )
    .expect("write atlas_table.rs");
}

#[derive(Clone, Copy)]
struct GlyphRow {
    advance_26_6: i32,
    placement: Placement,
    atlas_offset: usize,
}

fn bake_glyph(
    outlines: &OutlineGlyphCollection,
    hinting: &HintingInstance,
    advances: &GlyphMetrics,
    glyph_id: GlyphId,
    pixels: &mut Vec<u8>,
    glyph_table: &mut Vec<GlyphRow>,
) {
    let outline = outlines
        .get(glyph_id)
        .expect("every baked glyph has an outline");
    let mut path = ScreenOutline(Vec::new());
    outline
        .draw(DrawSettings::hinted(hinting, false), &mut path)
        .expect("the autohinter draws every baked glyph");
    let advance_px = advances
        .advance_width(glyph_id)
        .expect("every baked glyph has an advance");
    let advance_26_6 = (advance_px * UNITS_PER_PX_26_6 as f32).round() as i32;
    bake_phases(&mut Mask::new(&path.0), advance_26_6, pixels, glyph_table);
}

fn bake_icon(path: &str, px: u16, pixels: &mut Vec<u8>, glyph_table: &mut Vec<GlyphRow>) {
    let em = f32::from(px);
    let scale = em / ICON_VIEWBOX;
    let mut mask = Mask::new(path);
    mask.style(Stroke::new(ICON_STROKE_WIDTH)).transform(Some(
        Transform::scale(scale, scale).then_translate(0.0, -em * ICON_ASCENT_EM),
    ));
    bake_phases(
        &mut mask,
        i32::from(px) * UNITS_PER_PX_26_6,
        pixels,
        glyph_table,
    );
}

fn bake_phases<D: PathData>(
    mask: &mut Mask<'_, '_, D>,
    advance_26_6: i32,
    pixels: &mut Vec<u8>,
    glyph_table: &mut Vec<GlyphRow>,
) {
    mask.format(Format::Alpha).origin(Origin::TopLeft);
    for phase in 0..PHASE_COUNT {
        let phase_offset = Vector::new(f32::from(phase) * PHASE_STEP_PX, 0.0);
        let (bytes, placement) = mask
            .offset(phase_offset)
            .render_offset(phase_offset)
            .render();
        glyph_table.push(append_bitmap(&bytes, placement, advance_26_6, pixels));
    }
}

fn append_bitmap(
    bytes: &[u8],
    placement: Placement,
    advance_26_6: i32,
    pixels: &mut Vec<u8>,
) -> GlyphRow {
    let width = placement.width as usize;
    let mut ink_bounds: Option<[usize; 4]> = None;
    let inked = (0..bytes.len()).filter(|&index| bytes[index] != 0);
    for index in inked {
        let (x, y) = (index % width, index / width);
        let [min_x, min_y, max_x, max_y] = ink_bounds.unwrap_or([x, y, x, y]);
        ink_bounds = Some([min_x.min(x), min_y.min(y), max_x.max(x), max_y.max(y)]);
    }
    let atlas_offset = pixels.len();
    let Some([min_x, min_y, max_x, max_y]) = ink_bounds else {
        return GlyphRow {
            advance_26_6,
            placement: Placement::default(),
            atlas_offset,
        };
    };
    for y in min_y..=max_y {
        pixels.extend_from_slice(&bytes[y * width + min_x..=y * width + max_x]);
    }
    GlyphRow {
        advance_26_6,
        placement: Placement {
            left: placement.left + min_x as i32,
            top: placement.top + min_y as i32,
            width: (max_x - min_x + 1) as u32,
            height: (max_y - min_y + 1) as u32,
        },
        atlas_offset,
    }
}

fn build_table_source(glyph_table: &[GlyphRow], line_metrics: &[[i32; 2]]) -> String {
    let glyph_rows: String = glyph_table
        .iter()
        .map(|row| {
            format!(
                "    GlyphMetrics {{ advance_26_6: {}, bearing_x: {}, bearing_y: {}, width: {}, height: {}, atlas_offset: {} }},\n",
                row.advance_26_6,
                row.placement.left,
                -row.placement.top,
                row.placement.width,
                row.placement.height,
                row.atlas_offset,
            )
        })
        .collect();
    format!(
        "pub(crate) static GLYPHS: [GlyphMetrics; {}] = [\n\
         {glyph_rows}];\n\
         pub(crate) static LINE_METRICS: [[i32; 2]; {}] = {line_metrics:?};\n\
         pub static PIXELS: &[u8] = include_bytes!(concat!(env!(\"OUT_DIR\"), \"/atlas.bin\"));\n",
        glyph_table.len(),
        line_metrics.len(),
    )
}

struct ScreenOutline(Vec<Command>);

impl OutlinePen for ScreenOutline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to([x, -y]);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to([x, -y]);
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.0.quad_to([cx0, -cy0], [x, -y]);
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.0.curve_to([cx0, -cy0], [cx1, -cy1], [x, -y]);
    }

    fn close(&mut self) {
        self.0.close();
    }
}
