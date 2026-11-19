use std::env;
use std::fs;
use std::iter;
use std::path::{Path, PathBuf};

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
    FONT_SIZES, ICON_CHECK, ICON_CLOSE, ICON_COUNT, ICON_DEVTOOLS, ICON_LICENSES, ICON_MENU,
    ICON_MINUS, ICON_NEW_VIEW, ICON_PLUS, ICON_RELOAD, ICON_SETTINGS, ICON_SPLIT, ICON_WARNING,
    MAX_ATLAS_SIZE,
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
    (
        ICON_SETTINGS,
        "M10.3 5.1 L10.5 2.6 L13.5 2.6 L13.7 5.1 L15.7 5.9 L17.6 4.3 L19.7 6.4 L18.1 8.3 L18.9 10.3 L21.4 10.5 L21.4 13.5 L18.9 13.7 L18.1 15.7 L19.7 17.6 L17.6 19.7 L15.7 18.1 L13.7 18.9 L13.5 21.4 L10.5 21.4 L10.3 18.9 L8.3 18.1 L6.4 19.7 L4.3 17.6 L5.9 15.7 L5.1 13.7 L2.6 13.5 L2.6 10.5 L5.1 10.3 L5.9 8.3 L4.3 6.4 L6.4 4.3 L8.3 5.9 Z M15 12 A3 3 0 1 1 9 12 A3 3 0 1 1 15 12 Z",
    ),
    (
        ICON_LICENSES,
        "M5 3 H14 L19 8 V21 H5 Z M14 3 V8 H19 M9 12 H15 M9 17 H15",
    ),
    (ICON_MINUS, "M6 12 H18"),
    (ICON_PLUS, "M12 6 V18 M6 12 H18"),
    (ICON_CHECK, "M4 12 L9 17 L20 6"),
];
const ICON_VIEWBOX: f32 = 24.0;
const ICON_STROKE_WIDTH: f32 = 2.0;
const ICON_ASCENT_EM: f32 = 7.0 / 8.0;
const PHASE_COUNT: u8 = 4;
const PHASE_STEP_PX: f32 = 0.25;
const UNITS_PER_PX_26_6: i32 = 64;
const ATLAS_WORD_BYTES: usize = 4;
const ICON_FILE_PATHS: [&str; 2] = ["assets/nak.ico", "assets/nak-file.ico"];
const ICO_HEADER_BYTES: usize = 6;
const ICO_ENTRY_BYTES: usize = 16;
const GROUP_ENTRY_SHARED_BYTES: usize = 12;
const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RESOURCE_HEADER_BYTES: u32 = 32;
const RESOURCE_ORDINAL_MARK: u16 = 0xFFFF;
const RESOURCE_HEADER_TAIL_BYTES: usize = 16;
const RESOURCE_ALIGN_BYTES: usize = 4;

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
    // link.exe and lld-link take a .res file as a linker input, and GNU ld needs it compiled to COFF first
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        write_icon_resources(&out);
    }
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

// Explorer numbers the icon groups of an exe in resource id order, so nak.ico is index 0 and nak-file.ico index 1
fn write_icon_resources(out: &Path) {
    let mut resources = Vec::new();
    append_resource(&mut resources, 0, 0, &[]);
    let mut next_icon_id = 1u16;
    for (group_id, path) in (1u16..).zip(ICON_FILE_PATHS) {
        println!("cargo:rerun-if-changed={path}");
        let ico = fs::read(path).expect("read the icon file");
        let image_count = usize::from(u16::from_le_bytes([ico[4], ico[5]]));
        let mut group = ico[..ICO_HEADER_BYTES].to_vec();
        let (entries, _) = ico[ICO_HEADER_BYTES..].as_chunks::<ICO_ENTRY_BYTES>();
        for entry in &entries[..image_count] {
            let size = u32::from_le_bytes(entry[8..12].try_into().unwrap()) as usize;
            let offset = u32::from_le_bytes(entry[12..16].try_into().unwrap()) as usize;
            append_resource(
                &mut resources,
                RT_ICON,
                next_icon_id,
                &ico[offset..offset + size],
            );
            group.extend_from_slice(&entry[..GROUP_ENTRY_SHARED_BYTES]);
            group.extend_from_slice(&next_icon_id.to_le_bytes());
            next_icon_id += 1;
        }
        append_resource(&mut resources, RT_GROUP_ICON, group_id, &group);
    }
    let path = out.join("nak.res");
    fs::write(&path, resources).expect("write nak.res");
    println!("cargo:rustc-link-arg-bins={}", path.display());
}

fn append_resource(resources: &mut Vec<u8>, kind: u16, id: u16, data: &[u8]) {
    resources.extend_from_slice(&(data.len() as u32).to_le_bytes());
    resources.extend_from_slice(&RESOURCE_HEADER_BYTES.to_le_bytes());
    for ordinal in [kind, id] {
        resources.extend_from_slice(&RESOURCE_ORDINAL_MARK.to_le_bytes());
        resources.extend_from_slice(&ordinal.to_le_bytes());
    }
    resources.extend_from_slice(&[0; RESOURCE_HEADER_TAIL_BYTES]);
    resources.extend_from_slice(data);
    resources.resize(resources.len().next_multiple_of(RESOURCE_ALIGN_BYTES), 0);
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
