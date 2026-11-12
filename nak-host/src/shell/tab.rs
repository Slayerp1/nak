#![forbid(unsafe_code)]

use std::mem;

use super::address::AddressEdit;
use crate::layout::ClipRect;
use crate::pages::HostPage;
use crate::view::View;

const DIVIDER_SCALE: i64 = 10_000;
const DIVIDER_CENTER: u16 = 5_000;
const MIN_PANE_PX: i32 = 160;

pub(super) struct Tab {
    pub(super) serial: u32,
    pub(super) views: Vec<View>,
    pub(super) split: SplitLayout,
    pub(super) active_view: usize,
    pub(super) open_error: Option<String>,
    pub(super) address_draft: Option<AddressEdit>,
    dividers: [u16; 2],
}

impl Tab {
    pub(super) fn new(serial: u32, view: View) -> Self {
        Self {
            serial,
            views: vec![view],
            split: SplitLayout::Single,
            active_view: 0,
            open_error: None,
            address_draft: None,
            dividers: [DIVIDER_CENTER; 2],
        }
    }

    pub(super) fn get_active_view(&self) -> &View {
        &self.views[self.active_view]
    }

    pub(super) fn calculate_pane_rects(&self, area: ClipRect) -> [ClipRect; 4] {
        let [divider_x, divider_y] = self.dividers;
        let cut_x = area.min_x + calculate_cut(area.max_x - area.min_x, divider_x);
        let cut_y = area.min_y + calculate_cut(area.max_y - area.min_y, divider_y);
        let empty = ClipRect::default();
        match self.split {
            SplitLayout::Single => [area, empty, empty, empty],
            SplitLayout::Columns => [
                ClipRect {
                    max_x: cut_x,
                    ..area
                },
                ClipRect {
                    min_x: cut_x,
                    ..area
                },
                empty,
                empty,
            ],
            SplitLayout::Rows => [
                ClipRect {
                    max_y: cut_y,
                    ..area
                },
                ClipRect {
                    min_y: cut_y,
                    ..area
                },
                empty,
                empty,
            ],
            SplitLayout::Grid2x2 => [
                ClipRect {
                    max_x: cut_x,
                    max_y: cut_y,
                    ..area
                },
                ClipRect {
                    min_x: cut_x,
                    max_y: cut_y,
                    ..area
                },
                ClipRect {
                    max_x: cut_x,
                    min_y: cut_y,
                    ..area
                },
                ClipRect {
                    min_x: cut_x,
                    min_y: cut_y,
                    ..area
                },
            ],
        }
    }

    pub(super) fn find_view_at(&self, area: ClipRect, mouse_x: i32, mouse_y: i32) -> Option<usize> {
        self.calculate_pane_rects(area)
            .iter()
            .take(self.views.len())
            .position(|rect| rect.contains(mouse_x, mouse_y))
    }

    pub(super) fn cycle_split(&mut self) -> &'static [usize] {
        self.split = self.split.cycle();
        match self.split {
            SplitLayout::Single => {
                let kept = self.views.swap_remove(self.active_view);
                self.views.clear();
                self.views.push(kept);
                self.active_view = 0;
                &[]
            }
            SplitLayout::Columns => {
                self.views.push(View::from_page(HostPage::Home));
                self.active_view = 1;
                &[1]
            }
            SplitLayout::Rows => &[],
            SplitLayout::Grid2x2 => {
                self.views.insert(1, View::from_page(HostPage::Home));
                self.views.push(View::from_page(HostPage::Home));
                self.active_view = 1;
                &[1, 3]
            }
        }
    }

    pub(super) fn grow_split(&mut self) -> &'static [usize] {
        match self.split {
            SplitLayout::Single => {
                self.split = SplitLayout::Columns;
                self.views.push(View::from_page(HostPage::Home));
                &[1]
            }
            SplitLayout::Columns => {
                self.split = SplitLayout::Grid2x2;
                self.views.push(View::from_page(HostPage::Home));
                self.views.push(View::from_page(HostPage::Home));
                &[2, 3]
            }
            SplitLayout::Rows => {
                self.split = SplitLayout::Grid2x2;
                self.views.insert(1, View::from_page(HostPage::Home));
                self.views.push(View::from_page(HostPage::Home));
                if self.active_view == 1 {
                    self.active_view = 2;
                }
                &[1, 3]
            }
            SplitLayout::Grid2x2 => &[],
        }
    }

    pub(super) fn move_divider(
        &mut self,
        slot: usize,
        start: i32,
        end: i32,
        position: i32,
    ) -> bool {
        let Some(divider) = calculate_divider(start, end, position) else {
            return false;
        };
        mem::replace(&mut self.dividers[slot], divider) != divider
    }
}

#[derive(Copy, Clone)]
pub(super) enum SplitLayout {
    Single,
    Columns,
    Rows,
    Grid2x2,
}

impl SplitLayout {
    pub(super) fn has_cut_x(self) -> bool {
        matches!(self, Self::Columns | Self::Grid2x2)
    }

    pub(super) fn has_cut_y(self) -> bool {
        matches!(self, Self::Rows | Self::Grid2x2)
    }

    fn cycle(self) -> Self {
        match self {
            Self::Single => Self::Columns,
            Self::Columns => Self::Rows,
            Self::Rows => Self::Grid2x2,
            Self::Grid2x2 => Self::Single,
        }
    }
}

fn calculate_cut(length: i32, divider: u16) -> i32 {
    (i64::from(length.max(0)) * i64::from(divider) / DIVIDER_SCALE) as i32
}

// @INVARIANT The fraction rounds up because calculate_cut floors, so the cut lands on the pointer and a clamped pane keeps MIN_PANE_PX
fn calculate_divider(start: i32, end: i32, position: i32) -> Option<u16> {
    let length = end - start;
    if length < 2 * MIN_PANE_PX {
        return None;
    }
    let offset = i64::from((position - start).clamp(MIN_PANE_PX, length - MIN_PANE_PX));
    let length = i64::from(length);
    Some(((offset * DIVIDER_SCALE + length - 1) / length) as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Catches a cut that ignores the 36 px bar, panes that overlap or leave a gap at the cut, and a dragged divider that leaves a pane narrower than 160 px.
    #[test]
    fn a_grid_splits_the_body_below_the_bar_into_four_touching_panes() {
        let mut tab = Tab::new(0, View::from_page(HostPage::Home));
        while tab.views.len() < 4 {
            tab.cycle_split();
        }
        let body = ClipRect::from_viewport(0, 36, 1280, 800 - 36);
        let pane = |min_x, min_y, max_x, max_y| ClipRect {
            min_x,
            min_y,
            max_x,
            max_y,
        };
        assert_eq!(
            tab.calculate_pane_rects(body),
            [
                pane(0, 36, 640, 418),
                pane(640, 36, 1280, 418),
                pane(0, 418, 640, 800),
                pane(640, 418, 1280, 800),
            ]
        );
        assert_eq!(tab.find_view_at(body, 900, 600), Some(3));

        tab.move_divider(0, body.min_x, body.max_x, 10);
        assert_eq!(tab.calculate_pane_rects(body)[0].max_x, 160);
        tab.move_divider(0, body.min_x, body.max_x, 1270);
        assert_eq!(tab.calculate_pane_rects(body)[0].max_x, 1280 - 160);
    }
}
