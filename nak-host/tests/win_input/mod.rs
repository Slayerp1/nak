//! The window of a process of nak on Windows and the mouse and the keys that the end-to-end tests send to it with
//! SendInput, in the physical pixels of a process that is aware of the scale of each display.

use std::ptr;

use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT, SendInput,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetSystemMetrics, GetWindowThreadProcessId, IsWindowVisible, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

const WINDOW_CLASS: &str = "Window Class";
const ABSOLUTE_RANGE: i64 = 65_536;

pub fn use_physical_pixels() {
    // @SAFETY The call takes a constant context and changes only how this process reads coordinates
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

pub fn find_window(pid: u32) -> Option<HWND> {
    struct Search {
        pid: u32,
        window: HWND,
    }

    unsafe extern "system" fn visit(window: HWND, search: LPARAM) -> i32 {
        // @SAFETY EnumWindows passes back the pointer to the Search that find_window owns for the whole call
        let search = unsafe { &mut *(search as *mut Search) };
        let mut pid = 0;
        let mut class = [0u16; 64];
        // @SAFETY The window handle comes from EnumWindows and the buffers outlive both calls
        let class_len = unsafe {
            GetWindowThreadProcessId(window, &mut pid);
            GetClassNameW(window, class.as_mut_ptr(), class.len() as i32)
        };
        let class = String::from_utf16_lossy(&class[..class_len.max(0) as usize]);
        // @SAFETY The window handle comes from EnumWindows
        if pid == search.pid && class == WINDOW_CLASS && unsafe { IsWindowVisible(window) } != 0 {
            search.window = window;
            return 0;
        }
        1
    }

    let mut search = Search {
        pid,
        window: ptr::null_mut(),
    };
    // @SAFETY visit reads the Search through the pointer only while EnumWindows runs
    unsafe { EnumWindows(Some(visit), &mut search as *mut Search as LPARAM) };
    (!search.window.is_null()).then_some(search.window)
}

pub fn move_pointer(x: i32, y: i32) {
    send_inputs(&[create_move(x, y)]);
}

pub fn press_at(x: i32, y: i32, buttons: &[u32]) {
    let presses = buttons.iter().map(|&flags| create_mouse_input(flags, 0, 0));
    let inputs: Vec<INPUT> = [create_move(x, y)].into_iter().chain(presses).collect();
    send_inputs(&inputs);
}

pub fn send_mouse(flags: u32, dx: i32, dy: i32) {
    send_inputs(&[create_mouse_input(flags, dx, dy)]);
}

pub fn send_keys(keys: &[u16]) {
    let downs = keys.iter().map(|&key| create_key_input(key, 0, 0));
    let ups = keys.iter().rev().map(|&key| create_key_input(key, 0, KEYEVENTF_KEYUP));
    send_inputs(&downs.chain(ups).collect::<Vec<_>>());
}

// Characters reach the window as they are, whatever the layout of the keyboard
pub fn send_text(text: &str) {
    let inputs: Vec<INPUT> = text
        .encode_utf16()
        .flat_map(|unit| [0, KEYEVENTF_KEYUP].map(|up| create_key_input(0, unit, KEYEVENTF_UNICODE | up)))
        .collect();
    send_inputs(&inputs);
}

fn create_key_input(key: u16, scan: u16, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn create_move(x: i32, y: i32) -> INPUT {
    // @SAFETY GetSystemMetrics takes no pointers
    let [left, top, width, height] = [
        SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
        SM_CXVIRTUALSCREEN,
        SM_CYVIRTUALSCREEN,
    ]
    .map(|metric| i64::from(unsafe { GetSystemMetrics(metric) }));
    let dx = ((i64::from(x) - left) * ABSOLUTE_RANGE + width - 1) / width;
    let dy = ((i64::from(y) - top) * ABSOLUTE_RANGE + height - 1) / height;
    create_mouse_input(
        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        dx as i32,
        dy as i32,
    )
}

fn create_mouse_input(flags: u32, dx: i32, dy: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

// SendInput inserts the events of one call in a row, so input of the hand does not land between them
fn send_inputs(inputs: &[INPUT]) {
    // @SAFETY SendInput reads `inputs.len()` INPUTs from the slice, each of the size it is told
    let sent = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
    assert_eq!(sent as usize, inputs.len(), "Windows refused the input");
}
