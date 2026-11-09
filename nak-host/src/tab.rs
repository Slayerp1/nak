#![forbid(unsafe_code)]

use crate::layout::ClipRect;
use crate::view::View;

const DIVIDER_SCALE: i64 = 10_000;
const DIVIDER_CENTER: u16 = 5_000;

pub struct Tab {
    pub serial: u32,
    pub views: Vec<View>,
    pub split: SplitLayout,
    pub dividers: [u16; 2],
    pub active_view: usize,
    pub open_error: Option<String>,
}

impl Tab {
    pub fn new(serial: u32, view: View) -> Self {
        Self {
            serial,
            views: vec![view],
            split: SplitLayout::Single,
            dividers: [DIVIDER_CENTER; 2],
            active_view: 0,
            open_error: None,
        }
    }

    pub fn get_active_view(&self) -> &View {
        &self.views[self.active_view]
    }

    pub fn get_active_view_mut(&mut self) -> &mut View {
        &mut self.views[self.active_view]
    }

    pub fn calculate_view_rects(&self, area: ClipRect) -> [ClipRect; 4] {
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
}

#[derive(Copy, Clone)]
pub enum SplitLayout {
    Single,
    Columns,
    Rows,
    Grid2x2,
}

fn calculate_cut(length: i32, divider: u16) -> i32 {
    (i64::from(length.max(0)) * i64::from(divider) / DIVIDER_SCALE) as i32
}
