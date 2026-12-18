//! `thrust plan backtest`: replays the current plan lints and preflight findings over every
//! stored board plan and scores each rule against what became of the tasks it flagged.
//!
//! A task's bad outcome is any of: a scope miss (a `board.edited` event widened its scope), a
//! fix task in its chain (a merge item whose `fix_of` is the task), or a red gate (its outcome
//! failed or took more than one gate attempt). Fix tasks themselves are not plan tasks and are
//! left out. A rule flags the tasks its finding names; a finding naming no task flags the whole
//! plan. Precision is bad flagged tasks over flagged tasks, recall bad flagged tasks over bad
//! tasks. A rule clears the error threshold only with [`MIN_RULE_SAMPLES`] flagged tasks.
//!
//! Lints run with no architecture map and no history priors, so a stored plan replays the same
//! way on any machine. The backtest never changes a rule's severity: only `--write-policy`
//! writes `.thrust/lint-policy.json`, and only with the lint codes that clear the threshold.
//!
//! The whole plan is scored too: errors x 2 + warnings + preflight findings, rank-correlated
//! (Spearman) with the board's fix share, lost minutes and forecast error. The score is a valid
//! proxy only with [`MIN_PROXY_BOARDS`] boards and |rho| >= [`MIN_PROXY_RHO`] on the fix share.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Serialize;
use serde_json::Value;
use thrust_core::plan::PlanFile;
use thrust_core::preflight::{FindingCode, LintPolicy, preflight};
use thrust_core::sim::estimate::Priors;

use super::calibrate::{RepoFacts, lint_out};
use super::{BoardError, Code, Result, Service};

/// The precision a rule must reach to clear the error threshold when none is given.
pub const DEFAULT_THRESHOLD: f64 = 0.8;
/// Flagged tasks a rule needs before its precision is judged.
pub const MIN_RULE_SAMPLES: usize = 10;
/// Boards the plan score needs before its correlation is judged.
pub const MIN_PROXY_BOARDS: usize = 20;
/// The absolute rank correlation the plan score needs to count as a proxy.
pub const MIN_PROXY_RHO: f64 = 0.3;
/// The runner's session cap in minutes: its largest turn cap at its turns per minute. The
/// preflight's `EstimateOverSession` judges a task's estimate against it.
pub const SESSION_CAP_MIN: f64 =
    crate::runner::limits::MAX_TURNS as f64 / crate::runner::limits::TURNS_PER_MINUTE;
/// The lint policy file, relative to the repo root.
pub const POLICY_FILE: &str = ".thrust/lint-policy.json";

/// One input board, frozen: its id and the last event sequence the backtest read.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrozenBoard {
    pub board_id: String,
    pub through_seq: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleScore {
    /// The lint or preflight code (`SCREAMING_SNAKE_CASE`).
    pub code: String,
    /// A plan lint (else a preflight finding, which the policy cannot block).
    pub lint: bool,
    pub boards: usize,
    pub flagged: usize,
    /// Flagged tasks with a bad outcome, and by kind (a task can count in several).
    pub bad: usize,
    pub scope_misses: usize,
    pub fix_tasks: usize,
    pub red_gates: usize,
    pub precision: Option<f64>,
    pub recall: Option<f64>,
    /// Under [`MIN_RULE_SAMPLES`] flagged tasks: precision is not judged.
    pub too_few: bool,
    /// Clears the threshold with enough samples.
    pub clears: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanScore {
    pub board_id: String,
    pub score: f64,
    pub fix_share: f64,
    pub lost_min: f64,
    /// |measured - P50| / P50 in percent; `None` without a `plan.forecast` event.
    pub forecast_error_pct: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanProxy {
    pub boards: usize,
    pub rho_fix_share: Option<f64>,
    pub rho_lost: Option<f64>,
    pub rho_forecast_error: Option<f64>,
    pub proxy_valid: bool,
    /// Why the score is not a valid proxy.
    pub reason: Option<String>,
    pub scores: Vec<PlanScore>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BacktestOut {
    pub threshold: f64,
    pub input: Vec<FrozenBoard>,
    pub tasks: usize,
    pub bad_tasks: usize,
    pub rules: Vec<RuleScore>,
    /// Lint codes that clear the threshold: what `--write-policy` blocks.
    pub qualifying: Vec<String>,
    pub plans: PlanProxy,
    /// The policy file written (`--write-policy`).
    pub policy_written: Option<String>,
}

/// What became of one plan task.
#[derive(Clone, Copy, Debug, Default)]
struct Bad {
    scope: bool,
    fix: bool,
    red: bool,
}

impl Bad {
    fn any(self) -> bool {
        self.scope || self.fix || self.red
    }
}

#[derive(Default)]
struct Tally {
    boards: BTreeSet<String>,
    lint: bool,
    flagged: usize,
    bad: usize,
    scope: usize,
    fix: usize,
    red: usize,
}

fn code_name(c: &FindingCode) -> (String, bool) {
    match c {
        FindingCode::Lint(n) => (n.clone(), true),
        other => {
            let name = serde_json::to_value(other)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default();
            (screaming(&name), false)
        }
    }
}

/// `EstimateOverSession` as `ESTIMATE_OVER_SESSION`.
fn screaming(s: &str) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if ch.is_ascii_uppercase() && i > 0 {
            out.push('_');
        }
        out.push(ch.to_ascii_uppercase());
    }
    out
}

/// Average ranks (ties share their mean rank).
fn ranks(v: &[f64]) -> Vec<f64> {
    let mut idx: Vec<usize> = (0..v.len()).collect();
    idx.sort_by(|a, b| v[*a].total_cmp(&v[*b]));
    let mut r = vec![0.0; v.len()];
    let mut i = 0;
    while i < idx.len() {
        let mut j = i;
        while j + 1 < idx.len() && v[idx[j + 1]] == v[idx[i]] {
            j += 1;
        }
        let mean = (i + j) as f64 / 2.0 + 1.0;
        for k in &idx[i..=j] {
            r[*k] = mean;
        }
        i = j + 1;
    }
    r
}

/// Spearman's rho of the pairs; `None` under 3 pairs or when either side is constant.
pub fn spearman(pairs: &[(f64, f64)]) -> Option<f64> {
    if pairs.len() < 3 {
        return None;
    }
    let (a, b): (Vec<f64>, Vec<f64>) = pairs.iter().copied().unzip();
    let (ra, rb) = (ranks(&a), ranks(&b));
    let n = ra.len() as f64;
    let (ma, mb) = (ra.iter().sum::<f64>() / n, rb.iter().sum::<f64>() / n);
    let (mut cov, mut va, mut vb) = (0.0, 0.0, 0.0);
    for (x, y) in ra.iter().zip(&rb) {
        cov += (x - ma) * (y - mb);
        va += (x - ma).powi(2);
        vb += (y - mb).powi(2);
    }
    (va > 0.0 && vb > 0.0).then(|| r3(cov / (va * vb).sqrt()))
}

fn r3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

fn verify_of(v: Option<&Value>) -> Option<Vec<String>> {
    let arr = v?.as_array()?;
    Some(
        arr.iter()
            .filter_map(|x| x.as_str().map(str::to_owned))
            .collect(),
    )
}

impl Service<'_> {
    /// Backtests the lints over every board of `repo` (every board when `None`).
    /// `session_cap_min` is the cap the preflight's estimate finding uses.
    pub fn backtest(
        &self,
        repo: Option<&str>,
        threshold: f64,
        session_cap_min: Option<f64>,
    ) -> Result<BacktestOut> {
        let boards = self.list(repo)?;
        let (widened, fix_of, fix_tasks, red, seqs) = self.read(|c| {
            let mut widened: BTreeSet<(String, String)> = BTreeSet::new();
            let mut st = c.prepare(
                "SELECT board_id, data_json FROM events WHERE type = 'board.edited'
                   AND data_json LIKE '%widened%'",
            )?;
            for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
                let (board, data) = row?;
                let v: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
                for w in v["widened"].as_array().into_iter().flatten() {
                    if let Some(k) = w["task"].as_str() {
                        widened.insert((board.clone(), k.to_owned()));
                    }
                }
            }
            let mut fix_of: BTreeSet<String> = BTreeSet::new();
            let mut fix_tasks: BTreeSet<String> = BTreeSet::new();
            let mut st = c.prepare(
                "SELECT task_id, fix_of FROM merge_items
                 WHERE fix_of IS NOT NULL AND fix_of <> task_id",
            )?;
            for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
                let (task, of) = row?;
                fix_tasks.insert(task);
                fix_of.insert(of);
            }
            let mut st = c.prepare("SELECT task_id FROM task_outcomes WHERE fix_of IS NOT NULL")?;
            for row in st.query_map([], |r| r.get::<_, String>(0))? {
                fix_tasks.insert(row?);
            }
            let mut red: BTreeSet<String> = BTreeSet::new();
            let mut st = c.prepare(
                "SELECT task_id FROM task_outcomes WHERE outcome = 'failed' OR attempts > 1",
            )?;
            for row in st.query_map([], |r| r.get::<_, String>(0))? {
                red.insert(row?);
            }
            let mut seqs: BTreeMap<String, i64> = BTreeMap::new();
            let mut st = c.prepare("SELECT board_id, MAX(seq) FROM events GROUP BY board_id")?;
            for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
                let (b, s) = row?;
                seqs.insert(b, s);
            }
            Ok((widened, fix_of, fix_tasks, red, seqs))
        })?;

        let policy = LintPolicy::default();
        let mut input = Vec::new();
        let mut tally: BTreeMap<String, Tally> = BTreeMap::new();
        let (mut n_tasks, mut n_bad) = (0, 0);
        let mut scores = Vec::new();
        for b in &boards {
            let view = self.show(&b.id)?;
            let plan_tasks: Vec<_> = view
                .tasks
                .iter()
                .filter(|t| !fix_tasks.contains(&t.id))
                .collect();
            if plan_tasks.is_empty() {
                continue;
            }
            input.push(FrozenBoard {
                board_id: b.id.clone(),
                through_seq: seqs.get(&b.id).copied().unwrap_or(0),
            });
            let plan = PlanFile {
                request: None,
                verify: verify_of(b.verify.as_ref()),
                workspace: None,
                requirements: None,
                constraints: None,
                decisions: None,
                tasks: plan_tasks.iter().map(|t| t.plan_or_fallback()).collect(),
            };
            let bad: BTreeMap<&str, Bad> = plan_tasks
                .iter()
                .map(|t| {
                    let o = Bad {
                        scope: widened.contains(&(b.id.clone(), t.key.clone())),
                        fix: fix_of.contains(&t.id),
                        red: red.contains(&t.id),
                    };
                    (t.key.as_str(), o)
                })
                .collect();
            n_tasks += bad.len();
            n_bad += bad.values().filter(|o| o.any()).count();

            let lints = lint_out(&plan, &RepoFacts::default(), &Priors::default());
            let pf = preflight(&plan, &lints.lints, &policy, session_cap_min);
            let preflight_only = pf
                .findings
                .iter()
                .filter(|f| !matches!(f.code, FindingCode::Lint(_)))
                .count();
            // A rule flags a task once per plan, however many findings name it.
            let mut per_code: BTreeMap<String, (bool, BTreeSet<&str>)> = BTreeMap::new();
            for f in &pf.findings {
                let (code, lint) = code_name(&f.code);
                let e = per_code
                    .entry(code)
                    .or_insert_with(|| (lint, BTreeSet::new()));
                if f.keys.is_empty() {
                    e.1.extend(bad.keys().copied());
                } else {
                    e.1.extend(
                        f.keys
                            .iter()
                            .map(String::as_str)
                            .filter(|k| bad.contains_key(k)),
                    );
                }
            }
            for (code, (lint, keys)) in per_code {
                let t = tally.entry(code).or_default();
                t.lint = lint;
                t.boards.insert(b.id.clone());
                for k in keys {
                    let o = bad[k];
                    t.flagged += 1;
                    t.bad += usize::from(o.any());
                    t.scope += usize::from(o.scope);
                    t.fix += usize::from(o.fix);
                    t.red += usize::from(o.red);
                }
            }

            let report = self.report(&b.id)?;
            let fix_share = report.fix.fix_tasks as f64 / plan_tasks.len() as f64;
            scores.push(PlanScore {
                board_id: b.id.clone(),
                score: (lints.errors * 2 + lints.warnings + preflight_only) as f64,
                fix_share: r3(fix_share),
                lost_min: r3(report.lost.total),
                forecast_error_pct: report
                    .forecast
                    .and_then(|f| f.error_pct)
                    .map(|e| r3(e.abs())),
            });
        }

        let mut rules: Vec<RuleScore> = tally
            .into_iter()
            .map(|(code, t)| {
                let precision = (t.flagged > 0).then(|| r3(t.bad as f64 / t.flagged as f64));
                let recall = (n_bad > 0).then(|| r3(t.bad as f64 / n_bad as f64));
                let too_few = t.flagged < MIN_RULE_SAMPLES;
                RuleScore {
                    clears: !too_few && precision.is_some_and(|p| p >= threshold),
                    code,
                    lint: t.lint,
                    boards: t.boards.len(),
                    flagged: t.flagged,
                    bad: t.bad,
                    scope_misses: t.scope,
                    fix_tasks: t.fix,
                    red_gates: t.red,
                    precision,
                    recall,
                    too_few,
                }
            })
            .collect();
        rules.sort_by(|a, b| a.code.cmp(&b.code));
        let qualifying = rules
            .iter()
            .filter(|r| r.clears && r.lint)
            .map(|r| r.code.clone())
            .collect();
        Ok(BacktestOut {
            threshold,
            input,
            tasks: n_tasks,
            bad_tasks: n_bad,
            rules,
            qualifying,
            plans: plan_proxy(scores),
            policy_written: None,
        })
    }
}

fn plan_proxy(scores: Vec<PlanScore>) -> PlanProxy {
    let rho = |f: &dyn Fn(&PlanScore) -> Option<f64>| {
        let pairs: Vec<(f64, f64)> = scores
            .iter()
            .filter_map(|s| Some((s.score, f(s)?)))
            .collect();
        spearman(&pairs)
    };
    let rho_fix_share = rho(&|s| Some(s.fix_share));
    let rho_lost = rho(&|s| Some(s.lost_min));
    let rho_forecast_error = rho(&|s| s.forecast_error_pct);
    let n = scores.len();
    let reason = if n < MIN_PROXY_BOARDS {
        Some(format!(
            "{n} boards, under {MIN_PROXY_BOARDS}: too few to judge the plan score"
        ))
    } else {
        match rho_fix_share {
            Some(r) if r.abs() >= MIN_PROXY_RHO => None,
            Some(r) => Some(format!(
                "|rho| {:.2} with the fix share is under {MIN_PROXY_RHO}",
                r.abs()
            )),
            None => Some("the fix share or the score does not vary across boards".to_owned()),
        }
    };
    PlanProxy {
        boards: n,
        rho_fix_share,
        rho_lost,
        rho_forecast_error,
        proxy_valid: reason.is_none(),
        reason,
        scores,
    }
}

/// Writes `{"block": [codes]}` to the repo's [`POLICY_FILE`]; returns its path.
pub fn write_policy(root: &Path, codes: &[String]) -> Result<String> {
    let path = root.join(POLICY_FILE);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| {
            BoardError::new(
                Code::Invalid,
                format!("cannot create {}: {e}", dir.display()),
            )
        })?;
    }
    let body = serde_json::json!({ "block": codes });
    let text = serde_json::to_string_pretty(&body).unwrap_or_default() + "\n";
    std::fs::write(&path, text).map_err(|e| {
        BoardError::new(
            Code::Invalid,
            format!("cannot write {}: {e}", path.display()),
        )
    })?;
    Ok(path.display().to_string())
}

/// The repo's lint policy from [`POLICY_FILE`]: absent means block nothing; a file that does
/// not parse is an error, so a typo never silently unblocks.
pub fn read_policy(root: &Path) -> Result<LintPolicy> {
    let path = root.join(POLICY_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(LintPolicy::default()),
        Err(e) => {
            return Err(BoardError::new(
                Code::Invalid,
                format!("cannot read {}: {e}", path.display()),
            ));
        }
    };
    let v: Value = serde_json::from_str(&text)
        .map_err(|e| BoardError::new(Code::Invalid, format!("bad {}: {e}", path.display())))?;
    let block = v
        .get("block")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            BoardError::new(
                Code::Invalid,
                format!("bad {}: expected {{\"block\": [codes]}}", path.display()),
            )
        })?
        .iter()
        .map(|c| {
            c.as_str().map(str::to_owned).ok_or_else(|| {
                BoardError::new(
                    Code::Invalid,
                    format!("bad {}: codes are strings", path.display()),
                )
            })
        })
        .collect::<Result<_>>()?;
    Ok(LintPolicy { block })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spearman_ranks_with_ties() {
        assert_eq!(spearman(&[(1.0, 2.0), (2.0, 4.0), (3.0, 9.0)]), Some(1.0));
        assert_eq!(spearman(&[(1.0, 3.0), (2.0, 2.0), (3.0, 1.0)]), Some(-1.0));
        assert_eq!(spearman(&[(1.0, 1.0), (1.0, 2.0), (1.0, 3.0)]), None);
        assert_eq!(spearman(&[(1.0, 1.0)]), None);
        assert_eq!(ranks(&[5.0, 1.0, 5.0]), vec![2.5, 1.0, 2.5]);
    }

    #[test]
    fn preflight_codes_scream() {
        assert_eq!(
            code_name(&FindingCode::EstimateOverSession),
            ("ESTIMATE_OVER_SESSION".to_owned(), false)
        );
        assert_eq!(
            code_name(&FindingCode::Lint("OVER_BUDGET".into())),
            ("OVER_BUDGET".to_owned(), true)
        );
    }
}
