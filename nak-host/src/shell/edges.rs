use crate::gpu_primitive::GpuPrimitive;
use crate::layout::ClipRect;
use crate::renderer::CLEAR_RGBA;

// On Windows the image is larger than the window, and during a resize the part past the right and the bottom of the window
// shows for a frame, so each area of `areas`, a View or a bar, continues there in its color
pub(super) fn write_edge_boxes(
    out: &mut [GpuPrimitive],
    window: ClipRect,
    image: ClipRect,
    areas: impl Iterator<Item = (ClipRect, u32)>,
) -> usize {
    let boxes = areas
        .filter(|&(_, color)| color != u32::from_be_bytes(CLEAR_RGBA))
        .flat_map(|(area, color)| {
            let is_at_bottom = area.max_y == window.max_y;
            let right = ClipRect {
                min_x: window.max_x,
                max_x: image.max_x,
                max_y: if is_at_bottom { image.max_y } else { area.max_y },
                ..area
            };
            let below = ClipRect {
                min_y: window.max_y,
                max_y: image.max_y,
                ..area
            };
            let right = (area.max_x == window.max_x).then_some((right, color));
            right.into_iter().chain(is_at_bottom.then_some((below, color)))
        })
        .filter(|(rect, _)| rect.max_x > rect.min_x && rect.max_y > rect.min_y);
    let mut count = 0;
    for (slot, (rect, color)) in out.iter_mut().zip(boxes) {
        *slot = GpuPrimitive {
            pos: [rect.min_x as f32, rect.min_y as f32],
            size: [(rect.max_x - rect.min_x) as f32, (rect.max_y - rect.min_y) as f32],
            bg_color: color,
            clip_min_xy: GpuPrimitive::pack_xy(rect.min_x as u16, rect.min_y as u16),
            clip_max_xy: GpuPrimitive::pack_xy(rect.max_x as u16, rect.max_y as u16),
            ..GpuPrimitive::default()
        };
        count += 1;
    }
    count
}
