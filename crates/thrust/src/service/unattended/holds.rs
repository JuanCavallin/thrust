//! Clearing a held merge without a person, on unattended boards only. A clearance counts for one
//! task, one kind of hold and one exact change: any edit to the change needs a new review.

use thrust_core::sha256::sha256_hex;
use thrust_git::Git;
use thrust_store::{Conn, Tx, rusqlite};

use super::load;
use crate::service::merge::git_err;
use crate::service::merge::holds::HoldKind;
use crate::service::{Code, Result, Service, Task, err, must_task};

/// Names the change from `base` to `head`: the SHA-256 of its whole binary diff, without the
/// blob hashes and line numbers that a clean rebase moves. Whitespace counts.
pub fn diff_identity(git: &Git, base: &str, head: &str) -> Result<String> {
    for rev in [base, head] {
        thrust_git::validate_rev(rev).map_err(git_err)?;
    }
    // Everything a user's git settings could change about the output is given.
    let out = git
        .run(&[
            "diff",
            "--binary",
            "--text",
            "--full-index",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--no-indent-heuristic",
            "--ignore-submodules=none",
            "--submodule=short",
            "--diff-algorithm=myers",
            "--inter-hunk-context=0",
            "-U3",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            base,
            head,
            "--",
        ])
        .map_err(git_err)?;
    Ok(sha256_hex(&without_positions(&out.stdout)))
}

/// `diff` without its `index` lines and with every hunk header cut to `@@`. Content lines start
/// with a space, a sign or a backslash and binary data has no spaces, so neither can match.
fn without_positions(diff: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(diff.len());
    for line in diff.split_inclusive(|b| *b == b'\n') {
        if line.starts_with(b"index ") {
            continue;
        }
        if line.starts_with(b"@@ ") {
            out.extend_from_slice(b"@@\n");
        } else {
            out.extend_from_slice(line);
        }
    }
    out
}

/// One review of a held change.
pub(crate) struct HoldReview<'a> {
    pub kind: HoldKind,
    pub identity: &'a str,
    /// `merge`, `fix` or `planner`.
    pub verdict: &'a str,
    pub reason: &'a str,
    pub cost_usd: Option<f64>,
}

/// Records a review of `task`'s held change; the newest one of a kind and identity counts.
pub(crate) fn record(tx: &Tx, task: &Task, r: &HoldReview<'_>) -> Result<()> {
    if load(tx, &task.board_id)?.is_none() {
        return err(
            Code::Forbidden,
            "only an unattended board clears holds by review; a person runs thrust merge approve",
        );
    }
    if r.kind == HoldKind::LoopPolicy {
        return err(
            Code::Forbidden,
            "a hold on the loop's own rules is cleared by a person",
        );
    }
    if r.reason.trim().is_empty() {
        return err(Code::Invalid, "a hold review needs a reason");
    }
    tx.execute(
        "INSERT INTO hold_reviews (board_id, task_id, kind, identity, verdict, reason, cost_usd, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        rusqlite::params![
            task.board_id,
            task.id,
            r.kind.as_str(),
            r.identity,
            r.verdict,
            r.reason,
            r.cost_usd,
            tx.now()
        ],
    )?;
    Ok(())
}

/// The kinds whose newest review of `task`'s change `identity` says merge.
fn cleared(c: &Conn, task: &str, identity: &str) -> Result<Vec<HoldKind>> {
    let mut st = c.prepare_cached(
        "SELECT kind FROM hold_reviews r WHERE task_id = ?1 AND identity = ?2
           AND verdict = 'merge' AND id = (SELECT max(id) FROM hold_reviews
             WHERE task_id = r.task_id AND kind = r.kind AND identity = r.identity)",
    )?;
    let kinds = st
        .query_map([task, identity], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(kinds
        .iter()
        .filter_map(|k| HoldKind::parse(k))
        .filter(|k| *k != HoldKind::LoopPolicy)
        .collect())
}

impl Service<'_> {
    /// Lets `task`'s change `identity` ([`diff_identity`]) past holds of `kind`. The merge gate
    /// still verifies it, and its other holds still count.
    pub fn clear_hold(
        &self,
        task: &str,
        kind: HoldKind,
        identity: &str,
        reason: &str,
    ) -> Result<()> {
        self.tx(|tx| {
            let review = HoldReview {
                kind,
                identity,
                verdict: "merge",
                reason,
                cost_usd: None,
            };
            record(tx, &must_task(tx, task)?, &review)
        })
    }

    /// The holds a review cleared for what `git`'s `HEAD` changes over `t0`. The diff is only
    /// read when the task has a clearance at all. `None` on a board that is not unattended.
    pub(crate) fn cleared_holds(
        &self,
        task: &Task,
        git: &Git,
        t0: &str,
    ) -> Result<Option<Vec<HoldKind>>> {
        let any = self.read(|c| {
            if load(c, &task.board_id)?.is_none() {
                return Ok(None);
            }
            Ok(Some(c.query_row(
                "SELECT EXISTS(SELECT 1 FROM hold_reviews WHERE task_id = ?1 AND verdict = 'merge')",
                [&task.id],
                |r| r.get::<_, bool>(0),
            )?))
        })?;
        match any {
            None => Ok(None),
            Some(false) => Ok(Some(Vec::new())),
            Some(true) => {
                let identity = diff_identity(git, t0, "HEAD")?;
                self.read(|c| cleared(c, &task.id, &identity)).map(Some)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::without_positions;

    #[test]
    fn only_positions_are_dropped() {
        let d = b"diff --git a/x b/x\nindex 1..2 100644\n--- a/x\n+++ b/x\n@@ -1,2 +3,4 @@ fn a()\n index 1\n+@@ -1 +1 @@\n-a \n";
        assert_eq!(
            without_positions(d),
            b"diff --git a/x b/x\n--- a/x\n+++ b/x\n@@\n index 1\n+@@ -1 +1 @@\n-a \n"
        );
    }
}
