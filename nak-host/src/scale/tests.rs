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
