//! The tune loop (`thrust tune propose`, docs/tuning.md): a numeric knob change scored offline
//! against the current value by staged adaptive replay and a frozen held-out split
//! (`thrust_core::tune`), with the repo's protected test files hashed before and after so a
//! replay that touched them counts for nothing. A winner is filed as a task proposal on a
//! board for the person to accept; nothing is ever applied here. [`live_regressions`] flags an
//! accepted change (`tune.changed`) after which the repo's tasks land less often.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thrust_core::outcome::hash_hex;
use thrust_core::scope::{Scope, to_repo_path};
use thrust_core::tune::{Candidate, Outcome, Reject, Trial, Weights, run, screen};
use thrust_git::Git;
use thrust_store::rusqlite::params;

use super::{BoardError, Code, NewProposal, Proposal, ProposalOp, Result, Service};

/// Test files a replay must leave as they were.
pub const PROTECTED_TESTS: &[&str] = &[
    "tests/**",
    "**/tests/**",
    "**/*_test.*",
    "**/*.test.*",
    "**/test_*.py",
];
/// The session a tune proposal is filed under.
pub const TUNE_SESSION: &str = "tune-loop";
/// Outcomes each side of an accepted change needs before a regression is called.
pub const REGRESSION_MIN: usize = 5;
/// A landed share this much lower after a change is a regression.
pub const REGRESSION_DROP: f64 = 0.15;

/// Replay results for one candidate: per task, the trial under the current value and under the
/// candidate (from `cargo xtask eval` or any replay harness). A task missing here was not run.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Results {
    pub tasks: Vec<TaskResult>,
    #[serde(default)]
    pub weights: Option<Weights>,
    /// The split seed; the knob name when absent.
    #[serde(default)]
    pub seed: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskResult {
    pub id: String,
    pub baseline: Trial,
    pub candidate: Trial,
}

/// What one loop did.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoopReport {
    pub outcome: Option<Outcome>,
    /// Why the candidate was not scored.
    pub rejected: Option<String>,
    /// Protected test files whose content changed during the replay.
    pub protected_changed: Vec<String>,
    /// Accepted on the held-out split with the protected files unchanged.
    pub accepted: bool,
}

/// The content hash of each tracked file under `root` that `globs` match.
pub fn protected_hashes(root: &Path, globs: &[&str]) -> Result<BTreeMap<String, String>> {
    let scope = Scope::parse(globs, false)
        .map_err(|e| BoardError::new(Code::Invalid, format!("protected globs: {e}")))?;
    let out = Git::new(root)
        .run(&[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .map_err(|e| BoardError::new(Code::Unavailable, format!("listing files: {e}")))?;
    let mut map = BTreeMap::new();
    for raw in out.stdout.split(|b| *b == 0).filter(|p| !p.is_empty()) {
        let path = String::from_utf8_lossy(raw).into_owned();
        if !to_repo_path(&path).is_ok_and(|rp| scope.matches(&rp)) {
            continue;
        }
        let hash = match std::fs::read(root.join(&path)) {
            Ok(bytes) => hash_hex(&bytes),
            Err(_) => "missing".to_owned(),
        };
        map.insert(path, hash);
    }
    Ok(map)
}

/// The paths whose hash differs between `before` and `after` (added and removed included).
fn changed(before: &BTreeMap<String, String>, after: &BTreeMap<String, String>) -> Vec<String> {
    let mut out: Vec<String> = before
        .iter()
        .filter(|(p, h)| after.get(*p) != Some(*h))
        .map(|(p, _)| p.clone())
        .collect();
    out.extend(after.keys().filter(|p| !before.contains_key(*p)).cloned());
    out.sort();
    out
}

/// Runs the loop for `c` over the task `ids`: screened first (a gate, hook or skill target is
/// rejected before anything runs), then the protected files are hashed, `eval` replays the
/// stages and the held-out split, and the files are hashed again.
pub fn run_loop(
    root: &Path,
    c: &Candidate,
    ids: &[String],
    seed: &str,
    w: &Weights,
    eval: &mut dyn FnMut(&str) -> Option<(Trial, Trial)>,
) -> Result<LoopReport> {
    if let Err(r) = screen(c) {
        return Ok(rejected(r));
    }
    let before = protected_hashes(root, PROTECTED_TESTS)?;
    let outcome = match run(c, ids, seed, w, eval) {
        Ok(o) => o,
        Err(r) => return Ok(rejected(r)),
    };
    let after = protected_hashes(root, PROTECTED_TESTS)?;
    let protected_changed = changed(&before, &after);
    let accepted = outcome.accepted && protected_changed.is_empty();
    Ok(LoopReport {
        outcome: Some(outcome),
        rejected: None,
        protected_changed,
        accepted,
    })
}

fn rejected(r: Reject) -> LoopReport {
    LoopReport {
        outcome: None,
        rejected: Some(r.to_string()),
        protected_changed: Vec::new(),
        accepted: false,
    }
}

/// [`run_loop`] over a [`Results`] file: its tasks in file order, its seed (else the knob).
pub fn run_results(root: &Path, c: &Candidate, r: &Results) -> Result<LoopReport> {
    let ids: Vec<String> = r.tasks.iter().map(|t| t.id.clone()).collect();
    let by_id: BTreeMap<&str, &TaskResult> = r.tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    let seed = r.seed.clone().unwrap_or_else(|| c.knob.clone());
    let w = r.weights.unwrap_or_default();
    run_loop(root, c, &ids, &seed, &w, &mut |id| {
        by_id.get(id).map(|t| (t.baseline, t.candidate))
    })
}

impl Service<'_> {
    /// Files an accepted loop as a task proposal on `board` (never applying it). `None` when
    /// the loop was not accepted.
    pub fn tune_file(&self, board: &str, report: &LoopReport) -> Result<Option<Proposal>> {
        let (true, Some(o)) = (report.accepted, &report.outcome) else {
            return Ok(None);
        };
        let Some(h) = &o.held_out else {
            return Ok(None);
        };
        let c = &o.candidate;
        let target = c.target.clone().unwrap_or_else(|| {
            thrust_core::tune::knob(&c.knob)
                .map(|k| k.target.to_owned())
                .unwrap_or_default()
        });
        let evidence = format!(
            "held-out: n={} mean utility gain {:.4}, 95% interval [{:.4}, {:.4}]; tuning part: {} tasks in {} stages, mean gain {:.4}; protected test files unchanged",
            h.stats.n,
            h.stats.mean,
            h.stats.interval.0,
            h.stats.interval.1,
            o.staged.used,
            o.staged.stages,
            o.staged.mean_gain
        );
        let p = self.propose(
            board,
            TUNE_SESSION,
            None,
            &NewProposal {
                op: ProposalOp::Add,
                task_id: None,
                title: Some(format!("Tune {}: {} -> {}", c.knob, c.from, c.to)),
                acceptance: Some(format!(
                    "{} is {} instead of {}, then a fresh replay confirms the gain ({evidence}).",
                    c.knob, c.to, c.from
                )),
                write_scope: Some(vec![target]),
                depends_on_keys: Vec::new(),
                reason: format!("tune loop: {evidence}"),
            },
        )?;
        Ok(Some(p))
    }
}

/// An accepted change after which the repo's tasks land less often.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Regression {
    pub param: String,
    pub board_id: String,
    pub at: String,
    pub before: (usize, f64),
    pub after: (usize, f64),
    pub regressed: bool,
}

/// Each `tune.changed` of the repo's boards with the landed share of the repo's task outcomes
/// before and after it (count, share); `regressed` when both sides have [`REGRESSION_MIN`]
/// outcomes and the share fell by [`REGRESSION_DROP`] or more.
pub fn live_regressions(svc: &Service<'_>, repo_root: &str) -> Result<Vec<Regression>> {
    svc.read(|c| {
        let mut st = c.prepare(
            "SELECT e.board_id, e.at, e.data_json FROM events e JOIN boards b ON b.id = e.board_id
             WHERE b.repo_root = ?1 AND e.type = 'tune.changed' ORDER BY e.at, e.seq",
        )?;
        let rows: Vec<(String, String, String)> = st
            .query_map([repo_root], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<std::result::Result<_, _>>()?;
        let side = |cmp: &str, at: &str| -> Result<(usize, f64)> {
            let (n, landed): (i64, i64) = c.query_row(
                &format!(
                    "SELECT count(*), COALESCE(SUM(o.outcome = 'landed'), 0) FROM task_outcomes o
                     JOIN boards b ON b.id = o.board_id WHERE b.repo_root = ?1 AND o.at {cmp} ?2"
                ),
                params![repo_root, at],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let share = if n == 0 {
                0.0
            } else {
                landed as f64 / n as f64
            };
            Ok((n as usize, share))
        };
        let mut out = Vec::new();
        for (board_id, at, data) in rows {
            let v: Value = serde_json::from_str(&data).unwrap_or_default();
            // Putting a value back is the answer to a regression, never one itself.
            let reverted = v["reverted"] == true;
            if v["from"] == v["to"] && !reverted {
                continue;
            }
            let before = side("<", &at)?;
            let after = side(">", &at)?;
            let regressed = !reverted
                && before.0 >= REGRESSION_MIN
                && after.0 >= REGRESSION_MIN
                && after.1 <= before.1 - REGRESSION_DROP;
            out.push(Regression {
                param: v["param"].as_str().unwrap_or_default().to_owned(),
                board_id,
                at,
                before,
                after,
                regressed,
            });
        }
        Ok(out)
    })
}
