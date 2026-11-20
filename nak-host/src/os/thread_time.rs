//! Host operating system boundary for the CPU time of the calling thread.
//! Reads the CPU time the kernel charged to this thread on Linux, and gives `None` on Windows, whose thread times move in ticks.

pub use os::read_thread_cpu_us;

#[cfg(windows)]
mod os {
    pub fn read_thread_cpu_us() -> Option<f64> {
        None
    }
}

#[cfg(target_os = "linux")]
mod os {
    pub fn read_thread_cpu_us() -> Option<f64> {
        let mut now = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // @SAFETY clock_gettime writes one timespec into the local it is given
        if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut now) } != 0 {
            return None;
        }
        Some(now.tv_sec as f64 * 1e6 + now.tv_nsec as f64 / 1e3)
    }

    #[cfg(test)]
    mod tests {
        use std::hint;
        use std::thread;

        use super::*;

        const SPIN_US: f64 = 40_000.0;

        // Catches a thread clock that counts the wall time or the CPU time of another thread, which would charge a guest
        // with the time its thread waited behind other work.
        #[test]
        fn the_thread_clock_leaves_out_the_cpu_time_another_thread_spends() {
            let started_us = read_thread_cpu_us().expect("the thread clock");
            thread::spawn(|| {
                let spin_started_us = read_thread_cpu_us().expect("the thread clock");
                while read_thread_cpu_us().expect("the thread clock") - spin_started_us < SPIN_US {
                    hint::spin_loop();
                }
            })
            .join()
            .expect("the spinning thread finishes");
            let spent_us = read_thread_cpu_us().expect("the thread clock") - started_us;
            assert!(spent_us < SPIN_US / 4.0, "{spent_us} us");
        }
    }
}
