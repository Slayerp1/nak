//! Host operating system boundary for the pace of the redraws, a clock thread on the vertical blank on Windows.

pub use os::{PACES_REDRAW, Pacer};

// Windows leaves one way to pace redraws on MAILBOX. A FIFO swapchain puts an NVIDIA window on the DXGI path, where the
// picture freezes after resizes. DwmFlush after a 4 ms frame makes the compositor late, and one frame in twenty never
// reaches a 144 Hz screen. The vertical blank wait has no timeout, so a thread takes it and the main thread waits its tick
#[cfg(windows)]
mod os {
    use std::ptr;
    use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
    use std::thread;
    use std::time::{Duration, Instant};

    use windows_sys::Wdk::Graphics::Direct3D::{
        D3DKMT_CLOSEADAPTER, D3DKMT_OPENADAPTERFROMHDC, D3DKMT_WAITFORVERTICALBLANKEVENT,
        D3DKMTCloseAdapter, D3DKMTOpenAdapterFromHdc, D3DKMTWaitForVerticalBlankEvent,
    };
    use windows_sys::Win32::Graphics::Gdi::{CreateDCW, DeleteDC};
    use winit::monitor::MonitorHandle;
    use winit::platform::windows::MonitorHandleExtWindows;

    pub const PACES_REDRAW: bool = true;
    const LEASE_TICKS: u8 = 2;
    const TICK_WAIT_PERIODS: u32 = 2;
    const INSTANT_WAIT: Duration = Duration::from_micros(200);
    const SHORTEST_SLEEP: Duration = Duration::from_micros(500);
    const LONGEST_PRESENT_HOLD: Duration = Duration::from_millis(2);

    #[derive(Default)]
    pub struct Pacer {
        clock: Option<Arc<Clock>>,
        hmonitor: isize,
        stuck_at_seq: Option<u64>,
        has_started_on_tick: bool,
    }

    impl Pacer {
        pub fn hold_present(&mut self, monitor: Option<&MonitorHandle>, period: Duration) {
            let Some(monitor) = monitor else {
                return;
            };
            let clock = self.clock.get_or_insert_with(spawn_clock);
            let vblank_at = {
                let mut state = clock.lock_state();
                state.period = period;
                if monitor.hmonitor() != self.hmonitor {
                    self.hmonitor = monitor.hmonitor();
                    self.has_started_on_tick = false;
                    state.device = monitor.native_id().encode_utf16().chain([0]).collect();
                    state.device_serial += 1;
                }
                clock.renew_lease(&mut state);
                state.vblank_at
            };
            if let Some(vblank_at) = vblank_at.filter(|_| self.has_started_on_tick)
                && let Some(rest) = calculate_present_hold(vblank_at.elapsed(), period)
            {
                thread::sleep(rest);
            }
        }

        pub fn wait_for_vblank(&mut self, frame_started: Instant, period: Duration) {
            self.has_started_on_tick = self.wait_for_tick(period);
            if !self.has_started_on_tick {
                let rest = period.saturating_sub(frame_started.elapsed());
                if rest >= SHORTEST_SLEEP {
                    thread::sleep(rest);
                }
            }
        }

        pub fn reset(&mut self) {
            self.has_started_on_tick = false;
        }

        // @INVARIANT The tick is read after the present, so a frame longer than one period waits for the tick after its present
        fn wait_for_tick(&mut self, period: Duration) -> bool {
            let Some(clock) = &self.clock else {
                return false;
            };
            let mut state = clock.lock_state();
            let seq = state.seq;
            if self.stuck_at_seq == Some(seq) {
                return false;
            }
            self.stuck_at_seq = None;
            clock.renew_lease(&mut state);
            let deadline = Instant::now() + period * TICK_WAIT_PERIODS;
            while state.seq == seq {
                let rest = deadline.saturating_duration_since(Instant::now());
                if rest.is_zero() {
                    self.stuck_at_seq = Some(seq);
                    return false;
                }
                state = clock
                    .ticked
                    .wait_timeout(state, rest)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
            true
        }
    }

    impl Drop for Pacer {
        fn drop(&mut self) {
            if let Some(clock) = &self.clock {
                clock.lock_state().is_closed = true;
                clock.leased.notify_one();
            }
        }
    }

    struct Clock {
        state: Mutex<ClockState>,
        ticked: Condvar,
        leased: Condvar,
    }

    impl Clock {
        fn new() -> Self {
            Self {
                state: Mutex::new(ClockState {
                    seq: 0,
                    vblank_at: None,
                    lease: 0,
                    is_closed: false,
                    period: Duration::ZERO,
                    device: Vec::new(),
                    device_serial: 0,
                }),
                ticked: Condvar::new(),
                leased: Condvar::new(),
            }
        }

        fn lock_state(&self) -> MutexGuard<'_, ClockState> {
            self.state.lock().unwrap_or_else(PoisonError::into_inner)
        }

        fn renew_lease(&self, state: &mut ClockState) {
            if state.lease == 0 {
                self.leased.notify_one();
            }
            state.lease = LEASE_TICKS;
        }

        fn publish_tick(&self, vblank_at: Option<Instant>) {
            let mut state = self.lock_state();
            state.seq += 1;
            state.vblank_at = vblank_at;
            drop(state);
            self.ticked.notify_one();
        }

        fn run(&self) {
            let mut adapter = None;
            let mut device = Vec::new();
            let mut device_serial = 0;
            let mut instant_waits = 0;
            loop {
                let period = {
                    let mut state = self.lock_state();
                    while state.lease == 0 && !state.is_closed {
                        state = self
                            .leased
                            .wait(state)
                            .unwrap_or_else(PoisonError::into_inner);
                        instant_waits = 0;
                    }
                    if state.is_closed {
                        break;
                    }
                    state.lease -= 1;
                    if state.device_serial != device_serial {
                        device_serial = state.device_serial;
                        device.clone_from(&state.device);
                        close_adapter(adapter.take());
                        instant_waits = 0;
                    }
                    state.period
                };
                if adapter.is_none() {
                    adapter = open_adapter(&device);
                }
                let started = Instant::now();
                let has_waited = adapter.as_ref().is_some_and(wait_for_vertical_blank);
                let vblank_at =
                    if is_vertical_blank(has_waited, started.elapsed(), &mut instant_waits) {
                        Some(Instant::now())
                    } else {
                        if !has_waited {
                            close_adapter(adapter.take());
                        }
                        thread::sleep(period);
                        None
                    };
                self.publish_tick(vblank_at);
            }
            close_adapter(adapter);
        }
    }

    #[rustfmt::skip]
    struct ClockState {
        seq           : u64,
        vblank_at     : Option<Instant>,
        lease         : u8,
        is_closed     : bool,
        period        : Duration,
        device        : Vec<u16>,
        device_serial : u64,
    }

    struct Adapter {
        handle: u32,
        source: u32,
    }

    fn spawn_clock() -> Arc<Clock> {
        let clock = Arc::new(Clock::new());
        let thread_clock = Arc::clone(&clock);
        let _ = thread::Builder::new()
            .name("vblank".to_owned())
            .spawn(move || thread_clock.run());
        clock
    }

    fn calculate_present_hold(phase: Duration, period: Duration) -> Option<Duration> {
        (period / 4)
            .min(LONGEST_PRESENT_HOLD)
            .checked_sub(phase)
            .filter(|rest| !rest.is_zero())
    }

    // @INVARIANT One wait under 200 us is a thread that left its park before a vertical blank, two in a row a sleeping monitor
    fn is_vertical_blank(has_waited: bool, waited: Duration, instant_waits: &mut u8) -> bool {
        if !has_waited {
            *instant_waits = 0;
            return false;
        }
        if waited >= INSTANT_WAIT {
            *instant_waits = 0;
            return true;
        }
        *instant_waits = instant_waits.saturating_add(1);
        *instant_waits < 2
    }

    fn open_adapter(device: &[u16]) -> Option<Adapter> {
        if device.is_empty() {
            return None;
        }
        // @SAFETY The device name ends in a 0, the DC is deleted before the block ends, and the open call writes into its local
        unsafe {
            let dc = CreateDCW(device.as_ptr(), device.as_ptr(), ptr::null(), ptr::null());
            if dc.is_null() {
                return None;
            }
            let mut open = D3DKMT_OPENADAPTERFROMHDC {
                hDc: dc,
                ..Default::default()
            };
            let status = D3DKMTOpenAdapterFromHdc(&mut open);
            DeleteDC(dc);
            (status == 0).then_some(Adapter {
                handle: open.hAdapter,
                source: open.VidPnSourceId,
            })
        }
    }

    fn wait_for_vertical_blank(adapter: &Adapter) -> bool {
        let event = D3DKMT_WAITFORVERTICALBLANKEVENT {
            hAdapter: adapter.handle,
            hDevice: 0,
            VidPnSourceId: adapter.source,
        };
        // @SAFETY The call reads the three fields of the local and blocks the calling thread until the vertical blank
        unsafe { D3DKMTWaitForVerticalBlankEvent(&event) == 0 }
    }

    fn close_adapter(adapter: Option<Adapter>) {
        if let Some(adapter) = adapter {
            let close = D3DKMT_CLOSEADAPTER {
                hAdapter: adapter.handle,
            };
            // @SAFETY The handle came from D3DKMTOpenAdapterFromHdc and this is its one close
            unsafe { D3DKMTCloseAdapter(&close) };
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        // Catches a clock that takes the one early return after its park for a sleeping monitor and sleeps over a vertical blank, a clock that keeps giving a time to its ticks while the monitor sends no vertical blank, and a failed wait that counts toward the next pair.
        #[test]
        fn one_instant_wait_is_a_vertical_blank_and_two_in_a_row_are_a_monitor_with_none() {
            let instant = Duration::from_micros(150);
            let whole = Duration::from_micros(6_946);
            let mut instant_waits = 0;

            assert!(is_vertical_blank(true, instant, &mut instant_waits));
            assert!(!is_vertical_blank(true, instant, &mut instant_waits));
            assert!(!is_vertical_blank(true, instant, &mut instant_waits));
            assert!(is_vertical_blank(true, whole, &mut instant_waits));
            assert!(is_vertical_blank(true, instant, &mut instant_waits));
            assert!(is_vertical_blank(true, INSTANT_WAIT, &mut instant_waits));
            assert!(is_vertical_blank(true, instant, &mut instant_waits));
            assert!(!is_vertical_blank(false, whole, &mut instant_waits));
            assert!(is_vertical_blank(true, instant, &mut instant_waits));
        }

        // Catches a hold that keeps a frame past a quarter of the period or past 2 ms, a hold on a frame that is already later than that, and a sleep of zero.
        #[test]
        fn a_frame_holds_its_present_to_a_quarter_of_the_period_and_2_ms_at_most() {
            let at_144_hz = Duration::from_nanos(6_945_892);
            let at_60_hz = Duration::from_nanos(16_666_667);
            let us = Duration::from_micros;

            assert_eq!(
                calculate_present_hold(us(300), at_144_hz),
                Some(at_144_hz / 4 - us(300))
            );
            assert_eq!(calculate_present_hold(at_144_hz / 4, at_144_hz), None);
            assert_eq!(calculate_present_hold(us(4_000), at_144_hz), None);
            assert_eq!(calculate_present_hold(us(500), at_60_hz), Some(us(1_500)));
            assert_eq!(calculate_present_hold(us(2_000), at_60_hz), None);
        }

        // Catches a main thread that waits two periods again on every frame while the clock gives no tick (the longest period overflows the deadline of a second wait), a pacer that never returns to a clock whose sequence moved, a wait that lets the clock park under it, and a frame after a failed wait that holds its present on an old vertical blank.
        #[test]
        fn a_clock_with_no_tick_is_left_at_its_deadline_and_taken_back_when_its_sequence_moves() {
            let mut pacer = Pacer::default();
            assert!(!pacer.wait_for_tick(Duration::ZERO));
            assert_eq!(pacer.stuck_at_seq, None);

            let clock = Arc::new(Clock::new());
            pacer.clock = Some(Arc::clone(&clock));
            assert!(!pacer.wait_for_tick(Duration::ZERO));
            assert_eq!(pacer.stuck_at_seq, Some(0));
            assert_eq!(clock.lock_state().lease, LEASE_TICKS);
            assert!(!pacer.wait_for_tick(Duration::MAX));

            clock.publish_tick(None);
            pacer.has_started_on_tick = true;
            pacer.wait_for_vblank(Instant::now(), Duration::ZERO);
            assert_eq!(pacer.stuck_at_seq, Some(1));
            assert!(!pacer.has_started_on_tick);
        }
    }
}

#[cfg(target_os = "linux")]
mod os {
    use std::time::{Duration, Instant};

    use winit::monitor::MonitorHandle;

    pub const PACES_REDRAW: bool = false;

    #[derive(Default)]
    pub struct Pacer {}

    impl Pacer {
        pub fn hold_present(&mut self, _monitor: Option<&MonitorHandle>, _period: Duration) {}

        pub fn wait_for_vblank(&mut self, _frame_started: Instant, _period: Duration) {}

        pub fn reset(&mut self) {}
    }
}
