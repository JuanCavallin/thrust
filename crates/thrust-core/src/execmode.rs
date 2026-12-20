//! Execution modes: named presets over knobs `thrust run` already has (docs/operations.md).
//! Pure: the runner reads the flag, the settings and the environment, and resolves the preset
//! against them; this module is only the names and the values a mode stands for.
//!
//! - `default`: `auto:8`, the continuation decisions off. It starts as many sessions as ready
//!   tasks and machine memory permit, with a maximum of eight.
//! - `overnight`: one session at a time and the continuation decisions on, so a stopped task
//!   goes on in a fresh session with the last checkpoint's handoff. The merge gate still runs
//!   the full verify.
//!
//! - `thrifty`: one session at a time with continuation off, minimizing raw token spend.
//! - `turbo`: unlimited session count, continuation off. Memory and the other machine guards
//!   still apply.
//!
//! No mode is not a third mode: without one nothing here is read.

use serde::{Deserialize, Serialize};

/// A mode a person picks with `thrust run --mode` or `run.mode` in `.thrust/settings.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExecMode {
    Default,
    /// Backward-compatible name for `default`.
    Sprint,
    Overnight,
    Thrifty,
    Turbo,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresetWorkers {
    Fixed(usize),
    Auto { max: usize },
    Unlimited,
}

/// The values of the knobs a mode fills in when the person set none of their own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preset {
    pub workers: PresetWorkers,
    /// The continuation decisions (`THRUST_CONTINUATION=1`, docs/continuation.md).
    pub continuation: bool,
}

impl ExecMode {
    /// Every mode, in the order the help names them.
    pub const ALL: [ExecMode; 4] = [
        ExecMode::Default,
        ExecMode::Overnight,
        ExecMode::Thrifty,
        ExecMode::Turbo,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ExecMode::Default => "default",
            ExecMode::Sprint => "sprint",
            ExecMode::Overnight => "overnight",
            ExecMode::Thrifty => "thrifty",
            ExecMode::Turbo => "turbo",
        }
    }

    /// `default`, `overnight`, `thrifty` or `turbo` (case and surrounding space ignored).
    pub fn parse(s: &str) -> Result<ExecMode, String> {
        let t = s.trim().to_ascii_lowercase();
        if t == "sprint" {
            return Ok(ExecMode::Default);
        }
        ExecMode::ALL
            .into_iter()
            .find(|m| m.as_str() == t)
            .ok_or_else(|| {
                format!(
                    "unknown mode `{}`: use default, overnight, thrifty or turbo",
                    s.trim()
                )
            })
    }

    pub fn preset(self) -> Preset {
        match self {
            ExecMode::Default | ExecMode::Sprint => Preset {
                workers: PresetWorkers::Auto { max: 8 },
                continuation: false,
            },
            ExecMode::Overnight => Preset {
                workers: PresetWorkers::Fixed(1),
                continuation: true,
            },
            ExecMode::Thrifty => Preset {
                workers: PresetWorkers::Fixed(1),
                continuation: false,
            },
            ExecMode::Turbo => Preset {
                workers: PresetWorkers::Unlimited,
                continuation: false,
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
        assert_eq!(ExecMode::parse("sprint"), Ok(ExecMode::Default));
        let e = ExecMode::parse("fast").unwrap_err();
        assert!(
            e.contains("`fast`") && e.contains("default, overnight, thrifty or turbo"),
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
        assert_eq!((p.workers, p.continuation), (PresetWorkers::Fixed(1), true));
    }

    #[test]
    fn thrifty_is_one_session_without_continuation() {
        let p = ExecMode::Thrifty.preset();
        assert_eq!(
            (p.workers, p.continuation),
            (PresetWorkers::Fixed(1), false)
        );
    }
}
