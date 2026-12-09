//! Timing rules only. This module does not call Chaster or change a lock.

use std::time::Duration;

use chrono::NaiveDate;

#[derive(Clone, Copy)]
pub(crate) struct Timing {
    pub grace: Duration,
    pub once_per_night: bool,
    pub repeat_every: Option<Duration>,
}

#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct Due {
    pub grace_elapsed: bool,
    pub once: bool,
    pub repeat: bool,
}

/// A candidate computed from the current nighttime and known continuous light state.
/// The caller is responsible for tracking the aggregate light state and claiming due
/// actions durably before any external call. Unknown light state must not be passed
/// as an active violation.
#[derive(Default)]
pub(crate) struct TimingState {
    previous: Option<Timing>,
    violation_since: Option<Duration>,
    repeat_claimed_at: Option<Duration>,
}

impl TimingState {
    /// `now` is elapsed monotonic time, not a wall-clock timestamp. `once_claimed`
    /// comes from the caller's per-lock, per-night ledger, not this transient state.
    pub(crate) fn observe(
        &mut self,
        now: Duration,
        night: Option<NaiveDate>,
        any_light_on: bool,
        timing: Timing,
        once_claimed: bool,
    ) -> Due {
        if night.is_none() || !any_light_on {
            *self = Self::default();
            return Due::default();
        }
        // Overlapping nights may change the ledger's date without interrupting
        // nighttime. Keep the continuous grace and repeat spacing in that case.
        if self.previous.is_none_or(|old| {
            old.grace != timing.grace
                || old.once_per_night != timing.once_per_night
                || old.repeat_every != timing.repeat_every
        }) {
            self.previous = Some(timing);
            self.violation_since = Some(now);
            self.repeat_claimed_at = None;
        }

        let elapsed = now.saturating_sub(*self.violation_since.get_or_insert(now));
        let Some(after_grace) = elapsed.checked_sub(timing.grace) else {
            return Due::default();
        };
        Due {
            grace_elapsed: true,
            once: timing.once_per_night && !once_claimed,
            repeat: timing.repeat_every.is_some_and(|interval| {
                !interval.is_zero()
                    && self
                        .repeat_claimed_at
                        .map_or(after_grace, |claimed| now.saturating_sub(claimed))
                        >= interval
            }),
        }
    }

    /// Record a claimed repeat, including an uncertain external write. Missed ticks
    /// are not replayed in a burst: the interval restarts from this claim.
    pub(crate) fn claim_repeat(&mut self, now: Duration) {
        self.repeat_claimed_at = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mins(n: u64) -> Duration {
        Duration::from_secs(n * 60)
    }

    fn date(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, day).unwrap()
    }

    fn both() -> Timing {
        Timing {
            grace: mins(5),
            once_per_night: true,
            repeat_every: Some(mins(10)),
        }
    }

    #[test]
    fn once_at_grace_and_repeat_after_its_own_interval() {
        let mut state = TimingState::default();
        let night = Some(date(10));
        assert_eq!(
            state.observe(mins(0), night, true, both(), false),
            Due::default()
        );
        assert_eq!(
            state.observe(mins(4), night, true, both(), false),
            Due::default()
        );
        assert_eq!(
            state.observe(mins(5), night, true, both(), false),
            Due {
                grace_elapsed: true,
                once: true,
                repeat: false
            }
        );
        assert_eq!(
            state.observe(mins(14), night, true, both(), true),
            Due {
                grace_elapsed: true,
                once: false,
                repeat: false
            }
        );
        assert_eq!(
            state.observe(mins(15), night, true, both(), true),
            Due {
                grace_elapsed: true,
                once: false,
                repeat: true
            }
        );
        state.claim_repeat(mins(15));
        assert_eq!(
            state.observe(mins(24), night, true, both(), true),
            Due {
                grace_elapsed: true,
                once: false,
                repeat: false
            }
        );
        assert!(state.observe(mins(45), night, true, both(), true).repeat);
        state.claim_repeat(mins(45));
        assert_eq!(
            state.observe(mins(46), night, true, both(), true),
            Due {
                grace_elapsed: true,
                once: false,
                repeat: false
            }
        );
    }

    #[test]
    fn all_off_resets_grace_but_does_not_reset_the_nightly_claim() {
        let mut state = TimingState::default();
        let night = Some(date(10));
        state.observe(mins(0), night, true, both(), false);
        assert!(state.observe(mins(5), night, true, both(), false).once);
        state.observe(mins(6), night, false, both(), true);
        assert_eq!(
            state.observe(mins(7), night, true, both(), true),
            Due::default()
        );
        assert_eq!(
            state.observe(mins(12), night, true, both(), true),
            Due {
                grace_elapsed: true,
                once: false,
                repeat: false
            }
        );
        assert!(state.observe(mins(22), night, true, both(), true).repeat);
    }

    #[test]
    fn outside_night_and_policy_changes_restart_grace() {
        let mut state = TimingState::default();
        let night = Some(date(10));
        assert_eq!(
            state.observe(mins(0), None, true, both(), false),
            Due::default()
        );
        assert_eq!(
            state.observe(mins(30), night, true, both(), false),
            Due::default()
        );
        let repeat_only = Timing {
            once_per_night: false,
            ..both()
        };
        assert_eq!(
            state.observe(mins(36), night, true, repeat_only, false),
            Due::default()
        );
        assert!(
            state
                .observe(mins(51), night, true, repeat_only, false)
                .repeat
        );
        state.observe(mins(52), None, true, repeat_only, false);
        assert_eq!(
            state.observe(mins(53), Some(date(11)), true, repeat_only, false),
            Due::default()
        );
    }

    #[test]
    fn overlap_changes_nightly_claim_without_restarting_grace() {
        let mut state = TimingState::default();
        state.observe(mins(0), Some(date(10)), true, both(), false);
        state.claim_repeat(mins(15));
        assert_eq!(
            state.observe(mins(16), Some(date(11)), true, both(), false),
            Due {
                grace_elapsed: true,
                once: true,
                repeat: false
            }
        );
    }
}
