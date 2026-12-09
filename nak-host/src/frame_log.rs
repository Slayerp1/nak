#![forbid(unsafe_code)]

use std::fmt::Write;

use crate::view::FrameTimings;

pub const RESERVED_FRAMES: usize = 16_384;
const LINE_BYTES: usize = 160;
const NO_INPUT: &str = "-";
const HEADER: &str = concat!(
    "at_us\tcause\tinput\tinput_to_present_us\tguest_ran\tinstructions\tguest_us\tpass0_us\t",
    "solve_us\tviews_solve_us\tshell_us\trecord_submit_us\tgpu_us\tframe_us\twait_us\t",
    "resizes\tpresented\tscroll_y\telements\tprimitives\n",
);

#[rustfmt::skip]
pub struct FrameRecord {
    pub at_us               : f64,
    pub cause               : &'static str,
    pub input               : Option<&'static str>,
    pub input_to_present_us : f64,
    pub has_rendered_guest  : bool,
    pub scroll_y            : i32,
    /// The `ScrollStates::epoch` of the active View, which moves with a scroll of any of its containers.
    pub scroll_epoch        : u64,
    pub timings             : FrameTimings,
}

pub fn format_frame_log(records: &[FrameRecord]) -> String {
    let mut text = String::with_capacity(HEADER.len() + records.len() * LINE_BYTES);
    text.push_str(HEADER);
    for record in records {
        let timings = &record.timings;
        let guest = record.has_rendered_guest.then_some(timings);
        let _ = write!(
            text,
            "{:.1}\t{}\t{}\t{:.1}\t{}\t{}\t{:.1}\t{:.1}\t",
            record.at_us,
            record.cause,
            record.input.unwrap_or(NO_INPUT),
            record.input_to_present_us,
            u8::from(record.has_rendered_guest),
            guest.map_or(0, |guest| guest.guest_fuel.instructions),
            guest.map_or(0.0, |guest| guest.guest_us),
            guest.map_or(0.0, |guest| guest.pass0_us),
        );
        let _ = writeln!(
            text,
            "{:.1}\t{:.1}\t{:.1}\t{:.1}\t{:.1}\t{:.1}\t{:.1}\t{}\t{}\t{}\t{}\t{}",
            timings.solve_us,
            timings.views_solve_us,
            timings.shell_us,
            timings.record_submit_us,
            timings.gpu_us,
            timings.frame_us,
            timings.wait_us,
            timings.resizes,
            timings.frames_presented,
            record.scroll_y,
            timings.elements,
            timings.total_primitives,
        );
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::RenderFuel;

    // Catches a column moved out of its place or written in another number format, which breaks the scripts that
    // read the log, a frame with no guest render that keeps the guest numbers of an earlier render, and a frame
    // with no input that writes no dash.
    #[test]
    fn the_log_writes_one_line_per_frame_and_zeros_for_a_frame_with_no_guest_render() {
        let timings = FrameTimings {
            guest_fuel: RenderFuel {
                instructions: 1234,
                instruction_limit: 5000,
            },
            guest_us: 812.5,
            pass0_us: 40.5,
            solve_us: 300.0,
            elements: 10_001,
            views_solve_us: 310.5,
            shell_us: 55.5,
            total_primitives: 20_345,
            record_submit_us: 20.5,
            gpu_us: 150.5,
            frame_us: 1400.5,
            wait_us: 3.5,
            resizes: 7,
            frames_presented: 42,
            ..FrameTimings::default()
        };
        let records = [
            FrameRecord {
                at_us: 1500.5,
                cause: "move",
                input: Some("move"),
                input_to_present_us: 5300.5,
                has_rendered_guest: true,
                scroll_y: 640,
                scroll_epoch: 0,
                timings,
            },
            FrameRecord {
                at_us: 1517.0,
                cause: "other",
                input: None,
                input_to_present_us: 0.0,
                has_rendered_guest: false,
                scroll_y: 640,
                scroll_epoch: 0,
                timings: FrameTimings {
                    frames_presented: 43,
                    ..timings
                },
            },
        ];
        let expected = concat!(
            "at_us\tcause\tinput\tinput_to_present_us\tguest_ran\tinstructions\tguest_us\tpass0_us\t",
            "solve_us\tviews_solve_us\tshell_us\trecord_submit_us\tgpu_us\tframe_us\twait_us\t",
            "resizes\tpresented\tscroll_y\telements\tprimitives\n",
            "1500.5\tmove\tmove\t5300.5\t1\t1234\t812.5\t40.5\t",
            "300.0\t310.5\t55.5\t20.5\t150.5\t1400.5\t3.5\t7\t42\t640\t10001\t20345\n",
            "1517.0\tother\t-\t0.0\t0\t0\t0.0\t0.0\t",
            "300.0\t310.5\t55.5\t20.5\t150.5\t1400.5\t3.5\t7\t43\t640\t10001\t20345\n",
        );
        assert_eq!(format_frame_log(&records), expected);
    }
}
