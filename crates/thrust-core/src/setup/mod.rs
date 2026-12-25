//! `thrust setup` (Board 2, setup and stack): detect a repo's stack, verify command, Claude
//! assets and tool versions from a listing, recommend plugins from the shipped text catalog,
//! render `.thrust/settings.json`, and lint skill files. Pure: the service lists and reads the
//! files, probes tool versions and builds the architecture map.
//!
//! Contract: the types here are final. Each function lives in its own file, owned by one task:
//! [`detect`] in `detect.rs` (`setup-detect`), [`parse_catalog`] and [`recommend`] in
//! `catalog.rs` (`setup-catalog`), [`lint_skill`] in `lint.rs` (`skill-lint`), and skill
//! generation in `skill.rs` (`skill-gen`). [`render_settings`] and [`intake_questions`] are
//! complete. `docs/setup.md` documents the settings file and the catalog format.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

mod catalog;
mod detect;
mod lint;
pub mod skill;
pub mod worker;

pub use catalog::{parse_catalog, recommend};
pub use detect::detect;
pub use lint::lint_skill;
pub use worker::WorkerProfile;

/// The most bytes of one file's content a listing carries; a larger file is listed by path only.
pub const CONTENT_CAP: usize = 64 * 1024;
/// The most files whose content a listing carries (the first ones in path order).
pub const MAX_CONTENT_FILES: usize = 200;

/// File names whose content the detectors read, at any depth (workspace members included).
const CONTENT_NAMES: &[&str] = &[
    "Cargo.toml",
    "package.json",
    "pnpm-workspace.yaml",
    "pyproject.toml",
    "requirements.txt",
    "setup.cfg",
    "go.mod",
    "go.work",
    "Makefile",
    "justfile",
    "rust-toolchain",
    "rust-toolchain.toml",
    ".nvmrc",
    ".node-version",
    ".python-version",
    ".tool-versions",
];

/// Repo-root files whose content the detectors read.
const CONTENT_ROOT_FILES: &[&str] = &[
    ".cargo/config.toml",
    ".cargo/config",
    ".mcp.json",
    ".claude/settings.json",
];

/// What the detectors see of a repo: every tracked path and the content of the few files they
/// read (manifests, toolchain pins, `.cargo/config.toml`, `.mcp.json` and `.claude/`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RepoListing {
    /// Every tracked file, repo-relative with `/` separators, sorted.
    pub paths: Vec<String>,
    /// Path -> UTF-8 content for files [`RepoListing::wants`] selects, each at most
    /// [`CONTENT_CAP`] bytes and at most [`MAX_CONTENT_FILES`] of them. A wanted file that is
    /// larger, not UTF-8 or past the count is absent here but still in `paths`.
    pub contents: BTreeMap<String, String>,
}

impl RepoListing {
    /// Whether the service should read `path` (repo-relative, `/`) into `contents`: a manifest or
    /// toolchain pin by file name at any depth, `.cargo/config.toml`, `.mcp.json` and
    /// `.claude/settings.json` at the root, `.claude/agents/*.md` and
    /// `.claude/skills/<name>/SKILL.md`.
    pub fn wants(path: &str) -> bool {
        let name = path.rsplit('/').next().unwrap_or(path);
        if CONTENT_NAMES.contains(&name) || CONTENT_ROOT_FILES.contains(&path) {
            return true;
        }
        let parts: Vec<&str> = path.split('/').collect();
        matches!(
            parts.as_slice(),
            [".claude", "agents", f] if f.ends_with(".md")
        ) || matches!(parts.as_slice(), [".claude", "skills", _, "SKILL.md"])
    }

    /// The content of `path`, when the listing carries it.
    pub fn content(&self, path: &str) -> Option<&str> {
        self.contents.get(path).map(String::as_str)
    }
}

/// One detected stack: a language ecosystem rooted at a manifest directory.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stack {
    /// `rust`, `node`, `python` or `go`.
    pub name: String,
    /// The manifest's directory, repo-relative; `""` for the repo root.
    pub root: String,
    /// `cargo`, `pnpm`, `npm`, `yarn`, `bun`, `uv`, `poetry`, `pip` or `go`, when known.
    pub manager: Option<String>,
    /// Lower-case framework names found in the manifest (`react`, `next`, `django`, ...).
    pub frameworks: Vec<String>,
}

/// What `.claude/` and `.mcp.json` already hold, by name only, sorted.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeAssets {
    /// `.claude/agents/<name>.md` file stems.
    pub agents: Vec<String>,
    /// `.claude/skills/<name>/SKILL.md` directory names.
    pub skills: Vec<String>,
    /// Server names from `.mcp.json` `mcpServers`.
    pub mcp_servers: Vec<String>,
    /// Whether the repo root has a `CLAUDE.md`.
    pub claude_md: bool,
}

/// The architecture map in brief, filled by the service from the cached map.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchSummary {
    /// Files the map covers.
    pub files: u32,
    /// Module roots by rank, at most 10.
    pub modules: Vec<String>,
    /// Contract files, at most 10.
    pub contracts: Vec<String>,
    /// Hotspot paths, at most 10.
    pub hotspots: Vec<String>,
}

/// What `thrust setup --json` reports. [`detect`] fills `stacks`, `verify`, `claude` and
/// `warnings`; the service fills `tools` (program -> `--version` text) and `architecture`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupReport {
    pub stacks: Vec<Stack>,
    /// The board verify command as an argv (`["cargo", "xtask", "ci"]`); `None` when none
    /// was found.
    pub verify: Option<Vec<String>>,
    pub claude: ClaudeAssets,
    pub tools: BTreeMap<String, String>,
    pub architecture: Option<ArchSummary>,
    /// What detection could not settle (two candidate verify commands, an unreadable manifest).
    pub warnings: Vec<String>,
}

/// When a catalog entry is recommended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum When {
    /// For every repo.
    Always,
    /// When a detected stack's name or framework is one of these (lower case).
    Stack(Vec<String>),
    /// For every repo, shown with this warning.
    Warn(String),
}

/// One plugin of the catalog.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogEntry {
    pub name: String,
    pub description: String,
    /// The install command as an argv, starting `claude plugin install`.
    pub install: Vec<String>,
    pub when: When,
}

/// A repo MCP server name the catalog lets into the worker profile (`[[mcp]]`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpEntry {
    pub name: String,
    pub description: String,
}

/// The plugin catalog shipped in `plugins/thrust-board/catalog.toml`, in file order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Catalog {
    pub entries: Vec<CatalogEntry>,
    /// The `[[mcp]]` entries: repo MCP servers headless workers may load.
    #[serde(default)]
    pub mcp: Vec<McpEntry>,
}

/// Why a catalog was refused: the 1-based line (0 for the whole file) and what is wrong.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, thiserror::Error)]
#[error("catalog line {line}: {message}")]
pub struct CatalogError {
    pub line: usize,
    pub message: String,
}

/// A plugin to offer, with the argv the setup skill runs after the person confirms it (D1:
/// thrust never runs it).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recommendation {
    pub name: String,
    pub description: String,
    pub install: Vec<String>,
    /// `always`, `stack:<matched name>` or `warn`.
    pub reason: String,
    pub warning: Option<String>,
}

/// How a board runs its tasks: one checkout, or a worktree per task with a merge queue.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Shared,
    #[default]
    Worktree,
}

/// Whether the merge queue lands a verified task on its own or waits for a person.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Approval {
    #[default]
    Auto,
    Manual,
}

/// The intake answers; `None` takes the default. All `None` is what `--no-intake`, workers
/// and headless runs get.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntakeAnswers {
    pub mode: Option<Mode>,
    pub approval: Option<Approval>,
    /// Worker policy for `thrust run`: auto, auto:N, N or unlimited.
    pub workers: Option<String>,
}

/// One intake question: the [`IntakeAnswers`] field it sets, its text, options and default.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct IntakeQuestion {
    pub id: &'static str,
    pub question: &'static str,
    pub options: Vec<&'static str>,
    pub default: &'static str,
}

/// The intake, at most 3 questions, each with its default.
pub fn intake_questions() -> Vec<IntakeQuestion> {
    vec![
        IntakeQuestion {
            id: "mode",
            question: "Run each task in its own worktree with a merge queue, or all in one checkout?",
            options: vec!["worktree", "shared"],
            default: "worktree",
        },
        IntakeQuestion {
            id: "approval",
            question: "Land verified tasks automatically, or wait for your approval?",
            options: vec!["auto", "manual"],
            default: "auto",
        },
        IntakeQuestion {
            id: "workers",
            question: "How many headless workers may run at once?",
            options: vec!["auto", "1", "2", "4"],
            default: "auto",
        },
    ]
}

/// Limits on runs and nesting. Durations and counts use `thrust run`'s and `treecaps`' units.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Rails {
    /// `thrust run --turn-cap`; `None` for no cap.
    pub turn_cap: Option<u32>,
    /// `thrust run --timeout` per session, as `30m`.
    pub timeout: String,
    /// Fix tasks the merge queue may add to one chain, 0..=3.
    pub fix_limit: u32,
    /// Nesting: child-board depth, unsettled child boards per task, boards under a root.
    pub max_depth: u32,
    pub max_children: u32,
    pub max_descendants: u32,
}

impl Default for Rails {
    fn default() -> Self {
        let tree = crate::treecaps::TreeLimits::default();
        Rails {
            turn_cap: None,
            timeout: "30m".to_owned(),
            fix_limit: 2,
            max_depth: tree.max_depth,
            max_children: tree.max_children,
            max_descendants: tree.max_descendants,
        }
    }
}

/// Where a headless worker's own files live in its worktree (handoffs, check output), relative
/// to the worktree root.
pub const WORKER_DIR: &str = ".thrust/worker";

/// The model (and effort) a named tier runs on.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TierModel {
    /// A model id, as `claude --model` takes it.
    pub model: String,
    /// `low`, `medium` or `high`, when the tier sets one.
    pub effort: Option<String>,
}

/// What the interactive gate does with a call it cannot settle from the task's scope.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GateInteractive {
    /// Judge it by the learned rules and the tiers before asking anyone.
    Tiered,
    /// Leave it to Claude Code's own permission prompt.
    #[default]
    Ask,
}

/// The scope gate's settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GateSettings {
    pub interactive: GateInteractive,
    /// Allow a call the gate cannot read when it runs contained, audited before and after.
    pub contained: bool,
}

/// The most queued items one merge verification covers unless `merge.batch` says otherwise.
pub const DEFAULT_MERGE_BATCH: u32 = 4;

/// The merge queue's settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MergeSettings {
    /// Close a task whose criteria a landed merge already satisfies.
    pub close_satisfied: bool,
    /// The most queued items of a board that one verify covers: they are merged in order onto a
    /// temporary integration branch, verified once, and landed together on green. `1` (or `0`)
    /// verifies each item alone.
    pub batch: u32,
    /// Report new Rust clones and canonical API violations in merge notes.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub quality_warnings: bool,
    /// A conflict fix may also edit the files of the landed changes it conflicts with.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub fix_scope: bool,
    /// A branch that fails where an open fix of another task already works waits for it once.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub wait_for_fix: bool,
    /// A branch that conflicts where an unclaimed fix already works is merged into that fix.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub group_conflicts: bool,
    /// A branch that conflicts where a running fix works is handed to that fix's worker.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub join_running: bool,
    /// Two ready tasks that would edit mostly the same files become one before they start.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub fold_ready: bool,
    /// Check the target branch as a whole every this many landings and at the end of a run, and
    /// add follow-up tasks for what turns up. `0` is off.
    #[serde(skip_serializing_if = "is_zero")]
    pub checkup_every: u32,
    /// A checkup also has a small model read the changes for defects.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub checkup_review: bool,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde calls it with a reference
fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl Default for MergeSettings {
    fn default() -> Self {
        MergeSettings {
            close_satisfied: false,
            batch: DEFAULT_MERGE_BATCH,
            quality_warnings: false,
            fix_scope: false,
            wait_for_fix: false,
            group_conflicts: false,
            join_running: false,
            fold_ready: false,
            checkup_every: 0,
            checkup_review: false,
        }
    }
}

/// Where task worktrees come from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorktreeSettings {
    /// Lease task worktrees from persistent pool slots (`.thrust/worktrees/pool-<n>`) that keep
    /// their build output between tasks, instead of one new worktree per task. Off unless set.
    pub pool: bool,
}

/// What the runner does when a CLI nears or hits its usage limit.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsageSettings {
    pub on_limit: crate::executor::OnLimit,
}

impl UsageSettings {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// `.thrust/settings.json`. Missing fields take their defaults when read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// The format version, 1.
    pub version: u32,
    pub verify: Option<Vec<String>>,
    pub workers: String,
    pub mode: Mode,
    pub approval: Approval,
    pub rails: Rails,
    /// Tier name -> the model it runs on; empty by default.
    pub tiers: BTreeMap<String, TierModel>,
    pub gate: GateSettings,
    pub merge: MergeSettings,
    pub worktrees: WorktreeSettings,
    /// Written only when it differs from the default (`ask`).
    #[serde(skip_serializing_if = "UsageSettings::is_default")]
    pub usage: UsageSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            version: 1,
            verify: None,
            workers: "auto".to_owned(),
            mode: Mode::default(),
            approval: Approval::default(),
            rails: Rails::default(),
            tiers: BTreeMap::new(),
            gate: GateSettings::default(),
            merge: MergeSettings::default(),
            worktrees: WorktreeSettings::default(),
            usage: UsageSettings::default(),
        }
    }
}

/// The model a tier runs on, when the settings name it.
pub fn model_for_tier<'a>(s: &'a Settings, tier: &str) -> Option<&'a TierModel> {
    s.tiers.get(tier)
}

/// The settings for a report and the intake answers: the detected verify command, each answer
/// or its default, and the default rails.
pub fn render_settings(report: &SetupReport, answers: &IntakeAnswers) -> Settings {
    let d = Settings::default();
    Settings {
        verify: report.verify.clone(),
        workers: answers.workers.clone().unwrap_or(d.workers),
        mode: answers.mode.unwrap_or(d.mode),
        approval: answers.approval.unwrap_or(d.approval),
        ..Settings::default()
    }
}

/// What is wrong with a skill file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SkillCode {
    /// No `---` frontmatter, or one without `name` and `description`.
    Frontmatter,
    /// Over the line or byte limit.
    TooLong,
    /// Repo text quoted outside `<untrusted-board-content>`.
    Untrusted,
    /// The stub's answer; removed by `skill-lint`.
    NotImplemented,
}

/// One lint finding: the 1-based line (0 for the whole file), its code and message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillProblem {
    pub line: usize,
    pub code: SkillCode,
    pub message: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn report_serializes_to_the_documented_shape() {
        let report = SetupReport {
            stacks: vec![Stack {
                name: "rust".into(),
                root: String::new(),
                manager: Some("cargo".into()),
                frameworks: vec![],
            }],
            verify: Some(vec!["cargo".into(), "xtask".into(), "ci".into()]),
            claude: ClaudeAssets {
                agents: vec!["reviewer".into()],
                skills: vec!["self-test".into()],
                mcp_servers: vec!["db".into()],
                claude_md: true,
            },
            tools: BTreeMap::from([("cargo".into(), "cargo 1.89.0".into())]),
            architecture: Some(ArchSummary {
                files: 3,
                modules: vec!["crates/a".into()],
                contracts: vec![],
                hotspots: vec![],
            }),
            warnings: vec![],
        };
        let v = serde_json::to_value(&report).unwrap();
        assert_eq!(
            v,
            json!({
                "stacks": [{"name": "rust", "root": "", "manager": "cargo", "frameworks": []}],
                "verify": ["cargo", "xtask", "ci"],
                "claude": {"agents": ["reviewer"], "skills": ["self-test"],
                           "mcpServers": ["db"], "claudeMd": true},
                "tools": {"cargo": "cargo 1.89.0"},
                "architecture": {"files": 3, "modules": ["crates/a"], "contracts": [],
                                 "hotspots": []},
                "warnings": []
            })
        );
        let back: SetupReport = serde_json::from_value(v).unwrap();
        assert_eq!(back, report);
    }

    #[test]
    fn default_settings_serialize_to_the_documented_shape() {
        let v = serde_json::to_value(Settings::default()).unwrap();
        assert_eq!(
            v,
            json!({
                "version": 1,
                "verify": null,
                "workers": "auto",
                "mode": "worktree",
                "approval": "auto",
                "rails": {"turnCap": null, "timeout": "30m", "fixLimit": 2,
                          "maxDepth": 2, "maxChildren": 1, "maxDescendants": 16},
                "tiers": {},
                "gate": {"interactive": "ask", "contained": false},
                "merge": {"closeSatisfied": false, "batch": 4},
                "worktrees": {"pool": false}
            })
        );
    }

    #[test]
    fn settings_read_with_missing_fields_take_defaults() {
        let s: Settings =
            serde_json::from_value(json!({"mode": "shared", "rails": {"fixLimit": 0}})).unwrap();
        assert_eq!(s.mode, Mode::Shared);
        assert_eq!(s.rails.fix_limit, 0);
        assert_eq!(s.rails.timeout, "30m");
        assert_eq!(s.workers, "auto");
        assert_eq!(s.version, 1);
        assert!(!s.worktrees.pool, "the worktree pool is off unless set");
        let on: Settings = serde_json::from_value(json!({"worktrees": {"pool": true}})).unwrap();
        assert!(on.worktrees.pool);
        assert_eq!(
            s.merge.batch, DEFAULT_MERGE_BATCH,
            "batching is on unless set"
        );
        assert!(!s.merge.close_satisfied);
        let one: Settings = serde_json::from_value(json!({"merge": {"batch": 1}})).unwrap();
        assert_eq!(one.merge.batch, 1);
        assert!(
            !one.merge.close_satisfied,
            "another merge field keeps its default"
        );
        let sat: Settings =
            serde_json::from_value(json!({"merge": {"closeSatisfied": true}})).unwrap();
        assert_eq!(sat.merge.batch, DEFAULT_MERGE_BATCH);
    }

    #[test]
    fn render_settings_takes_verify_from_the_report_and_answers_over_defaults() {
        let report = SetupReport {
            verify: Some(vec!["just".into(), "ci".into()]),
            ..SetupReport::default()
        };
        let s = render_settings(&report, &IntakeAnswers::default());
        assert_eq!(
            s,
            Settings {
                verify: Some(vec!["just".into(), "ci".into()]),
                ..Settings::default()
            }
        );
        let answers = IntakeAnswers {
            mode: Some(Mode::Shared),
            approval: Some(Approval::Manual),
            workers: Some("2".into()),
        };
        let s = render_settings(&SetupReport::default(), &answers);
        assert_eq!(
            (s.mode, s.approval, s.workers.as_str(), s.verify),
            (Mode::Shared, Approval::Manual, "2", None)
        );
    }

    #[test]
    fn intake_is_at_most_three_questions_whose_defaults_match_the_settings() {
        let q = intake_questions();
        assert!(q.len() <= 3);
        let d = serde_json::to_value(Settings::default()).unwrap();
        for item in &q {
            assert!(item.options.contains(&item.default), "{}", item.id);
            assert_eq!(d[item.id], item.default, "{}", item.id);
        }
    }

    #[test]
    fn catalog_and_lint_types_serialize() {
        let e = CatalogEntry {
            name: "x".into(),
            description: "d".into(),
            install: vec![
                "claude".into(),
                "plugin".into(),
                "install".into(),
                "x@m".into(),
            ],
            when: When::Stack(vec!["rust".into()]),
        };
        assert_eq!(
            serde_json::to_value(&e).unwrap()["when"],
            json!({"stack": ["rust"]})
        );
        assert_eq!(serde_json::to_value(When::Always).unwrap(), json!("always"));
        let p = SkillProblem {
            line: 1,
            code: SkillCode::TooLong,
            message: "m".into(),
        };
        assert_eq!(
            serde_json::to_value(&p).unwrap(),
            json!({"line": 1, "code": "TOO_LONG", "message": "m"})
        );
        let err = CatalogError {
            line: 4,
            message: "unknown key".into(),
        };
        assert_eq!(err.to_string(), "catalog line 4: unknown key");
    }

    #[test]
    fn listing_wants_manifests_and_claude_files_only() {
        for p in [
            "Cargo.toml",
            "crates/a/Cargo.toml",
            "web/package.json",
            ".cargo/config.toml",
            ".mcp.json",
            ".claude/settings.json",
            ".claude/agents/reviewer.md",
            ".claude/skills/self-test/SKILL.md",
        ] {
            assert!(RepoListing::wants(p), "{p}");
        }
        for p in [
            "src/main.rs",
            "a/.cargo/config.toml",
            ".claude/agents/x/y.md",
            ".claude/skills/x/notes.md",
            "README.md",
        ] {
            assert!(!RepoListing::wants(p), "{p}");
        }
    }
}
