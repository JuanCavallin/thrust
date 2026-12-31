//! `.thrust/settings.json` as the person wrote it (docs/setup.md): which keys are set, and to
//! what. `thrust_core::setup::Settings` fills every missing key with a default, so it cannot say
//! whether a value was chosen; this reader can.
//!
//! One order holds for every setting: command flag, environment variable, the value saved on the
//! board, this file, the built-in default. Board values ([`BoardDefaults`]) are copied onto a
//! board when it is created, so a later edit never changes a board that exists. Run values are
//! read when `thrust run` starts.
//!
//! A missing file, a missing key and `null` all mean "not set". A file that is not a JSON object,
//! or a value the key does not take, is an error naming the key: passing over a mistyped
//! `approval: manual` would land work nobody approved.

use std::path::Path;
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use thrust_core::execmode::ExecMode;
use thrust_core::reeval::autonomy::Autonomy;
use thrust_core::treecaps::TreeLimits;
use thrust_store::{Conn, Tx, rusqlite};

use super::BoardMode;
use super::merge::runner::{FIX_GENERATIONS, MAX_FIX_LIMIT};
use super::setup::SETTINGS_FILE;
use crate::runner::adaptive::Mode as Trial;
use crate::runner::admit::Workers;

type Read<T> = std::result::Result<Option<T>, String>;

/// `experiments.<name>`: the features that are off until measured, and the states each takes.
pub const VERIFIER: Experiment = Experiment {
    key: "verifier",
    states: &[Trial::Off, Trial::Shadow],
};
pub const JUDGE: Experiment = Experiment {
    key: "judge",
    states: &[Trial::Off, Trial::Shadow],
};
pub const ADAPTIVE_ROUTE: Experiment = Experiment {
    key: "adaptiveRoute",
    states: &[Trial::Off, Trial::Shadow, Trial::On],
};
pub const SUBAGENT_HINT: Experiment = Experiment {
    key: "subagentHint",
    states: &[Trial::Off, Trial::On],
};

#[derive(Debug, Clone, Copy)]
pub struct Experiment {
    pub key: &'static str,
    states: &'static [Trial],
}

/// The settings a new board takes from the file; `None` keeps the built-in default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BoardDefaults {
    /// `auto` or `manual`, for a worktree board.
    pub approval: Option<&'static str>,
    pub fix_limit: Option<u32>,
    pub autonomy: Option<Autonomy>,
    pub tree_limits: Option<TreeLimits>,
}

/// The settings file under `root` as text, without the byte order mark a Windows editor may save
/// and JSON does not allow. `None` when it is missing or unreadable.
pub fn read_text(root: &Path) -> Option<String> {
    let text = std::fs::read_to_string(root.join(SETTINGS_FILE)).ok()?;
    Some(strip_bom(&text).to_owned())
}

fn strip_bom(text: &str) -> &str {
    text.trim_start_matches('\u{feff}')
}

/// The text of a settings file, parsed. `Value::Null` when there is no file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RepoSettings(Value);

impl RepoSettings {
    /// The settings of the repo `cwd` is in; empty outside a repository. Inside one, a main
    /// worktree git cannot name is an error, never "no settings".
    pub fn of_repo(cwd: &Path) -> std::result::Result<RepoSettings, String> {
        let git = thrust_git::Git::new(cwd);
        if git.common_dir().is_err() {
            return Ok(RepoSettings::default());
        }
        let main = super::merge::main_worktree(&git)
            .map_err(|e| format!("cannot find {SETTINGS_FILE}: {}", e.message))?;
        RepoSettings::read(&main)
    }

    /// The settings of the repo whose main worktree is `main`; empty when there is no file.
    pub fn read(main: &Path) -> std::result::Result<RepoSettings, String> {
        match std::fs::read_to_string(main.join(SETTINGS_FILE)) {
            Ok(t) => RepoSettings::parse(&t),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(RepoSettings::default()),
            Err(e) => Err(format!("cannot read {SETTINGS_FILE}: {e}")),
        }
    }

    pub fn parse(text: &str) -> std::result::Result<RepoSettings, String> {
        let v: Value = serde_json::from_str(strip_bom(text))
            .map_err(|e| format!("{SETTINGS_FILE} is not valid JSON: {e}"))?;
        if !v.is_object() {
            return Err(format!("{SETTINGS_FILE} must hold a JSON object"));
        }
        Ok(RepoSettings(v))
    }

    /// The value at a dotted key; an object on the way that is something else is an error.
    fn get(&self, key: &str) -> std::result::Result<Option<&Value>, String> {
        let mut at = &self.0;
        let mut path = String::new();
        for part in key.split('.') {
            match at {
                Value::Null => return Ok(None),
                Value::Object(m) => match m.get(part) {
                    Some(v) => at = v,
                    None => return Ok(None),
                },
                _ => return Err(format!("{SETTINGS_FILE} {path}: must be an object")),
            }
            if !path.is_empty() {
                path.push('.');
            }
            path.push_str(part);
        }
        Ok(Some(at).filter(|v| !v.is_null()))
    }

    /// The value at `key` as `read` takes it; `takes` says what the key accepts.
    fn value<T>(&self, key: &str, takes: &str, read: impl FnOnce(&Value) -> Option<T>) -> Read<T> {
        match self.get(key)? {
            None => Ok(None),
            Some(v) => read(v)
                .map(Some)
                .ok_or_else(|| format!("{SETTINGS_FILE} {key}: takes {takes}, not {}", shown(v))),
        }
    }

    fn count(&self, key: &str) -> Read<u32> {
        self.value(key, "a whole number from 0", |v| {
            v.as_u64().and_then(|n| u32::try_from(n).ok())
        })
    }

    pub fn mode(&self) -> Read<BoardMode> {
        self.value("mode", "shared or worktree", |v| {
            v.as_str().and_then(BoardMode::parse)
        })
    }

    pub fn approval(&self) -> Read<&'static str> {
        self.value("approval", "auto or manual", |v| match v.as_str()? {
            "auto" => Some("auto"),
            "manual" => Some("manual"),
            _ => None,
        })
    }

    /// `manual` or `bounded`. `full` is refused: a file every session can edit must not be able
    /// to grant it.
    pub fn autonomy(&self) -> Read<Autonomy> {
        if self.get("autonomy")?.and_then(Value::as_str) == Some("full") {
            return Err(format!(
                "{SETTINGS_FILE} autonomy: full cannot be set in this file; use manual or bounded"
            ));
        }
        if self.get("autonomy")?.and_then(Value::as_str) == Some("unattended") {
            return Err(format!(
                "{SETTINGS_FILE} autonomy: unattended is an option of thrust run, not a setting"
            ));
        }
        self.value("autonomy", "manual or bounded", |v| match v.as_str()? {
            "manual" => Some(Autonomy::Manual),
            "bounded" => Some(Autonomy::Bounded),
            _ => None,
        })
    }

    /// Whether sessions of this repository are recorded for the loop (`service::sessionlog`).
    pub fn learn(&self) -> Read<bool> {
        self.value("learn", "on or off", |v| match v.as_str()? {
            "on" => Some(true),
            "off" => Some(false),
            _ => None,
        })
    }

    /// Paths of this repository the loop may not change unseen, besides the built-in ones.
    pub fn loop_protected(&self) -> Read<Vec<String>> {
        self.value("loop.protected", "a list of paths", |v| {
            v.as_array()?
                .iter()
                .map(|p| p.as_str().map(str::to_owned))
                .collect()
        })
    }

    /// The file with the repository's TODO items (`thrust_core::todo`).
    pub fn loop_todo(&self) -> Read<String> {
        self.value("loop.todo", "a path in the repository", |v| {
            thrust_core::scope::to_repo_path(v.as_str()?)
                .ok()
                .map(|p| p.as_str().to_owned())
        })
    }

    pub fn fix_limit(&self) -> Read<u32> {
        let key = "rails.fixLimit";
        match self.count(key)? {
            Some(n) if n > MAX_FIX_LIMIT => Err(format!(
                "{SETTINGS_FILE} {key}: takes 0 to {MAX_FIX_LIMIT}, not {n}"
            )),
            n => Ok(n),
        }
    }

    /// The nesting limits when the file sets any of them, the others at their defaults.
    pub fn tree_limits(&self) -> Read<TreeLimits> {
        let depth = self.count("rails.maxDepth")?;
        let children = self.count("rails.maxChildren")?;
        let descendants = self.count("rails.maxDescendants")?;
        if depth.or(children).or(descendants).is_none() {
            return Ok(None);
        }
        let d = TreeLimits::default();
        Ok(Some(TreeLimits {
            max_depth: depth.unwrap_or(d.max_depth),
            max_children: children.unwrap_or(d.max_children),
            max_descendants: descendants.unwrap_or(d.max_descendants),
        }))
    }

    /// `workers` when it is a choice: `auto`, which `thrust setup --write` always writes, is not.
    pub fn workers(&self) -> Read<Workers> {
        let read = self.value("workers", "a number, auto, auto:N or unlimited", |v| {
            let w = match v {
                Value::String(s) => s.trim().to_owned(),
                other => other.as_u64()?.to_string(),
            };
            if w.is_empty() || w == "auto" {
                return Some(None);
            }
            Workers::parse(&w).ok().map(Some)
        })?;
        Ok(read.flatten())
    }

    pub fn run_mode(&self) -> Read<ExecMode> {
        let takes = "default, overnight, thrifty or turbo";
        self.value("run.mode", takes, |v| {
            v.as_str().and_then(|m| ExecMode::parse(m).ok())
        })
    }

    pub fn turn_cap(&self) -> Read<u32> {
        self.value("rails.turnCap", "a positive number", |v| {
            v.as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| *n > 0)
        })
    }

    pub fn timeout(&self) -> Read<Duration> {
        self.value("rails.timeout", "a duration like 30m", |v| {
            v.as_str().and_then(crate::runner::parse_timeout)
        })
    }

    pub fn experiment(&self, x: Experiment) -> Read<Trial> {
        let takes: Vec<&str> = x.states.iter().map(|s| s.as_str()).collect();
        self.value(&format!("experiments.{}", x.key), &takes.join(", "), |v| {
            v.as_str()
                .and_then(Trial::parse)
                .filter(|t| x.states.contains(t))
        })
    }

    /// Refuses an `experiments` value its key does not take, for the ones no `thrust run` flag
    /// replaces: they are read deep in the run, where a bad value could only mean off. One whose
    /// environment variable `env` finds set is not looked at.
    pub fn check_other_experiments(
        &self,
        env: impl Fn(&str) -> Option<String>,
    ) -> std::result::Result<(), String> {
        [
            (VERIFIER, super::verifier::VERIFIER_ENV),
            (JUDGE, super::judge::JUDGE_ENV),
            (SUBAGENT_HINT, crate::runner::spawn::SUB_SCOPE_HINT_ENV),
        ]
        .into_iter()
        .filter(|(_, var)| env(var).is_none_or(|v| v.trim().is_empty()))
        .try_for_each(|(x, _)| self.experiment(x).map(drop))
    }

    /// What a new board copies. `approval` is read only when the board takes it from here.
    pub fn board_defaults(&self, approval: bool) -> std::result::Result<BoardDefaults, String> {
        Ok(BoardDefaults {
            approval: if approval { self.approval()? } else { None },
            fix_limit: self.fix_limit()?,
            autonomy: self.autonomy()?,
            tree_limits: self.tree_limits()?,
        })
    }

    /// Each setting a new board or run would use when no flag is given, and where it comes from,
    /// with what is wrong in the file. `env` reads an environment variable.
    pub fn effective(&self, env: impl Fn(&str) -> Option<String>) -> (Vec<Effective>, Vec<String>) {
        let mut e = Listing {
            env: &env,
            rows: Vec::new(),
            problems: Vec::new(),
        };
        e.row(
            "mode",
            self.mode().map(|v| v.map(|m| m.as_str().to_owned())),
            "shared",
        );
        e.row(
            "approval",
            self.approval().map(|v| v.map(str::to_owned)),
            "auto",
        );
        e.row(
            "autonomy",
            self.autonomy()
                .map(|v| v.map(|a| autonomy_name(a).to_owned())),
            autonomy_name(Autonomy::default()),
        );
        e.row(
            "rails.fixLimit",
            text(self.fix_limit()),
            &FIX_GENERATIONS.to_string(),
        );
        let d = TreeLimits::default();
        e.row(
            "rails.maxDepth",
            text(self.count("rails.maxDepth")),
            &d.max_depth.to_string(),
        );
        e.row(
            "rails.maxChildren",
            text(self.count("rails.maxChildren")),
            &d.max_children.to_string(),
        );
        e.row(
            "rails.maxDescendants",
            text(self.count("rails.maxDescendants")),
            &d.max_descendants.to_string(),
        );
        e.row(
            "learn",
            self.learn()
                .map(|v| v.map(|on| if on { "on" } else { "off" }.to_owned())),
            "on",
        );
        e.row(
            "loop.protected",
            self.loop_protected().map(|v| v.map(|p| p.join(", "))),
            "built-in paths only",
        );
        e.row("loop.todo", self.loop_todo(), thrust_core::todo::TODO_FILE);
        let run_mode = self.run_mode();
        let preset = run_mode
            .as_ref()
            .ok()
            .copied()
            .flatten()
            .unwrap_or(ExecMode::Default);
        e.row(
            "run.mode",
            run_mode.map(|v| v.map(|m| m.as_str().to_owned())),
            ExecMode::Default.as_str(),
        );
        let r = crate::runner::mode::resolve(preset, &Default::default());
        let from = format!("run mode {}", preset.as_str());
        e.row_from(
            "workers",
            text(self.workers()),
            &r.workers.to_string(),
            &from,
        );
        let on_off = |on: bool| if on { "on" } else { "off" };
        let continuation = crate::runner::recover::CONTINUATION_ENV;
        match e.set_env(continuation) {
            Some(v) => e.push("continuation", on_off(v == "1"), continuation),
            None => e.push("continuation", on_off(r.continuation), &from),
        }
        e.row("rails.turnCap", text(self.turn_cap()), "none");
        let timeout = self.timeout().map(|v| {
            // As written: a `Duration` would print 30m as 1800s.
            v.and_then(|_| self.get("rails.timeout").ok().flatten())
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
        e.row("rails.timeout", timeout, "30m");
        let old_verifier = self
            .get("verifier.mode")
            .ok()
            .flatten()
            .and_then(Value::as_str)
            .filter(|m| m.trim() == "shadow")
            .is_some();
        e.experiment(
            self,
            VERIFIER,
            super::verifier::VERIFIER_ENV,
            "shadow",
            old_verifier,
        );
        e.experiment(self, JUDGE, super::judge::JUDGE_ENV, "shadow", false);
        e.row(
            "experiments.adaptiveRoute",
            self.experiment(ADAPTIVE_ROUTE)
                .map(|v| v.map(|t| t.as_str().to_owned())),
            "off",
        );
        e.experiment(
            self,
            SUBAGENT_HINT,
            crate::runner::spawn::SUB_SCOPE_HINT_ENV,
            "1",
            false,
        );
        (e.rows, e.problems)
    }
}

/// Whether an experiment with an environment variable is on: the variable when it is not blank
/// (only `on_value` turns it on), else `file`, which is read only then. A file that cannot be
/// read leaves the experiment off.
pub fn experiment_on(
    env: Option<String>,
    on_value: &str,
    x: Experiment,
    file: impl FnOnce() -> Option<RepoSettings>,
) -> bool {
    match env.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) => v == on_value,
        None => file()
            .and_then(|s| s.experiment(x).ok().flatten())
            .is_some_and(|t| t != Trial::Off),
    }
}

/// One row of `thrust doctor`'s settings list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Effective {
    pub name: String,
    pub value: String,
    /// An environment variable, the settings file, the run mode, the board or `default`.
    pub source: String,
}

struct Listing<'a, E: Fn(&str) -> Option<String>> {
    env: &'a E,
    rows: Vec<Effective>,
    problems: Vec<String>,
}

impl<E: Fn(&str) -> Option<String>> Listing<'_, E> {
    fn push(&mut self, name: &str, value: &str, source: &str) {
        self.rows.push(Effective {
            name: name.to_owned(),
            value: value.to_owned(),
            source: source.to_owned(),
        });
    }

    fn row(&mut self, name: &str, set: Read<String>, default: &str) {
        self.row_from(name, set, default, "default");
    }

    fn row_from(&mut self, name: &str, set: Read<String>, default: &str, from: &str) {
        match set {
            Ok(Some(v)) => self.push(name, &v, SETTINGS_FILE),
            Ok(None) => self.push(name, default, from),
            Err(e) => {
                self.problems.push(e);
                self.push(name, "invalid", SETTINGS_FILE);
            }
        }
    }

    fn set_env(&self, name: &str) -> Option<String> {
        (self.env)(name)
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    }

    /// `old`: the feature's earlier settings key turns it on.
    fn experiment(&mut self, s: &RepoSettings, x: Experiment, env: &str, on: &str, old: bool) {
        let name = format!("experiments.{}", x.key);
        let on_name = x.states[x.states.len() - 1].as_str();
        let set = s.experiment(x).map(|v| v.map(|t| t.as_str().to_owned()));
        match self.set_env(env) {
            Some(v) => {
                if let Err(e) = set {
                    self.problems.push(e);
                }
                self.push(&name, if v == on { on_name } else { "off" }, env);
            }
            None if old && matches!(set, Ok(None)) => self.push(&name, on_name, SETTINGS_FILE),
            None => self.row(&name, set, "off"),
        }
    }
}

fn text<T: std::fmt::Display>(v: Read<T>) -> Read<String> {
    v.map(|v| v.map(|v| v.to_string()))
}

pub fn autonomy_name(a: Autonomy) -> &'static str {
    match a {
        Autonomy::Manual => "manual",
        Autonomy::Bounded => "bounded",
        Autonomy::Full => "full",
    }
}

/// A value as an error shows it: one short line.
fn shown(v: &Value) -> String {
    crate::cli::output::clean(&v.to_string(), 80)
}

// ---- values saved on a board ------------------------------------------------------------------

fn tree_key(board: &str) -> String {
    format!("tree.limits:{board}")
}

pub(crate) fn meta(c: &Conn, key: &str) -> rusqlite::Result<Option<String>> {
    use rusqlite::OptionalExtension;
    c.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .optional()
}

pub(crate) fn set_meta(tx: &Tx, key: &str, value: &str) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES(?1, ?2)",
        [key, value],
    )?;
    Ok(())
}

/// The nesting limits saved on `board`, else the defaults.
pub fn tree_limits(c: &Conn, board: &str) -> rusqlite::Result<TreeLimits> {
    Ok(meta(c, &tree_key(board))?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default())
}

/// Saves what `d` sets on a new board. The approval is a column of the board row itself.
pub(super) fn save_defaults(tx: &Tx, board: &str, d: &BoardDefaults) -> rusqlite::Result<()> {
    if let Some(n) = d.fix_limit {
        set_meta(tx, &format!("ui.fix_limit:{board}"), &n.to_string())?;
    }
    if let Some(a) = d.autonomy {
        super::reeval::regulate::set_autonomy(tx, board, a)?;
    }
    if let Some(l) = d.tree_limits {
        let json = serde_json::to_string(&l).expect("limits serialize");
        set_meta(tx, &tree_key(board), &json)?;
    }
    Ok(())
}

/// Copies the saved values of `parent` to its new child board, so a tree runs under one policy.
pub(super) fn copy_defaults(tx: &Tx, parent: &str, child: &str) -> rusqlite::Result<()> {
    for key in ["ui.fix_limit:", "reeval.autonomy:", "tree.limits:"] {
        if let Some(v) = meta(tx, &format!("{key}{parent}"))? {
            set_meta(tx, &format!("{key}{child}"), &v)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(t: &str) -> RepoSettings {
        RepoSettings::parse(t).unwrap()
    }

    #[test]
    fn nothing_written_sets_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let missing = RepoSettings::read(dir.path()).unwrap();
        for s in [
            missing,
            parse("{}"),
            parse(r#"{"mode": null, "workers": "auto", "rails": null, "experiments": {}}"#),
        ] {
            assert_eq!(s.mode(), Ok(None));
            assert_eq!(s.workers(), Ok(None));
            assert_eq!(s.run_mode(), Ok(None));
            assert_eq!(s.turn_cap(), Ok(None));
            assert_eq!(s.timeout(), Ok(None));
            assert_eq!(s.board_defaults(true), Ok(BoardDefaults::default()));
            assert_eq!(s.experiment(JUDGE), Ok(None));
        }
    }

    #[test]
    fn written_values_are_read_past_a_byte_order_mark() {
        let s = parse(
            "\u{feff}{\"mode\": \"worktree\", \"approval\": \"manual\", \"workers\": 3,
              \"autonomy\": \"bounded\", \"run\": {\"mode\": \"overnight\"},
              \"rails\": {\"turnCap\": 40, \"timeout\": \"1h\", \"fixLimit\": 0, \"maxDepth\": 1},
              \"experiments\": {\"adaptiveRoute\": \"shadow\"}}",
        );
        assert_eq!(s.mode(), Ok(Some(BoardMode::Worktree)));
        assert_eq!(s.workers(), Ok(Some(Workers::Fixed(3))));
        assert_eq!(s.run_mode(), Ok(Some(ExecMode::Overnight)));
        assert_eq!(s.turn_cap(), Ok(Some(40)));
        assert_eq!(s.timeout(), Ok(Some(Duration::from_secs(3600))));
        assert_eq!(s.experiment(ADAPTIVE_ROUTE), Ok(Some(Trial::Shadow)));
        assert_eq!(
            s.board_defaults(true),
            Ok(BoardDefaults {
                approval: Some("manual"),
                fix_limit: Some(0),
                autonomy: Some(Autonomy::Bounded),
                tree_limits: Some(TreeLimits {
                    max_depth: 1,
                    ..TreeLimits::default()
                }),
            })
        );
    }

    #[test]
    fn a_wrong_value_is_an_error_naming_its_key() {
        assert!(RepoSettings::parse("{\"approval\": \"manual\",}").is_err());
        assert!(RepoSettings::parse("[]").is_err());
        let err = |t: &str, f: fn(&RepoSettings) -> Option<String>, key: &str| {
            let e = f(&parse(t)).unwrap_or_else(|| panic!("{t} was accepted"));
            assert!(e.contains(SETTINGS_FILE) && e.contains(key), "{e}");
        };
        err(r#"{"mode": "both"}"#, |s| s.mode().err(), "mode");
        err(
            r#"{"approval": "Manual"}"#,
            |s| s.approval().err(),
            "approval",
        );
        err(
            r#"{"autonomy": "full"}"#,
            |s| s.autonomy().err(),
            "full cannot",
        );
        err(r#"{"workers": 0}"#, |s| s.workers().err(), "workers");
        err(
            r#"{"run": {"mode": 7}}"#,
            |s| s.run_mode().err(),
            "run.mode",
        );
        err(r#"{"rails": 3}"#, |s| s.turn_cap().err(), "rails");
        err(
            r#"{"rails": {"turnCap": 0}}"#,
            |s| s.turn_cap().err(),
            "rails.turnCap",
        );
        err(
            r#"{"rails": {"timeout": 30}}"#,
            |s| s.timeout().err(),
            "rails.timeout",
        );
        err(
            r#"{"rails": {"fixLimit": 4}}"#,
            |s| s.fix_limit().err(),
            "0 to 3",
        );
        err(
            r#"{"rails": {"maxDepth": -1}}"#,
            |s| s.tree_limits().err(),
            "rails.maxDepth",
        );
        err(
            r#"{"experiments": {"judge": "on"}}"#,
            |s| s.check_other_experiments(|_| None).err(),
            "experiments.judge",
        );
    }

    #[test]
    fn a_value_something_else_replaces_is_not_looked_at() {
        let s = parse(r#"{"approval": "yes", "experiments": {"judge": "on"}}"#);
        assert!(s.board_defaults(true).is_err());
        assert_eq!(s.board_defaults(false), Ok(BoardDefaults::default()));
        let set = |v: &'static str| move |k: &str| (k == "THRUST_JUDGE").then(|| v.to_owned());
        assert_eq!(s.check_other_experiments(set("off")), Ok(()));
        assert!(s.check_other_experiments(set(" ")).is_err());
    }

    #[test]
    fn errors_show_file_text_cleaned_and_short() {
        let long = "x\\n\\u001b[31m".repeat(100);
        for e in [
            parse(&format!(r#"{{"workers": "{long}"}}"#))
                .workers()
                .err(),
            parse(&format!(r#"{{"run": {{"mode": "{long}"}}}}"#))
                .run_mode()
                .err(),
        ] {
            let e = e.unwrap();
            assert!(!e.contains(['\n', '\u{1b}']) && e.len() < 250, "{e}");
        }
    }

    #[test]
    fn the_environment_settles_an_experiment_before_the_file() {
        let on = || Some(parse(r#"{"experiments": {"judge": "shadow"}}"#));
        let var = |v: &str| Some(v.to_owned());
        assert!(experiment_on(None, "shadow", JUDGE, on));
        assert!(experiment_on(var(" "), "shadow", JUDGE, on));
        assert!(!experiment_on(var("off"), "shadow", JUDGE, on));
        assert!(experiment_on(var("shadow"), "shadow", JUDGE, || panic!(
            "read the file"
        )));
        assert!(!experiment_on(None, "shadow", JUDGE, || None));
    }

    #[test]
    fn the_listing_names_each_source_and_every_problem() {
        let s = parse(
            r#"{"mode": "worktree", "approval": "maybe", "run": {"mode": "overnight"},
                "verifier": {"mode": "shadow"}, "experiments": {"subagentHint": "on"}}"#,
        );
        let env = |k: &str| (k == super::super::judge::JUDGE_ENV).then(|| "shadow".to_owned());
        let (rows, problems) = s.effective(env);
        let row = |n: &str| {
            let r = rows.iter().find(|r| r.name == n).unwrap();
            (r.value.as_str(), r.source.as_str())
        };
        assert_eq!(row("mode"), ("worktree", SETTINGS_FILE));
        assert_eq!(row("approval"), ("invalid", SETTINGS_FILE));
        assert_eq!(row("autonomy"), ("manual", "default"));
        assert_eq!(row("workers"), ("1", "run mode overnight"));
        assert_eq!(row("rails.timeout"), ("30m", "default"));
        assert_eq!(row("experiments.verifier"), ("shadow", SETTINGS_FILE));
        assert_eq!(
            row("experiments.judge"),
            ("shadow", super::super::judge::JUDGE_ENV)
        );
        assert_eq!(row("experiments.subagentHint"), ("on", SETTINGS_FILE));
        assert_eq!(problems.len(), 1, "{problems:?}");
        let (rows, _) = parse("{}").effective(|_| None);
        let w = rows.iter().find(|r| r.name == "workers").unwrap();
        assert_eq!(
            (w.value.as_str(), w.source.as_str()),
            ("auto:8", "run mode default")
        );
    }
}
