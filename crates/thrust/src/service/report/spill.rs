//! Scope spillover in `board report`: how often a task's work went outside the write scope it was
//! given. Three signals, all recorded already; `docs/measurement.md` defines each number.
//!
//! - **refusals**: a call the PreToolUse gate denied as "outside the writeScope of task <id>", from
//!   the refusal record (`gate-refusals.jsonl` beside the DB, what `thrust gate refusals` groups).
//!   The one source outside the store.
//! - **proposals**: a task proposal from a held task that cites entries the task's own scope does
//!   not cover: a follow-up task (`add`), or the task's own scope update (`update`; an accepted
//!   one is the widening below).
//! - **widenings**: a running task whose scope grew after it started (`widened` in `board.edited`
//!   events: `task update --scope`, `board edit`, a granted scope request). `task amend` only adds
//!   a note and is not one.
//!
//! The scope request path is covered without a signal of its own: a request that was granted is a
//! widening, and one that was not follows the refusal of the write it asked for.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;
use thrust_core::scope::{Scope, to_repo_path};
use thrust_store::{Conn, EventType};

use super::{Result, Task, r2};
use crate::hooks::refusals::{self, Kind};
use crate::service::learned::{refused_path, refused_task};
use crate::service::scope::main_checkout;

/// Most paths on the board's list, and on one task's.
const TOP_PATHS: usize = 10;
const TASK_PATHS: usize = 5;

/// How often the board's tasks went outside their write scope.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Spillover {
    /// Tasks that started (or have an event): the denominator of `rate`.
    pub tasks: usize,
    /// Of those, tasks with at least one event.
    pub affected: usize,
    /// Gate refusals of a write outside the task's scope.
    pub refusals: usize,
    /// Proposals citing entries outside the proposer's scope.
    pub proposals: usize,
    /// Scope widenings of a running task.
    pub widenings: usize,
    /// The three summed.
    pub total: usize,
    /// `total / tasks`; `None` without started tasks.
    pub rate: Option<f64>,
    /// The most cited paths over all three, most first.
    pub top_paths: Vec<SpillPath>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpillPath {
    /// Repo-relative with `/`, or the glob a widening or proposal named: untrusted text.
    pub path: String,
    pub count: usize,
    /// Tasks that cited it.
    pub tasks: usize,
}

/// One task's spillover; `None` on the task report for a task that never started.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskSpill {
    pub refusals: usize,
    pub proposals: usize,
    pub widenings: usize,
    pub total: usize,
    /// Its most cited paths: untrusted text.
    pub paths: Vec<String>,
}

/// A denied call that named the task whose write scope it was outside.
struct Refused {
    task_id: String,
    tool: String,
    input: String,
    reason: String,
}

struct Widened {
    key: String,
    added: Vec<String>,
}

/// A proposal of a held task, with the scope it cites.
struct Proposed {
    task_id: String,
    scope: Vec<String>,
}

/// What the board's store and refusal record say about its tasks going outside their scopes.
#[derive(Default)]
pub(super) struct SpillInputs {
    refused: Vec<Refused>,
    widened: Vec<Widened>,
    proposed: Vec<Proposed>,
    /// The repo's main checkout, to make refused paths repo-relative.
    toplevel: Option<PathBuf>,
}

/// `db`'s refusal record is read whole and filtered to the board's tasks later (the reason names
/// the task by id), so a board never sees another board's refusals.
pub(super) fn load(c: &Conn, board_id: &str, repo_root: &str, db: &Path) -> Result<SpillInputs> {
    let mut inp = SpillInputs {
        toplevel: main_checkout(repo_root),
        ..SpillInputs::default()
    };
    for r in refusals::read(db) {
        if r.kind != Kind::Denied {
            continue;
        }
        if let Some(id) = refused_task(&r.reason) {
            inp.refused.push(Refused {
                task_id: id.to_owned(),
                tool: r.tool,
                input: r.input,
                reason: r.reason,
            });
        }
    }

    let mut st =
        c.prepare("SELECT data_json FROM events WHERE board_id = ?1 AND type = ?2 ORDER BY seq")?;
    let rows = st.query_map([board_id, EventType::BoardEdited.as_str()], |r| {
        r.get::<_, String>(0)
    })?;
    for row in rows {
        let v: Value = serde_json::from_str(&row?).unwrap_or(Value::Null);
        for w in v
            .get("widened")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(key) = w.get("task").and_then(Value::as_str) else {
                continue;
            };
            inp.widened.push(Widened {
                key: key.to_owned(),
                added: strings(w.get("added")),
            });
        }
    }

    // A worker's follow-up task, or its own scope update; another task's update is the
    // planner's business, and an accepted one shows above as a widening.
    let mut st = c.prepare(
        "SELECT proposed_from_task, write_scope_json FROM task_proposals
         WHERE board_id = ?1 AND proposed_from_task IS NOT NULL AND write_scope_json IS NOT NULL
           AND (op = 'add' OR (task_id = proposed_from_task AND status <> 'accepted'))",
    )?;
    let rows = st.query_map([board_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (task_id, scope) = row?;
        let scope: Value = serde_json::from_str(&scope).unwrap_or(Value::Null);
        inp.proposed.push(Proposed {
            task_id,
            scope: strings(Some(&scope)),
        });
    }
    Ok(inp)
}

fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

/// The repo-relative file a refusal was about, when it can be told. An edit tool's input is the
/// file; a shell command's is a command, so its file comes from the `--path <file> --kind` hint of
/// the reason (absent when the reason was cut short).
fn refused_file(r: &Refused, worktree: Option<&str>, toplevel: Option<&Path>) -> Option<String> {
    if matches!(r.tool.as_str(), "Bash" | "PowerShell") {
        let mut words = r.reason.split_once("--path ")?.1.split_whitespace();
        let file = words.next()?;
        return (words.next() == Some("--kind")).then(|| file.to_owned());
    }
    refused_path(&r.input, worktree, toplevel.unwrap_or(Path::new("")))
}

/// Whether `entry` of a proposed scope reaches past `scope` (the task's, as `listed`): not one of
/// its globs, and for a plain path, not matched by it. A glob it does not list counts as outside.
fn outside_scope(scope: Option<&Scope>, listed: &[String], entry: &str) -> bool {
    if listed.iter().any(|g| g == entry) {
        return false;
    }
    if entry.contains(['*', '?', '[', '{']) {
        return true;
    }
    !to_repo_path(entry)
        .ok()
        .zip(scope)
        .is_some_and(|(p, s)| s.matches(&p))
}

#[derive(Default)]
struct Acc {
    refusals: usize,
    proposals: usize,
    widenings: usize,
    paths: BTreeMap<String, usize>,
}

impl Acc {
    fn cite(&mut self, path: impl Into<String>) {
        *self.paths.entry(path.into()).or_default() += 1;
    }

    fn total(&self) -> usize {
        self.refusals + self.proposals + self.widenings
    }
}

/// The board's spillover, plus each task's own: `None` for a task that never started (`started`
/// says which did) and has no event. Fix tasks count like any other.
pub(super) fn spillover(
    tasks: &[Task],
    started: &[bool],
    inp: &SpillInputs,
    fold: bool,
) -> (Spillover, Vec<Option<TaskSpill>>) {
    let mut accs: Vec<Acc> = tasks.iter().map(|_| Acc::default()).collect();
    for r in &inp.refused {
        let Some(i) = tasks.iter().position(|t| t.id == r.task_id) else {
            continue;
        };
        accs[i].refusals += 1;
        let worktree = tasks[i].review_worktree.as_deref();
        if let Some(file) = refused_file(r, worktree, inp.toplevel.as_deref()) {
            accs[i].cite(file);
        }
    }
    for w in &inp.widened {
        let Some(i) = tasks.iter().position(|t| t.key == w.key) else {
            continue;
        };
        accs[i].widenings += 1;
        for g in &w.added {
            accs[i].cite(g.as_str());
        }
    }
    for p in &inp.proposed {
        let Some(i) = tasks.iter().position(|t| t.id == p.task_id) else {
            continue;
        };
        let t = &tasks[i];
        let scope = Scope::parse(&t.write_scope, fold).ok();
        let outside: Vec<&String> = p
            .scope
            .iter()
            .filter(|g| outside_scope(scope.as_ref(), &t.write_scope, g))
            .collect();
        if outside.is_empty() {
            continue;
        }
        accs[i].proposals += 1;
        for g in outside {
            accs[i].cite(g.as_str());
        }
    }

    let mut board = Spillover::default();
    let mut by_path: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    let mut per_task = Vec::with_capacity(tasks.len());
    for (acc, started) in accs.iter().zip(started) {
        if !started && acc.total() == 0 {
            per_task.push(None);
            continue;
        }
        board.tasks += 1;
        board.affected += usize::from(acc.total() > 0);
        board.refusals += acc.refusals;
        board.proposals += acc.proposals;
        board.widenings += acc.widenings;
        for (path, n) in &acc.paths {
            let e = by_path.entry(path).or_default();
            e.0 += n;
            e.1 += 1;
        }
        per_task.push(Some(TaskSpill {
            refusals: acc.refusals,
            proposals: acc.proposals,
            widenings: acc.widenings,
            total: acc.total(),
            paths: ranked(&acc.paths)
                .into_iter()
                .take(TASK_PATHS)
                .map(|(p, _)| p.to_owned())
                .collect(),
        }));
    }
    board.total = board.refusals + board.proposals + board.widenings;
    board.rate = (board.tasks > 0).then(|| r2(board.total as f64 / board.tasks as f64));
    let mut top: Vec<SpillPath> = by_path
        .into_iter()
        .map(|(path, (count, tasks))| SpillPath {
            path: path.to_owned(),
            count,
            tasks,
        })
        .collect();
    top.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.path.cmp(&b.path)));
    top.truncate(TOP_PATHS);
    board.top_paths = top;
    (board, per_task)
}

/// Paths by citations, most first, ties by path.
fn ranked(paths: &BTreeMap<String, usize>) -> Vec<(&str, usize)> {
    let mut v: Vec<(&str, usize)> = paths.iter().map(|(p, n)| (p.as_str(), *n)).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope(globs: &[&str]) -> (Vec<String>, Scope) {
        let listed: Vec<String> = globs.iter().map(|g| (*g).to_owned()).collect();
        let s = Scope::parse(&listed, false).unwrap();
        (listed, s)
    }

    #[test]
    fn a_proposal_entry_is_outside_unless_listed_or_matched() {
        let (listed, s) = scope(&["src/a/**", "docs/x.md"]);
        let out = |e: &str| outside_scope(Some(&s), &listed, e);
        assert!(!out("src/a/**"), "listed");
        assert!(!out("docs/x.md"), "listed");
        assert!(!out("src/a/b/c.rs"), "a plain path the scope matches");
        assert!(out("src/b/c.rs"), "a plain path it does not");
        assert!(out("src/b/**"), "a glob it does not list");
        assert!(out("src/a/b/**"), "a glob counts as outside unless listed");
        assert!(
            outside_scope(None, &listed, "src/a/b.rs"),
            "no readable scope"
        );
    }

    #[test]
    fn a_shell_refusal_names_its_file_only_when_the_hint_is_whole() {
        let refused = |tool: &str, input: &str, reason: &str| Refused {
            task_id: "t".into(),
            tool: tool.into(),
            input: input.into(),
            reason: reason.into(),
        };
        let whole = "thrust gate: x is outside the writeScope of task t (a/**). To write it, ask for it: `thrust task scope-request t --path src/x.rs --kind mechanical|additive`";
        let cut = "thrust gate: x is outside the writeScope of task t (a/**). To write it, ask for it: `thrust task scope-request t --path src/x.r";
        assert_eq!(
            refused_file(&refused("Bash", "echo > x", whole), None, None).as_deref(),
            Some("src/x.rs")
        );
        assert_eq!(
            refused_file(&refused("Bash", "echo > x", cut), None, None),
            None
        );
        let edit = refused("Edit", "C:\\r\\.thrust\\worktrees\\w1\\src\\y.rs", whole);
        assert_eq!(
            refused_file(&edit, None, None).as_deref(),
            Some("src/y.rs"),
            "past the worktrees segment"
        );
        let edit = refused("Edit", "C:\\r\\src\\y.rs", whole);
        assert_eq!(
            refused_file(&edit, None, Some(Path::new("C:/r"))).as_deref(),
            Some("src/y.rs")
        );
    }
}
