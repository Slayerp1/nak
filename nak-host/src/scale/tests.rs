use super::*;

const SCALES: [u16; 14] = [
    MIN_SCALE_PERMILLE,
    333,
    999,
    1000,
    1001,
    1083,
    1250,
    1500,
    1999,
    2000,
    2750,
    7777,
    9999,
    MAX_SCALE_PERMILLE,
];

#[test]
fn an_element_converts_to_the_same_device_pixels_as_field_by_field() {
    for scale_permille in SCALES {
        for px in 0..=u16::MAX {
            let elem = UiElement {
                id: 0x0123_4567_89AB_CDEF,
                parent_idx: 7,
                layout_flags: if px % 3 == 0 {
                    LAYOUT_WIDTH_PERMILLE
                } else {
                    0
                },
                text_offset: 9,
                text_len: 11,
                width: px,
                height: px.wrapping_add(1),
                padding: [px, px.wrapping_mul(3), px.wrapping_add(2), !px],
                font_size: px.wrapping_mul(5),
                gap: px.rotate_left(4),
                bg_color: 0xAABB_CCDD,
                border_color: 0x1122_3344,
                text_color: 0x5566_7788,
                corner_radius: px.wrapping_mul(7),
                border_width: px as u8,
                shadow_blur: (px >> 8) as u8,
                ext_idx: 0xDEAD_BEEF,
                role: 3,
                dir_and_level: 5,
                a11y_flags: 0xF00F,
            };
            assert_eq!(
                scale_element(&elem, scale_permille),
                scale_element_by_field(&elem, scale_permille),
                "{px} at {scale_permille}"
            );
        }
    }
}

// Catches a zoom of a display at the end of the range that leaves the range of a scale, and a step that runs past either end
// of the zooms or skips one.
#[test]
fn a_zoom_stays_inside_the_range_of_a_scale_and_a_step_moves_one_zoom_and_stops_at_the_ends() {
    assert_eq!(compose_scale(MIN_SCALE_PERMILLE, 50), MIN_SCALE_PERMILLE);
    assert_eq!(compose_scale(MAX_SCALE_PERMILLE, 300), MAX_SCALE_PERMILLE);
    assert_eq!(compose_scale(1250, 110), 1375);
    let last = ZOOM_STEPS.len() - 1;
    for (index, zoom_pct) in ZOOM_STEPS.into_iter().enumerate() {
        assert_eq!(find_zoom_step(zoom_pct, 0), zoom_pct);
        assert_eq!(
            find_zoom_step(zoom_pct, 1),
            ZOOM_STEPS[(index + 1).min(last)]
        );
        assert_eq!(
            find_zoom_step(zoom_pct, -1),
            ZOOM_STEPS[index.saturating_sub(1)]
        );
        assert_eq!(find_zoom_step(zoom_pct, i32::MAX), ZOOM_STEPS[last]);
        assert_eq!(find_zoom_step(zoom_pct, i32::MIN), ZOOM_STEPS[0]);
    }
}

#[test]
fn a_length_past_the_range_of_a_u32_product_converts_at_every_scale() {
    for scale_permille in SCALES {
        for px in [429_497, 1 << 24, u32::MAX] {
            let expected = u64::from(px) * u64::from(scale_permille) / 1000;
            assert_eq!(
                u64::from(to_device_px(px, scale_permille)),
                expected.min(u32::MAX.into()),
                "{px} at {scale_permille}"
            );
        }
    }
}

// Catches a progress above 0 up to the floor or below 1 from the ceil, a smoothstep or a line with another curve between them,
// a smoothstep that overflows `u64` at the ceil, and a length that misses its floor at 0 or its full size at 1 or rounds
// toward 0 when its floor lies above its full size.
#[test]
fn the_cq_progress_runs_from_0_at_the_floor_to_1_at_the_ceil_and_a_length_from_its_floor_to_its_full_size()
 {
    let half = CQ_PROGRESS_ONE / 2;
    for is_linear in [false, true] {
        let progress = |inner_w| calculate_cq_progress(inner_w, 100, 300, is_linear);
        assert_eq!([progress(0), progress(100)], [0; 2]);
        assert_eq!(
            [progress(300), progress(i64::from(u16::MAX))],
            [CQ_PROGRESS_ONE; 2]
        );
        assert_eq!(progress(200), half);
    }
    for [floor, ceil] in [[600, 600], [600, 400]] {
        let progress = |inner_w| calculate_cq_progress(inner_w, floor, ceil, false);
        assert_eq!([progress(600), progress(601)], [0, CQ_PROGRESS_ONE]);
    }
    assert_eq!(calculate_cq_progress(150, 100, 300, false), 10_240);
    assert_eq!(calculate_cq_progress(150, 100, 300, true), 16_384);
    let lengths = |floor_px, full_px, progress: [u32; 3]| {
        progress.map(|progress| calculate_cq_length(floor_px, full_px, progress))
    };
    assert_eq!(lengths(10, 30, [0, half, CQ_PROGRESS_ONE]), [10, 20, 30]);
    assert_eq!(
        lengths(30, 10, [0, half + 1, CQ_PROGRESS_ONE]),
        [30, 19, 10]
    );
}
