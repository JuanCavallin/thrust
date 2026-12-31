//! What went wrong on a finished study board, copied into the loop's own database.
//!
//! A study run has its own database, which the loop never reads. Once the run is over a person
//! imports it: every failed review, block, folder clash, failed scaffold and declined finding
//! becomes one row of `imported_failures`, which [`crate::service::causes`] groups into causes.
//! The study database is only read.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{Value, json};
use thrust_core::failures::{UNCLASSIFIED, clip};
use thrust_store::rusqlite::{OptionalExtension, params};
use thrust_store::{Conn, EventType, Store};

use crate::service::{Code, Result, Service, err};

/// The longest reason and signature kept.
const MAX_REASON: usize = 600;
const MAX_SIGNATURE: usize = 160;

/// What kind of failure a row is.
pub const REVIEW: &str = "review";
pub const BLOCK: &str = "block";
pub const FINDING: &str = "finding";
pub const START: &str = "start";
pub const SCAFFOLD: &str = "scaffold";
pub const INFRA: &str = "infra";

/// The kinds that are thrust's own machinery failing, whatever the task was: one is enough.
pub fn mechanical(kind: &str) -> bool {
    matches!(kind, START | SCAFFOLD | INFRA)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Imported {
    /// Failures on the study's boards.
    pub found: usize,
    /// The ones that were not there yet.
    pub added: usize,
}

/// One failure of one task: board, task key (empty for the whole board), kind, signature.
type Key = (String, String, &'static str, String);

#[derive(Default)]
struct Seen {
    times: u32,
    /// The last reason given.
    reason: String,
    at: String,
    /// What ended it.
    fixed: Option<String>,
    task: Option<String>,
}

#[derive(Default)]
struct Found(BTreeMap<Key, Seen>);

impl Found {
    fn add(&mut self, r: &Row, kind: &'static str, signature: &str, fixed: Option<String>) {
        let signature = clip(signature, MAX_SIGNATURE);
        let key = (r.board.clone(), r.key.clone(), kind, signature);
        let e = self.0.entry(key).or_default();
        e.times += 1;
        e.reason = clip(&r.reason, MAX_REASON);
        e.at.clone_from(&r.at);
        e.fixed = fixed;
        e.task.clone_from(&r.task);
    }
}

/// A row of the study database, as each query below returns it.
struct Row {
    board: String,
    task: Option<String>,
    key: String,
    /// What the query tells failures apart by.
    what: String,
    reason: String,
    at: String,
    seq: i64,
}

fn rows(c: &Conn, sql: &str) -> Result<Vec<Row>> {
    let mut st = c.prepare(sql)?;
    let rows = st
        .query_map([], |r| {
            Ok(Row {
                board: r.get(0)?,
                task: r.get(1)?,
                key: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                what: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                reason: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                at: r.get(5)?,
                seq: r.get(6)?,
            })
        })?
        .collect::<std::result::Result<_, _>>()?;
    Ok(rows)
}

/// The first line of an error without what differs each time: paths, ids and numbers.
fn shape(text: &str) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    line.split_whitespace()
        .map(|w| {
            let own = w.contains(['/', '\\']) || w.chars().any(|c| c.is_ascii_digit());
            if own { "_" } else { w }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// How a block ended: the planner's answer after event `seq`, or what the task's note says of it.
fn answer(c: &Conn, r: &Row) -> Result<(String, Option<String>)> {
    let next: Option<(Option<String>, Option<String>)> = c
        .query_row(
            "SELECT json_extract(data_json, '$.how'), json_extract(data_json, '$.why')
             FROM events WHERE board_id = ?1 AND task_id = ?2 AND type = ?3 AND seq > ?4
             ORDER BY seq LIMIT 1",
            params![r.board, r.task, EventType::TaskUnblocked.as_str(), r.seq],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((how, why)) = next {
        // Without a `how` it was the condition the worker named that came true.
        return Ok((how.unwrap_or_else(|| "waited".into()), why));
    }
    let note: Option<String> = c
        .query_row("SELECT note FROM tasks WHERE id = ?1", [&r.task], |r| {
            r.get(0)
        })
        .optional()?
        .flatten();
    for how in ["replace", "drop"] {
        let mark = format!("[planner: {how}] ");
        if let Some((_, why)) = note.as_deref().and_then(|n| n.rsplit_once(&mark)) {
            return Ok((how.into(), why.lines().next().map(str::to_owned)));
        }
    }
    Ok(("unanswered".into(), None))
}

fn gather(c: &Conn) -> Result<Found> {
    let mut f = Found::default();
    for r in rows(
        c,
        "SELECT t.board_id, t.id, t.key, s.signature, s.tests_json, s.at, 0
         FROM failure_signatures s JOIN tasks t ON t.id = s.task_id
         WHERE s.kind = 'gate_red' AND s.flaky = 0 ORDER BY s.id",
    )? {
        // Failures nothing could be read from are not one cause.
        if r.what != UNCLASSIFIED {
            f.add(&r, REVIEW, &r.what, None);
        }
    }
    for r in rows(
        c,
        "SELECT h.board_id, t.id, t.key, h.kind, h.reason, h.at, 0
         FROM hold_reviews h JOIN tasks t ON t.id = h.task_id
         WHERE h.verdict != 'merge' ORDER BY h.id",
    )? {
        f.add(&r, REVIEW, &format!("held: {}", r.what), None);
    }
    for r in rows(
        c,
        "SELECT t.board_id, t.id, t.key, json_extract(e.data_json, '$.infra'),
                json_extract(e.data_json, '$.line'), e.at, 0
         FROM evidence e JOIN tasks t ON t.id = e.task_id
         WHERE e.kind = 'merge' AND e.ok = 0 AND json_valid(e.data_json)
           AND json_type(e.data_json, '$.infra') = 'text' ORDER BY e.id",
    )? {
        f.add(&r, INFRA, &r.what, None);
    }
    for r in rows(
        c,
        "SELECT e.board_id, t.id, t.key, NULL, json_extract(e.data_json, '$.reason'), e.at, e.seq
         FROM events e JOIN tasks t ON t.id = e.task_id
         WHERE e.type = 'task.status' AND json_extract(e.data_json, '$.to') = 'blocked'
           AND json_extract(e.data_json, '$.from') = 'running' ORDER BY e.board_id, e.seq",
    )? {
        let (how, why) = answer(c, &r)?;
        f.add(&r, BLOCK, &how, why);
    }
    for r in rows(
        c,
        "SELECT e.board_id, t.id, t.key, NULL, json_extract(e.data_json, '$.error'), e.at, e.seq
         FROM events e JOIN tasks t ON t.id = e.task_id
         WHERE e.type = 'task.start_failed' ORDER BY e.board_id, e.seq",
    )? {
        f.add(&r, START, &shape(&r.reason), None);
    }
    for r in rows(
        c,
        "SELECT board_id, NULL, NULL, json_extract(data_json, '$.stage'),
                json_extract(data_json, '$.tail'), at, seq
         FROM events WHERE type = 'scaffold.failed' ORDER BY board_id, seq",
    )? {
        f.add(
            &r,
            SCAFFOLD,
            &format!("{}: {}", r.what, shape(&r.reason)),
            None,
        );
    }
    for r in rows(
        c,
        "SELECT f.board_id, t.id, t.key, f.problem, f.reason, f.updated_at, 0
         FROM findings f LEFT JOIN tasks t ON t.id = f.owner_task
         WHERE f.state = 'declined' ORDER BY f.id",
    )? {
        let problem = r.what.split_whitespace().collect::<Vec<_>>().join(" ");
        f.add(&r, FINDING, &problem.to_lowercase(), None);
    }
    Ok(f)
}

/// What the task took and how it ended.
fn work(c: &Conn, task: &str) -> Result<Value> {
    let status: String = c.query_row("SELECT status FROM tasks WHERE id = ?1", [task], |r| {
        r.get(0)
    })?;
    let mut st = c.prepare_cached(
        "SELECT cost_usd, (julianday(ended_at) - julianday(started_at)) * 1440
         FROM run_sessions WHERE task_id = ?1 ORDER BY started_at, id",
    )?;
    let all: Vec<(Option<f64>, Option<f64>)> = st
        .query_map([task], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<std::result::Result<_, _>>()?;
    Ok(json!({
        "status": status,
        "attempts": all.len(),
        "costUsd": all.iter().filter_map(|s| s.0).sum::<f64>(),
        // The first session would have been needed anyway.
        "minutes": all.iter().skip(1).filter_map(|s| s.1).sum::<f64>(),
    }))
}

/// Whether a `thrust run` is still working on a board of the database.
fn running(c: &Conn) -> Result<Option<String>> {
    let mut st = c.prepare("SELECT board_id, pid FROM runs WHERE ended_at IS NULL")?;
    let open: Vec<(String, i64)> = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<std::result::Result<_, _>>()?;
    Ok(open
        .into_iter()
        .find(|(_, pid)| u32::try_from(*pid).is_ok_and(crate::proc::pid_alive))
        .map(|(board, _)| board))
}

impl Service<'_> {
    /// Copies what failed on the boards of `study` into `repo_root`'s evidence. A second import
    /// adds only what is new. Refused while a board of it runs: a study is judged as a whole, and
    /// the loop must not learn from it before it is over.
    pub fn import_failures(&self, study: &Store, repo_root: &str) -> Result<Imported> {
        let from = Service::new(study, false);
        let rows: Vec<(Key, String, String)> = from.read(|c| {
            if let Some(board) = running(c)? {
                return err(
                    Code::Conflict,
                    format!("board {board} is still running; import it when the run has ended"),
                );
            }
            let mut out = Vec::new();
            for (key, s) in gather(c)?.0 {
                let mut detail = match &s.task {
                    Some(t) => work(c, t)?,
                    None => json!({}),
                };
                detail["reason"] = s.reason.into();
                detail["times"] = s.times.into();
                detail["fixed"] = s.fixed.into();
                out.push((key, detail.to_string(), s.at));
            }
            Ok(out)
        })?;
        self.tx(|tx| {
            let mut added = 0;
            for ((board, task, kind, signature), detail, at) in &rows {
                added += tx.execute(
                    "INSERT OR IGNORE INTO imported_failures
                       (repo_root, board_id, task_key, kind, signature, detail, at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![repo_root, board, task, kind, signature, detail, at],
                )?;
            }
            Ok(Imported {
                found: rows.len(),
                added,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_errors_shape_leaves_out_what_differs_each_time() {
        let a = shape("\nworktree C:\\a\\b1 is in use by board b_12\nmore");
        assert_eq!(a, "worktree _ is in use by board _");
        assert_eq!(a, shape("worktree /tmp/x is in use by board b_99"));
    }
}
