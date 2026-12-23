//! `.thrust/commands.json`: the repo's own commands for a worker's checks (`thrust check`), each
//! an argv run without a shell. Every key is optional; a missing file means no commands. The one
//! read this module does is [`load`]; everything else is pure.
//!
//! ```json
//! {
//!   "setup": ["cargo", "fetch"],
//!   "test": ["cargo", "test", "--workspace"],
//!   "build": ["cargo", "build"],
//!   "lint": ["cargo", "clippy", "--all-targets", "--", "-D", "warnings"],
//!   "format": ["cargo", "fmt"],
//!   "testRelated": ["cargo", "test", "-p", "{crate}"],
//!   "fullSuitePaths": ["Cargo.lock", "crates/*/Cargo.toml"]
//! }
//! ```

use std::path::Path;

use serde::{Deserialize, Serialize};

/// Where [`load`] reads the commands, relative to the repo root.
pub const COMMANDS_FILE: &str = ".thrust/commands.json";

/// The repo's commands. Each argv, when present, is non-empty and holds no empty word.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Commands {
    /// Run once in a fresh worktree before anything else.
    pub setup: Option<Vec<String>>,
    /// The whole test suite.
    pub test: Option<Vec<String>>,
    pub build: Option<Vec<String>>,
    pub lint: Option<Vec<String>>,
    pub format: Option<Vec<String>>,
    /// The tests related to a change, when the repo has a faster way to run them than `test`.
    pub test_related: Option<Vec<String>>,
    /// Globs of paths whose change needs the full suite rather than the related tests.
    pub full_suite_paths: Vec<String>,
}

impl Commands {
    /// Each argv by its key, in file order.
    fn argvs(&self) -> [(&'static str, &Option<Vec<String>>); 6] {
        [
            ("setup", &self.setup),
            ("test", &self.test),
            ("build", &self.build),
            ("lint", &self.lint),
            ("format", &self.format),
            ("testRelated", &self.test_related),
        ]
    }

    /// Why the commands cannot be used: an empty argv or an empty word in one, or an empty
    /// `fullSuitePaths` entry.
    pub fn validate(&self) -> Result<(), String> {
        for (key, argv) in self.argvs() {
            if let Some(a) = argv {
                if a.is_empty() {
                    return Err(format!(
                        "{COMMANDS_FILE}: \"{key}\" must be a non-empty argv"
                    ));
                }
                if a.iter().any(|w| w.is_empty()) {
                    return Err(format!("{COMMANDS_FILE}: \"{key}\" holds an empty word"));
                }
            }
        }
        if self.full_suite_paths.iter().any(|p| p.trim().is_empty()) {
            return Err(format!(
                "{COMMANDS_FILE}: \"fullSuitePaths\" holds an empty path"
            ));
        }
        Ok(())
    }
}

/// Parses the text of a commands file.
pub fn parse(text: &str) -> Result<Commands, String> {
    let c: Commands = serde_json::from_str(text).map_err(|e| format!("{COMMANDS_FILE}: {e}"))?;
    c.validate()?;
    Ok(c)
}

/// The commands in `<repo_root>/.thrust/commands.json`; `None` when the file does not exist.
pub fn load(repo_root: &Path) -> Result<Option<Commands>, String> {
    let path = repo_root.join(COMMANDS_FILE);
    match std::fs::read_to_string(&path) {
        Ok(text) => parse(&text).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{COMMANDS_FILE}: {e}")),
    }
}

/// The word in `testRelated` that stands for the changed files, one argv word per file.
pub const FILES_PLACEHOLDER: &str = "{files}";

/// Paths whose change always needs the full suite, whatever `fullSuitePaths` says: manifests,
/// lockfiles, build and toolchain configs, and contract files. Slash-less globs match a basename
/// anywhere.
pub const ALWAYS_FULL: &[&str] = &[
    // Manifests.
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "setup.py",
    "setup.cfg",
    "requirements*.txt",
    "go.mod",
    "Gemfile",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "*.csproj",
    // Lockfiles.
    "Cargo.lock",
    "package-lock.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "bun.lockb",
    "go.sum",
    "poetry.lock",
    "uv.lock",
    "Gemfile.lock",
    // Configs.
    "rust-toolchain",
    "rust-toolchain.toml",
    ".cargo/config.toml",
    ".cargo/config",
    "build.rs",
    "tsconfig*.json",
    "Makefile",
    "justfile",
    ".thrust/commands.json",
    ".github/workflows/**",
    // Contracts.
    "*.proto",
    "*.graphql",
    "*.schema.json",
    "openapi.{json,yaml,yml}",
];

/// What the gate runs for a change: the related tests (an argv) or the full suite.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selection {
    /// `testRelated` with [`FILES_PLACEHOLDER`] replaced by the changed files.
    Related(Vec<String>),
    Full,
}

/// Whether the change `changed` (repo-relative paths) can be checked with the related tests.
/// Full when there is no `testRelated`, nothing changed, a path is not a plain repo path, or a
/// path matches `fullSuitePaths` or [`ALWAYS_FULL`]. A bad `fullSuitePaths` glob means full.
pub fn select(c: &Commands, changed: &[String]) -> Selection {
    let Some(related) = &c.test_related else {
        return Selection::Full;
    };
    if changed.is_empty() {
        return Selection::Full;
    }
    let mut globs: Vec<&str> = ALWAYS_FULL.to_vec();
    globs.extend(c.full_suite_paths.iter().map(String::as_str));
    let Ok(full) = crate::scope::Scope::parse(&globs, false) else {
        return Selection::Full;
    };
    for p in changed {
        match crate::scope::to_repo_path(p) {
            Ok(rp) if !full.matches(&rp) => {}
            _ => return Selection::Full,
        }
    }
    expand(related, changed).map_or(Selection::Full, Selection::Related)
}

/// `related` with [`FILES_PLACEHOLDER`] replaced by `changed`; `None` when nothing changed or a
/// path is not a plain repo path.
pub fn expand(related: &[String], changed: &[String]) -> Option<Vec<String>> {
    if changed.is_empty()
        || changed
            .iter()
            .any(|p| crate::scope::to_repo_path(p).is_err())
    {
        return None;
    }
    let mut argv = Vec::with_capacity(related.len() + changed.len());
    for w in related {
        if w == FILES_PLACEHOLDER {
            argv.extend(changed.iter().cloned());
        } else if w.contains(FILES_PLACEHOLDER) {
            argv.push(w.replace(FILES_PLACEHOLDER, &changed.join(" ")));
        } else {
            argv.push(w.clone());
        }
    }
    Some(argv)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn related(full: &[&str]) -> Commands {
        Commands {
            test_related: argv(&["t", "--", "{files}"]),
            full_suite_paths: full.iter().map(|s| (*s).to_owned()).collect(),
            ..Commands::default()
        }
    }

    fn paths(p: &[&str]) -> Vec<String> {
        p.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn select_runs_related_outside_full_suite_paths() {
        let c = related(&["schema/**"]);
        assert_eq!(
            select(&c, &paths(&["src/a.rs", "src/b.rs"])),
            Selection::Related(paths(&["t", "--", "src/a.rs", "src/b.rs"]))
        );
        for full in [
            &["schema/x.sql"][..],
            &["src/a.rs", "crates/x/Cargo.toml"],
            &["Cargo.lock"],
            &["api/v1.proto"],
            &[".thrust/commands.json"],
            &[],
            &["../x"],
        ] {
            assert_eq!(select(&c, &paths(full)), Selection::Full, "{full:?}");
        }
        assert_eq!(
            select(&Commands::default(), &paths(&["src/a.rs"])),
            Selection::Full
        );
        let embedded = Commands {
            test_related: argv(&["t", "--only={files}"]),
            ..Commands::default()
        };
        assert_eq!(
            select(&embedded, &paths(&["a", "b"])),
            Selection::Related(paths(&["t", "--only=a b"]))
        );
    }
    use crate::setup::{GateInteractive, Settings, TierModel, model_for_tier};
    use serde_json::json;

    fn argv(a: &[&str]) -> Option<Vec<String>> {
        Some(a.iter().map(|s| (*s).to_owned()).collect())
    }

    #[test]
    fn a_full_file_parses() {
        let c = parse(
            &json!({
                "setup": ["cargo", "fetch"],
                "test": ["cargo", "test"],
                "build": ["cargo", "build"],
                "lint": ["cargo", "clippy"],
                "format": ["cargo", "fmt"],
                "testRelated": ["cargo", "test", "-p", "x"],
                "fullSuitePaths": ["Cargo.lock"]
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            c,
            Commands {
                setup: argv(&["cargo", "fetch"]),
                test: argv(&["cargo", "test"]),
                build: argv(&["cargo", "build"]),
                lint: argv(&["cargo", "clippy"]),
                format: argv(&["cargo", "fmt"]),
                test_related: argv(&["cargo", "test", "-p", "x"]),
                full_suite_paths: vec!["Cargo.lock".into()],
            }
        );
    }

    #[test]
    fn missing_keys_default_and_unknown_keys_are_ignored() {
        let c = parse(r#"{"test": ["npm", "test"], "later": 1}"#).unwrap();
        assert_eq!(c.test, argv(&["npm", "test"]));
        assert_eq!((c.setup, c.lint), (None, None));
        assert!(c.full_suite_paths.is_empty());
        assert_eq!(parse("{}").unwrap(), Commands::default());
    }

    #[test]
    fn bad_files_are_refused() {
        for bad in [
            r#"{"test": []}"#,
            r#"{"test": ["cargo", ""]}"#,
            r#"{"test": "cargo test"}"#,
            r#"{"fullSuitePaths": [" "]}"#,
            "not json",
        ] {
            let e = parse(bad).unwrap_err();
            assert!(e.starts_with(COMMANDS_FILE), "{bad}: {e}");
        }
    }

    #[test]
    fn load_reads_the_file_or_finds_none() {
        let d = std::env::temp_dir().join(format!("thrust-commands-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join(".thrust")).unwrap();
        assert_eq!(load(&d).unwrap(), None);
        std::fs::write(d.join(COMMANDS_FILE), r#"{"build": ["make"]}"#).unwrap();
        assert_eq!(load(&d).unwrap().unwrap().build, argv(&["make"]));
        std::fs::write(d.join(COMMANDS_FILE), r#"{"build": []}"#).unwrap();
        assert!(load(&d).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn settings_tiers_gate_and_merge_parse_and_default() {
        // A file from before these keys still parses, with their defaults.
        let old: Settings =
            serde_json::from_value(json!({"version": 1, "mode": "shared"})).unwrap();
        assert!(old.tiers.is_empty());
        assert_eq!(old.gate.interactive, GateInteractive::Ask);
        assert!(!old.gate.contained);
        assert!(!old.merge.close_satisfied);

        let s: Settings = serde_json::from_value(json!({
            "tiers": {"fast": {"model": "claude-haiku-5-5"},
                      "deep": {"model": "claude-opus-5-5", "effort": "high"}},
            "gate": {"interactive": "tiered", "contained": true},
            "merge": {"closeSatisfied": true}
        }))
        .unwrap();
        assert_eq!(s.gate.interactive, GateInteractive::Tiered);
        assert!(s.gate.contained && s.merge.close_satisfied);
        assert_eq!(
            model_for_tier(&s, "deep"),
            Some(&TierModel {
                model: "claude-opus-5-5".into(),
                effort: Some("high".into())
            })
        );
        assert_eq!(model_for_tier(&s, "fast").unwrap().effort, None);
        assert_eq!(model_for_tier(&s, "none"), None);
        // Partial sections take the rest from the defaults.
        let p: Settings = serde_json::from_value(json!({"gate": {"contained": true}})).unwrap();
        assert_eq!(p.gate.interactive, GateInteractive::Ask);
        assert!(serde_json::from_value::<Settings>(json!({"gate": {"interactive": "x"}})).is_err());
    }
}
