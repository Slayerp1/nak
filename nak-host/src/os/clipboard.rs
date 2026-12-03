//! Host operating system boundary for the clipboard.
//! Wraps the native clipboard on Windows and the X11 CLIPBOARD selection on Linux, which a separate thread serves to other programs.
//! A test build keeps a written text in its thread and does not reach the clipboard of the system.

pub use os::read_clipboard;
#[cfg(test)]
pub use test_clipboard::take_copied_text;

pub fn write_clipboard(text: &str) {
    if cfg!(test) {
        #[cfg(test)]
        test_clipboard::write_clipboard(text);
    } else {
        os::write_clipboard(text);
    }
}

#[cfg(windows)]
mod os {
    use std::ptr;
    use std::slice;

    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
    };

    const CF_UNICODETEXT: u32 = 13;

    pub fn write_clipboard(text: &str) {
        let utf16: Vec<u16> = text.encode_utf16().chain([0]).collect();
        // @SAFETY GlobalLock returns a writable pointer to the utf16 length allocated by GlobalAlloc or null, and SetClipboardData owns the memory once it succeeds
        unsafe {
            if OpenClipboard(ptr::null_mut()) == 0 {
                return;
            }
            EmptyClipboard();
            let memory = GlobalAlloc(GMEM_MOVEABLE, utf16.len() * size_of::<u16>());
            let target = GlobalLock(memory).cast::<u16>();
            if target.is_null() {
                GlobalFree(memory);
            } else {
                ptr::copy_nonoverlapping(utf16.as_ptr(), target, utf16.len());
                GlobalUnlock(memory);
                if SetClipboardData(CF_UNICODETEXT, memory).is_null() {
                    GlobalFree(memory);
                }
            }
            CloseClipboard();
        }
    }

    pub fn read_clipboard() -> Option<String> {
        // @SAFETY GetClipboardData returns memory that stays valid while the clipboard is open, and GlobalSize bounds the UTF 16 units GlobalLock points at
        unsafe {
            if OpenClipboard(ptr::null_mut()) == 0 {
                return None;
            }
            let memory = GetClipboardData(CF_UNICODETEXT);
            let source = GlobalLock(memory).cast::<u16>();
            let text = (!source.is_null()).then(|| {
                let units = slice::from_raw_parts(source, GlobalSize(memory) / size_of::<u16>());
                let len = units
                    .iter()
                    .position(|&unit| unit == 0)
                    .unwrap_or(units.len());
                let text = String::from_utf16_lossy(&units[..len]);
                GlobalUnlock(memory);
                text
            });
            CloseClipboard();
            text
        }
    }
}

#[cfg(target_os = "linux")]
mod os {
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::sync::{Arc, Mutex, OnceLock, PoisonError};
    use std::thread;
    use std::time::Duration;

    use x11rb::connection::Connection;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::SELECTION_NOTIFY_EVENT;
    use x11rb::protocol::xproto::{
        Atom, AtomEnum, ConnectionExt, CreateWindowAux, EventMask, PropMode, SelectionNotifyEvent,
        SelectionRequestEvent, Window, WindowClass,
    };
    use x11rb::rust_connection::RustConnection;
    use x11rb::wrapper::ConnectionExt as _;
    use x11rb::{COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, CURRENT_TIME};

    const CLIPBOARD_READ_TIMEOUT: Duration = Duration::from_secs(1);
    const WHOLE_PROPERTY_UNITS: u32 = u32::MAX / 4;

    // The clipboard is the X11 CLIPBOARD selection, and on Wayland, Xwayland and the compositor pass it to and from Wayland windows
    pub fn write_clipboard(text: &str) {
        if let Some(clipboard) = Clipboard::get() {
            clipboard.write(text);
        }
    }

    pub fn read_clipboard() -> Option<String> {
        Clipboard::get()?.read()
    }

    #[rustfmt::skip]
    struct Clipboard {
        connection    : Arc<RustConnection>,
        window        : Window,
        atoms         : ClipboardAtoms,
        copied_text   : Arc<Mutex<String>>,
        fetched_texts : Mutex<Receiver<Option<String>>>,
    }

    impl Clipboard {
        fn get() -> Option<&'static Self> {
            static CLIPBOARD: OnceLock<Option<Clipboard>> = OnceLock::new();
            CLIPBOARD.get_or_init(Self::connect).as_ref()
        }

        fn connect() -> Option<Self> {
            let (connection, screen) = x11rb::connect(None).ok()?;
            let root = connection.setup().roots[screen].root;
            let window = connection.generate_id().ok()?;
            connection
                .create_window(
                    COPY_DEPTH_FROM_PARENT,
                    window,
                    root,
                    0,
                    0,
                    1,
                    1,
                    0,
                    WindowClass::INPUT_ONLY,
                    COPY_FROM_PARENT,
                    &CreateWindowAux::new(),
                )
                .ok()?;
            let atoms = ClipboardAtoms::intern(&connection)?;
            let connection = Arc::new(connection);
            let copied_text = Arc::new(Mutex::new(String::new()));
            let (sender, receiver) = mpsc::channel();
            let served_connection = Arc::clone(&connection);
            let served_text = Arc::clone(&copied_text);
            thread::spawn(move || {
                serve_clipboard(&served_connection, window, atoms, &served_text, &sender);
            });
            Some(Self {
                connection,
                window,
                atoms,
                copied_text,
                fetched_texts: Mutex::new(receiver),
            })
        }

        fn write(&self, text: &str) {
            *self
                .copied_text
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = text.to_owned();
            let _ = self.connection.set_selection_owner(
                self.window,
                self.atoms.clipboard,
                CURRENT_TIME,
            );
            let _ = self.connection.flush();
        }

        fn read(&self) -> Option<String> {
            let fetched_texts = self
                .fetched_texts
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            while fetched_texts.try_recv().is_ok() {}
            self.connection
                .convert_selection(
                    self.window,
                    self.atoms.clipboard,
                    self.atoms.utf8_string,
                    self.atoms.transfer_property,
                    CURRENT_TIME,
                )
                .ok()?;
            self.connection.flush().ok()?;
            fetched_texts.recv_timeout(CLIPBOARD_READ_TIMEOUT).ok()?
        }
    }

    #[derive(Clone, Copy)]
    struct ClipboardAtoms {
        clipboard: Atom,
        utf8_string: Atom,
        targets: Atom,
        transfer_property: Atom,
    }

    impl ClipboardAtoms {
        fn intern(connection: &RustConnection) -> Option<Self> {
            let intern = |name: &str| {
                let reply = connection.intern_atom(false, name.as_bytes()).ok()?;
                Some(reply.reply().ok()?.atom)
            };
            Some(Self {
                clipboard: intern("CLIPBOARD")?,
                utf8_string: intern("UTF8_STRING")?,
                targets: intern("TARGETS")?,
                transfer_property: intern("NAK_CLIPBOARD")?,
            })
        }
    }

    fn serve_clipboard(
        connection: &RustConnection,
        window: Window,
        atoms: ClipboardAtoms,
        copied_text: &Mutex<String>,
        fetched_texts: &Sender<Option<String>>,
    ) {
        while let Ok(event) = connection.wait_for_event() {
            match event {
                Event::SelectionRequest(request) => {
                    let copied_text = copied_text.lock().unwrap_or_else(PoisonError::into_inner);
                    answer_selection_request(connection, atoms, &request, &copied_text);
                }
                Event::SelectionNotify(_) => {
                    let _ = fetched_texts.send(read_fetched_text(connection, window, atoms));
                }
                _ => {}
            }
        }
    }

    fn answer_selection_request(
        connection: &RustConnection,
        atoms: ClipboardAtoms,
        request: &SelectionRequestEvent,
        copied_text: &str,
    ) {
        let (mode, requestor, property) = (PropMode::REPLACE, request.requestor, request.property);
        let is_stored = if request.target == atoms.targets {
            let targets = [atoms.targets, atoms.utf8_string];
            connection
                .change_property32(mode, requestor, property, AtomEnum::ATOM, &targets)
                .is_ok()
        } else if request.target == atoms.utf8_string {
            let text = copied_text.as_bytes();
            connection
                .change_property8(mode, requestor, property, atoms.utf8_string, text)
                .is_ok()
        } else {
            false
        };
        let notify = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: request.time,
            requestor,
            selection: request.selection,
            target: request.target,
            property: if is_stored {
                property
            } else {
                AtomEnum::NONE.into()
            },
        };
        let _ = connection.send_event(false, requestor, EventMask::NO_EVENT, notify);
        let _ = connection.flush();
    }

    fn read_fetched_text(
        connection: &RustConnection,
        window: Window,
        atoms: ClipboardAtoms,
    ) -> Option<String> {
        let reply = connection
            .get_property(
                true,
                window,
                atoms.transfer_property,
                AtomEnum::ANY,
                0,
                WHOLE_PROPERTY_UNITS,
            )
            .ok()?
            .reply()
            .ok()?;
        if reply.type_ != atoms.utf8_string {
            return None;
        }
        String::from_utf8(reply.value).ok()
    }
}

#[cfg(test)]
mod test_clipboard {
    use std::cell::RefCell;

    thread_local! {
        static COPIED_TEXT: RefCell<Option<String>> = const { RefCell::new(None) };
    }

    pub fn write_clipboard(text: &str) {
        COPIED_TEXT.set(Some(text.to_owned()));
    }

    pub fn take_copied_text() -> Option<String> {
        COPIED_TEXT.take()
    }
}
