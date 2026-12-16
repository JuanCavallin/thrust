//! Task outcomes (`task_outcomes`, schema v10). [`record`] runs inside the transaction that
//! lands a merge item or fails it for good; [`list`] reads a board's records for `board report`.

use thrust_core::outcome::{Outcome, OutcomeRecord};
use thrust_store::{Conn, Tx, rusqlite};

use super::{MergeItem, Result, Service, Task};

/// A task's headless spend over its sessions: tokens in, tokens out, cost, first start.
type Spend = (i64, i64, Option<f64>, Option<String>);

const SPEND: &str = "SELECT COALESCE(SUM(tokens_in), 0), COALESCE(SUM(tokens_out), 0),
       SUM(cost_usd), MIN(started_at)
     FROM run_sessions WHERE task_id = ?1";

const COLS: &str = "task_id, board_id, key, outcome, attempts, fix_of, gate_sha, reason, \
     tokens_in, tokens_out, cost_usd, started_at, at";

fn spend_from(r: &rusqlite::Row<'_>) -> rusqlite::Result<Spend> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
}

/// Writes (or replaces) `task`'s outcome from its merge item `it`. `reason` is why it failed,
/// or the landing's note.
pub(crate) fn record(
    tx: &Tx,
    it: &MergeItem,
    task: &Task,
    outcome: Outcome,
    reason: Option<&str>,
) -> Result<()> {
    let (t_in, t_out, cost, started) = tx.query_row(SPEND, [&task.id], spend_from)?;
    tx.execute(
        &format!(
            "INSERT INTO task_outcomes ({COLS})
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
             ON CONFLICT(task_id) DO UPDATE SET board_id = excluded.board_id,
               key = excluded.key, outcome = excluded.outcome, attempts = excluded.attempts,
               fix_of = excluded.fix_of, gate_sha = excluded.gate_sha, reason = excluded.reason,
               tokens_in = excluded.tokens_in, tokens_out = excluded.tokens_out,
               cost_usd = excluded.cost_usd, started_at = excluded.started_at, at = excluded.at"
        ),
        rusqlite::params![
            task.id,
            task.board_id,
            task.key,
            outcome.as_str(),
            it.attempt.max(1),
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
    })
}

/// The board's outcome records, oldest first.
pub(crate) fn list(c: &Conn, board_id: &str) -> Result<Vec<OutcomeRecord>> {
    let mut st = c.prepare(&format!(
        "SELECT {COLS} FROM task_outcomes WHERE board_id = ?1 ORDER BY at, rowid"
    ))?;
    let rows = st.query_map([board_id], outcome_from)?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

impl Service<'_> {
    /// The board's outcome records, oldest first.
    pub fn outcomes(&self, board_id: &str) -> Result<Vec<OutcomeRecord>> {
        self.read(|c| list(c, board_id))
    }
}
