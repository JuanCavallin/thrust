//! The failure ledger (schema v14): repeated error signatures across tasks, the evidence of
//! what resolved them, and which ones a worker should be told about. The pure rules are in
//! `thrust_core::failures`.
//!
//! [`ingest`] reads the repo's failure records since a cursor kept in `meta`:
//! - an owned gate red: the merge evidence a fix task was made from (`redSignature`, the
//!   [`classify::signature`](super::merge::classify::signature) of the verify output), with the
//!   task's failing test ids from `test_results`;
//! - an infra failure: merge evidence naming an infrastructure kind (`infra: <kind>`);
//! - a refusal: a contained call the T2 gate struck (`gate_runs`, `refusal: <shape>`).
//!
//! A signature is flaky when one of its failing tests both failed and passed within one gate
//! attempt anywhere in the repo, or the gate called the task's red flaky; a flaky signature is
//! never known. Then every landed task whose fix chain hit a gate-red signature gets a
//! resolution: the landed sha, the paths the landing changed (inside the task's scope when any
//! are) with their blobs then, and the failing tests that passed in its gate. Resolutions are
//! evidence only: nothing a session wrote goes into one.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;
use thrust_core::failures::{
    FailureEvent, FailureKind, KnownFailure, Resolution, is_known, resolution_holds,
};
use thrust_core::scope::{Scope, to_repo_path};
use thrust_git::Git;
use thrust_git::tree::blobs_at;
use thrust_store::rusqlite::{OptionalExtension, params};

use super::{Result, Service};

/// The `meta` key prefix of a repo's ingest cursor (`{"evidence":N,"gateRuns":N}`).
const CURSOR_KEY: &str = "failures.cursor:";
/// Paths kept in one resolution.
const MAX_PATHS: usize = 50;

/// Records one failure a task hit. Idempotent per (repo, signature, task): a second record
/// merges its tests in, keeps the flaky flag if either record had it and moves `at` to now (a
/// failure after the task was shown the signature counts as a failed reuse).
pub fn record_failure(svc: &Service<'_>, ev: &FailureEvent) -> Result<()> {
    svc.tx(|tx| {
        let now = tx.now();
        let old: Option<String> = tx
            .query_row(
                "SELECT tests_json FROM failure_signatures
                 WHERE repo_root = ?1 AND signature = ?2 AND task_id = ?3",
                (&ev.repo_root, &ev.signature, &ev.task_id),
                |r| r.get(0),
            )
            .optional()?;
        let mut tests: Vec<String> = old
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        for t in &ev.tests {
            if !tests.contains(t) {
                tests.push(t.clone());
            }
        }
        let tests_json = serde_json::to_string(&tests).unwrap_or_else(|_| "[]".into());
        tx.execute(
            "INSERT INTO failure_signatures
               (repo_root, signature, kind, task_id, board_id, tests_json, flaky, at)
             VALUES (?1, ?2, ?3, ?4, (SELECT board_id FROM tasks WHERE id = ?4), ?5, ?6, ?7)
             ON CONFLICT(repo_root, signature, task_id) DO UPDATE SET
               tests_json = excluded.tests_json, flaky = flaky OR excluded.flaky,
               at = excluded.at",
            (
                &ev.repo_root,
                &ev.signature,
                ev.kind.as_str(),
                &ev.task_id,
                &tests_json,
                ev.flaky,
                &now,
            ),
        )?;
        Ok(())
    })
}

/// Reads new gate-red, infra and refusal records of the repo into the ledger, then adds the
/// resolutions of landed tasks. Returns how many failure and resolution rows it wrote.
pub fn ingest(svc: &Service<'_>, repo_root: &str) -> Result<usize> {
    let mut n = svc.tx(|tx| {
        let key = format!("{CURSOR_KEY}{repo_root}");
        let cursor: Value = tx
            .query_row("SELECT value FROM meta WHERE key = ?1", [&key], |r| {
                r.get::<_, String>(0)
            })
            .optional()?
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let mut ev_at = cursor["evidence"].as_i64().unwrap_or(0);
        let mut runs_at = cursor["gateRuns"].as_i64().unwrap_or(0);
        let mut found: Vec<FailureEvent> = Vec::new();

        let mut st = tx.prepare(
            "SELECT e.id, e.task_id, e.data_json FROM evidence e
             JOIN tasks t ON t.id = e.task_id JOIN boards b ON b.id = t.board_id
             WHERE b.repo_root = ?1 AND e.kind = 'merge' AND e.ok = 0 AND e.id > ?2
             ORDER BY e.id",
        )?;
        let rows: Vec<(i64, String, String)> = st
            .query_map(params![repo_root, ev_at], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<std::result::Result<_, _>>()?;
        for (id, task_id, data) in rows {
            ev_at = ev_at.max(id);
            let v: Value = serde_json::from_str(&data).unwrap_or_default();
            let (kind, signature) = if let Some(sig) = v["redSignature"].as_str() {
                (FailureKind::GateRed, sig.to_owned())
            } else if let Some(k) = v["infra"].as_str() {
                (FailureKind::Infra, format!("infra: {k}"))
            } else {
                continue;
            };
            if signature.trim().is_empty() {
                continue;
            }
            let tests = if kind == FailureKind::GateRed {
                failing_tests(tx, &task_id)?
            } else {
                Vec::new()
            };
            let flaky = kind == FailureKind::GateRed && is_flaky(tx, &task_id, &tests)?;
            found.push(FailureEvent {
                repo_root: repo_root.to_owned(),
                kind,
                signature,
                task_id,
                tests,
                flaky,
            });
        }

        let mut st = tx.prepare(
            "SELECT id, task_id, shape FROM gate_runs
             WHERE repo_key = ?1 AND outcome = 'strike' AND id > ?2 ORDER BY id",
        )?;
        let rows: Vec<(i64, String, String)> = st
            .query_map(params![repo_root, runs_at], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<std::result::Result<_, _>>()?;
        for (id, task_id, shape) in rows {
            runs_at = runs_at.max(id);
            found.push(FailureEvent {
                repo_root: repo_root.to_owned(),
                kind: FailureKind::Refusal,
                signature: format!("refusal: {shape}"),
                task_id,
                tests: Vec::new(),
                flaky: false,
            });
        }

        let n = found.len();
        for ev in &found {
            record_failure(svc, ev)?;
        }
        tx.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![
                key,
                serde_json::json!({ "evidence": ev_at, "gateRuns": runs_at }).to_string()
            ],
        )?;
        Ok(n)
    })?;
    n += resolve(svc, repo_root)?;
    Ok(n)
}

/// The distinct tests that failed in the task's gates.
fn failing_tests(c: &thrust_store::Conn, task_id: &str) -> Result<Vec<String>> {
    let mut st = c.prepare_cached(
        "SELECT DISTINCT test_id FROM test_results
         WHERE task_id = ?1 AND outcome = 'fail' ORDER BY test_id",
    )?;
    let out = st
        .query_map([task_id], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    Ok(out)
}

/// Whether the gate called the task's red flaky, or one of `tests` both failed and passed
/// within one gate attempt (any task's).
fn is_flaky(c: &thrust_store::Conn, task_id: &str, tests: &[String]) -> Result<bool> {
    let called: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM evidence WHERE task_id = ?1 AND kind = 'merge'
           AND json_extract(data_json, '$.flaky') = 1)",
        [task_id],
        |r| r.get(0),
    )?;
    if called {
        return Ok(true);
    }
    let mut st = c.prepare_cached(
        "SELECT EXISTS (SELECT 1 FROM test_results WHERE test_id = ?1
           GROUP BY merge_item, attempt
           HAVING SUM(outcome = 'fail') > 0 AND SUM(outcome = 'pass') > 0)",
    )?;
    for t in tests {
        if st.query_row([t], |r| r.get::<_, bool>(0))? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A landed task not yet looked at for resolutions.
struct Landed {
    task_id: String,
    root: String,
    board_id: String,
    gate: String,
    at: String,
    scope: Vec<String>,
}

/// A landed task, the (signature, failing tests) its chain hit, and the board's previous landing.
type Todo = (Landed, Vec<(String, Vec<String>)>, Option<String>);

/// Adds a resolution for each landed task whose fix chain hit a gate-red signature. The git
/// reads run outside any transaction.
fn resolve(svc: &Service<'_>, repo_root: &str) -> Result<usize> {
    let todo: Vec<Todo> = svc.read(|c| {
        let mut st = c.prepare(
            "SELECT o.task_id, COALESCE(o.fix_of, o.task_id), o.board_id, o.gate_sha, o.at,
                    t.write_scope_json
             FROM task_outcomes o JOIN tasks t ON t.id = o.task_id
             JOIN boards b ON b.id = o.board_id
             WHERE b.repo_root = ?1 AND o.outcome = 'landed' AND o.gate_sha IS NOT NULL
               AND NOT EXISTS (SELECT 1 FROM failure_resolutions r
                               WHERE r.repo_root = ?1 AND r.task_id = o.task_id)
             ORDER BY o.at",
        )?;
        let landed: Vec<Landed> = st
            .query_map([repo_root], |r| {
                let scope: String = r.get(5)?;
                Ok(Landed {
                    task_id: r.get(0)?,
                    root: r.get(1)?,
                    board_id: r.get(2)?,
                    gate: r.get(3)?,
                    at: r.get(4)?,
                    scope: serde_json::from_str(&scope).unwrap_or_default(),
                })
            })?
            .collect::<std::result::Result<_, _>>()?;
        let mut out = Vec::new();
        for l in landed {
            let mut st = c.prepare_cached(
                "SELECT signature, tests_json FROM failure_signatures
                 WHERE repo_root = ?1 AND kind = 'gate_red' AND (task_id IN (?2, ?3)
                   OR task_id IN (SELECT task_id FROM merge_items WHERE fix_of = ?3))
                 ORDER BY id",
            )?;
            let sigs: Vec<(String, Vec<String>)> = st
                .query_map(params![repo_root, l.task_id, l.root], |r| {
                    let t: String = r.get(1)?;
                    Ok((r.get(0)?, serde_json::from_str(&t).unwrap_or_default()))
                })?
                .collect::<std::result::Result<_, _>>()?;
            if sigs.is_empty() {
                continue;
            }
            let prev: Option<String> = c
                .query_row(
                    "SELECT gate_sha FROM task_outcomes
                     WHERE board_id = ?1 AND outcome = 'landed' AND gate_sha IS NOT NULL
                       AND task_id <> ?2 AND at <= ?3
                     ORDER BY at DESC LIMIT 1",
                    params![l.board_id, l.task_id, l.at],
                    |r| r.get(0),
                )
                .optional()?;
            out.push((l, sigs, prev));
        }
        Ok(out)
    })?;
    let mut n = 0;
    let git = Git::new(repo_root);
    for (l, sigs, prev) in todo {
        let Some(paths) = landed_paths(&git, &l.gate, prev.as_deref(), &l.scope, svc.fold_case)
        else {
            continue;
        };
        let blobs = blobs_at(&git, &l.gate, &paths).unwrap_or_default();
        let passed: BTreeSet<String> = svc.read(|c| {
            let mut st = c.prepare(
                "SELECT DISTINCT test_id FROM test_results WHERE task_id = ?1 AND outcome = 'pass'",
            )?;
            let out = st
                .query_map([&l.task_id], |r| r.get(0))?
                .collect::<std::result::Result<_, _>>()?;
            Ok(out)
        })?;
        n += svc.tx(|tx| {
            let now = tx.now();
            let mut n = 0;
            let mut done: BTreeSet<&str> = BTreeSet::new();
            for (sig, tests) in &sigs {
                if !done.insert(sig) {
                    continue;
                }
                let flipped: Vec<&String> = tests.iter().filter(|t| passed.contains(*t)).collect();
                n += tx.execute(
                    "INSERT OR IGNORE INTO failure_resolutions
                       (repo_root, signature, task_id, commit_sha, paths_json, blobs_json,
                        tests_flipped_json, at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        repo_root,
                        sig,
                        l.task_id,
                        l.gate,
                        serde_json::to_string(&paths).unwrap_or_default(),
                        serde_json::to_string(&blobs).unwrap_or_default(),
                        serde_json::to_string(&flipped).unwrap_or_default(),
                        now
                    ],
                )?;
            }
            Ok(n)
        })?;
    }
    Ok(n)
}

/// The paths the landing of `gate` changed: from the board's previous landing when that is an
/// ancestor, else from the gate's parent; those inside the task's scope when any are. `None`
/// when git cannot tell.
fn landed_paths(
    git: &Git,
    gate: &str,
    prev: Option<&str>,
    scope: &[String],
    fold_case: bool,
) -> Option<Vec<String>> {
    let base = match prev {
        Some(p) if p != gate && thrust_git::worktree::is_ancestor(git, p, gate).ok()? => {
            p.to_owned()
        }
        _ => format!("{gate}^"),
    };
    let out = git
        .run(&[
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            &base,
            gate,
            "--",
        ])
        .ok()?;
    let all: Vec<String> = out
        .stdout
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect();
    let mut paths = match Scope::parse(scope, fold_case) {
        Ok(s) if !s.is_empty() => {
            let inside: Vec<String> = all
                .iter()
                .filter(|p| to_repo_path(p).is_ok_and(|rp| s.matches(&rp)))
                .cloned()
                .collect();
            if inside.is_empty() { all } else { inside }
        }
        _ => all,
    };
    paths.truncate(MAX_PATHS);
    Some(paths)
}

/// The signature as a known failure, if it is one: seen in two or more tasks, not flaky, with
/// a resolution whose paths are unchanged at HEAD and fewer than two failed reuses.
pub fn known_for(
    svc: &Service<'_>,
    repo_root: &str,
    signature: &str,
) -> Result<Option<KnownFailure>> {
    let row = svc.read(|c| {
        let seen: Option<(String, u32, bool)> = c
            .query_row(
                "SELECT min(kind), count(DISTINCT task_id), max(flaky) FROM failure_signatures
                 WHERE repo_root = ?1 AND signature = ?2 HAVING count(*) > 0",
                params![repo_root, signature],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some(seen) = seen else {
            return Ok(None);
        };
        let mut st = c.prepare_cached(
            "SELECT task_id, commit_sha, paths_json, blobs_json, tests_flipped_json
             FROM failure_resolutions WHERE repo_root = ?1 AND signature = ?2 ORDER BY id",
        )?;
        let res: Vec<(Resolution, BTreeMap<String, String>)> = st
            .query_map(params![repo_root, signature], |r| {
                let paths: String = r.get(2)?;
                let blobs: String = r.get(3)?;
                let tests: String = r.get(4)?;
                Ok((
                    Resolution {
                        task_id: r.get(0)?,
                        commit: r.get(1)?,
                        paths: serde_json::from_str(&paths).unwrap_or_default(),
                        tests_flipped: serde_json::from_str(&tests).unwrap_or_default(),
                    },
                    serde_json::from_str(&blobs).unwrap_or_default(),
                ))
            })?
            .collect::<std::result::Result<_, _>>()?;
        let failed_reuse: u32 = c.query_row(
            "SELECT count(DISTINCT e.task_id) FROM failure_exposures e
             JOIN failure_signatures s ON s.repo_root = e.repo_root
               AND s.signature = e.signature AND s.task_id = e.task_id
             WHERE e.repo_root = ?1 AND e.signature = ?2 AND s.at > e.at",
            params![repo_root, signature],
            |r| r.get(0),
        )?;
        Ok(Some((seen, res, failed_reuse)))
    })?;
    let Some(((kind, seen_tasks, flaky), res, failed_reuse)) = row else {
        return Ok(None);
    };
    if flaky || res.is_empty() || !is_known(seen_tasks, res.len(), failed_reuse) {
        return Ok(None);
    }
    let git = Git::new(repo_root);
    let paths: Vec<String> = res
        .iter()
        .flat_map(|(_, b)| b.keys().cloned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    // Unverifiable resolutions do not hold.
    let head = blobs_at(&git, "HEAD", &paths).unwrap_or_default();
    let resolutions: Vec<Resolution> = res
        .into_iter()
        .filter(|(_, b)| resolution_holds(b, &head))
        .map(|(r, _)| r)
        .collect();
    if !is_known(seen_tasks, resolutions.len(), failed_reuse) {
        return Ok(None);
    }
    Ok(Some(KnownFailure {
        signature: signature.to_owned(),
        kind: FailureKind::parse(&kind).unwrap_or(FailureKind::GateRed),
        seen_tasks,
        resolutions,
        failed_reuse,
    }))
}

/// Every known failure of the repo (every repo's for `""`), most seen first.
pub fn known(svc: &Service<'_>, repo_root: &str) -> Result<Vec<KnownFailure>> {
    let repos: Vec<String> = if repo_root.is_empty() {
        svc.read(|c| {
            let mut st = c.prepare("SELECT DISTINCT repo_root FROM boards ORDER BY repo_root")?;
            let out = st
                .query_map([], |r| r.get(0))?
                .collect::<std::result::Result<_, _>>()?;
            Ok(out)
        })?
    } else {
        vec![repo_root.to_owned()]
    };
    let mut out = Vec::new();
    for repo in repos {
        ingest(svc, &repo)?;
        let sigs: Vec<String> = svc.read(|c| {
            let mut st = c.prepare(
                "SELECT DISTINCT signature FROM failure_resolutions WHERE repo_root = ?1",
            )?;
            let out = st
                .query_map([&repo], |r| r.get(0))?
                .collect::<std::result::Result<_, _>>()?;
            Ok(out)
        })?;
        for s in sigs {
            if let Some(k) = known_for(svc, &repo, &s)? {
                out.push(k);
            }
        }
    }
    out.sort_by(|a, b| {
        b.seen_tasks
            .cmp(&a.seen_tasks)
            .then(a.signature.cmp(&b.signature))
    });
    Ok(out)
}

/// The known failures `task_id` should be shown and has not been: those of the signatures its
/// fix chain hit (the task, the task it fixes and that task's other fixes). Each is recorded
/// as shown, so a task sees it once.
pub fn unseen_known_for_task(svc: &Service<'_>, task_id: &str) -> Result<Vec<KnownFailure>> {
    let Some(task) = svc.get_task(task_id)? else {
        return Ok(Vec::new());
    };
    let Some(board) = svc.get_board(&task.board_id)? else {
        return Ok(Vec::new());
    };
    let repo = board.repo_root;
    let root_key = task
        .key
        .split_once("-fix-")
        .map_or(task.key.as_str(), |(k, _)| k)
        .to_owned();
    let sigs: Vec<String> = svc.read(|c| {
        let mut st = c.prepare(
            "SELECT DISTINCT s.signature FROM failure_signatures s
             JOIN tasks t ON t.id = s.task_id
             WHERE s.repo_root = ?1 AND t.board_id = ?2
               AND (t.id = ?3 OR t.key = ?4
                    OR substr(t.key, 1, length(?4) + 5) = ?4 || '-fix-')
               AND NOT EXISTS (SELECT 1 FROM failure_exposures e WHERE e.task_id = ?3
                 AND e.repo_root = s.repo_root AND e.signature = s.signature)
             ORDER BY s.signature",
        )?;
        let out = st
            .query_map(params![repo, task.board_id, task.id, root_key], |r| {
                r.get(0)
            })?
            .collect::<std::result::Result<_, _>>()?;
        Ok(out)
    })?;
    let mut out = Vec::new();
    for s in sigs {
        if let Some(k) = known_for(svc, &repo, &s)? {
            out.push(k);
        }
    }
    if !out.is_empty() {
        svc.tx(|tx| {
            let now = tx.now();
            for k in &out {
                tx.execute(
                    "INSERT OR IGNORE INTO failure_exposures (task_id, repo_root, signature, at)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![task.id, repo, k.signature, now],
                )?;
            }
            Ok(())
        })?;
    }
    Ok(out)
}
