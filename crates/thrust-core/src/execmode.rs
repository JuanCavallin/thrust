//! Execution modes: named presets over knobs `thrust run` already has (docs/operations.md).
//! Pure: the runner reads the flag, the settings and the environment, and resolves the preset
//! against them; this module is only the names and the values a mode stands for.
//!
//! - `default`: `auto:8`, the continuation decisions off. It starts as many sessions as ready
//!   tasks, machine memory, CPUs and other runs permit, with a maximum of eight.
//! - `overnight`: one session at a time and the continuation decisions on, so a stopped task
//!   goes on in a fresh session with the last checkpoint's handoff. The merge gate still runs
//!   the full verify.
//! - `thrifty`: one session at a time with continuation off, minimizing raw token spend.
//! - `turbo`: unlimited session count, continuation off. Memory and the other machine guards
//!   still apply.
//!
//! These presets apply only to runs with a selected mode.

use serde::{Deserialize, Serialize};

/// A mode a person picks with `thrust run --mode` or `run.mode` in `.thrust/settings.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExecMode {
    #[serde(alias = "sprint")]
    Default,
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
            ExecMode::Default => Preset {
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
        assert_eq!(ExecMode::parse(" Sprint "), Ok(ExecMode::Default));
        let e = ExecMode::parse("fast").unwrap_err();
        assert!(
            e.contains("`fast`") && e.contains("default, overnight, thrifty or turbo"),
            "{e}"
        );
        assert!(ExecMode::parse("").is_err());
    }

    #[test]
    fn serde_uses_the_lowercase_names() {
        for mode in ExecMode::ALL {
            let json = serde_json::to_string(&mode).unwrap();
            assert_eq!(json, format!("\"{}\"", mode.as_str()));
            assert_eq!(serde_json::from_str::<ExecMode>(&json).unwrap(), mode);
        }
        let m: ExecMode = serde_json::from_str("\"sprint\"").unwrap();
        assert_eq!(m, ExecMode::Default);
        assert_eq!(serde_json::to_string(&m).unwrap(), "\"default\"");
    }

    #[test]
    fn presets_keep_worker_policy_and_continuation_independent() {
        for (mode, workers, continuation) in [
            (ExecMode::Default, PresetWorkers::Auto { max: 8 }, false),
            (ExecMode::Overnight, PresetWorkers::Fixed(1), true),
            (ExecMode::Thrifty, PresetWorkers::Fixed(1), false),
            (ExecMode::Turbo, PresetWorkers::Unlimited, false),
        ] {
            assert_eq!(
                mode.preset(),
                Preset {
                    workers,
                    continuation
                }
            );
        }
    }
}
