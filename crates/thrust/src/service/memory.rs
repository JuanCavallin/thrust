//! Repo memory: items a worker proposes about the code. They start quarantined and are cited to
//! repo files. This module lists, rejects and restores them, promotes them to active against the
//! blobs of a landed revision, marks them stale when a cited file changes, and ranks and injects
//! the active ones into a task's context.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::json;
use thrust_core::recall::{RRF_K, rrf_tied};
use thrust_core::related::{
    RelatedQuery, RelatedTask, Strength, THRESHOLDS, find_related_with, related_tokens,
};
use thrust_core::scope::{Scope, to_repo_path};
use thrust_core::state::TaskStatus;
use thrust_git::{Git, tree::blobs_at};
use thrust_store::rusqlite::OptionalExtension;
use thrust_store::{Conn, EventType, Tx, rusqlite};

use super::settings::RepoSettings;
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
/// Downvotes net of landed exposures at which an item is no longer injected.
pub const MAX_NET_DOWNVOTES: i64 = 3;
/// Slots agent items whose rate has not beaten [`PRIOR_RATE`] may take.
pub const MAX_UNPROVEN_AGENT: usize = 1;
/// The smoothed rate of an item never decided.
pub const PRIOR_RATE: f64 = 0.5;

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

/// Where a proposal comes from.
#[derive(Clone, Copy)]
enum Origin<'a> {
    Task(&'a str),
    /// A session without a task, in the repository with this root.
    Session(&'a str),
}

impl Service<'_> {
    /// Records a quarantined memory item from `task_id`, or reinforces a strongly matching
    /// non-rejected item of the same repo. Caps count every row, whatever its status. With
    /// the judge on (`THRUST_JUDGE`, `experiments.judge`), a match in the weak band also goes to the judge (service/judge.rs).
    pub fn memory_propose(
        &self,
        task_id: &str,
        session: &str,
        m: &NewMemory,
    ) -> Result<ProposeOutcome> {
        let judge = super::judge::Judge::resolve(|| {
            let root = self
                .read(|c| Ok(super::must_board(c, &must_task(c, task_id)?.board_id)?.repo_root))
                .ok()?;
            RepoSettings::read(&super::unblock::main_worktree(&root)?).ok()
        });
        self.memory_propose_with(task_id, session, m, judge.as_ref())
    }

    /// Records a finding of a session that holds no task. It stays quarantined until the paths
    /// it names land ([`promote_landed`]) or a person approves it ([`approve_at_head`]).
    pub fn memory_propose_untasked(
        &self,
        repo_root: &str,
        session: &str,
        m: &NewMemory,
    ) -> Result<ProposeOutcome> {
        self.memory_propose_rule(Origin::Session(repo_root), session, m, &mut None)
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
        let outcome = self.memory_propose_rule(Origin::Task(task_id), session, m, &mut weak)?;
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
        origin: Origin<'_>,
        session: &str,
        m: &NewMemory,
        weak: &mut Option<(String, f64)>,
    ) -> Result<ProposeOutcome> {
        let paths = validate(m)?;
        thrust_core::memguard::check(&m.title, &m.body, &paths)
            .map_err(|why| BoardError::new(Code::Invalid, why))?;
        self.tx(|tx| {
            *weak = None;
            // An untasked finding has the empty board and its session as the task.
            let (repo_root, board_id, origin_id, origin_name) = match origin {
                Origin::Task(id) => {
                    let task = must_task(tx, id)?;
                    if matches!(task.status, TaskStatus::Done | TaskStatus::Cancelled) {
                        return err(
                            Code::Conflict,
                            format!("task {id} is {}", task.status.as_str()),
                        );
                    }
                    let board = super::must_board(tx, &task.board_id)?;
                    (board.repo_root, board.id, task.id, format!("task {}", task.key))
                }
                Origin::Session(root) => {
                    let unit = super::sessionlog::session_unit(session);
                    (root.to_owned(), String::new(), unit, "no task".to_owned())
                }
            };
            let at = tx.now();

            let existing: Vec<RelatedTask> =
                query_items(tx, "repo_root = ?1 AND status <> 'rejected'", &[&repo_root])?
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
                [session, &origin_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            if for_task as usize >= MAX_PER_TASK {
                return err(
                    Code::Conflict,
                    format!(
                        "session already proposed {MAX_PER_TASK} memory items for {origin_name}"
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
                "SELECT COUNT(*) FROM memory_items WHERE origin_board_id = ?1 AND source = 'agent'",
                [&board_id],
                |r| r.get(0),
            )?;
            if !board_id.is_empty() && on_board as usize >= MAX_PER_BOARD {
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
                    repo_root,
                    board_id,
                    origin_id,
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
            if !board_id.is_empty() {
                Self::event(
                    tx,
                    &board_id,
                    EventType::MemoryProposed,
                    json!({ "id": id, "kind": m.kind.as_str(), "paths": paths }),
                    Some(&origin_id),
                    Some(session),
                )?;
            }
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

    /// Active, not superseded repo items that match the task (a cited path in its scope or an
    /// FTS5 hit on title+acceptance tokens), ranked by source tier (failure, cochange, outcome,
    /// then agent), then by reciprocal rank fusion of three rankings: scope match (reinforced
    /// first), bm25, and cited-path overlap (the share of an item's cited paths in the scope).
    /// Items at [`MAX_NET_DOWNVOTES`] or more downvotes net of landed exposures are left out, and
    /// agent items whose smoothed rate ([`exposure_counts`]) does not exceed the prior fill at most
    /// [`MAX_UNPROVEN_AGENT`] slot. At most `limit`.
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
            struct Cand {
                item: MemoryItem,
                tier: u8,
                in_scope: bool,
                overlap: f64,
                fts: Option<f64>,
                proven: bool,
            }
            let mut cands: Vec<Cand> = Vec::new();
            for item in query_items(
                c,
                "repo_root = ?1 AND status = 'active' AND superseded_by IS NULL",
                &[&repo_root],
            )? {
                let inside = scope.as_ref().map_or(0, |s| {
                    item.paths
                        .iter()
                        .filter(|p| to_repo_path(p).is_ok_and(|rp| s.matches(&rp)))
                        .count()
                });
                let fts = bm25.get(&item.id).copied();
                if inside == 0 && fts.is_none() {
                    continue;
                }
                let source = item_source(c, &item.id)?;
                let (merged, against) = exposure_counts(c, &item.id)?;
                if against - merged >= MAX_NET_DOWNVOTES {
                    continue;
                }
                let rate = (merged + 1) as f64 / (merged + against + 2) as f64;
                cands.push(Cand {
                    tier: source_tier(&source),
                    in_scope: inside > 0,
                    overlap: inside as f64 / item.paths.len().max(1) as f64,
                    fts,
                    proven: source != "agent" || rate > PRIOR_RATE,
                    item,
                });
            }
            // Each ranking as tie groups, so equals never order each other by id.
            let groups = |v: Vec<&Cand>, key: &dyn Fn(&Cand) -> (f64, i64)| -> Vec<Vec<String>> {
                let mut v: Vec<((f64, i64), &Cand)> = v.into_iter().map(|c| (key(c), c)).collect();
                v.sort_by(|a, b| {
                    a.0.0
                        .total_cmp(&b.0.0)
                        .then(a.0.1.cmp(&b.0.1))
                        .then(a.1.item.id.cmp(&b.1.item.id))
                });
                let mut out: Vec<Vec<String>> = Vec::new();
                let mut last: Option<(f64, i64)> = None;
                for (k, c) in v {
                    if last != Some(k) {
                        out.push(Vec::new());
                        last = Some(k);
                    }
                    out.last_mut().expect("pushed").push(c.item.id.clone());
                }
                out
            };
            let by_scope = groups(cands.iter().filter(|c| c.in_scope).collect(), &|c| {
                (0.0, -c.item.reinforced)
            });
            let by_fts = groups(cands.iter().filter(|c| c.fts.is_some()).collect(), &|c| {
                (c.fts.unwrap_or(f64::INFINITY), 0)
            });
            let by_overlap = groups(cands.iter().filter(|c| c.overlap > 0.0).collect(), &|c| {
                (-c.overlap, 0)
            });
            let fused: BTreeMap<String, f64> = rrf_tied(&[by_scope, by_fts, by_overlap], RRF_K)
                .into_iter()
                .collect();
            cands.sort_by(|a, b| {
                let (fa, fb) = (fused[&a.item.id], fused[&b.item.id]);
                a.tier
                    .cmp(&b.tier)
                    .then(fb.total_cmp(&fa))
                    .then(a.item.id.cmp(&b.item.id))
            });
            let mut unproven = 0;
            let mut out = Vec::new();
            for c in cands {
                if out.len() == limit {
                    break;
                }
                if !c.proven {
                    if unproven == MAX_UNPROVEN_AGENT {
                        continue;
                    }
                    unproven += 1;
                }
                out.push(c.item);
            }
            Ok(out)
        })
    }

    /// Sets each item's `downvotes` to the exposed tasks that went red or blocked after being
    /// shown it; returns how many items changed.
    pub fn memory_sync_downvotes(&self, repo_root: &str) -> Result<usize> {
        self.tx(|tx| {
            let mut st = tx.prepare_cached(
                "SELECT id, downvotes FROM memory_items WHERE repo_root = ?1 AND status = 'active'",
            )?;
            let rows: Vec<(String, i64)> = st
                .query_map([repo_root], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let mut n = 0;
            for (id, old) in rows {
                let (_, against) = exposure_counts(tx, &id)?;
                if against != old {
                    tx.execute(
                        "UPDATE memory_items SET downvotes = ?2 WHERE id = ?1",
                        rusqlite::params![id, against],
                    )?;
                    n += 1;
                }
            }
            Ok(n)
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

/// (merged, against) over the tasks shown the item: merged counts exposures whose task landed,
/// against each exposed task that went red at the gate or was blocked after the exposure. The
/// same goes for a session that was shown an item naming a failure and still ended with it. The
/// smoothed rate is `(merged+1)/(merged+against+2)`; an item never decided sits at 0.5.
fn exposure_counts(c: &Conn, item_id: &str) -> Result<(i64, i64)> {
    Ok(c.query_row(
        "SELECT COALESCE(SUM(e.landed), 0), COALESCE(SUM( \
           EXISTS(SELECT 1 FROM merge_items m WHERE m.board_id = t.board_id \
                  AND m.task_id = e.task_id AND m.state = 'red' AND m.updated_at >= e.at) \
           OR EXISTS(SELECT 1 FROM events ev WHERE ev.board_id = t.board_id \
                  AND ev.task_id = e.task_id \
                  AND ev.type = 'task.status' AND ev.at >= e.at \
                  AND json_valid(ev.data_json) \
                  AND json_extract(ev.data_json, '$.to') = 'blocked') \
           OR EXISTS(SELECT 1 FROM session_failures sf JOIN memory_items i ON i.id = e.item_id \
                  WHERE sf.unit = e.task_id AND sf.repo_root = i.repo_root \
                  AND sf.state = 'failing' AND sf.at >= e.at \
                  AND instr(i.title || char(10) || i.body, substr(sf.signature, 1, 60)) > 0)), 0) \
         FROM memory_exposures e LEFT JOIN tasks t ON t.id = e.task_id WHERE e.item_id = ?1",
        [item_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?)
}

/// The item's evidence tier (`agent` when unknown).
fn item_source(c: &Conn, item_id: &str) -> Result<String> {
    Ok(c.query_row(
        "SELECT source FROM memory_items WHERE id = ?1",
        [item_id],
        |r| r.get(0),
    )?)
}

/// Lower ranks first: evidence the board derived before what an agent wrote.
fn source_tier(source: &str) -> u8 {
    match source {
        "failure" => 0,
        "cochange" => 1,
        "outcome" => 2,
        _ => 3,
    }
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
    if let Some(b) = svc.get_board(&task.board_id)? {
        // Evidence first: the ledger's known failures as items, and the downvotes of what
        // was shown before. Neither may cost the worker its memory section.
        if let Err(e) = sync_failure_items(svc, &b.repo_root) {
            crate::hooks::log_error(svc.store().path(), "memory", &e.to_string());
        }
        svc.memory_sync_downvotes(&b.repo_root)?;
    }
    let cands = svc.memory_candidates(task, 2 * MAX_INJECT)?;
    if cands.is_empty() {
        return Ok(Vec::new());
    }
    let Some((fresh, stale)) = by_freshness(svc, git, cands)? else {
        return Ok(Vec::new());
    };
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

/// Items split into those whose cited files are at HEAD what they were when the item was
/// checked, and (id, reason) of the others. `None` when git cannot say.
#[allow(clippy::type_complexity)]
fn by_freshness(
    svc: &Service<'_>,
    git: &Git,
    cands: Vec<MemoryItem>,
) -> Result<Option<(Vec<MemoryItem>, Vec<(String, String)>)>> {
    let paths: Vec<String> = cands
        .iter()
        .flat_map(|i| i.paths.iter().cloned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let Ok(blobs) = blobs_at(git, "HEAD", &paths) else {
        return Ok(None);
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
    Ok(Some((fresh, stale)))
}

/// Lessons a session is shown at its start, and their size (title and body characters).
const MAX_START: usize = 3;
const MAX_START_BYTES: usize = 1000;

/// At most [`MAX_START`] active lessons of the repository for a session that starts, as one
/// untrusted block under [`MAX_START_BYTES`]; empty when there is none or the unit was shown
/// some already. Items that do not fit the checkout are left out but not marked stale: it may
/// be on any branch.
pub fn for_session(svc: &Service<'_>, git: &Git, repo_root: &str, unit: &str) -> Result<String> {
    if svc.memory_has_exposures(unit)? {
        return Ok(String::new());
    }
    let mut ranked: Vec<(u8, i64, MemoryItem)> = svc.read(|c| {
        let mut out = Vec::new();
        for item in query_items(
            c,
            "repo_root = ?1 AND status = 'active' AND superseded_by IS NULL",
            &[&repo_root],
        )? {
            let (merged, against) = exposure_counts(c, &item.id)?;
            if against - merged < MAX_NET_DOWNVOTES {
                out.push((
                    source_tier(&item_source(c, &item.id)?),
                    against - merged,
                    item,
                ));
            }
        }
        Ok(out)
    })?;
    if ranked.is_empty() {
        return Ok(String::new());
    }
    ranked.sort_by(|a, b| {
        (a.0, a.1)
            .cmp(&(b.0, b.1))
            .then(b.2.reinforced.cmp(&a.2.reinforced))
            .then(b.2.updated_at.cmp(&a.2.updated_at))
            .then(a.2.id.cmp(&b.2.id))
    });
    ranked.truncate(4 * MAX_START);
    let cands = ranked.into_iter().map(|(_, _, i)| i).collect();
    let Some((fresh, _)) = by_freshness(svc, git, cands)? else {
        return Ok(String::new());
    };
    let mut shown: Vec<MemoryItem> = Vec::new();
    let mut block = String::new();
    for item in fresh {
        shown.push(item);
        let next = memory_block(&shown);
        if next.len() > MAX_START_BYTES {
            shown.pop();
        } else {
            block = next;
        }
        if shown.len() == MAX_START {
            break;
        }
    }
    let ids: Vec<String> = shown.iter().map(|i| i.id.clone()).collect();
    svc.memory_record_exposures(unit, &ids)?;
    Ok(block)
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
    if item.kind == MemoryKind::Gotcha && !gotcha_linked(tx, &item)? {
        transition(
            tx,
            &item,
            MemoryStatus::Rejected,
            Some("a gotcha names no failure signature or test id the board has seen"),
        )?;
        return Ok(false);
    }
    activate(tx, item, rev, blobs)
}

/// Makes an item active with its files as `blobs` has them, or rejects it when one is missing.
fn activate(
    tx: &Tx,
    item: MemoryItem,
    rev: &str,
    blobs: &BTreeMap<String, String>,
) -> Result<bool> {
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
    supersede_older(tx, &item)?;
    Ok(true)
}

/// Whether a gotcha names evidence the board has: a test id from the repo's gate results or
/// the start of a failure signature from its ledger. Short ids and signatures do not count.
fn gotcha_linked(c: &Conn, item: &MemoryItem) -> Result<bool> {
    let text = format!("{}\n{}", item.title, item.body);
    Ok(c.query_row(
        "SELECT EXISTS (SELECT 1 FROM test_results tr JOIN tasks t ON t.id = tr.task_id \
           JOIN boards b ON b.id = t.board_id \
           WHERE b.repo_root = ?1 AND length(tr.test_id) >= 4 AND instr(?2, tr.test_id) > 0) \
         OR EXISTS (SELECT 1 FROM failure_signatures f WHERE f.repo_root = ?1 \
           AND length(f.signature) >= 12 AND f.signature <> 'unclassified' \
           AND instr(?2, substr(f.signature, 1, 60)) > 0) \
         OR EXISTS (SELECT 1 FROM session_failures f WHERE f.repo_root = ?1 \
           AND length(f.signature) >= 12 AND instr(?2, substr(f.signature, 1, 60)) > 0)",
        rusqlite::params![item.repo_root, text],
        |r| r.get(0),
    )?)
}

/// Title tokens two items must share (Jaccard) for the newer to supersede the older.
const SUPERSEDE_SIMILARITY: f64 = 0.5;

/// A newly active item supersedes older active items of its repo it contradicts: same kind,
/// same cited paths and a similar title. They keep their rows and are never injected again.
fn supersede_older(tx: &Tx, item: &MemoryItem) -> Result<()> {
    let mine = related_tokens(&item.title);
    if mine.is_empty() {
        return Ok(());
    }
    let others = query_items(
        tx,
        "repo_root = ?1 AND kind = ?2 AND status = 'active' AND superseded_by IS NULL \
         AND id <> ?3",
        &[&item.repo_root, &item.kind.as_str(), &item.id],
    )?;
    for o in others {
        if o.paths != item.paths {
            continue;
        }
        let theirs = related_tokens(&o.title);
        let union = mine.union(&theirs).count();
        let shared = mine.intersection(&theirs).count();
        if union > 0 && shared as f64 / union as f64 >= SUPERSEDE_SIMILARITY {
            tx.execute(
                "UPDATE memory_items SET superseded_by = ?2, updated_at = ?3 WHERE id = ?1",
                rusqlite::params![o.id, item.id, tx.now()],
            )?;
            if o.origin_board_id.is_empty() {
                continue;
            }
            Service::event(
                tx,
                &o.origin_board_id,
                EventType::MemoryStatus,
                json!({ "id": o.id, "supersededBy": item.id }),
                Some(&o.origin_task_id),
                None,
            )?;
        }
    }
    Ok(())
}

/// The id of the memory item of a known failure (one per repo and signature).
fn failure_item_id(repo_root: &str, signature: &str) -> String {
    format!(
        "mf_{}",
        thrust_core::outcome::hash_hex(format!("{repo_root}\n{signature}").as_bytes())
    )
}

/// Makes each known failure of the repo an active `source = 'failure'` gotcha, cited to its
/// resolutions' paths at their blobs then (so it goes stale like any item when they change),
/// and moves failure items that are no longer known to stale.
pub fn sync_failure_items(svc: &Service<'_>, repo_root: &str) -> Result<()> {
    let known = super::failures::known(svc, repo_root)?;
    svc.tx(|tx| {
        let now = tx.now();
        let mut live: BTreeSet<String> = BTreeSet::new();
        for k in &known {
            // An item needs a task and board as its origin. A failure only direct commits
            // resolved has neither; it stays in the ledger.
            let Some((first, origin)) = k
                .resolutions
                .iter()
                .find_map(|r| r.task_id.as_ref().map(|t| (r, t)))
            else {
                continue;
            };
            let Some(board) = tx
                .query_row("SELECT board_id FROM tasks WHERE id = ?1", [origin], |r| {
                    r.get::<_, String>(0)
                })
                .optional()?
            else {
                continue;
            };
            let mut cites: BTreeMap<String, String> = BTreeMap::new();
            for r in &k.resolutions {
                let blobs: String = tx.query_row(
                    "SELECT blobs_json FROM failure_resolutions \
                     WHERE repo_root = ?1 AND signature = ?2 AND task_id IS ?3 \
                       AND commit_sha = ?4",
                    rusqlite::params![repo_root, k.signature, r.task_id, r.commit],
                    |r| r.get(0),
                )?;
                let blobs: BTreeMap<String, String> =
                    serde_json::from_str(&blobs).unwrap_or_default();
                cites.extend(blobs);
            }
            if cites.is_empty() {
                continue;
            }
            let id = failure_item_id(repo_root, &k.signature);
            live.insert(id.clone());
            let line = k.signature.lines().next().unwrap_or_default();
            let title =
                thrust_core::failures::clip(&format!("Known failure: {line}"), MAX_TITLE_CHARS);
            let body = thrust_core::failures::render_known(k, MAX_BODY_BYTES - 124);
            let old: Option<(String, String)> = tx
                .query_row(
                    "SELECT body, status FROM memory_items WHERE id = ?1",
                    [&id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            match old {
                Some((b, st)) if b == body && st == "active" => continue,
                Some(_) => {
                    tx.execute(
                        "UPDATE memory_items SET title = ?2, body = ?3, status = 'active', \
                         status_reason = NULL, stale_at = NULL, superseded_by = NULL, \
                         updated_at = ?4, promoted_at = ?4 WHERE id = ?1",
                        rusqlite::params![id, title, body, now],
                    )?;
                    tx.execute("DELETE FROM memory_citations WHERE item_id = ?1", [&id])?;
                }
                None => {
                    tx.execute(
                        "INSERT INTO memory_items (id, repo_root, origin_board_id, \
                         origin_task_id, kind, title, body, status, proposed_by, reinforced, \
                         promoted_at, created_at, updated_at, source) \
                         VALUES (?1, ?2, ?3, ?4, 'gotcha', ?5, ?6, 'active', 'ledger', 0, \
                         ?7, ?7, ?7, 'failure')",
                        rusqlite::params![id, repo_root, board, first.task_id, title, body, now],
                    )?;
                }
            }
            for (path, blob) in &cites {
                tx.execute(
                    "INSERT INTO memory_citations (item_id, path, blob_sha) VALUES (?1, ?2, ?3)",
                    rusqlite::params![id, path, blob],
                )?;
            }
        }
        let gone = query_items(
            tx,
            "repo_root = ?1 AND source = 'failure' AND status = 'active'",
            &[&repo_root],
        )?;
        for item in gone {
            if !live.contains(&item.id) {
                transition(
                    tx,
                    &item,
                    MemoryStatus::Stale,
                    Some("no longer a known failure"),
                )?;
            }
        }
        Ok(())
    })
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
    if item.origin_board_id.is_empty() {
        return Ok(());
    }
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

/// A person's yes to a finding proposed without a task. Its files must exist at HEAD.
pub fn approve_at_head(svc: &Service<'_>, id: &str) -> Result<MemoryItem> {
    let item = svc.memory_get(id)?;
    let blobs =
        blobs_at(&Git::new(&item.repo_root), "HEAD", &item.paths).map_err(super::merge::git_err)?;
    svc.tx(|tx| {
        let item = get_item(tx, id)?;
        if item.status != MemoryStatus::Quarantined || !item.origin_board_id.is_empty() {
            return err(
                Code::Conflict,
                format!(
                    "memory item {id} is {}; only a quarantined item proposed without a task is \
                     approved by hand",
                    item.status.as_str()
                ),
            );
        }
        // The person's word stands in for the evidence a gotcha otherwise needs.
        activate(tx, item, "HEAD", &blobs)?;
        get_item(tx, id)
    })
}

/// Activates the quarantined findings of sessions without a task whose cited paths a commit on
/// the main branch touched since they were proposed.
pub(super) fn promote_landed(svc: &Service<'_>, repo_root: &str) -> Result<()> {
    let items = svc.read(|c| {
        query_items(
            c,
            "repo_root = ?1 AND origin_board_id = '' AND status = 'quarantined'",
            &[&repo_root],
        )
    })?;
    if items.is_empty() {
        return Ok(());
    }
    let git = Git::new(repo_root);
    let Some(tip) = super::landings::main_tip(&git)? else {
        return Ok(());
    };
    for item in items {
        let landed = super::sessionlog::touched_since(&git, &tip, &item.created_at, &item.paths)?;
        // Every path it names must have landed, as one of them alone says nothing of the rest.
        if !landed.is_some_and(|(_, touched)| item.paths.iter().all(|p| touched.contains(p))) {
            continue;
        }
        let blobs = blobs_at(&git, &tip, &item.paths).map_err(super::merge::git_err)?;
        svc.tx(|tx| recheck(tx, item, &tip, &blobs).map(|_| ()))?;
    }
    Ok(())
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
