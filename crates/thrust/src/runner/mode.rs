//! Execution modes for `thrust run` (docs/operations.md): which of a mode's preset values reach
//! the run. A preset only fills a knob nobody set: `--workers` and a `workers` in
//! `.thrust/settings.json` beat it, and so does a `THRUST_CONTINUATION` that is set. With no
//! mode nothing here is read, so `thrust run` is what it was.
//!
//! The settings read is a plain JSON lookup (like `publish.remote`), so `thrust setup --write`
//! keeps a `run` key it does not know. A `workers` left at the value `thrust setup` writes
//! (`auto`) is no choice: setup writes every key, so it cannot be told from an unset one. Pass
//! `--workers auto` to ask for it under a mode.

use std::fmt;
use std::path::Path;

use serde_json::Value;
use thrust_core::execmode::{ExecMode, PresetWorkers};
use thrust_core::setup::Settings;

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

/// What `thrust run` reads from `.thrust/settings.json`, as written.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunSettings {
    /// `run.mode`: a string, or a non-string value's JSON text (so it fails to parse).
    pub mode: Option<String>,
    /// `workers`, only when it differs from the default `thrust setup` writes.
    pub workers: Option<String>,
}

/// [`RunSettings`] from the text of a settings file. A file that is not a JSON object gives
/// nothing, as every other reader of the file takes it.
pub fn parse_settings(text: &str) -> RunSettings {
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        return RunSettings::default();
    };
    let mode = v.pointer("/run/mode").map(|m| match m {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    });
    let workers = v
        .get("workers")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|w| !w.is_empty() && *w != Settings::default().workers)
        .map(str::to_owned);
    RunSettings { mode, workers }
}

/// [`RunSettings`] of the repo whose main worktree is `main`: nothing when the file is missing.
pub fn read_settings(main: &Path) -> RunSettings {
    std::fs::read_to_string(main.join(crate::service::setup::SETTINGS_FILE))
        .map(|t| parse_settings(&t))
        .unwrap_or_default()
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
        let r = resolve(ExecMode::Sprint, &Explicit::default());
        assert_eq!((r.workers, r.continuation), (fixed(2), false));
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
        let r = resolve(ExecMode::Sprint, &e);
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
    fn sprint_is_what_thrust_run_does_without_a_mode() {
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
        let p = ExecMode::Default.preset();
        assert_eq!(
            o.workers,
            match p.workers {
                thrust_core::execmode::PresetWorkers::Fixed(n) => Workers::Fixed(n),
                thrust_core::execmode::PresetWorkers::Auto { max } => Workers::Auto { max },
                thrust_core::execmode::PresetWorkers::Unlimited => Workers::Unlimited,
            }
        );
        // `RunOptions::new` reads the environment; the preset is the unset case.
        if recover::continuation_env().is_none() {
            assert_eq!(o.continuation, p.continuation);
        }
    }

    #[test]
    fn settings_give_the_mode_and_a_workers_that_is_not_the_default() {
        let s = parse_settings(r#"{"workers": "3", "run": {"mode": "overnight"}}"#);
        assert_eq!(s.mode.as_deref(), Some("overnight"));
        assert_eq!(s.workers.as_deref(), Some("3"));
        // What `thrust setup` writes is no choice.
        let s = parse_settings(r#"{"workers": "auto", "rails": {"timeout": "30m"}}"#);
        assert_eq!(s, RunSettings::default());
        // A bad mode value is kept as written, so the caller can refuse it.
        assert_eq!(
            parse_settings(r#"{"run": {"mode": 7}}"#).mode.as_deref(),
            Some("7")
        );
        // Not an object, not JSON, or no `run`: nothing.
        for t in [
            "[]",
            "not json",
            "{}",
            r#"{"run": {}}"#,
            r#"{"workers": 2}"#,
        ] {
            assert_eq!(parse_settings(t), RunSettings::default(), "{t}");
        }
    }
}
