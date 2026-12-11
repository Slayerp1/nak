//! Host operating system boundary for the window of the picture, a child of the window on Windows that keeps its size while
//! the window resizes, so a resize builds no swapchain.

pub use os::PictureWindow;

// @WORKAROUND The Windows driver of AMD (2026.04.17) takes 11 ms to build a swapchain, and the DWM stretches the picture of
// the old size until then, so the text trembles during a resize. A fixed driver does not remove it, since old drivers
// stay in use.
// Could try VK_EXT_swapchain_maintenance1 with a ONE_TO_ONE scaling once that driver offers it
#[cfg(windows)]
mod os {
    use std::ptr;
    use std::sync::OnceLock;

    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::Graphics::Gdi::CreateSolidBrush;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, GetSystemMetrics, RegisterClassW, SM_CXMAXTRACK, SM_CYMAXTRACK,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetWindowPos, WNDCLASSW, WS_CHILD, WS_DISABLED, WS_EX_NOPARENTNOTIFY,
        WS_VISIBLE,
    };
    use windows_sys::core::{PCWSTR, w};
    use winit::dpi::PhysicalSize;
    use winit::raw_window_handle::RawWindowHandle;

    const CLASS_NAME: PCWSTR = w!("nak_picture");

    pub struct PictureWindow {
        hwnd: HWND,
    }

    impl PictureWindow {
        // A disabled child takes no input, so the pointer and the keys stay with the window
        pub fn create(window: RawWindowHandle, size: PhysicalSize<u32>, background: [u8; 4]) -> Option<Self> {
            let RawWindowHandle::Win32(parent) = window else {
                return None;
            };
            if !register_class(background) {
                return None;
            }
            // @SAFETY The parent is a live window of this thread, the class is registered and every other pointer is null
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_NOPARENTNOTIFY,
                    CLASS_NAME,
                    ptr::null(),
                    WS_CHILD | WS_VISIBLE | WS_DISABLED,
                    0,
                    0,
                    size.width as i32,
                    size.height as i32,
                    parent.hwnd.get() as HWND,
                    ptr::null_mut(),
                    GetModuleHandleW(ptr::null()),
                    ptr::null(),
                )
            };
            (!hwnd.is_null()).then_some(Self { hwnd })
        }

        pub fn hwnd(&self) -> isize {
            self.hwnd as isize
        }

        /// The largest size a drag gives a window, all the screens together.
        pub fn find_largest_window_size(&self) -> PhysicalSize<u32> {
            // @SAFETY GetSystemMetrics takes no pointers and only reads one system value
            let [width, height] =
                [SM_CXMAXTRACK, SM_CYMAXTRACK].map(|metric| unsafe { GetSystemMetrics(metric) } as u32);
            PhysicalSize::new(width, height)
        }

        pub fn resize(&self, size: PhysicalSize<u32>) {
            // @SAFETY The HWND is the live child of this value
            unsafe {
                SetWindowPos(
                    self.hwnd,
                    ptr::null_mut(),
                    0,
                    0,
                    size.width as i32,
                    size.height as i32,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
    }

    impl Drop for PictureWindow {
        fn drop(&mut self) {
            // @SAFETY The HWND belongs to this thread, and a window that Windows destroyed with its parent only fails
            unsafe { DestroyWindow(self.hwnd) };
        }
    }

    // The class needs a brush, since a stock class such as STATIC paints its gray over the picture
    fn register_class(background: [u8; 4]) -> bool {
        static IS_REGISTERED: OnceLock<bool> = OnceLock::new();
        *IS_REGISTERED.get_or_init(|| {
            let [red, green, blue, _] = background.map(u32::from);
            // @SAFETY The name lives for the whole run, every other pointer is null, and the brush belongs to the class
            unsafe {
                let class = WNDCLASSW {
                    lpfnWndProc: Some(DefWindowProcW),
                    hInstance: GetModuleHandleW(ptr::null()),
                    hbrBackground: CreateSolidBrush(red | green << 8 | blue << 16),
                    lpszClassName: CLASS_NAME,
                    ..Default::default()
                };
                RegisterClassW(&raw const class) != 0
            }
        })
    }
}

#[cfg(target_os = "linux")]
mod os {
    use winit::dpi::PhysicalSize;
    use winit::raw_window_handle::RawWindowHandle;

    pub enum PictureWindow {}

    impl PictureWindow {
        pub fn create(_window: RawWindowHandle, _size: PhysicalSize<u32>, _background: [u8; 4]) -> Option<Self> {
            None
        }

        pub fn find_largest_window_size(&self) -> PhysicalSize<u32> {
            match *self {}
        }

        pub fn resize(&self, _size: PhysicalSize<u32>) {
            match *self {}
        }
    }
}
