//! How often an unattended run does what.

use std::time::Duration;

/// The intervals of an unattended run. Tests shorten them.
#[derive(Debug, Clone)]
pub struct Pace {
    /// How often the board is looked at.
    pub look: Duration,
    /// Between two plans while there is other work; doubled each time the same needs come back.
    pub plan_gap: Duration,
    /// Between two goal reviews while there is other work.
    pub review_gap: Duration,
    /// The longest either doubles to.
    pub max_gap: Duration,
    /// The waits after a failed call, then `retry_last` for as long as the run has a time limit.
    pub retry: Vec<Duration>,
    pub retry_last: Duration,
    /// Workers busy this long without a landing: the planner looks at it.
    pub no_merge: Duration,
    /// Before the time limit no new task starts; at most a quarter of the limit.
    pub wind_down: Duration,
    /// Merges kept out this long by changes in the target's checkout end the run: they are a
    /// person's, and nothing can land while they are there.
    pub blocked: Duration,
}

impl Default for Pace {
    fn default() -> Pace {
        let min = |n: u64| Duration::from_secs(n * 60);
        Pace {
            look: Duration::from_secs(1),
            plan_gap: min(2),
            review_gap: min(10),
            max_gap: min(60),
            retry: vec![min(1), min(5), min(15)],
            retry_last: min(30),
            no_merge: min(90),
            wind_down: min(30),
            blocked: min(10),
        }
    }
}

impl Pace {
    /// `gap` doubled `times` times.
    pub(super) fn doubled(&self, gap: Duration, times: u32) -> Duration {
        gap.saturating_mul(1 << times.min(16)).min(self.max_gap)
    }
}
