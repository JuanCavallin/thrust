//! The plan scaffold (ADR 0002): the contract items, `todo!` stubs, `mod` lines and ignored
//! placeholder tests a plan's `interfaces.spec` implies, previewed or landed on a target branch.
//! For `.go` entries: `panic` stubs and skipped tests, checked with `go build ./...` (unless the
//! board has a check) and `go vet ./...` in each touched module.
//!
//! Landing builds the ops in a temporary detached worktree at the target's tip, refuses files no
//! `mod` chain reaches (`SCAFFOLD_ORPHAN`), runs the board's check (else `cargo check
//! --all-targets`) and clippy `-D warnings` on the affected crates, commits `chore(scaffold):
//! <board>` with a `Thrust-Scaffold: <board> <plan-hash>` trailer and moves the target by
//! compare-and-swap. Any failure, or a target that moved, removes the worktree, records
//! `scaffold.failed` with the stage and the output tail, and leaves the target as it was: the
//! board then runs without a scaffold. A landed row (or the trailer on the target) with the same
//! plan hash makes a rerun a no-op.
//!
//! Off by default for `plan apply`: `"scaffold": true` (or `{"scaffold": {"enabled": true}}`) in
//! the main worktree's `.thrust/settings.json` turns it on.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};
use thrust_core::archmap::{self, SourceFile};
use thrust_core::edit::{EditOp, Update};
use thrust_core::outcome::hash_hex;
use thrust_core::plan::PlanFile;
use thrust_core::planlint::compile_only_edges;
use thrust_core::scaffold::locate::unreachable_files;
use thrust_core::scaffold::{self, FileOp, OpKind, RepoView, Role, ScaffoldPlan, go, ops, rust};
use thrust_core::state::TaskStatus;
use thrust_git::{Git, worktree};
use thrust_store::{EventType, rusqlite};

use super::merge::advance::{AdvanceError, advance};
use super::merge::{WORKTREES_DIR, ensure_excluded, git_err, main_worktree};
use super::{BoardError, Code, DEFAULT_VERIFY_TIMEOUT, Result, Service, VERIFY_OUTPUT_TAIL};
use crate::clock;
use crate::proc::{EnvPolicy, RunSpec, run_bounded};

/// The trailer that marks a scaffold commit.
pub const TRAILER: &str = "Thrust-Scaffold";
/// The board label in the trailer of a scaffold landed without a board.
const NO_BOARD: &str = "-";

/// Whether the scaffold is on for `plan apply` in the repo whose main worktree is `main`.
/// Off when the file, the key or valid JSON is missing.
pub fn enabled(main: &Path) -> bool {
    let Some(v) = crate::service::settings::read_text(main)
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
    else {
        return false;
    };
    match v.get("scaffold") {
        Some(Value::Bool(b)) => *b,
        Some(o) => o.get("enabled").and_then(Value::as_bool).unwrap_or(false),
        None => false,
    }
}

/// A stable hash of the plan as parsed (16 hex digits).
pub fn plan_hash(plan: &PlanFile) -> String {
    hash_hex(&serde_json::to_vec(plan).expect("a plan serializes"))
}

/// What happened to a scaffold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// Only shown (`plan scaffold` without `--write`).
    Preview,
    /// The plan's spec implies no file op.
    Empty,
    /// Committed and the target moved to it.
    Landed,
    /// The same plan hash already landed: nothing to do.
    Unchanged,
    /// A stage failed; the target is as it was.
    Failed,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Status::Preview => "preview",
            Status::Empty => "empty",
            Status::Landed => "landed",
            Status::Unchanged => "unchanged",
            Status::Failed => "failed",
        }
    }
}

/// One file op, without its text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpOut {
    pub path: String,
    pub kind: &'static str,
    pub role: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
}

impl OpOut {
    fn of(op: &FileOp) -> OpOut {
        OpOut {
            path: op.path.clone(),
            kind: match op.kind {
                OpKind::Create => "create",
                OpKind::Append => "append",
                OpKind::Replace => "replace",
            },
            role: match op.role {
                Role::Source => "source",
                Role::Test => "test",
                Role::Module => "module",
                Role::Manifest => "manifest",
            },
            owner: op.owner.clone(),
        }
    }
}

/// `plan scaffold --json`, and the `scaffold` section of `plan apply --json`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScaffoldOut {
    pub status: Status,
    pub plan_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub board_id: Option<String>,
    /// The branch the scaffold lands on.
    pub target: String,
    /// The target's tip the ops were made against.
    pub base: String,
    pub ops: Vec<OpOut>,
    /// Paths no task may write once the scaffold lands.
    pub frozen: Vec<String>,
    /// The scaffold commit (landed, or found for an unchanged rerun).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// The stage that failed: generate, worktree, write, orphan, check, clippy, vet, commit or
    /// advance.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    /// The failure's message or the failing command's output tail.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tail: Option<String>,
    /// The dependency edges taken off the board, as `task -> dependency`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unblocked: Vec<String>,
}

/// Where a scaffold lands and what checks it.
pub struct LandCx<'a> {
    /// The repo (any of its worktrees).
    pub git: &'a Git,
    /// The board the scaffold is for: its row and events are recorded there.
    pub board_id: Option<&'a str>,
    /// The branch to land on.
    pub target: &'a str,
    /// The board's check argv; when `None`, `cargo check --all-targets` for Rust files and
    /// `go build ./...` for Go modules.
    pub check: Option<Vec<String>>,
    /// The longest the check and clippy may each run.
    pub timeout: Duration,
}

/// The repo's files at `rev` (repo-relative, `/`-separated).
fn files_at(git: &Git, rev: &str) -> Result<Vec<String>> {
    thrust_git::validate_rev(rev).map_err(git_err)?;
    let out = git
        .run(&["ls-tree", "-r", "-z", "--name-only", "--full-tree", rev])
        .map_err(git_err)?;
    Ok(out
        .stdout
        .split(|b| *b == 0)
        .filter(|e| !e.is_empty())
        .map(|e| String::from_utf8_lossy(e).into_owned())
        .collect())
}

/// The text of `path` at `rev`, or `None` when it is missing or not UTF-8.
fn read_at(git: &Git, rev: &str, path: &str) -> Option<String> {
    let spec = format!("{rev}:{path}");
    let out = git.run(&["cat-file", "blob", &spec]).ok()?;
    String::from_utf8(out.stdout).ok()
}

/// The commit `rev` names.
fn commit_of(git: &Git, rev: &str) -> Result<String> {
    thrust_git::validate_rev(rev).map_err(git_err)?;
    let spec = format!("{rev}^{{commit}}");
    Ok(git
        .run(&["rev-parse", "--verify", "-q", &spec])
        .map_err(git_err)?
        .text()
        .trim()
        .to_owned())
}

/// The scaffold of `plan` over the tree at `rev`.
pub fn generate_at(git: &Git, rev: &str, plan: &PlanFile) -> Result<ScaffoldPlan> {
    let files = files_at(git, rev)?;
    let repo = RepoView { files };
    scaffold::generate(plan, &repo, &|p: &str| read_at(git, rev, p))
        .map_err(|e| BoardError::new(Code::Invalid, format!("scaffold: {e}")))
}

/// `plan scaffold` without `--write`: the ops at the tip of `target`.
pub fn preview(git: &Git, target: &str, plan: &PlanFile) -> Result<ScaffoldOut> {
    let base = commit_of(git, target)?;
    let sp = generate_at(git, &base, plan)?;
    Ok(ScaffoldOut {
        status: if sp.ops.is_empty() {
            Status::Empty
        } else {
            Status::Preview
        },
        plan_hash: plan_hash(plan),
        board_id: None,
        target: target.to_owned(),
        base,
        ops: sp.ops.iter().map(OpOut::of).collect(),
        frozen: sp.frozen,
        commit: None,
        stage: None,
        tail: None,
        unblocked: Vec::new(),
    })
}

/// A repo-relative path that stays inside the worktree.
fn safe_rel(p: &str) -> bool {
    !p.is_empty()
        && !p.contains('\\')
        && Path::new(p)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

/// The source root (`.../src`) of a file below one, if any.
fn src_root(path: &str) -> Option<&str> {
    match path.rfind("/src/") {
        Some(i) => Some(&path[..i + 4]),
        None => path.starts_with("src/").then_some("src"),
    }
}

/// Files the ops create below a source root that no `mod` chain from a crate root reaches,
/// over the tree `files` with the post-op texts in `after` (else read through `read`).
fn orphans(
    files: &BTreeSet<String>,
    after: &BTreeMap<String, String>,
    created: &[String],
    read: &dyn Fn(&str) -> Option<String>,
) -> Vec<String> {
    let roots: BTreeSet<&str> = created.iter().filter_map(|c| src_root(c)).collect();
    if roots.is_empty() {
        return Vec::new();
    }
    let in_roots: Vec<&String> = files
        .iter()
        .filter(|f| f.ends_with(".rs") && roots.iter().any(|r| f.starts_with(&format!("{r}/"))))
        .collect();
    let facts: Vec<_> = in_roots
        .iter()
        .map(|p| {
            let text = after
                .get(p.as_str())
                .cloned()
                .or_else(|| read(p))
                .unwrap_or_default();
            archmap::extract(
                &SourceFile {
                    path: p,
                    text: &text,
                },
                files,
            )
        })
        .collect();
    let under: Vec<String> = created
        .iter()
        .filter(|c| src_root(c).is_some())
        .cloned()
        .collect();
    unreachable_files(&facts, &under)
}

/// The packages whose files the ops touch: the `[package]` name of the nearest manifest above
/// each path. `None` when one has no named package (a virtual manifest or none): lint them all.
fn affected_packages(
    files: &BTreeSet<String>,
    paths: &[String],
    git: &Git,
    rev: &str,
) -> Option<Vec<String>> {
    let mut out = BTreeSet::new();
    for p in paths {
        let mut dir = Path::new(p).parent();
        let mut name = None;
        while let Some(d) = dir {
            let ds = d.to_string_lossy().replace('\\', "/");
            let manifest = if ds.is_empty() {
                "Cargo.toml".to_owned()
            } else {
                format!("{ds}/Cargo.toml")
            };
            if files.contains(&manifest) {
                let text = read_at(git, rev, &manifest).unwrap_or_default();
                name = archmap::parse_manifest(&manifest, &text).and_then(|m| m.name);
                break;
            }
            dir = d.parent();
        }
        out.insert(name?);
    }
    Some(out.into_iter().collect())
}

/// A stage's failure: its name and message.
struct Fail {
    stage: &'static str,
    tail: String,
}

fn fail(stage: &'static str, tail: impl Into<String>) -> Fail {
    Fail {
        stage,
        tail: tail.into(),
    }
}

/// The last [`VERIFY_OUTPUT_TAIL`] characters of `s`.
fn tail(s: &str) -> String {
    super::merge::gate::tail_chars(s, VERIFY_OUTPUT_TAIL).to_owned()
}

/// Runs `argv` in `dir`; a non-zero exit is the stage's failure with the output tail.
/// With no `CARGO_TARGET_DIR` set, the check builds in the main worktree's `target/` when it
/// exists, so a scaffold of a big workspace reuses its dependencies' build.
fn run_stage(
    stage: &'static str,
    argv: &[String],
    dir: &Path,
    main: &Path,
    timeout: Duration,
) -> std::result::Result<(), Fail> {
    let mut env = EnvPolicy::StripBilling;
    let shared = main.join("target");
    if std::env::var_os("CARGO_TARGET_DIR").is_none() && shared.is_dir() {
        env = env.with_overrides(
            vec![(OsString::from("CARGO_TARGET_DIR"), shared.into_os_string())],
            Vec::new(),
        );
    }
    let r = run_bounded(RunSpec {
        argv: argv.iter().map(OsString::from).collect(),
        cwd: dir.to_path_buf(),
        env,
        stdin: None,
        timeout,
        output_cap: crate::proc::DEFAULT_OUTPUT_CAP,
    });
    if r.exit == 0 {
        Ok(())
    } else {
        let head = format!("`{}` exited {}", argv.join(" "), r.exit);
        Err(fail(stage, format!("{head}\n{}", tail(&r.output_tail))))
    }
}

/// The commit on `target` whose message carries this plan hash's trailer, if any.
fn landed_commit(git: &Git, target: &str, hash: &str) -> Option<String> {
    let grep = format!("--grep=^{TRAILER}: .* {hash}$");
    let out = git
        .run(&["log", "-1", "--format=%H", &grep, target, "--"])
        .ok()?;
    let sha = out.text().trim().to_owned();
    (!sha.is_empty()).then_some(sha)
}

impl Service<'_> {
    /// A landed scaffold row with `hash` on a board of `repo_root`: its board and commit.
    fn landed_row(&self, repo_root: &str, hash: &str) -> Result<Option<(String, Option<String>)>> {
        self.read(|c| {
            let mut st = c.prepare(
                "SELECT s.board_id, s.ops_json FROM scaffolds s JOIN boards b ON b.id = s.board_id
                 WHERE b.repo_root = ?1 AND s.plan_hash = ?2 AND s.status = 'landed'
                 ORDER BY s.id DESC LIMIT 1",
            )?;
            let row = st
                .query_row(rusqlite::params![repo_root, hash], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .ok();
            Ok(row.map(|(b, ops)| {
                let commit = serde_json::from_str::<Value>(&ops)
                    .ok()
                    .and_then(|v| v.get("commit").and_then(Value::as_str).map(str::to_owned));
                (b, commit)
            }))
        })
    }

    /// Records a scaffold's row and its `scaffold.landed` or `scaffold.failed` event.
    fn record_scaffold(&self, board_id: &str, out: &ScaffoldOut) -> Result<()> {
        let ops = json!({ "ops": out.ops, "commit": out.commit, "base": out.base });
        let frozen = serde_json::to_string(&out.frozen).expect("strings serialize");
        self.tx(|tx| {
            let now = clock::iso(Service::now(tx)?);
            let landed = (out.status == Status::Landed).then(|| now.clone());
            tx.execute(
                "INSERT INTO scaffolds (board_id, plan_hash, ops_json, frozen_json, status,
                 created_at, landed_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                rusqlite::params![
                    board_id,
                    out.plan_hash,
                    ops.to_string(),
                    frozen,
                    out.status.as_str(),
                    now,
                    landed
                ],
            )?;
            let (ev, data) = match out.status {
                Status::Landed => (
                    EventType::ScaffoldLanded,
                    json!({
                        "planHash": out.plan_hash, "commit": out.commit, "target": out.target,
                        "base": out.base, "ops": out.ops.len(), "frozen": out.frozen,
                    }),
                ),
                Status::Failed => (
                    EventType::ScaffoldFailed,
                    json!({
                        "planHash": out.plan_hash, "stage": out.stage, "tail": out.tail,
                        "target": out.target, "base": out.base,
                    }),
                ),
                _ => return Ok(()),
            };
            Service::event(tx, board_id, ev, data, None, None)?;
            Ok(())
        })
    }

    /// The paths a landed scaffold of `board_id` froze (empty when none landed).
    pub fn scaffold_frozen(&self, board_id: &str) -> Result<Vec<String>> {
        self.read(|c| {
            let json: Option<String> = c
                .query_row(
                    "SELECT frozen_json FROM scaffolds WHERE board_id = ?1 AND status = 'landed'
                     ORDER BY id DESC LIMIT 1",
                    [board_id],
                    |r| r.get(0),
                )
                .ok();
            Ok(json
                .and_then(|j| serde_json::from_str(&j).ok())
                .unwrap_or_default())
        })
    }

    /// The ops of the landed scaffold of `board_id`, when one landed.
    pub fn scaffold_ops(&self, board_id: &str) -> Result<Vec<OpOut>> {
        self.read(|c| {
            let json: Option<String> = c
                .query_row(
                    "SELECT ops_json FROM scaffolds WHERE board_id = ?1 AND status = 'landed'
                     ORDER BY id DESC LIMIT 1",
                    [board_id],
                    |r| r.get(0),
                )
                .ok();
            let Some(v) = json.and_then(|j| serde_json::from_str::<Value>(&j).ok()) else {
                return Ok(Vec::new());
            };
            let ops = v
                .get("ops")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            Ok(ops
                .iter()
                .filter_map(|o| {
                    let s = |k: &str| o.get(k).and_then(Value::as_str);
                    Some(OpOut {
                        path: s("path")?.to_owned(),
                        kind: static_kind(s("kind")?),
                        role: static_role(s("role")?),
                        owner: s("owner").map(str::to_owned),
                    })
                })
                .collect())
        })
    }

    /// Takes the compile-only edges of `plan` off board `id`, whose scaffold's stubs are on the
    /// target. Only tasks not yet claimed change. The keys of the unblocked `task -> dependency`.
    fn drop_stubbed_edges(&self, id: &str, plan: &PlanFile) -> Result<Vec<String>> {
        let edges = compile_only_edges(plan, cfg!(windows));
        if edges.is_empty() {
            return Ok(Vec::new());
        }
        let tasks = self.show(id)?.tasks;
        let mut ops = Vec::new();
        let mut dropped = Vec::new();
        for t in &tasks {
            if !matches!(t.status, TaskStatus::Pending | TaskStatus::Ready) {
                continue;
            }
            let gone: Vec<&str> = edges
                .iter()
                .filter(|(i, _)| plan.tasks[*i].key == t.key)
                .map(|(_, d)| plan.tasks[*d].key.as_str())
                .collect();
            let mut kept = t.depends_on.clone();
            for d in tasks.iter().filter(|d| gone.contains(&d.key.as_str())) {
                if kept.contains(&d.id) {
                    kept.retain(|k| *k != d.id);
                    dropped.push(format!("{} -> {}", t.key, d.key));
                }
            }
            if kept.len() < t.depends_on.len() {
                ops.push(EditOp::Update(Update {
                    task_id: t.id.clone(),
                    depends_on: Some(kept),
                    ..Update::default()
                }));
            }
        }
        if !ops.is_empty() {
            self.edit(id, &ops)?;
        }
        Ok(dropped)
    }

    /// Lands the scaffold of `plan` on `cx.target` (see the module docs). Never moves the
    /// target on a failure; the outcome says which stage failed. Errors only when the store
    /// cannot be read or written.
    pub fn land_scaffold(&self, cx: &LandCx<'_>, plan: &PlanFile) -> Result<ScaffoldOut> {
        let hash = plan_hash(plan);
        let mut out = ScaffoldOut {
            status: Status::Failed,
            plan_hash: hash.clone(),
            board_id: cx.board_id.map(str::to_owned),
            target: cx.target.to_owned(),
            base: String::new(),
            ops: Vec::new(),
            frozen: Vec::new(),
            commit: None,
            stage: None,
            tail: None,
            unblocked: Vec::new(),
        };
        let repo_root = match cx.board_id {
            Some(b) => self.get_board(b)?.map(|b| b.repo_root),
            None => None,
        };
        let prior = match &repo_root {
            Some(r) => self.landed_row(r, &hash)?,
            None => None,
        };
        if let Some((_, commit)) = prior {
            out.status = Status::Unchanged;
            out.commit = commit;
            return self.unblock(cx, plan, out);
        }
        if let Some(sha) = landed_commit(cx.git, cx.target, &hash) {
            out.status = Status::Unchanged;
            out.commit = Some(sha);
            return self.unblock(cx, plan, out);
        }
        match self.land_inner(cx, plan, &mut out) {
            Ok(()) => {}
            Err(f) => {
                out.status = Status::Failed;
                out.commit = None;
                out.stage = Some(f.stage.to_owned());
                out.tail = Some(f.tail);
            }
        }
        if let Some(b) = cx.board_id
            && out.status != Status::Unchanged
        {
            self.record_scaffold(b, &out)?;
        }
        self.unblock(cx, plan, out)
    }

    /// Drops the board's stubbed edges when the scaffold of `out` is on the target.
    fn unblock(
        &self,
        cx: &LandCx<'_>,
        plan: &PlanFile,
        mut out: ScaffoldOut,
    ) -> Result<ScaffoldOut> {
        if let Some(b) = cx.board_id
            && matches!(out.status, Status::Landed | Status::Unchanged)
        {
            out.unblocked = self.drop_stubbed_edges(b, plan)?;
        }
        Ok(out)
    }

    fn land_inner(
        &self,
        cx: &LandCx<'_>,
        plan: &PlanFile,
        out: &mut ScaffoldOut,
    ) -> std::result::Result<(), Fail> {
        let git = cx.git;
        let base = commit_of(git, cx.target).map_err(|e| fail("generate", e.message))?;
        out.base = base.clone();
        let files: BTreeSet<String> = files_at(git, &base)
            .map_err(|e| fail("generate", e.message))?
            .into_iter()
            .collect();
        let read = |p: &str| read_at(git, &base, p);
        let repo = RepoView {
            files: files.iter().cloned().collect(),
        };
        let sp =
            scaffold::generate(plan, &repo, &read).map_err(|e| fail("generate", e.to_string()))?;
        out.ops = sp.ops.iter().map(OpOut::of).collect();
        out.frozen = sp.frozen.clone();
        if sp.ops.is_empty() {
            out.status = Status::Empty;
            return Ok(());
        }
        if let Some(bad) = sp.ops.iter().find(|o| !safe_rel(&o.path)) {
            return Err(fail(
                "generate",
                format!("op path outside the repo: {}", bad.path),
            ));
        }
        // The files the ops touch, before and after.
        let touched: BTreeSet<&str> = sp.ops.iter().map(|o| o.path.as_str()).collect();
        let before: BTreeMap<String, String> = touched
            .iter()
            .filter(|p| files.contains(**p))
            .map(|p| ((*p).to_owned(), read(p).unwrap_or_default()))
            .collect();
        let after = ops::apply(&before, &sp.ops);
        let created: Vec<String> = sp
            .ops
            .iter()
            .filter(|o| o.kind == OpKind::Create && !files.contains(&o.path))
            .map(|o| o.path.clone())
            .collect();
        let mut all = files.clone();
        all.extend(created.iter().cloned());
        let orphan = orphans(&all, &after, &created, &read);
        if !orphan.is_empty() {
            return Err(fail(
                "orphan",
                format!(
                    "SCAFFOLD_ORPHAN: no `mod` chain from a crate root reaches {}",
                    orphan.join(", ")
                ),
            ));
        }
        let (go_paths, rust_paths): (Vec<String>, Vec<String>) = touched
            .iter()
            .map(|p| (*p).to_owned())
            .partition(|p| p.ends_with(".go"));
        let checks = Checks {
            rust: !rust_paths.is_empty(),
            packages: affected_packages(&all, &rust_paths, git, &base),
            go_modules: go_paths
                .iter()
                .filter_map(|p| go::module_of(&all, p).map(str::to_owned))
                .collect(),
        };

        let main = main_worktree(git).map_err(|e| fail("worktree", e.message))?;
        ensure_excluded(git, &[format!("/{WORKTREES_DIR}/")])
            .map_err(|e| fail("worktree", e.message))?;
        let short: String = out.plan_hash.chars().take(12).collect();
        let dir = main.join(WORKTREES_DIR).join(format!(".scaffold-{short}"));
        if dir.exists() {
            let _ = worktree::remove(git, &dir, true);
            let _ = std::fs::remove_dir_all(&dir);
        }
        let _ = git.run_admin(&["worktree", "prune"]);
        worktree::add_detached(git, &dir, &base).map_err(|e| fail("worktree", e.to_string()))?;
        let r = build_and_commit(cx, &dir, &main, &after, &checks, out);
        let _ = worktree::remove(git, &dir, true);
        let sha = r?;
        match advance(git, cx.target, &base, &sha) {
            Ok(_) => {
                out.status = Status::Landed;
                out.commit = Some(sha);
                Ok(())
            }
            Err(AdvanceError::Moved | AdvanceError::TargetMovedInWorktree) => Err(fail(
                "advance",
                format!("the target {} moved since {base}", cx.target),
            )),
            Err(e) => Err(fail("advance", e.to_string())),
        }
    }
}

fn static_kind(s: &str) -> &'static str {
    match s {
        "create" => "create",
        "replace" => "replace",
        _ => "append",
    }
}

fn static_role(s: &str) -> &'static str {
    match s {
        "test" => "test",
        "module" => "module",
        "manifest" => "manifest",
        _ => "source",
    }
}

/// What the written files call for.
struct Checks {
    rust: bool,
    /// The Cargo packages clippy lints; all when `None`.
    packages: Option<Vec<String>>,
    /// The touched Go module directories, `""` for the root.
    go_modules: BTreeSet<String>,
}

/// Writes `after` into the worktree at `dir`, checks, lints and commits it. The commit's sha.
fn build_and_commit(
    cx: &LandCx<'_>,
    dir: &Path,
    main: &Path,
    after: &BTreeMap<String, String>,
    checks: &Checks,
    out: &ScaffoldOut,
) -> std::result::Result<String, Fail> {
    for (rel, text) in after {
        let p: PathBuf = dir.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).map_err(|e| fail("write", format!("{rel}: {e}")))?;
        }
        std::fs::write(&p, text.replace("\r\n", "\n"))
            .map_err(|e| fail("write", format!("{rel}: {e}")))?;
    }
    let words = |w: &[&str]| w.iter().map(|w| (*w).to_owned()).collect::<Vec<String>>();
    let stage = |name, argv: &[String], at: &Path| run_stage(name, argv, at, main, cx.timeout);
    match &cx.check {
        Some(check) => stage("check", check, dir)?,
        None => {
            if checks.rust {
                stage("check", &words(&["cargo", "check", "--all-targets"]), dir)?;
            }
            for m in &checks.go_modules {
                stage("check", &words(&["go", "build", "./..."]), &dir.join(m))?;
            }
        }
    }
    if checks.rust {
        let mut clippy = words(&["cargo", "clippy", "--all-targets"]);
        for p in checks.packages.as_deref().unwrap_or_default() {
            clippy.extend(["-p".to_owned(), p.clone()]);
        }
        clippy.extend(words(&["--", "-D", "warnings"]));
        stage("clippy", &clippy, dir)?;
    }
    for m in &checks.go_modules {
        stage("vet", &words(&["go", "vet", "./..."]), &dir.join(m))?;
    }

    let wg = Git::new(dir);
    let board = out.board_id.as_deref().unwrap_or(NO_BOARD);
    let msg = format!(
        "chore(scaffold): {board}\n\nContract items, stubs, mod lines and placeholder tests from the plan's interfaces.spec.\n\n{TRAILER}: {board} {}\n",
        out.plan_hash
    );
    // Only the files the ops wrote: a check may leave a lock file or build output behind.
    let mut add: Vec<&str> = vec!["add", "--"];
    add.extend(after.keys().map(String::as_str));
    wg.run(&add).map_err(|e| fail("commit", e.to_string()))?;
    wg.run(&["commit", "-q", "-m", &msg])
        .map_err(|e| fail("commit", e.to_string()))?;
    let sha = wg
        .run(&["rev-parse", "HEAD"])
        .map_err(|e| fail("commit", e.to_string()))?
        .text()
        .trim()
        .to_owned();
    Ok(sha)
}

/// The scaffold timeout: the verify default.
pub const DEFAULT_TIMEOUT: Duration = DEFAULT_VERIFY_TIMEOUT;

/// What a scaffold marker left in a worktree is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MarkerKind {
    /// `todo!("thrust-scaffold:<key>")`, in Go `panic("not implemented: <key>") //
    /// thrust-scaffold`: a stub to fill in.
    Stub,
    /// `#[ignore = "thrust-scaffold:<key>:<criterion>"]`, in Go
    /// `t.Skip("thrust-scaffold:<key>:<criterion>")`: a placeholder test to write and
    /// un-ignore.
    Placeholder { criterion: String },
    /// `#[allow(dead_code)] // thrust-scaffold` in a file the task implements.
    Allow,
}

/// One scaffold marker of a task: where it is and what it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Marker {
    pub path: String,
    /// 1-based.
    pub line: u32,
    pub kind: MarkerKind,
}

impl Marker {
    /// `path:line (stub)`, `path:line (placeholder c1)` or `path:line (allow marker)`.
    pub fn describe(&self) -> String {
        let what = match &self.kind {
            MarkerKind::Stub => "stub".to_owned(),
            MarkerKind::Placeholder { criterion } => format!("placeholder test {criterion}"),
            MarkerKind::Allow => "allow marker".to_owned(),
        };
        format!("{}:{} ({what})", self.path, self.line)
    }
}

/// The key a fix task stands in for: `a` for `a-fix-2`, else `key` itself.
pub fn root_key(key: &str) -> &str {
    match key.rsplit_once("-fix-") {
        Some((root, n))
            if !root.is_empty() && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) =>
        {
            root_key(root)
        }
        _ => key,
    }
}

/// The files `task` implements: the `at` of each `interfaces.spec` entry whose implementer is
/// it (or, for a fix, the task it stands in for).
pub fn implemented_files(task: &thrust_core::plan::PlannedTask) -> Vec<String> {
    let mut out: Vec<String> = task
        .interface_spec()
        .into_iter()
        .filter(|s| {
            s.implementer
                .as_deref()
                .is_some_and(|i| i == task.key || i == root_key(&task.key))
        })
        .filter_map(|s| s.at.map(|a| a.replace('\\', "/")))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The markers of task `key` in `git grep -z -n` output (`path\0line\0text` per line): its own
/// stubs and placeholders, and allow markers in `own_files` or on one of its stubs.
pub fn parse_markers(grep: &str, key: &str, own_files: &[String]) -> Vec<Marker> {
    let stub = format!("\"{}:{key}\")", rust::MARKER);
    let placeholder = format!("#[ignore = \"{}:{key}:", rust::MARKER);
    let allow = format!("// {}", rust::MARKER);
    let go_stub = format!("panic(\"{}\")", go::stub_message(key));
    let go_placeholder = format!("t.Skip(\"{}:{key}:", rust::MARKER);
    let mut out = Vec::new();
    let mut allows = Vec::new();
    for rec in grep.lines() {
        let mut f = rec.splitn(3, '\0');
        let (Some(path), Some(line), Some(text)) = (f.next(), f.next(), f.next()) else {
            continue;
        };
        let Ok(line) = line.parse::<u32>() else {
            continue;
        };
        let t = text.trim();
        let path = path.replace('\\', "/");
        let is_go = path.ends_with(".go");
        if (t.contains("todo!(") && t.contains(&stub)) || (is_go && t.contains(&go_stub)) {
            out.push(Marker {
                path,
                line,
                kind: MarkerKind::Stub,
            });
        } else if let Some(rest) = t
            .strip_prefix(&placeholder)
            .or_else(|| t.strip_prefix(&go_placeholder).filter(|_| is_go))
        {
            let criterion = rest.split('"').next().unwrap_or_default().to_owned();
            out.push(Marker {
                path,
                line,
                kind: MarkerKind::Placeholder { criterion },
            });
        } else if t.starts_with("#[allow(") && t.ends_with(&allow) {
            allows.push(Marker {
                path,
                line,
                kind: MarkerKind::Allow,
            });
        }
    }
    // A stub's allow marker sits two lines above its `todo!` (the attribute, the fn head).
    let stubs: BTreeSet<(String, u32)> = out
        .iter()
        .filter(|m| m.kind == MarkerKind::Stub)
        .map(|m| (m.path.clone(), m.line))
        .collect();
    out.extend(
        allows.into_iter().filter(|m| {
            own_files.contains(&m.path) || stubs.contains(&(m.path.clone(), m.line + 2))
        }),
    );
    out
}

/// The scaffold markers of task `key` left in the worktree at `dir` (tracked and untracked
/// Rust and Go files). `Err` when git cannot search it.
pub fn markers(
    dir: &Path,
    key: &str,
    own_files: &[String],
) -> std::result::Result<Vec<Marker>, String> {
    let grep = Git::new(dir).run(&[
        "grep",
        "-z",
        "-n",
        "-I",
        "--untracked",
        "-F",
        "-e",
        rust::MARKER,
        // A Go stub stays one when its marker comment is gone.
        "-e",
        "panic(\"not implemented: ",
        "--",
        "*.rs",
        "*.go",
    ]);
    match grep {
        Ok(o) => {
            // `-z` ends each field with NUL; records stay one per line.
            let text = String::from_utf8_lossy(&o.stdout).into_owned();
            Ok(parse_markers(&text, key, own_files))
        }
        Err(thrust_git::GitError::Failed { code: Some(1), .. }) => Ok(Vec::new()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `git grep -z -n` records from `(path, line, text)`.
    fn records(recs: &[(&str, u32, &str)]) -> String {
        recs.iter()
            .map(|(p, l, t)| format!("{p}\0{l}\0{t}\n"))
            .collect()
    }

    #[test]
    fn go_markers_are_the_tasks_own() {
        let grep = records(&[
            (
                "redis/a.go",
                4,
                "\tpanic(\"not implemented: core\") // thrust-scaffold",
            ),
            ("redis/b.go", 2, "\tpanic(\"not implemented: core\")"),
            (
                "redis/a.go",
                8,
                "\tpanic(\"not implemented: core-2\") // thrust-scaffold",
            ),
            (
                "redis/core_scaffold_test.go",
                6,
                "\tt.Skip(\"thrust-scaffold:core:c1\")",
            ),
            (
                "redis/core_scaffold_test.go",
                10,
                "\tt.Skip(\"thrust-scaffold:corex:c1\")",
            ),
        ]);
        let got: Vec<String> = parse_markers(&grep, "core", &[])
            .iter()
            .map(Marker::describe)
            .collect();
        assert_eq!(
            got,
            [
                "redis/a.go:4 (stub)",
                "redis/b.go:2 (stub)",
                "redis/core_scaffold_test.go:6 (placeholder test c1)",
            ]
        );
    }

    #[test]
    fn markers_are_the_tasks_own() {
        let grep = records(&[
            ("src/route.rs", 3, "    todo!(\"thrust-scaffold:router\")"),
            ("src/route.rs", 1, "#[allow(dead_code)] // thrust-scaffold"),
            ("src/route.rs", 7, "#[allow(dead_code)] // thrust-scaffold"),
            ("src/other.rs", 4, "    todo!(\"thrust-scaffold:router-2\")"),
            ("src/other.rs", 1, "#[allow(dead_code)] // thrust-scaffold"),
            (
                "tests/route.rs",
                2,
                "#[ignore = \"thrust-scaffold:router:c1\"]",
            ),
            (
                "tests/route.rs",
                7,
                "#[ignore = \"thrust-scaffold:routerx:c1\"]",
            ),
        ]);
        let m = parse_markers(&grep, "router", &[]);
        let got: Vec<String> = m.iter().map(Marker::describe).collect();
        assert_eq!(
            got,
            [
                "src/route.rs:3 (stub)",
                "tests/route.rs:2 (placeholder test c1)",
                "src/route.rs:1 (allow marker)",
            ]
        );
        // An allow marker in a file the task implements counts without a stub left.
        let m = parse_markers(
            &records(&[("src/other.rs", 1, "#[allow(dead_code)] // thrust-scaffold")]),
            "router",
            &["src/other.rs".to_owned()],
        );
        assert_eq!(m.len(), 1);
    }
}
