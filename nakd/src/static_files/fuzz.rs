#![expect(
    clippy::panic,
    clippy::unwrap_used,
    reason = "a fuzz harness reports a finding by panicking"
)]

use std::path::Component;

use crate::catalog::is_windows_device_name;

use super::{is_forbidden_file_name, validate_raw_relative_path};

const DEVICE_STEMS: [&str; 6] = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];
const DEVICE_DIGITS: [&str; 12] = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "¹", "²", "³"];

pub(crate) fn check_static_path(text: &str) {
    let raw = text.split_once('?').map_or(text, |(path, _)| path);
    let _ = is_windows_device_name(text);
    let Ok(path) = validate_raw_relative_path(raw) else {
        return;
    };
    let mut count = 0;
    for component in path.components() {
        let Component::Normal(name) = component else {
            panic!("{raw:?} is accepted with the component {component:?}");
        };
        let name = name.to_str().unwrap();
        assert!(!name.starts_with('.') && !name.contains(['\\', ':', '~', '\0']));
        assert!(!name.ends_with(['.', ' ']));
        assert!(!is_device(name), "{raw:?} is accepted with the device {name:?}");
        count += 1;
    }
    assert_eq!(count, raw[1..].split('/').count(), "{raw:?} folds into {path:?}");
    let last = raw.rsplit('/').next().unwrap();
    assert!(!is_forbidden_file_name(last));
    let upper = last.to_uppercase();
    assert!(![".NAK", ".SYM", ".NAKIDX"].iter().any(|suffix| upper.ends_with(suffix)));
    assert!(!upper.split('.').skip(1).any(|extension| extension == "KEY"));
}

/// Tells a Windows device name apart without `is_windows_device_name`, so the two checks are independent.
fn is_device(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches([' ', '.'])
        .to_ascii_uppercase();
    DEVICE_STEMS.contains(&stem.as_str())
        || ["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(prefix)
                .is_some_and(|digit| DEVICE_DIGITS.contains(&digit))
        })
}
