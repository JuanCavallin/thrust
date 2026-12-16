//! Estimate priors from this repo's history (spec 2026-12-15 planner, section 4): task
//! claim-to-done minutes from events and `run_sessions` durations, fed to
//! `thrust_core::sim::estimate::calibrate`.
//!
//! Contract stub: filled by task `plan-cli`.

use thrust_core::sim::estimate::Priors;

use super::{Result, Service};

impl Service<'_> {
    /// Priors from the finished tasks of the repo keyed `repo_key`; empty priors without history.
    pub fn calibrate_priors(&self, repo_key: &str) -> Result<Priors> {
        let _ = repo_key;
        Ok(Priors::default())
    }
}
