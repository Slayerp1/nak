#![forbid(unsafe_code)]

use std::mem;

use crate::layout::ClipRect;
use crate::pages::HostPage;
use crate::scale::to_device_px;
use crate::text_edit::TextEdit;
use crate::view::View;

pub(crate) const MAX_VIEWS: usize = 4;
const DIVIDER_SCALE: i64 = 10_000;
const DIVIDER_CENTER: u16 = 5_000;
const THREE_COLUMN_DIVIDERS: [u16; 2] = [3_333, 6_667];
const DIVIDER_STEP: u16 = 500;
const MIN_PANE_PX: i32 = 160;
const SEARCH_ENGINE_UNSET: &str = "Search engine is not set";
// @INVARIANT The order follows the declaration of ThreeSplit, so the discriminant of a layout is its index here
const THREE_SPLITS: [ThreeSplit; 5] = [
    ThreeSplit::LeftMain,
    ThreeSplit::RightMain,
    ThreeSplit::TopMain,
    ThreeSplit::BottomMain,
    ThreeSplit::ThreeColumns,
];

#[rustfmt::skip]
pub(super) struct Tab {
    pub(super) serial        : u32,
    pub(super) views         : Vec<View>,
    pub(super) active_view   : usize,
    pub(super) open_error    : Option<OpenError>,
    pub(super) address_draft : Option<TextEdit>,
    two_split                : TwoSplit,
    three_split              : ThreeSplit,
    dividers                 : [u16; 2],
    three_col_dividers       : [u16; 2],
}

impl Tab {
    pub(super) fn new(serial: u32, view: View) -> Self {
        Self {
            serial,
            views: vec![view],
            active_view: 0,
            open_error: None,
            address_draft: None,
            two_split: TwoSplit::Columns,
            three_split: ThreeSplit::LeftMain,
            dividers: [DIVIDER_CENTER; 2],
            three_col_dividers: THREE_COLUMN_DIVIDERS,
        }
    }

    pub(super) fn get_active_view(&self) -> &View {
        &self.views[self.active_view]
    }

    pub(super) fn calculate_pane_rects(&self, area: ClipRect) -> [ClipRect; 4] {
        let [cut_x, cut_y] = self.calculate_cuts(area);
        let [left, right] = split_x(area, cut_x);
        let [top, bottom] = split_y(area, cut_y);
        let [top_left, top_right] = split_x(top, cut_x);
        let [bottom_left, bottom_right] = split_x(bottom, cut_x);
        let empty = ClipRect::default();
        match (self.views.len(), self.two_split, self.three_split) {
            (1, ..) => [area, empty, empty, empty],
            (2, TwoSplit::Columns, _) => [left, right, empty, empty],
            (2, TwoSplit::Rows, _) => [top, bottom, empty, empty],
            (3, _, ThreeSplit::LeftMain) => [left, top_right, bottom_right, empty],
            (3, _, ThreeSplit::RightMain) => [top_left, bottom_left, right, empty],
            (3, _, ThreeSplit::TopMain) => [top, bottom_left, bottom_right, empty],
            (3, _, ThreeSplit::BottomMain) => [top_left, top_right, bottom, empty],
            (3, _, ThreeSplit::ThreeColumns) => {
                let [cut_0, cut_1] = self.calculate_column_cuts(area);
                let [first, rest] = split_x(area, cut_0);
                let [second, third] = split_x(rest, cut_1);
                [first, second, third, empty]
            }
            _ => [top_left, top_right, bottom_left, bottom_right],
        }
    }

    pub(super) fn calculate_dividers(&self, area: ClipRect) -> [Option<ClipRect>; 4] {
        let [cut_x, cut_y] = self.calculate_cuts(area);
        let [left, right] = split_x(area, cut_x);
        let [top, bottom] = split_y(area, cut_y);
        let line_x = |span: ClipRect| {
            Some(ClipRect {
                min_x: cut_x,
                max_x: cut_x,
                ..span
            })
        };
        let line_y = |span: ClipRect| {
            Some(ClipRect {
                min_y: cut_y,
                max_y: cut_y,
                ..span
            })
        };
        let cross = line_y(area).and_then(line_x);
        match (self.views.len(), self.two_split, self.three_split) {
            (1, ..) => [None; 4],
            (2, TwoSplit::Columns, _) => [line_x(area), None, None, None],
            (2, TwoSplit::Rows, _) => [None, line_y(area), None, None],
            (3, _, ThreeSplit::LeftMain) => [line_x(area), line_y(right), None, cross],
            (3, _, ThreeSplit::RightMain) => [line_x(area), line_y(left), None, cross],
            (3, _, ThreeSplit::TopMain) => [line_x(bottom), line_y(area), None, cross],
            (3, _, ThreeSplit::BottomMain) => [line_x(top), line_y(area), None, cross],
            (3, _, ThreeSplit::ThreeColumns) => {
                let [line_0, line_1] = self.calculate_column_cuts(area).map(|cut| {
                    Some(ClipRect {
                        min_x: cut,
                        max_x: cut,
                        ..area
                    })
                });
                [line_0, None, line_1, None]
            }
            _ => [line_x(area), line_y(area), None, cross],
        }
    }

    pub(super) fn find_view_at(&self, area: ClipRect, mouse_x: i32, mouse_y: i32) -> Option<usize> {
        self.calculate_pane_rects(area)
            .iter()
            .take(self.views.len())
            .position(|rect| rect.contains(mouse_x, mouse_y))
    }

    pub(super) fn add_view(&mut self) -> Option<usize> {
        if self.views.len() == MAX_VIEWS {
            return None;
        }
        self.views.push(View::from_page(HostPage::Home));
        Some(self.views.len() - 1)
    }

    pub(super) fn remove_view(&mut self, index: usize) {
        self.views.remove(index);
        if index < self.active_view || self.active_view == self.views.len() {
            self.active_view -= 1;
        }
    }

    pub(super) fn pick_clockwise_view(&self, is_backward: bool) -> usize {
        let order = match (self.views.len(), self.three_split) {
            (3, ThreeSplit::RightMain | ThreeSplit::TopMain) => [0, 2, 1, 3],
            (MAX_VIEWS, _) => [0, 1, 3, 2],
            _ => [0, 1, 2, 3],
        };
        let count = self.views.len();
        let place = (order.iter()).position(|&index| index == self.active_view);
        let step = if is_backward { count - 1 } else { 1 };
        order[(place.unwrap_or(0) + step) % count]
    }

    pub(super) fn cycle_split(&mut self, is_backward: bool) {
        match self.views.len() {
            2 => self.two_split = self.two_split.cycle(),
            3 => self.three_split = self.three_split.cycle(is_backward),
            _ => {}
        }
    }

    pub(super) fn move_divider(
        &mut self,
        slot: usize,
        area: ClipRect,
        pointer: [i32; 2],
        scale_permille: u16,
    ) -> bool {
        let [pointer_x, pointer_y] = pointer;
        let min_pane_px = to_device_px(MIN_PANE_PX as u32, scale_permille) as i32;
        let span_x = [area.min_x, area.max_x];
        let span_y = [area.min_y, area.max_y];
        let [cut_0, cut_1] = self.calculate_column_cuts(area);
        let is_three_columns = self.is_three_columns();
        let (target, divider) = match slot {
            0 if is_three_columns => (
                &mut self.three_col_dividers[0],
                calculate_divider(span_x, [area.min_x, cut_1], pointer_x, min_pane_px),
            ),
            0 => (
                &mut self.dividers[0],
                calculate_divider(span_x, span_x, pointer_x, min_pane_px),
            ),
            1 => (
                &mut self.dividers[1],
                calculate_divider(span_y, span_y, pointer_y, min_pane_px),
            ),
            _ => (
                &mut self.three_col_dividers[1],
                calculate_divider(span_x, [cut_0, area.max_x], pointer_x, min_pane_px),
            ),
        };
        divider.is_some_and(|divider| mem::replace(target, divider) != divider)
    }

    pub(super) fn step_divider(
        &mut self,
        area: ClipRect,
        direction: [i32; 2],
        scale_permille: u16,
    ) -> bool {
        let [direction_x, direction_y] = direction;
        let slot = if direction_y != 0 {
            1
        } else if self.is_three_columns() && self.active_view > 0 {
            2
        } else {
            0
        };
        let Some(line) = self.calculate_dividers(area)[slot] else {
            return false;
        };
        let step_x = calculate_cut(0, area.max_x - area.min_x, DIVIDER_STEP);
        let step_y = calculate_cut(0, area.max_y - area.min_y, DIVIDER_STEP);
        let target = [
            line.min_x + direction_x * step_x,
            line.min_y + direction_y * step_y,
        ];
        self.move_divider(slot, area, target, scale_permille)
    }

    pub(super) fn reset_dividers(&mut self) -> bool {
        let (dividers, centered) = if self.is_three_columns() {
            (&mut self.three_col_dividers, THREE_COLUMN_DIVIDERS)
        } else {
            (&mut self.dividers, [DIVIDER_CENTER; 2])
        };
        mem::replace(dividers, centered) != centered
    }

    fn calculate_cuts(&self, area: ClipRect) -> [i32; 2] {
        let [divider_x, divider_y] = self.dividers;
        [
            calculate_cut(area.min_x, area.max_x, divider_x),
            calculate_cut(area.min_y, area.max_y, divider_y),
        ]
    }

    fn calculate_column_cuts(&self, area: ClipRect) -> [i32; 2] {
        self.three_col_dividers
            .map(|divider| calculate_cut(area.min_x, area.max_x, divider))
    }

    fn is_three_columns(&self) -> bool {
        self.views.len() == 3 && matches!(self.three_split, ThreeSplit::ThreeColumns)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum OpenError {
    Refused(String),
    SearchEngineUnset,
}

impl OpenError {
    pub(super) fn text(&self) -> &str {
        match self {
            Self::Refused(message) => message,
            Self::SearchEngineUnset => SEARCH_ENGINE_UNSET,
        }
    }
}

impl From<String> for OpenError {
    fn from(message: String) -> Self {
        Self::Refused(message)
    }
}

#[derive(Copy, Clone)]
enum TwoSplit {
    Columns,
    Rows,
}

impl TwoSplit {
    fn cycle(self) -> Self {
        match self {
            Self::Columns => Self::Rows,
            Self::Rows => Self::Columns,
        }
    }
}

#[derive(Copy, Clone)]
enum ThreeSplit {
    LeftMain,
    RightMain,
    TopMain,
    BottomMain,
    ThreeColumns,
}

impl ThreeSplit {
    fn cycle(self, is_backward: bool) -> Self {
        let count = THREE_SPLITS.len();
        let step = if is_backward { count - 1 } else { 1 };
        THREE_SPLITS[(self as usize + step) % count]
    }
}

fn calculate_cut(start: i32, end: i32, divider: u16) -> i32 {
    start + (i64::from((end - start).max(0)) * i64::from(divider) / DIVIDER_SCALE) as i32
}

// @INVARIANT The fraction rounds up because calculate_cut floors, so the cut lands on the pointer and a clamped pane keeps
// min_pane_px
fn calculate_divider(
    span: [i32; 2],
    room: [i32; 2],
    position: i32,
    min_pane_px: i32,
) -> Option<u16> {
    let [start, end] = span;
    let [low, high] = room;
    if high - low < 2 * min_pane_px {
        return None;
    }
    let offset = i64::from(position.clamp(low + min_pane_px, high - min_pane_px) - start);
    let length = i64::from(end - start);
    Some(((offset * DIVIDER_SCALE + length - 1) / length) as u16)
}

fn split_x(rect: ClipRect, x: i32) -> [ClipRect; 2] {
    [ClipRect { max_x: x, ..rect }, ClipRect { min_x: x, ..rect }]
}

fn split_y(rect: ClipRect, y: i32) -> [ClipRect; 2] {
    [ClipRect { max_y: y, ..rect }, ClipRect { min_y: y, ..rect }]
}

#[cfg(test)]
mod tests {
    use super::*;
    use nak_abi::frame::DEFAULT_SCALE_PERMILLE;

    // Catches panes that overlap, leave a gap or spill past the body below the 36 px bar for any count of Views and any layout of three, and a divider that runs over a pane, stops short of a pane edge or meets the other in a cross outside the grid.
    #[test]
    fn every_layout_tiles_the_body_and_its_dividers_cover_exactly_the_inner_pane_edges() {
        let body = ClipRect::from_viewport(0, 36, 1280, 800 - 36);
        let overlaps = |a: ClipRect, b: ClipRect| {
            a.min_x < b.max_x && b.min_x < a.max_x && a.min_y < b.max_y && b.min_y < a.max_y
        };
        let calculate_area =
            |rect: ClipRect| i64::from(rect.get_width()) * i64::from(rect.get_height());
        let calculate_perimeter =
            |rect: ClipRect| 2 * (i64::from(rect.get_width()) + i64::from(rect.get_height()));
        let mut tab = Tab::new(0, View::from_page(HostPage::Home));
        for count in 1..=MAX_VIEWS {
            while tab.views.len() < count {
                tab.add_view();
            }
            for two_split in [TwoSplit::Columns, TwoSplit::Rows] {
                for three_split in THREE_SPLITS {
                    tab.two_split = two_split;
                    tab.three_split = three_split;
                    let rects = tab.calculate_pane_rects(body);
                    let panes = &rects[..count];
                    for (index, &pane) in panes.iter().enumerate() {
                        assert_eq!(pane.intersect(body), pane);
                        assert!(
                            panes[index + 1..]
                                .iter()
                                .all(|&other| !overlaps(pane, other))
                        );
                    }
                    let covered: i64 = panes.iter().map(|&pane| calculate_area(pane)).sum();
                    assert_eq!(covered, calculate_area(body), "{count} views");

                    let dividers = tab.calculate_dividers(body);
                    let lines: Vec<ClipRect> = dividers[..3].iter().flatten().copied().collect();
                    assert_eq!(lines.len(), (count - 1).min(2));
                    let has_meeting_point = count == MAX_VIEWS
                        || (count == 3 && !matches!(three_split, ThreeSplit::ThreeColumns));
                    assert_eq!(dividers[3].is_some(), has_meeting_point);
                    for &line in &lines {
                        assert!(panes.iter().all(|&pane| !overlaps(line, pane)), "{line:?}");
                    }
                    let perimeters: i64 = panes.iter().map(|&pane| calculate_perimeter(pane)).sum();
                    let drawn: i64 = lines.iter().map(|&line| calculate_perimeter(line)).sum();
                    assert_eq!(
                        drawn,
                        perimeters - calculate_perimeter(body),
                        "{count} views"
                    );
                }
            }
        }
    }

    // Catches a step of Ctrl+. that crosses the body against the clock in a layout of three or four Views, as from the top right pane to the bottom left one, a walk that skips a View or stops on one twice, and a Ctrl+, that is no way back.
    #[test]
    fn the_next_view_goes_around_the_body_like_a_clock_and_the_previous_one_goes_back() {
        let body = ClipRect::from_viewport(0, 36, 1280, 800 - 36);
        let mut tab = Tab::new(0, View::from_page(HostPage::Home));
        for count in 1..=MAX_VIEWS {
            while tab.views.len() < count {
                tab.add_view();
            }
            for two_split in [TwoSplit::Columns, TwoSplit::Rows] {
                for three_split in THREE_SPLITS {
                    tab.two_split = two_split;
                    tab.three_split = three_split;
                    let rects = tab.calculate_pane_rects(body);
                    let read_arm = |index: usize| {
                        let pane = rects[index];
                        let x = pane.min_x + pane.max_x - body.min_x - body.max_x;
                        let y = pane.min_y + pane.max_y - body.min_y - body.max_y;
                        [i64::from(x), i64::from(y)]
                    };
                    tab.active_view = 0;
                    let mut walk = vec![0];
                    for _ in 0..count {
                        let from = tab.active_view;
                        tab.active_view = tab.pick_clockwise_view(false);
                        assert_eq!(tab.pick_clockwise_view(true), from);
                        walk.push(tab.active_view);
                    }
                    assert_eq!(walk.pop(), Some(0));
                    let mut visited = walk.clone();
                    visited.sort_unstable();
                    assert!(visited.into_iter().eq(0..count), "{walk:?}");
                    for step in 0..count {
                        let [from_x, from_y] = read_arm(walk[step]);
                        let [to_x, to_y] = read_arm(walk[(step + 1) % count]);
                        assert!(
                            from_x * to_y - from_y * to_x >= 0,
                            "{count} views, {walk:?}, step {step}"
                        );
                    }
                }
            }
        }
    }

    // Catches a drag or a step of either cut of ThreeColumns that leaves a column narrower than 160 px, a step from View 2 that moves the left cut, and a reset that leaves the columns where they were moved.
    #[test]
    fn three_columns_keep_every_column_at_least_160_px_under_drags_steps_and_a_reset() {
        let body = ClipRect::from_viewport(0, 36, 1280, 800 - 36);
        let mut tab = Tab::new(0, View::from_page(HostPage::Home));
        tab.add_view();
        tab.add_view();
        tab.three_split = ThreeSplit::ThreeColumns;
        let read_widths = |tab: &Tab| {
            let panes = tab.calculate_pane_rects(body);
            [0, 1, 2].map(|index| panes[index].max_x - panes[index].min_x)
        };
        let step_right = |tab: &mut Tab| {
            for _ in 0..20 {
                tab.step_divider(body, [1, 0], DEFAULT_SCALE_PERMILLE);
            }
        };
        let centered = tab.calculate_pane_rects(body);

        tab.move_divider(0, body, [body.min_x, 0], DEFAULT_SCALE_PERMILLE);
        assert_eq!(read_widths(&tab)[0], MIN_PANE_PX);
        tab.move_divider(2, body, [body.min_x, 0], DEFAULT_SCALE_PERMILLE);
        assert_eq!(read_widths(&tab)[..2], [MIN_PANE_PX; 2]);
        tab.active_view = 2;
        step_right(&mut tab);
        assert_eq!(
            read_widths(&tab),
            [MIN_PANE_PX, 1280 - 2 * MIN_PANE_PX, MIN_PANE_PX]
        );
        tab.active_view = 0;
        step_right(&mut tab);
        assert_eq!(
            read_widths(&tab),
            [1280 - 2 * MIN_PANE_PX, MIN_PANE_PX, MIN_PANE_PX]
        );

        assert!(tab.reset_dividers());
        assert_eq!(tab.calculate_pane_rects(body), centered);
    }
}
