//! Host operating system boundary for the pace of the redraws, a clock thread on the vertical blank on Windows.

pub use os::{PACES_REDRAW, Pacer};

// Windows leaves one way to pace redraws on MAILBOX. A FIFO swapchain puts an NVIDIA window on the DXGI path, where the
// picture freezes after resizes. DwmFlush after a 4 ms frame makes the compositor late, and one frame in twenty never
// reaches a 144 Hz screen. The vertical blank wait has no timeout, so a thread takes it and wakes the event loop on its
// tick, and the main thread never sleeps after a present
#[cfg(windows)]
mod os {
    use std::mem;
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

    use crate::net::WakeProxy;

    pub const PACES_REDRAW: bool = true;
    const LEASE_TICKS: u8 = 2;
    const INSTANT_WAIT: Duration = Duration::from_micros(200);
    const LONGEST_PRESENT_HOLD: Duration = Duration::from_millis(2);
    // Windows reports a refresh period up to 78 us shorter than the vertical blank measured on screen, so the end of a
    // period 500 us past it comes after the tick of a running clock
    const PERIOD_MARGIN: Duration = Duration::from_micros(500);

    // A redraw inside the period of the last present waits for the next tick of the clock, or for the end of that period
    // when the wait of the clock hangs, so a stream of input presents once per refresh. A redraw after a whole period
    // draws at once and starts no clock thread
    #[rustfmt::skip]
    pub struct Pacer {
        clock          : Option<Arc<Clock>>,
        wake           : WakeProxy,
        hmonitor       : isize,
        device         : Vec<u16>,
        last_presented : Option<PresentedFrame>,
        gate           : GateState,
    }

    impl Pacer {
        pub fn new(wake: WakeProxy) -> Self {
            Self {
                clock: None,
                wake,
                hmonitor: 0,
                device: Vec::new(),
                last_presented: None,
                gate: GateState::Idle,
            }
        }

        // @INVARIANT The sequence of the clock is read after the present, so the next redraw of a frame longer than one
        // period waits for the tick after its present
        pub fn mark_presented(
            &mut self,
            monitor: Option<&MonitorHandle>,
            period: Duration,
            now: Instant,
        ) {
            let has_new_device = monitor.is_some_and(|monitor| monitor.hmonitor() != self.hmonitor);
            if let Some(monitor) = monitor.filter(|_| has_new_device) {
                self.hmonitor = monitor.hmonitor();
                self.device = monitor.native_id().encode_utf16().chain([0]).collect();
            }
            let seq = self.clock.as_ref().map_or(0, |clock| {
                let mut state = clock.lock_state();
                state.period = period;
                if has_new_device {
                    state.device.clone_from(&self.device);
                    state.device_serial += 1;
                }
                state.seq
            });
            self.last_presented = Some(PresentedFrame {
                seq,
                at: now,
                period,
            });
        }

        pub fn request_paced(&mut self, now: Instant) -> bool {
            if self.gate != GateState::Idle {
                return false;
            }
            let Some(last) = (self.last_presented).filter(|last| now < last.calculate_period_end())
            else {
                self.gate = GateState::Requested { on_tick: false };
                return true;
            };
            let clock = (self.clock)
                .get_or_insert_with(|| spawn_clock(&self.wake, last.period, &self.device));
            let mut state = clock.lock_state();
            clock.renew_lease(&mut state);
            if state.seq != last.seq {
                self.gate = GateState::Requested { on_tick: true };
                return true;
            }
            state.wake_requested = true;
            self.gate = GateState::WaitingVblank;
            false
        }

        pub fn request_immediate(&mut self) {
            self.gate = GateState::Requested { on_tick: false };
        }

        // Returns whether the redraw that waits for the clock goes, once the clock ticked or the period of the last
        // present ended
        pub fn release_redraw(&mut self, now: Instant) -> bool {
            let (GateState::WaitingVblank, Some(clock), Some(last)) =
                (self.gate, &self.clock, self.last_presented)
            else {
                return false;
            };
            let mut state = clock.lock_state();
            let has_ticked = state.seq != last.seq;
            if !has_ticked && now < last.calculate_period_end() {
                return false;
            }
            state.wake_requested = false;
            if has_ticked {
                clock.renew_lease(&mut state);
            }
            self.gate = GateState::Requested {
                on_tick: has_ticked,
            };
            true
        }

        pub fn find_wake_time(&self) -> Option<Instant> {
            (self.last_presented)
                .filter(|_| self.gate == GateState::WaitingVblank)
                .map(|last| last.calculate_period_end())
        }

        pub fn take_frame_on_tick(&mut self) -> bool {
            mem::replace(&mut self.gate, GateState::Idle) == GateState::Requested { on_tick: true }
        }

        pub fn hold_present(&self) {
            let (Some(clock), Some(last)) = (&self.clock, self.last_presented) else {
                return;
            };
            let vblank_at = clock.lock_state().vblank_at;
            if let Some(rest) = vblank_at
                .and_then(|vblank_at| calculate_present_hold(vblank_at.elapsed(), last.period))
            {
                thread::sleep(rest);
            }
        }

        // Only the size loop of Windows waits here, since that loop holds the pointer and the keys
        pub fn wait_for_tick(&mut self, now: Instant) {
            let Some(last) = (self.last_presented).filter(|last| now < last.calculate_period_end())
            else {
                return;
            };
            let clock = (self.clock)
                .get_or_insert_with(|| spawn_clock(&self.wake, last.period, &self.device));
            let mut state = clock.lock_state();
            clock.renew_lease(&mut state);
            while let Some(rest) = calculate_tick_wait(last, state.seq, Instant::now()) {
                state = (clock.ticked.wait_timeout(state, rest))
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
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

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum GateState {
        Idle,
        WaitingVblank,
        Requested { on_tick: bool },
    }

    #[derive(Clone, Copy)]
    struct PresentedFrame {
        seq: u64,
        at: Instant,
        period: Duration,
    }

    impl PresentedFrame {
        fn calculate_period_end(&self) -> Instant {
            self.at + self.period + PERIOD_MARGIN
        }
    }

    struct Clock {
        state: Mutex<ClockState>,
        leased: Condvar,
        ticked: Condvar,
        wake: WakeProxy,
    }

    impl Clock {
        fn new(wake: WakeProxy, period: Duration, device: Vec<u16>) -> Self {
            Self {
                state: Mutex::new(ClockState {
                    seq: 0,
                    vblank_at: None,
                    lease: 0,
                    wake_requested: false,
                    is_closed: false,
                    period,
                    device,
                    device_serial: 0,
                }),
                leased: Condvar::new(),
                ticked: Condvar::new(),
                wake,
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

        // @INVARIANT The request for a wake is taken under the lock that moves the sequence, so a redraw that found the
        // old sequence always gets the wake of the tick that moves it
        fn publish_tick(&self, vblank_at: Option<Instant>) {
            let mut state = self.lock_state();
            state.seq += 1;
            state.vblank_at = vblank_at;
            let wakes = mem::take(&mut state.wake_requested);
            drop(state);
            self.ticked.notify_one();
            if wakes && let Some(proxy) = &*self.wake.lock().unwrap_or_else(PoisonError::into_inner)
            {
                let _ = proxy.send_event(());
            }
        }

        // @INVARIANT The clock parks only with no lease left and no redraw waiting for its tick
        fn run(&self) {
            let mut adapter = None;
            let mut device = Vec::new();
            let mut device_serial = None;
            let mut instant_waits = 0;
            loop {
                let period = {
                    let mut state = self.lock_state();
                    while state.lease == 0 && !state.wake_requested && !state.is_closed {
                        state = self
                            .leased
                            .wait(state)
                            .unwrap_or_else(PoisonError::into_inner);
                        instant_waits = 0;
                    }
                    if state.is_closed {
                        break;
                    }
                    state.lease = state.lease.saturating_sub(1);
                    if device_serial != Some(state.device_serial) {
                        device_serial = Some(state.device_serial);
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
        seq            : u64,
        vblank_at      : Option<Instant>,
        lease          : u8,
        wake_requested : bool,
        is_closed      : bool,
        period         : Duration,
        device         : Vec<u16>,
        device_serial  : u64,
    }

    struct Adapter {
        handle: u32,
        source: u32,
    }

    fn spawn_clock(wake: &WakeProxy, period: Duration, device: &[u16]) -> Arc<Clock> {
        let clock = Arc::new(Clock::new(Arc::clone(wake), period, device.to_vec()));
        let thread_clock = Arc::clone(&clock);
        let _ = thread::Builder::new()
            .name("vblank".to_owned())
            .spawn(move || thread_clock.run());
        clock
    }

    fn calculate_tick_wait(last: PresentedFrame, seq: u64, now: Instant) -> Option<Duration> {
        (seq == last.seq)
            .then(|| last.calculate_period_end().saturating_duration_since(now))
            .filter(|rest| !rest.is_zero())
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

        const AT_144_HZ: Duration = Duration::from_nanos(6_944_444);

        fn build_pacer_on_clock(period: Duration) -> (Pacer, Arc<Clock>) {
            let wake: WakeProxy = Arc::new(Mutex::new(None));
            let clock = Arc::new(Clock::new(Arc::clone(&wake), period, Vec::new()));
            let mut pacer = Pacer::new(wake);
            pacer.clock = Some(Arc::clone(&clock));
            (pacer, clock)
        }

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

        // Catches a redraw after an idle period that waits for a tick or starts the clock thread, a stream of redraws
        // inside one period that presents more than once, a frame longer than a period whose next redraw goes before the
        // tick that follows its present, a waiting redraw that never asks the clock for the wake of its tick, and a request
        // that finds the tick and lets the clock park under the next frame.
        #[test]
        fn a_redraw_inside_the_period_of_the_last_present_waits_for_the_tick_that_follows_it() {
            let wake: WakeProxy = Arc::new(Mutex::new(None));
            let mut pacer = Pacer::new(Arc::clone(&wake));
            let start = Instant::now();
            let idle = start + AT_144_HZ + PERIOD_MARGIN;
            let inside = idle + Duration::from_millis(1);

            assert!(pacer.request_paced(start));
            assert!(!pacer.take_frame_on_tick());
            pacer.mark_presented(None, AT_144_HZ, start);
            assert!(pacer.request_paced(idle));
            assert!(pacer.clock.is_none());
            assert!(!pacer.take_frame_on_tick());

            let clock = Arc::new(Clock::new(wake, AT_144_HZ, Vec::new()));
            pacer.clock = Some(Arc::clone(&clock));
            clock.publish_tick(None);
            pacer.mark_presented(None, AT_144_HZ, idle);
            assert!(!pacer.request_paced(inside));
            assert!(!pacer.request_paced(inside));
            assert!(clock.lock_state().wake_requested);
            assert!(!pacer.release_redraw(inside));
            assert_eq!(
                pacer.find_wake_time(),
                Some(idle + AT_144_HZ + PERIOD_MARGIN)
            );

            clock.publish_tick(Some(inside));
            assert!(!clock.lock_state().wake_requested);
            assert!(pacer.release_redraw(inside));
            assert_eq!(pacer.find_wake_time(), None);
            assert!(!pacer.request_paced(inside));
            assert!(pacer.take_frame_on_tick());

            pacer.mark_presented(None, AT_144_HZ, inside);
            clock.publish_tick(None);
            clock.lock_state().lease = 0;
            assert!(pacer.request_paced(inside));
            assert_eq!(clock.lock_state().lease, LEASE_TICKS);
            assert!(pacer.take_frame_on_tick());
        }

        // Catches a window that stops drawing when the wait of the clock hangs, a redraw that goes before the end of the
        // period with no tick, a frame that holds its present on a tick that never came, and a request for a wake that
        // outlives the redraw it was for.
        #[test]
        fn a_redraw_waiting_on_a_clock_with_no_tick_goes_at_the_end_of_the_period() {
            let at_60_hz = Duration::from_nanos(16_666_667);
            let (mut pacer, clock) = build_pacer_on_clock(at_60_hz);
            let presented = Instant::now();
            let period_end = presented + at_60_hz + PERIOD_MARGIN;
            pacer.mark_presented(None, at_60_hz, presented);

            assert!(!pacer.request_paced(presented));
            assert!(!pacer.release_redraw(period_end - Duration::from_micros(1)));
            assert!(pacer.release_redraw(period_end));
            assert!(!clock.lock_state().wake_requested);
            assert!(!pacer.take_frame_on_tick());
        }

        // Catches a frame of the size loop that waits on after the clock ticked or past the period of its present, a wait
        // after an old present that starts the clock thread, and a wait that leaves the clock parked so its tick does not come.
        #[test]
        fn a_frame_of_the_size_loop_waits_until_the_tick_after_its_present_or_the_end_of_its_period()
         {
            let start = Instant::now();
            let period_end = start + AT_144_HZ + PERIOD_MARGIN;
            let last = PresentedFrame {
                seq: 4,
                at: start,
                period: AT_144_HZ,
            };
            let ms = Duration::from_millis;

            assert_eq!(
                calculate_tick_wait(last, 4, period_end - ms(1)),
                Some(ms(1))
            );
            assert_eq!(calculate_tick_wait(last, 4, period_end), None);
            assert_eq!(calculate_tick_wait(last, 5, start), None);

            let mut idle = Pacer::new(Arc::new(Mutex::new(None)));
            idle.mark_presented(None, AT_144_HZ, start);
            idle.wait_for_tick(period_end);
            assert!(idle.clock.is_none());

            let (mut pacer, clock) = build_pacer_on_clock(AT_144_HZ);
            pacer.mark_presented(None, AT_144_HZ, start);
            clock.publish_tick(Some(start));
            clock.lock_state().lease = 0;
            pacer.wait_for_tick(start);
            assert_eq!(clock.lock_state().lease, LEASE_TICKS);
        }

        // Catches a pointer move after a click in the same batch of messages that turns the frame of the click into a
        // frame on a tick, a frame that leaves the gate closed so the next redraw never goes, and a frame drawn in a
        // resize handler that leaves a redraw waiting so a second frame follows it on the tick.
        #[test]
        fn an_immediate_redraw_never_becomes_a_frame_on_a_tick_and_every_frame_opens_the_gate() {
            let (mut pacer, clock) = build_pacer_on_clock(AT_144_HZ);
            let presented = Instant::now();
            pacer.mark_presented(None, AT_144_HZ, presented);

            assert!(!pacer.request_paced(presented));
            pacer.request_immediate();
            clock.publish_tick(Some(presented));
            assert!(!pacer.request_paced(presented));
            assert!(!pacer.release_redraw(presented));
            assert!(!pacer.take_frame_on_tick());
            assert!(pacer.request_paced(presented));
            assert!(pacer.take_frame_on_tick());

            pacer.mark_presented(None, AT_144_HZ, presented);
            assert!(!pacer.request_paced(presented));
            assert!(!pacer.take_frame_on_tick());
            assert_eq!(pacer.find_wake_time(), None);
            assert!(!pacer.release_redraw(presented + AT_144_HZ + PERIOD_MARGIN));
        }
    }
}

#[cfg(target_os = "linux")]
mod os {
    use std::time::{Duration, Instant};

    use winit::monitor::MonitorHandle;

    use crate::net::WakeProxy;

    pub const PACES_REDRAW: bool = false;

    pub struct Pacer {}

    impl Pacer {
        pub fn new(_wake: WakeProxy) -> Self {
            Self {}
        }

        pub fn mark_presented(
            &mut self,
            _monitor: Option<&MonitorHandle>,
            _period: Duration,
            _now: Instant,
        ) {
        }

        pub fn request_paced(&mut self, _now: Instant) -> bool {
            true
        }

        pub fn request_immediate(&mut self) {}

        pub fn release_redraw(&mut self, _now: Instant) -> bool {
            false
        }

        pub fn find_wake_time(&self) -> Option<Instant> {
            None
        }

        pub fn take_frame_on_tick(&mut self) -> bool {
            false
        }

        pub fn hold_present(&self) {}

        pub fn wait_for_tick(&mut self, _now: Instant) {}
    }
}
