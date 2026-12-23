//! Per-View guest input queue and Frame Arena input-region writer. Packs pending text edits, watched boxes, the current
//! route, request completions, queued input events, the palette of the theme for apps, the right click and held scancodes
//! at the top of the Frame Arena before `render()`.
#![forbid(unsafe_code)]

use std::array;
use std::collections::VecDeque;
use std::mem;

use crate::theme::{PALETTE_SLOTS, Theme};
use crate::view::GuestNet;
use nak_abi::ABI_VERSION;
use nak_abi::event::{
    DismissedEvent, EVENT_DISMISSED, EVENT_ENVIRONMENT, EVENT_KEY_DOWN, EVENT_KEY_UP, EVENT_POINTER,
    EVENT_TEXT_COMMITTED, EVENT_VALUE_CHANGED, EVENT_WHEEL, EnvironmentEvent, InputEvent, KeyEvent,
    POINTER_ACTION_DOWN, POINTER_ACTION_MOVE, POINTER_ACTION_UP, PointerEvent, TextCommittedEvent, ValueEvent,
    WheelEvent,
};
use nak_abi::frame::{
    FRAME_INPUT_RIGHT_CLICK, FRAME_INPUT_USER_PALETTE, FrameContext, HOST_INPUT_ALIGN, RightClickInput, TextSplice,
    UserPaletteInput, WatchEntry,
};
use nak_abi::queue::Cqe;
use nak_abi::wire::MAX_ROUTE_BYTES;
use nak_ui::TextSpliceInput;

const CQE_BYTES: u32 = size_of::<Cqe>() as u32;
const EVENT_BYTES: u32 = size_of::<InputEvent>() as u32;
const RIGHT_CLICK_BYTES: u32 = size_of::<RightClickInput>() as u32;
const SPLICE_BYTES: u32 = size_of::<TextSplice>() as u32;
const USER_PALETTE_BYTES: u32 = size_of::<UserPaletteInput>() as u32;
const WATCH_ENTRY_BYTES: u32 = size_of::<WatchEntry>() as u32;
const MIN_EVENT_ROOM: u32 = 1024;
const MAX_WRITEBACK_BYTES_PER_FRAME: usize = 4 * 1024 * 1024;

/// A queued `Cqe` paired with any response body to copy to `recv_offset` when delivered to the guest.
#[rustfmt::skip]
pub struct Completion {
    pub cqe           : Cqe,
    pub recv_offset   : u32,
    /// Monotonic `RequestLog` row id for this call, or `0` when unlogged.
    pub request_id    : u64,
    pub body          : Vec<u8>,
    /// Whether the body belongs to a stream, whose bytes stay out of the unary budget of `GuestNet`.
    pub from_stream   : bool,
    /// The stream of a result that a read hands out, also on its last result whose `cqe.handle` is `0`, else `0`. A
    /// cancel or a close of the stream sets it to `0`.
    pub stream_handle : u32,
}

/// The locale, the time zone and the display preferences of the user, which the first frame of every guest receives.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostEnvironment {
    pub locale: String,
    pub utc_offset_minutes: i16,
    pub env_flags: u16,
}

/// The events of one View that wait for its next `render()`, oldest first, and what every frame carries, the scancodes it
/// holds down, its right click and its theme.
#[derive(Default)]
pub struct InputQueue {
    /// The ids of the right click, which every frame carries while one is other than 0. The first frame that carries
    /// `right_clicked_id` clears it.
    pub right_click: RightClickInput,
    /// The theme the guest shows in, `None` while it keeps the colors of its author.
    pub app_theme: Option<&'static Theme>,
    events: VecDeque<QueuedEvent>,
    scancodes_down: [u64; 4],
}

impl InputQueue {
    /// Queues a press of the key at `scancode` and marks it held, or a repeat of a key this View holds, and returns whether
    /// it queued one.
    pub fn press_key(&mut self, scancode: u8, logical_key: u32, is_repeat: bool, modifiers: u16) -> bool {
        let word = &mut self.scancodes_down[usize::from(scancode / 64)];
        let bit = 1 << (scancode % 64);
        if is_repeat && *word & bit == 0 {
            return false;
        }
        *word |= bit;
        let key = KeyEvent {
            scancode: scancode.into(),
            repeat: is_repeat.into(),
            logical_key,
            ..KeyEvent::default()
        };
        self.push(EVENT_KEY_DOWN, modifiers, bytemuck::cast(key), String::new(), true);
        true
    }

    /// Queues the release of the key at `scancode` when this View holds it, and returns whether it did.
    pub fn release_key(&mut self, scancode: u8, modifiers: u16) -> bool {
        let word = &mut self.scancodes_down[usize::from(scancode / 64)];
        let bit = 1 << (scancode % 64);
        if *word & bit == 0 {
            return false;
        }
        *word &= !bit;
        self.push_key_up(scancode, modifiers);
        true
    }

    /// Queues a release of every key this View holds, and returns whether it held any.
    pub fn release_all_keys(&mut self, modifiers: u16) -> bool {
        let held = mem::take(&mut self.scancodes_down);
        for scancode in 0..=u8::MAX {
            if (held[usize::from(scancode / 64)] >> (scancode % 64)) & 1 != 0 {
                self.push_key_up(scancode, modifiers);
            }
        }
        held != [0; 4]
    }

    /// Queues `text` with its control characters dropped, and returns whether any character was left.
    pub fn push_text(&mut self, text: &str, modifiers: u16) -> bool {
        let text: String = text.chars().filter(|ch| !ch.is_control()).collect();
        if text.is_empty() {
            return false;
        }
        self.push(EVENT_TEXT_COMMITTED, modifiers, [0; 7], text, true);
        true
    }

    /// Queues a pointer event, and joins a move to a move right before it with the same pointer, buttons and keys. An event
    /// that does not wake the guest goes with the next `render()` another event or a redraw runs.
    pub fn push_pointer(&mut self, pointer: PointerEvent, modifiers: u16, wakes: bool) {
        if pointer.action == POINTER_ACTION_MOVE
            && let Some(last) = self.events.back_mut()
            && last.event.modifiers == modifiers
            && let Some(mut joined) = last.event.pointer()
            && joined.action == POINTER_ACTION_MOVE
            && [
                joined.pointer_id,
                u16::from(joined.pointer_kind),
                u16::from(joined.buttons),
            ] == [
                pointer.pointer_id,
                u16::from(pointer.pointer_kind),
                u16::from(pointer.buttons),
            ]
        {
            joined.x_subpx = pointer.x_subpx;
            joined.y_subpx = pointer.y_subpx;
            joined.delta_x_subpx = joined.delta_x_subpx.saturating_add(pointer.delta_x_subpx);
            joined.delta_y_subpx = joined.delta_y_subpx.saturating_add(pointer.delta_y_subpx);
            last.event.payload = bytemuck::cast(joined);
            last.wakes |= wakes;
            return;
        }
        let payload = bytemuck::cast(pointer);
        self.push(EVENT_POINTER, modifiers, payload, String::new(), wakes);
    }

    pub fn push_wheel(&mut self, wheel: WheelEvent, modifiers: u16) {
        let payload = bytemuck::cast(wheel);
        self.push(EVENT_WHEEL, modifiers, payload, String::new(), true);
    }

    /// Puts the environment ahead of every queued event, for the first frame of a guest, and drops an environment that
    /// waits.
    pub fn push_environment_first(&mut self, environment: &HostEnvironment) {
        self.events.retain(|queued| queued.event.kind != EVENT_ENVIRONMENT);
        self.events.push_front(build_environment_event(environment));
    }

    /// Puts one waking `EVENT_DISMISSED` for each id ahead of every queued event, in the order of `ids`, so the events of
    /// the top layers a press closed never wait behind the events of that press.
    pub fn push_dismissed(&mut self, ids: impl IntoIterator<Item = u64, IntoIter: DoubleEndedIterator>) {
        for id in ids.into_iter().rev() {
            let payload = DismissedEvent {
                id_low: id as u32,
                id_high: (id >> 32) as u32,
                ..DismissedEvent::default()
            };
            self.events.push_front(QueuedEvent {
                event: InputEvent {
                    kind: EVENT_DISMISSED,
                    modifiers: 0,
                    payload: bytemuck::cast(payload),
                },
                text: String::new(),
                wakes: true,
            });
        }
    }

    /// Queues a change of the environment in the place of an environment that waits, or after the queued events.
    // @INVARIANT A queue holds one environment at most, so a guest that runs rarely reads only the latest one
    pub fn push_environment(&mut self, environment: &HostEnvironment) {
        let queued = build_environment_event(environment);
        let waiting = (self.events.iter_mut()).find(|waiting| waiting.event.kind == EVENT_ENVIRONMENT);
        match waiting {
            Some(waiting) => *waiting = queued,
            None => self.events.push_back(queued),
        }
    }

    pub fn find_value(&self, id: u64) -> Option<u32> {
        let mut values = self.events.iter().filter_map(|waiting| waiting.event.value_changed());
        values.find(|waiting| waiting.id() == id).map(|waiting| waiting.value)
    }

    // @INVARIANT A queue holds one value for a control at most, so a guest takes the first one it finds
    pub fn push_value(&mut self, id: u64, value: u32, modifiers: u16) {
        let change = ValueEvent {
            id_low: id as u32,
            id_high: (id >> 32) as u32,
            value,
            ..ValueEvent::default()
        };
        let queued = QueuedEvent {
            event: InputEvent {
                kind: EVENT_VALUE_CHANGED,
                modifiers,
                payload: bytemuck::cast(change),
            },
            text: String::new(),
            wakes: true,
        };
        let is_of_control = |event: &InputEvent| event.value_changed().is_some_and(|waiting| waiting.id() == id);
        match self.events.iter_mut().find(|waiting| is_of_control(&waiting.event)) {
            Some(waiting) => *waiting = queued,
            None => self.events.push_back(queued),
        }
    }

    /// Whether an event waits that runs the guest by itself.
    pub fn has_waking_events(&self) -> bool {
        self.events.iter().any(|queued| queued.wakes)
    }

    fn push_key_up(&mut self, scancode: u8, modifiers: u16) {
        let key = KeyEvent {
            scancode: scancode.into(),
            ..KeyEvent::default()
        };
        self.push(EVENT_KEY_UP, modifiers, bytemuck::cast(key), String::new(), true);
    }

    fn push(&mut self, kind: u16, modifiers: u16, payload: [u32; 7], text: String, wakes: bool) {
        self.events.push_back(QueuedEvent {
            event: InputEvent {
                kind,
                modifiers,
                payload,
            },
            text,
            wakes,
        });
    }
}

/// The most bytes a splice inserts in one frame with an input region of `budget` bytes, `watch_count` watch entries and a
/// route of `route_len` bytes, so `MIN_EVENT_ROOM` bytes stay for the events and a `UserPaletteInput` and a
/// `RightClickInput` fit.
pub fn calculate_max_inserted(budget: u32, watch_count: usize, route_len: usize) -> usize {
    let route_bytes = (route_len as u32).next_multiple_of(HOST_INPUT_ALIGN);
    let taken = SPLICE_BYTES
        + WATCH_ENTRY_BYTES * watch_count as u32
        + route_bytes
        + MIN_EVENT_ROOM
        + USER_PALETTE_BYTES
        + RIGHT_CLICK_BYTES;
    let room = budget.saturating_sub(taken);
    (room & !(HOST_INPUT_ALIGN - 1)) as usize
}

/// Writes one frame's input region into `out` and populates `context`. Packs `splice`, `watches`, and `route`, then
/// drains the oldest `completions` into at most half of the remaining budget, followed by as many queued events (with
/// their text payloads) as fit `budget`, plus the View's held scancodes. Drained completions with non-empty bodies move
/// into `writes`, the first one whatever its size and the rest up to `MAX_WRITEBACK_BYTES_PER_FRAME`. Unsent completions
/// and events stay queued in order for the next frame, and oversized committed text splits on a UTF-8 character boundary.
/// The palette of `InputQueue::app_theme` comes after them. The `RightClickInput` of `queue` ends the region while one of
/// its ids is other than 0. Returns whether the region carries a key, a press or release of a pointer button or a right
/// click.
// @INVARIANT `splice`, `watches` and `route` fit `budget`, and every block starts 8-byte aligned, so the region ends at the
// end of the Frame Arena. `calculate_max_inserted` leaves `MIN_EVENT_ROOM` after them, so 16 completions fit every frame
pub fn write_input_region(
    splice: Option<&TextSpliceInput<'_>>,
    watches: &[WatchEntry],
    route: &str,
    net: Option<&mut GuestNet>,
    writes: &mut Vec<Completion>,
    queue: &mut InputQueue,
    budget: u32,
    arena_end: u32,
    context: &mut FrameContext,
    out: &mut Vec<u8>,
) -> bool {
    out.clear();
    debug_assert!(route.len() <= MAX_ROUTE_BYTES, "the route fits its budget");
    let right_click = queue.right_click;
    let right_click_bytes = if right_click == RightClickInput::default() {
        0
    } else {
        RIGHT_CLICK_BYTES
    };
    let tail_bytes = queue.app_theme.map_or(0, |_| USER_PALETTE_BYTES) + right_click_bytes;
    let budget = budget.saturating_sub(tail_bytes);
    let splice_bytes = splice.map_or(0, |input| calculate_splice_bytes(input.inserted.len()));
    let watch_bytes = WATCH_ENTRY_BYTES * watches.len() as u32;
    let route_bytes = (route.len() as u32).next_multiple_of(HOST_INPUT_ALIGN);
    let fixed_bytes = splice_bytes + watch_bytes + route_bytes;
    debug_assert!(
        fixed_bytes <= budget,
        "the splice, the watches and the route fit the input region"
    );
    let cqe_room = budget.saturating_sub(fixed_bytes) / 2;
    let cqe_count = net.as_deref().map_or(0, |net| {
        count_drained_completions(net.completions(), (cqe_room / CQE_BYTES) as usize)
    });
    let head_bytes = fixed_bytes + CQE_BYTES * cqe_count;
    let mut events = Vec::new();
    let mut text_bytes = 0;
    loop {
        let taken = head_bytes + EVENT_BYTES * (events.len() as u32 + 1) + text_bytes;
        let Some(room) = budget.checked_sub(taken) else {
            break;
        };
        if let Some(queued) = queue.events.pop_front_if(|queued| queued.text.len() as u32 <= room) {
            text_bytes += queued.text.len() as u32;
            events.push(queued);
            continue;
        }
        if let Some(queued) = queue.events.front_mut() {
            let cut = queued.text.floor_char_boundary(room as usize);
            if cut > 0 && queued.event.kind == EVENT_TEXT_COMMITTED {
                let rest = queued.text.split_off(cut);
                let part = mem::replace(&mut queued.text, rest);
                text_bytes += part.len() as u32;
                events.push(QueuedEvent {
                    event: queued.event,
                    text: part,
                    wakes: queued.wakes,
                });
            }
        }
        break;
    }
    let event_bytes = EVENT_BYTES * events.len() as u32;
    let total = head_bytes + event_bytes + text_bytes.next_multiple_of(HOST_INPUT_ALIGN) + tail_bytes;
    let input_base = arena_end - total;
    if let Some(input) = splice {
        out.extend_from_slice(bytemuck::bytes_of(&input.splice));
        out.extend_from_slice(input.inserted.as_bytes());
        out.resize(splice_bytes as usize, 0);
    }
    out.extend_from_slice(bytemuck::cast_slice(watches));
    out.extend_from_slice(route.as_bytes());
    out.resize(fixed_bytes as usize, 0);
    if let Some(net) = net {
        net.drain_completions(cqe_count as usize, |completion| {
            out.extend_from_slice(bytemuck::bytes_of(&completion.cqe));
            if !completion.body.is_empty() {
                writes.push(completion);
            }
        });
    }
    let events_offset = input_base + head_bytes;
    let mut text_offset = events_offset + event_bytes;
    for queued in &events {
        let mut event = queued.event;
        let text_len = queued.text.len() as u32;
        let offset = if text_len == 0 { 0 } else { text_offset };
        text_offset += text_len;
        if event.kind == EVENT_TEXT_COMMITTED {
            event.payload = bytemuck::cast(TextCommittedEvent {
                text_offset: offset,
                text_len,
                ..TextCommittedEvent::default()
            });
        } else if let Some(mut environment) = event.environment() {
            environment.locale_offset = offset;
            environment.locale_len = text_len;
            event.payload = bytemuck::cast(environment);
        }
        out.extend_from_slice(bytemuck::bytes_of(&event));
    }
    for queued in &events {
        out.extend_from_slice(queued.text.as_bytes());
    }
    out.resize((total - tail_bytes) as usize, 0);
    if let Some(theme) = queue.app_theme {
        let colors = theme.list_colors();
        out.extend_from_slice(bytemuck::bytes_of(&UserPaletteInput {
            colors: array::from_fn(|slot| colors[slot].1),
            count: PALETTE_SLOTS as u32,
        }));
        context.input_flags |= FRAME_INPUT_USER_PALETTE;
    }
    if right_click_bytes != 0 {
        out.extend_from_slice(bytemuck::bytes_of(&right_click));
        context.input_flags |= FRAME_INPUT_RIGHT_CLICK;
        queue.right_click.right_clicked_id = 0;
    }
    context.watch_offset = if watches.is_empty() {
        0
    } else {
        input_base + splice_bytes
    };
    context.watch_count = watches.len() as u32;
    context.route_offset = if route.is_empty() {
        0
    } else {
        input_base + splice_bytes + watch_bytes
    };
    context.route_len = route.len() as u32;
    context.cqe_offset = if cqe_count == 0 { 0 } else { input_base + fixed_bytes };
    context.cqe_count = cqe_count;
    context.events_offset = if events.is_empty() { 0 } else { events_offset };
    context.events_count = events.len() as u32;
    context.scancodes_down = queue.scancodes_down;
    right_click.right_clicked_id != 0 || events.iter().any(|queued| is_key_or_button(&queued.event))
}

// The first completion goes whatever its size, so a single 16 MiB answer reaches the guest in one frame
fn count_drained_completions(completions: &VecDeque<Completion>, max_count: usize) -> u32 {
    let mut written = 0;
    let mut count = 0;
    for completion in completions.iter().take(max_count) {
        written += completion.body.len();
        if count > 0 && written > MAX_WRITEBACK_BYTES_PER_FRAME {
            break;
        }
        count += 1;
    }
    count as u32
}

fn is_key_or_button(event: &InputEvent) -> bool {
    match event.kind {
        EVENT_KEY_DOWN | EVENT_KEY_UP => true,
        EVENT_POINTER => event
            .pointer()
            .is_some_and(|pointer| matches!(pointer.action, POINTER_ACTION_DOWN | POINTER_ACTION_UP)),
        _ => false,
    }
}

struct QueuedEvent {
    event: InputEvent,
    text: String,
    wakes: bool,
}

const fn calculate_splice_bytes(inserted_len: usize) -> u32 {
    SPLICE_BYTES + (inserted_len as u32).next_multiple_of(HOST_INPUT_ALIGN)
}

fn build_environment_event(environment: &HostEnvironment) -> QueuedEvent {
    let payload = EnvironmentEvent {
        utc_offset_minutes: environment.utc_offset_minutes,
        env_flags: environment.env_flags,
        host_abi_version: ABI_VERSION,
        ..EnvironmentEvent::default()
    };
    QueuedEvent {
        event: InputEvent {
            kind: EVENT_ENVIRONMENT,
            modifiers: 0,
            payload: bytemuck::cast(payload),
        },
        text: environment.locale.clone(),
        wakes: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::MOCHA;
    use crate::view::tests::read_pod_array;
    use nak_abi::event::{POINTER_ACTION_DOWN, POINTER_BUTTON_PRIMARY};
    use nak_abi::frame::{MAX_HOST_INPUT_DIVISOR, calculate_max_watch_entries};
    use nak_abi::key;
    use nak_abi::nak_file::MIN_FRAME_ARENA_BYTES;

    const ARENA_END: u32 = 0x0010_0000;
    const BUDGET: u32 = 256;

    // Catches moves that pile up one event each, a join across a press or across other keys held, and deltas that wrap.
    #[test]
    fn a_move_joins_the_move_right_before_it_and_nothing_else() {
        let mut queue = InputQueue::default();
        let moving = |delta_x, buttons| PointerEvent {
            x_subpx: delta_x,
            delta_x_subpx: delta_x,
            buttons,
            ..PointerEvent::default()
        };
        queue.push_pointer(moving(i32::MAX, 0), 0, false);
        queue.push_pointer(moving(5, 0), 0, false);
        queue.push_pointer(moving(1, 0), key::MOD_SHIFT, true);
        let press = PointerEvent {
            action: POINTER_ACTION_DOWN,
            buttons: POINTER_BUTTON_PRIMARY,
            ..PointerEvent::default()
        };
        queue.push_pointer(press, 0, true);
        queue.push_pointer(moving(2, POINTER_BUTTON_PRIMARY), 0, false);
        let pointers: Vec<_> = (queue.events.iter())
            .map(|queued| queued.event.pointer().unwrap())
            .map(|pointer| [pointer.x_subpx, pointer.delta_x_subpx, i32::from(pointer.action)])
            .collect();
        assert_eq!(pointers, [[5, i32::MAX, 0], [1, 1, 0], [0, 0, 1], [2, 2, 0]]);
        assert!(queue.has_waking_events());
    }

    // Catches a value queued behind the waiting one of its control, a value that takes the place of the value of a
    // control with the same low word of the id, a value that keeps or adds the keys of the one it replaced, and a
    // value that leaves the guest asleep.
    #[test]
    fn a_value_replaces_the_waiting_value_of_its_control_and_keeps_the_others() {
        let mut queue = InputQueue::default();
        const WIDE_ID: u64 = 0x1_0000_0001;
        queue.push_value(WIDE_ID, 100, key::MOD_CTRL);
        queue.push_wheel(WheelEvent::default(), 0);
        queue.push_value(1, 200, 0);
        queue.push_value(WIDE_ID, 300, key::MOD_SHIFT);
        let values: Vec<_> = (queue.events.iter())
            .map(|queued| {
                let change = queued.event.value_changed()?;
                Some((change.id(), change.value, queued.event.modifiers, queued.wakes))
            })
            .collect();
        assert_eq!(
            values,
            [
                Some((WIDE_ID, 300, key::MOD_SHIFT, true)),
                None,
                Some((1, 200, 0, true))
            ]
        );
    }

    // Catches the events of the closed top layers anywhere but first, in another order than the innermost first, and one
    // that leaves the guest asleep.
    #[test]
    fn the_events_of_closed_top_layers_come_first_in_their_order_and_wake_the_guest() {
        let mut queue = InputQueue::default();
        queue.press_key(0x04, 'a'.into(), false, 0);
        queue.push_pointer(PointerEvent::default(), 0, false);
        queue.push_dismissed([0x1_0000_0002, 3]);
        let first: Vec<_> = (queue.events.iter())
            .take(2)
            .map(|queued| queued.event.dismissed().map(|event| event.id()))
            .collect();
        assert_eq!(first, [Some(0x1_0000_0002), Some(3)]);
        assert_eq!(queue.events[2].event.kind, EVENT_KEY_DOWN);
        queue.events.retain(|queued| queued.event.kind == EVENT_DISMISSED);
        assert!(queue.has_waking_events());
    }

    // Catches a release of a key the View never saw pressed, a held key that a loss of the keys leaves down, and a queue of only
    // lazy moves that wakes the guest.
    #[test]
    fn a_view_lets_go_only_of_the_keys_it_holds() {
        let mut queue = InputQueue::default();
        assert!(!queue.release_key(0x04, 0));
        queue.press_key(0x04, 'a'.into(), false, 0);
        queue.press_key(0xE1, 0, false, 0);
        assert_eq!(queue.scancodes_down, [1 << 4, 0, 0, 1 << (0xE1 - 0xC0)]);
        assert!(queue.release_key(0x04, 0));
        assert!(!queue.release_key(0x04, 0));
        assert!(queue.release_all_keys(0));
        assert!(!queue.release_all_keys(0));
        assert_eq!(queue.scancodes_down, [0; 4]);
        let kinds: Vec<_> = queue.events.iter().map(|queued| queued.event.kind).collect();
        assert_eq!(kinds[2..], [EVENT_KEY_UP, EVENT_KEY_UP]);
        queue.events.clear();
        queue.push_pointer(PointerEvent::default(), 0, false);
        assert!(!queue.has_waking_events());
    }

    // Catches an oversized first body stranded behind the worker cap, subsequent bodies exceeding the cap, or drained
    // bodies omitted from `writes`
    #[test]
    fn the_bodies_of_a_frame_stop_at_the_cap_after_the_first_and_the_rest_waits() {
        const MB: usize = 1024 * 1024;
        let build = |len: usize, user_data: u64| Completion {
            cqe: Cqe {
                user_data,
                ..Cqe::default()
            },
            recv_offset: 0,
            request_id: 0,
            from_stream: false,
            stream_handle: 0,
            body: vec![1; len],
        };
        let mut net = GuestNet::new(None);
        net.completions_mut().extend([
            build(16 * MB, 1),
            build(MB, 2),
            build(3 * MB, 3),
            build(MB, 4),
            build(MB, 5),
            build(0, 6),
        ]);
        let mut context = FrameContext::default();
        let mut out = Vec::new();
        let mut write = |net: &mut GuestNet| {
            let mut writes = Vec::new();
            write_input_region(
                None,
                &[],
                "",
                Some(net),
                &mut writes,
                &mut InputQueue::default(),
                BUDGET,
                ARENA_END,
                &mut context,
                &mut out,
            );
            let lens: Vec<_> = writes.iter().map(|write| write.body.len() / MB).collect();
            (context.cqe_count, lens)
        };
        assert_eq!(write(&mut net), (1, vec![16]));
        assert_eq!(write(&mut net), (2, vec![1, 3]));
        assert_eq!(write(&mut net), (3, vec![1, 1]));
        assert!(net.completions().is_empty());
    }

    // Catches completions that take the room of the events, a block that leaves out completions with room to spare, a block
    // off its place after the route, completions written or kept out of their order, and a block named after the queue
    // emptied
    #[test]
    fn completions_take_at_most_half_of_the_room_and_the_rest_wait_in_their_order() {
        const COMPLETIONS: u64 = 300;
        const ROOM_BUDGET: u32 = 16 * 1024;
        let mut net = GuestNet::new(None);
        net.completions_mut()
            .extend((1..=COMPLETIONS).map(|user_data| Completion {
                cqe: Cqe {
                    user_data,
                    ..Cqe::default()
                },
                recv_offset: 0,
                request_id: 0,
                from_stream: false,
                stream_handle: 0,
                body: Vec::new(),
            }));
        let mut queue = InputQueue::default();
        queue.push_text("ab", 0);
        let mut context = FrameContext::default();
        let mut out = Vec::new();
        let route = "/r";
        let write = |net: &mut GuestNet, queue: &mut InputQueue, context: &mut FrameContext, out: &mut Vec<u8>| {
            write_input_region(
                None,
                &[],
                route,
                Some(net),
                &mut Vec::new(),
                queue,
                ROOM_BUDGET,
                ARENA_END,
                context,
                out,
            );
        };
        write(&mut net, &mut queue, &mut context, &mut out);
        let input_base = ARENA_END - out.len() as u32;
        let route_bytes = (route.len() as u32).next_multiple_of(HOST_INPUT_ALIGN);
        let room = (ROOM_BUDGET - route_bytes) / 2;
        assert_eq!(context.cqe_count, room / CQE_BYTES);
        assert_eq!(context.cqe_offset, input_base + route_bytes);
        assert_eq!(context.events_count, 1);
        let written = |context: &FrameContext, out: &[u8]| {
            let start = (context.cqe_offset - (ARENA_END - out.len() as u32)) as usize;
            let bytes = &out[start..start + (context.cqe_count * CQE_BYTES) as usize];
            (read_pod_array::<Cqe>(bytes).iter())
                .map(|cqe| cqe.user_data)
                .collect::<Vec<_>>()
        };
        let first = written(&context, &out);
        assert_eq!(first, (1..=u64::from(context.cqe_count)).collect::<Vec<_>>());
        write(&mut net, &mut queue, &mut context, &mut out);
        let second = written(&context, &out);
        assert_eq!(second[0], first.len() as u64 + 1);
        assert_eq!(*second.last().unwrap(), COMPLETIONS);
        assert!(net.completions().is_empty());
        write(&mut net, &mut queue, &mut context, &mut out);
        assert_eq!([context.cqe_offset, context.cqe_count], [0, 0]);
    }

    // Catches a region that ends anywhere but the end of the Frame Arena, a block off its 8-byte start, watches anywhere but
    // right after the splice, a route anywhere but right after the watches or without its padding, offsets relative to the
    // region where the guest reads addresses, an event that fits without room for its text, and a long text cut inside a
    // character or dropped where its rest should wait for the next frame.
    #[test]
    fn the_region_holds_the_splice_the_watches_the_route_then_the_events_that_fit_then_their_texts() {
        let mut queue = InputQueue::default();
        queue.push_text("ab", 0);
        let long_text = "αβγδεζηθικλμνξοπρστυφχψω".repeat(4);
        queue.push_text(&long_text, 0);
        let splice = TextSpliceInput {
            splice: TextSplice {
                field_id: 7,
                inserted_len: 3,
                ..TextSplice::default()
            },
            inserted: "xyz",
        };
        let mut context = FrameContext::default();
        let mut out = Vec::new();
        let watches = [
            WatchEntry {
                id: 11,
                ..WatchEntry::default()
            },
            WatchEntry {
                id: 12,
                ..WatchEntry::default()
            },
        ];
        let budget = BUDGET + 2 * WATCH_ENTRY_BYTES + HOST_INPUT_ALIGN;
        write_input_region(
            Some(&splice),
            &watches,
            "/a?bc",
            None,
            &mut Vec::new(),
            &mut queue,
            budget,
            ARENA_END,
            &mut context,
            &mut out,
        );
        let input_base = ARENA_END - out.len() as u32;
        assert!(out.len() as u32 <= budget && out.len() % 8 == 0);
        assert_eq!(&out[..8], 7u64.to_le_bytes());
        assert_eq!(&out[24..27], b"xyz");
        assert_eq!(context.watch_offset, input_base + 32);
        assert_eq!(context.watch_count, 2);
        assert_eq!(&out[96..104], 12u64.to_le_bytes());
        assert_eq!(context.route_offset, input_base + 160);
        assert_eq!(context.route_len, 5);
        assert_eq!(&out[160..168], b"/a?bc\0\0\0");
        assert_eq!(context.events_offset, input_base + 168);
        assert_eq!(context.events_count, 2);
        let read_text = |index: usize| {
            let start = (context.events_offset - input_base) as usize + index * 32;
            let event: InputEvent = bytemuck::pod_read_unaligned(&out[start..start + 32]);
            let text = event.text_committed().unwrap();
            let at = (text.text_offset - input_base) as usize;
            String::from_utf8(out[at..at + text.text_len as usize].to_vec()).unwrap()
        };
        assert_eq!(read_text(0), "ab");
        let first_part = read_text(1);
        assert!(!first_part.is_empty() && long_text.starts_with(&first_part));
        write_input_region(
            None,
            &[],
            "",
            None,
            &mut Vec::new(),
            &mut queue,
            BUDGET,
            ARENA_END,
            &mut context,
            &mut out,
        );
        assert_eq!(context.events_count, 1);
        assert_eq!([context.watch_offset, context.watch_count], [0, 0]);
        assert_eq!([context.route_offset, context.route_len], [0, 0]);
        let input_base = ARENA_END - out.len() as u32;
        let start = (context.events_offset - input_base) as usize;
        let event: InputEvent = bytemuck::pod_read_unaligned(&out[start..start + 32]);
        let text = event.text_committed().unwrap();
        let at = (text.text_offset - input_base) as usize;
        let rest = String::from_utf8(out[at..at + text.text_len as usize].to_vec()).unwrap();
        assert_eq!(first_part + &rest, long_text);
        assert!(!queue.has_waking_events());
    }

    // Catches a room for the next event that forgets the texts already taken, which underflows or packs past the budget.
    #[test]
    fn an_event_after_a_text_that_filled_the_room_waits_for_the_next_frame() {
        let mut queue = InputQueue::default();
        queue.push_text(&"x".repeat(200), 0);
        queue.press_key(0x04, 'a'.into(), false, 0);
        let mut context = FrameContext::default();
        let mut out = Vec::new();
        write_input_region(
            None,
            &[],
            "",
            None,
            &mut Vec::new(),
            &mut queue,
            BUDGET,
            ARENA_END,
            &mut context,
            &mut out,
        );
        assert!(out.len() as u32 <= BUDGET);
        assert_eq!(context.events_count, 1);
        assert!(queue.has_waking_events());
        write_input_region(
            None,
            &[],
            "",
            None,
            &mut Vec::new(),
            &mut queue,
            BUDGET,
            ARENA_END,
            &mut context,
            &mut out,
        );
        assert_eq!(context.events_count, 1);
        assert!(!queue.has_waking_events());
    }

    // Catches a splice stealing space from events, the palette, or right-click input on the smallest arena with max
    // watches and route.
    #[test]
    fn the_largest_splice_on_the_smallest_arena_leaves_room_for_an_event_the_palette_and_the_right_click_at_the_end() {
        let budget = MIN_FRAME_ARENA_BYTES / MAX_HOST_INPUT_DIVISOR;
        let watch_count = calculate_max_watch_entries(MIN_FRAME_ARENA_BYTES) as usize;
        let watches = vec![WatchEntry::default(); watch_count];
        let route = ["/", &"r".repeat(MAX_ROUTE_BYTES - 1)].concat();
        let max_inserted = calculate_max_inserted(budget, watch_count, route.len());
        let inserted = "p".repeat(max_inserted);
        let splice = TextSpliceInput {
            splice: TextSplice {
                field_id: 7,
                inserted_len: max_inserted as u32,
                ..TextSplice::default()
            },
            inserted: &inserted,
        };
        let right_click = RightClickInput {
            right_clicked_id: 5,
            right_pressed_id: 5,
            context_menu_id: 5,
        };
        let mut queue = InputQueue {
            right_click,
            app_theme: Some(&MOCHA),
            ..InputQueue::default()
        };
        queue.push_text(&"t".repeat((MIN_EVENT_ROOM - EVENT_BYTES) as usize), 0);
        let mut context = FrameContext::default();
        let mut out = Vec::new();
        write_input_region(
            Some(&splice),
            &watches,
            &route,
            None,
            &mut Vec::new(),
            &mut queue,
            budget,
            ARENA_END,
            &mut context,
            &mut out,
        );
        assert!(out.len() as u32 <= budget);
        assert_eq!(context.events_count, 1);
        assert!(queue.events.is_empty());
        assert_eq!(
            &out[out.len() - RIGHT_CLICK_BYTES as usize..],
            bytemuck::bytes_of(&right_click)
        );
    }
}
