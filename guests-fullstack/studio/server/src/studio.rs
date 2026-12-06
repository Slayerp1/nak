use crate::filter::Filter;
use crate::proto::{
    CELL_MAX_BYTES, COMPUTED_COLUMN_COUNT, EDIT_COLUMN_COUNT, MINUTES_MAX, PRIORITY_MAX, ROW_COUNT, Reader,
    SLIDER_COUNT, SLIDER_MAX, SLOT_COUNT, Slot, TEXT_COUNT, TEXT_MAX_BYTES, TOGGLE_COUNT,
};

const NOTES_TEXT: usize = 3;
const MINUTES_COLUMN: usize = 1;
const PRIORITY_COLUMN: usize = 2;

#[derive(Clone)]
pub(crate) struct Studio {
    sliders: [u16; SLIDER_COUNT],
    toggles: [bool; TOGGLE_COUNT],
    texts: [String; TEXT_COUNT],
    cells: [[String; EDIT_COLUMN_COUNT]; ROW_COUNT],
}

impl Studio {
    pub(crate) fn new() -> Studio {
        let mut studio = Studio {
            sliders: [700, 500, 250, 800],
            toggles: [false, true, true, false, true, false, false, true],
            ..Studio::empty()
        };
        studio.texts[0] = "Friday night live".to_string();
        studio.texts[1] = "Opening theme".to_string();
        studio.texts[3] = "Camera 2 holds the wide shot.\nKeep mic gain near 50 %.".to_string();
        studio.texts[4] = "Cue music bed on intro.\nRoll lower third before Q and A.".to_string();
        let rundown = [
            ("Intro", "5", "3"),
            ("News", "15", "4"),
            ("Guest talk", "25", "5"),
            ("Live demo", "15", "4"),
            ("Viewer Q and A", "10", "3"),
            ("Music break", "5", "2"),
            ("Outro", "5", "1"),
        ];
        for (row, (segment, minutes, priority)) in rundown.iter().enumerate() {
            studio.cells[row] = [segment.to_string(), minutes.to_string(), priority.to_string()];
        }
        studio
    }

    pub(crate) fn empty() -> Studio {
        Studio {
            sliders: [0; SLIDER_COUNT],
            toggles: [false; TOGGLE_COUNT],
            texts: std::array::from_fn(|_| String::new()),
            cells: std::array::from_fn(|_| std::array::from_fn(|_| String::new())),
        }
    }

    pub(crate) fn apply(&mut self, slot_index: u8, payload: &[u8], filter: &Filter) -> Result<Change, String> {
        let slot = Slot::from_index(slot_index).ok_or_else(|| "Unknown field".to_string())?;
        match slot {
            Slot::Slider(i) => {
                let value = match payload {
                    [low, high] => u16::from_le_bytes([*low, *high]),
                    _ => return Err("A slider value is two bytes".to_string()),
                };
                if value > SLIDER_MAX {
                    return Err("A slider value is from 0 to 1000".to_string());
                }
                self.sliders[i] = value;
            }
            Slot::Toggle(i) => {
                self.toggles[i] = match payload {
                    [0] => false,
                    [1] => true,
                    _ => return Err("A toggle value is 0 or 1".to_string()),
                };
            }
            Slot::Text(i) => {
                let text = check_text(payload, TEXT_MAX_BYTES[i], i >= NOTES_TEXT, filter)?;
                self.texts[i] = text;
            }
            Slot::Cell { row, column } => {
                let text = match column {
                    MINUTES_COLUMN => check_number(payload, MINUTES_MAX, 0, "Minutes")?,
                    PRIORITY_COLUMN => check_number(payload, PRIORITY_MAX, 1, "Priority")?,
                    _ => check_text(payload, CELL_MAX_BYTES[column], false, filter)?,
                };
                self.cells[row][column] = text;
            }
        }
        let changes_computed = matches!(slot, Slot::Cell { column, .. } if column == MINUTES_COLUMN);
        Ok(Change {
            value: self.encode_value(slot),
            changes_computed,
        })
    }

    pub(crate) fn read_slider(&self, index: usize) -> u16 {
        self.sliders[index]
    }

    pub(crate) fn encode_value(&self, slot: Slot) -> Vec<u8> {
        let mut out = vec![slot.index()];
        match slot {
            Slot::Slider(i) => out.extend_from_slice(&self.sliders[i].to_le_bytes()),
            Slot::Toggle(i) => out.push(u8::from(self.toggles[i])),
            Slot::Text(i) => out.extend_from_slice(self.texts[i].as_bytes()),
            Slot::Cell { row, column } => out.extend_from_slice(self.cells[row][column].as_bytes()),
        }
        out
    }

    pub(crate) fn encode_slots(&self, out: &mut Vec<u8>) {
        out.extend(self.sliders.iter().flat_map(|v| v.to_le_bytes()));
        out.extend(self.toggles.iter().map(|on| u8::from(*on)));
        let texts = self.texts.iter().chain(self.cells.iter().flatten());
        for text in texts {
            out.extend_from_slice(&(text.len() as u16).to_le_bytes());
            out.extend_from_slice(text.as_bytes());
        }
    }

    pub(crate) fn decode_slots(reader: &mut Reader, filter: &Filter) -> Option<Studio> {
        let mut studio = Studio::empty();
        for slot_index in 0..SLOT_COUNT {
            let payload: Vec<u8> = match Slot::from_index(slot_index)? {
                Slot::Slider(_) => reader.read_bytes(2)?.to_vec(),
                Slot::Toggle(_) => reader.read_bytes(1)?.to_vec(),
                Slot::Text(_) | Slot::Cell { .. } => reader.read_text()?.as_bytes().to_vec(),
            };
            studio.apply(slot_index, &payload, filter).ok()?;
        }
        Some(studio)
    }

    pub(crate) fn encode_computed(&self, out: &mut Vec<u8>) {
        for row in self.calculate_computed() {
            out.extend(row.iter().flat_map(|v| v.to_le_bytes()));
        }
    }

    pub(crate) fn calculate_computed(&self) -> [[u16; COMPUTED_COLUMN_COUNT]; ROW_COUNT] {
        let minutes: Vec<u32> = self
            .cells
            .iter()
            .map(|row| row[MINUTES_COLUMN].parse().unwrap_or(0))
            .collect();
        let total: u32 = minutes.iter().sum();
        let mut start = 0u32;
        let mut computed = [[0u16; COMPUTED_COLUMN_COUNT]; ROW_COUNT];
        for (row, length) in minutes.iter().enumerate() {
            let share = (length * 1000).checked_div(total).unwrap_or(0);
            computed[row] = [start as u16, (start + length) as u16, share as u16];
            start += length;
        }
        computed
    }
}

pub(crate) struct Change {
    pub(crate) value: Vec<u8>,
    pub(crate) changes_computed: bool,
}

fn check_text(payload: &[u8], max_bytes: usize, allows_lines: bool, filter: &Filter) -> Result<String, String> {
    if payload.len() > max_bytes {
        return Err(format!("Too long, {max_bytes} bytes at most"));
    }
    let text = std::str::from_utf8(payload).map_err(|_| "The text is not valid UTF-8".to_string())?;
    let is_allowed = |c: char| !c.is_control() || (allows_lines && c == '\n');
    if !text.chars().all(is_allowed) {
        return Err("Control characters are not allowed".to_string());
    }
    if let Some(reason) = filter.find_problem(text) {
        return Err(reason.to_string());
    }
    Ok(text.to_string())
}

fn check_number(payload: &[u8], max: u16, min: u16, name: &str) -> Result<String, String> {
    if payload.is_empty() {
        return Ok(String::new());
    }
    let refusal = || format!("{name} is a whole number from {min} to {max}");
    if payload.len() > 3 || !payload.iter().all(u8::is_ascii_digit) {
        return Err(refusal());
    }
    let value: u16 = std::str::from_utf8(payload)
        .ok()
        .and_then(|t| t.parse().ok())
        .ok_or_else(refusal)?;
    if value < min || value > max {
        return Err(refusal());
    }
    Ok(value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_every_index_and_length() {
        let f = filter();
        let mut studio = Studio::new();
        assert!(studio.apply(SLOT_COUNT, &[0], &f).is_err());
        assert!(studio.apply(255, &[0], &f).is_err());
        assert!(studio.apply(Slot::Slider(0).index(), &[1], &f).is_err());
        assert!(
            studio
                .apply(Slot::Slider(0).index(), &1001u16.to_le_bytes(), &f)
                .is_err()
        );
        assert!(studio.apply(Slot::Toggle(1).index(), &[2], &f).is_err());
        assert!(studio.apply(Slot::Text(2).index(), &[b'a'; 41], &f).is_err());
        assert!(studio.apply(Slot::Text(0).index(), b"a\nb", &f).is_err());
        assert!(studio.apply(Slot::Text(3).index(), b"a\nb", &f).is_ok());
        assert!(studio.apply(Slot::Text(4).index(), b"cue 1\ncue 2", &f).is_ok());
        assert!(
            studio
                .apply(Slot::Cell { row: 0, column: 1 }.index(), b"241", &f)
                .is_err()
        );
        assert!(
            studio
                .apply(Slot::Cell { row: 0, column: 1 }.index(), b"-1", &f)
                .is_err()
        );
        assert!(
            studio
                .apply(Slot::Cell { row: 0, column: 2 }.index(), b"0", &f)
                .is_err()
        );
        assert!(studio.apply(Slot::Cell { row: 6, column: 2 }.index(), b"5", &f).is_ok());
        assert!(studio.apply(Slot::Text(1).index(), &[0xff, 0xfe], &f).is_err());
    }

    #[test]
    fn computes_start_end_and_share() {
        let f = filter();
        let mut studio = Studio::empty();
        studio
            .apply(Slot::Cell { row: 0, column: 1 }.index(), b"30", &f)
            .unwrap();
        studio
            .apply(Slot::Cell { row: 1, column: 1 }.index(), b"90", &f)
            .unwrap();
        let computed = studio.calculate_computed();
        assert_eq!(computed[0], [0, 30, 250]);
        assert_eq!(computed[1], [30, 120, 750]);
        assert_eq!(computed[2], [120, 120, 0]);
    }

    #[test]
    fn slots_survive_encode_and_decode() {
        let f = filter();
        let studio = Studio::new();
        let mut bytes = Vec::new();
        studio.encode_slots(&mut bytes);
        let decoded = Studio::decode_slots(&mut Reader::new(&bytes), &f).unwrap();
        let mut again = Vec::new();
        decoded.encode_slots(&mut again);
        assert_eq!(bytes, again);
    }

    fn filter() -> Filter {
        Filter::from_list(include_str!("../../words.txt"))
    }
}
