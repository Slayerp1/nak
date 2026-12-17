#![no_std]
#![no_main]

use nak_sdk::{Frame, Style, Tone, Ui, id, nak_main};

const LINK: u64 = id("link");
const PLAIN_LINK: u64 = id("plain_link");
const CODE_BOX: u64 = id("code_box");
const TITLE: u64 = id("title");
const PICTURE: u64 = id("picture");
const TOOLS: u64 = id("tools");
const TABLE: u64 = id("table");
const TABLE_BOX: u64 = id("table_box");
const TABLE_TITLE: u64 = id("table_title");
const PAGE_W: u16 = 400;
const BODY_PX: u16 = 16;
const CODE_PX: u16 = 14;
const ICON_W: u16 = 30;
const ICON_H: u16 = 20;
static ICON: [[u8; 4]; ICON_W as usize * ICON_H as usize] =
    [[0xFA, 0xB3, 0x87, 0xFF]; ICON_W as usize * ICON_H as usize];
const BODY: Style = Style::new().font_size(BODY_PX);
const HEADING: Style = Style::new().font_size(26).bold();
const PARAGRAPH: Style = BODY.expand_w().gap(4);
const CODE: Style = Style::new().font_size(CODE_PX).mono().pad_xy(5, 2).radius(5);
const CODE_BG: u32 = 0x4557_5AFF;
const LINK_CODE_BG: u32 = 0x2A4E_6EFF;
const TABLE_ROWS: [[&str; 2]; 3] = [
    ["File", "Size"],
    ["nak.exe", "9 MB"],
    ["The notes of every meeting.md", "2 KB"],
];

fn render(_frame: &Frame, ui: &mut Ui) {
    let theme = ui.theme;
    let code = CODE.bg(CODE_BG);
    ui.container(ui.style_page().pad(24), |ui| {
        ui.container(Style::new().w(PAGE_W).gap(14), |ui| {
            ui.paragraph(HEADING.heading(1).dir_auto().expand_w().id(TITLE), |ui| {
                ui.span(HEADING, "The ");
                ui.span(HEADING.mono().pad_xy(6, 2).radius(6).bg(CODE_BG), "nak-pack");
                ui.span(HEADING, " command");
            });
            ui.span(
                PARAGRAPH,
                "A plain paragraph is one element. Its text wraps at spaces, and every line matches its font height.",
            );
            ui.paragraph(PARAGRAPH, |ui| {
                ui.span(BODY, "The second paragraph mixes ");
                ui.span(BODY.bold(), "bold words");
                ui.span(BODY, ", ");
                ui.span(BODY.italic(), "italic words");
                ui.span(BODY, " and ");
                let link = ui.style_link(LINK);
                let link = ui.style_link_to(LINK, link, "/guide");
                ui.paragraph(link, |ui| {
                    let text = BODY.underline().text_color(theme.primary);
                    ui.span(text, "a link with ");
                    ui.span(text.bold(), "bold");
                    ui.span(text, " and ");
                    ui.span(
                        CODE.bg(LINK_CODE_BG).text_color(theme.primary),
                        "code spanning several words",
                    );
                    ui.span(text, " that wraps across two lines");
                });
                ui.span(BODY, ". It continues with ");
                ui.span(code, "let x = 1;");
                ui.span(BODY, ", followed by a comma.");
            });
            let icon = ui.style_alt(Style::new().id(PICTURE), "An orange rectangle");
            ui.paragraph(PARAGRAPH, |ui| {
                ui.span(BODY, "An inline picture ");
                ui.pixels(icon, &ICON, ICON_W, ICON_H);
                ui.span(BODY, " sits on the baseline beside ");
                ui.badge("a badge", Tone::Success);
                ui.span(BODY, ".");
            });
            ui.paragraph(PARAGRAPH.center_main(), |ui| {
                ui.span(BODY, "Every line here is centered, including the ");
                ui.span(code, "code");
                ui.span(BODY, " inside it.\nA manual line break starts here.");
            });
            ui.paragraph(PARAGRAPH.end_main(), |ui| {
                ui.span(BODY, "This paragraph aligns to the right, with ");
                ui.link(PLAIN_LINK, "a short link");
                ui.span(BODY, " and enough words for a second line.");
            });
            let code_box = Style::new().expand_w().scroll_x().id(CODE_BOX);
            ui.container(code_box.pad(12).radius(6).bg(CODE_BG), |ui| {
                let line = Style::new().font_size(CODE_PX).mono();
                ui.paragraph(line.gap(4), |ui| {
                    ui.span(line.bold(), "fn ");
                    ui.span(line, "render(_frame: &Frame, ui: &mut Ui) {\n");
                    ui.span(line, "    ui.text(Style::new().font_size(20), ");
                    ui.span(line.text_color(theme.primary), "\"a line wider than its box\"");
                    ui.span(line, ");\n}");
                });
            });
            let tools = Style::new().expand_w().h(40).center_cross().align_right();
            ui.row(tools.id(TOOLS), |ui| ui.badge("on the right", Tone::Success));
        });
        ui.heading(PARAGRAPH.bold().id(TABLE_TITLE), 2, "A table as wide as the window");
        ui.container(Style::new().expand_w().scroll_x().id(TABLE_BOX), |ui| {
            ui.table(Style::new().expand_w().id(TABLE), |ui| {
                let row = Style::new().border_bottom(theme.border, 1);
                let cell = BODY.pad_xy(13, 6).wrap().dir_auto();
                let write_cells = |ui: &mut Ui, [name, size]: [&str; 2]| {
                    ui.text(cell.expand_w().align_left(), name);
                    ui.text(cell.align_right(), size);
                };
                let [head, files @ ..] = TABLE_ROWS;
                ui.header_row(row, |ui| write_cells(ui, head));
                for file in files {
                    ui.row(row, |ui| write_cells(ui, file));
                }
            });
        });
    });
}

nak_main!(render, title = "Paragraph");
