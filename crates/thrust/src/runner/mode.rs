//! Execution modes for `thrust run` (docs/operations.md): which of a mode's preset values reach
//! the run. A preset only fills a knob nobody set: `--workers` and a `workers` in
//! `.thrust/settings.json` beat it, and so does a `THRUST_CONTINUATION` that is set. A run that
//! names no mode, by flag or `run.mode`, uses `default`.
//!
//! A `workers` left at the value `thrust setup` writes (`auto`) is no choice: setup writes every
//! key, so it cannot be told from an unset one. Pass `--workers auto` to ask for it.

use std::fmt;

use thrust_core::execmode::{ExecMode, PresetWorkers};

use super::admit::Workers;

/// Where a resolved value came from, strongest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Flag,
    Settings,
    Env,
    Preset,
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Source::Flag => "flag",
            Source::Settings => ".thrust/settings.json",
            Source::Env => "THRUST_CONTINUATION",
            Source::Preset => "preset",
        })
    }
}

/// The knobs the person set themselves, each with where.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Explicit {
    pub workers: Option<(Workers, Source)>,
    /// `THRUST_CONTINUATION`, when set to anything but blank.
    pub continuation: Option<bool>,
}

/// The values a run under `mode` uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resolved {
    pub mode: ExecMode,
    pub workers: Workers,
    pub workers_from: Source,
    pub continuation: bool,
    pub continuation_from: Source,
}

/// `mode`'s preset under what the person set.
pub fn resolve(mode: ExecMode, e: &Explicit) -> Resolved {
    let p = mode.preset();
    let preset_workers = match p.workers {
        PresetWorkers::Fixed(n) => Workers::Fixed(n),
        PresetWorkers::Auto { max } => Workers::Auto { max },
        PresetWorkers::Unlimited => Workers::Unlimited,
    };
    let (workers, workers_from) = e.workers.unwrap_or((preset_workers, Source::Preset));
    let (continuation, continuation_from) = match e.continuation {
        Some(c) => (c, Source::Env),
        None => (p.continuation, Source::Preset),
    };
    Resolved {
        mode,
        workers,
        workers_from,
        continuation,
        continuation_from,
    }
}

impl fmt::Display for Resolved {
    /// The run log's line: the mode, each knob it decides and who decided it.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "mode {}: workers {} ({}), continuation {} ({})",
            self.mode.as_str(),
            self.workers,
            self.workers_from,
            if self.continuation { "on" } else { "off" },
            self.continuation_from,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::spawn::SessionConfig;
    use crate::runner::{RunOptions, recover};

    fn fixed(n: usize) -> Workers {
        Workers::Fixed(n)
    }

    #[test]
    fn a_preset_fills_what_nobody_set() {
        let r = resolve(ExecMode::Overnight, &Explicit::default());
        assert_eq!((r.workers, r.workers_from), (fixed(1), Source::Preset));
        assert_eq!(
            (r.continuation, r.continuation_from),
            (true, Source::Preset)
        );
        let r = resolve(ExecMode::Default, &Explicit::default());
        assert_eq!(
            (r.workers, r.continuation),
            (Workers::Auto { max: 8 }, false)
        );
    }

    #[test]
    fn what_the_person_set_beats_the_preset_in_either_direction() {
        let e = Explicit {
            workers: Some((Workers::Auto { max: 4 }, Source::Flag)),
            continuation: Some(false),
        };
        let r = resolve(ExecMode::Overnight, &e);
        assert_eq!(
            (r.workers, r.workers_from),
            (Workers::Auto { max: 4 }, Source::Flag)
        );
        assert_eq!((r.continuation, r.continuation_from), (false, Source::Env));
        let e = Explicit {
            workers: Some((fixed(3), Source::Settings)),
            continuation: Some(true),
        };
        let r = resolve(ExecMode::Default, &e);
        assert_eq!((r.workers, r.workers_from), (fixed(3), Source::Settings));
        assert_eq!((r.continuation, r.continuation_from), (true, Source::Env));
    }

    #[test]
    fn the_log_line_names_each_knobs_source() {
        let r = resolve(
            ExecMode::Overnight,
            &Explicit {
                workers: Some((fixed(3), Source::Flag)),
                continuation: None,
            },
        );
        assert_eq!(
            r.to_string(),
            "mode overnight: workers 3 (flag), continuation on (preset)"
        );
    }

    #[test]
    fn run_options_start_from_the_library_defaults() {
        let o = RunOptions::new(
            "b".into(),
            SessionConfig {
                claude: "claude".into(),
                thrust: "thrust".into(),
                db: "board.sqlite".into(),
                turn_cap: None,
                timeout: std::time::Duration::from_secs(1),
                env: Vec::new(),
            },
            ".".into(),
        );
        assert_eq!(o.workers, fixed(2));
        // `RunOptions::new` reads the environment; the preset is the unset case.
        if recover::continuation_env().is_none() {
            assert!(!o.continuation);
        }
    }
}
