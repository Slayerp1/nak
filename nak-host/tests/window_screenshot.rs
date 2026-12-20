//! The whole window that `nak --screenshot --with-bars` draws under a theme, with the real binary of nak.
#![allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a panic of a helper of the test fails the test with its message"
)]

use std::fs;

use screenshot::{PUBLISHER_SEED, TestFolder, pack_guest};

#[allow(dead_code, reason = "each test file reads some of the fields of a page")]
mod screenshot;

const SIZE: &str = "1280x400";
const WIDTH: usize = 1280;
const HEIGHT: usize = 400;
const SCALE: &str = "1.5";
const SCALED_PIXELS: usize = 1920 * 600;
const COLUMN: usize = 1000;
const MIN_RUN: usize = 4;
const PAPER_BAR: [u8; 3] = [0xC0, 0xE0, 0xA0];
const PAPER_FIELD: [u8; 3] = [0xA0, 0xC0, 0xE0];
const PAPER_FILE: &str = "name=Paper\n\
    bg=#F8F8F4\n\
    card=#EEEEEA\n\
    surface=#E4E4E0\n\
    surface_hover=#DADAD6\n\
    surface_active=#D0D0CC\n\
    border=#B0B0AC\n\
    text=#202020\n\
    text_muted=#606060\n\
    primary=#2060C0\n\
    primary_hover=#3070D0\n\
    primary_active=#1850A8\n\
    on_primary=#FFFFFF\n\
    accent=#2060C0\n\
    accent_hover=#3070D0\n\
    success=#208040\n\
    warning=#C08020\n\
    danger=#C03030\n\
    bar=#C0E0A0\n\
    address_field=#A0C0E0\n";
const MIDNIGHT: &str = "00:00:00";
const PICTURE_SIDE: u32 = 64;
const PICTURE_RGB: [u8; 3] = [0xD0, 0x20, 0xC0];

// Catches bars in the colors of another theme, a theme file that the picture does not find, a picture of the page size
// that leaves the bars out or of a scale that it leaves out, an app that keeps the dark flag of the default theme under
// a light one, a page without bars in other colors than the page with bars, and an unknown theme that gives a picture
#[test]
fn a_screenshot_with_bars_draws_the_window_and_its_app_in_the_colors_of_the_theme() {
    let folder = TestFolder::create("window-screenshot");
    fs::write(folder.path.join("counter.nak"), pack_guest("counter", &PUBLISHER_SEED)).unwrap();
    let themes = folder.data_path().join("themes");
    fs::create_dir_all(&themes).unwrap();
    fs::write(themes.join("paper.theme"), PAPER_FILE).unwrap();
    let mut colors = Vec::new();
    for theme in ["slate", "paper"] {
        let draw = |more: &[&str]| {
            let args = [&["--size", SIZE, "--theme", theme][..], more].concat();
            folder.draw_with("counter.nak", &args)
        };
        let Some(window) = draw(&["--with-bars"]) else {
            return;
        };
        let pixels = window.unwrap().pixels;
        assert_eq!(pixels.len(), WIDTH * HEIGHT, "{theme}");
        let runs = collect_column_runs(&pixels);
        let [bar, field, page] = runs[..] else {
            panic!("{theme} {runs:?}");
        };
        assert!(bar != field && field != page, "{theme} {runs:?}");
        let page_only = draw(&[]).unwrap().unwrap().pixels;
        assert_eq!(page_only[(HEIGHT - 1) * WIDTH + COLUMN], page, "{theme}");
        colors.push([bar, field, page]);
    }
    let [[_, _, slate_page], [paper_bar, paper_field, paper_page]] = colors[..] else {
        panic!("{colors:?}");
    };
    assert_eq!([paper_bar, paper_field], [PAPER_BAR, PAPER_FIELD]);
    let brightness = |pixel: [u8; 3]| pixel.iter().map(|&channel| u32::from(channel)).sum::<u32>();
    assert!(brightness(slate_page) < brightness(paper_page), "{colors:?}");
    let scaled = folder.draw_with("counter.nak", &["--size", SIZE, "--scale", SCALE, "--with-bars"]);
    assert_eq!(scaled.unwrap().unwrap().pixels.len(), SCALED_PIXELS);
    let refused = folder.draw_with("counter.nak", &["--theme", "nope"]).unwrap();
    let errors = refused.err().unwrap();
    assert!(errors.contains("'nope'") && errors.contains("slate"), "{errors}");
}

// Catches a window picture whose apps read the clock of the computer, which changes the picture every second
#[test]
fn a_screenshot_with_bars_holds_the_wall_clock_of_the_apps_at_zero() {
    let folder = TestFolder::create("window-screenshot-clock");
    fs::write(folder.path.join("clock.nak"), pack_guest("clock", &PUBLISHER_SEED)).unwrap();
    let Some(page) = folder.draw_with("clock.nak", &["--size", SIZE, "--with-bars"]) else {
        return;
    };
    let text = page.unwrap().text;
    assert!(text.lines().any(|line| line == MIDNIGHT), "{text}");
}

// Catches a window picture written before the decode threads of the Shell answer, which leaves out the pictures of
// the page
#[test]
fn a_screenshot_with_bars_draws_the_pictures_of_its_page() {
    let folder = TestFolder::create("window-screenshot-picture");
    let side = PICTURE_SIDE as usize;
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, PICTURE_SIDE, PICTURE_SIDE);
    encoder.set_color(png::ColorType::Rgb);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&PICTURE_RGB.repeat(side * side)).unwrap();
    writer.finish().unwrap();
    fs::write(folder.path.join("picture.png"), png).unwrap();
    fs::write(folder.path.join("page.md"), "# Picture\n\n![a picture](picture.png)\n").unwrap();
    let Some(page) = folder.draw_with("./page.md", &["--size", SIZE, "--with-bars"]) else {
        return;
    };
    let pixels = page.unwrap().pixels;
    let drawn = pixels.iter().filter(|&&pixel| pixel == PICTURE_RGB).count();
    assert!(drawn > side * side / 2, "the picture holds {drawn} pixels");
}

// The colors down `COLUMN` from the top, each run of `MIN_RUN` rows or more once, so the edges of a rounded field and the
// lines between the bars drop out
fn collect_column_runs(pixels: &[[u8; 3]]) -> Vec<[u8; 3]> {
    let mut runs: Vec<([u8; 3], usize)> = Vec::new();
    for row in pixels.as_chunks::<WIDTH>().0 {
        match runs.last_mut() {
            Some((color, length)) if *color == row[COLUMN] => *length += 1,
            _ => runs.push((row[COLUMN], 1)),
        }
    }
    let mut colors: Vec<[u8; 3]> = Vec::new();
    for (color, _) in runs.into_iter().filter(|&(_, length)| length >= MIN_RUN) {
        if colors.last() != Some(&color) {
            colors.push(color);
        }
    }
    colors
}
