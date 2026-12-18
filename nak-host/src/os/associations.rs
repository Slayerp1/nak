//! Registers nak for the current user to open `.nak` files and `nak://` links, adds nak to Windows `Open with` for
//! Markdown files, and checks whether the `.nak` and `nak://` entries point to this binary. Entries live under
//! `HKEY_CURRENT_USER` on Windows and as XDG desktop entries with hicolor icons on Linux, with no administrator rights.
//! Every open command places the file or link after a `--` sentinel so `parse_options` reads it as the single launch
//! address. On Linux the applications-menu entry for an installed nak lives here too, since it shares the icons.

use std::path::Path;

use crate::os::install::{read_exe_path, to_unicode_path};

pub use os::{read_registration_of, register_exe, unregister_exe};
#[cfg(target_os = "linux")]
pub use os::{remove_menu_entry, write_menu_entry};

const EXEC_KEY: &str = "Exec=";
const QUOTE: char = '"';

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Registration {
    #[default]
    NotRegistered,
    RegisteredToThisNak,
    RegisteredToAnotherPath,
    /// The entries open a nak at `exe`, a file that is not there anymore.
    RegisteredToMissingFile {
        exe: String,
    },
}

pub fn read_registration() -> Registration {
    read_registration_of(read_exe_text().unwrap_or_default())
}

pub fn register() -> Result<(), String> {
    register_exe(read_exe_text()?)
}

pub fn unregister() -> Result<(), String> {
    unregister_exe(read_exe_text().unwrap_or_default())
}

fn read_exe_text() -> Result<&'static str, String> {
    read_exe_path().and_then(to_unicode_path)
}

// An open command written by `register` starts with the quoted path of the exe, alone in the registry and on the Exec
// line of a desktop entry
fn find_quoted_exe(text: &str) -> Option<&str> {
    let command = (text.lines())
        .find_map(|line| line.strip_prefix(EXEC_KEY))
        .unwrap_or(text);
    let quoted = command.strip_prefix(QUOTE)?;
    let end = quoted.find(QUOTE)?;
    Some(&quoted[..end]).filter(|exe| !exe.is_empty())
}

fn classify_registration<const N: usize>(
    found: &[Option<String>; N],
    expected: &[&str; N],
    nak_entries: usize,
    ignores_case: bool,
    is_file: impl Fn(&Path) -> bool,
) -> Registration {
    let registration = compare_registration(found, expected, nak_entries, ignores_case);
    if registration != Registration::RegisteredToAnotherPath {
        return registration;
    }
    let exe = (found[..nak_entries].iter().flatten()).find_map(|text| find_quoted_exe(text));
    match exe {
        Some(exe) if !is_file(Path::new(exe)) => Registration::RegisteredToMissingFile { exe: exe.to_owned() },
        _ => registration,
    }
}

fn compare_registration<const N: usize>(
    found: &[Option<String>; N],
    expected: &[&str; N],
    nak_entries: usize,
    ignores_case: bool,
) -> Registration {
    if found[..nak_entries].iter().all(Option::is_none) {
        return Registration::NotRegistered;
    }
    let is_this_nak = found.iter().zip(expected).all(|(found, &expected)| {
        found.as_deref().is_some_and(|found| {
            if ignores_case {
                found.to_lowercase() == expected.to_lowercase()
            } else {
                found == expected
            }
        })
    });
    if is_this_nak {
        Registration::RegisteredToThisNak
    } else {
        Registration::RegisteredToAnotherPath
    }
}

#[cfg(windows)]
mod os {
    use std::path::Path;
    use std::ptr;

    use windows_sys::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_FLUSH, SHCNF_IDLIST, SHChangeNotify};

    use super::{Registration, classify_registration};
    use crate::os::registry::{DEFAULT_VALUE_NAME, delete_key, delete_value, read_value, write_value};

    const IGNORES_PATH_CASE: bool = true;
    // Explorer also writes the Applications key of the exe at an Open With choice, so that entry comes last and only
    // the three before it make a registration
    const NAK_ENTRIES: usize = 3;
    const EXTENSION_KEY: &str = "Software\\Classes\\.nak";
    const FILE_TYPE_KEY: &str = "Software\\Classes\\nak.file";
    const SCHEME_KEY: &str = "Software\\Classes\\nak";
    const APPLICATIONS_KEY: &str = "Software\\Classes\\Applications";
    const FILE_TYPE_NAME: &str = "nak.file";
    const FILE_TYPE_DESCRIPTION: &str = "NAK application";
    const DOCUMENT_TYPE_KEY: &str = "Software\\Classes\\nak.document";
    const DOCUMENT_TYPE_NAME: &str = "nak.document";
    const DOCUMENT_TYPE_DESCRIPTION: &str = "Markdown document";
    const DOCUMENT_OPEN_WITH_KEYS: [&str; 2] = [
        "Software\\Classes\\.md\\OpenWithProgids",
        "Software\\Classes\\.markdown\\OpenWithProgids",
    ];
    const APP_NAME: &str = "NAK";
    const FRIENDLY_APP_VALUE_NAME: &str = "FriendlyAppName";
    const SCHEME_DESCRIPTION: &str = "URL:nak";
    const URL_PROTOCOL_VALUE_NAME: &str = "URL Protocol";
    const APP_ICON_INDEX: u32 = 0;
    const FILE_ICON_INDEX: u32 = 1;
    const OPEN_COMMAND_KEY: &str = "shell\\open\\command";

    pub fn read_registration_of(exe: &str) -> Registration {
        let read_command = |key: &str| read_value(&format!("{key}\\{OPEN_COMMAND_KEY}"), DEFAULT_VALUE_NAME);
        let found = [
            read_command(FILE_TYPE_KEY),
            read_command(SCHEME_KEY),
            read_value(EXTENSION_KEY, DEFAULT_VALUE_NAME),
            build_application_key(exe).and_then(|key| read_command(&key)),
        ];
        let command = format_open_command(exe);
        let expected = [command.as_str(), &command, FILE_TYPE_NAME, &command];
        classify_registration(&found, &expected, NAK_ENTRIES, IGNORES_PATH_CASE, Path::is_file)
    }

    pub fn register_exe(exe: &str) -> Result<(), String> {
        write_value(EXTENSION_KEY, DEFAULT_VALUE_NAME, FILE_TYPE_NAME)?;
        write_value(&format!("{EXTENSION_KEY}\\OpenWithProgids"), FILE_TYPE_NAME, "")?;
        write_value(FILE_TYPE_KEY, DEFAULT_VALUE_NAME, FILE_TYPE_DESCRIPTION)?;
        write_opener(FILE_TYPE_KEY, exe, FILE_ICON_INDEX)?;
        // Leave the user's default handler for .md and .markdown untouched
        for key in DOCUMENT_OPEN_WITH_KEYS {
            write_value(key, DOCUMENT_TYPE_NAME, "")?;
        }
        write_value(DOCUMENT_TYPE_KEY, DEFAULT_VALUE_NAME, DOCUMENT_TYPE_DESCRIPTION)?;
        // Without a DefaultIcon, Explorer uses the nak executable icon for documents and keeps the .nak icon for apps
        let command_key = format!("{DOCUMENT_TYPE_KEY}\\{OPEN_COMMAND_KEY}");
        write_value(&command_key, DEFAULT_VALUE_NAME, &format_open_command(exe))?;
        // Explorer pins UserChoice to Applications\nak.exe when the user first picked nak.exe in Open With, so that
        // key gets the file icon and sentinel too
        if let Some(application_key) = build_application_key(exe) {
            write_value(&application_key, FRIENDLY_APP_VALUE_NAME, APP_NAME)?;
            write_opener(&application_key, exe, FILE_ICON_INDEX)?;
        }
        write_value(SCHEME_KEY, DEFAULT_VALUE_NAME, SCHEME_DESCRIPTION)?;
        write_value(SCHEME_KEY, URL_PROTOCOL_VALUE_NAME, "")?;
        write_opener(SCHEME_KEY, exe, APP_ICON_INDEX)?;
        notify_shell();
        Ok(())
    }

    pub fn unregister_exe(exe: &str) -> Result<(), String> {
        let application_key = build_application_key(exe);
        let mut has_removed = false;
        for key in DOCUMENT_OPEN_WITH_KEYS {
            has_removed |= delete_value(key, DOCUMENT_TYPE_NAME)?;
        }
        for key in [EXTENSION_KEY, FILE_TYPE_KEY, DOCUMENT_TYPE_KEY, SCHEME_KEY]
            .into_iter()
            .chain(application_key.as_deref())
        {
            has_removed |= delete_key(key)?;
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
        write_value(
            &format!("{key}\\{OPEN_COMMAND_KEY}"),
            DEFAULT_VALUE_NAME,
            &format_open_command(exe),
        )
    }

    fn format_open_command(exe: &str) -> String {
        format!("\"{exe}\" -- \"%1\"")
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
}

#[cfg(target_os = "linux")]
mod os {
    use std::fs;
    use std::io::ErrorKind;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use super::{Registration, classify_registration};
    use crate::os::files::find_data_home;

    macro_rules! hicolor_icon {
        ($path:literal) => {
            (
                $path,
                include_bytes!(concat!("../../assets/hicolor/", $path)).as_slice(),
            )
        };
    }

    const IGNORES_PATH_CASE: bool = false;
    const APPLICATIONS_DIR: &str = "applications";
    const MIME_DIR: &str = "mime";
    const MIME_PACKAGES_DIR: &str = "mime/packages";
    const ICONS_DIR: &str = "icons/hicolor";
    const ICON_CACHE_NAME: &str = "icon-theme.cache";
    const HICOLOR_ICONS: [(&str, &[u8]); 14] = [
        hicolor_icon!("16x16/apps/nak.png"),
        hicolor_icon!("16x16/mimetypes/application-x-nak.png"),
        hicolor_icon!("24x24/apps/nak.png"),
        hicolor_icon!("24x24/mimetypes/application-x-nak.png"),
        hicolor_icon!("32x32/apps/nak.png"),
        hicolor_icon!("32x32/mimetypes/application-x-nak.png"),
        hicolor_icon!("48x48/apps/nak.png"),
        hicolor_icon!("48x48/mimetypes/application-x-nak.png"),
        hicolor_icon!("64x64/apps/nak.png"),
        hicolor_icon!("64x64/mimetypes/application-x-nak.png"),
        hicolor_icon!("128x128/apps/nak.png"),
        hicolor_icon!("128x128/mimetypes/application-x-nak.png"),
        hicolor_icon!("256x256/apps/nak.png"),
        hicolor_icon!("256x256/mimetypes/application-x-nak.png"),
    ];
    const APP_ICONS_DIR: &str = "/apps/";
    const FILE_ENTRY_NAME: &str = "nak.desktop";
    const LINK_ENTRY_NAME: &str = "nak-link.desktop";
    const MENU_ENTRY_NAME: &str = "nak-menu.desktop";
    const MIME_PACKAGE_NAME: &str = "nak.xml";
    const FILE_MIME_TYPE: &str = "application/x-nak";
    const LINK_MIME_TYPE: &str = "x-scheme-handler/nak";
    const FILE_FIELD_CODE: &str = "%f";
    const LINK_FIELD_CODE: &str = "%u";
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

    // A file that is there and cannot be read counts as found, and the MIME package names no path of nak, so only its
    // presence is compared
    pub fn read_registration_of(exe: &str) -> Registration {
        let Ok(data_home) = find_data_home() else {
            return Registration::NotRegistered;
        };
        let applications = data_home.join(APPLICATIONS_DIR);
        let read_text = |path: &Path| match fs::read_to_string(path) {
            Ok(text) => Some(text),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(_) => Some(String::new()),
        };
        let mime_package = data_home.join(MIME_PACKAGES_DIR).join(MIME_PACKAGE_NAME);
        let found = [
            read_text(&applications.join(FILE_ENTRY_NAME)),
            read_text(&applications.join(LINK_ENTRY_NAME)),
            read_text(&mime_package).map(|_| MIME_PACKAGE.to_owned()),
        ];
        let file_entry = format_desktop_entry(exe, FILE_FIELD_CODE, FILE_MIME_TYPE);
        let link_entry = format_desktop_entry(exe, LINK_FIELD_CODE, LINK_MIME_TYPE);
        let expected = [file_entry.as_str(), &link_entry, MIME_PACKAGE];
        classify_registration(&found, &expected, found.len(), IGNORES_PATH_CASE, Path::is_file)
    }

    // A file manager fills %u with a file URI and %f with a path, so files and links get one entry each
    pub fn register_exe(exe: &str) -> Result<(), String> {
        validate_exec_path(exe)?;
        let data_home = find_data_home()?;
        let applications = data_home.join(APPLICATIONS_DIR);
        let file_entry = format_desktop_entry(exe, FILE_FIELD_CODE, FILE_MIME_TYPE);
        write_file(&applications.join(FILE_ENTRY_NAME), file_entry)?;
        let link_entry = format_desktop_entry(exe, LINK_FIELD_CODE, LINK_MIME_TYPE);
        write_file(&applications.join(LINK_ENTRY_NAME), link_entry)?;
        let mime_package = data_home.join(MIME_PACKAGES_DIR).join(MIME_PACKAGE_NAME);
        write_file(&mime_package, MIME_PACKAGE)?;
        let icons = data_home.join(ICONS_DIR);
        for (name, png) in HICOLOR_ICONS {
            write_file(&icons.join(name), png)?;
        }
        update_databases(&data_home)
    }

    // The icon of the app stays while the entry of the menu shows it
    pub fn unregister_exe(_exe: &str) -> Result<(), String> {
        let data_home = find_data_home()?;
        let applications = data_home.join(APPLICATIONS_DIR);
        let keeps_app_icons = applications.join(MENU_ENTRY_NAME).exists();
        let icons = data_home.join(ICONS_DIR);
        let files = [
            applications.join(FILE_ENTRY_NAME),
            applications.join(LINK_ENTRY_NAME),
            data_home.join(MIME_PACKAGES_DIR).join(MIME_PACKAGE_NAME),
        ]
        .into_iter()
        .chain(
            (HICOLOR_ICONS.iter())
                .filter(|(name, _)| !keeps_app_icons || !name.contains(APP_ICONS_DIR))
                .map(|(name, _)| icons.join(name)),
        );
        if remove_files(files)? {
            update_databases(&data_home)?;
        }
        Ok(())
    }

    // Declaring text/markdown would make nak the default where none is set, so the menu entry only accepts a file and
    // appears under Open With's full application list. Launching from the menu runs `nak --`, which opens like `nak`
    pub fn write_menu_entry(exe: &str) -> Result<(), String> {
        validate_exec_path(exe)?;
        let data_home = find_data_home()?;
        let entry = format!(
            "[Desktop Entry]\n\
             Type=Application\n\
             Name=NAK\n\
             Exec=\"{exe}\" -- {FILE_FIELD_CODE}\n\
             Icon=nak\n\
             Categories=Network;\n"
        );
        write_file(&data_home.join(APPLICATIONS_DIR).join(MENU_ENTRY_NAME), entry)?;
        let icons = data_home.join(ICONS_DIR);
        for (name, png) in HICOLOR_ICONS.iter().filter(|(name, _)| name.contains(APP_ICONS_DIR)) {
            write_file(&icons.join(name), png)?;
        }
        update_menu_databases(&data_home)
    }

    // The icon of the app stays while the registration shows it
    pub fn remove_menu_entry() -> Result<(), String> {
        let data_home = find_data_home()?;
        let applications = data_home.join(APPLICATIONS_DIR);
        let keeps_app_icons = applications.join(FILE_ENTRY_NAME).exists();
        let icons = data_home.join(ICONS_DIR);
        let app_icons = (HICOLOR_ICONS.iter())
            .filter(|(name, _)| !keeps_app_icons && name.contains(APP_ICONS_DIR))
            .map(|(name, _)| icons.join(name));
        if remove_files([applications.join(MENU_ENTRY_NAME)].into_iter().chain(app_icons))? {
            update_menu_databases(&data_home)?;
        }
        Ok(())
    }

    fn validate_exec_path(exe: &str) -> Result<(), String> {
        let is_reserved = |character: char| character.is_control() || EXEC_RESERVED_CHARACTERS.contains(&character);
        if exe.contains(is_reserved) {
            return Err(format!(
                "a desktop entry cannot carry {exe}, a path with a quote, backquote, dollar, backslash, percent sign or control character"
            ));
        }
        Ok(())
    }

    /// Returns whether a file was there.
    fn remove_files(files: impl Iterator<Item = PathBuf>) -> Result<bool, String> {
        let mut has_removed = false;
        for path in files {
            match fs::remove_file(&path) {
                Ok(()) => has_removed = true,
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(format!("cannot remove {}: {error}", path.display())),
            }
        }
        Ok(has_removed)
    }

    fn format_desktop_entry(exe: &str, field_code: &str, mime_type: &str) -> String {
        format!(
            "[Desktop Entry]\n\
             Type=Application\n\
             Name=NAK\n\
             Exec=\"{exe}\" -- {field_code}\n\
             MimeType={mime_type};\n\
             Icon=nak\n\
             NoDisplay=true\n"
        )
    }

    fn write_file(path: &Path, contents: impl AsRef<[u8]>) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
        }
        fs::write(path, contents).map_err(|error| format!("cannot write {}: {error}", path.display()))
    }

    fn update_databases(data_home: &Path) -> Result<(), String> {
        run_database_update("update-mime-database", &[], &data_home.join(MIME_DIR))?;
        update_menu_databases(data_home)
    }

    // update-mime-database fails on a folder without mime/packages, which the entry of the menu does not write
    fn update_menu_databases(data_home: &Path) -> Result<(), String> {
        run_database_update("update-desktop-database", &[], &data_home.join(APPLICATIONS_DIR))?;
        let icons = data_home.join(ICONS_DIR);
        if icons.join(ICON_CACHE_NAME).exists() {
            let flags = ["--force", "--ignore-theme-index", "--quiet"];
            run_database_update("gtk-update-icon-cache", &flags, &icons)?;
        }
        Ok(())
    }

    fn run_database_update(tool: &str, flags: &[&str], dir: &Path) -> Result<(), String> {
        let status = match Command::new(tool).args(flags).arg(dir).status() {
            Ok(status) => status,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(format!("cannot run {tool}: {error}")),
        };
        if !status.success() {
            return Err(format!("{tool} {} failed with {status}", dir.display()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_every_entry_of_this_nak_registers_it_and_no_entry_of_nak_leaves_it_unregistered() {
        let expected = ["\"C:\\Users\\Ζωή\\nak.exe\" -- \"%1\"", "nak.file"];
        let other_case = [
            Some("\"c:\\users\\ΖΩΉ\\NAK.EXE\" -- \"%1\"".to_owned()),
            Some("NAK.FILE".to_owned()),
        ];
        assert_eq!(
            compare_registration(&other_case, &expected, 2, true),
            Registration::RegisteredToThisNak
        );
        assert_eq!(
            compare_registration(&other_case, &expected, 2, false),
            Registration::RegisteredToAnotherPath
        );
        assert_eq!(
            compare_registration(&[None, None], &expected, 2, true),
            Registration::NotRegistered
        );
        let partial = [other_case[0].clone(), None];
        assert_eq!(
            compare_registration(&partial, &expected, 2, true),
            Registration::RegisteredToAnotherPath
        );
        let moved = [Some("\"D:\\nak\\nak.exe\" -- \"%1\"".to_owned()), other_case[1].clone()];
        assert_eq!(
            compare_registration(&moved, &expected, 2, true),
            Registration::RegisteredToAnotherPath
        );
        let made_by_explorer = [None, moved[0].clone()];
        assert_eq!(
            compare_registration(&made_by_explorer, &expected, 1, true),
            Registration::NotRegistered
        );
        assert_eq!(
            compare_registration(&made_by_explorer, &expected, 2, true),
            Registration::RegisteredToAnotherPath
        );
    }

    // Catches a registration to a deleted exe that reads as another copy of nak, one to an exe that is there that reads
    // as missing, a missing exe found in a registry command or on the Exec line of a desktop entry, and a command of
    // another program without the quotes of `register` that reads as missing
    #[test]
    fn a_registration_whose_exe_is_gone_names_that_exe_and_one_whose_exe_is_there_stays_another_path() {
        let expected = ["\"C:\\nak\\nak.exe\" -- \"%1\"", "nak.file"];
        let moved = [
            Some("\"D:\\old\\nak.exe\" -- \"%1\"".to_owned()),
            Some("nak.file".to_owned()),
        ];
        let missing = Registration::RegisteredToMissingFile {
            exe: "D:\\old\\nak.exe".to_owned(),
        };
        assert_eq!(classify_registration(&moved, &expected, 2, true, |_| false), missing);
        assert_eq!(
            classify_registration(&moved, &expected, 2, true, |exe| exe == Path::new("D:\\old\\nak.exe")),
            Registration::RegisteredToAnotherPath
        );
        let this_nak = [Some(expected[0].to_owned()), Some(expected[1].to_owned())];
        assert_eq!(
            classify_registration(&this_nak, &expected, 2, true, |_| false),
            Registration::RegisteredToThisNak
        );
        let entry = "[Desktop Entry]\nType=Application\nName=NAK\nExec=\"/home/zoe/old/nak\" -- %f\nNoDisplay=true\n";
        let desktop_expected = ["[Desktop Entry]\nExec=\"/home/zoe/nak\" -- %f\n"];
        assert_eq!(
            classify_registration(&[Some(entry.to_owned())], &desktop_expected, 1, false, |_| false),
            Registration::RegisteredToMissingFile {
                exe: "/home/zoe/old/nak".to_owned()
            }
        );
        let unquoted = [Some("D:\\other\\app.exe %1".to_owned()), None];
        assert_eq!(
            classify_registration(&unquoted, &expected, 2, true, |_| false),
            Registration::RegisteredToAnotherPath
        );
    }
}
