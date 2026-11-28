//! Open file limit of the process, the only `unsafe` code of `nakd` and the one module that lifts `deny(unsafe_code)`.
//! Linux raises the soft `RLIMIT_NOFILE` to the hard one before any socket opens, and other systems keep their limit.
#![allow(unsafe_code)]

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
