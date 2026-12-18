//! Execution modes: named presets over knobs `thrust run` already has (docs/operations.md).
//! Pure: the runner reads the flag, the settings and the environment, and resolves the preset
//! against them; this module is only the names and the values a mode stands for.
//!
//! - `sprint`: today's defaults, named. Two sessions at once, the continuation decisions off.
//!   Per-task checks (the stop check) and the full board verify at merge are always on, so a
//!   mode has nothing to set for them.
//! - `overnight`: one session at a time and the continuation decisions on, so a stopped task
//!   goes on in a fresh session with the last checkpoint's handoff. The merge gate still runs
//!   the full verify.
//!
//! No mode is not a third mode: without one nothing here is read.

use serde::{Deserialize, Serialize};

/// A mode a person picks with `thrust run --mode` or `run.mode` in `.thrust/settings.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExecMode {
    Sprint,
    Overnight,
}

/// The values of the knobs a mode fills in when the person set none of their own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preset {
    /// A fixed `thrust run --workers N`.
    pub workers: usize,
    /// The continuation decisions (`THRUST_CONTINUATION=1`, docs/continuation.md).
    pub continuation: bool,
}

impl ExecMode {
    /// Every mode, in the order the help names them.
    pub const ALL: [ExecMode; 2] = [ExecMode::Sprint, ExecMode::Overnight];

    pub fn as_str(self) -> &'static str {
        match self {
            ExecMode::Sprint => "sprint",
            ExecMode::Overnight => "overnight",
        }
    }

    /// `sprint` or `overnight` (case and surrounding space ignored).
    pub fn parse(s: &str) -> Result<ExecMode, String> {
        let t = s.trim().to_ascii_lowercase();
        ExecMode::ALL
            .into_iter()
            .find(|m| m.as_str() == t)
            .ok_or_else(|| format!("unknown mode `{}`: use sprint or overnight", s.trim()))
    }

    pub fn preset(self) -> Preset {
        match self {
            ExecMode::Sprint => Preset {
                workers: 2,
                continuation: false,
            },
            ExecMode::Overnight => Preset {
                workers: 1,
                continuation: true,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip_and_ignore_case_and_space() {
        for m in ExecMode::ALL {
            assert_eq!(ExecMode::parse(m.as_str()), Ok(m));
        }
        assert_eq!(ExecMode::parse(" Overnight "), Ok(ExecMode::Overnight));
        let e = ExecMode::parse("fast").unwrap_err();
        assert!(
            e.contains("`fast`") && e.contains("sprint or overnight"),
            "{e}"
        );
        assert!(ExecMode::parse("").is_err());
    }

    #[test]
    fn serde_uses_the_lowercase_names() {
        assert_eq!(
            serde_json::to_string(&ExecMode::Overnight).unwrap(),
            "\"overnight\""
        );
        let m: ExecMode = serde_json::from_str("\"sprint\"").unwrap();
        assert_eq!(m, ExecMode::Sprint);
    }

    #[test]
    fn overnight_is_one_session_with_continuation() {
        let p = ExecMode::Overnight.preset();
        assert_eq!((p.workers, p.continuation), (1, true));
    }
}
