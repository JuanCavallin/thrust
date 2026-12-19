//! The worker cap a person sets on a running board (`thrust ui set --workers`).
//!
//! It lives in `meta` under `ui.workers:<board>`, apart from the run's own `--workers`, so a
//! running `thrust run` picks a change up on its next admission tick without a restart. Lowering
//! the cap never stops a session: the run only starts no new one until it is under the cap.

use thrust_store::rusqlite::{self, OptionalExtension};
use thrust_store::{Conn, Tx};

use super::admit::Workers;

fn key(board: &str) -> String {
    format!("ui.workers:{board}")
}

/// The cap set for `board`, if any. An unreadable value counts as none, so a bad row never
/// stalls a run: the run's own `--workers` applies.
pub fn get(c: &Conn, board: &str) -> rusqlite::Result<Option<Workers>> {
    let raw: Option<String> = c
        .query_row("SELECT value FROM meta WHERE key = ?1", [key(board)], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(raw.and_then(|v| Workers::parse(&v).ok()))
}

/// Sets the cap for `board`, or clears it with `None` (the run's own `--workers` applies again).
pub fn set(tx: &Tx, board: &str, workers: Option<Workers>) -> rusqlite::Result<()> {
    match workers {
        Some(w) => tx.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES(?1, ?2)",
            [key(board), w.to_string()],
        )?,
        None => tx.execute("DELETE FROM meta WHERE key = ?1", [key(board)])?,
    };
    Ok(())
}

/// Parses a worker policy, or `run` to restore the run's policy.
pub fn parse(s: &str) -> Result<Option<Workers>, String> {
    if s.trim() == "run" {
        return Ok(None);
    }
    Workers::parse(s).map(Some)
}

fn mem_key(board: &str) -> String {
    format!("ui.session_mem:{board}")
}

/// The memory a person set to charge each session of `board` (`ui set --session-mem`), if any.
/// Below a session's real peak it deliberately overlaps sessions: their peaks rarely coincide,
/// and the step-down still stops the newest session when memory really runs low.
pub fn get_session_mem(c: &Conn, board: &str) -> rusqlite::Result<Option<u64>> {
    let raw: Option<String> = c
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            [mem_key(board)],
            |r| r.get(0),
        )
        .optional()?;
    Ok(raw.and_then(|v| v.parse::<u64>().ok()).filter(|n| *n > 0))
}

/// Sets the per-session charge for `board`, or clears it with `None` (learned again).
pub fn set_session_mem(tx: &Tx, board: &str, bytes: Option<u64>) -> rusqlite::Result<()> {
    match bytes {
        Some(n) => tx.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES(?1, ?2)",
            [mem_key(board), n.to_string()],
        )?,
        None => tx.execute("DELETE FROM meta WHERE key = ?1", [mem_key(board)])?,
    };
    Ok(())
}

/// Parses a `--session-mem` value for [`set_session_mem`]: a size (`1G`, `1500M`) or `learn`.
pub fn parse_session_mem(s: &str) -> Result<Option<u64>, String> {
    if s.trim() == "learn" {
        return Ok(None);
    }
    super::admit::parse_size(s).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_takes_counts_auto_and_run() {
        assert_eq!(parse("6"), Ok(Some(Workers::Fixed(6))));
        assert!(matches!(
            parse("auto:3"),
            Ok(Some(Workers::Auto { max: 3 }))
        ));
        assert_eq!(parse("unlimited"), Ok(Some(Workers::Unlimited)));
        assert_eq!(parse("run"), Ok(None));
        assert!(parse("0").is_err());
        assert!(parse("many").is_err());
    }

    #[test]
    fn session_mem_parses_sizes_and_learn() {
        assert_eq!(parse_session_mem("1G"), Ok(Some(1 << 30)));
        assert_eq!(parse_session_mem("learn"), Ok(None));
        assert!(parse_session_mem("lots").is_err());
    }
}
