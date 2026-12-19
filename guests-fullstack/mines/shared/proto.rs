#![forbid(unsafe_code)]

pub(crate) const NEW_PATH: &str = "/new";
pub(crate) const FINISH_PATH: &str = "/finish";
pub(crate) const NAME_PATH: &str = "/name";
pub(crate) const BEST_PATH: &str = "/best";
pub(crate) const SIZE_PARAM: &str = "size";
pub(crate) const BEST_ROUTES: [&str; 3] = ["/best?size=0", "/best?size=1", "/best?size=2"];
pub(crate) const MAX_CELLS: usize = 24 * 20;
pub(crate) const NAME_MAX_CHARS: usize = 16;
pub(crate) const NAME_MAX_BYTES: usize = 64;
pub(crate) const ID_BYTES: usize = 8;
pub(crate) const BEST_COUNT: usize = 10;
pub(crate) const CODE_REFUSED: u32 = 422;
pub(crate) const CODE_RATE_LIMITED: u32 = 429;
#[rustfmt::skip]
pub(crate) const SIZES: [Size; 3] = [
    Size { width:  9, height:  9, mines: 10 },
    Size { width: 16, height: 16, mines: 40 },
    Size { width: 24, height: 20, mines: 99 },
];
// The format characters a name refuses, the bidi controls among them
#[rustfmt::skip]
const FORMAT_CHARS: [(char, char); 10] = [
    ('\u{00AD}',  '\u{00AD}'),
    ('\u{061C}',  '\u{061C}'),
    ('\u{180E}',  '\u{180E}'),
    ('\u{200B}',  '\u{200F}'),
    ('\u{202A}',  '\u{202E}'),
    ('\u{2060}',  '\u{2064}'),
    ('\u{2066}',  '\u{206F}'),
    ('\u{FEFF}',  '\u{FEFF}'),
    ('\u{FFF9}',  '\u{FFFB}'),
    ('\u{E0001}', '\u{E007F}'),
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Size {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) mines: usize,
}

impl Size {
    pub(crate) const fn cell_count(&self) -> usize {
        self.width * self.height
    }

    pub(crate) fn collect_neighbours(&self, cell: usize) -> ([usize; 8], usize) {
        let (width, height) = (self.width as isize, self.height as isize);
        let (x, y) = ((cell % self.width) as isize, (cell / self.width) as isize);
        let mut neighbours = [0; 8];
        let mut count = 0;
        for (dx, dy) in [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
            let (nx, ny) = (x + dx, y + dy);
            if (0..width).contains(&nx) && (0..height).contains(&ny) {
                neighbours[count] = (ny * width + nx) as usize;
                count += 1;
            }
        }
        (neighbours, count)
    }
}

// A new game is the index of the size and the first cell, and its reply the id of the game and the mines, all little endian
pub(crate) fn encode_new_game(size: u8, cell: u16) -> [u8; 3] {
    let [low, high] = cell.to_le_bytes();
    [size, low, high]
}

pub(crate) fn decode_new_game(body: &[u8]) -> Option<(u8, u16)> {
    match body {
        &[size, low, high] => Some((size, u16::from_le_bytes([low, high]))),
        _ => None,
    }
}

// A finish is the id of the game, and its reply the time in ms and 1 when the time enters the best times. A name is
// the id and then the name.
pub(crate) fn decode_id(bytes: &[u8]) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(..ID_BYTES)?.try_into().ok()?))
}

pub(crate) fn decode_name(body: &[u8]) -> Option<(u64, &str)> {
    let name = body.get(ID_BYTES..).filter(|name| name.len() <= NAME_MAX_BYTES)?;
    Some((decode_id(body)?, core::str::from_utf8(name).ok()?))
}

// The name without the spaces at its edges, when it holds 1 to 16 characters, a letter or a digit among them, and no
// control or format character
pub(crate) fn validate_name(text: &str) -> Option<&str> {
    let name = text.trim();
    let is_format = |letter: char| {
        FORMAT_CHARS
            .iter()
            .any(|&(first, last)| (first..=last).contains(&letter))
    };
    let is_valid = (1..=NAME_MAX_CHARS).contains(&name.chars().count())
        && name.chars().any(char::is_alphanumeric)
        && !name.chars().any(|letter| letter.is_control() || is_format(letter));
    is_valid.then_some(name)
}

pub(crate) struct Board {
    pub(crate) size: Size,
    pub(crate) mines: [bool; MAX_CELLS],
    pub(crate) revealed: [bool; MAX_CELLS],
}

impl Board {
    pub(crate) const fn new(size: Size) -> Board {
        Board {
            size,
            mines: [false; MAX_CELLS],
            revealed: [false; MAX_CELLS],
        }
    }

    pub(crate) fn count_mines_around(&self, cell: usize) -> usize {
        let (neighbours, count) = self.size.collect_neighbours(cell);
        neighbours[..count].iter().filter(|&&next| self.mines[next]).count()
    }

    // Reveals the hidden `cell` and the cells the zeros reach from it, and hands each newly revealed cell to `on_reveal`
    pub(crate) fn reveal(&mut self, cell: usize, on_reveal: &mut impl FnMut(usize)) {
        let mut pending = [0u16; MAX_CELLS];
        let mut top = 0;
        self.revealed[cell] = true;
        on_reveal(cell);
        pending[top] = cell as u16;
        top += 1;
        while top > 0 {
            top -= 1;
            let next = usize::from(pending[top]);
            if self.mines[next] || self.count_mines_around(next) != 0 {
                continue;
            }
            let (neighbours, count) = self.size.collect_neighbours(next);
            for &around in &neighbours[..count] {
                if !self.revealed[around] {
                    self.revealed[around] = true;
                    on_reveal(around);
                    pending[top] = around as u16;
                    top += 1;
                }
            }
        }
    }

    pub(crate) fn is_won(&self) -> bool {
        (0..self.size.cell_count()).all(|cell| self.mines[cell] || self.revealed[cell])
    }
}
