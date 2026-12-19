#![no_std]
#![no_main]

#[path = "../../shared/proto.rs"]
#[allow(dead_code)]
mod proto;

use nak_sdk::net::{Action, Query};
use nak_sdk::{BUTTON_HEIGHT, Frame, Palette, Style, TextBuffer, Ui, Variant, hex, icon, id, item_id, nak_main};

use crate::proto::{
    BEST_ROUTES, Board, FINISH_PATH, ID_BYTES, MAX_CELLS, NAME_MAX_BYTES, NAME_PATH, NEW_PATH, SIZES, Size, decode_id,
    encode_new_game, validate_name,
};

const CELL_ID_NAME: &str = "cell";
const SIZE_ID_NAME: &str = "size";
const NEW_BUTTON: u64 = id("new");
const NAME_FIELD: u64 = id("name");
const SAVE_BUTTON: u64 = id("save");
const GAME_AREA: u64 = id("game");
const RESULT_MODAL: u64 = id("result");
const REPLAY_BUTTON: u64 = id("replay");
const CLOSE_BUTTON: u64 = id("close");
const MODAL_W_PX: u16 = 400;
const TITLE_PX: u16 = 24;
const SIZE_LABELS: [&str; 3] = ["9 x 9", "16 x 16", "24 x 20"];
const SIDEBAR_PX: u16 = 240;
const BEST_TIME_PX: u16 = 80;
const TILE_PX: [u16; 2] = [24, 80];
const PAD_PX: u16 = 32;
const RESERVED_H_PX: u16 = 140;
const TILE_GAP_PX: u16 = 2;
const DRAWN_AT_PX: u16 = 30;
const COUNT_BOX_PX: u16 = 40;
const FONT_PX: u16 = 16;
const MAX_SHOWN_SECONDS: u64 = 999;
const US_PER_SECOND: u64 = 1_000_000;
const NAME_BYTES: usize = ID_BYTES + NAME_MAX_BYTES;
const PAGE: u32 = hex("#FFF6EE");
const TILE: u32 = hex("#F6C9D4");
const TILE_BAND: u32 = hex("#EAA9BA");
const OPEN: u32 = hex("#FFFFFF");
const GRID_LINE: u32 = hex("#F3E3D8");
const NUMBER_COLORS: [u32; 8] = [
    hex("#5B8DEF"),
    hex("#3FAE8C"),
    hex("#E2725B"),
    hex("#8E6CC9"),
    hex("#C2577A"),
    hex("#3BA3B5"),
    hex("#7A6F8F"),
    hex("#A68A9A"),
];
const FLAG_CLOTH: u32 = hex("#2FA59A");
const FLAG_POLE: u32 = hex("#7A5C6E");
const MINE: u32 = hex("#8B5CF6");
const LOST_CELL: u32 = hex("#EBDDFD");
const BAR: u32 = hex("#FCE3EA");
const BAR_TEXT: u32 = hex("#7A3A52");
const PALETTE: Palette = Palette {
    bg: PAGE,
    card: BAR,
    surface: OPEN,
    surface_hover: hex("#FBDCE4"),
    surface_active: TILE_BAND,
    border: TILE_BAND,
    text: BAR_TEXT,
    text_muted: hex("#A57A8A"),
    primary: hex("#C2577A"),
    primary_hover: hex("#D06C8D"),
    primary_active: hex("#A9466A"),
    accent: hex("#C2577A"),
    accent_hover: hex("#D06C8D"),
    on_primary: OPEN,
    success: FLAG_CLOTH,
    warning: hex("#E2A03F"),
    danger: hex("#E2725B"),
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Ready,
    Starting,
    Playing,
    Lost,
    Won,
    Saving,
    Done,
}

#[rustfmt::skip]
struct App {
    size         : usize,
    board        : Board,
    flags        : [bool; MAX_CELLS],
    phase        : Phase,
    game_id      : u64,
    first_cell   : usize,
    started_us   : u64,
    ended_us     : u64,
    lost_cell    : usize,
    message      : &'static str,
    time_ms      : Option<u32>,
    enters       : bool,
    sends_new    : bool,
    sends_finish : bool,
    sends_name   : bool,
    name         : TextBuffer<NAME_MAX_BYTES>,
    new_game     : Action,
    finish       : Action,
    naming       : Action,
    best         : Query,
}

fn render(frame: &Frame, ui: &mut Ui, app: &mut App) {
    ui.palette = &PALETTE;
    let now = frame.timestamp_us();
    take_new_game(app, now);
    take_finish(app, ui);
    if let Some(result) = app.naming.take_completed()
        && app.phase == Phase::Saving
    {
        app.phase = Phase::Done;
        app.message = if result.is_ok() {
            "Saved"
        } else {
            "The server did not save the name"
        };
        app.best.invalidate();
    }
    let clicked = frame.clicked_id();
    let waits_for_time = app.phase == Phase::Won && app.time_ms.is_none();
    if (frame.is_dismissed(RESULT_MODAL) && !asks_name(app) && !waits_for_time) || clicked == CLOSE_BUTTON {
        app.message = "";
    }
    if clicked == NEW_BUTTON || clicked == REPLAY_BUTTON {
        start_over(app, app.size);
    }
    if let Some(size) = (0..SIZES.len()).find(|&size| clicked == item_id(SIZE_ID_NAME, size as u32)) {
        start_over(app, size);
    }
    if let Some(cell) = find_cell(app, frame.right_clicked_id()) {
        let can_flag =
            matches!(app.phase, Phase::Ready | Phase::Starting | Phase::Playing) && !app.board.revealed[cell];
        app.flags[cell] ^= can_flag;
    }
    if let Some(cell) = find_cell(app, clicked) {
        press(app, cell, now);
    }
    if clicked == SAVE_BUTTON || frame.submitted_id() == NAME_FIELD {
        save(app);
    }
    send_pending(app, ui);
    app.best.fetch(ui, BEST_ROUTES[app.size]);
    write_page(ui, app, now);
    if app.phase == Phase::Playing {
        let elapsed = (now - app.started_us) / US_PER_SECOND;
        ui.request_redraw_at(app.started_us + (elapsed + 1) * US_PER_SECOND);
    }
}

fn take_new_game(app: &mut App, now: u64) {
    let Some(result) = app.new_game.take_completed() else {
        return;
    };
    let reply = result
        .ok()
        .map(|payload| payload.bytes())
        .filter(|_| app.phase == Phase::Starting);
    let Some((id, mines)) = reply.and_then(|bytes| Some((decode_id(bytes)?, bytes.get(ID_BYTES..)?))) else {
        if app.phase == Phase::Starting {
            app.phase = Phase::Ready;
            app.message = "The server did not start a game";
        }
        return;
    };
    app.game_id = id;
    for pair in mines.as_chunks::<2>().0 {
        app.board.mines[usize::from(u16::from_le_bytes(*pair))] = true;
    }
    app.phase = Phase::Playing;
    app.started_us = now;
    reveal(app, app.first_cell, now);
}

fn take_finish(app: &mut App, ui: &mut Ui) {
    let Some(result) = app.finish.take_completed() else {
        return;
    };
    if !matches!(app.phase, Phase::Won | Phase::Saving) {
        return;
    }
    let reply = result.ok().and_then(|payload| match *payload.bytes() {
        [a, b, c, d, enters] => Some((u32::from_le_bytes([a, b, c, d]), enters == 1)),
        _ => None,
    });
    let Some((time_ms, enters)) = reply else {
        app.phase = Phase::Done;
        app.message = "The server refused the time";
        return;
    };
    app.time_ms = Some(time_ms);
    app.enters = enters;
    if enters {
        ui.request_focus(NAME_FIELD);
    }
}

fn press(app: &mut App, cell: usize, now: u64) {
    if app.flags[cell] {
        return;
    }
    match app.phase {
        Phase::Ready => {
            app.phase = Phase::Starting;
            app.first_cell = cell;
            app.message = "";
            app.sends_new = true;
        }
        Phase::Playing if !app.board.revealed[cell] => reveal(app, cell, now),
        Phase::Playing => {
            let (neighbours, count) = app.board.size.collect_neighbours(cell);
            let flagged = neighbours[..count].iter().filter(|&&next| app.flags[next]).count();
            if flagged == app.board.count_mines_around(cell) {
                for &next in &neighbours[..count] {
                    if app.phase == Phase::Playing && !app.flags[next] && !app.board.revealed[next] {
                        reveal(app, next, now);
                    }
                }
            }
        }
        _ => {}
    }
}

fn reveal(app: &mut App, cell: usize, now: u64) {
    if app.board.mines[cell] {
        app.phase = Phase::Lost;
        app.lost_cell = cell;
        app.ended_us = now;
        app.message = "You hit a mine";
        return;
    }
    let App { board, flags, .. } = app;
    board.reveal(cell, &mut |revealed| flags[revealed] = false);
    if app.board.is_won() {
        app.phase = Phase::Won;
        app.ended_us = now;
        app.message = "You won";
        app.sends_finish = true;
    }
}

fn save(app: &mut App) {
    if app.phase != Phase::Won || !app.enters {
        return;
    }
    if validate_name(app.name.as_str()).is_none() {
        app.message = "A name takes 1 to 16 characters";
        return;
    }
    app.phase = Phase::Saving;
    app.message = "You won";
    app.sends_name = true;
}

// An action still in flight defers a send, so a send waits in the App until a frame takes it
fn send_pending(app: &mut App, ui: &mut Ui) {
    if app.sends_new {
        let body = encode_new_game(app.size as u8, app.first_cell as u16);
        app.sends_new = !app.new_game.send(ui, NEW_PATH, &body);
    }
    if app.sends_finish {
        app.sends_finish = !app.finish.send(ui, FINISH_PATH, &app.game_id.to_le_bytes());
    }
    if app.sends_name {
        let name = validate_name(app.name.as_str()).unwrap_or_default();
        let mut body = [0u8; NAME_BYTES];
        body[..ID_BYTES].copy_from_slice(&app.game_id.to_le_bytes());
        body[ID_BYTES..ID_BYTES + name.len()].copy_from_slice(name.as_bytes());
        app.sends_name = !app.naming.send(ui, NAME_PATH, &body[..ID_BYTES + name.len()]);
    }
    if app.sends_new || app.sends_finish || app.sends_name {
        ui.request_redraw();
    }
}

fn start_over(app: &mut App, size: usize) {
    app.size = size;
    app.board = Board::new(SIZES[size]);
    app.flags = [false; MAX_CELLS];
    app.time_ms = None;
    app.enters = false;
    app.sends_new = false;
    app.sends_finish = false;
    app.sends_name = false;
    app.phase = Phase::Ready;
    app.message = "";
}

// A time in the best times waits for a name, and its modal closes on Save, Replay or its close button
fn asks_name(app: &App) -> bool {
    matches!(app.phase, Phase::Won | Phase::Saving) && app.enters
}

fn find_cell(app: &App, clicked: u64) -> Option<usize> {
    (clicked != 0)
        .then(|| (0..app.board.size.cell_count()).find(|&cell| clicked == item_id(CELL_ID_NAME, cell as u32)))
        .flatten()
}

fn write_page(ui: &mut Ui, app: &mut App, now: u64) {
    let tile = find_tile_px(ui, SIZES[app.size]);
    let page = Style::new().bg(PAGE).row();
    let game = (Style::new()
        .id(GAME_AREA)
        .expand_w()
        .expand_h()
        .scroll_y()
        .scroll_x()
        .center_main())
    .center_cross()
    .pad(PAD_PX)
    .gap(16);
    ui.container(page, |ui| {
        write_sidebar(ui, app);
        ui.container(game, |ui| {
            write_bar(ui, app, now);
            write_board(ui, app, tile);
        });
        if !app.message.is_empty() {
            write_result(ui, app);
        }
    });
}

fn write_result(ui: &mut Ui, app: &mut App) {
    let asks_name = asks_name(app);
    let shows_time = matches!(app.phase, Phase::Lost | Phase::Won | Phase::Saving | Phase::Done);
    let client_ms = (app.ended_us - app.started_us) / (US_PER_SECOND / 1000);
    let tenths = app.time_ms.map_or(client_ms, u64::from) / 100;
    ui.modal(RESULT_MODAL, MODAL_W_PX, |ui| {
        let content = Style::new().expand_w().pad(12).gap(16).center_cross();
        ui.container(content, |ui| {
            let title = bar_text().bold().font_size(TITLE_PX).wrap().align_center();
            if asks_name {
                ui.row(Style::new().expand_w().center_cross(), |ui| {
                    ui.element(Style::new().w(BUTTON_HEIGHT));
                    ui.text(title.expand_w(), app.message);
                    ui.icon_button(CLOSE_BUTTON, icon::CLOSE, Variant::Ghost);
                });
            } else {
                ui.text(title, app.message);
            }
            if shows_time {
                let line = format_args!("{}.{} s on {}", tenths / 10, tenths % 10, SIZE_LABELS[app.size]);
                ui.text(bar_text(), line);
            }
            if asks_name {
                ui.row(Style::new().expand_w().gap(8).center_cross(), |ui| {
                    let field = ui.style_text_field(NAME_FIELD).font_size(FONT_PX);
                    let _ = ui.text_input(field, &mut app.name, "Your name for the best times");
                    let save = ui.style_button(SAVE_BUTTON, Variant::Primary).font_size(FONT_PX);
                    ui.text(save, "Save");
                });
            }
            let variant = if asks_name {
                Variant::Secondary
            } else {
                Variant::Primary
            };
            let replay = ui.style_button(REPLAY_BUTTON, variant).font_size(FONT_PX).expand_w();
            ui.text(replay, "Replay");
        });
    });
}

fn write_bar(ui: &mut Ui, app: &App, now: u64) {
    let bar = Style::new()
        .row()
        .center_cross()
        .gap(16)
        .pad_xy(16, 8)
        .bg(BAR)
        .radius(12);
    ui.container(bar, |ui| {
        let flags = app.flags.iter().filter(|&&flag| flag).count();
        write_count(ui, "Mines", SIZES[app.size].mines as i32 - flags as i32);
        let new = ui.style_button(NEW_BUTTON, Variant::Primary).font_size(FONT_PX);
        ui.text(new, "New");
        let ended_us = if app.phase == Phase::Playing { now } else { app.ended_us };
        let seconds = match app.phase {
            Phase::Ready | Phase::Starting => 0,
            _ => (ended_us - app.started_us) / US_PER_SECOND,
        };
        write_count(ui, "Time", seconds.min(MAX_SHOWN_SECONDS) as i32);
    });
}

fn write_count(ui: &mut Ui, label: &str, value: i32) {
    ui.text(bar_text(), label);
    ui.container(Style::new().w(COUNT_BOX_PX), |ui| {
        ui.text(bar_text().mono().bold().align_right(), value);
    });
}

fn write_board(ui: &mut Ui, app: &App, tile: u16) {
    let size = SIZES[app.size];
    ui.container(Style::new().gap(TILE_GAP_PX), |ui| {
        for y in 0..size.height {
            ui.row(Style::new().gap(TILE_GAP_PX), |ui| {
                for x in 0..size.width {
                    write_cell(ui, app, y * size.width + x, tile);
                }
            });
        }
    });
}

fn write_cell(ui: &mut Ui, app: &App, cell: usize, tile: u16) {
    let id = item_id(CELL_ID_NAME, cell as u32);
    let board = &app.board;
    let shows_mine = app.phase == Phase::Lost && board.mines[cell] && !app.flags[cell];
    let scaled = |px: u16| (px * tile / DRAWN_AT_PX).max(1);
    if board.revealed[cell] || shows_mine {
        let bg = if shows_mine && cell == app.lost_cell {
            LOST_CELL
        } else {
            OPEN
        };
        let count = board.count_mines_around(cell);
        let open = Style::new()
            .w(tile)
            .h(tile)
            .bg(bg)
            .border(GRID_LINE, 1)
            .radius(scaled(4))
            .center_main()
            .center_cross();
        let open = if count > 0 && !shows_mine {
            open.id(id).takes_pointer()
        } else {
            open
        };
        ui.container(open, |ui| {
            if shows_mine {
                let mine = Style::new().w(scaled(14)).h(scaled(14)).radius(scaled(7)).bg(MINE);
                ui.container(mine, |_| {});
            } else if count > 0 {
                let number = Style::new()
                    .bold()
                    .font_size(scaled(18).max(FONT_PX))
                    .text_color(NUMBER_COLORS[count - 1]);
                ui.text(number, count as u32);
            }
        });
        return;
    }
    let tile = ui
        .style_button(id, Variant::Ghost)
        .w(tile)
        .h(tile)
        .pad(0)
        .bg(TILE)
        .radius(scaled(9))
        .border_bottom(TILE_BAND, scaled(3) as u8)
        .center_main()
        .center_cross()
        .takes_right_click();
    ui.container(tile, |ui| {
        if app.flags[cell] {
            ui.container(Style::new().center_cross(), |ui| {
                ui.row(Style::new(), |ui| {
                    ui.container(Style::new().w(scaled(8)).h(scaled(6)).bg(FLAG_CLOTH), |_| {});
                    ui.container(Style::new().w(scaled(2)).h(scaled(13)).bg(FLAG_POLE), |_| {});
                });
                ui.container(Style::new().w(scaled(10)).h(scaled(2)).bg(FLAG_POLE), |_| {});
            });
        }
    });
}

fn write_sidebar(ui: &mut Ui, app: &App) {
    let sidebar = Style::new().w(SIDEBAR_PX).expand_h().gap(8).pad(20).bg(BAR);
    ui.container(sidebar, |ui| {
        ui.text(bar_text().bold(), "Board");
        for (size, &label) in SIZE_LABELS.iter().enumerate() {
            let bg = if size == app.size { TILE_BAND } else { OPEN };
            let button = ui.style_button(item_id(SIZE_ID_NAME, size as u32), Variant::Secondary);
            ui.text(button.bg(bg).font_size(FONT_PX).expand_w(), label);
        }
        ui.element(Style::new().h(16));
        ui.text(bar_text().bold(), ("Best times ", SIZE_LABELS[app.size]));
        let data = app.best.data();
        let mut rest = data.as_ref().map_or(&[][..], |payload| payload.bytes());
        let mut place = 1;
        while let (Some(time), Some(&len)) = (rest.get(..4), rest.get(4)) {
            let time_ms = u32::from_le_bytes([time[0], time[1], time[2], time[3]]);
            let Some(name) = rest
                .get(5..5 + usize::from(len))
                .and_then(|name| core::str::from_utf8(name).ok())
            else {
                break;
            };
            ui.row(Style::new().gap(8).expand_w(), |ui| {
                ui.text(bar_text().expand_w().ellipsis(), format_args!("{place}. {name}"));
                let time = format_args!("{}.{} s", time_ms / 1000, time_ms % 1000 / 100);
                ui.text(bar_text().mono().w(BEST_TIME_PX).align_right(), time);
            });
            rest = &rest[5 + usize::from(len)..];
            place += 1;
        }
        if place == 1 {
            ui.text(bar_text(), "No times yet");
        }
    });
}

// The largest tile at which the sidebar, the bar and the board fit the viewport
fn find_tile_px(ui: &mut Ui, size: Size) -> u16 {
    let (columns, rows) = (size.width as u16, size.height as u16);
    for tile in (TILE_PX[0]..=TILE_PX[1]).rev() {
        let width = SIDEBAR_PX + 2 * PAD_PX + calculate_board_length(columns, tile);
        let height = RESERVED_H_PX + calculate_board_length(rows, tile);
        if ui.viewport_width().at_least(width) && ui.viewport_height().at_least(height) {
            return tile;
        }
    }
    TILE_PX[0]
}

const fn calculate_board_length(cells: u16, tile: u16) -> u16 {
    cells * (tile + TILE_GAP_PX) - TILE_GAP_PX
}

fn bar_text() -> Style {
    Style::new().font_size(FONT_PX).text_color(BAR_TEXT)
}

nak_main!(
    render,
    state: App = App {
        size: 0,
        board: Board::new(SIZES[0]),
        flags: [false; MAX_CELLS],
        phase: Phase::Ready,
        game_id: 0,
        first_cell: 0,
        started_us: 0,
        ended_us: 0,
        lost_cell: 0,
        message: "",
        time_ms: None,
        enters: false,
        sends_new: false,
        sends_finish: false,
        sends_name: false,
        name: TextBuffer::new(),
        new_game: Action::new(),
        finish: Action::new(),
        naming: Action::new(),
        best: Query::new(),
    },
    title = "Mines"
);
