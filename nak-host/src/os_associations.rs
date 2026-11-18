//! Registers nak for the current user as the opener of `.nak` files and nak links, in the Windows registry under HKEY_CURRENT_USER and in XDG desktop entries on Linux, with no administrator rights.
//! Every open command it writes puts the file or link after a `--` sentinel, so `parse_options` takes it as the one address of the launch.

use std::env;

pub use os::{register, unregister};

fn read_exe_path() -> Result<String, String> {
    let exe =
        env::current_exe().map_err(|error| format!("cannot read the path of nak: {error}"))?;
    exe.into_os_string()
        .into_string()
        .map_err(|exe| format!("the path {} is not valid Unicode", exe.to_string_lossy()))
}

#[cfg(windows)]
mod os {
    use std::path::Path;
    use std::ptr;

    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_SZ, RegDeleteTreeW, RegSetKeyValueW,
    };
    use windows_sys::Win32::UI::Shell::{
        SHCNE_ASSOCCHANGED, SHCNF_FLUSH, SHCNF_IDLIST, SHChangeNotify,
    };

    use super::read_exe_path;

    const EXTENSION_KEY: &str = "Software\\Classes\\.nak";
    const FILE_TYPE_KEY: &str = "Software\\Classes\\nak.file";
    const SCHEME_KEY: &str = "Software\\Classes\\nak";
    const APPLICATIONS_KEY: &str = "Software\\Classes\\Applications";
    const FILE_TYPE_NAME: &str = "nak.file";
    const FILE_TYPE_DESCRIPTION: &str = "NAK application";
    const APP_NAME: &str = "NAK";
    const FRIENDLY_APP_VALUE_NAME: &str = "FriendlyAppName";
    const SCHEME_DESCRIPTION: &str = "URL:nak";
    const URL_PROTOCOL_VALUE_NAME: &str = "URL Protocol";
    const DEFAULT_VALUE_NAME: &str = "";
    const APP_ICON_INDEX: u32 = 0;
    const FILE_ICON_INDEX: u32 = 1;

    pub fn register() -> Result<(), String> {
        let exe = read_exe_path()?;
        write_value(EXTENSION_KEY, DEFAULT_VALUE_NAME, FILE_TYPE_NAME)?;
        write_value(
            &format!("{EXTENSION_KEY}\\OpenWithProgids"),
            FILE_TYPE_NAME,
            "",
        )?;
        write_value(FILE_TYPE_KEY, DEFAULT_VALUE_NAME, FILE_TYPE_DESCRIPTION)?;
        write_opener(FILE_TYPE_KEY, &exe, FILE_ICON_INDEX)?;
        // Explorer pins UserChoice to Applications\nak.exe when the user first picked nak.exe in Open With, so that key gets the file icon and sentinel too
        if let Some(application_key) = build_application_key(&exe) {
            write_value(&application_key, FRIENDLY_APP_VALUE_NAME, APP_NAME)?;
            write_opener(&application_key, &exe, FILE_ICON_INDEX)?;
        }
        write_value(SCHEME_KEY, DEFAULT_VALUE_NAME, SCHEME_DESCRIPTION)?;
        write_value(SCHEME_KEY, URL_PROTOCOL_VALUE_NAME, "")?;
        write_opener(SCHEME_KEY, &exe, APP_ICON_INDEX)?;
        notify_shell();
        Ok(())
    }

    pub fn unregister() -> Result<(), String> {
        let application_key = read_exe_path()
            .ok()
            .and_then(|exe| build_application_key(&exe));
        let mut has_removed = false;
        for key in [EXTENSION_KEY, FILE_TYPE_KEY, SCHEME_KEY]
            .into_iter()
            .chain(application_key.as_deref())
        {
            let wide_key = encode_wide(key);
            // @SAFETY The key name is a NUL terminated UTF 16 buffer that outlives the call
            let status = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide_key.as_ptr()) };
            match status {
                ERROR_SUCCESS => has_removed = true,
                ERROR_FILE_NOT_FOUND => {}
                _ => {
                    return Err(format!(
                        "cannot delete HKEY_CURRENT_USER\\{key} (error {status})"
                    ));
                }
            }
        }
        if has_removed {
            notify_shell();
        }
        Ok(())
    }

    fn build_application_key(exe: &str) -> Option<String> {
        let name = Path::new(exe).file_name()?.to_str()?;
        Some(format!("{APPLICATIONS_KEY}\\{name}"))
    }

    fn write_opener(key: &str, exe: &str, icon_index: u32) -> Result<(), String> {
        let icon = format!("\"{exe}\",{icon_index}");
        write_value(&format!("{key}\\DefaultIcon"), DEFAULT_VALUE_NAME, &icon)?;
        let command = format!("\"{exe}\" -- \"%1\"");
        write_value(
            &format!("{key}\\shell\\open\\command"),
            DEFAULT_VALUE_NAME,
            &command,
        )
    }

    fn write_value(key: &str, name: &str, data: &str) -> Result<(), String> {
        let wide_key = encode_wide(key);
        let wide_name = encode_wide(name);
        let wide_data = encode_wide(data);
        let data_bytes = (wide_data.len() * size_of::<u16>()) as u32;
        // @SAFETY The key, name and data are NUL terminated UTF 16 buffers that outlive the call, and the byte count is the length of the data buffer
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
                "cannot write HKEY_CURRENT_USER\\{key} (error {status})"
            ));
        }
        Ok(())
    }

    fn notify_shell() {
        // @SAFETY SHCNE_ASSOCCHANGED names no item, so both item pointers are null
        unsafe {
            SHChangeNotify(
                SHCNE_ASSOCCHANGED as i32,
                SHCNF_IDLIST | SHCNF_FLUSH,
                ptr::null(),
                ptr::null(),
            )
        };
    }

    fn encode_wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }
}

#[cfg(target_os = "linux")]
mod os {
    use std::env;
    use std::fs;
    use std::io::ErrorKind;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use super::read_exe_path;

    const APPLICATIONS_DIR: &str = "applications";
    const MIME_DIR: &str = "mime";
    const MIME_PACKAGES_DIR: &str = "mime/packages";
    const FILE_ENTRY_NAME: &str = "nak.desktop";
    const LINK_ENTRY_NAME: &str = "nak-link.desktop";
    const MIME_PACKAGE_NAME: &str = "nak.xml";
    const FILE_MIME_TYPE: &str = "application/x-nak";
    const LINK_MIME_TYPE: &str = "x-scheme-handler/nak";
    const EXEC_RESERVED_CHARACTERS: [char; 5] = ['"', '`', '$', '\\', '%'];
    const MIME_PACKAGE: &str = concat!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
        "<mime-info xmlns=\"http://www.freedesktop.org/standards/shared-mime-info\">\n",
        "  <mime-type type=\"application/x-nak\">\n",
        "    <comment>NAK application</comment>\n",
        "    <glob pattern=\"*.nak\"/>\n",
        "  </mime-type>\n",
        "</mime-info>\n",
    );

    // A file manager fills %u with a file URI and %f with a path, so files and links get one entry each
    pub fn register() -> Result<(), String> {
        let exe = read_exe_path()?;
        let is_reserved = |character: char| {
            character.is_control() || EXEC_RESERVED_CHARACTERS.contains(&character)
        };
        if exe.contains(is_reserved) {
            return Err(format!(
                "cannot register {exe}, a path with a quote, backquote, dollar, backslash, percent sign or control character"
            ));
        }
        let data_home = find_data_home()?;
        let applications = data_home.join(APPLICATIONS_DIR);
        let packages = data_home.join(MIME_PACKAGES_DIR);
        for dir in [&applications, &packages] {
            fs::create_dir_all(dir)
                .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
        }
        let file_entry = format_desktop_entry(&exe, "%f", FILE_MIME_TYPE);
        write_file(&applications.join(FILE_ENTRY_NAME), &file_entry)?;
        let link_entry = format_desktop_entry(&exe, "%u", LINK_MIME_TYPE);
        write_file(&applications.join(LINK_ENTRY_NAME), &link_entry)?;
        write_file(&packages.join(MIME_PACKAGE_NAME), MIME_PACKAGE)?;
        update_databases(&data_home)
    }

    pub fn unregister() -> Result<(), String> {
        let data_home = find_data_home()?;
        let applications = data_home.join(APPLICATIONS_DIR);
        let files = [
            applications.join(FILE_ENTRY_NAME),
            applications.join(LINK_ENTRY_NAME),
            data_home.join(MIME_PACKAGES_DIR).join(MIME_PACKAGE_NAME),
        ];
        let mut has_removed = false;
        for path in files {
            match fs::remove_file(&path) {
                Ok(()) => has_removed = true,
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(format!("cannot remove {}: {error}", path.display())),
            }
        }
        if has_removed {
            update_databases(&data_home)?;
        }
        Ok(())
    }

    fn find_data_home() -> Result<PathBuf, String> {
        let xdg_data_home = env::var_os("XDG_DATA_HOME").map(PathBuf::from);
        if let Some(dir) = xdg_data_home.filter(|dir| dir.is_absolute()) {
            return Ok(dir);
        }
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .ok_or("HOME is not set")?;
        Ok(home.join(".local/share"))
    }

    fn format_desktop_entry(exe: &str, field_code: &str, mime_type: &str) -> String {
        format!(
            "[Desktop Entry]\n\
             Type=Application\n\
             Name=NAK\n\
             Exec=\"{exe}\" -- {field_code}\n\
             MimeType={mime_type};\n\
             NoDisplay=true\n"
        )
    }

    fn write_file(path: &Path, text: &str) -> Result<(), String> {
        fs::write(path, text).map_err(|error| format!("cannot write {}: {error}", path.display()))
    }

    fn update_databases(data_home: &Path) -> Result<(), String> {
        run_database_update("update-mime-database", &data_home.join(MIME_DIR))?;
        run_database_update("update-desktop-database", &data_home.join(APPLICATIONS_DIR))
    }

    fn run_database_update(tool: &str, dir: &Path) -> Result<(), String> {
        let status = Command::new(tool)
            .arg(dir)
            .status()
            .map_err(|error| format!("cannot run {tool}: {error}"))?;
        if !status.success() {
            return Err(format!("{tool} {} failed with {status}", dir.display()));
        }
        Ok(())
    }
}
