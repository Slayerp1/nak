#![no_std]
#![no_main]
#![deny(unsafe_code)]

#[path = "../../shared/proto.rs"]
#[allow(dead_code)]
mod proto;

use nak_sdk::net::{Action, NetError, Query, Stream, TransportError};
use nak_sdk::{Frame, MIB, Style, TextBuffer, Ui, hex, icon, item_id, nak_main, with_alpha};

use crate::proto::{
    COMPUTED_COLUMN_COUNT, COMPUTED_COLUMN_NAMES, CYCLE_PHASE_COUNT, EDIT_COLUMN_NAMES, LIVE_PATH, MESSAGE_BOT_REFUSED,
    MESSAGE_COMPUTED, MESSAGE_PHASE, MESSAGE_SNAPSHOT, MESSAGE_VALUE, MESSAGE_VISITORS, PHASE_ANGRY, PHASE_CALM,
    PHASE_NAMES, PHASE_STORM, ROW_COUNT, Reader, SLIDER_COUNT, SLIDER_NAMES, SLOT_COUNT, Slot, TEXT_COUNT, TEXT_NAMES,
    TOGGLE_COUNT, TOGGLE_NAMES, WRITE_PATH, format_clock,
};

const SLIDER_ID_NAME: &str = "slider";
const TOGGLE_ID_NAME: &str = "toggle";
const TEXT_ID_NAME: &str = "text";
const CELL_ID_NAME: &str = "cell";
const STREAM_BUFFER_BYTES: u32 = 256 * 1024;
const ACTION_BUFFER_BYTES: u32 = 1024;
const MAX_WRITE_BYTES: usize = 401;
const REASON_BYTES: usize = 96;
const SEND_GAP_US: u64 = 33_000;
const GLIDE_MIN_US: u64 = 16_000;
const GLIDE_MAX_US: u64 = 120_000;
const REASON_US: u64 = 6_000_000;
const BOT_REASON_US: u64 = 2_000_000;
const RECONNECT_US: u64 = 1_000_000;
const SECOND_US: u64 = 1_000_000;
const BLUR_REASON_US: u64 = 750_000;
const HELD: u64 = u64::MAX;
const FLASH_US: u64 = 700_000;
const LABEL_W: u16 = 130;
const SLIDER_W: u16 = 240;
const VALUE_W: u16 = 64;
const FIELD_W: u16 = 320;
const TEXT_GAP: u16 = 12;
const MIXER_GAP: u16 = 12;
const SWITCH_COLUMN_ROWS: usize = 4;
const SWITCH_COLUMN_GAP: u16 = 40;
const CONTROL_ROW_H: u16 = 24;
const SWITCHES_REASON_W: u16 = 320;
const NOTES_H: u16 = 130;
const PHASE_W: u16 = 110;
const PHASE_H: u16 = 34;
const PHASE_FONT: u16 = 18;
const STORM_COLOR: u32 = hex("#7b00ff");
const COUNTDOWN_W: u16 = 140;
const VISITORS_W: u16 = 150;
const VISITOR_DOT: u16 = 10;
const INVITE_MAX_W: u16 = 900;
const COLUMN_W: [u16; 6] = [200, 72, 72, 80, 80, 92];
const CELL_GAP: u16 = 8;
const COMPUTED_H: u16 = 32;
const COMPUTED_PAD: u16 = 8;
const COMPUTED_BG_ALPHA: u8 = 0x18;
const FLASH_ALPHA: u8 = 0x70;
const REASON_LINE_H: u16 = 18;
#[rustfmt::skip]
const PHASE_MOTION: [PhaseMotion; PHASE_NAMES.len()] = [
    PhaseMotion { pulse_us: 0,       pulse_px: 0, shake_us: 0,       shake_px: 0 },
    PhaseMotion { pulse_us: 600_000, pulse_px: 4, shake_us: 120_000, shake_px: 2 },
    PhaseMotion { pulse_us: 260_000, pulse_px: 8, shake_us: 55_000,  shake_px: 5 },
    PhaseMotion { pulse_us: 180_000, pulse_px: 8, shake_us: 40_000,  shake_px: 5 },
];
const INVITE_TEXT: &str =
    "Every control and table cell here is shared live with everyone connected to this page, so go wild.";
const RUNDOWN_TEXT: &str = "The server computes the = columns from Minutes.";
const BOT_INFO_TEXT: &str = "The Chaos Bot runs on the server. It stays Calm for 30 s and does not write. Then 10 s \
                             of Angry: dragging two sliders while writing random toggles, texts and cells. Then 10 s \
                             of CHAOS: sweeping all four sliders and flooding random fields and rundown cells while \
                             the filter refuses bad texts.";
const TEXT_PLACEHOLDERS: [&str; TEXT_COUNT] = [
    "Title of the stream",
    "Song or segment on air",
    "Who comes on next",
    "Notes for the crew",
    "Cues and callouts",
];

#[rustfmt::skip]
struct App {
    query    : Query,
    live     : Stream,
    has_live : bool,
    was_live : bool,
    retry_at : u64,
    view     : View,
}

#[rustfmt::skip]
struct View {
    has_data    : bool,
    sliders     : [SliderSlot; SLIDER_COUNT],
    toggles     : [ToggleSlot; TOGGLE_COUNT],
    title       : TextSlot<80>,
    playing     : TextSlot<60>,
    next_guest  : TextSlot<40>,
    notes       : TextSlot<400>,
    cues        : TextSlot<400>,
    rows        : [Row; ROW_COUNT],
    computed    : [[u16; COMPUTED_COLUMN_COUNT]; ROW_COUNT],
    computed_at : [[u64; COMPUTED_COLUMN_COUNT]; ROW_COUNT],
    visitors    : u16,
    phase       : u8,
    phase_ends  : u64,
    bot_refused : Reason,
    bot_slot    : u8,
}

impl View {
    const fn new() -> View {
        View {
            has_data: false,
            sliders: [const { SliderSlot::new() }; SLIDER_COUNT],
            toggles: [const { ToggleSlot::new() }; TOGGLE_COUNT],
            title: TextSlot::new(),
            playing: TextSlot::new(),
            next_guest: TextSlot::new(),
            notes: TextSlot::new(),
            cues: TextSlot::new(),
            rows: [const { Row::new() }; ROW_COUNT],
            computed: [[0; COMPUTED_COLUMN_COUNT]; ROW_COUNT],
            computed_at: [[0; COMPUTED_COLUMN_COUNT]; ROW_COUNT],
            visitors: 0,
            phase: PHASE_CALM,
            phase_ends: 0,
            bot_refused: Reason::new(),
            bot_slot: 0,
        }
    }

    fn sync_input(&mut self, frame: &Frame) {
        for (i, slider) in self.sliders.iter_mut().enumerate() {
            let slider_id = item_id(SLIDER_ID_NAME, i as u32);
            if let Some(value) = frame.find_changed_value(slider_id) {
                slider.glide_us = 0;
                if value as u16 != slider.value {
                    slider.value = value as u16;
                    slider.is_dirty = true;
                }
            }
        }
        for (i, toggle) in self.toggles.iter_mut().enumerate() {
            if frame.clicked_id() == item_id(TOGGLE_ID_NAME, i as u32) {
                toggle.is_on = !toggle.is_on;
                toggle.is_dirty = true;
            }
        }
        self.title.sync(frame, text_id(Slot::Text(0)));
        self.playing.sync(frame, text_id(Slot::Text(1)));
        self.next_guest.sync(frame, text_id(Slot::Text(2)));
        self.notes.sync(frame, text_id(Slot::Text(3)));
        self.cues.sync(frame, text_id(Slot::Text(4)));
        for (row_index, row) in self.rows.iter_mut().enumerate() {
            row.segment.sync(
                frame,
                text_id(Slot::Cell {
                    row: row_index,
                    column: 0,
                }),
            );
            row.minutes.sync_digits(
                frame,
                text_id(Slot::Cell {
                    row: row_index,
                    column: 1,
                }),
            );
            row.priority.sync(
                frame,
                text_id(Slot::Cell {
                    row: row_index,
                    column: 2,
                }),
            );
        }
    }

    fn apply_message(&mut self, bytes: &[u8], now: u64, pressed_id: u64) {
        let mut reader = Reader::new(bytes);
        match reader.read_u8() {
            Some(MESSAGE_SNAPSHOT) => self.apply_snapshot(&mut reader, now, pressed_id),
            Some(MESSAGE_VALUE) => {
                if let Some(slot) = reader.read_u8() {
                    let value = reader.read_rest();
                    self.apply_value(slot, value, now, pressed_id);
                }
            }
            Some(MESSAGE_COMPUTED) => self.read_computed(&mut reader, now),
            Some(MESSAGE_VISITORS) => self.visitors = reader.read_u16().unwrap_or(self.visitors),
            Some(MESSAGE_PHASE) => self.read_phase(&mut reader, now),
            Some(MESSAGE_BOT_REFUSED) => {
                if let Some(slot) = reader.read_u8() {
                    let text = core::str::from_utf8(reader.read_rest()).unwrap_or("");
                    self.bot_slot = slot;
                    self.bot_refused.show(text, now);
                    self.bot_refused.until = now + BOT_REASON_US;
                }
            }
            _ => {}
        }
    }

    fn apply_snapshot(&mut self, reader: &mut Reader, now: u64, pressed_id: u64) {
        let Some(visitors) = reader.read_u16() else { return };
        self.visitors = visitors;
        self.read_phase(reader, now);
        for slot_index in 0..SLOT_COUNT {
            let value = match Slot::from_index(slot_index) {
                Some(Slot::Slider(_)) => reader.read_bytes(2),
                Some(Slot::Toggle(_)) => reader.read_bytes(1),
                Some(_) => reader.read_text().map(str::as_bytes),
                None => None,
            };
            let Some(value) = value else { return };
            self.apply_value(slot_index, value, now, pressed_id);
        }
        self.read_computed(reader, now);
        if !self.has_data {
            for slider in self.sliders.iter_mut() {
                slider.glide_us = 0;
            }
        }
        self.has_data = true;
    }

    fn apply_value(&mut self, slot_index: u8, value: &[u8], now: u64, pressed_id: u64) {
        let Some(slot) = Slot::from_index(slot_index) else {
            return;
        };
        match slot {
            Slot::Slider(i) => {
                if let [low, high] = value {
                    let is_dragged = pressed_id == item_id(SLIDER_ID_NAME, i as u32);
                    self.sliders[i].apply_remote(u16::from_le_bytes([*low, *high]), is_dragged, now);
                }
            }
            Slot::Toggle(i) => {
                if let [on] = value {
                    self.toggles[i].apply_remote(*on != 0);
                }
            }
            Slot::Text(_) | Slot::Cell { .. } => {
                let Ok(text) = core::str::from_utf8(value) else { return };
                match slot {
                    Slot::Text(0) => self.title.apply_remote(text),
                    Slot::Text(1) => self.playing.apply_remote(text),
                    Slot::Text(2) => self.next_guest.apply_remote(text),
                    Slot::Text(3) => self.notes.apply_remote(text),
                    Slot::Text(_) => self.cues.apply_remote(text),
                    Slot::Cell { row, column: 0 } => self.rows[row].segment.apply_remote(text),
                    Slot::Cell { row, column: 1 } => self.rows[row].minutes.apply_remote(text),
                    Slot::Cell { row, .. } => self.rows[row].priority.apply_remote(text),
                    _ => {}
                }
            }
        }
    }

    fn read_computed(&mut self, reader: &mut Reader, now: u64) {
        for (row, changed_at) in self.computed.iter_mut().zip(self.computed_at.iter_mut()) {
            for (value, at) in row.iter_mut().zip(changed_at.iter_mut()) {
                let next = reader.read_u16().unwrap_or(0);
                if next != *value && self.has_data {
                    *at = now;
                }
                *value = next;
            }
        }
    }

    fn read_phase(&mut self, reader: &mut Reader, now: u64) {
        if let (Some(phase), Some(left_ms)) = (reader.read_u8(), reader.read_u32()) {
            self.phase = phase.min(PHASE_STORM);
            self.phase_ends = if left_ms == 0 {
                0
            } else {
                now + u64::from(left_ms) * 1000
            };
        }
    }

    fn pump(&mut self, frame: &Frame, ui: &mut Ui, now: u64) {
        for (i, slider) in self.sliders.iter_mut().enumerate() {
            slider.pump(ui, Slot::Slider(i).index(), now);
        }
        for (i, toggle) in self.toggles.iter_mut().enumerate() {
            toggle.pump(ui, Slot::Toggle(i).index(), now);
        }
        self.title.pump(frame, ui, Slot::Text(0), now);
        self.playing.pump(frame, ui, Slot::Text(1), now);
        self.next_guest.pump(frame, ui, Slot::Text(2), now);
        self.notes.pump(frame, ui, Slot::Text(3), now);
        self.cues.pump(frame, ui, Slot::Text(4), now);
        for (row_index, row) in self.rows.iter_mut().enumerate() {
            row.segment.pump(
                frame,
                ui,
                Slot::Cell {
                    row: row_index,
                    column: 0,
                },
                now,
            );
            row.minutes.pump(
                frame,
                ui,
                Slot::Cell {
                    row: row_index,
                    column: 1,
                },
                now,
            );
            row.priority.pump(
                frame,
                ui,
                Slot::Cell {
                    row: row_index,
                    column: 2,
                },
                now,
            );
        }
    }

    fn remember_shown(&mut self) {
        self.title.remember_shown();
        self.playing.remember_shown();
        self.next_guest.remember_shown();
        self.notes.remember_shown();
        self.cues.remember_shown();
        for row in self.rows.iter_mut() {
            row.segment.remember_shown();
            row.minutes.remember_shown();
            row.priority.remember_shown();
        }
    }
}

struct Row {
    segment: TextSlot<32>,
    minutes: TextSlot<3>,
    priority: TextSlot<1>,
}

impl Row {
    const fn new() -> Row {
        Row {
            segment: TextSlot::new(),
            minutes: TextSlot::new(),
            priority: TextSlot::new(),
        }
    }
}

#[rustfmt::skip]
struct SliderSlot {
    value       : u16,
    shared      : u16,
    from        : u16,
    glide_start : u64,
    glide_us    : u64,
    last_remote : u64,
    last_send   : u64,
    is_dirty    : bool,
    action      : Action,
    reason      : Reason,
}

impl SliderSlot {
    const fn new() -> SliderSlot {
        SliderSlot {
            value: 0,
            shared: 0,
            from: 0,
            glide_start: 0,
            glide_us: 0,
            last_remote: 0,
            last_send: 0,
            is_dirty: false,
            action: Action::new(),
            reason: Reason::new(),
        }
    }

    fn calculate_shown(&self, now: u64) -> u16 {
        let elapsed = now.saturating_sub(self.glide_start);
        if self.glide_us == 0 || elapsed >= self.glide_us {
            return self.value;
        }
        let from = i64::from(self.from);
        let to = i64::from(self.value);
        (from + (to - from) * elapsed as i64 / self.glide_us as i64) as u16
    }

    fn is_gliding(&self, now: u64) -> bool {
        self.glide_us != 0 && now < self.glide_start + self.glide_us
    }

    fn apply_remote(&mut self, value: u16, is_dragged: bool, now: u64) {
        self.shared = value;
        if is_dragged || self.is_dirty || self.action.is_pending() {
            return;
        }
        self.glide_to(value, now);
    }

    fn glide_to(&mut self, value: u16, now: u64) {
        if value == self.value && !self.is_gliding(now) {
            return;
        }
        let since = now.saturating_sub(self.last_remote);
        self.from = self.calculate_shown(now);
        self.value = value;
        self.glide_start = now;
        self.glide_us = since.clamp(GLIDE_MIN_US, GLIDE_MAX_US);
        self.last_remote = now;
    }

    fn pump(&mut self, ui: &mut Ui, slot: u8, now: u64) {
        if take_outcome(&mut self.action, &mut self.reason, now).is_some() && !self.is_dirty {
            self.glide_to(self.shared, now);
        }
        if self.is_dirty && !self.action.is_pending() {
            let ready_at = self.last_send + SEND_GAP_US;
            if now < ready_at {
                ui.request_redraw_at(ready_at);
            } else if send_value(&mut self.action, ui, slot, &self.value.to_le_bytes()) {
                self.is_dirty = false;
                self.last_send = now;
            }
        }
        if self.is_gliding(now) {
            ui.request_redraw();
        }
    }
}

#[rustfmt::skip]
struct ToggleSlot {
    is_on    : bool,
    shared   : bool,
    is_dirty : bool,
    action   : Action,
    reason   : Reason,
}

impl ToggleSlot {
    const fn new() -> ToggleSlot {
        ToggleSlot {
            is_on: false,
            shared: false,
            is_dirty: false,
            action: Action::new(),
            reason: Reason::new(),
        }
    }

    fn apply_remote(&mut self, is_on: bool) {
        self.shared = is_on;
        if !self.is_dirty && !self.action.is_pending() {
            self.is_on = is_on;
        }
    }

    fn pump(&mut self, ui: &mut Ui, slot: u8, now: u64) {
        if take_outcome(&mut self.action, &mut self.reason, now).is_some() && !self.is_dirty {
            self.is_on = self.shared;
        }
        if self.is_dirty && !self.action.is_pending() && send_value(&mut self.action, ui, slot, &[u8::from(self.is_on)])
        {
            self.is_dirty = false;
        }
    }
}

struct TextMeta {
    is_dirty: bool,
    is_refused: bool,
    action: Action,
    reason: Reason,
}

impl TextMeta {
    const fn new() -> TextMeta {
        TextMeta {
            is_dirty: false,
            is_refused: false,
            action: Action::new(),
            reason: Reason::new(),
        }
    }

    fn reserve(&mut self) {
        self.action.set_buffer_bytes(ACTION_BUFFER_BYTES);
    }

    fn accepts_remote(&self) -> bool {
        !self.is_dirty && !self.is_refused && !self.action.is_pending()
    }

    fn pump(&mut self, frame: &Frame, ui: &mut Ui, slot: Slot, now: u64, current: &str) -> bool {
        let mut revert_to_shared = false;
        if let Some(is_ok) = take_outcome(&mut self.action, &mut self.reason, now) {
            self.is_refused = !is_ok;
            if is_ok && !self.is_dirty {
                revert_to_shared = true;
            }
        }
        let is_focused = frame.focused_id() == text_id(slot);
        if self.reason.is_shown(now) {
            if is_focused {
                self.reason.until = HELD;
            } else if self.reason.until == HELD || self.reason.until > now + BLUR_REASON_US {
                self.reason.until = now + BLUR_REASON_US;
            }
        }
        let is_idle = !self.is_dirty && !self.action.is_pending();
        if self.is_refused && is_idle && !is_focused {
            self.is_refused = false;
            revert_to_shared = true;
        }
        if self.is_dirty
            && !self.action.is_pending()
            && send_value(&mut self.action, ui, slot.index(), current.as_bytes())
        {
            self.is_dirty = false;
        }
        revert_to_shared
    }
}

struct TextSlot<const N: usize> {
    buf: TextBuffer<N>,
    shown: TextBuffer<N>,
    shared: TextBuffer<N>,
    meta: TextMeta,
}

impl<const N: usize> TextSlot<N> {
    const fn new() -> TextSlot<N> {
        TextSlot {
            buf: TextBuffer::new(),
            shown: TextBuffer::new(),
            shared: TextBuffer::new(),
            meta: TextMeta::new(),
        }
    }

    fn sync(&mut self, frame: &Frame, field_id: u64) {
        frame.sync_text(field_id, &mut self.buf);
        if self.buf.as_str() != self.shown.as_str() {
            self.meta.is_dirty = true;
        }
    }

    fn apply_remote(&mut self, text: &str) {
        self.shared.set(text);
        if self.meta.accepts_remote() {
            self.buf.set(text);
        }
    }

    fn pump(&mut self, frame: &Frame, ui: &mut Ui, slot: Slot, now: u64) {
        if self.meta.pump(frame, ui, slot, now, self.buf.as_str()) {
            self.buf.set(self.shared.as_str());
        }
    }

    fn remember_shown(&mut self) {
        if self.shown.as_str() != self.buf.as_str() {
            self.shown.set(self.buf.as_str());
        }
    }
}

impl TextSlot<3> {
    fn sync_digits(&mut self, frame: &Frame, field_id: u64) {
        frame.sync_text(field_id, &mut self.buf);
        if !self.buf.as_str().bytes().all(|b| b.is_ascii_digit()) {
            let mut digits = [0u8; 3];
            let mut len = 0;
            for byte in self.buf.as_str().bytes().filter(u8::is_ascii_digit) {
                digits[len] = byte;
                len += 1;
            }
            self.buf.set(core::str::from_utf8(&digits[..len]).unwrap_or(""));
        }
        if self.buf.as_str() != self.shown.as_str() {
            self.meta.is_dirty = true;
        }
    }
}

struct Reason {
    text: TextBuffer<REASON_BYTES>,
    until: u64,
}

impl Reason {
    const fn new() -> Reason {
        Reason {
            text: TextBuffer::new(),
            until: 0,
        }
    }

    fn show(&mut self, text: &str, now: u64) {
        self.text.set(text);
        self.until = now + REASON_US;
    }

    fn is_shown(&self, now: u64) -> bool {
        self.until > now
    }

    fn request_hide(&self, ui: &mut Ui, now: u64) {
        if self.until > now && self.until != HELD {
            ui.request_redraw_at(self.until);
        }
    }
}

#[derive(Clone, Copy)]
struct PhaseMotion {
    pulse_us: u64,
    pulse_px: u16,
    shake_us: u64,
    shake_px: u16,
}

enum ComputedText<'a> {
    Copy(&'a str),
    Permille(u16),
}

fn render(frame: &Frame, ui: &mut Ui, app: &mut App) {
    if let Some(palette) = frame.user_palette() {
        ui.palette = palette;
    }
    let now = frame.timestamp_us();
    if frame.is_first_frame() {
        init(app);
    }
    app.view.sync_input(frame);
    if !app.has_live {
        app.query.fetch(ui, frame.route());
        if !app.view.has_data
            && let Some(data) = app.query.data()
        {
            app.view.apply_message(data.bytes(), now, frame.pressed_id());
        }
    }
    keep_live(ui, app, now, frame.pressed_id());
    app.view.pump(frame, ui, now);
    write_page(ui, app, now);
    app.view.remember_shown();
}

fn keep_live(ui: &mut Ui, app: &mut App, now: u64, pressed_id: u64) {
    if app.live.is_ended() && app.retry_at != 0 && now >= app.retry_at {
        app.live.reconnect();
        app.query.invalidate();
        app.retry_at = 0;
    }
    app.live.open(ui, LIVE_PATH);
    while let Some(message) = app.live.next_message(ui) {
        match message {
            Ok(payload) => {
                app.has_live = true;
                app.was_live = true;
                app.view.apply_message(payload.bytes(), now, pressed_id);
            }
            Err(_) => break,
        }
    }
    let has_no_origin = matches!(
        app.live.error(),
        Some(NetError::Transport(TransportError::NoNetworkOrigin))
    );
    if app.live.is_ended() && !has_no_origin {
        app.has_live = false;
        if app.retry_at == 0 {
            app.retry_at = now + RECONNECT_US;
        }
        ui.request_redraw_at(app.retry_at);
    } else {
        if app.live.is_ended() {
            app.has_live = false;
        }
        app.retry_at = 0;
    }
}

#[cold]
#[inline(never)]
fn init(app: &mut App) {
    app.live.set_buffer_bytes(STREAM_BUFFER_BYTES);
    for slider in app.view.sliders.iter_mut() {
        slider.action.set_buffer_bytes(ACTION_BUFFER_BYTES);
    }
    for toggle in app.view.toggles.iter_mut() {
        toggle.action.set_buffer_bytes(ACTION_BUFFER_BYTES);
    }
    app.view.title.meta.reserve();
    app.view.playing.meta.reserve();
    app.view.next_guest.meta.reserve();
    app.view.notes.meta.reserve();
    app.view.cues.meta.reserve();
    for row in app.view.rows.iter_mut() {
        row.segment.meta.reserve();
        row.minutes.meta.reserve();
        row.priority.meta.reserve();
    }
}

fn take_outcome(action: &mut Action, reason: &mut Reason, now: u64) -> Option<bool> {
    let is_ok = action.take_completed()?.is_ok();
    if is_ok {
        reason.until = 0;
        return Some(true);
    }
    let body = action.error_body().and_then(|body| body.text());
    match body {
        Some(text) if !text.is_empty() => reason.show(text, now),
        _ => reason.show(describe_error(action.error()), now),
    }
    Some(false)
}

fn describe_error(error: Option<NetError>) -> &'static str {
    match error {
        Some(NetError::Transport(TransportError::RateLimited)) => "Not saved, too many writes",
        Some(NetError::Transport(TransportError::NoNetworkOrigin)) => {
            "Not saved, open the studio from its nak:// address"
        }
        Some(NetError::Transport(_)) => "Not saved, the connection failed",
        Some(NetError::App(_)) => "The server refused this value",
        Some(NetError::Cancelled) | None => "Not saved",
    }
}

fn send_value(action: &mut Action, ui: &mut Ui, slot: u8, value: &[u8]) -> bool {
    let mut body = [0u8; MAX_WRITE_BYTES];
    let len = value.len().min(MAX_WRITE_BYTES - 1);
    body[0] = slot;
    body[1..=len].copy_from_slice(&value[..len]);
    action.send(ui, WRITE_PATH, &body[..=len])
}

fn text_id(slot: Slot) -> u64 {
    match slot {
        Slot::Cell { .. } => item_id(CELL_ID_NAME, u32::from(slot.index())),
        _ => item_id(TEXT_ID_NAME, u32::from(slot.index())),
    }
}

fn write_page(ui: &mut Ui, app: &mut App, now: u64) {
    let root = ui.style_page().pad(24).gap(16);
    let is_lost = app.was_live && !app.has_live;
    let load_error = app.query.error().or_else(|| app.live.error());
    let view = &mut app.view;
    ui.container(root, |ui| {
        write_header(ui, view, is_lost, load_error, now);
        let cards = Style::new().row().wrap().gap(16).expand_w();
        let card = ui.style_panel().pad(16).gap(12);
        ui.container(Style::new().gap(16), |ui| {
            ui.container(cards, |ui| {
                ui.container(card.expand_w().expand_h(), |ui| write_mixer(ui, view, now));
                ui.container(card.expand_h(), |ui| write_switches(ui, view, now));
            });
            ui.container(cards, |ui| {
                ui.container(card, |ui| write_texts(ui, view, now));
                ui.container(card, |ui| write_rundown(ui, view, now));
            });
        });
    });
}

fn write_header(ui: &mut Ui, view: &View, is_lost: bool, load_error: Option<NetError>, now: u64) {
    ui.row(Style::new().baseline_cross().gap(16).expand_w().wrap(), |ui| {
        ui.text(Style::new().font_size(24).bold(), "Stream studio");
        write_visitors(ui, view, is_lost);
        let status = match (is_lost, view.has_data, load_error) {
            (true, _, _) => "Reconnecting to the live studio",
            (false, true, _) => "",
            (false, false, Some(NetError::Transport(TransportError::NoNetworkOrigin))) => {
                "Offline preview, run studio-server for live sync"
            }
            (false, false, Some(NetError::Transport(TransportError::NotFound))) => {
                "Studio routes missing, serve with studio-server"
            }
            (false, false, Some(_)) => "Connection failed, retrying",
            (false, false, None) => "Connecting to the studio",
        };
        if !status.is_empty() {
            ui.text(ui.style_text_muted(), status);
        }
    });
    ui.text(Style::new().wrap().max_w(INVITE_MAX_W), INVITE_TEXT);
    ui.row(Style::new().center_cross().gap(12).expand_w().wrap(), |ui| {
        ui.text(Style::new().bold(), "Chaos Bot");
        if view.has_data {
            write_phase_word(ui, view, now);
            write_countdown(ui, view, now);
        } else {
            ui.text(ui.style_text_muted(), "offline");
        }
        ui.icon_tooltip(icon::INFO, BOT_INFO_TEXT);
    });
    ui.row(Style::new().expand_w().h(REASON_LINE_H).center_cross(), |ui| {
        if !view.bot_refused.is_shown(now) {
            return;
        }
        view.bot_refused.request_hide(ui, now);
        let danger = ui.palette.danger;
        let name = slot_name(view.bot_slot);
        ui.text(
            Style::new().text_color(danger).expand_w().ellipsis().tooltip_when_cut(),
            (
                "Filter refused a bot write to ",
                name,
                ": ",
                view.bot_refused.text.as_str(),
            ),
        );
    });
}

fn write_visitors(ui: &mut Ui, view: &View, is_lost: bool) {
    let color = if !view.has_data {
        ui.palette.text_muted
    } else if is_lost {
        ui.palette.warning
    } else {
        ui.palette.success
    };
    let dot = Style::new()
        .w(VISITOR_DOT)
        .h(VISITOR_DOT)
        .radius(VISITOR_DOT / 2)
        .bg(color);
    let row = Style::new().baseline_cross().gap(8);
    let row = if view.has_data { row.w(VISITORS_W) } else { row };
    ui.row(row, |ui| {
        ui.element(dot);
        if view.has_data {
            ui.text(Style::new().bold(), (view.visitors.max(1) as u32, " connected"));
        }
    });
    ui.tooltip("Visitors with the studio open right now");
}

fn write_phase_word(ui: &mut Ui, view: &View, now: u64) {
    let motion = PHASE_MOTION[usize::from(view.phase)];
    let color = match view.phase {
        PHASE_CALM => ui.palette.success,
        PHASE_ANGRY => ui.palette.warning,
        PHASE_STORM => STORM_COLOR,
        _ => ui.palette.danger,
    };
    let (grow, next_pulse) = step_wave(now, motion.pulse_us, motion.pulse_px);
    let (shake, next_shake) = step_wave(now, motion.shake_us, 2 * motion.shake_px);
    let dx = i32::from(shake) - i32::from(motion.shake_px);
    let size = PHASE_FONT + grow;
    let box_style = Style::new().w(PHASE_W).h(PHASE_H).center_cross().center_main();
    ui.row(box_style, |ui| {
        let word = Style::new().bold().font_size(size).text_color(color);
        if dx == 0 {
            ui.text(word, PHASE_NAMES[usize::from(view.phase)]);
        } else {
            ui.text(word.offset(dx, 0), PHASE_NAMES[usize::from(view.phase)]);
        }
    });
    if view.has_data {
        let next_step = match (next_pulse, next_shake) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        if let Some(next_us) = next_step {
            ui.request_redraw_at(next_us);
        }
    }
}

fn step_wave(now: u64, period_us: u64, height: u16) -> (u16, Option<u64>) {
    if period_us == 0 || height == 0 {
        return (0, None);
    }
    let h = u64::from(height);
    let steps = 2 * h;
    let phase = now % period_us;
    let index = phase * steps / period_us;
    let value = if index <= h { index } else { steps - index };
    let next_phase = ((index + 1) * period_us).div_ceil(steps).max(phase + 1);
    (value as u16, Some(now - phase + next_phase))
}

fn write_countdown(ui: &mut Ui, view: &View, now: u64) {
    ui.row(Style::new().w(COUNTDOWN_W), |ui| {
        if !view.has_data {
            return;
        }
        if view.phase_ends == 0 {
            ui.text(ui.style_text_muted(), "pinned");
            return;
        }
        let next = PHASE_NAMES[usize::from((view.phase + 1) % CYCLE_PHASE_COUNT)];
        let left = view.phase_ends.saturating_sub(now);
        let seconds = left.div_ceil(SECOND_US);
        if left > 0 {
            ui.request_redraw_at(view.phase_ends - (seconds - 1) * SECOND_US);
        }
        ui.text(Style::new(), (next, " in ", seconds as u32, " s"));
    });
}

fn write_mixer(ui: &mut Ui, view: &mut View, now: u64) {
    ui.text(Style::new().bold(), "Mixer");
    for (i, slider) in view.sliders.iter().enumerate() {
        let mut shown = slider.calculate_shown(now);
        ui.row(
            Style::new().h(CONTROL_ROW_H).center_cross().gap(MIXER_GAP).expand_w(),
            |ui| {
                ui.text(Style::new().w(LABEL_W), SLIDER_NAMES[i]);
                ui.container(Style::new().w(SLIDER_W).expand_w(), |ui| {
                    ui.slider(item_id(SLIDER_ID_NAME, i as u32), &mut shown);
                });
                ui.row(Style::new().w(VALUE_W).end_main(), |ui| {
                    ui.text(Style::new(), ((shown / 10) as u32, '.', (shown % 10) as u32, " %"));
                });
            },
        );
    }
    let shown = view
        .sliders
        .iter()
        .enumerate()
        .find(|(_, slider)| slider.reason.is_shown(now));
    let width = LABEL_W + SLIDER_W + VALUE_W + 2 * MIXER_GAP;
    write_reason_line(
        ui,
        shown.map(|(i, slider)| (SLIDER_NAMES[i], &slider.reason)),
        Style::new().w(width),
        now,
    );
}

fn write_switches(ui: &mut Ui, view: &mut View, now: u64) {
    ui.text(Style::new().bold(), "Switches");
    ui.row(Style::new().gap(SWITCH_COLUMN_GAP), |ui| {
        for (column_index, toggles) in view.toggles.chunks(SWITCH_COLUMN_ROWS).enumerate() {
            ui.container(Style::new().gap(MIXER_GAP), |ui| {
                for (row_index, toggle) in toggles.iter().enumerate() {
                    let i = column_index * SWITCH_COLUMN_ROWS + row_index;
                    ui.row(Style::new().h(CONTROL_ROW_H).center_cross(), |ui| {
                        ui.toggle(item_id(TOGGLE_ID_NAME, i as u32), TOGGLE_NAMES[i], toggle.is_on);
                    });
                }
            });
        }
    });
    let shown = view
        .toggles
        .iter()
        .enumerate()
        .find(|(_, toggle)| toggle.reason.is_shown(now));
    write_reason_line(
        ui,
        shown.map(|(i, toggle)| (TOGGLE_NAMES[i], &toggle.reason)),
        Style::new().w(SWITCHES_REASON_W),
        now,
    );
}

fn write_texts(ui: &mut Ui, view: &mut View, now: u64) {
    ui.text(Style::new().bold(), "On screen");
    write_text_row(ui, &mut view.title.buf, 0);
    write_text_row(ui, &mut view.playing.buf, 1);
    write_text_row(ui, &mut view.next_guest.buf, 2);
    write_text_row(ui, &mut view.notes.buf, 3);
    write_text_row(ui, &mut view.cues.buf, 4);
    let reasons = [
        &view.title.meta.reason,
        &view.playing.meta.reason,
        &view.next_guest.meta.reason,
        &view.notes.meta.reason,
        &view.cues.meta.reason,
    ];
    let shown = reasons.into_iter().enumerate().find(|(_, reason)| reason.is_shown(now));
    let width = LABEL_W + TEXT_GAP + FIELD_W;
    write_reason_line(
        ui,
        shown.map(|(i, reason)| (TEXT_NAMES[i], reason)),
        Style::new().w(width),
        now,
    );
}

fn prepare_text_row(ui: &Ui, index: usize) -> (Style, Style) {
    let which = Slot::Text(index);
    let is_area = index >= 3;
    let row = if is_area {
        Style::new()
    } else {
        Style::new().center_cross()
    };
    let input = if is_area {
        ui.style_text_area(text_id(which)).w(FIELD_W).h(NOTES_H)
    } else {
        ui.style_text_field(text_id(which)).w(FIELD_W)
    };
    (row.gap(TEXT_GAP), input)
}

fn write_text_row<const N: usize>(ui: &mut Ui, buf: &mut TextBuffer<N>, index: usize) {
    let (row, style) = prepare_text_row(ui, index);
    ui.row(row, |ui| {
        ui.text(Style::new().w(LABEL_W), TEXT_NAMES[index]);
        ui.text_input(style, buf, TEXT_PLACEHOLDERS[index]);
    });
}

fn write_rundown(ui: &mut Ui, view: &mut View, now: u64) {
    let table_w = COLUMN_W.iter().sum::<u16>() + CELL_GAP * (COLUMN_W.len() as u16 - 1);
    ui.text(Style::new().bold(), "Rundown");
    ui.text(ui.style_text_muted().wrap().max_w(table_w), RUNDOWN_TEXT);
    ui.row(Style::new().gap(CELL_GAP), |ui| {
        let header = ui.style_text_muted().bold();
        for (name, width) in EDIT_COLUMN_NAMES.iter().zip(COLUMN_W) {
            ui.text(header.w(width), *name);
        }
        for (name, width) in COMPUTED_COLUMN_NAMES.iter().zip(&COLUMN_W[EDIT_COLUMN_NAMES.len()..]) {
            ui.text(header.italic().w(*width).pad_left(COMPUTED_PAD), ("= ", *name));
        }
    });
    ui.container(Style::new(), |ui| write_rundown_rows(ui, view, table_w, now));
}

fn write_rundown_rows(ui: &mut Ui, view: &mut View, table_w: u16, now: u64) {
    for (row_index, row) in view.rows.iter_mut().enumerate() {
        let computed = view.computed[row_index];
        let changed_at = view.computed_at[row_index];
        ui.container(Style::new().gap(2), |ui| {
            ui.row(Style::new().center_cross().gap(CELL_GAP), |ui| {
                let seg_style = cell_style(ui, row_index, 0);
                ui.text_input(seg_style, &mut row.segment.buf, "Segment");
                let min_style = cell_style(ui, row_index, 1);
                ui.text_input(min_style, &mut row.minutes.buf, "0");
                let pri_style = cell_style(ui, row_index, 2);
                ui.text_input(pri_style, &mut row.priority.buf, "1");
                let mut clock = [0u8; 5];
                let starts = format_clock(computed[0], &mut clock);
                write_computed(ui, ComputedText::Copy(starts), 3, changed_at[0], now);
                let ends = format_clock(computed[1], &mut clock);
                write_computed(ui, ComputedText::Copy(ends), 4, changed_at[1], now);
                write_computed(ui, ComputedText::Permille(computed[2]), 5, changed_at[2], now);
            });
            let reasons = [
                &row.segment.meta.reason,
                &row.minutes.meta.reason,
                &row.priority.meta.reason,
            ];
            let shown = reasons.into_iter().enumerate().find(|(_, reason)| reason.is_shown(now));
            write_reason_line(
                ui,
                shown.map(|(column, reason)| (EDIT_COLUMN_NAMES[column], reason)),
                Style::new().w(table_w),
                now,
            );
        });
    }
}

fn cell_style(ui: &Ui, row: usize, column: usize) -> Style {
    ui.style_text_field(text_id(Slot::Cell { row, column }))
        .w(COLUMN_W[column])
}

fn write_computed(ui: &mut Ui, text: ComputedText, column: usize, changed_at: u64, now: u64) {
    let since = now.saturating_sub(changed_at);
    let alpha = if changed_at == 0 || since >= FLASH_US {
        COMPUTED_BG_ALPHA
    } else {
        ui.request_redraw();
        let fade = (FLASH_US - since) * u64::from(FLASH_ALPHA - COMPUTED_BG_ALPHA) / FLASH_US;
        COMPUTED_BG_ALPHA + fade as u8
    };
    let primary = ui.palette.primary;
    let muted = ui.palette.text_muted;
    let cell = Style::new()
        .row()
        .center_cross()
        .w(COLUMN_W[column])
        .h(COMPUTED_H)
        .pad_left(COMPUTED_PAD)
        .radius(4)
        .bg(with_alpha(primary, alpha));
    ui.row(cell, |ui| {
        ui.text(Style::new().text_color(muted), "= ");
        match text {
            ComputedText::Copy(value) => ui.text_copy(Style::new().bold(), value),
            ComputedText::Permille(share) => {
                let share = u32::from(share);
                ui.text(Style::new().bold(), (share / 10, '.', share % 10, " %"));
            }
        }
    });
}

fn write_reason_line(ui: &mut Ui, shown: Option<(&str, &Reason)>, size: Style, now: u64) {
    ui.row(size.h(REASON_LINE_H).center_cross().gap(8), |ui| {
        let Some((name, reason)) = shown else { return };
        reason.request_hide(ui, now);
        let danger = ui.palette.danger;
        ui.text(Style::new().bold().text_color(danger), name);
        ui.text(
            Style::new().text_color(danger).expand_w().ellipsis().tooltip_when_cut(),
            &reason.text,
        );
    });
}

fn slot_name(slot_index: u8) -> &'static str {
    match Slot::from_index(slot_index) {
        Some(Slot::Slider(i)) => SLIDER_NAMES[i],
        Some(Slot::Toggle(i)) => TOGGLE_NAMES[i],
        Some(Slot::Text(i)) => TEXT_NAMES[i],
        Some(Slot::Cell { column, .. }) => EDIT_COLUMN_NAMES[column],
        None => "a field",
    }
}

nak_main!(
    render,
    state: App = App {
        query: Query::new(),
        live: Stream::new(),
        has_live: false,
        was_live: false,
        retry_at: 0,
        view: View::new(),
    },
    title = "Studio",
    description = "A shared control studio for a live stream, edited live by everyone who opens it.",
    heap_size = 2 * MIB,
    prefetch_route = true,
);
