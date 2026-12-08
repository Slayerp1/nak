use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::live::Live;
use crate::proto::{
    CYCLE_PHASE_COUNT, EDIT_COLUMN_COUNT, PHASE_ANGRY, PHASE_CALM, PHASE_CHAOS, PHASE_MS, PHASE_STORM, ROW_COUNT,
    SLIDER_COUNT, SLIDER_MAX, SLOT_COUNT, Slot, TEXT_COUNT, TOGGLE_COUNT,
};

const TICK: Duration = Duration::from_millis(16);
const STORM_TICK: Duration = Duration::from_millis(2);
const STORM_TICKS_PER_SEC: u64 = 500;
const DEFAULT_STORM_RATE: u32 = 10_000;
const MAX_STORM_RATE: u32 = 50_000;
const DRAG_TICKS: u32 = 45;
const ANGRY_WRITE_EVERY_TICKS: u32 = 4;
const CHAOS_WRITES_PER_TICK: usize = 3;
const ANGRY_DRAG_COUNT: usize = 2;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BotMode {
    Cycle,
    Calm,
    Angry,
    Chaos,
    Storm(u32),
}

pub(crate) fn parse_mode(text: &str) -> Result<BotMode, String> {
    match text {
        "cycle" => Ok(BotMode::Cycle),
        "calm" => Ok(BotMode::Calm),
        "angry" => Ok(BotMode::Angry),
        "chaos" => Ok(BotMode::Chaos),
        "storm" => Ok(BotMode::Storm(DEFAULT_STORM_RATE)),
        _ => {
            if let Some(rest) = text.strip_prefix("storm:")
                && let Ok(rate) = rest.parse::<u32>()
                && (1..=MAX_STORM_RATE).contains(&rate)
            {
                return Ok(BotMode::Storm(rate));
            }
            Err(format!(
                "--bot takes cycle, calm, angry, chaos, storm, or storm:<1..{MAX_STORM_RATE}>"
            ))
        }
    }
}

pub(crate) fn run(live: Arc<Live>, mode: BotMode) {
    match mode {
        BotMode::Calm => {
            live.set_phase(PHASE_CALM, None);
            loop {
                std::thread::park();
            }
        }
        BotMode::Storm(rate) => run_storm(&live, rate),
        BotMode::Angry => run_pinned(&live, PHASE_ANGRY),
        BotMode::Chaos => run_pinned(&live, PHASE_CHAOS),
        BotMode::Cycle => run_cycle(&live),
    }
}

struct Bot {
    rng: u64,
    drags: [Option<Drag>; SLIDER_COUNT],
    tick: u32,
}

impl Bot {
    fn new() -> Bot {
        Bot {
            rng: seed_rng(),
            drags: [const { None }; SLIDER_COUNT],
            tick: 0,
        }
    }

    fn reset_drags(&mut self) {
        self.drags = [const { None }; SLIDER_COUNT];
    }

    fn step_angry(&mut self, live: &Live) {
        self.step_drags(live, ANGRY_DRAG_COUNT);
        if self.tick.is_multiple_of(ANGRY_WRITE_EVERY_TICKS) {
            self.write_non_slider(live, false);
        }
    }

    fn step_chaos(&mut self, live: &Live) {
        self.step_drags(live, SLIDER_COUNT);
        for _ in 0..CHAOS_WRITES_PER_TICK {
            self.write_non_slider(live, true);
        }
    }

    fn step_drags(&mut self, live: &Live, target_active: usize) {
        let mut active = self.drags.iter().filter(|d| d.is_some()).count();
        while active < target_active {
            let start = self.pick(SLIDER_COUNT);
            let Some(offset) = (0..SLIDER_COUNT).find(|&o| self.drags[(start + o) % SLIDER_COUNT].is_none()) else {
                break;
            };
            let slider = (start + offset) % SLIDER_COUNT;
            let from = i32::from(live.read_slider(slider));
            let to = pick_drag_target(self.next());
            self.drags[slider] = Some(Drag { from, to, step: 0 });
            active += 1;
        }
        for slider in 0..SLIDER_COUNT {
            let Some(drag) = self.drags[slider].as_mut() else {
                continue;
            };
            drag.step += 1;
            let value = ease(drag.from, drag.to, drag.step, DRAG_TICKS);
            let done = drag.step >= DRAG_TICKS;
            if done {
                self.drags[slider] = None;
            }
            let jitter = (self.next() % 5) as i32 - 2;
            let value = (value + jitter).clamp(0, i32::from(SLIDER_MAX)) as u16;
            live.write_from_bot(Slot::Slider(slider).index(), &value.to_le_bytes());
        }
    }

    fn write_non_slider(&mut self, live: &Live, is_chaos: bool) {
        let slot = match self.pick(3) {
            0 => Slot::Toggle(self.pick(TOGGLE_COUNT)),
            1 => Slot::Text(self.pick(TEXT_COUNT)),
            _ => Slot::Cell {
                row: self.pick(ROW_COUNT),
                column: self.pick(EDIT_COLUMN_COUNT),
            },
        };
        let payload: Vec<u8> = match slot {
            Slot::Slider(_) => ((self.next() % 1001) as u16).to_le_bytes().to_vec(),
            Slot::Toggle(_) => vec![(self.next() % 2) as u8],
            Slot::Text(_) => self
                .pick_text(is_chaos, &CALM_TEXTS, slot.max_text_bytes())
                .into_bytes(),
            Slot::Cell { column: 0, .. } => self.pick_text(is_chaos, &SEGMENTS, slot.max_text_bytes()).into_bytes(),
            Slot::Cell { column: 1, .. } => (self.next() % 46).to_string().into_bytes(),
            Slot::Cell { .. } => (1 + self.next() % 5).to_string().into_bytes(),
        };
        live.write_from_bot(slot.index(), &payload);
    }

    fn write_storm_slot(&mut self, live: &Live, slot_index: u8) {
        let Some(slot) = Slot::from_index(slot_index) else {
            return;
        };
        let payload: Vec<u8> = match slot {
            Slot::Slider(_) => ((self.next() % 1001) as u16).to_le_bytes().to_vec(),
            Slot::Toggle(_) => vec![(self.next() % 2) as u8],
            Slot::Text(_) => CALM_TEXTS[self.pick(CALM_TEXTS.len())].as_bytes().to_vec(),
            Slot::Cell { column: 0, .. } => SEGMENTS[self.pick(SEGMENTS.len())].as_bytes().to_vec(),
            Slot::Cell { column: 1, .. } => (5 + self.next() % 30).to_string().into_bytes(),
            Slot::Cell { .. } => (1 + self.next() % 5).to_string().into_bytes(),
        };
        live.write_from_bot(slot_index, &payload);
    }

    fn pick_text(&mut self, is_chaos: bool, calm: &[&str], max_bytes: usize) -> String {
        if self.next().is_multiple_of(BAD_TEXT_ONE_IN) {
            let fitting: Vec<&str> = BAD_TEXTS
                .iter()
                .copied()
                .filter(|text| text.len() <= max_bytes)
                .collect();
            return fitting[self.pick(fitting.len())].to_string();
        }
        let text = calm[self.pick(calm.len())];
        if is_chaos {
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
    from: i32,
    to: i32,
    step: u32,
}

fn run_cycle(live: &Live) {
    let mut bot = Bot::new();
    let mut phase = PHASE_CALM;
    let mut phase_ends = Instant::now() + phase_length(phase);
    live.set_phase(phase, Some(phase_ends));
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
            phase = (phase + 1) % CYCLE_PHASE_COUNT;
            phase_ends += phase_length(phase);
            bot.reset_drags();
            bot.tick = 0;
            live.set_phase(phase, Some(phase_ends));
        }
        match phase {
            PHASE_ANGRY => bot.step_angry(live),
            PHASE_CHAOS => bot.step_chaos(live),
            _ => {}
        }
        bot.tick += 1;
    }
}

fn run_pinned(live: &Live, phase: u8) {
    let mut bot = Bot::new();
    live.set_phase(phase, None);
    let mut next_tick = Instant::now();
    loop {
        next_tick += TICK;
        let now = Instant::now();
        if next_tick > now {
            std::thread::sleep(next_tick - now);
        } else {
            next_tick = now;
        }
        match phase {
            PHASE_ANGRY => bot.step_angry(live),
            PHASE_CHAOS => bot.step_chaos(live),
            _ => {}
        }
        bot.tick += 1;
    }
}

fn run_storm(live: &Live, rate: u32) {
    let mut bot = Bot::new();
    live.set_phase(PHASE_STORM, None);
    let mut next_tick = Instant::now();
    let mut slot_index: u8 = 0;
    let mut acc: u64 = 0;
    loop {
        next_tick += STORM_TICK;
        let now = Instant::now();
        if next_tick > now {
            std::thread::sleep(next_tick - now);
        } else {
            next_tick = now;
        }
        acc += u64::from(rate);
        let writes = acc / STORM_TICKS_PER_SEC;
        acc %= STORM_TICKS_PER_SEC;
        for _ in 0..writes {
            bot.write_storm_slot(live, slot_index);
            slot_index = (slot_index + 1) % SLOT_COUNT;
        }
    }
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
