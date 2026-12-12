use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

/// Monotonic, start/stop-gated and pause-aware recording clock.
///
/// Video and audio pipelines both check `is_emitting()` so they begin emitting
/// on the exact instant the first video frame arrives, freeze together during
/// pause intervals, and stop emitting together before teardown — eliminating
/// startup/shutdown A/V offset and pause/resume drift.
#[derive(Debug)]
pub struct RecordingClock {
    started: AtomicBool,
    paused: AtomicBool,
    stopped: AtomicBool,
    state: Mutex<ClockState>,
}

#[derive(Debug)]
struct ClockState {
    started_at: Option<Instant>,
    paused_at: Option<Instant>,
    stopped_at: Option<Instant>,
    total_paused: Duration,
}

impl RecordingClock {
    /// Creates a clock that is already started (used in unit tests).
    #[cfg(test)]
    pub fn start_now() -> Self {
        let clock = Self::new_waiting();
        clock.mark_started();
        clock
    }

    /// Creates a clock waiting for the first captured video frame to open the A/V gate.
    pub fn new_waiting() -> Self {
        Self {
            started: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            state: Mutex::new(ClockState {
                started_at: None,
                paused_at: None,
                stopped_at: None,
                total_paused: Duration::ZERO,
            }),
        }
    }

    /// Opens the A/V emission gate (idempotent). Called when the first video frame arrives.
    pub fn mark_started(&self) {
        let mut st = self.state.lock();
        if st.started_at.is_none() {
            st.started_at = Some(Instant::now());
            self.started.store(true, Ordering::Release);
        }
    }

    /// Closes the A/V emission gate atomically before stopping capture/mixer threads.
    pub fn mark_stopped(&self) {
        let mut st = self.state.lock();
        if st.stopped_at.is_none() {
            st.stopped_at = Some(Instant::now());
            self.stopped.store(true, Ordering::Release);
        }
    }

    /// True only when started, not paused, and not stopped.
    #[inline]
    pub fn is_emitting(&self) -> bool {
        self.started.load(Ordering::Acquire)
            && !self.paused.load(Ordering::Acquire)
            && !self.stopped.load(Ordering::Acquire)
    }

    /// Returns whether the clock is currently paused.
    #[inline]
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    /// Pauses the clock. Repeated calls while already paused are no-ops.
    pub fn pause(&self) {
        let mut state = self.state.lock();
        if state.paused_at.is_none() {
            state.paused_at = Some(Instant::now());
            self.paused.store(true, Ordering::Release);
        }
    }

    /// Resumes the clock and accumulates the elapsed pause duration.
    pub fn resume(&self) {
        let mut state = self.state.lock();
        if let Some(paused_at) = state.paused_at.take() {
            if state.started_at.is_some() {
                state.total_paused += paused_at.elapsed();
            }
            self.paused.store(false, Ordering::Release);
        }
    }

    /// Returns the active (non-paused) elapsed recording duration.
    pub fn elapsed_active(&self) -> Duration {
        let state = self.state.lock();
        let Some(started_at) = state.started_at else {
            return Duration::ZERO;
        };
        let end = state
            .stopped_at
            .or(state.paused_at)
            .unwrap_or_else(Instant::now);
        end.saturating_duration_since(started_at)
            .saturating_sub(state.total_paused)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn pause_freezes_active_duration() {
        let clock = RecordingClock::start_now();
        assert!(clock.is_emitting());
        thread::sleep(Duration::from_millis(25));
        clock.pause();
        assert!(clock.is_paused());
        assert!(!clock.is_emitting());
        let frozen = clock.elapsed_active();
        thread::sleep(Duration::from_millis(40));
        let still_frozen = clock.elapsed_active();
        assert_eq!(frozen, still_frozen);

        clock.resume();
        assert!(!clock.is_paused());
        assert!(clock.is_emitting());
        thread::sleep(Duration::from_millis(25));
        let after_resume = clock.elapsed_active();
        assert!(after_resume > frozen);
        assert!(after_resume < frozen + Duration::from_millis(120));
    }
}
