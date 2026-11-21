use core::ffi::{CStr, VaList, c_char, c_int, c_long, c_uint, c_void};
use core::ptr;

use nak_sdk::heap_alloc;

use crate::Global;

const WAD: &[u8] = include_bytes!(env!("DOOM_WAD"));
const WAD_NAME: &[u8] = b"doom1.wad";
const SAVE_FILE_CAPACITY: usize = 0x2c000;
const SAVE_FILE_COUNT: usize = 7;
const FILE_NAME_CAPACITY: usize = 64;
const MESSAGE_CAPACITY: usize = 256;
const ALLOC_HEADER: usize = 8;
const U32_DIGITS: usize = 10;
const SEEK_SET: c_int = 0;
const SEEK_CUR: c_int = 1;
const SEEK_END: c_int = 2;

static WAD_FILE: Global<MemoryFile> = Global::new(MemoryFile {
    bytes: WAD.as_ptr().cast_mut(),
    len: WAD.len(),
    capacity: 0,
    position: 0,
});
static SAVE_FILES: Global<[SaveFile; SAVE_FILE_COUNT]> = Global::new(
    [const {
        SaveFile {
            name: [0; FILE_NAME_CAPACITY],
            name_len: 0,
            file: MemoryFile {
                bytes: ptr::null_mut(),
                len: 0,
                capacity: 0,
                position: 0,
            },
        }
    }; SAVE_FILE_COUNT],
);

static FILE_OPENED: Global<bool> = Global::new(false);
static STOP_MESSAGE: Global<StopMessage> = Global::new(StopMessage {
    bytes: [0; MESSAGE_CAPACITY],
    len: 0,
});

unsafe extern "C" {
    static mut precache: c_uint;
}

#[unsafe(no_mangle)]
pub static stderr: usize = 0;
#[unsafe(no_mangle)]
pub static mut errno: c_int = 0;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn malloc(size: usize) -> *mut c_void {
    unsafe { allocate_block(size) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn calloc(count: usize, size: usize) -> *mut c_void {
    let total = count * size;
    unsafe {
        let block = allocate_block(total);
        if !block.is_null() {
            ptr::write_bytes(block.cast::<u8>(), 0, total);
        }
        block
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn realloc(old: *mut c_void, size: usize) -> *mut c_void {
    unsafe {
        let block = allocate_block(size);
        if !old.is_null() && !block.is_null() {
            let old_size = old.cast::<u8>().sub(ALLOC_HEADER).cast::<usize>().read();
            ptr::copy_nonoverlapping(old.cast::<u8>(), block.cast::<u8>(), old_size.min(size));
        }
        block
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn free(_block: *mut c_void) {}

#[unsafe(no_mangle)]
pub extern "C" fn system(_command: *const c_char) -> c_int {
    -1
}

#[unsafe(no_mangle)]
pub extern "C" fn mkdir(_path: *const c_char, _mode: u32) -> c_int {
    -1
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn remove(path: *const c_char) -> c_int {
    let name = unsafe { CStr::from_ptr(path) }.to_bytes();
    match unsafe { find_save_file(name) } {
        Some(save) => {
            save.name_len = 0;
            0
        }
        None => -1,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rename(from: *const c_char, to: *const c_char) -> c_int {
    let (from, to) = unsafe {
        (
            CStr::from_ptr(from).to_bytes(),
            CStr::from_ptr(to).to_bytes(),
        )
    };
    if to.len() > FILE_NAME_CAPACITY {
        return -1;
    }
    unsafe {
        if find_save_file(from).is_none() {
            return -1;
        }
        if let Some(target) = find_save_file(to) {
            target.name_len = 0;
        }
        if let Some(save) = find_save_file(from) {
            save.set_name(to);
        }
    }
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn abs(value: c_int) -> c_int {
    value.wrapping_abs()
}

#[unsafe(no_mangle)]
pub extern "C" fn fabs(value: f64) -> f64 {
    value.abs()
}

#[unsafe(no_mangle)]
pub extern "C" fn atoi(_text: *const c_char) -> c_int {
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn toupper(c: c_int) -> c_int {
    if (c_int::from(b'a')..=c_int::from(b'z')).contains(&c) {
        c - 32
    } else {
        c
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strcmp(a: *const c_char, b: *const c_char) -> c_int {
    unsafe { strncmp(a, b, usize::MAX) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strncmp(a: *const c_char, b: *const c_char, n: usize) -> c_int {
    unsafe { compare_bytes(a, b, n, |byte| byte) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strcasecmp(a: *const c_char, b: *const c_char) -> c_int {
    unsafe { strncasecmp(a, b, usize::MAX) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strncasecmp(a: *const c_char, b: *const c_char, n: usize) -> c_int {
    unsafe { compare_bytes(a, b, n, |byte| byte.to_ascii_lowercase()) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strchr(text: *const c_char, c: c_int) -> *mut c_char {
    let bytes = unsafe { CStr::from_ptr(text) }.to_bytes_with_nul();
    match bytes.iter().position(|&byte| byte == c as u8) {
        Some(i) => unsafe { text.add(i) as *mut c_char },
        None => ptr::null_mut(),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strrchr(text: *const c_char, c: c_int) -> *mut c_char {
    let bytes = unsafe { CStr::from_ptr(text) }.to_bytes_with_nul();
    match bytes.iter().rposition(|&byte| byte == c as u8) {
        Some(i) => unsafe { text.add(i) as *mut c_char },
        None => ptr::null_mut(),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strncpy(dst: *mut c_char, src: *const c_char, n: usize) -> *mut c_char {
    let mut i = 0;
    unsafe {
        while i < n && *src.add(i) != 0 {
            *dst.add(i) = *src.add(i);
            i += 1;
        }
        while i < n {
            *dst.add(i) = 0;
            i += 1;
        }
    }
    dst
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strdup(text: *const c_char) -> *mut c_char {
    unsafe {
        let len = CStr::from_ptr(text).count_bytes() + 1;
        let copy = malloc(len).cast::<c_char>();
        if !copy.is_null() {
            ptr::copy_nonoverlapping(text, copy, len);
        }
        copy
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fopen(path: *const c_char, mode: *const c_char) -> *mut c_void {
    unsafe { *FILE_OPENED.as_ptr() = true };
    let name = unsafe { CStr::from_ptr(path) }.to_bytes();
    let base = match name.iter().rposition(|&c| c == b'/' || c == b'\\') {
        Some(i) => &name[i + 1..],
        None => name,
    };
    if base.eq_ignore_ascii_case(WAD_NAME) {
        let wad = unsafe { &mut *WAD_FILE.as_ptr() };
        wad.position = 0;
        return ptr::from_mut(wad).cast();
    }
    let is_writing = unsafe { *mode } == b'w' as c_char;
    let save = unsafe {
        if is_writing {
            create_save_file(name)
        } else {
            find_save_file(name)
        }
    };
    let Some(save) = save else {
        return ptr::null_mut();
    };
    save.file.position = 0;
    if is_writing {
        save.file.len = 0;
    } else {
        // @PERF G_DoLoadGame opens the save before it loads the level, and the precache stays off for that load, which
        // keeps the load tic of E1M6 on Ultra-Violence at 6.90 M instructions
        unsafe { precache = 0 };
    }
    ptr::from_mut(&mut save.file).cast()
}

#[unsafe(no_mangle)]
pub extern "C" fn fclose(_file: *mut c_void) -> c_int {
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn fflush(_file: *mut c_void) -> c_int {
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fread(
    buffer: *mut c_void,
    size: usize,
    count: usize,
    file: *mut c_void,
) -> usize {
    let file = unsafe { &mut *file.cast::<MemoryFile>() };
    if size * count == 1 {
        if file.position >= file.len {
            return 0;
        }
        unsafe { *buffer.cast::<u8>() = *file.bytes.add(file.position) };
        file.position += 1;
        return 1;
    }
    if size == 0 {
        return 0;
    }
    let items = count.min(file.len.saturating_sub(file.position) / size);
    let bytes = items * size;
    unsafe { ptr::copy_nonoverlapping(file.bytes.add(file.position), buffer.cast::<u8>(), bytes) };
    file.position += bytes;
    items
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fwrite(
    buffer: *const c_void,
    size: usize,
    count: usize,
    file: *mut c_void,
) -> usize {
    let file = unsafe { &mut *file.cast::<MemoryFile>() };
    let bytes = size * count;
    if bytes == 1 && file.position < file.capacity {
        unsafe { *file.bytes.add(file.position) = *buffer.cast::<u8>() };
        file.position += 1;
        file.len = file.len.max(file.position);
        return count;
    }
    let kept = bytes.min(file.capacity.saturating_sub(file.position));
    unsafe { ptr::copy_nonoverlapping(buffer.cast::<u8>(), file.bytes.add(file.position), kept) };
    file.position += bytes;
    file.len = file.len.max(file.position.min(file.capacity));
    count
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fseek(file: *mut c_void, offset: c_long, whence: c_int) -> c_int {
    let file = unsafe { &mut *file.cast::<MemoryFile>() };
    let base = match whence {
        SEEK_SET => 0,
        SEEK_CUR => file.position as c_long,
        SEEK_END => file.len as c_long,
        _ => return -1,
    };
    let position = base + offset;
    if position < 0 {
        return -1;
    }
    file.position = position as usize;
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ftell(file: *mut c_void) -> c_long {
    unsafe { (*file.cast::<MemoryFile>()).position as c_long }
}

#[unsafe(no_mangle)]
pub extern "C" fn puts(_text: *const c_char) -> c_int {
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn putchar(c: c_int) -> c_int {
    c
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn printf(_format: *const c_char, _args: ...) -> c_int {
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn fprintf(_file: *mut c_void, _format: *const c_char, _args: ...) -> c_int {
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vfprintf(
    _file: *mut c_void,
    format: *const c_char,
    mut args: VaList,
) -> c_int {
    let message = unsafe { &mut *STOP_MESSAGE.as_ptr() };
    let mut out = BufferOut {
        buffer: message.bytes.as_mut_ptr(),
        capacity: MESSAGE_CAPACITY,
        len: 0,
    };
    unsafe { write_formatted(&mut out, format, &mut args) };
    message.len = out.len.min(MESSAGE_CAPACITY - 1);
    out.len as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn snprintf(
    buffer: *mut c_char,
    n: usize,
    format: *const c_char,
    args: ...
) -> c_int {
    unsafe { vsnprintf(buffer, n, format, args) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vsnprintf(
    buffer: *mut c_char,
    n: usize,
    format: *const c_char,
    mut args: VaList,
) -> c_int {
    let mut out = BufferOut {
        buffer: buffer.cast(),
        capacity: n,
        len: 0,
    };
    unsafe { write_formatted(&mut out, format, &mut args) };
    if n > 0 {
        unsafe { *out.buffer.add(out.len.min(n - 1)) = 0 };
    }
    out.len as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sscanf(_text: *const c_char, _format: *const c_char, _args: ...) -> c_int {
    0
}

pub(crate) fn set_stop_message(text: &str) {
    let message = unsafe { &mut *STOP_MESSAGE.as_ptr() };
    let len = text.len().min(MESSAGE_CAPACITY - 1);
    message.bytes[..len].copy_from_slice(&text.as_bytes()[..len]);
    message.len = len;
}

pub(crate) fn take_file_opened() -> bool {
    unsafe { core::mem::replace(&mut *FILE_OPENED.as_ptr(), false) }
}

pub(crate) fn get_stop_message() -> &'static str {
    let message = unsafe { &*STOP_MESSAGE.as_ptr() };
    core::str::from_utf8(&message.bytes[..message.len]).unwrap_or_default()
}

struct MemoryFile {
    bytes: *mut u8,
    len: usize,
    capacity: usize,
    position: usize,
}

struct SaveFile {
    name: [u8; FILE_NAME_CAPACITY],
    name_len: usize,
    file: MemoryFile,
}

impl SaveFile {
    fn get_name(&self) -> &[u8] {
        &self.name[..self.name_len]
    }

    fn set_name(&mut self, name: &[u8]) {
        self.name[..name.len()].copy_from_slice(name);
        self.name_len = name.len();
    }
}

struct StopMessage {
    bytes: [u8; MESSAGE_CAPACITY],
    len: usize,
}

struct BufferOut {
    buffer: *mut u8,
    capacity: usize,
    len: usize,
}

impl BufferOut {
    fn push(&mut self, byte: u8) {
        if self.len + 1 < self.capacity {
            unsafe { *self.buffer.add(self.len) = byte };
        }
        self.len += 1;
    }

    fn push_fill(&mut self, byte: u8, count: usize) {
        for _ in 0..count {
            self.push(byte);
        }
    }

    fn push_bytes(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.push(byte);
        }
    }
}

unsafe fn allocate_block(size: usize) -> *mut c_void {
    let Some(block) = heap_alloc((size + ALLOC_HEADER) as u32, 8) else {
        return ptr::null_mut();
    };
    unsafe {
        block.cast::<usize>().write(size);
        block.add(ALLOC_HEADER).cast()
    }
}

unsafe fn find_save_file(name: &[u8]) -> Option<&'static mut SaveFile> {
    let saves = unsafe { &mut *SAVE_FILES.as_ptr() };
    saves
        .iter_mut()
        .find(|save| save.name_len > 0 && save.get_name() == name)
}

unsafe fn create_save_file(name: &[u8]) -> Option<&'static mut SaveFile> {
    if name.is_empty() || name.len() > FILE_NAME_CAPACITY {
        return None;
    }
    if let Some(save) = unsafe { find_save_file(name) } {
        return Some(save);
    }
    let saves = unsafe { &mut *SAVE_FILES.as_ptr() };
    let save = saves.iter_mut().find(|save| save.name_len == 0)?;
    if save.file.bytes.is_null() {
        save.file.bytes = heap_alloc(SAVE_FILE_CAPACITY as u32, 4)?;
        save.file.capacity = SAVE_FILE_CAPACITY;
    }
    save.set_name(name);
    Some(save)
}

unsafe fn compare_bytes(
    a: *const c_char,
    b: *const c_char,
    n: usize,
    fold: impl Fn(u8) -> u8,
) -> c_int {
    let (a, b) = (a.cast::<u8>(), b.cast::<u8>());
    for i in 0..n {
        let (x, y) = unsafe { (fold(*a.add(i)), fold(*b.add(i))) };
        if x != y || x == 0 {
            return c_int::from(x) - c_int::from(y);
        }
    }
    0
}

unsafe fn write_formatted(out: &mut BufferOut, format: *const c_char, args: &mut VaList) {
    let format = unsafe { CStr::from_ptr(format) }.to_bytes();
    let mut i = 0;
    while i < format.len() {
        let start = i;
        i += 1;
        if format[start] != b'%' {
            out.push(format[start]);
            continue;
        }
        let is_zero_padded = format.get(i) == Some(&b'0');
        let width = read_number(format, &mut i);
        let precision = if format.get(i) == Some(&b'.') {
            i += 1;
            Some(read_number(format, &mut i))
        } else {
            None
        };
        match format.get(i) {
            Some(b'd' | b'i') => {
                let value = unsafe { args.next_arg::<c_int>() };
                write_integer(out, value, width, precision, is_zero_padded);
            }
            Some(b's') => {
                let text = unsafe { CStr::from_ptr(args.next_arg::<*const c_char>()) }.to_bytes();
                let text = &text[..text.len().min(precision.unwrap_or(usize::MAX))];
                out.push_fill(b' ', width.saturating_sub(text.len()));
                out.push_bytes(text);
            }
            _ => {
                let end = (i + 1).min(format.len());
                out.push_bytes(&format[start..end]);
            }
        }
        i += 1;
    }
}

fn read_number(format: &[u8], i: &mut usize) -> usize {
    let mut value = 0;
    while let Some(digit) = format.get(*i).filter(|byte| byte.is_ascii_digit()) {
        value = value * 10 + usize::from(digit - b'0');
        *i += 1;
    }
    value
}

fn write_integer(
    out: &mut BufferOut,
    value: c_int,
    width: usize,
    precision: Option<usize>,
    is_zero_padded: bool,
) {
    let mut digits = [0u8; U32_DIGITS];
    let mut count = 0;
    let mut magnitude = value.unsigned_abs();
    loop {
        count += 1;
        digits[U32_DIGITS - count] = b'0' + (magnitude % 10) as u8;
        magnitude /= 10;
        if magnitude == 0 {
            break;
        }
    }
    let zeros = precision.unwrap_or(0).saturating_sub(count);
    let fill = width.saturating_sub(usize::from(value < 0) + zeros + count);
    let fills_with_zeros = is_zero_padded && precision.is_none();
    if !fills_with_zeros {
        out.push_fill(b' ', fill);
    }
    if value < 0 {
        out.push(b'-');
    }
    if fills_with_zeros {
        out.push_fill(b'0', fill);
    }
    out.push_fill(b'0', zeros);
    out.push_bytes(&digits[U32_DIGITS - count..]);
}
