//! The input a guest View receives between two calls of `render()`. Holds the queue of its events and the keys it holds,
//! and writes the input region at the top of its Frame Arena that carries them to the guest with the edit of a text input.
#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::mem;

use nak_abi::{
    ABI_VERSION, EVENT_ENVIRONMENT, EVENT_KEY_DOWN, EVENT_KEY_UP, EVENT_POINTER,
    EVENT_TEXT_COMMITTED, EVENT_WHEEL, EnvironmentEvent, FrameContext, HOST_INPUT_ALIGN,
    InputEvent, KeyEvent, POINTER_ACTION_MOVE, PointerEvent, TextCommittedEvent, TextSplice,
    WheelEvent,
};
use nak_ui::TextSpliceInput;

const EVENT_BYTES: u32 = size_of::<InputEvent>() as u32;
const SPLICE_BYTES: u32 = size_of::<TextSplice>() as u32;

/// The locale, the time zone and the display preferences of the user, which the first frame of every guest receives.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostEnvironment {
    pub locale: String,
    pub utc_offset_minutes: i16,
    pub env_flags: u16,
}

/// The events of one View that wait for its next `render()`, oldest first, and the scancodes it holds down.
#[derive(Default)]
pub struct InputQueue {
    events: VecDeque<QueuedEvent>,
    scancodes_down: [u64; 4],
}

impl InputQueue {
    /// Queues a press or a repeat of the key at `scancode` and marks it held.
    pub fn press_key(&mut self, scancode: u8, logical_key: u32, is_repeat: bool, modifiers: u16) {
        self.scancodes_down[usize::from(scancode / 64)] |= 1 << (scancode % 64);
        let key = KeyEvent {
            scancode: scancode.into(),
            repeat: is_repeat.into(),
            logical_key,
            ..KeyEvent::default()
        };
        self.push(
            EVENT_KEY_DOWN,
            modifiers,
            bytemuck::cast(key),
            String::new(),
        );
    }

    /// Queues the release of the key at `scancode` when this View holds it, and returns whether it did.
    pub fn release_key(&mut self, scancode: u8, modifiers: u16) -> bool {
        let word = &mut self.scancodes_down[usize::from(scancode / 64)];
        let bit = 1 << (scancode % 64);
        if *word & bit == 0 {
            return false;
        }
        *word &= !bit;
        let key = KeyEvent {
            scancode: scancode.into(),
            ..KeyEvent::default()
        };
        self.push(EVENT_KEY_UP, modifiers, bytemuck::cast(key), String::new());
        true
    }

    /// Queues a release of every key this View holds, and returns whether it held any.
    pub fn release_all_keys(&mut self, modifiers: u16) -> bool {
        let held = mem::take(&mut self.scancodes_down);
        for scancode in 0..=u8::MAX {
            if (held[usize::from(scancode / 64)] >> (scancode % 64)) & 1 != 0 {
                let key = KeyEvent {
                    scancode: scancode.into(),
                    ..KeyEvent::default()
                };
                self.push(EVENT_KEY_UP, modifiers, bytemuck::cast(key), String::new());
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
        self.push(EVENT_TEXT_COMMITTED, modifiers, [0; 7], text);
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
            joined.delta_x = joined.delta_x.saturating_add(pointer.delta_x);
            joined.delta_y = joined.delta_y.saturating_add(pointer.delta_y);
            last.event.payload = bytemuck::cast(joined);
            last.wakes |= wakes;
            return;
        }
        self.push(
            EVENT_POINTER,
            modifiers,
            bytemuck::cast(pointer),
            String::new(),
        );
        if let Some(last) = self.events.back_mut() {
            last.wakes = wakes;
        }
    }

    pub fn push_wheel(&mut self, wheel: WheelEvent, modifiers: u16) {
        self.push(EVENT_WHEEL, modifiers, bytemuck::cast(wheel), String::new());
    }

    /// Puts the environment ahead of every queued event, for the first frame of a guest.
    pub fn push_environment_first(&mut self, environment: &HostEnvironment) {
        let payload = EnvironmentEvent {
            utc_offset_minutes: environment.utc_offset_minutes,
            env_flags: environment.env_flags,
            host_abi_version: ABI_VERSION,
            ..EnvironmentEvent::default()
        };
        self.events.push_front(QueuedEvent {
            event: InputEvent {
                kind: EVENT_ENVIRONMENT,
                modifiers: 0,
                payload: bytemuck::cast(payload),
            },
            text: environment.locale.clone(),
            wakes: true,
        });
    }

    /// Whether an event waits that runs the guest by itself.
    pub fn has_waking_events(&self) -> bool {
        self.events.iter().any(|queued| queued.wakes)
    }

    pub fn get_scancodes_down(&self) -> [u64; 4] {
        self.scancodes_down
    }

    /// Drops the events and the held keys, for a View that starts another guest.
    pub fn clear(&mut self) {
        self.events.clear();
        self.scancodes_down = [0; 4];
    }

    fn push(&mut self, kind: u16, modifiers: u16, payload: [u32; 7], text: String) {
        self.events.push_back(QueuedEvent {
            event: InputEvent {
                kind,
                modifiers,
                payload,
            },
            text,
            wakes: true,
        });
    }
}

/// Writes the input region of one frame into `out` and points `context` at it. `splice` comes first, then as many queued
/// events as fit `budget` with their texts, and `context` gets the scancodes the View holds. The events left wait in `queue`
/// for the next frame, and a text too long for the room left goes in part, cut on a character boundary.
// @INVARIANT `splice` fits `budget`, and every block starts 8-byte aligned, so the region ends at the end of the Frame Arena
pub fn write_input_region(
    splice: Option<&TextSpliceInput<'_>>,
    queue: &mut InputQueue,
    budget: u32,
    arena_end: u32,
    context: &mut FrameContext,
    out: &mut Vec<u8>,
) {
    out.clear();
    let splice_bytes = splice.map_or(0, |input| calculate_splice_bytes(input.inserted.len()));
    debug_assert!(splice_bytes <= budget, "the splice fits the input region");
    let mut events = Vec::new();
    let mut text_bytes = 0;
    while let Some(queued) = queue.events.front_mut() {
        let taken = splice_bytes + EVENT_BYTES * (events.len() as u32 + 1) + text_bytes;
        let Some(room) = budget.checked_sub(taken) else {
            break;
        };
        if queued.text.len() as u32 <= room {
            let queued = queue.events.pop_front().expect("the front event exists");
            text_bytes += queued.text.len() as u32;
            events.push(queued);
            continue;
        }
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
        break;
    }
    let event_bytes = EVENT_BYTES * events.len() as u32;
    let total = splice_bytes + event_bytes + text_bytes.next_multiple_of(HOST_INPUT_ALIGN);
    let input_base = arena_end - total;
    if let Some(input) = splice {
        out.extend_from_slice(bytemuck::bytes_of(&input.splice));
        out.extend_from_slice(input.inserted.as_bytes());
        out.resize(splice_bytes as usize, 0);
    }
    let events_offset = input_base + splice_bytes;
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
    out.resize(total as usize, 0);
    context.events_offset = if events.is_empty() { 0 } else { events_offset };
    context.events_count = events.len() as u32;
    context.scancodes_down = queue.scancodes_down;
}

struct QueuedEvent {
    event: InputEvent,
    text: String,
    wakes: bool,
}

const fn calculate_splice_bytes(inserted_len: usize) -> u32 {
    SPLICE_BYTES + (inserted_len as u32).next_multiple_of(HOST_INPUT_ALIGN)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nak_abi::{EVENT_KEY_UP, MOD_SHIFT, POINTER_ACTION_DOWN, POINTER_BUTTON_PRIMARY};

    const ARENA_END: u32 = 0x0010_0000;
    const BUDGET: u32 = 256;

    // Catches moves that pile up one event each, a join across a press or across other keys held, and deltas that wrap.
    #[test]
    fn a_move_joins_the_move_right_before_it_and_nothing_else() {
        let mut queue = InputQueue::default();
        let moving = |delta_x, buttons| PointerEvent {
            x_subpx: delta_x,
            delta_x,
            buttons,
            ..PointerEvent::default()
        };
        queue.push_pointer(moving(i32::MAX, 0), 0, false);
        queue.push_pointer(moving(5, 0), 0, false);
        queue.push_pointer(moving(1, 0), MOD_SHIFT, true);
        let press = PointerEvent {
            action: POINTER_ACTION_DOWN,
            buttons: POINTER_BUTTON_PRIMARY,
            ..PointerEvent::default()
        };
        queue.push_pointer(press, 0, true);
        queue.push_pointer(moving(2, POINTER_BUTTON_PRIMARY), 0, false);
        let pointers: Vec<_> = (queue.events.iter())
            .map(|queued| queued.event.pointer().unwrap())
            .map(|pointer| [pointer.x_subpx, pointer.delta_x, i32::from(pointer.action)])
            .collect();
        assert_eq!(
            pointers,
            [[5, i32::MAX, 0], [1, 1, 0], [0, 0, 1], [2, 2, 0]]
        );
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
        assert_eq!(
            queue.get_scancodes_down(),
            [1 << 4, 0, 0, 1 << (0xE1 - 0xC0)]
        );
        assert!(queue.release_key(0x04, 0));
        assert!(!queue.release_key(0x04, 0));
        assert!(queue.release_all_keys(0));
        assert!(!queue.release_all_keys(0));
        assert_eq!(queue.get_scancodes_down(), [0; 4]);
        let kinds: Vec<_> = queue
            .events
            .iter()
            .map(|queued| queued.event.kind)
            .collect();
        assert_eq!(kinds[2..], [EVENT_KEY_UP, EVENT_KEY_UP]);
        queue.clear();
        queue.push_pointer(PointerEvent::default(), 0, false);
        assert!(!queue.has_waking_events());
    }

    // Catches a region that ends anywhere but the end of the Frame Arena, a block off its 8-byte start, offsets relative to the
    // region where the guest reads addresses, an event that fits with no room for its text, and a long text cut inside a
    // character or dropped where its rest should wait for the next frame.
    #[test]
    fn the_region_holds_the_splice_then_the_events_that_fit_then_their_texts() {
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
        write_input_region(
            Some(&splice),
            &mut queue,
            BUDGET,
            ARENA_END,
            &mut context,
            &mut out,
        );
        let input_base = ARENA_END - out.len() as u32;
        assert!(out.len() as u32 <= BUDGET && out.len() % 8 == 0);
        assert_eq!(&out[..8], 7u64.to_le_bytes());
        assert_eq!(&out[24..27], b"xyz");
        assert_eq!(context.events_offset, input_base + 32);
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
        write_input_region(None, &mut queue, BUDGET, ARENA_END, &mut context, &mut out);
        assert_eq!(context.events_count, 1);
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
        write_input_region(None, &mut queue, BUDGET, ARENA_END, &mut context, &mut out);
        assert!(out.len() as u32 <= BUDGET);
        assert_eq!(context.events_count, 1);
        assert!(queue.has_waking_events());
        write_input_region(None, &mut queue, BUDGET, ARENA_END, &mut context, &mut out);
        assert_eq!(context.events_count, 1);
        assert!(!queue.has_waking_events());
    }
}
