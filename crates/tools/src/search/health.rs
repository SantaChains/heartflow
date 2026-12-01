//! Per-engine health: cooldowns after failures and a floor between requests.
//!
//! An agent loop can call `web_search` many times in a row. Without a memory
//! of the last failure every call would hit an engine that already answered
//! 429, and hammering is how a short block turns into a long one.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use super::EngineFailure;

/// Pause after an ordinary failure: timeout, 5xx, a page that is not a SERP.
const COOLDOWN_BASE: Duration = Duration::from_secs(30);
/// Pause after 403/429: the upstream is actively refusing this client, and a
/// retry on the ordinary schedule keeps the block alive.
const COOLDOWN_THROTTLED: Duration = Duration::from_secs(5 * 60);
/// Ceiling for the escalating pause.
const COOLDOWN_MAX: Duration = Duration::from_secs(10 * 60);
/// Floor between two requests to one engine.
const MIN_INTERVAL: Duration = Duration::from_millis(120);

/// Health record of one engine. Time is passed in, so every transition is
/// testable without sleeping.
#[derive(Debug, Default)]
struct EngineState {
    /// Consecutive failures; drives the escalation.
    failures: u32,
    cooldown_until: Option<Instant>,
    last_request: Option<Instant>,
}

impl EngineState {
    /// Time left on the cooldown, or `None` when the engine may be asked.
    fn cooldown_remaining(&self, now: Instant) -> Option<Duration> {
        self.cooldown_until?
            .checked_duration_since(now)
            .filter(|left| !left.is_zero())
    }

    /// How long the next request must wait so that two requests to this engine
    /// stay at least [`MIN_INTERVAL`] apart.
    fn interval_remaining(&self, now: Instant) -> Duration {
        self.last_request.map_or(Duration::ZERO, |last| {
            MIN_INTERVAL.saturating_sub(now.saturating_duration_since(last))
        })
    }

    fn mark_request(&mut self, at: Instant) {
        self.last_request = Some(at);
    }

    /// Record a failure and return the pause it earned.
    fn record_failure(&mut self, throttled: bool, now: Instant) -> Duration {
        self.failures = self.failures.saturating_add(1);
        // Each failure in a row doubles the pause, so a dead engine costs one
        // probe per 30s, 60s, ... up to one per ten minutes.
        let steps = self.failures.saturating_sub(1).min(16);
        let cooldown = if throttled {
            COOLDOWN_THROTTLED
        } else {
            COOLDOWN_BASE
        }
        .saturating_mul(1_u32 << steps)
        .min(COOLDOWN_MAX);
        self.cooldown_until = Some(now.checked_add(cooldown).unwrap_or(now));
        cooldown
    }

    /// One success proves the engine is back: the streak and the pause end.
    fn record_success(&mut self) {
        self.failures = 0;
        self.cooldown_until = None;
    }
}

/// One engine's gate: the lock held while its request is in flight, and the
/// health record read and written around it.
#[derive(Default)]
struct Slot {
    busy: Mutex<()>,
    state: Mutex<EngineState>,
}

static SLOTS: Mutex<BTreeMap<String, Arc<Slot>>> = Mutex::new(BTreeMap::new());

/// Take a lock, recovering it if an earlier holder panicked. What a panic can
/// leave behind is a stale cooldown or an idle `busy` flag, never an invariant
/// a later reader depends on; skipping the work instead would turn one
/// panicked request into an engine that never runs again.
fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn slot(engine: &str) -> Arc<Slot> {
    Arc::clone(locked(&SLOTS).entry(engine.to_string()).or_default())
}

/// Why [`run_gated`] produced no result.
#[derive(Debug)]
pub(crate) enum Gated {
    /// The engine is still paused after an earlier failure; nothing was sent.
    Cooling(Duration),
    /// The request ran and failed; `cooldown` is the pause it earned.
    Failed {
        failure: EngineFailure,
        cooldown: Duration,
    },
}

/// Run one engine request under that engine's gate: never two requests in
/// flight, never sooner than [`MIN_INTERVAL`] after the previous one, and
/// never while a cooldown from an earlier failure is running. Success ends the
/// failure streak; a failure extends it.
pub(crate) fn run_gated<T>(
    engine: &str,
    request: impl FnOnce() -> Result<T, EngineFailure>,
) -> Result<T, Gated> {
    let slot = slot(engine);
    let _in_flight = locked(&slot.busy);

    // The cooldown is read under the lock: a sibling request may have failed
    // while this one waited for its turn.
    let (cooling, wait) = {
        let state = locked(&slot.state);
        let now = Instant::now();
        (state.cooldown_remaining(now), state.interval_remaining(now))
    };
    if let Some(left) = cooling {
        return Err(Gated::Cooling(left));
    }
    if !wait.is_zero() {
        thread::sleep(wait);
    }
    locked(&slot.state).mark_request(Instant::now());

    let outcome = request();

    let mut state = locked(&slot.state);
    match outcome {
        Ok(value) => {
            state.record_success();
            Ok(value)
        }
        Err(failure) => {
            let cooldown = state.record_failure(failure.is_throttled(), Instant::now());
            Err(Gated::Failed { failure, cooldown })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use super::{
        run_gated, EngineState, Gated, COOLDOWN_BASE, COOLDOWN_MAX, COOLDOWN_THROTTLED,
        MIN_INTERVAL,
    };
    use crate::search::EngineFailure;

    const SECOND: Duration = Duration::from_secs(1);

    /// Engine names are process-wide state; each test gets its own.
    fn unique(test: &str) -> String {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        format!(
            "health-test/{test}/{}",
            NEXT.fetch_add(1, Ordering::Relaxed)
        )
    }

    #[test]
    fn failures_pause_the_engine_and_the_pause_escalates() {
        let start = Instant::now();
        let mut state = EngineState::default();
        assert!(
            state.cooldown_remaining(start).is_none(),
            "fresh engine may be asked"
        );

        assert_eq!(state.record_failure(false, start), COOLDOWN_BASE);
        assert_eq!(
            state.cooldown_remaining(start + COOLDOWN_BASE - SECOND),
            Some(SECOND)
        );
        assert_eq!(
            state.cooldown_remaining(start + COOLDOWN_BASE),
            None,
            "the pause expires on time"
        );

        let mut expected = COOLDOWN_BASE;
        for step in 0_u32..8 {
            let at = start + COOLDOWN_MAX * 8 + step * SECOND;
            expected = (expected * 2).min(COOLDOWN_MAX);
            assert_eq!(
                state.record_failure(false, at),
                expected,
                "failure {}",
                step + 2
            );
        }
        assert_eq!(expected, COOLDOWN_MAX, "the escalation is capped");
    }

    #[test]
    fn throttling_earns_the_long_pause() {
        let start = Instant::now();
        let mut state = EngineState::default();
        assert_eq!(state.record_failure(true, start), COOLDOWN_THROTTLED);
        assert_eq!(state.record_failure(true, start), COOLDOWN_MAX);
    }

    #[test]
    fn success_resets_the_streak() {
        let start = Instant::now();
        let mut state = EngineState::default();
        assert_eq!(state.record_failure(false, start), COOLDOWN_BASE);
        assert_eq!(state.record_failure(false, start), COOLDOWN_BASE * 2);
        state.record_success();
        assert!(
            state.cooldown_remaining(start).is_none(),
            "success lifts the pause"
        );
        assert_eq!(
            state.record_failure(false, start),
            COOLDOWN_BASE,
            "and starts over"
        );
    }

    #[test]
    fn requests_keep_their_minimum_spacing() {
        let start = Instant::now();
        let mut state = EngineState::default();
        assert_eq!(
            state.interval_remaining(start),
            Duration::ZERO,
            "first request"
        );

        state.mark_request(start);
        assert_eq!(state.interval_remaining(start), MIN_INTERVAL);
        assert_eq!(
            state.interval_remaining(start + SECOND / 10),
            MIN_INTERVAL - SECOND / 10,
            "most of the floor is still owed shortly after a request"
        );
        assert_eq!(
            state.interval_remaining(start + MIN_INTERVAL),
            Duration::ZERO
        );
        assert_eq!(state.interval_remaining(start + SECOND), Duration::ZERO);
    }

    #[test]
    fn a_failed_engine_is_not_asked_again_until_its_pause_ends() {
        let engine = unique("cooldown");
        let sent = AtomicUsize::new(0);
        let send_and_fail = || -> Result<(), EngineFailure> {
            sent.fetch_add(1, Ordering::Relaxed);
            Err(EngineFailure::Throttled(429))
        };
        let failure = run_gated(&engine, send_and_fail).expect_err("first request fails");
        assert!(
            matches!(failure, Gated::Failed { cooldown, .. } if cooldown == COOLDOWN_THROTTLED),
            "{failure:?}"
        );

        let skipped = run_gated(&engine, || {
            sent.fetch_add(1, Ordering::Relaxed);
            Ok(())
        })
        .expect_err("engine is cooling down");
        assert!(
            matches!(skipped, Gated::Cooling(left) if left > Duration::ZERO && left <= COOLDOWN_THROTTLED),
            "{skipped:?}"
        );
        assert_eq!(
            sent.load(Ordering::Relaxed),
            1,
            "a cooling engine is not contacted"
        );
    }

    #[test]
    fn a_healthy_engine_runs_and_stays_healthy() {
        let engine = unique("healthy");
        assert_eq!(run_gated(&engine, || Ok(7)).expect("runs"), 7);
        assert_eq!(run_gated(&engine, || Ok(8)).expect("still runs"), 8);
    }
}
