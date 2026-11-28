//! Host operating system boundary for the RealtimeKit daemon of a Linux desktop.
//! Asks rtkit over the system D-Bus to lower the nice of one thread and turns every failure of the bus into an error.
#![forbid(unsafe_code)]

use std::env;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::dbus::{self, ERROR, HELLO_SERIAL, METHOD_RETURN};

const SYSTEM_BUS_VARIABLE: &str = "DBUS_SYSTEM_BUS_ADDRESS";
const SYSTEM_BUS_SOCKET: &str = "/var/run/dbus/system_bus_socket";
const SOCKET_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_MESSAGES_READ: usize = 32;
const CALL_SERIAL: u32 = 2;
const RTKIT_NAME: &str = "org.freedesktop.RealtimeKit1";
const RTKIT_PATH: &str = "/org/freedesktop/RealtimeKit1";

pub fn find_system_bus() -> Option<PathBuf> {
    let Some(address) = env::var_os(SYSTEM_BUS_VARIABLE) else {
        return Some(PathBuf::from(SYSTEM_BUS_SOCKET));
    };
    dbus::find_unix_path(address.to_str()?)
}

// @INVARIANT The bus path comes from the caller, because the Vulkan worker can remove a variable while this thread runs
pub fn raise_thread(bus_path: &Path, uid: u32, tid: u64, nice: i32) -> io::Result<()> {
    let mut bus = dbus::connect(bus_path, uid, SOCKET_TIMEOUT)?;
    let mut body = tid.to_le_bytes().to_vec();
    body.extend(nice.to_le_bytes());
    bus.write_all(&dbus::build_call(
        CALL_SERIAL,
        RTKIT_NAME,
        RTKIT_PATH,
        RTKIT_NAME,
        "MakeThreadHighPriority",
        "ti",
        &body,
    ))?;
    for _ in 0..MAX_MESSAGES_READ {
        let header = dbus::parse_header(&dbus::read_message(&mut bus)?)?;
        match (header.kind, header.reply_serial) {
            (METHOD_RETURN, Some(CALL_SERIAL)) => return Ok(()),
            (ERROR, Some(HELLO_SERIAL | CALL_SERIAL)) => {
                return Err(io::Error::other(header.error_name.unwrap_or_default()));
            }
            _ => {}
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "no reply from rtkit",
    ))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::MetadataExt;
    use std::thread;

    use super::*;

    const RAISED_NICE: i32 = -5;
    const BELOW_RTKIT_FLOOR: i32 = -20;

    // Catches a call that rtkit reads wrong, through the nice the kernel reports for the thread afterwards,
    // and a refusal of rtkit that comes back as success.
    #[test]
    #[ignore = "needs rtkit on the system bus"]
    fn rtkit_lowers_the_nice_of_a_thread_and_refuses_one_below_its_floor() {
        thread::spawn(|| {
            let bus = find_system_bus().expect("a system bus address");
            let uid = fs::metadata("/proc/self")
                .expect("the process folder")
                .uid();
            let tid = read_thread_id();
            raise_thread(&bus, uid, tid, RAISED_NICE).expect("rtkit raises the thread");
            assert_eq!(read_thread_nice(), RAISED_NICE);
            let refused = raise_thread(&bus, uid, tid, BELOW_RTKIT_FLOOR)
                .expect_err("rtkit refuses a nice below its floor");
            assert!(!refused.to_string().is_empty());
        })
        .join()
        .expect("the raised thread finishes");
    }

    fn read_thread_id() -> u64 {
        let link = fs::read_link("/proc/thread-self").expect("the thread folder");
        let tid = link.file_name().and_then(|name| name.to_str());
        tid.and_then(|tid| tid.parse().ok())
            .expect("a numeric thread id")
    }

    fn read_thread_nice() -> i32 {
        let stat = fs::read_to_string("/proc/thread-self/stat").expect("the thread stat");
        let fields = stat.rsplit(')').next().expect("the fields after the name");
        let nice = fields.split_whitespace().nth(16).expect("the nice field");
        nice.parse().expect("a numeric nice")
    }
}
