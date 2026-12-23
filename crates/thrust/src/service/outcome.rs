//! Task outcomes (`task_outcomes`, schema v10). [`record`] runs inside the transaction that
//! lands a merge item or fails it for good; [`list`] reads a board's records for `board report`.
//!
//! Each record also gets a [`Ledger`]: the task's fingerprint and what its sessions, steps,
//! evidence, proposals, events and merge items add up to, built from those tables when the
//! outcome is recorded. `task_outcomes` has no column for it, so it is stored as JSON in `meta`
//! under [`LEDGER_KEY`]`<task id>`, written in the same statement batch as the row; [`load`]
//! returns the rows with their ledgers.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use thrust_core::outcome::{
    Fingerprint as Config, Outcome, OutcomeRecord, PLAN_RULES_VERSION, hash_hex,
};
use thrust_core::setup::{Settings, model_for_tier};
use thrust_store::{Conn, Tx, rusqlite};

use super::activity::{self, OutputByKind};
use super::{MergeItem, Result, Service, Task};

/// The `meta` key prefix of a task's [`Ledger`] JSON.
pub const LEDGER_KEY: &str = "outcome.ledger:";

/// A task's headless spend over its sessions: tokens in, tokens out, cost, first start.
type Spend = (i64, i64, Option<f64>, Option<String>);

const SPEND: &str = "SELECT COALESCE(SUM(tokens_in), 0), COALESCE(SUM(tokens_out), 0),
       SUM(cost_usd), MIN(started_at)
     FROM run_sessions WHERE task_id = ?1";

const COLS: &str = "o.task_id, o.board_id, o.key, o.outcome, o.attempts, o.fix_of, o.gate_sha, \
     o.reason, o.tokens_in, o.tokens_out, o.cost_usd, o.started_at, o.at";

fn spend_from(r: &rusqlite::Row<'_>) -> rusqlite::Result<Spend> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
}

/// Ok and failed evidence of one kind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Tally {
    pub ok: u32,
    pub failed: u32,
}

/// What a task's outcome adds up to beyond the `task_outcomes` row.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Ledger {
    /// [`fingerprint`] of the task's write scope: tasks over the same files share it across
    /// boards and re-plans.
    pub fingerprint: String,
    /// Headless sessions on the task, and the interruptions they were requeued for.
    pub sessions: u32,
    pub interruptions: u32,
    /// First-turn cache write and read, summed over the sessions: the cost of each spin-up.
    pub first_turn_cache_write: u64,
    pub first_turn_cache_read: u64,
    /// Output tokens by kind, summed over the sessions (an estimate, see `activity`).
    pub output: OutputByKind,
    pub compactions: u32,
    /// Tool calls by tool, from the steps kept (the newest 40 per session).
    pub tool_calls: BTreeMap<String, u32>,
    /// Kept steps that ended in an error or a non-zero exit.
    pub failed_tool_calls: u32,
    /// Evidence by kind (commit, test, verify, ...).
    pub evidence: BTreeMap<String, Tally>,
    /// Task and memory proposals made from the task.
    pub task_proposals: u32,
    pub memory_proposals: u32,
    /// The task's board events by type.
    pub events: BTreeMap<String, u32>,
    /// Merge items of the task, and fix tasks whose chain starts at it.
    pub merge_items: u32,
    pub fix_tasks: u32,
    /// Wasted tool calls over the sessions (see `activity`).
    pub wasted_turns: u32,
    /// Cache reads and writes summed over the sessions that recorded them; `None` when none
    /// did (unknown, not zero).
    pub cache_read_tokens: Option<u64>,
    pub cache_creation_tokens: Option<u64>,
    /// The largest context any session reached, when one recorded it.
    pub peak_ctx_tokens: Option<u64>,
    /// Model turns summed over the sessions that recorded them.
    pub turns: Option<u32>,
    /// The config the task ran with.
    pub config: Config,
}

/// One `task_outcomes` row with its [`Ledger`].
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutcomeEntry {
    #[serde(flatten)]
    pub record: OutcomeRecord,
    /// Default (an empty fingerprint) for a row recorded before the ledger existed.
    pub ledger: Ledger,
}

/// A stable 16-hex-digit FNV-1a hash of `scope`: separators unified to `/`, a leading `./`
/// dropped, sorted and deduplicated, so order and spelling do not change it.
pub fn fingerprint(scope: &[String]) -> String {
    let mut paths: Vec<String> = scope
        .iter()
        .map(|p| {
            let p = p.trim().replace('\\', "/");
            p.strip_prefix("./").unwrap_or(&p).to_owned()
        })
        .filter(|p| !p.is_empty())
        .collect();
    paths.sort();
    paths.dedup();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in paths.join("\n").bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// The task's [`Config`] from the repo's `.thrust` settings and skills and the task's plan.
fn config(c: &Conn, task: &Task) -> Config {
    let (ctx_off, ctx_on) = ctx_switches(c, &task.id);
    use crate::service::setup::SETTINGS_FILE;
    use thrust_core::setup::skill::{REPO_ARCHITECTURE, SELF_TEST};
    let root: Option<String> = c
        .query_row(
            "SELECT repo_root FROM boards WHERE id = ?1",
            [&task.board_id],
            |r| r.get(0),
        )
        .ok();
    let root = root.map(std::path::PathBuf::from);
    let settings = root
        .as_ref()
        .and_then(|r| std::fs::read_to_string(r.join(SETTINGS_FILE)).ok())
        .and_then(|t| serde_json::from_str::<Settings>(&t).ok());
    let extra = |k: &str| {
        let v = task.plan.as_ref()?.extra.get(k)?.as_str()?;
        Some(v.to_owned())
    };
    let tier = extra("tier");
    let tm = settings
        .as_ref()
        .zip(tier.as_deref())
        .and_then(|(s, t)| model_for_tier(s, t));
    // Active tuned parameters change the profile too (docs/tuning.md); a repo that never
    // tuned keeps its hash.
    let tuning = root
        .as_deref()
        .and_then(super::calibrate::tuning::config_part);
    let profile_hash = match (settings.as_ref(), tuning) {
        (None, None) => None,
        (s, t) => {
            let mut v = s.map_or(
                serde_json::json!({}),
                |s| serde_json::json!({"tiers": s.tiers, "gate": s.gate, "merge": s.merge}),
            );
            if let Some(t) = t {
                v["tuning"] = t.into();
            }
            Some(hash_hex(v.to_string().as_bytes()))
        }
    };
    let skills: Vec<Vec<u8>> = root
        .iter()
        .flat_map(|r| {
            [SELF_TEST, REPO_ARCHITECTURE]
                .map(|n| std::fs::read(r.join(".claude/skills").join(n).join("SKILL.md")).ok())
        })
        .flatten()
        .collect();
    Config {
        thrust_version: env!("CARGO_PKG_VERSION").to_owned(),
        skill_hash: (!skills.is_empty()).then(|| hash_hex(&skills.concat())),
        model: tm.map(|m| m.model.clone()),
        effort: extra("effort").or_else(|| tm.and_then(|m| m.effort.clone())),
        tier,
        plan_rules_version: PLAN_RULES_VERSION,
        profile_hash,
        scaffold: !skills.is_empty(),
        plan_scaffold: plan_scaffold(c, &task.board_id),
        ctx_off,
        ctx_on,
    }
}

/// Whether the board's plan scaffold landed (a `scaffolds` row with status `landed`).
fn plan_scaffold(c: &Conn, board_id: &str) -> bool {
    c.query_row(
        "SELECT 1 FROM scaffolds WHERE board_id = ?1 AND status = 'landed' LIMIT 1",
        [board_id],
        |_| Ok(()),
    )
    .is_ok()
}

/// The `off` and `on` lists of the task's latest session with a context manifest
/// (`runner::spawn::record_manifest`); each empty when none was recorded or it cannot be read.
fn ctx_switches(c: &Conn, task_id: &str) -> (Vec<String>, Vec<String>) {
    let data: Option<String> = c
        .query_row(
            "SELECT data_json FROM events WHERE task_id = ?1 AND type = 'observed'
               AND json_extract(data_json, '$.action') = ?2
             ORDER BY at DESC, seq DESC LIMIT 1",
            rusqlite::params![task_id, crate::runner::spawn::MANIFEST_ACTION],
            |r| r.get(0),
        )
        .ok();
    let manifest = data.and_then(|d| serde_json::from_str::<serde_json::Value>(&d).ok());
    let list = |key: &str| -> Vec<String> {
        manifest
            .as_ref()
            .and_then(|v| serde_json::from_value(v.get(key)?.clone()).ok())
            .unwrap_or_default()
    };
    (list("off"), list("on"))
}

fn count(n: i64) -> u32 {
    u32::try_from(n.max(0)).unwrap_or(u32::MAX)
}

/// Builds `task`'s ledger from `run_sessions` (with the activity usage), `run_steps`,
/// `evidence`, `task_proposals`, `memory_items`, `events` and `merge_items`.
pub(crate) fn ledger(c: &Conn, task: &Task) -> Result<Ledger> {
    let mut l = Ledger {
        fingerprint: fingerprint(&task.write_scope),
        ..Ledger::default()
    };
    // Counts and token sums stay far below their types' limits: plain addition.
    for s in activity::load(c, &task.id)? {
        let u = s.usage;
        l.sessions += 1;
        l.interruptions += s.interruptions;
        l.first_turn_cache_write += u.first_turn_cache_write;
        l.first_turn_cache_read += u.first_turn_cache_read;
        l.output.add(&u.output);
        l.compactions += u.compactions;
        l.wasted_turns += u.wasted_turns;
        let sum = |to: &mut Option<u64>, v: Option<u64>| {
            if let Some(v) = v {
                *to = Some(to.unwrap_or(0).saturating_add(v));
            }
        };
        sum(&mut l.cache_read_tokens, s.cache_read_tokens);
        sum(&mut l.cache_creation_tokens, s.cache_creation_tokens);
        if let Some(p) = s.peak_ctx_tokens {
            l.peak_ctx_tokens = Some(l.peak_ctx_tokens.map_or(p, |q| q.max(p)));
        }
        if let Some(t) = s.turns {
            l.turns = Some(l.turns.unwrap_or(0).saturating_add(t));
        }
    }
    l.config = config(c, task);

    let mut st = c.prepare(
        "SELECT st.tool, count(*),
           sum(st.result IS NOT NULL AND (st.result LIKE 'exit %' OR st.result LIKE 'error%'))
         FROM run_steps st JOIN run_sessions s ON s.id = st.session_id
         WHERE s.task_id = ?1 GROUP BY st.tool",
    )?;
    let rows = st.query_map([&task.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    for row in rows {
        let (tool, n, failed): (String, i64, i64) = row?;
        l.tool_calls.insert(tool, count(n));
        l.failed_tool_calls += count(failed);
    }

    let mut st = c.prepare(
        "SELECT kind, ok <> 0, count(*) FROM evidence WHERE task_id = ?1 GROUP BY kind, ok <> 0",
    )?;
    let rows = st.query_map([&task.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    for row in rows {
        let (kind, ok, n): (String, bool, i64) = row?;
        let t = l.evidence.entry(kind).or_default();
        if ok {
            t.ok += count(n);
        } else {
            t.failed += count(n);
        }
    }

    let mut st = c.prepare(
        "SELECT type, count(*) FROM events WHERE board_id = ?1 AND task_id = ?2 GROUP BY type",
    )?;
    let rows = st.query_map([&task.board_id, &task.id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    for row in rows {
        let (ty, n): (String, i64) = row?;
        l.events.insert(ty, count(n));
    }

    let one = |sql: &str| -> Result<u32> { Ok(count(c.query_row(sql, [&task.id], |r| r.get(0))?)) };
    l.task_proposals = one("SELECT count(*) FROM task_proposals WHERE proposed_from_task = ?1")?;
    l.memory_proposals = one("SELECT count(*) FROM memory_items WHERE origin_task_id = ?1")?;
    l.merge_items = one("SELECT count(*) FROM merge_items WHERE task_id = ?1")?;
    l.fix_tasks = one("SELECT count(DISTINCT task_id) FROM merge_items
         WHERE fix_of = ?1 AND task_id <> ?1")?;
    Ok(l)
}

/// Writes `task`'s outcome from its merge item `it`, with its [`Ledger`]. `reason` is why it
/// failed, or the landing's note. Recording the same outcome after the same gate attempts again
/// is a no-op, so the row and its ledger are written once; a different outcome (a failed merge a
/// person approved and that then landed) replaces both.
pub(crate) fn record(
    tx: &Tx,
    it: &MergeItem,
    task: &Task,
    outcome: Outcome,
    reason: Option<&str>,
) -> Result<()> {
    let attempts = it.attempt.max(1);
    let same: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM task_outcomes
           WHERE task_id = ?1 AND outcome = ?2 AND attempts = ?3)",
        rusqlite::params![task.id, outcome.as_str(), attempts],
        |r| r.get(0),
    )?;
    if same {
        return Ok(());
    }
    let (t_in, t_out, cost, started) = tx.query_row(SPEND, [&task.id], spend_from)?;
    let ledger = ledger(tx, task)?;
    tx.execute(
        "INSERT INTO task_outcomes (task_id, board_id, key, outcome, attempts, fix_of, gate_sha,
           reason, tokens_in, tokens_out, cost_usd, started_at, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
         ON CONFLICT(task_id) DO UPDATE SET board_id = excluded.board_id,
           key = excluded.key, outcome = excluded.outcome, attempts = excluded.attempts,
           fix_of = excluded.fix_of, gate_sha = excluded.gate_sha, reason = excluded.reason,
           tokens_in = excluded.tokens_in, tokens_out = excluded.tokens_out,
           cost_usd = excluded.cost_usd, started_at = excluded.started_at, at = excluded.at",
        rusqlite::params![
            task.id,
            task.board_id,
            task.key,
            outcome.as_str(),
            attempts,
            it.fix_of,
            it.gate_sha,
            reason,
            t_in,
            t_out,
            cost,
            started,
            tx.now()
        ],
    )?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![
            format!("{LEDGER_KEY}{}", task.id),
            serde_json::to_string(&ledger).unwrap_or_default()
        ],
    )?;
    Ok(())
}

fn outcome_from(r: &rusqlite::Row<'_>) -> rusqlite::Result<OutcomeRecord> {
    let outcome: String = r.get(3)?;
    Ok(OutcomeRecord {
        task_id: r.get(0)?,
        board_id: r.get(1)?,
        key: r.get(2)?,
        outcome: Outcome::parse(&outcome).ok_or_else(|| {
            rusqlite::Error::FromSqlConversionFailure(
                3,
                rusqlite::types::Type::Text,
                format!("bad outcome: {outcome}").into(),
            )
        })?,
        attempts: u32::try_from(r.get::<_, i64>(4)?).unwrap_or(u32::MAX),
        fix_of: r.get(5)?,
        gate_sha: r.get(6)?,
        reason: r.get(7)?,
        tokens_in: u64::try_from(r.get::<_, i64>(8)?).unwrap_or(0),
        tokens_out: u64::try_from(r.get::<_, i64>(9)?).unwrap_or(0),
        cost_usd: r.get(10)?,
        started_at: r.get(11)?,
        at: r.get(12)?,
        wasted_turns: 0,
    })
}

/// The board's outcome records, oldest first.
pub(crate) fn list(c: &Conn, board_id: &str) -> Result<Vec<OutcomeRecord>> {
    let mut st = c.prepare(&format!(
        "SELECT {COLS} FROM task_outcomes o WHERE o.board_id = ?1 ORDER BY o.at, o.rowid"
    ))?;
    let rows = st.query_map([board_id], outcome_from)?;
    let mut out: Vec<OutcomeRecord> = rows.collect::<std::result::Result<_, _>>()?;
    for (r, e) in out.iter_mut().zip(load(c, board_id)?) {
        r.wasted_turns = e.record.wasted_turns;
    }
    Ok(out)
}

/// The board's outcome records with their ledgers, oldest first. A missing or unreadable
/// ledger reads as the default.
pub fn load(c: &Conn, board_id: &str) -> Result<Vec<OutcomeEntry>> {
    let mut st = c.prepare(&format!(
        "SELECT {COLS}, m.value FROM task_outcomes o
           LEFT JOIN meta m ON m.key = ?2 || o.task_id
         WHERE o.board_id = ?1 ORDER BY o.at, o.rowid"
    ))?;
    let rows = st.query_map(rusqlite::params![board_id, LEDGER_KEY], |r| {
        let ledger: Option<String> = r.get(13)?;
        let ledger: Ledger = ledger
            .and_then(|l| serde_json::from_str(&l).ok())
            .unwrap_or_default();
        let mut record = outcome_from(r)?;
        record.wasted_turns = ledger.wasted_turns;
        Ok(OutcomeEntry { record, ledger })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

impl Service<'_> {
    /// The board's outcome records, oldest first.
    pub fn outcomes(&self, board_id: &str) -> Result<Vec<OutcomeRecord>> {
        self.read(|c| list(c, board_id))
    }

    /// The board's outcome records with their ledgers, oldest first.
    pub fn outcome_ledger(&self, board_id: &str) -> Result<Vec<OutcomeEntry>> {
        self.read(|c| load(c, board_id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn fingerprint_ignores_order_spelling_and_duplicates() {
        let a = fingerprint(&scope(&["src/a.rs", "src/b.rs"]));
        assert_eq!(a.len(), 16);
        let b = fingerprint(&scope(&["./src/b.rs", "src\\a.rs", "src/a.rs "]));
        assert_eq!(a, b);
        assert_ne!(a, fingerprint(&scope(&["src/a.rs"])));
        // Pinned: the hash must not drift between releases.
        assert_eq!(fingerprint(&[]), "cbf29ce484222325");
    }

    #[test]
    fn ctx_switches_come_from_the_latest_context_manifest() {
        use thrust_store::{EventType, OpenMode, Store};

        let dir = tempfile::tempdir().unwrap();
        let mut db = Store::open(&dir.path().join("b.sqlite"), OpenMode::ReadWrite).unwrap();
        crate::clock::install(&mut db);
        let switches = |db: &Store| db.read(|c| Ok(ctx_switches(c, "t"))).unwrap();
        assert_eq!(switches(&db), Default::default(), "no manifest");
        for (sid, data) in [
            (
                "s0",
                serde_json::json!({"action": "run-warning", "off": ["x"]}),
            ),
            (
                "s1",
                serde_json::json!({"action": "context-manifest", "off": ["memory"], "on": ["history"]}),
            ),
            (
                "s2",
                serde_json::json!({
                    "action": "context-manifest",
                    "off": ["archmap", "memory"],
                    "on": ["history-tool"],
                }),
            ),
        ] {
            db.write(|tx| {
                tx.append_event("b", EventType::Observed, Some("t"), Some(sid), data.clone())?;
                Ok(())
            })
            .unwrap();
        }
        let (ctx_off, ctx_on) = switches(&db);
        assert_eq!(ctx_off, ["archmap", "memory"]);
        assert_eq!(ctx_on, ["history-tool"]);
        let config = Config {
            ctx_off,
            ctx_on,
            ..Config::default()
        };
        let v = serde_json::to_value(&config).unwrap();
        assert_eq!(v["ctxOff"], serde_json::json!(["archmap", "memory"]));
        assert_eq!(v["ctxOn"], serde_json::json!(["history-tool"]));
        let none = serde_json::to_value(Config::default()).unwrap();
        assert!(none.get("ctxOff").is_none(), "{none}");
        assert!(none.get("ctxOn").is_none(), "{none}");
        // A later manifest without `on` (none in effect) leaves the fingerprint without it.
        db.write(|tx| {
            let data = serde_json::json!({"action": "context-manifest", "off": []});
            tx.append_event("b", EventType::Observed, Some("t"), Some("s3"), data)?;
            Ok(())
        })
        .unwrap();
        assert_eq!(switches(&db), Default::default());
    }

    #[test]
    fn record_writes_once_and_a_new_outcome_replaces_it() {
        use crate::service::ItemState;
        use thrust_core::state::TaskStatus;
        use thrust_store::{OpenMode, Store};

        let dir = tempfile::tempdir().unwrap();
        let mut db = Store::open(&dir.path().join("b.sqlite"), OpenMode::ReadWrite).unwrap();
        crate::clock::install(&mut db);
        db.write(|tx| {
            tx.execute(
                "INSERT INTO boards (id, repo_root, title, status, created_at, updated_at)
                 VALUES ('b', 'r', 't', 'running', 'x', 'x')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        let task = Task {
            id: "t".into(),
            board_id: "b".into(),
            key: "k".into(),
            title: "T".into(),
            acceptance: "a".into(),
            write_scope: scope(&["src/k.rs"]),
            depends_on: vec![],
            status: TaskStatus::Review,
            reason: None,
            claimed_by: None,
            agent_label: None,
            lease_expires_at: None,
            note: None,
            plan: None,
            review_worktree: None,
            review_branch: None,
            review_head: None,
            created_at: "x".into(),
            updated_at: "x".into(),
            running_with: None,
            display_status: None,
            created_by: Default::default(),
            executor: Default::default(),
            claim_token: None,
        };
        let item = MergeItem {
            id: "m".into(),
            board_id: "b".into(),
            task_id: "t".into(),
            claim_token: 1,
            branch: "br".into(),
            head_sha: "h".into(),
            gate_sha: None,
            state: ItemState::Held,
            attempt: 2,
            fix_of: None,
            reason: None,
            runner_pid: None,
            started_at: None,
            updated_at: "x".into(),
        };
        let svc = Service::new(&db, false);
        let rec = |o: Outcome, why: &str| svc.tx(|tx| record(tx, &item, &task, o, Some(why)));
        let one = |q: &str| -> String {
            let v = db.read(|c| Ok(c.query_row(q, [], |r| r.get(0))?));
            v.unwrap()
        };
        rec(Outcome::Failed, "red").unwrap();
        db.write(|tx| {
            tx.execute("UPDATE task_outcomes SET at = 'then'", [])?;
            Ok(())
        })
        .unwrap();
        // The same outcome after the same attempts again: nothing is rewritten.
        rec(Outcome::Failed, "red again").unwrap();
        assert_eq!(one("SELECT outcome FROM task_outcomes"), "failed");
        assert_eq!(one("SELECT reason FROM task_outcomes"), "red");
        assert_eq!(one("SELECT at FROM task_outcomes"), "then");
        let ledger = one("SELECT value FROM meta WHERE key = 'outcome.ledger:t'");
        let l: Ledger = serde_json::from_str(&ledger).unwrap();
        assert_eq!(l.fingerprint, fingerprint(&task.write_scope));
        // Approved and landed: the new outcome replaces the row.
        rec(Outcome::Landed, "ok").unwrap();
        assert_eq!(one("SELECT outcome FROM task_outcomes"), "landed");
        assert_eq!(one("SELECT reason FROM task_outcomes"), "ok");
        assert_ne!(one("SELECT at FROM task_outcomes"), "then");
        assert_eq!(one("SELECT group_concat(task_id) FROM task_outcomes"), "t");
        let all = svc.outcome_ledger("b").unwrap();
        assert_eq!((all.len(), all[0].record.attempts), (1, 2));
    }
}
