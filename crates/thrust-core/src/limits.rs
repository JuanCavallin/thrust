//! What the loop may spend: the limits a person sets with `thrust loop allow`, what counts
//! against them, and whether the next action fits. Pure.

use serde::{Deserialize, Serialize};

/// The limits of one repository. Every one must be set before `full` starts; none has a
/// default.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    pub tokens_per_day: Option<u64>,
    pub gpu_hours_per_week: Option<f64>,
    pub study_jobs: Option<u32>,
    pub boards_per_day: Option<u32>,
    pub max_failures: Option<u32>,
}

impl Limits {
    /// The limits that are not set (or not usable), by the flag that sets them.
    pub fn missing(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.tokens_per_day.is_none() {
            out.push("tokens-per-day");
        }
        if !self
            .gpu_hours_per_week
            .is_some_and(|h| h.is_finite() && h >= 0.0)
        {
            out.push("gpu-hours-per-week");
        }
        if self.study_jobs.is_none() {
            out.push("study-jobs");
        }
        if self.boards_per_day.is_none() {
            out.push("boards-per-day");
        }
        if self.max_failures.is_none_or(|n| n == 0) {
            out.push("max-failures");
        }
        out
    }
}

/// Tokens of one session or evaluation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tokens {
    /// Input that was not read from the cache.
    pub input: u64,
    pub cache_write: u64,
    pub cache_read: u64,
    pub output: u64,
}

impl Tokens {
    /// What counts against the daily limit: cache reads at one tenth, the rest in full.
    pub fn counted(&self) -> u64 {
        self.input
            .saturating_add(self.cache_write)
            .saturating_add(self.output)
            .saturating_add(self.cache_read.div_ceil(10))
    }
}

/// Spent and reserved so far.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Spend {
    /// Counted tokens today.
    pub tokens: u64,
    /// Forecast tokens of loop boards not finished yet, less what they already used.
    pub tokens_reserved: u64,
    /// GPU-hours of runs collected in the last 7 days.
    pub gpu_hours: f64,
    /// Worst case of runs not collected yet.
    pub gpu_hours_reserved: f64,
    /// Study runs launched and not finished.
    pub jobs: u32,
    pub boards: u32,
    /// Loop actions that failed in a row.
    pub failures: u32,
}

/// Whether an action fits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Room {
    Fits,
    /// Not now: a daily or weekly limit is reached, or a job slot is taken.
    Wait(String),
    /// Not until a person changes something.
    Stop(String),
}

impl Room {
    pub fn fits(&self) -> bool {
        *self == Room::Fits
    }
}

/// The gate every action passes first: all limits set, and the failure limit not reached.
pub fn may_act(l: &Limits, s: &Spend) -> Room {
    let missing = l.missing();
    if !missing.is_empty() {
        return Room::Stop(format!("limits not set: {}", missing.join(", ")));
    }
    let max = l.max_failures.unwrap_or(0);
    if s.failures >= max {
        return Room::Stop(format!("{} failures in a row (limit {max})", s.failures));
    }
    Room::Fits
}

/// Room for `forecast` more tokens.
pub fn tokens_room(l: &Limits, s: &Spend, forecast: u64) -> Room {
    let max = l.tokens_per_day.unwrap_or(0);
    if forecast > max {
        return Room::Stop(format!(
            "it needs {forecast} tokens and the daily limit is {max}"
        ));
    }
    let used = s.tokens.saturating_add(s.tokens_reserved);
    if used.saturating_add(forecast) > max {
        return Room::Wait(format!("{used} of {max} tokens used or reserved today"));
    }
    Room::Fits
}

/// Room for one more loop board of `forecast` tokens.
pub fn board_room(l: &Limits, s: &Spend, forecast: u64) -> Room {
    match may_act(l, s) {
        Room::Fits => {}
        no => return no,
    }
    let max = l.boards_per_day.unwrap_or(0);
    if s.boards >= max {
        return Room::Wait(format!("{} of {max} boards today", s.boards));
    }
    tokens_room(l, s, forecast)
}

/// Room for one more study run that may take `gpu_hours`.
pub fn job_room(l: &Limits, s: &Spend, gpu_hours: f64) -> Room {
    match may_act(l, s) {
        Room::Fits => {}
        no => return no,
    }
    if !(gpu_hours.is_finite() && gpu_hours >= 0.0) {
        return Room::Stop("the study's budget is not a number of GPU-hours".into());
    }
    let max = l.gpu_hours_per_week.unwrap_or(0.0);
    if gpu_hours > max {
        return Room::Stop(format!(
            "a run may take {gpu_hours} GPU-hours and the weekly limit is {max}"
        ));
    }
    let jobs = l.study_jobs.unwrap_or(0);
    if s.jobs >= jobs {
        return Room::Wait(format!("{} of {jobs} study jobs running", s.jobs));
    }
    let used = s.gpu_hours + s.gpu_hours_reserved;
    if used + gpu_hours > max {
        return Room::Wait(format!(
            "{used:.1} of {max} GPU-hours used or reserved this week"
        ));
    }
    Room::Fits
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> Limits {
        Limits {
            tokens_per_day: Some(1_000),
            gpu_hours_per_week: Some(48.0),
            study_jobs: Some(1),
            boards_per_day: Some(2),
            max_failures: Some(3),
        }
    }

    #[test]
    fn nothing_starts_until_every_limit_is_set() {
        assert_eq!(Limits::default().missing().len(), 5);
        let half = Limits {
            max_failures: None,
            ..limits()
        };
        assert!(matches!(
            board_room(&half, &Spend::default(), 1),
            Room::Stop(_)
        ));
        assert!(matches!(
            job_room(&half, &Spend::default(), 1.0),
            Room::Stop(_)
        ));
        assert!(limits().missing().is_empty());
    }

    #[test]
    fn a_limit_waits_and_the_failure_limit_stops() {
        let l = limits();
        let s = Spend::default();
        assert!(board_room(&l, &s, 1_000).fits());
        assert!(matches!(board_room(&l, &s, 1_001), Room::Stop(_)));
        let used = Spend {
            tokens: 600,
            tokens_reserved: 300,
            ..s.clone()
        };
        assert!(board_room(&l, &used, 100).fits());
        assert!(matches!(board_room(&l, &used, 101), Room::Wait(_)));
        let boards = Spend {
            boards: 2,
            ..s.clone()
        };
        assert!(matches!(board_room(&l, &boards, 1), Room::Wait(_)));
        let failed = Spend {
            failures: 3,
            ..s.clone()
        };
        assert!(matches!(board_room(&l, &failed, 1), Room::Stop(_)));
        assert!(matches!(job_room(&l, &failed, 1.0), Room::Stop(_)));
    }

    #[test]
    fn a_job_reserves_its_worst_case() {
        let l = limits();
        let s = Spend {
            gpu_hours: 20.0,
            gpu_hours_reserved: 10.0,
            ..Spend::default()
        };
        assert!(job_room(&l, &s, 18.0).fits());
        assert!(matches!(job_room(&l, &s, 18.5), Room::Wait(_)));
        assert!(matches!(job_room(&l, &s, 49.0), Room::Stop(_)));
        assert!(matches!(job_room(&l, &s, f64::NAN), Room::Stop(_)));
        let busy = Spend {
            jobs: 1,
            ..Spend::default()
        };
        assert!(matches!(job_room(&l, &busy, 1.0), Room::Wait(_)));
    }

    #[test]
    fn cache_reads_count_a_tenth() {
        let t = Tokens {
            input: 10,
            cache_write: 20,
            cache_read: 101,
            output: 5,
        };
        assert_eq!(t.counted(), 46);
    }
}
