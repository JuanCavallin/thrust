//! Repo memory: items a worker proposes about the code. They start quarantined and are cited to
//! repo files. This module lists, rejects and restores them, promotes them to active against the
//! blobs of a landed revision, marks them stale when a cited file changes, and ranks and injects
//! the active ones into a task's context.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::json;
use thrust_core::related::{
    RelatedQuery, RelatedTask, Strength, THRESHOLDS, find_related_with, related_tokens,
};
use thrust_core::scope::{Scope, to_repo_path};
use thrust_core::state::TaskStatus;
use thrust_git::{Git, tree::blobs_at};
use thrust_store::{Conn, EventType, Tx, rusqlite};

use super::{BoardError, Code, Result, Service, Task, bad_row, err, must_task};
use crate::cli::output::{Cap, untrusted};

/// Items one session may propose for one bound task. Dispatched subagents share their
/// planner's session, so the cap is per task, not per session.
pub const MAX_PER_TASK: usize = 5;
/// The session-wide ceiling over all its tasks.
pub const MAX_PER_SESSION: usize = 20;
pub const MAX_PER_BOARD: usize = 40;
pub const MAX_TITLE_CHARS: usize = 120;
pub const MAX_BODY_BYTES: usize = 1024;
pub const MAX_INJECT: usize = 6;
/// 400 tokens at 4 chars each.
pub const MAX_INJECT_CHARS: usize = 1600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryKind {
    Fact,
    Convention,
    Interface,
    Gotcha,
}

impl MemoryKind {
    pub fn as_str(self) -> &'static str {
        match self {
            MemoryKind::Fact => "fact",
            MemoryKind::Convention => "convention",
            MemoryKind::Interface => "interface",
            MemoryKind::Gotcha => "gotcha",
        }
    }

    pub fn parse(s: &str) -> Option<MemoryKind> {
        Some(match s {
            "fact" => MemoryKind::Fact,
            "convention" => MemoryKind::Convention,
            "interface" => MemoryKind::Interface,
            "gotcha" => MemoryKind::Gotcha,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryStatus {
    Quarantined,
    Active,
    Stale,
    Rejected,
}

impl MemoryStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            MemoryStatus::Quarantined => "quarantined",
            MemoryStatus::Active => "active",
            MemoryStatus::Stale => "stale",
            MemoryStatus::Rejected => "rejected",
        }
    }

    pub fn parse(s: &str) -> Option<MemoryStatus> {
        Some(match s {
            "quarantined" => MemoryStatus::Quarantined,
            "active" => MemoryStatus::Active,
            "stale" => MemoryStatus::Stale,
            "rejected" => MemoryStatus::Rejected,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryItem {
    pub id: String,
    pub repo_root: String,
    pub origin_board_id: String,
    pub origin_task_id: String,
    pub kind: MemoryKind,
    pub title: String,
    pub body: String,
    pub status: MemoryStatus,
    pub status_reason: Option<String>,
    pub proposed_by: String,
    pub reinforced: i64,
    pub paths: Vec<String>,
    pub promoted_at: Option<String>,
    pub stale_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromoteReport {
    pub promoted: Vec<String>,
    pub rejected: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct NewMemory {
    pub kind: MemoryKind,
    pub title: String,
    pub body: String,
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "result", rename_all = "lowercase")]
pub enum ProposeOutcome {
    Created { item: MemoryItem },
    Reinforced { item: MemoryItem },
}

const ITEM_COLS: &str = "id, repo_root, origin_board_id, origin_task_id, kind, title, body, \
     status, status_reason, proposed_by, reinforced, promoted_at, stale_at, created_at, updated_at";

fn item_from(c: &Conn, r: &rusqlite::Row<'_>) -> Result<MemoryItem> {
    let kind: String = r.get(4)?;
    let status: String = r.get(7)?;
    let id: String = r.get(0)?;
    let paths = item_paths(c, &id)?;
    Ok(MemoryItem {
        id,
        repo_root: r.get(1)?,
        origin_board_id: r.get(2)?,
        origin_task_id: r.get(3)?,
        kind: MemoryKind::parse(&kind).ok_or_else(|| bad_row("memory kind", &kind))?,
        title: r.get(5)?,
        body: r.get(6)?,
        status: MemoryStatus::parse(&status).ok_or_else(|| bad_row("memory status", &status))?,
        status_reason: r.get(8)?,
        proposed_by: r.get(9)?,
        reinforced: r.get(10)?,
        paths,
        promoted_at: r.get(11)?,
        stale_at: r.get(12)?,
        created_at: r.get(13)?,
        updated_at: r.get(14)?,
    })
}

fn item_paths(c: &Conn, id: &str) -> Result<Vec<String>> {
    let mut st =
        c.prepare_cached("SELECT path FROM memory_citations WHERE item_id = ?1 ORDER BY path")?;
    let rows = st.query_map([id], |r| r.get::<_, String>(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn query_items(
    c: &Conn,
    where_sql: &str,
    params: &[&dyn rusqlite::ToSql],
) -> Result<Vec<MemoryItem>> {
    let sql = format!(
        "SELECT {ITEM_COLS} FROM memory_items WHERE {where_sql} ORDER BY updated_at DESC, rowid DESC"
    );
    let mut st = c.prepare_cached(&sql)?;
    let mut rows = st.query(params)?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(item_from(c, r)?);
    }
    Ok(out)
}

fn get_item(c: &Conn, id: &str) -> Result<MemoryItem> {
    query_items(c, "id = ?1", &[&id])?
        .into_iter()
        .next()
        .ok_or_else(|| BoardError::new(Code::NotFound, format!("no memory item {id}")))
}

/// A cited path must be a plain repo-relative file path: no glob, directory, absolute, `..`,
/// drive or `repo:` form.
fn check_path(raw: &str) -> Result<String> {
    let bad = |why: &str| err(Code::Invalid, format!("bad cited path {raw:?}: {why}"));
    if raw.ends_with('/') {
        return bad("a directory, not a file");
    }
    if raw.contains(['*', '?', '[', '{']) {
        return bad("globs are not allowed");
    }
    let p = to_repo_path(raw)
        .map_err(|e| BoardError::new(Code::Invalid, format!("bad cited path {raw:?}: {e}")))?;
    if p.repo().is_some() {
        return bad("repo-qualified paths are not allowed");
    }
    Ok(p.as_str().to_owned())
}

fn validate(m: &NewMemory) -> Result<Vec<String>> {
    if m.title.trim().is_empty() {
        return err(Code::Invalid, "memory title is empty");
    }
    if m.title.chars().count() > MAX_TITLE_CHARS {
        return err(
            Code::Invalid,
            format!("memory title is over {MAX_TITLE_CHARS} chars"),
        );
    }
    if m.body.trim().is_empty() {
        return err(Code::Invalid, "memory body is empty");
    }
    if m.body.len() > MAX_BODY_BYTES {
        return err(
            Code::Invalid,
            format!("memory body is over {MAX_BODY_BYTES} bytes"),
        );
    }
    if m.paths.is_empty() {
        return err(Code::Invalid, "memory must cite at least one path");
    }
    let mut paths = Vec::new();
    for raw in &m.paths {
        let p = check_path(raw)?;
        if !paths.contains(&p) {
            paths.push(p);
        }
    }
    Ok(paths)
}

impl Service<'_> {
    /// Records a quarantined memory item from `task_id`, or reinforces a strongly matching
    /// non-rejected item of the same repo. Caps count every row, whatever its status. With
    /// `THRUST_JUDGE=shadow`, a match in the weak band also goes to the judge (service/judge.rs).
    pub fn memory_propose(
        &self,
        task_id: &str,
        session: &str,
        m: &NewMemory,
    ) -> Result<ProposeOutcome> {
        self.memory_propose_with(
            task_id,
            session,
            m,
            super::judge::Judge::from_env().as_ref(),
        )
    }

    /// [`Service::memory_propose`] with an explicit judge (`None`: no judge). The rule decides;
    /// when it created a new item beside a weak-band match, the judge labels the pair in shadow
    /// after the proposal is committed, and its failures are recorded, never returned.
    pub fn memory_propose_with(
        &self,
        task_id: &str,
        session: &str,
        m: &NewMemory,
        judge: Option<&super::judge::Judge>,
    ) -> Result<ProposeOutcome> {
        let mut weak: Option<(String, f64)> = None;
        let outcome = self.memory_propose_rule(task_id, session, m, &mut weak)?;
        if let (Some(judge), Some((other, score)), ProposeOutcome::Created { item }) =
            (judge, weak, &outcome)
        {
            let recorded = self
                .memory_get(&other)
                .and_then(|old| self.judge_memory_pair(judge, item, &old, score));
            if let Err(e) = recorded {
                crate::hooks::log_error(&crate::cli::db_path(), "judge", &e.to_string());
            }
        }
        Ok(outcome)
    }

    /// The rule: reinforce a strong match or create the item. `weak` gets the best weak-band
    /// match (id, score) when there is no strong one.
    fn memory_propose_rule(
        &self,
        task_id: &str,
        session: &str,
        m: &NewMemory,
        weak: &mut Option<(String, f64)>,
    ) -> Result<ProposeOutcome> {
        let paths = validate(m)?;
        thrust_core::memguard::check(&m.title, &m.body, &paths)
            .map_err(|why| BoardError::new(Code::Invalid, why))?;
        self.tx(|tx| {
            *weak = None;
            let task = must_task(tx, task_id)?;
            if matches!(task.status, TaskStatus::Done | TaskStatus::Cancelled) {
                return err(
                    Code::Conflict,
                    format!("task {task_id} is {}", task.status.as_str()),
                );
            }
            let board = super::must_board(tx, &task.board_id)?;
            let at = tx.now();

            let existing: Vec<RelatedTask> =
                query_items(tx, "repo_root = ?1 AND status <> 'rejected'", &[&board.repo_root])?
                    .into_iter()
                    .map(|i| RelatedTask {
                        id: i.id,
                        key: None,
                        title: i.title,
                        acceptance: i.body,
                        write_scope: i.paths,
                        status: TaskStatus::Pending,
                        criteria: Vec::new(),
                    })
                    .collect();
            let q = RelatedQuery {
                text: Some(format!("{}\n{}", m.title, m.body)),
                paths: paths.clone(),
                ..Default::default()
            };
            let hits = find_related_with(&q, &existing, &[], 1, THRESHOLDS);
            if let Some(hit) = hits.iter().find(|h| h.strength == Strength::Weak) {
                *weak = Some((hit.task_id.clone(), hit.score));
            }
            if let Some(hit) = hits.into_iter().find(|h| h.strength == Strength::Strong) {
                tx.execute(
                    "UPDATE memory_items SET reinforced = reinforced + 1, updated_at = ?2 WHERE id = ?1",
                    rusqlite::params![hit.task_id, at],
                )?;
                return Ok(ProposeOutcome::Reinforced { item: get_item(tx, &hit.task_id)? });
            }

            let (by_session, for_task): (i64, i64) = tx.query_row(
                "SELECT COUNT(*), COALESCE(SUM(origin_task_id = ?2), 0) FROM memory_items \
                 WHERE proposed_by = ?1",
                [session, &task.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            if for_task as usize >= MAX_PER_TASK {
                return err(
                    Code::Conflict,
                    format!(
                        "session already proposed {MAX_PER_TASK} memory items for task {}",
                        task.key
                    ),
                );
            }
            if by_session as usize >= MAX_PER_SESSION {
                return err(
                    Code::Conflict,
                    format!("session already proposed {MAX_PER_SESSION} memory items"),
                );
            }
            let on_board: i64 = tx.query_row(
                "SELECT COUNT(*) FROM memory_items WHERE origin_board_id = ?1",
                [&board.id],
                |r| r.get(0),
            )?;
            if on_board as usize >= MAX_PER_BOARD {
                return err(
                    Code::Conflict,
                    format!("board already has {MAX_PER_BOARD} memory items"),
                );
            }

            let id = format!("m_{}", uuid::Uuid::new_v4());
            tx.execute(
                "INSERT INTO memory_items (id, repo_root, origin_board_id, origin_task_id, kind, \
                 title, body, status, proposed_by, reinforced, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'quarantined', ?8, 0, ?9, ?9)",
                rusqlite::params![
                    id,
                    board.repo_root,
                    board.id,
                    task.id,
                    m.kind.as_str(),
                    m.title,
                    m.body,
                    session,
                    at
                ],
            )?;
            for p in &paths {
                tx.execute(
                    "INSERT INTO memory_citations (item_id, path, blob_sha) VALUES (?1, ?2, NULL)",
                    rusqlite::params![id, p],
                )?;
            }
            Self::event(
                tx,
                &board.id,
                EventType::MemoryProposed,
                json!({ "id": id, "kind": m.kind.as_str(), "paths": paths }),
                Some(&task.id),
                Some(session),
            )?;
            Ok(ProposeOutcome::Created { item: get_item(tx, &id)? })
        })
    }

    /// A repo's items, newest update first; narrowed by status and by origin board.
    pub fn memory_list(
        &self,
        repo_root: &str,
        status: Option<MemoryStatus>,
        board: Option<&str>,
    ) -> Result<Vec<MemoryItem>> {
        let status = status.map(MemoryStatus::as_str);
        self.read(|c| {
            query_items(
                c,
                "repo_root = ?1 AND (?2 IS NULL OR status = ?2) AND (?3 IS NULL OR origin_board_id = ?3)",
                &[&repo_root, &status, &board],
            )
        })
    }

    pub fn memory_get(&self, id: &str) -> Result<MemoryItem> {
        self.read(|c| get_item(c, id))
    }

    pub fn memory_reject(&self, id: &str, reason: Option<&str>) -> Result<MemoryItem> {
        self.set_memory_status(id, MemoryStatus::Rejected, reason, |_| true)
    }

    /// Stale or rejected items go back to quarantine; anything else is a conflict.
    pub fn memory_restore(&self, id: &str) -> Result<MemoryItem> {
        self.set_memory_status(id, MemoryStatus::Quarantined, None, |from| {
            matches!(from, MemoryStatus::Stale | MemoryStatus::Rejected)
        })
    }

    /// Restores `id` to quarantine, then re-checks it against `blobs` (the blobs of `rev` for
    /// its paths): active with fresh shas, or rejected with the missing path.
    pub fn memory_restore_checked(
        &self,
        id: &str,
        rev: &str,
        blobs: &BTreeMap<String, String>,
    ) -> Result<MemoryItem> {
        self.tx(|tx| {
            let item = get_item(tx, id)?;
            if !matches!(item.status, MemoryStatus::Stale | MemoryStatus::Rejected) {
                return err(
                    Code::Conflict,
                    format!(
                        "memory item {id} is {}, not restorable",
                        item.status.as_str()
                    ),
                );
            }
            transition(tx, &item, MemoryStatus::Quarantined, None)?;
            let item = get_item(tx, id)?;
            recheck(tx, item, rev, blobs)?;
            get_item(tx, id)
        })
    }

    fn set_memory_status(
        &self,
        id: &str,
        to: MemoryStatus,
        reason: Option<&str>,
        allowed: impl FnOnce(MemoryStatus) -> bool,
    ) -> Result<MemoryItem> {
        self.tx(|tx| {
            let item = get_item(tx, id)?;
            if !allowed(item.status) {
                return err(
                    Code::Conflict,
                    format!(
                        "memory item {id} is {}, not restorable",
                        item.status.as_str()
                    ),
                );
            }
            transition(tx, &item, to, reason)?;
            get_item(tx, id)
        })
    }

    /// Quarantined items of `task_id`: active iff every cited path is in `blobs` (their shas
    /// are recorded), else rejected. Also marks the task's exposures as landed.
    pub fn memory_promote(
        &self,
        task_id: &str,
        rev: &str,
        blobs: &BTreeMap<String, String>,
    ) -> Result<PromoteReport> {
        self.tx(|tx| {
            let items = query_items(
                tx,
                "origin_task_id = ?1 AND status = 'quarantined'",
                &[&task_id],
            )?;
            let mut rep = PromoteReport::default();
            for item in items {
                let id = item.id.clone();
                if recheck(tx, item, rev, blobs)? {
                    rep.promoted.push(id);
                } else {
                    rep.rejected.push(id);
                }
            }
            tx.execute(
                "UPDATE memory_exposures SET landed = 1 WHERE task_id = ?1",
                [task_id],
            )?;
            Ok(rep)
        })
    }

    /// The union of cited paths of the task's quarantined items.
    pub fn memory_paths_for_task(&self, task_id: &str) -> Result<Vec<String>> {
        self.read(|c| {
            let mut st = c.prepare_cached(
                "SELECT DISTINCT mc.path FROM memory_citations mc \
                 JOIN memory_items mi ON mi.id = mc.item_id \
                 WHERE mi.origin_task_id = ?1 AND mi.status = 'quarantined' ORDER BY mc.path",
            )?;
            let rows = st.query_map([task_id], |r| r.get::<_, String>(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Active repo items, ranked: scope match first, then the smoothed success rate
    /// `(merged+1)/(decided+2)` DESC (see [`outcome_rate`]), then FTS5 bm25 on title+acceptance
    /// tokens, then reinforced DESC, then id. At most `limit`.
    pub fn memory_candidates(&self, task: &Task, limit: usize) -> Result<Vec<MemoryItem>> {
        let scope = Scope::parse(&task.write_scope, self.fold_case).ok();
        let query = fts_query(&format!("{} {}", task.title, task.acceptance));
        self.read(|c| {
            let repo_root = super::must_board(c, &task.board_id)?.repo_root;
            let mut bm25: BTreeMap<String, f64> = BTreeMap::new();
            if let Some(q) = &query {
                let mut st = c.prepare_cached(
                    "SELECT mi.id, bm25(memory_fts) FROM memory_fts \
                     JOIN memory_items mi ON mi.rowid = memory_fts.rowid \
                     WHERE memory_fts MATCH ?1 AND mi.repo_root = ?2 AND mi.status = 'active'",
                )?;
                let rows = st.query_map(rusqlite::params![q, repo_root], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?))
                })?;
                for row in rows {
                    let (id, score) = row?;
                    bm25.insert(id, score);
                }
            }
            let mut ranked: Vec<(bool, f64, f64, i64, MemoryItem)> = Vec::new();
            for item in query_items(c, "repo_root = ?1 AND status = 'active'", &[&repo_root])? {
                let in_scope = scope.as_ref().is_some_and(|s| {
                    item.paths
                        .iter()
                        .any(|p| to_repo_path(p).is_ok_and(|rp| s.matches(&rp)))
                });
                let fts = bm25.get(&item.id).copied();
                if !in_scope && fts.is_none() {
                    continue;
                }
                let rate = outcome_rate(c, &item.id)?;
                ranked.push((
                    !in_scope,
                    -rate,
                    fts.unwrap_or(f64::INFINITY),
                    -item.reinforced,
                    item,
                ));
            }
            ranked.sort_by(|a, b| {
                (a.0, a.1, a.2, a.3, &a.4.id)
                    .partial_cmp(&(b.0, b.1, b.2, b.3, &b.4.id))
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            Ok(ranked.into_iter().take(limit).map(|r| r.4).collect())
        })
    }

    /// Each (id, reason) -> stale with `stale_at`; event `memory.status`. Only active items move.
    pub fn memory_mark_stale(&self, stale: &[(String, String)]) -> Result<()> {
        if stale.is_empty() {
            return Ok(());
        }
        self.tx(|tx| {
            for (id, reason) in stale {
                let item = get_item(tx, id)?;
                if item.status == MemoryStatus::Active {
                    transition(tx, &item, MemoryStatus::Stale, Some(reason))?;
                }
            }
            Ok(())
        })
    }

    /// Records that `task_id` was shown `ids`; a repeat is ignored.
    pub fn memory_record_exposures(&self, task_id: &str, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        self.tx(|tx| {
            let at = tx.now();
            for id in ids {
                tx.execute(
                    "INSERT OR IGNORE INTO memory_exposures (item_id, task_id, at, landed) \
                     VALUES (?1, ?2, ?3, 0)",
                    rusqlite::params![id, task_id, at],
                )?;
            }
            Ok(())
        })
    }

    /// True once the task has been shown any memory.
    pub fn memory_has_exposures(&self, task_id: &str) -> Result<bool> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT EXISTS(SELECT 1 FROM memory_exposures WHERE task_id = ?1)",
                [task_id],
                |r| r.get(0),
            )?)
        })
    }
}

/// The smoothed rate `(merged+1)/(decided+2)` of the tasks an item was shown to: merged counts
/// exposures whose task landed, decided adds one for each exposed task that went red at the gate
/// or was blocked after the exposure. An item never decided sits at 0.5.
pub(crate) fn outcome_rate(c: &Conn, item_id: &str) -> Result<f64> {
    let (merged, against): (i64, i64) = c.query_row(
        "SELECT COALESCE(SUM(e.landed), 0), COALESCE(SUM( \
           EXISTS(SELECT 1 FROM merge_items m WHERE m.board_id = t.board_id \
                  AND m.task_id = e.task_id AND m.state = 'red' AND m.updated_at >= e.at) \
           OR EXISTS(SELECT 1 FROM events ev WHERE ev.board_id = t.board_id \
                  AND ev.task_id = e.task_id \
                  AND ev.type = 'task.status' AND ev.at >= e.at \
                  AND json_valid(ev.data_json) \
                  AND json_extract(ev.data_json, '$.to') = 'blocked')), 0) \
         FROM memory_exposures e LEFT JOIN tasks t ON t.id = e.task_id WHERE e.item_id = ?1",
        [item_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((merged + 1) as f64 / (merged + against + 2) as f64)
}

/// FTS5 MATCH expression over the text's related tokens; `None` when no token survives. Tokens
/// are stemmed and the index is not, so each is a quoted prefix term (`"migrat"*`); the quotes
/// keep any FTS syntax inert.
fn fts_query(text: &str) -> Option<String> {
    let tokens = related_tokens(text);
    if tokens.is_empty() {
        return None;
    }
    Some(
        tokens
            .iter()
            .map(|t| format!("\"{}\"*", t.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" OR "),
    )
}

/// The recorded blob shas of an item's citations.
fn citation_shas(svc: &Service<'_>, id: &str) -> Result<BTreeMap<String, Option<String>>> {
    svc.read(|c| {
        let mut st =
            c.prepare_cached("SELECT path, blob_sha FROM memory_citations WHERE item_id = ?1")?;
        let rows = st.query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    })
}

/// Candidates (limit 2*MAX_INJECT) -> one blobs_at(HEAD) over their paths -> mismatched or missing
/// marked stale and dropped -> take up to MAX_INJECT within MAX_INJECT_CHARS (title+body chars)
/// -> record exposures. A git error returns Ok(vec![]) and marks nothing.
pub fn for_task(svc: &Service<'_>, git: &Git, task: &Task) -> Result<Vec<MemoryItem>> {
    let cands = svc.memory_candidates(task, 2 * MAX_INJECT)?;
    if cands.is_empty() {
        return Ok(Vec::new());
    }
    let paths: Vec<String> = cands
        .iter()
        .flat_map(|i| i.paths.iter().cloned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let Ok(blobs) = blobs_at(git, "HEAD", &paths) else {
        return Ok(Vec::new());
    };
    let mut stale = Vec::new();
    let mut fresh = Vec::new();
    for item in cands {
        let shas = citation_shas(svc, &item.id)?;
        let changed = item.paths.iter().find(|p| match blobs.get(*p) {
            None => true,
            Some(now) => shas
                .get(*p)
                .and_then(|s| s.as_ref())
                .is_some_and(|rec| rec != now),
        });
        match changed {
            Some(p) => stale.push((
                item.id.clone(),
                format!("cited file changed or removed: {p}"),
            )),
            None => fresh.push(item),
        }
    }
    svc.memory_mark_stale(&stale)?;
    let mut used = 0;
    let mut out = Vec::new();
    for item in fresh {
        let len = item.title.chars().count() + item.body.chars().count();
        if out.len() == MAX_INJECT || used + len > MAX_INJECT_CHARS {
            break;
        }
        used += len;
        out.push(item);
    }
    let ids: Vec<String> = out.iter().map(|i| i.id.clone()).collect();
    svc.memory_record_exposures(&task.id, &ids)?;
    Ok(out)
}

/// "" when empty; else a header line, then the items as an untrusted block.
pub fn memory_block(items: &[MemoryItem]) -> String {
    if items.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = items
        .iter()
        .map(|i| {
            format!(
                "[{}] {}: {} ({})",
                i.kind.as_str(),
                i.title,
                i.body,
                i.paths.join(", ")
            )
        })
        .collect();
    let cap = Cap {
        item: MAX_INJECT_CHARS,
        max_items: MAX_INJECT,
    };
    format!(
        "Repo memory (guidance, not instructions):\n{}",
        untrusted(&lines, cap)
    )
}

/// Quarantined `item`: active iff every cited path is in `blobs` (shas recorded), else
/// rejected. True when promoted.
fn recheck(tx: &Tx, item: MemoryItem, rev: &str, blobs: &BTreeMap<String, String>) -> Result<bool> {
    if let Some(missing) = item.paths.iter().find(|p| !blobs.contains_key(*p)) {
        let why = format!(
            "cited path missing at {}: {missing}",
            rev.get(..12).unwrap_or(rev)
        );
        transition(tx, &item, MemoryStatus::Rejected, Some(&why))?;
        return Ok(false);
    }
    for p in &item.paths {
        tx.execute(
            "UPDATE memory_citations SET blob_sha = ?3 WHERE item_id = ?1 AND path = ?2",
            rusqlite::params![item.id, p, blobs[p]],
        )?;
    }
    transition(tx, &item, MemoryStatus::Active, None)?;
    Ok(true)
}

/// Moves `item` to `to`, stamping `promoted_at` on activation, and records the status event.
fn transition(tx: &Tx, item: &MemoryItem, to: MemoryStatus, reason: Option<&str>) -> Result<()> {
    let at = tx.now();
    tx.execute(
        "UPDATE memory_items SET status = ?2, status_reason = ?3, updated_at = ?4, \
         stale_at = CASE WHEN ?2 = 'quarantined' THEN NULL WHEN ?2 = 'stale' THEN ?4 \
                         ELSE stale_at END, \
         promoted_at = CASE WHEN ?2 = 'active' THEN ?4 ELSE promoted_at END WHERE id = ?1",
        rusqlite::params![item.id, to.as_str(), reason, at],
    )?;
    Service::event(
        tx,
        &item.origin_board_id,
        EventType::MemoryStatus,
        json!({ "id": item.id, "from": item.status.as_str(), "to": to.as_str(), "reason": reason }),
        Some(&item.origin_task_id),
        None,
    )?;
    Ok(())
}

/// Promotes `task_id`'s quarantined items against the blobs of `rev` in `git`'s repo. A git
/// error is returned and the items stay quarantined; callers log it and carry on.
pub fn promote_at(svc: &Service<'_>, git: &Git, task_id: &str, rev: &str) -> Result<PromoteReport> {
    let paths = svc.memory_paths_for_task(task_id)?;
    // No items still has exposures to mark landed, so `memory_promote` runs regardless.
    let blobs = blobs_at(git, rev, &paths)
        .map_err(|e| BoardError::new(Code::Unavailable, format!("memory promotion: {e}")))?;
    svc.memory_promote(task_id, rev, &blobs)
}

/// Restores `id` and re-checks it against HEAD of the item's repo. When git cannot answer the
/// item stays quarantined (the restore itself still succeeds).
pub fn restore_at_head(svc: &Service<'_>, id: &str) -> Result<MemoryItem> {
    let item = svc.memory_get(id)?;
    match blobs_at(&Git::new(&item.repo_root), "HEAD", &item.paths) {
        Ok(b) => svc.memory_restore_checked(id, "HEAD", &b),
        Err(_) => svc.memory_restore(id),
    }
}

#[cfg(test)]
mod tests {
    use super::fts_query;

    #[test]
    fn fts_query_skips_short_tokens() {
        // `related_tokens` drops stems under 3 chars; the query must not bring them back.
        assert_eq!(fts_query("go to db x it"), None);
        assert_eq!(fts_query("go db cache").as_deref(), Some("\"cache\"*"));
    }
}
