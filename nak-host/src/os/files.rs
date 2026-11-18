//! Host operating system boundary for the folder of user data and the file manager.
//! Finds the data home of the platform, restricts the data folder and its files to the owner on Linux, and hands a file or folder to the file manager.

pub use os::{find_data_home, open_in_shell, restrict_dir_to_owner, restrict_file_to_owner};

#[cfg(windows)]
mod os {
    use std::env;
    use std::fs::{DirBuilder, OpenOptions};
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::ptr;

    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    const DATA_HOME_VARIABLE: &str = "LOCALAPPDATA";
    const SHELL_OPEN_OPERATION: &str = "open";
    const SHELL_EXECUTE_ERROR_LIMIT: usize = 32;

    pub fn find_data_home() -> Result<PathBuf, String> {
        env::var_os(DATA_HOME_VARIABLE)
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .ok_or_else(|| format!("{DATA_HOME_VARIABLE} is not set"))
    }

    pub fn restrict_file_to_owner(options: &mut OpenOptions) -> &mut OpenOptions {
        options
    }

    pub fn restrict_dir_to_owner(builder: &mut DirBuilder) -> &mut DirBuilder {
        builder
    }

    pub fn open_in_shell(path: &Path) -> Result<(), String> {
        let operation: Vec<u16> = SHELL_OPEN_OPERATION.encode_utf16().chain([0]).collect();
        let file: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // @SAFETY Both strings end in a null and outlive the call, and the window, the parameters and the directory may be null
        let instance = unsafe {
            ShellExecuteW(
                ptr::null_mut(),
                operation.as_ptr(),
                file.as_ptr(),
                ptr::null(),
                ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if instance as usize > SHELL_EXECUTE_ERROR_LIMIT {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        Err(format!("cannot open {}: {error}", path.display()))
    }
}

#[cfg(target_os = "linux")]
mod os {
    use std::env;
    use std::fs::{DirBuilder, OpenOptions};
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::thread;

    const OWNER_FILE_MODE: u32 = 0o600;
    const OWNER_DIR_MODE: u32 = 0o700;
    const DATA_HOME_IN_HOME: &str = ".local/share";
    const FILE_OPENER: &str = "xdg-open";

    pub fn find_data_home() -> Result<PathBuf, String> {
        let xdg_data_home = env::var_os("XDG_DATA_HOME").map(PathBuf::from);
        if let Some(dir) = xdg_data_home.filter(|dir| dir.is_absolute()) {
            return Ok(dir);
        }
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .ok_or("HOME is not set")?;
        Ok(home.join(DATA_HOME_IN_HOME))
    }

    pub fn restrict_file_to_owner(options: &mut OpenOptions) -> &mut OpenOptions {
        options.mode(OWNER_FILE_MODE)
    }

    pub fn restrict_dir_to_owner(builder: &mut DirBuilder) -> &mut DirBuilder {
        builder.mode(OWNER_DIR_MODE)
    }

    pub fn open_in_shell(path: &Path) -> Result<(), String> {
        let mut opener = Command::new(FILE_OPENER)
            .arg(path)
            .spawn()
            .map_err(|error| {
                format!("cannot open {} with {FILE_OPENER}: {error}", path.display())
            })?;
        thread::spawn(move || opener.wait());
        Ok(())
    }
}
