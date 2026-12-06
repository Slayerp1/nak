use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::live::Live;
use crate::proto::{
    EDIT_COLUMN_COUNT, PHASE_ANGRY, PHASE_CALM, PHASE_CHAOS, PHASE_MS, ROW_COUNT, SLIDER_COUNT, SLIDER_MAX, Slot,
    TEXT_COUNT, TOGGLE_COUNT,
};

const TICK: Duration = Duration::from_millis(33);
const DRAG_TICKS: u32 = 30;
const CHAOS_WRITE_EVERY_TICKS: u32 = 6;
const DRAG_PAUSE_TICKS: u32 = 6;
const BAD_TEXT_ONE_IN: u64 = 3;
const CALM_TEXTS: [&str; 8] = [
    "Back in five",
    "Live from studio B",
    "Late night lo-fi",
    "Weekly roundup",
    "Audience questions",
    "Technical difficulties",
    "Halftime show",
    "Credits roll",
];
const SEGMENTS: [&str; 6] = ["Intro", "Headlines", "Interview", "Music break", "Viewer mail", "Outro"];
const BAD_TEXTS: [&str; 8] = [
    "free stuff at www.win-big.example",
    "mail me: bot@spam.example",
    "go to https://bit.ly/xyz",
    "cheap-widgets.biz",
    "this is b4dword",
    "NAAAUUGHTY lag",
    "you absolute m3an1e",
    "spam dot com",
];

pub(crate) fn run(live: Arc<Live>) {
    let mut bot = Bot {
        rng: seed_rng(),
        drag: None,
        drag_pause: 0,
        tick: 0,
    };
    let mut phase = PHASE_CALM;
    let mut phase_ends = Instant::now() + phase_length(phase);
    live.set_phase(phase, phase_ends);
    let mut next_tick = Instant::now();
    loop {
        next_tick += TICK;
        let now = Instant::now();
        if next_tick > now {
            std::thread::sleep(next_tick - now);
        } else {
            next_tick = now;
        }
        if Instant::now() >= phase_ends {
            phase = (phase + 1) % 3;
            phase_ends += phase_length(phase);
            bot.drag = None;
            bot.tick = 0;
            live.set_phase(phase, phase_ends);
        }
        match phase {
            PHASE_CHAOS => bot.step_chaos(&live),
            PHASE_ANGRY => bot.write_random(&live, true),
            _ => {}
        }
        bot.tick += 1;
    }
}

struct Bot {
    rng: u64,
    drag: Option<Drag>,
    drag_pause: u32,
    tick: u32,
}

impl Bot {
    fn step_chaos(&mut self, live: &Live) {
        if self.tick.is_multiple_of(CHAOS_WRITE_EVERY_TICKS) {
            self.write_random(live, false);
        }
        match self.drag.as_mut() {
            Some(drag) => {
                drag.step += 1;
                let value = ease(drag.from, drag.to, drag.step, DRAG_TICKS);
                let slider = drag.slider;
                if drag.step >= DRAG_TICKS {
                    self.drag = None;
                    self.drag_pause = DRAG_PAUSE_TICKS;
                }
                let jitter = (self.next() % 5) as i32 - 2;
                let value = (value + jitter).clamp(0, i32::from(SLIDER_MAX)) as u16;
                live.write_from_bot(Slot::Slider(slider).index(), &value.to_le_bytes());
            }
            None if self.drag_pause > 0 => self.drag_pause -= 1,
            None => {
                let slider = self.pick(SLIDER_COUNT);
                let from = i32::from(live.read_slider(slider));
                let to = pick_drag_target(self.next());
                self.drag = Some(Drag {
                    slider,
                    from,
                    to,
                    step: 0,
                });
            }
        }
    }

    fn write_random(&mut self, live: &Live, is_angry: bool) {
        let slot = match self.pick(4) {
            0 => Slot::Slider(self.pick(SLIDER_COUNT)),
            1 => Slot::Toggle(self.pick(TOGGLE_COUNT)),
            2 => Slot::Text(self.pick(TEXT_COUNT)),
            _ => Slot::Cell {
                row: self.pick(ROW_COUNT),
                column: self.pick(EDIT_COLUMN_COUNT),
            },
        };
        let payload: Vec<u8> = match slot {
            Slot::Slider(_) => ((self.next() % 1001) as u16).to_le_bytes().to_vec(),
            Slot::Toggle(_) => vec![(self.next() % 2) as u8],
            Slot::Text(_) => self
                .pick_text(is_angry, &CALM_TEXTS, slot.max_text_bytes())
                .into_bytes(),
            Slot::Cell { column: 0, .. } => self.pick_text(is_angry, &SEGMENTS, slot.max_text_bytes()).into_bytes(),
            Slot::Cell { column: 1, .. } => (self.next() % 46).to_string().into_bytes(),
            Slot::Cell { .. } => (1 + self.next() % 5).to_string().into_bytes(),
        };
        live.write_from_bot(slot.index(), &payload);
    }

    fn pick_text(&mut self, is_angry: bool, calm: &[&str], max_bytes: usize) -> String {
        if is_angry && self.next().is_multiple_of(BAD_TEXT_ONE_IN) {
            let fitting: Vec<&str> = BAD_TEXTS
                .iter()
                .copied()
                .filter(|text| text.len() <= max_bytes)
                .collect();
            return fitting[self.pick(fitting.len())].to_string();
        }
        let text = calm[self.pick(calm.len())];
        if is_angry {
            text.to_uppercase()
        } else {
            text.to_string()
        }
    }

    fn pick(&mut self, count: usize) -> usize {
        (self.next() % count as u64) as usize
    }

    fn next(&mut self) -> u64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng
    }
}

struct Drag {
    slider: usize,
    from: i32,
    to: i32,
    step: u32,
}

fn phase_length(phase: u8) -> Duration {
    Duration::from_millis(u64::from(PHASE_MS[usize::from(phase)]))
}

fn ease(from: i32, to: i32, step: u32, steps: u32) -> i32 {
    let t = step.min(steps) as i64 * 1000 / steps as i64;
    let smooth = t * t * (3000 - 2 * t) / 1_000_000;
    from + ((to - from) as i64 * smooth / 1000) as i32
}

fn pick_drag_target(random: u64) -> i32 {
    100 + (random % 801) as i32
}

fn seed_rng() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1, |d| d.as_nanos() as u64);
    nanos | 1
}
