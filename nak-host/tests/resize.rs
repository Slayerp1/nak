//! A resize of the window of nak on Windows, run through the real binary, and a drag of its corner with the mouse through
//! the size loop of Windows.
#![cfg(windows)]
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    reason = "a panic of a helper of the test fails the test with its message"
)]

use std::env;
use std::fs;
use std::path::Path;
use std::process::{self, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, HTBOTTOMRIGHT, HWND_TOPMOST, PostMessageW, SWP_SHOWWINDOW, SendMessageW, SetWindowPos, WM_CLOSE,
    WM_NCHITTEST,
};

use win_input::{find_window, move_pointer, send_mouse, use_physical_pixels};

#[allow(dead_code, reason = "each test file sends some of the inputs")]
mod win_input;

const NAK: &str = env!("CARGO_BIN_EXE_nak");
const ANIMATION_PACK: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../animation.nak");
const WINDOW_AT: [i32; 4] = [100, 100, 900, 700];
const WINDOW_WAIT: Duration = Duration::from_secs(20);
const POLL_WAIT: Duration = Duration::from_millis(50);
const SETTLE_TIME: Duration = Duration::from_millis(1500);
const CORNER_SEARCH_PX: i32 = 16;
const MOVE_INTERVAL: Duration = Duration::from_millis(2);
const MOVES_PER_SWEEP: i32 = 200;
const FIRST_DRAG: Duration = Duration::from_millis(1500);
const REST: Duration = Duration::from_millis(300);
const SECOND_DRAG: Duration = Duration::from_millis(1000);
const REST_GAP_US: f64 = 200_000.0;
const MIN_RESIZES: usize = 100;

// Catches a resize that builds a swapchain for a size, which takes 11 ms on the driver of AMD and shakes the text while the
// window resizes.
#[test]
#[ignore = "opens a window of nak and resizes it for 20 s"]
fn a_resize_draws_every_size_in_the_first_swapchain() {
    let data_dir = env::temp_dir().join(format!("nak-resize-{}", process::id()));
    fs::create_dir_all(&data_dir).expect("the data folder");
    let mut command = Command::new(NAK);
    command
        .arg("--measure-resize")
        .env("NAK_DATA_DIR", &data_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = end_with_the_test(&mut command, &data_dir).spawn().expect("nak runs");
    let stdin = child.stdin.take();
    let output = child.wait_with_output().expect("nak exits");
    drop(stdin);
    let _ = fs::remove_dir_all(&data_dir);
    let printed = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "nak failed: {printed}");
    let read_count = |name: &str| -> u64 {
        let line = printed.lines().find_map(|line| line.strip_prefix(name));
        line.unwrap_or_else(|| panic!("no {name} in: {printed}"))
            .trim()
            .parse()
            .expect("a count")
    };
    assert!(read_count("resizes_drawn") > 0, "the window did not resize: {printed}");
    assert_eq!(read_count("swapchains_built"), 1);
    assert!(
        !printed.contains("validation "),
        "the validation layer reports an error: {printed}"
    );
}

// Catches an animation that stops while the hand rests on the border with the button down, since the size loop of
// Windows gives the event loop no timed wake, and a drag that does not reach the size loop. NAK_TEST_GPU names the GPU
// of the window, the first one by default.
#[test]
#[ignore = "opens a window of nak and drags its corner with the mouse for 3 s"]
fn a_drag_of_the_corner_resizes_the_window_and_the_animation_goes_on_while_the_hand_rests() {
    use_physical_pixels();
    let data_dir = env::temp_dir().join(format!("nak-drag-{}", process::id()));
    fs::create_dir_all(&data_dir).expect("the data folder");
    let frame_log = data_dir.join("frames.tsv");
    let mut command = Command::new(NAK);
    command
        .arg(ANIMATION_PACK)
        .args(["--present", "fifo", "--frame-log"])
        .arg(&frame_log)
        .env("NAK_DATA_DIR", &data_dir);
    if let Some(gpu) = env::var_os("NAK_TEST_GPU") {
        command.arg("--gpu").arg(gpu);
    }
    let mut child = end_with_the_test(&mut command, &data_dir).spawn().expect("nak runs");
    let window = wait_for_window(child.id());
    let [x, y, width, height] = WINDOW_AT;
    // @SAFETY The window handle comes from EnumWindows for the process of the test
    unsafe { SetWindowPos(window, HWND_TOPMOST, x, y, width, height, SWP_SHOWWINDOW) };
    thread::sleep(SETTLE_TIME);
    let [corner_x, corner_y] = find_resize_corner(window);
    move_pointer(corner_x, corner_y);
    thread::sleep(POLL_WAIT);
    send_mouse(MOUSEEVENTF_LEFTDOWN, 0, 0);
    let mut moves = 0;
    drag_corner([corner_x, corner_y], FIRST_DRAG, &mut moves);
    thread::sleep(REST);
    drag_corner([corner_x, corner_y], SECOND_DRAG, &mut moves);
    send_mouse(MOUSEEVENTF_LEFTUP, 0, 0);
    thread::sleep(POLL_WAIT);
    // @SAFETY The window handle comes from EnumWindows, and a message to a closed window fails without harm
    unsafe { PostMessageW(window, WM_CLOSE, 0, 0) };
    let status = child.wait().expect("nak exits");
    let frames = read_frames(&frame_log);
    let _ = fs::remove_dir_all(&data_dir);
    assert!(status.success(), "nak failed");

    let resizes: Vec<usize> = (0..frames.len()).filter(|&index| frames[index].1 == "resize").collect();
    let mut rest_frames = 0;
    for pair in resizes.windows(2) {
        if frames[pair[1]].0 - frames[pair[0]].0 >= REST_GAP_US {
            rest_frames += pair[1] - pair[0] - 1;
        }
    }
    assert!(
        resizes.len() >= MIN_RESIZES,
        "the drag resized the window {} times",
        resizes.len()
    );
    assert!(rest_frames > 0, "the animation drew no frame while the hand rested");
}

// A nak with the e2e-test feature and a status log ends at the end of its stdin, which closes when this process ends
fn end_with_the_test<'a>(command: &'a mut Command, data_dir: &Path) -> &'a mut Command {
    command
        .env("NAK_E2E_STATUS_LOG", data_dir.join("status.log"))
        .stdin(Stdio::piped())
}

// The drag goes up and left from the corner and back, one pixel a move on each axis
fn drag_corner(corner: [i32; 2], length: Duration, moves: &mut i32) {
    let started = Instant::now();
    while started.elapsed() < length {
        thread::sleep(MOVE_INTERVAL);
        *moves += 1;
        let phase = *moves % (2 * MOVES_PER_SWEEP);
        let offset = phase.min(2 * MOVES_PER_SWEEP - phase);
        move_pointer(corner[0] - offset, corner[1] - offset);
    }
}

fn wait_for_window(pid: u32) -> HWND {
    let started = Instant::now();
    loop {
        if let Some(window) = find_window(pid) {
            return window;
        }
        assert!(started.elapsed() < WINDOW_WAIT, "no window of nak");
        thread::sleep(POLL_WAIT);
    }
}

// The border that sizes a window on Windows 11 lies outside its visible frame, so the point comes from the hit test
fn find_resize_corner(window: HWND) -> [i32; 2] {
    let mut rect = RECT::default();
    // @SAFETY The window handle comes from EnumWindows and the call writes one RECT into a local
    unsafe { GetWindowRect(window, &mut rect) };
    for inset in 1..=CORNER_SEARCH_PX {
        let [x, y] = [rect.right - inset, rect.bottom - inset];
        let point = (((y & 0xFFFF) << 16) | (x & 0xFFFF)) as LPARAM;
        // @SAFETY The window handle comes from EnumWindows, and WM_NCHITTEST reads only the point in its LPARAM
        if unsafe { SendMessageW(window, WM_NCHITTEST, 0, point) } == HTBOTTOMRIGHT as isize {
            return [x, y];
        }
    }
    panic!("no point near the bottom right corner sizes the window");
}

// Each row of the frame log holds the time of the frame and its cause in the first two columns
fn read_frames(path: &Path) -> Vec<(f64, String)> {
    let text = fs::read_to_string(path).expect("the frame log");
    text.lines()
        .skip(1)
        .map(|line| {
            let mut columns = line.split('\t');
            let at_us = columns.next().and_then(|at| at.parse().ok()).expect("a time");
            (at_us, columns.next().expect("a cause").to_owned())
        })
        .collect()
}
