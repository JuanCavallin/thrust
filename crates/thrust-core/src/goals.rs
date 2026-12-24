//! Goals (`.thrust/goals.json`): what a person wants to get better, which files may change for
//! it, and how a better version is told from a worse one. This is the pure part: the file and
//! its checks. A goal does nothing until a person approves it.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::evlog::names;
use crate::scope::{Scope, to_repo_path};

pub const GOALS_FILE: &str = ".thrust/goals.json";
/// Variants of one exploration when the goal names no number, and the most it may name.
pub const DEFAULT_VARIANTS: u32 = 3;
pub const MAX_VARIANTS: u32 = 6;
/// The most steps one variant may take, and what it gets when the goal names no number.
pub const MAX_STEPS: u32 = 6;
const MAX_WANT_CHARS: usize = 300;
const MAX_TIMEOUT_MINUTES: u32 = 240;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalFile {
    pub schema_version: u32,
    pub goals: Vec<Goal>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Goal {
    pub name: String,
    /// What should get better, in a sentence.
    pub want: String,
    /// Globs of what may be edited.
    pub paths: Vec<String>,
    /// The check a winner must pass, run without a shell.
    pub verify: Vec<String>,
    /// What the score and confirm commands read. Hashed for approval and restored before every
    /// measurement.
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub land: Land,
    #[serde(default)]
    pub score: Option<Score>,
    /// The check on data the steps never saw; it prints a number as the score command does.
    #[serde(default)]
    pub confirm: Option<Vec<String>>,
    #[serde(default = "default_variants")]
    pub variants: u32,
    /// The most steps one variant may take.
    #[serde(default = "default_steps")]
    pub steps: u32,
    /// Tokens one exploration may use.
    #[serde(default)]
    pub tokens: Option<u64>,
    /// One last variant that sees the others' results and combines the best parts.
    #[serde(default)]
    pub combine: bool,
}

fn default_variants() -> u32 {
    DEFAULT_VARIANTS
}

fn default_steps() -> u32 {
    MAX_STEPS
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Land {
    /// A winner waits for the person.
    #[default]
    Hold,
    /// A winner lands once its checks and the confirm command pass.
    Auto,
}

names!(
/// Which way a score gets better.
Better {
    Higher => "higher",
    Lower => "lower",
});

impl Better {
    /// Whether `a` is better than `b`.
    pub fn beats(self, a: f64, b: f64) -> bool {
        match self {
            Better::Higher => a > b,
            Better::Lower => a < b,
        }
    }
}

/// A command whose last line of output is a number.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Score {
    pub command: Vec<String>,
    pub better: Better,
    pub timeout_minutes: u32,
}

impl GoalFile {
    pub fn parse(text: &str) -> Result<GoalFile, String> {
        let f: GoalFile = serde_json::from_str(text).map_err(|e| e.to_string())?;
        if f.schema_version != 1 {
            return Err(format!("schema_version {} is not 1", f.schema_version));
        }
        let mut names = BTreeSet::new();
        for g in &f.goals {
            g.check().map_err(|e| format!("goal {}: {e}", g.name))?;
            if !names.insert(&g.name) {
                return Err(format!("goal {} appears twice", g.name));
            }
        }
        Ok(f)
    }
}

impl Goal {
    fn check(&self) -> Result<(), String> {
        let name_ok = (1..=60).contains(&self.name.len())
            && self
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
        if !name_ok {
            return Err("a name is 1-60 letters, digits, - or _".into());
        }
        if self.want.trim().is_empty() || self.want.chars().count() > MAX_WANT_CHARS {
            return Err(format!(
                "want is a sentence of at most {MAX_WANT_CHARS} characters"
            ));
        }
        if self.paths.is_empty() {
            return Err("paths is empty: name what may be edited".into());
        }
        Scope::parse(&self.paths, false).map_err(|e| format!("paths: {e}"))?;
        let empty = |argv: &[String]| argv.first().is_none_or(|p| p.trim().is_empty());
        if empty(&self.verify) {
            return Err("verify is empty".into());
        }
        if let Some(p) = self.files.iter().find(|p| to_repo_path(p).is_err()) {
            return Err(format!("file {p} is not a path in the repository"));
        }
        if !(1..=MAX_VARIANTS).contains(&self.variants) {
            return Err(format!("variants is 1 to {MAX_VARIANTS}"));
        }
        if !(crate::explore::FREE_STEPS..=MAX_STEPS).contains(&self.steps) {
            return Err(format!(
                "steps is {} to {MAX_STEPS}",
                crate::explore::FREE_STEPS
            ));
        }
        if self.confirm.as_deref().is_some_and(empty) {
            return Err("confirm is empty".into());
        }
        let Some(score) = &self.score else {
            return match (&self.confirm, self.land) {
                (Some(_), _) => Err("confirm needs a score".into()),
                (None, Land::Auto) => Err("land auto needs a score and a confirm command".into()),
                (None, Land::Hold) => Ok(()),
            };
        };
        if empty(&score.command) {
            return Err("score.command is empty".into());
        }
        if !(1..=MAX_TIMEOUT_MINUTES).contains(&score.timeout_minutes) {
            return Err(format!(
                "score.timeout_minutes is 1 to {MAX_TIMEOUT_MINUTES}"
            ));
        }
        if self.files.is_empty() {
            return Err("files is empty: name what the score command reads".into());
        }
        if self.tokens.is_none_or(|n| n == 0) {
            return Err("a goal with a score needs tokens, the budget of one exploration".into());
        }
        if self.land == Land::Auto && self.confirm.is_none() {
            return Err("land auto needs a confirm command".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn full() -> Value {
        json!({
            "name": "gate-speed",
            "want": "Make the gate faster.",
            "paths": ["src/**"],
            "verify": ["cargo", "test"],
            "files": ["bench/score.py"],
            "score": {"command": ["python", "bench/score.py"], "better": "lower",
                      "timeout_minutes": 5},
            "confirm": ["python", "bench/confirm.py"],
            "tokens": 1000
        })
    }

    fn parse(goals: &[Value]) -> Result<GoalFile, String> {
        GoalFile::parse(&json!({"schema_version": 1, "goals": goals}).to_string())
    }

    #[test]
    fn a_goal_gets_the_defaults_and_holds_its_winner() {
        let g = parse(&[full()]).unwrap().goals.remove(0);
        assert_eq!((g.variants, g.steps, g.land), (3, 6, Land::Hold));
        assert!(!g.combine);
        let mut plain = full();
        for k in ["score", "confirm", "tokens", "files"] {
            plain.as_object_mut().unwrap().remove(k);
        }
        assert!(parse(&[plain]).unwrap().goals[0].score.is_none());
    }

    #[test]
    fn bad_goals_are_refused_with_the_reason() {
        let cases: [(&str, Value, &str); 13] = [
            ("name", json!("a b"), "a name is"),
            ("want", json!(" "), "want is"),
            ("paths", json!([]), "paths is empty"),
            ("verify", json!([]), "verify is empty"),
            ("files", json!(["../x"]), "not a path"),
            ("files", json!([]), "files is empty"),
            ("variants", json!(0), "variants is"),
            ("variants", json!(7), "variants is"),
            ("steps", json!(1), "steps is"),
            ("steps", json!(7), "steps is"),
            ("tokens", json!(0), "needs tokens"),
            ("score", Value::Null, "confirm needs a score"),
            ("extra", json!(1), "unknown field"),
        ];
        for (key, value, want) in cases {
            let mut g = full();
            g[key] = value;
            let e = parse(&[g]).unwrap_err();
            assert!(e.contains(want), "{key}: {e}");
        }
        let mut auto = full();
        auto["land"] = json!("auto");
        assert!(parse(std::slice::from_ref(&auto)).is_ok());
        auto["confirm"] = Value::Null;
        assert!(parse(&[auto]).unwrap_err().contains("confirm command"));
        assert!(parse(&[full(), full()]).unwrap_err().contains("twice"));
    }
}
