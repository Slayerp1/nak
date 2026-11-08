use std::env;
use std::hint::black_box;
use std::time::{Duration, Instant};

use crate::pipeline::read_guest_elf;
use crate::sandbox::test_support::{TEST_KEY, signed_image, test_header};
use crate::sandbox::verify_nak;

const SAMPLES_VARIABLE: &str = "NAK_MEASURE_SAMPLES";
const DEFAULT_SAMPLES: usize = 10;
const MEASURED_HELLO_VERIFICATIONS: u64 = 100;
const MEASURED_LARGE_VERIFICATIONS: u64 = 10;
const LARGE_RODATA_BYTES: u32 = 4 * 1024 * 1024;
const LARGE_DATA_BYTES: u32 = 200 * 1024;

/// `run` returns the units of work it did. `NAK_MEASURE_SAMPLES=0` skips every run, so the process
/// does only the setup around the call. That is the floor `scripts/measure-counters.sh` subtracts.
pub(crate) fn measure(name: &str, unit: &str, mut run: impl FnMut() -> u64) -> Option<f64> {
    if cfg!(debug_assertions) {
        panic!(
            "{name} is timing a debug build. Run the measure tests with `cargo test --profile measure`."
        );
    }
    let samples = read_sample_count();
    if samples == 0 {
        return None;
    }
    let units = black_box(run());
    let mut times: Vec<Duration> = (0..samples)
        .map(|_| {
            let started = Instant::now();
            black_box(run());
            started.elapsed()
        })
        .collect();
    times.sort_unstable();
    let best = times[0].as_secs_f64();
    let median = times[samples / 2].as_secs_f64();
    let rate = units as f64 / best;
    println!(
        "{name}: {:.3} ms best, {:.3} ms median, {:.3} ns per {unit}, {:.1} M {unit}s/s",
        best * 1e3,
        median * 1e3,
        1e9 / rate,
        rate / 1e6
    );
    println!(
        "{name}: {} {unit}s in {} runs",
        units * (samples as u64 + 1),
        samples + 1
    );
    Some(rate)
}

fn read_sample_count() -> usize {
    env::var(SAMPLES_VARIABLE).map_or(DEFAULT_SAMPLES, |value| {
        value
            .parse()
            .unwrap_or_else(|_| panic!("{SAMPLES_VARIABLE} must be a count, found {value:?}"))
    })
}

#[test]
#[ignore]
fn measure_verify_nak_hello() {
    let image = nak_pack::pack(&read_guest_elf("hello"), &TEST_KEY)
        .unwrap()
        .image;
    let name = format!("verify_nak, hello.nak of {} bytes", image.len());
    measure(&name, "verification", || {
        for _ in 0..MEASURED_HELLO_VERIFICATIONS {
            verify_nak(black_box(&image)).unwrap();
        }
        MEASURED_HELLO_VERIFICATIONS
    });
}

#[test]
#[ignore]
fn measure_verify_nak_4mb() {
    let payload = vec![0; 4 + (LARGE_RODATA_BYTES + LARGE_DATA_BYTES) as usize];
    let image = signed_image(
        test_header(4, LARGE_RODATA_BYTES, LARGE_DATA_BYTES),
        &payload,
    );
    let name = format!("verify_nak, synthetic image of {} bytes", image.len());
    measure(&name, "verification", || {
        for _ in 0..MEASURED_LARGE_VERIFICATIONS {
            verify_nak(black_box(&image)).unwrap();
        }
        MEASURED_LARGE_VERIFICATIONS
    });
}
