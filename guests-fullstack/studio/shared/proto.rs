#![forbid(unsafe_code)]

pub(crate) const SLIDER_COUNT: usize = 4;
pub(crate) const TOGGLE_COUNT: usize = 8;
pub(crate) const TEXT_COUNT: usize = 5;
pub(crate) const ROW_COUNT: usize = 7;
pub(crate) const EDIT_COLUMN_COUNT: usize = 3;
pub(crate) const COMPUTED_COLUMN_COUNT: usize = 3;
pub(crate) const SLOT_SLIDER: u8 = 0;
pub(crate) const SLOT_TOGGLE: u8 = SLOT_SLIDER + SLIDER_COUNT as u8;
pub(crate) const SLOT_TEXT: u8 = SLOT_TOGGLE + TOGGLE_COUNT as u8;
pub(crate) const SLOT_CELL: u8 = SLOT_TEXT + TEXT_COUNT as u8;
pub(crate) const SLOT_COUNT: u8 = SLOT_CELL + (ROW_COUNT * EDIT_COLUMN_COUNT) as u8;
pub(crate) const SLIDER_MAX: u16 = 1000;
pub(crate) const TEXT_MAX_BYTES: [usize; TEXT_COUNT] = [80, 60, 40, 400, 400];
pub(crate) const CELL_MAX_BYTES: [usize; EDIT_COLUMN_COUNT] = [32, 3, 1];
pub(crate) const MINUTES_MAX: u16 = 240;
pub(crate) const PRIORITY_MAX: u16 = 5;
pub(crate) const SLIDER_NAMES: [&str; SLIDER_COUNT] = ["Music volume", "Mic gain", "Camera zoom", "Overlay opacity"];
pub(crate) const TOGGLE_NAMES: [&str; TOGGLE_COUNT] = [
    "On air",
    "Chat overlay",
    "Captions",
    "Mute alerts",
    "Recording",
    "Replay buffer",
    "Slow chat",
    "Green screen",
];
pub(crate) const TEXT_NAMES: [&str; TEXT_COUNT] = [
    "Stream title",
    "Now playing",
    "Next guest",
    "Producer notes",
    "Show cues",
];
pub(crate) const EDIT_COLUMN_NAMES: [&str; EDIT_COLUMN_COUNT] = ["Segment", "Minutes", "Priority"];
pub(crate) const COMPUTED_COLUMN_NAMES: [&str; COMPUTED_COLUMN_COUNT] = ["Starts", "Ends", "Share"];
pub(crate) const MESSAGE_SNAPSHOT: u8 = 1;
pub(crate) const MESSAGE_VALUE: u8 = 2;
pub(crate) const MESSAGE_COMPUTED: u8 = 3;
pub(crate) const MESSAGE_VISITORS: u8 = 4;
pub(crate) const MESSAGE_PHASE: u8 = 5;
pub(crate) const MESSAGE_BOT_REFUSED: u8 = 6;
pub(crate) const PHASE_CALM: u8 = 0;
pub(crate) const PHASE_ANGRY: u8 = 1;
pub(crate) const PHASE_CHAOS: u8 = 2;
pub(crate) const PHASE_STORM: u8 = 3;
pub(crate) const PHASE_NAMES: [&str; 4] = ["Calm", "Angry", "CHAOS", "STORM"];
pub(crate) const CYCLE_PHASE_COUNT: u8 = 3;
pub(crate) const PHASE_MS: [u32; CYCLE_PHASE_COUNT as usize] = [30_000, 10_000, 10_000];
pub(crate) const CODE_REFUSED: u32 = 422;
pub(crate) const CODE_RATE_LIMITED: u32 = 429;
pub(crate) const CODE_BAD_REQUEST: u32 = 400;
pub(crate) const WRITE_PATH: &str = "/set";
pub(crate) const LIVE_PATH: &str = "/live";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Slot {
    Slider(usize),
    Toggle(usize),
    Text(usize),
    Cell { row: usize, column: usize },
}

impl Slot {
    pub(crate) fn from_index(index: u8) -> Option<Slot> {
        match index {
            i if i < SLOT_TOGGLE => Some(Slot::Slider(usize::from(i - SLOT_SLIDER))),
            i if i < SLOT_TEXT => Some(Slot::Toggle(usize::from(i - SLOT_TOGGLE))),
            i if i < SLOT_CELL => Some(Slot::Text(usize::from(i - SLOT_TEXT))),
            i if i < SLOT_COUNT => {
                let cell = usize::from(i - SLOT_CELL);
                Some(Slot::Cell {
                    row: cell / EDIT_COLUMN_COUNT,
                    column: cell % EDIT_COLUMN_COUNT,
                })
            }
            _ => None,
        }
    }

    pub(crate) fn index(self) -> u8 {
        match self {
            Slot::Slider(i) => SLOT_SLIDER + i as u8,
            Slot::Toggle(i) => SLOT_TOGGLE + i as u8,
            Slot::Text(i) => SLOT_TEXT + i as u8,
            Slot::Cell { row, column } => SLOT_CELL + (row * EDIT_COLUMN_COUNT + column) as u8,
        }
    }

    pub(crate) fn max_text_bytes(self) -> usize {
        match self {
            Slot::Text(i) => TEXT_MAX_BYTES[i],
            Slot::Cell { column, .. } => CELL_MAX_BYTES[column],
            Slot::Slider(_) | Slot::Toggle(_) => 0,
        }
    }
}

pub(crate) struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Reader { bytes, at: 0 }
    }

    pub(crate) fn read_u8(&mut self) -> Option<u8> {
        let value = *self.bytes.get(self.at)?;
        self.at += 1;
        Some(value)
    }

    pub(crate) fn read_u16(&mut self) -> Option<u16> {
        let bytes = self.read_bytes(2)?;
        Some(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    pub(crate) fn read_u32(&mut self) -> Option<u32> {
        let bytes = self.read_bytes(4)?;
        Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    pub(crate) fn read_bytes(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(len)?;
        let bytes = self.bytes.get(self.at..end)?;
        self.at = end;
        Some(bytes)
    }

    pub(crate) fn read_text(&mut self) -> Option<&'a str> {
        let len = usize::from(self.read_u16()?);
        core::str::from_utf8(self.read_bytes(len)?).ok()
    }

    pub(crate) fn read_rest(&mut self) -> &'a [u8] {
        let rest = &self.bytes[self.at.min(self.bytes.len())..];
        self.at = self.bytes.len();
        rest
    }

    pub(crate) fn is_done(&self) -> bool {
        self.at >= self.bytes.len()
    }
}

pub(crate) fn format_clock(minutes: u16, out: &mut [u8; 5]) -> &str {
    let hours = (minutes / 60) % 100;
    let mins = minutes % 60;
    let digits = [
        b'0' + (hours / 10) as u8,
        b'0' + (hours % 10) as u8,
        b':',
        b'0' + (mins / 10) as u8,
        b'0' + (mins % 10) as u8,
    ];
    *out = digits;
    let start = if hours < 10 { 1 } else { 0 };
    core::str::from_utf8(&out[start..]).unwrap_or("")
}
