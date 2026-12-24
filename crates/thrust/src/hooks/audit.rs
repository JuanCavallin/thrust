//! The audit around a contained call ([`crate::gate::Decision::Contained`], ADR 0001 T2): a
//! snapshot of the worktree before the call, a comparison after it (and once more when the
//! session stops), so a command the gate could not read is judged by what it actually wrote.
//!
//! [`before`] keeps `git status --porcelain=v2 -z` (untracked files included) and HEAD in the
//! `meta` table, keyed by the session and the call's `tool_use_id`. [`after`] (PostToolUse and
//! PostToolUseFailure) compares the worktree with it: every path the call newly changed
//! outside the task's writeScope and scratch is restored from HEAD, or deleted when it is new,
//! and named back to the model with the way to ask for the scope; a `gate_runs` row (`clean` or
//! `strike`, keyed by [`crate::gate::rules::shape`]) records the run. What was changed before
//! the call is never touched, unless the call changed it again: [`before`] fingerprints the
//! paths that were dirty and out of scope ([`tiers::fingerprints`]; no other file is read) and
//! [`finish`] treats one whose content differs afterwards as newly changed. A subagent's
//! sub-scope is never grounds for a revert.
//! [`at_stop`] finishes the audit of calls whose PostToolUse never came and blocks the stop
//! while out-of-scope changes remain; `task done` refuses on the same check
//! ([`crate::gate::tiers::remaining`]).

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use thrust_core::scope::Scope;
use thrust_store::EventType;
use thrust_store::rusqlite::{self, OptionalExtension};

use crate::gate::shell::{self, Dialect};
use crate::gate::tiers::{self, Change};
use crate::gate::{self, GateCtx, rules};
use crate::hooks::refusals;
use crate::service::{BoardMode, Service};

/// The `meta` key prefix of a snapshot: `gate.audit:<session>:<tool_use_id>`.
const PREFIX: &str = "gate.audit:";

/// The event action a stop blocked by the audit records.
const STOP_ACTION: &str = "gate.audit.stop";

/// How many times a session's stop is blocked for the same task before it is let through.
const MAX_STOP_BLOCKS: i64 = 3;

fn key(session: &str, id: &str) -> String {
    format!("{PREFIX}{session}:{id}")
}

fn s(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Before a contained call: records what the worktree holds. `Err` keeps the call from running.
pub(super) fn before(
    svc: &Service<'_>,
    session: &str,
    input: &Value,
    ctx: &GateCtx,
) -> Result<(), String> {
    let id = input
        .get("tool_use_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or("the call has no tool_use_id to key its audit by")?;
    let (task, root) = gate::contained_task(ctx)?;
    let changes = tiers::status(&root)?;
    // A dirty path outside the scope stays the call's business if the call changes it again.
    let prints = tiers::fingerprints(
        &root,
        &tiers::out_of_scope(&changes, &task.task.write_scope, ctx.fold_case)?,
    );
    let snap = json!({
        "task": task.task.id,
        "repo": task.repo_key,
        "root": root.to_string_lossy(),
        "foldCase": ctx.fold_case,
        "head": tiers::head(&root),
        "tool": input.get("tool_name").and_then(Value::as_str).unwrap_or(""),
        "command": input
            .get("tool_input")
            .and_then(|t| t.get("command"))
            .and_then(Value::as_str)
            .unwrap_or(""),
        "changes": changes,
        "prints": prints,
    });
    let k = key(session, id);
    svc.tx(|tx| {
        tx.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
            rusqlite::params![k, snap.to_string()],
        )?;
        Ok(())
    })
    .map_err(s)
}

/// After a tool call: what a contained call wrote outside its task's scope, as context for the
/// model, or `None`.
pub(super) fn after(
    svc: &Service<'_>,
    session: &str,
    input: &Value,
    db: &Path,
    headless: bool,
) -> Result<Option<String>, String> {
    if !matches!(
        input.get("tool_name").and_then(Value::as_str),
        Some("Bash" | "PowerShell")
    ) {
        return Ok(None);
    }
    let Some(id) = input
        .get("tool_use_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    let k = key(session, id);
    let snap: Option<String> = svc
        .read(|c| {
            Ok(
                c.query_row("SELECT value FROM meta WHERE key = ?1", [&k], |r| r.get(0))
                    .optional()?,
            )
        })
        .map_err(s)?;
    let Some(snap) = snap else {
        return Ok(None);
    };
    let event = input
        .get("hook_event_name")
        .and_then(Value::as_str)
        .unwrap_or("PostToolUse");
    let r = finish(svc, session, id, &snap, event, db, headless);
    forget(svc, &k)?;
    r
}

/// When the session stops in `cwd`: why it may not stop yet (an unreviewed write outside the
/// scope), or `None`.
pub(super) fn at_stop(
    svc: &Service<'_>,
    session: &str,
    cwd: &Path,
    db: &Path,
    headless: bool,
) -> Result<Option<String>, String> {
    // Calls whose PostToolUse never came (an interrupted turn): finish their audit now.
    let prefix = format!("{PREFIX}{session}:");
    let pending: Vec<(String, String)> = svc
        .read(|c| {
            let mut st = c.prepare(
                "SELECT key, value FROM meta WHERE substr(key, 1, length(?1)) = ?1 ORDER BY key",
            )?;
            let rows = st
                .query_map([&prefix], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .map_err(s)?;
    let mut notes = Vec::new();
    for (k, v) in pending {
        let id = k[prefix.len()..].to_owned();
        let r = finish(svc, session, &id, &v, "Stop", db, headless);
        forget(svc, &k)?;
        if let Some(n) = r? {
            notes.push(n);
        }
    }

    let Some((wt, fold)) = gate::discover(cwd) else {
        return Ok(None);
    };
    let held = svc
        .read(|c| crate::service::held_by(c, session, None))
        .map_err(s)?;
    for t in held {
        let Some(board) = svc.get_board(&t.board_id).map_err(s)? else {
            continue;
        };
        let root = match t.review_worktree.as_deref().map(PathBuf::from) {
            Some(p) if board.mode == BoardMode::Worktree && p.is_dir() => p,
            _ => continue,
        };
        if !same_dir(&root, &wt.toplevel) || !tiers::contained_on(&root) {
            continue;
        }
        let left = tiers::remaining(&root, &t.write_scope, fold)?;
        if left.is_empty() {
            continue;
        }
        let blocks = stop_blocks(svc, session, &t.id)?;
        if blocks >= MAX_STOP_BLOCKS {
            continue;
        }
        svc.tx(|tx| {
            Service::event(
                tx,
                &t.board_id,
                EventType::Observed,
                json!({ "action": STOP_ACTION, "attempt": blocks + 1, "paths": left }),
                Some(&t.id),
                Some(session),
            )
        })
        .map_err(s)?;
        notes.push(format!(
            "thrust gate: changes outside the writeScope of task {id} ({shown}) remain in its worktree: {paths}. Revert them (restore a changed file from HEAD, delete a new one), or ask for each path: `thrust task scope-request {id} --path <path> --kind mechanical|additive|modifying|breaking --why \"<why>\"`; if neither is possible, `thrust task block {id} \"<why>\"`. `task done` is refused until they are gone.",
            id = t.id,
            shown = t.write_scope.join(", "),
            paths = shown_paths(&left),
        ));
        return Ok(Some(notes.join("\n")));
    }
    Ok(None)
}

fn same_dir(a: &Path, b: &Path) -> bool {
    let n = |p: &Path| {
        let s = gate::contain::strip_verbatim(p.to_path_buf())
            .display()
            .to_string()
            .replace('\\', "/");
        let s = s.trim_end_matches('/').to_owned();
        if cfg!(windows) { s.to_lowercase() } else { s }
    };
    n(a) == n(b)
}

fn stop_blocks(svc: &Service<'_>, session: &str, task: &str) -> Result<i64, String> {
    svc.read(|c| {
        Ok(c.query_row(
            "SELECT COUNT(*) FROM events WHERE type = ?1 AND session_id = ?2 AND task_id = ?3
               AND json_extract(data_json, '$.action') = ?4",
            rusqlite::params![EventType::Observed.as_str(), session, task, STOP_ACTION],
            |r| r.get(0),
        )?)
    })
    .map_err(s)
}

fn forget(svc: &Service<'_>, k: &str) -> Result<(), String> {
    svc.tx(|tx| {
        tx.execute("DELETE FROM meta WHERE key = ?1", [k])?;
        Ok(())
    })
    .map_err(s)
}

/// At most this many paths are named in a note; the rest are counted.
const SHOWN_PATHS: usize = 20;

fn shown_paths(paths: &[String]) -> String {
    let mut out: Vec<&str> = paths.iter().take(SHOWN_PATHS).map(String::as_str).collect();
    let more = paths.len().saturating_sub(SHOWN_PATHS);
    let more = (more > 0).then(|| format!("and {more} more"));
    if let Some(m) = &more {
        out.push(m);
    }
    out.join(", ")
}

/// The shape a run is recorded under: [`rules::shape_of_command`], or for a command it cannot
/// shape (several parts, a variable) `<programs>` and its programs, which no rule is made from.
fn shape_of(cmd: &str, dialect: Dialect, scope: &Scope, root: &Path) -> String {
    if let Ok(shape) = rules::shape_of_command(cmd, dialect, scope, root) {
        return shape;
    }
    let progs = shell::programs(cmd, dialect);
    if progs.is_empty() {
        "<unreadable>".to_owned()
    } else {
        format!("<programs> {}", progs.join(" | "))
    }
}

/// The audit of one snapshot: diff, revert, `gate_runs` row, note.
fn finish(
    svc: &Service<'_>,
    session: &str,
    tool_use_id: &str,
    snap: &str,
    event: &str,
    db: &Path,
    headless: bool,
) -> Result<Option<String>, String> {
    let snap: Value =
        serde_json::from_str(snap).map_err(|e| format!("unreadable audit snapshot: {e}"))?;
    let field = |k: &str| snap.get(k).and_then(Value::as_str).unwrap_or("");
    let task_id = field("task");
    let root = PathBuf::from(field("root"));
    let fold = snap
        .get("foldCase")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let before: Vec<Change> = serde_json::from_value(snap["changes"].clone())
        .map_err(|e| format!("unreadable audit snapshot: {e}"))?;
    let task = svc
        .get_task(task_id)
        .map_err(s)?
        .ok_or_else(|| format!("task {task_id} is gone"))?;
    if !root.is_dir() {
        return Err(format!("the worktree {} is gone", root.display()));
    }

    // Snapshots from before fingerprints existed have none: paths only, as they were.
    let prints: BTreeMap<String, String> = snap
        .get("prints")
        .and_then(|p| serde_json::from_value(p.clone()).ok())
        .unwrap_or_default();
    let seen: HashSet<&str> = before.iter().map(|c| c.path.as_str()).collect();
    let now = tiers::status(&root)?;
    // Paths dirty before whose content moved: read only those that were fingerprinted.
    let dirty: Vec<Change> = now
        .iter()
        .filter(|c| prints.contains_key(&c.path))
        .cloned()
        .collect();
    let again: HashSet<String> = tiers::fingerprints(&root, &dirty)
        .into_iter()
        .filter(|(p, h)| prints.get(p) != Some(h))
        .map(|(p, _)| p)
        .collect();
    let new: Vec<Change> = now
        .into_iter()
        .filter(|c| !seen.contains(c.path.as_str()) || again.contains(&c.path))
        .collect();
    let out = tiers::out_of_scope(&new, &task.write_scope, fold)?;
    let outset: HashSet<&str> = out.iter().map(|c| c.path.as_str()).collect();
    let kept: Vec<&str> = new
        .iter()
        .map(|c| c.path.as_str())
        .filter(|p| !outset.contains(p))
        .collect();
    // A commit made by the call: named, not undone.
    let head_before = snap.get("head").and_then(Value::as_str);
    let head_after = tiers::head(&root);
    let committed: Vec<String> = match (head_before, head_after.as_deref()) {
        (Some(a), Some(b)) if a != b => {
            tiers::out_of_scope(&tiers::committed(&root, a, b)?, &task.write_scope, fold)?
                .into_iter()
                .map(|c| c.path)
                .collect()
        }
        _ => Vec::new(),
    };
    let reverted = tiers::revert(&root, &out);
    let paths: Vec<String> = out.iter().map(|c| c.path.clone()).collect();
    let strike = !paths.is_empty() || !committed.is_empty() || reverted.is_err();

    let cmd = field("command");
    let dialect = if field("tool") == "PowerShell" {
        Dialect::PowerShell
    } else {
        Dialect::Bash
    };
    let scope = Scope::parse(&task.write_scope, fold).map_err(s)?;
    let shape = shape_of(cmd, dialect, &scope, &root);
    let detail = json!({
        "toolUseId": tool_use_id,
        "event": event,
        "reverted": paths,
        "kept": kept,
        "committed": committed,
        "revertError": reverted.as_ref().err(),
    });
    let repo = field("repo");
    let made = svc.tx(|tx| {
        let at = tx.now();
        tx.execute(
            "INSERT INTO gate_runs (repo_key, shape, tier, outcome, task_id, session_id, detail_json, at)
             VALUES (?1, ?2, 'T2', ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![
                repo,
                shape,
                if strike { "strike" } else { "clean" },
                task.id,
                session,
                detail.to_string(),
                at
            ],
        )?;
        Ok(rules::observe(tx, repo, &shape, &at)?)
    })
    .map_err(s)?;
    // A promoted or pinned shape goes to the refusal record (`thrust gate refusals`).
    if let Some(m) = &made {
        let kind = if m.verdict == "allow" {
            refusals::Kind::Promoted
        } else {
            refusals::Kind::Pinned
        };
        refusals::record(
            db,
            &refusals::Refusal::new(
                session,
                kind,
                headless,
                field("tool"),
                &json!({ "command": m.shape }),
                &m.line(),
                vec![task.key.clone()],
            ),
        );
    }

    if !strike {
        return Ok(None);
    }
    let id = &task.id;
    let shown = task.write_scope.join(", ");
    let mut note = Vec::new();
    if !paths.is_empty() {
        let done = match &reverted {
            Ok(()) => "they were reverted (restored from HEAD, or deleted when new)".to_owned(),
            Err(e) => format!("reverting them failed ({e}); revert them before `task done`"),
        };
        note.push(format!(
            "thrust gate: the contained command changed files outside the writeScope of task {id} ({shown}): {}; {done}.",
            shown_paths(&paths)
        ));
    }
    if !committed.is_empty() {
        note.push(format!(
            "thrust gate: the contained command committed files outside the writeScope of task {id} ({shown}): {}; undo that commit before `task done`.",
            shown_paths(&committed)
        ));
    }
    note.push(format!(
        "Write inside the scope; to change another path, ask for it: `thrust task scope-request {id} --path <path> --kind mechanical|additive|modifying|breaking --why \"<why>\"`."
    ));
    Ok(Some(note.join(" ")))
}
