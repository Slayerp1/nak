//! Reads, writes and deletes string values under HKEY_CURRENT_USER, which a user changes without administrator rights.

use std::io;
use std::ptr;

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegDeleteTreeW, RegGetValueW, RegSetKeyValueW,
};

pub const DEFAULT_VALUE_NAME: &str = "";

/// A value that is there and cannot be read reads as an empty text.
pub fn read_value(key: &str, name: &str) -> Option<String> {
    let wide_key = encode_wide(key);
    let wide_name = encode_wide(name);
    let mut data_bytes = 0u32;
    // @SAFETY The key and name are NUL terminated UTF 16 buffers that outlive the call, and a null data pointer
    // asks only for the byte count
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide_key.as_ptr(),
            wide_name.as_ptr(),
            RRF_RT_REG_SZ,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut data_bytes,
        )
    };
    match status {
        ERROR_SUCCESS => {}
        ERROR_FILE_NOT_FOUND => return None,
        _ => return Some(String::new()),
    }
    let mut data = vec![0u16; (data_bytes as usize).div_ceil(size_of::<u16>())];
    // @SAFETY The data buffer holds at least data_bytes bytes and outlives the call, and the call writes no more
    // than the count it is given
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide_key.as_ptr(),
            wide_name.as_ptr(),
            RRF_RT_REG_SZ,
            ptr::null_mut(),
            data.as_mut_ptr().cast(),
            &mut data_bytes,
        )
    };
    if status != ERROR_SUCCESS {
        return Some(String::new());
    }
    let len = data.iter().position(|&unit| unit == 0).unwrap_or(data.len());
    Some(String::from_utf16_lossy(&data[..len]))
}

pub fn write_value(key: &str, name: &str, data: &str) -> Result<(), String> {
    let wide_key = encode_wide(key);
    let wide_name = encode_wide(name);
    let wide_data = encode_wide(data);
    let data_bytes = (wide_data.len() * size_of::<u16>()) as u32;
    // @SAFETY The key, name and data are NUL terminated UTF 16 buffers that outlive the call, and the byte count is
    // the length of the data buffer
    let status = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            wide_key.as_ptr(),
            wide_name.as_ptr(),
            REG_SZ,
            wide_data.as_ptr().cast(),
            data_bytes,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(format!(
            "cannot write HKEY_CURRENT_USER\\{key}, {}",
            io::Error::from_raw_os_error(status as i32)
        ));
    }
    Ok(())
}

/// Returns whether the key was there.
pub fn delete_key(key: &str) -> Result<bool, String> {
    let wide_key = encode_wide(key);
    // @SAFETY The key name is a NUL terminated UTF 16 buffer that outlives the call
    let status = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide_key.as_ptr()) };
    check_delete_status(status, key)
}

/// Returns whether the value was there.
pub fn delete_value(key: &str, name: &str) -> Result<bool, String> {
    let wide_key = encode_wide(key);
    let wide_name = encode_wide(name);
    // @SAFETY The key and name are NUL terminated UTF 16 buffers that outlive the call
    let status = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, wide_key.as_ptr(), wide_name.as_ptr()) };
    check_delete_status(status, key)
}

pub fn encode_wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn check_delete_status(status: u32, key: &str) -> Result<bool, String> {
    match status {
        ERROR_SUCCESS => Ok(true),
        ERROR_FILE_NOT_FOUND => Ok(false),
        _ => Err(format!(
            "cannot delete HKEY_CURRENT_USER\\{key}, {}",
            io::Error::from_raw_os_error(status as i32)
        )),
    }
}
