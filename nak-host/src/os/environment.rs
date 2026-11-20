//! Reads the locale, the offset of the local time from UTC and the display preferences of the user for the
//! `EVENT_ENVIRONMENT` of the first frame of every guest.

use nak_abi::ENV_DARK;

use crate::input_region::HostEnvironment;

/// The environment of the user now, with `ENV_DARK` when the window has a dark theme.
pub fn read_environment(is_dark: bool) -> HostEnvironment {
    let mut environment = os::read_environment();
    if is_dark {
        environment.env_flags |= ENV_DARK;
    }
    environment
}

#[cfg(windows)]
mod os {
    use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
    use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
    use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SPI_GETHIGHCONTRAST, SystemParametersInfoW,
    };
    use windows_sys::core::BOOL;

    use nak_abi::{ENV_HIGH_CONTRAST, ENV_REDUCED_MOTION};

    use crate::input_region::HostEnvironment;

    const LOCALE_NAME_MAX_LENGTH: usize = 85;
    const TIME_ZONE_ID_STANDARD: u32 = 1;
    const TIME_ZONE_ID_DAYLIGHT: u32 = 2;

    // UTC is the local time plus Bias, and the bias of the season the clock is in adds to it
    pub(super) fn read_environment() -> HostEnvironment {
        let mut locale = [0u16; LOCALE_NAME_MAX_LENGTH];
        let mut zone = TIME_ZONE_INFORMATION::default();
        let mut is_animated = BOOL::from(true);
        let mut contrast = HIGHCONTRASTW {
            cbSize: size_of::<HIGHCONTRASTW>() as u32,
            ..HIGHCONTRASTW::default()
        };
        // @SAFETY Each call writes into the local it points at, inside the length it is given
        let (locale_len, zone_id, has_animation, has_contrast) = unsafe {
            (
                GetUserDefaultLocaleName(locale.as_mut_ptr(), locale.len() as i32),
                GetTimeZoneInformation(&raw mut zone),
                SystemParametersInfoW(
                    SPI_GETCLIENTAREAANIMATION,
                    0,
                    (&raw mut is_animated).cast(),
                    0,
                ) != 0,
                SystemParametersInfoW(
                    SPI_GETHIGHCONTRAST,
                    contrast.cbSize,
                    (&raw mut contrast).cast(),
                    0,
                ) != 0,
            )
        };
        let locale_chars = usize::try_from(locale_len - 1).unwrap_or(0);
        let season_bias = match zone_id {
            TIME_ZONE_ID_DAYLIGHT => zone.DaylightBias,
            TIME_ZONE_ID_STANDARD => zone.StandardBias,
            _ => 0,
        };
        let utc_offset = -(zone.Bias + season_bias);
        let mut env_flags = 0;
        if has_animation && is_animated == 0 {
            env_flags |= ENV_REDUCED_MOTION;
        }
        if has_contrast && contrast.dwFlags & HCF_HIGHCONTRASTON != 0 {
            env_flags |= ENV_HIGH_CONTRAST;
        }
        HostEnvironment {
            locale: String::from_utf16_lossy(&locale[..locale_chars.min(locale.len())]),
            utc_offset_minutes: utc_offset.clamp(i16::MIN.into(), i16::MAX.into()) as i16,
            env_flags,
        }
    }
}

#[cfg(target_os = "linux")]
mod os {
    use std::env;

    use crate::input_region::HostEnvironment;

    const LOCALE_VARIABLES: [&str; 3] = ["LC_ALL", "LC_MESSAGES", "LANG"];

    // The flags stay 0, because winit reads no theme on X11 and only the theme of the decorations on Wayland
    pub(super) fn read_environment() -> HostEnvironment {
        let locale = LOCALE_VARIABLES
            .iter()
            .filter_map(|name| env::var(name).ok())
            .find(|value| !value.is_empty())
            .map_or_else(String::new, |value| format_bcp47_locale(&value));
        HostEnvironment {
            locale,
            utc_offset_minutes: read_utc_offset_minutes(),
            env_flags: 0,
        }
    }

    fn format_bcp47_locale(posix: &str) -> String {
        let name = posix.split(['.', '@']).next().unwrap_or_default();
        if name == "C" || name == "POSIX" {
            return String::new();
        }
        name.replace('_', "-")
    }

    fn read_utc_offset_minutes() -> i16 {
        // @SAFETY time accepts a null pointer, and localtime_r writes one tm into the local it points at
        let offset_seconds = unsafe {
            let now = libc::time(std::ptr::null_mut());
            let mut local = std::mem::zeroed::<libc::tm>();
            if libc::localtime_r(&raw const now, &raw mut local).is_null() {
                0
            } else {
                local.tm_gmtoff
            }
        };
        (offset_seconds / 60).clamp(i16::MIN.into(), i16::MAX.into()) as i16
    }
}
