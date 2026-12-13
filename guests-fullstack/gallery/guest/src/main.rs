#![no_std]
#![no_main]
#![deny(unsafe_code)]

mod filter;

use core::fmt::{self, Write};

use nak_sdk::net::{Action, CONTENT_UTF8, NetError, Query, Stream, req};
use nak_sdk::{Frame, Style, TextBuffer, Tone, Ui, Variant, decode_percent, id, item_id, item_index, nak_main};

use crate::filter::{WORD_LIST, judge, write_reason};

#[rustfmt::skip]
const REACTIONS: [Reaction; 3] = [
    Reaction { key: "like", label: "👍  Like " },
    Reaction { key: "love", label: "♥  Love " },
    Reaction { key: "wow",  label: "😮  Wow " },
];
const COMMENTS_ICON: char = '💬';
const SNAPSHOT_BYTES: usize = 16 * 1024;
const NAME_BYTES: usize = 48;
const TARGET_BYTES: usize = 128;
const REASON_BYTES: usize = 384;
const COMMENT_BYTES: usize = 512;
const RETRY_US: u64 = 2_000_000;
const ONE_COLUMN_MIN_W: u16 = 1281;
const TWO_COLUMNS_MIN_W: u16 = 1560;
const SIDE_GAP: u16 = 20;
const CARD_RADIUS: u16 = 10;
const VIEWER_MIN_H: u16 = 300;
const VIEWER_MAX_H: u16 = 560;
const TALL_VIEWER_MAX_H: u16 = 720;
const TALL_WINDOW_MIN_H: u16 = 1050;
const GRID_CARDS: CardSizes = CardSizes {
    columns: 0,
    column_permille: 0,
    track: [0, 0],
    card_w: 242,
    picture_h: [160, 160],
    title_px: [15, 15],
    meta_px: [14, 14],
    pad: [10, 10],
    gap: [6, 6],
    cell_gap: [16, 16],
};
const ONE_COLUMN_CARDS: CardSizes = CardSizes {
    columns: 1,
    column_permille: 270,
    track: [333, 408],
    card_w: 0,
    picture_h: [221, 271],
    title_px: [16, 20],
    meta_px: [14, 17],
    pad: [10, 12],
    gap: [6, 7],
    cell_gap: [16, 20],
};
const TWO_COLUMN_CARDS: CardSizes = CardSizes {
    columns: 2,
    column_permille: 440,
    track: [665, 1105],
    card_w: 0,
    picture_h: [216, 360],
    title_px: [16, 27],
    meta_px: [14, 23],
    pad: [10, 17],
    gap: [6, 10],
    cell_gap: [12, 20],
};
const HERO: u64 = id("hero");
const COMMENT: u64 = id("comment");
const SEND: u64 = id("send");
const CLOSE: u64 = id("close");
const ALL_TAGS: u64 = id("all_tags");
const RETRY: u64 = id("retry");
const PREVIEWS: u64 = id("previews");
const TAG_ID_NAME: &str = "tag";
const CARD_ID_NAME: &str = "card";
const REACT_ID_NAME: &str = "react";

struct Reaction {
    key: &'static str,
    label: &'static str,
}

#[rustfmt::skip]
struct CardSizes {
    columns         : u16,
    column_permille : u16,
    track           : [u16; 2],
    card_w          : u16,
    picture_h       : [u16; 2],
    title_px        : [u16; 2],
    meta_px         : [u16; 2],
    pad             : [u16; 2],
    gap             : [u16; 2],
    cell_gap        : [u16; 2],
}

#[rustfmt::skip]
struct App {
    page             : Query,
    live             : Stream,
    post             : Action,
    react            : Action,
    comment          : TextBuffer<COMMENT_BYTES>,
    refusal          : TextBuffer<REASON_BYTES>,
    snapshot         : [u8; SNAPSHOT_BYTES],
    snapshot_len     : usize,
    pending_reaction : Option<usize>,
    retry_at_us      : u64,
    page_retry_at_us : u64,
}

struct Route {
    tag: Line<NAME_BYTES>,
    photo: Line<NAME_BYTES>,
}

struct Parts<'a> {
    comment: &'a mut TextBuffer<COMMENT_BYTES>,
    refusal: &'a TextBuffer<REASON_BYTES>,
    post: &'a Action,
}

#[derive(Clone, Copy)]
struct CardStyles {
    caption: Style,
    title: Style,
    meta: Style,
    counter: Style,
}

struct Line<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> Line<N> {
    const fn new() -> Self {
        Self { bytes: [0; N], len: 0 }
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
    }
}

impl<const N: usize> Write for Line<N> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let end = self.len + text.len();
        if end > N {
            return Err(fmt::Error);
        }
        self.bytes[self.len..end].copy_from_slice(text.as_bytes());
        self.len = end;
        Ok(())
    }
}

fn render(frame: &Frame, ui: &mut Ui, app: &mut App) {
    let route = read_route(frame);
    let photo = route.photo.as_str();
    if frame.is_route_changed() {
        app.refusal.clear();
    }

    apply_post_result(app);
    apply_reaction_result(app);
    if frame.submitted_id() == COMMENT || frame.clicked_id() == SEND {
        send_comment(ui, app, photo);
    }
    if let Some(index) = item_index(frame.clicked_id(), REACT_ID_NAME) {
        app.pending_reaction = Some(index as usize);
    }
    send_reaction(ui, app, photo);

    retry_page(frame, ui, app);
    let request = frame.route().split('#').next().unwrap_or("/");
    app.page.fetch_swr(ui, request);
    follow_live(frame, ui, app, photo);

    let cards = if ui.viewport_width().at_least(TWO_COLUMNS_MIN_W) {
        &TWO_COLUMN_CARDS
    } else if ui.viewport_width().at_least(ONE_COLUMN_MIN_W) {
        &ONE_COLUMN_CARDS
    } else {
        &GRID_CARDS
    };
    let page = app.page.data().and_then(|data| data.text());
    let live = core::str::from_utf8(&app.snapshot[..app.snapshot_len]).ok();
    let root = ui.style_page();
    ui.container(root, |ui| {
        let body = Style::new().expand_w().pad(24).gap(20);
        ui.container(body, |ui| {
            let Some(page) = page else {
                write_waiting(ui, &app.page);
                return;
            };
            write_header(ui, page, &route);
            let Some(selected) = find_line(page, "S") else {
                write_previews(ui, page, &route, None, &GRID_CARDS);
                return;
            };
            let [_, shown, ..] = split_fields(selected);
            let live = live.filter(|text| is_snapshot_of(text, shown));
            let detail = live.unwrap_or(page);
            let parts = Parts {
                comment: &mut app.comment,
                refusal: &app.refusal,
                post: &app.post,
            };
            if cards.columns == 0 {
                write_detail(ui, selected, detail, &route, parts);
                write_previews(ui, page, &route, live, cards);
                return;
            }
            ui.row(Style::new().expand_w().gap(SIDE_GAP), |ui| {
                ui.container(Style::new().expand_w(), |ui| {
                    write_detail(ui, selected, detail, &route, parts);
                });
                write_previews(ui, page, &route, live, cards);
            });
        });
    });
}

fn read_route(frame: &Frame) -> Route {
    let mut route = Route {
        tag: Line::new(),
        photo: Line::new(),
    };
    for (key, value) in frame.query_params() {
        let name = match key {
            "tag" => &mut route.tag,
            "photo" => &mut route.photo,
            _ => continue,
        };
        let mut decoded = [0; NAME_BYTES];
        if let Some(bytes) = decode_percent(value, &mut decoded)
            && let Ok(text) = core::str::from_utf8(bytes)
        {
            name.len = 0;
            let _ = name.write_str(text);
        }
    }
    route
}

fn apply_post_result(app: &mut App) {
    match app.post.take_completed() {
        None => {}
        Some(Ok(_)) => {
            app.comment.clear();
            app.refusal.clear();
        }
        Some(Err(NetError::App(_))) => {
            let reason = app.post.error_body().and_then(|body| body.text());
            app.refusal.set(reason.unwrap_or("Comment refused by the server."));
        }
        Some(Err(_)) => app.refusal.set("The comment could not be sent. Try again."),
    }
}

fn apply_reaction_result(app: &mut App) {
    if let Some(Err(_)) = app.react.take_completed() {
        app.refusal.set("The reaction could not be saved. Try again.");
    }
}

fn send_comment(ui: &mut Ui, app: &mut App, photo: &str) {
    if photo.is_empty() || app.post.is_pending() {
        return;
    }
    let text = app.comment.as_str();
    if let Some(refusal) = judge(text, WORD_LIST) {
        let mut reason = Line::<REASON_BYTES>::new();
        let _ = write_reason(&refusal, &mut reason);
        app.refusal.set(reason.as_str());
        return;
    }
    let body = text.as_bytes();
    if app.post.send(
        ui,
        req(format_args!("/comment/{photo}")).content_type(CONTENT_UTF8),
        body,
    ) {
        app.refusal.clear();
    }
}

fn send_reaction(ui: &mut Ui, app: &mut App, photo: &str) {
    let Some(index) = app.pending_reaction else {
        return;
    };
    let Some(reaction) = REACTIONS.get(index).filter(|_| !photo.is_empty()) else {
        app.pending_reaction = None;
        return;
    };
    if app.react.send(ui, format_args!("/react/{photo}/{}", reaction.key), b"") {
        app.pending_reaction = None;
    }
}

fn retry_page(frame: &Frame, ui: &mut Ui, app: &mut App) {
    let is_failed = app.page.data().is_none() && app.page.error().is_some();
    let now = frame.timestamp_us();
    let is_due = is_failed && app.page_retry_at_us != 0 && now >= app.page_retry_at_us;
    if frame.clicked_id() == RETRY || is_due {
        app.page.invalidate();
        app.page_retry_at_us = 0;
    } else if is_failed {
        if app.page_retry_at_us == 0 {
            app.page_retry_at_us = now + RETRY_US;
        }
        ui.request_redraw_at(app.page_retry_at_us);
    }
}

fn follow_live(frame: &Frame, ui: &mut Ui, app: &mut App, photo: &str) {
    if photo.is_empty() {
        app.live.close();
        app.snapshot_len = 0;
        app.retry_at_us = 0;
        return;
    }
    let now = frame.timestamp_us();
    if app.live.is_ended() && app.retry_at_us != 0 && now >= app.retry_at_us {
        app.live.reconnect();
        app.retry_at_us = 0;
    }
    app.live.open(ui, format_args!("/live/{photo}"));
    while let Some(message) = app.live.next_message(ui) {
        let Ok(message) = message else { break };
        let bytes = message.bytes();
        let len = bytes.len().min(SNAPSHOT_BYTES);
        app.snapshot[..len].copy_from_slice(&bytes[..len]);
        app.snapshot_len = len;
    }
    if app.live.is_ended() {
        if app.retry_at_us == 0 {
            app.retry_at_us = now + RETRY_US;
        }
        ui.request_redraw_at(app.retry_at_us);
    } else {
        app.retry_at_us = 0;
    }
}

fn write_waiting(ui: &mut Ui, page: &Query) {
    if let Some(error) = page.error() {
        let reason = page.error_body().and_then(|body| body.text());
        match reason {
            Some(text) => ui.banner(Tone::Danger, text, write_retry),
            None => ui.banner(
                Tone::Danger,
                ("The photos could not be loaded (", error.as_str(), ")."),
                write_retry,
            ),
        }
        return;
    }
    ui.text(ui.style_text_muted(), "Loading photos");
}

fn write_retry(ui: &mut Ui) {
    ui.button(RETRY, "Try again", Variant::Secondary);
}

fn write_header(ui: &mut Ui, page: &str, route: &Route) {
    let tag = route.tag.as_str();
    let count = read_lines(page, "P").count() as u32;
    ui.container(Style::new().gap(4), |ui| {
        ui.text(Style::new().font_size(28).bold(), "Gallery");
        let muted = ui.style_text_muted().font_size(15);
        let noun = if count == 1 { " photo" } else { " photos" };
        if tag.is_empty() {
            ui.text(muted, (count, noun));
        } else {
            ui.text(muted, (count, noun, " tagged ", tag));
        }
        ui.text(muted.italic(), "Photos by Petros Papatheodorou");
    });
    ui.row(Style::new().wrap().gap(8).center_cross(), |ui| {
        write_chip(ui, ALL_TAGS, "all", "/", tag.is_empty());
        for (index, line) in (0..).zip(read_lines(page, "T")) {
            let [_, name, ..] = split_fields(line);
            let mut target = Line::<TARGET_BYTES>::new();
            let _ = write!(target, "?tag={name}");
            write_chip(ui, item_id(TAG_ID_NAME, index), name, target.as_str(), name == tag);
        }
    });
}

fn write_chip(ui: &mut Ui, id: u64, label: &str, target: &str, is_selected: bool) {
    let tone = if is_selected { Tone::Info } else { Tone::Neutral };
    let badge = ui.style_badge(tone).font_size(15).pad_xy(12, 4);
    let chip = ui.style_link_to(id, badge, target);
    ui.text_copy(chip, label);
}

fn write_detail(ui: &mut Ui, selected: &str, detail: &str, route: &Route, parts: Parts) {
    let [_, _, path, title, tags, _, width, height] = split_fields(selected);
    let theme = ui.theme;
    let panel = Style::new()
        .id(HERO)
        .expand_w()
        .pad(20)
        .gap(16)
        .radius(12)
        .bg(theme.card)
        .border(theme.border, 1);
    ui.container(panel, |ui| {
        ui.row(Style::new().expand_w().center_cross().space_between().gap(12), |ui| {
            ui.container(Style::new().gap(4), |ui| {
                ui.text(Style::new().font_size(22).bold(), title);
                ui.text(ui.style_text_muted(), tags);
            });
            let mut target = Line::<TARGET_BYTES>::new();
            let tag = route.tag.as_str();
            let _ = if tag.is_empty() {
                target.write_str("/")
            } else {
                write!(target, "?tag={tag}")
            };
            ui.link_to(CLOSE, "Close", target.as_str());
        });
        let max_h = if ui.viewport_height().at_least(TALL_WINDOW_MIN_H) {
            TALL_VIEWER_MAX_H
        } else {
            VIEWER_MAX_H
        };
        let viewer = Style::new().expand_w().radius(8).bg(theme.bg).fit_contain();
        let viewer = viewer.min_h(VIEWER_MIN_H).max_h(max_h);
        let [width, height] = [width, height].map(|side| parse_count(side).min(u32::from(u16::MAX)) as u16);
        ui.image_path_sized(viewer, path, width, height);
        ui.row(Style::new().wrap().gap(8), |ui| {
            for (index, reaction) in (0..).zip(&REACTIONS) {
                let count = read_lines(detail, "R")
                    .map(split_fields)
                    .find(|[_, key, ..]| *key == reaction.key)
                    .map_or(0, |[_, _, count, ..]| parse_count(count));
                ui.button(
                    item_id(REACT_ID_NAME, index),
                    (reaction.label, count),
                    Variant::Secondary,
                );
            }
        });
        ui.text(Style::new().font_size(17).bold(), "Comments");
        let mut comments = read_lines(detail, "C").peekable();
        if comments.peek().is_none() {
            ui.text(ui.style_text_muted(), "Be the first to leave a comment.");
        }
        let when = ui.style_text_muted().italic().font_size(14);
        for line in comments {
            let [_, at, text, ..] = split_fields(line);
            let bubble = Style::new().expand_w().center_cross().gap(16).pad_xy(12, 8).radius(8);
            ui.row(bubble.bg(theme.surface), |ui| {
                ui.text(Style::new().wrap().expand_w().font_size(16), text);
                ui.text(when, at);
            });
        }
        ui.row(Style::new().expand_w().center_cross().gap(8), |ui| {
            ui.text_field(COMMENT, parts.comment, "Write a comment and press Enter");
            let state = parts.post.button_state(ui);
            ui.button_with_state(SEND, "Send", Variant::Primary, state);
        });
        if !parts.refusal.is_empty() {
            ui.banner(Tone::Danger, parts.refusal, |_| {});
        }
    });
}

fn build_card_styles(ui: &mut Ui, sizes: &CardSizes) -> CardStyles {
    let [title_floor, title_px] = sizes.title_px;
    let [meta_floor, meta_px] = sizes.meta_px;
    let [pad_floor, pad] = sizes.pad;
    let [gap_floor, gap] = sizes.gap;
    let caption_base = Style::new().expand_w().center_cross();
    let title_base = Style::new().bold().ellipsis().expand_w();
    let meta_base = ui.style_text_muted().ellipsis().expand_w();
    let counter_base = ui.style_text_muted();
    if sizes.columns == 0 {
        return CardStyles {
            caption: caption_base.pad(pad).gap(gap),
            title: title_base.font_size(title_px),
            meta: meta_base.font_size(meta_px),
            counter: counter_base.font_size(meta_px),
        };
    }
    CardStyles {
        caption: ui.bake(caption_base.cq_pad(pad_floor, pad).cq_gap(gap_floor, gap).cq_linear()),
        title: ui.bake(title_base.cq_font_size(title_floor, title_px).cq_linear()),
        meta: ui.bake(meta_base.cq_font_size(meta_floor, meta_px).cq_linear()),
        counter: ui.bake(counter_base.cq_font_size(meta_floor, meta_px).cq_linear()),
    }
}

fn write_previews(ui: &mut Ui, page: &str, route: &Route, live: Option<&str>, sizes: &CardSizes) {
    let [track_floor, track_ceil] = sizes.track;
    let [gap_floor, gap] = sizes.cell_gap;
    let styles = build_card_styles(ui, sizes);
    if sizes.columns == 0 {
        ui.row(Style::new().wrap().expand_w().gap(gap), |ui| {
            for (index, line) in (0..).zip(read_lines(page, "P")) {
                write_card(ui, index, line, route, live, sizes, styles);
            }
        });
        return;
    }
    let column = Style::new()
        .id(PREVIEWS)
        .w_permille(sizes.column_permille)
        .cq_track(track_floor, track_ceil)
        .cq_linear()
        .cq_gap(gap_floor, gap);
    let row = ui.bake(Style::new().row().expand_w().cq_gap(gap_floor, gap).cq_linear());
    ui.container(column, |ui| {
        let mut lines = (0..).zip(read_lines(page, "P")).peekable();
        while lines.peek().is_some() {
            ui.container(row, |ui| {
                for _ in 0..sizes.columns {
                    match lines.next() {
                        Some((index, line)) => write_card(ui, index, line, route, live, sizes, styles),
                        None => ui.element(Style::new().expand_w()),
                    }
                }
            });
        }
    });
}

fn write_card(
    ui: &mut Ui,
    index: u32,
    line: &str,
    route: &Route,
    live: Option<&str>,
    sizes: &CardSizes,
    styles: CardStyles,
) {
    let theme = ui.theme;
    let [_, photo, path, title, tags, count, ..] = split_fields(line);
    let comments = match live.filter(|text| is_snapshot_of(text, photo)) {
        Some(text) => read_lines(text, "C").count() as u32,
        None => parse_count(count),
    };
    let mut target = Line::<TARGET_BYTES>::new();
    let tag = route.tag.as_str();
    let _ = if tag.is_empty() {
        write!(target, "?photo={photo}#hero")
    } else {
        write!(target, "?tag={tag}&photo={photo}#hero")
    };
    let border = if photo == route.photo.as_str() {
        theme.primary
    } else {
        theme.border
    };
    let card = Style::new().pad(1).radius(CARD_RADIUS).bg(theme.card).border(border, 1);
    let card = if sizes.card_w == 0 {
        card.expand_w()
    } else {
        card.w(sizes.card_w)
    };
    let card = ui.style_link_to(item_id(CARD_ID_NAME, index), card, target.as_str());
    let [picture_floor, picture_h] = sizes.picture_h;
    ui.container(card, |ui| {
        let picture = Style::new().expand_w().radius(CARD_RADIUS - 1).bg(theme.bg).fit_cover();
        if sizes.columns == 0 {
            ui.image_path(picture.h(picture_h), path);
        } else {
            ui.image_path(picture.cq_h(picture_floor, picture_h).cq_linear(), path);
        }
        ui.row(styles.caption, |ui| {
            ui.container(Style::new().expand_w().gap(2), |ui| {
                ui.text(styles.title, title);
                ui.text(styles.meta, tags);
            });
            ui.row(Style::new().center_cross().gap(6), |ui| {
                ui.text(styles.counter, COMMENTS_ICON);
                ui.text(styles.counter, comments);
            });
        });
    });
}

fn is_snapshot_of(text: &str, photo: &str) -> bool {
    let [kind, name, ..] = split_fields(text.lines().next().unwrap_or(""));
    kind == "L" && name == photo
}

fn find_line<'a>(text: &'a str, kind: &'a str) -> Option<&'a str> {
    read_lines(text, kind).next()
}

fn read_lines<'a>(text: &'a str, kind: &'a str) -> impl Iterator<Item = &'a str> {
    text.lines().filter(move |line| line.split('\t').next() == Some(kind))
}

fn split_fields(line: &str) -> [&str; 8] {
    let mut fields = [""; 8];
    for (field, part) in fields.iter_mut().zip(line.splitn(8, '\t')) {
        *field = part;
    }
    fields
}

fn parse_count(text: &str) -> u32 {
    text.bytes().take_while(u8::is_ascii_digit).fold(0u32, |count, digit| {
        count.saturating_mul(10).saturating_add(u32::from(digit - b'0'))
    })
}

nak_main!(
    render,
    state: App = App {
        page: Query::new(),
        live: Stream::new(),
        post: Action::new(),
        react: Action::new(),
        comment: TextBuffer::new(),
        refusal: TextBuffer::new(),
        snapshot: [0; SNAPSHOT_BYTES],
        snapshot_len: 0,
        pending_reaction: None,
        retry_at_us: 0,
        page_retry_at_us: 0,
    },
    title = "Gallery",
    description = "Photos with tags, live comments and reactions.",
    prefetch_route = true,
);
