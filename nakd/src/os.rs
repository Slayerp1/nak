//! Open file limit, allocator thresholds, and signals of the process, the only `unsafe` code of `nakd` and the one module
//! that lifts `deny(unsafe_code)`. Linux raises the soft `RLIMIT_NOFILE` to the hard one before any socket opens, and
//! other systems keep their limit. Linux with `glibc` sets two allocator thresholds, and other systems keep theirs.
//! Linux and macOS deliver `SIGHUP`, `SIGUSR1`, and `SIGTERM` to a dedicated control thread.
#![allow(unsafe_code)]

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod signals;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod signals {
    use std::io;

    use super::Signals;

    pub(crate) enum SignalReader {}

    impl SignalReader {
        pub(crate) fn read(&mut self) -> Signals {
            match *self {}
        }
    }

    pub(crate) fn open_signals() -> io::Result<Option<SignalReader>> {
        Ok(None)
    }

    pub(crate) fn catch_stop_signal() -> io::Result<()> {
        Ok(())
    }

    pub(crate) fn block_terminal_stop() {}
}

pub(crate) use signals::{SignalReader, block_terminal_stop, catch_stop_signal, open_signals};

/// An allocation of this size or more comes from `mmap` and returns to the system when it is freed. `glibc` raises its
/// own threshold to the size of each freed `mmap` chunk, up to `32 MiB`, so the replies of `16 MiB` of an attack stayed
/// in its arenas after the attack.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const MMAP_THRESHOLD: libc::c_int = 4 * 1024 * 1024;
/// An arena returns its top to the system once that holds this many free bytes. A threshold set by hand freezes this
/// one at `128 KiB`, where every free of a large chunk returns pages that the next allocation takes again.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const TRIM_THRESHOLD: libc::c_int = 8 * 1024 * 1024;

/// Signals observed since the previous read.
pub(crate) struct Signals {
    pub(crate) reload: bool,
    pub(crate) status: bool,
    pub(crate) stop: bool,
}

/// Sets the two thresholds of the `glibc` allocator, so the memory of large replies returns to the system when they
/// are freed. A process whose environment already sets the allocator keeps the settings of its operator.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub(crate) fn set_allocator_thresholds() {
    let names = std::env::vars_os().map(|(name, value)| {
        (
            name.to_string_lossy().into_owned(),
            value.to_string_lossy().into_owned(),
        )
    });
    if has_allocator_setting(names) {
        return;
    }
    // @SAFETY `mallopt` takes two integers and changes settings of the allocator, with no pointer involved
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, MMAP_THRESHOLD);
        libc::mallopt(libc::M_TRIM_THRESHOLD, TRIM_THRESHOLD);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub(crate) fn set_allocator_thresholds() {}

#[cfg(target_os = "linux")]
pub(crate) fn raise_open_file_limit() -> Option<u64> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // @SAFETY `getrlimit` writes one `rlimit` into the local that the pointer names
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
        return None;
    }
    if limit.rlim_cur < limit.rlim_max {
        let raised = libc::rlimit {
            rlim_cur: limit.rlim_max,
            rlim_max: limit.rlim_max,
        };
        // @SAFETY `setrlimit` reads one `rlimit` from the local that the pointer names
        if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raised) } == 0 {
            limit.rlim_cur = limit.rlim_max;
        }
    }
    Some(limit.rlim_cur)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn raise_open_file_limit() -> Option<u64> {
    None
}

/// Whether the environment sets one of the two thresholds, through its `MALLOC_` variable or its `glibc.malloc`
/// tunable.
#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
fn has_allocator_setting(vars: impl Iterator<Item = (String, String)>) -> bool {
    vars.into_iter().any(|(name, value)| {
        name == "MALLOC_MMAP_THRESHOLD_"
            || name == "MALLOC_TRIM_THRESHOLD_"
            || (name == "GLIBC_TUNABLES"
                && (value.contains("glibc.malloc.mmap_threshold") || value.contains("glibc.malloc.trim_threshold")))
    })
}

#[cfg(test)]
mod tests;
