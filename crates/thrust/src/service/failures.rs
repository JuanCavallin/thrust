//! The failure ledger (schema v14): repeated error signatures across tasks, the evidence of
//! what resolved them, and which ones a worker should be told about. The pure rules are in
//! `thrust_core::failures`.

use thrust_core::failures::{FailureEvent, KnownFailure};
use thrust_store::rusqlite::OptionalExtension;

use super::{Result, Service};

/// Records one failure a task hit. Idempotent per (repo, signature, task): a second record
/// merges its tests in and keeps the flaky flag if either record had it.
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
               tests_json = excluded.tests_json, flaky = flaky OR excluded.flaky",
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

/// Reads new gate-red, infra and refusal records of the repo into the ledger. Returns how many
/// failure rows it wrote. (Stub until the failure-ledger task.)
pub fn ingest(svc: &Service<'_>, repo_root: &str) -> Result<usize> {
    let _ = (svc, repo_root);
    Ok(0)
}

/// The signature as a known failure, if it is one. (Stub until the failure-ledger task.)
pub fn known_for(
    svc: &Service<'_>,
    repo_root: &str,
    signature: &str,
) -> Result<Option<KnownFailure>> {
    let _ = (svc, repo_root, signature);
    Ok(None)
}

/// Every known failure of the repo, most seen first. (Stub until the failure-ledger task.)
pub fn known(svc: &Service<'_>, repo_root: &str) -> Result<Vec<KnownFailure>> {
    let _ = (svc, repo_root);
    Ok(Vec::new())
}
