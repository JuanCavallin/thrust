//! The causes the ledgers show: what keeps failing, breaking or missing its prediction, with
//! the evidence rows behind it. Read only; the rules (thresholds, ranking, filing again) are
//! `thrust_core::causes`.
//!
//! A cause of thrust itself (an infrastructure failure of the gate) is counted for the
//! repository it was seen in. In thrust's own checkout it is counted over every repository,
//! since that is where it can be fixed.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use jiff::SignedDuration;
use thrust_core::causes::{COST_DAYS, Cause, CauseKind, INFRA_DAYS, cause_key};
use thrust_core::evlog::{Subject, Verdict};
use thrust_core::failures::{UNCLASSIFIED, clip};
use thrust_store::Conn;
use thrust_store::rusqlite::params;

use super::unattended::import;
use super::{Result, Service, log, sessionlog, tune};
use crate::clock;

/// Evidence rows named on one cause; the count is always the full one.
const MAX_EVIDENCE: usize = 20;
/// Paths named on one cause.
const MAX_PATHS: usize = 10;
/// The metric of a loop board's prediction: how often its cause came back.
pub const RECURRENCES: &str = "cause_recurrences";
/// Evidence reference of a log entry to the cause it answers.
pub const CAUSE_REF: &str = "cause:";

/// A lock file or a dependency manifest: every other change touches it, so it says nothing about a
/// cause.
fn is_noise(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.ends_with(".lock")
        || matches!(
            name,
            "package-lock.json"
                | "pnpm-lock.yaml"
                | "go.sum"
                | "npm-shrinkwrap.json"
                | "Cargo.toml"
                | "package.json"
                | "go.mod"
                | "pyproject.toml"
        )
}

/// `now` minus `days`, as stored.
pub(super) fn days_ago(svc: &Service<'_>, days: i64) -> String {
    let now = clock::parse_iso(&svc.store().now()).unwrap_or_else(jiff::Timestamp::now);
    now.checked_sub(SignedDuration::from_hours(24 * days))
        .map(clock::iso)
        .unwrap_or_default()
}

/// Every cause of the repo with recent evidence, below or above its threshold, unranked.
pub fn collect(svc: &Service<'_>, repo_root: &str) -> Result<Vec<Cause>> {
    let recent = days_ago(svc, COST_DAYS);
    let mut out = failures(svc, repo_root, &recent, true)?;
    out.extend(infra(svc, repo_root, &days_ago(svc, INFRA_DAYS))?);
    out.extend(landings(svc, repo_root, &recent)?);
    out.extend(missed(svc, repo_root)?);
    out.extend(super::studies::causes(svc, repo_root)?);
    out.extend(imported(svc, repo_root, &recent)?);
    for param in regressed(svc, repo_root)? {
        out.push(Cause {
            key: cause_key(CauseKind::Tuned, &param),
            kind: CauseKind::Tuned,
            subject: Subject::Repo,
            count: 1,
            minutes: 0.0,
            summary: format!("tasks land less often since {param} was tuned"),
            evidence: vec![format!("tuned:{param}")],
            paths: vec![],
        });
    }
    Ok(out)
}

/// The parameters whose latest change made tasks land less often. An earlier change is history:
/// what it did was already answered by the later one.
pub fn regressed(svc: &Service<'_>, repo_root: &str) -> Result<Vec<String>> {
    let mut last: BTreeMap<String, bool> = BTreeMap::new();
    for r in tune::live_regressions(svc, repo_root)? {
        last.insert(r.param, r.regressed);
    }
    Ok(last
        .into_iter()
        .filter_map(|(p, bad)| bad.then_some(p))
        .collect())
}

/// How often the cause came back after `since`: `None` for a cause that cannot be counted again
/// (the check is then inconclusive, never a hit).
pub fn recurrences(
    svc: &Service<'_>,
    repo_root: &str,
    key: &str,
    since: &str,
) -> Result<Option<u32>> {
    let mut key = key.to_owned();
    // A missed prediction is about the cause it answered. Four steps back is plenty.
    for _ in 0..4 {
        let known = kind_of(svc, repo_root, &key)?;
        match known {
            Some((CauseKind::Failure, _)) => {
                return Ok(Some(count(failures(svc, repo_root, since, false)?, &key)));
            }
            Some((CauseKind::Infra, _)) => {
                return Ok(Some(count(infra(svc, repo_root, since)?, &key)));
            }
            Some((CauseKind::Landing, path)) => {
                let n = bad_landings(svc, repo_root, since)?
                    .iter()
                    .filter(|l| l.paths.contains(&path))
                    .count();
                return Ok(Some(n as u32));
            }
            Some((CauseKind::Prediction, answered)) if !answered.is_empty() => key = answered,
            _ => return Ok(None),
        }
    }
    Ok(None)
}

fn count(causes: Vec<Cause>, key: &str) -> u32 {
    causes
        .into_iter()
        .find(|c| c.key == key)
        .map_or(0, |c| c.count)
}

/// What kind of cause `key` is, with the landing's path or the cause a missed prediction
/// answered. Looked up over all evidence, so a cause that stopped is still known.
fn kind_of(svc: &Service<'_>, repo_root: &str, key: &str) -> Result<Option<(CauseKind, String)>> {
    if failures(svc, repo_root, "", false)?
        .iter()
        .any(|c| c.key == key)
    {
        return Ok(Some((CauseKind::Failure, String::new())));
    }
    if infra(svc, repo_root, "")?.iter().any(|c| c.key == key) {
        return Ok(Some((CauseKind::Infra, String::new())));
    }
    if let Some(p) = bad_landings(svc, repo_root, "")?
        .into_iter()
        .flat_map(|l| l.paths)
        .find(|p| cause_key(CauseKind::Landing, p) == key)
    {
        return Ok(Some((CauseKind::Landing, p)));
    }
    for e in log::list(svc, repo_root, None, usize::MAX)? {
        if cause_key(CauseKind::Prediction, &e.id) == key {
            let answered = e.evidence.iter().find_map(|r| r.strip_prefix(CAUSE_REF));
            return Ok(Some((
                CauseKind::Prediction,
                answered.unwrap_or_default().to_owned(),
            )));
        }
    }
    Ok(None)
}

/// Failure signatures by distinct task, or session that ended with it. With `open`, only those
/// that hit one after it was last resolved, so a fix that held clears it and one that did not
/// brings it back.
fn failures(svc: &Service<'_>, repo_root: &str, since: &str, open: bool) -> Result<Vec<Cause>> {
    let rows: Vec<(i64, String, String, bool)> = svc.read(|c| {
        let mut st = c.prepare_cached(
            "SELECT f.id, f.signature, f.task_id, f.flaky FROM failure_signatures f
             WHERE f.repo_root = ?1 AND f.kind != 'infra' AND f.signature != ?2 AND f.at > ?3
               AND (NOT ?4 OR f.at > COALESCE((SELECT max(r.at) FROM failure_resolutions r
                    WHERE r.repo_root = f.repo_root AND r.signature = f.signature), ''))
             ORDER BY f.id",
        )?;
        let rows = st
            .query_map(params![repo_root, UNCLASSIFIED, since, open], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect::<std::result::Result<_, _>>()?;
        Ok(rows)
    })?;
    let mut by: BTreeMap<String, (Vec<String>, BTreeSet<String>, bool)> = BTreeMap::new();
    for (id, signature, task, flaky) in rows {
        let e = by.entry(signature).or_default();
        e.0.push(format!("failure_signatures:{id}"));
        e.1.insert(task);
        e.2 |= flaky;
    }
    let cost_from = days_ago(svc, COST_DAYS);
    let mut lost: HashMap<String, f64> = HashMap::new();
    let left = svc.read(|c| sessionlog::left_failing(c, repo_root, since, open, &cost_from))?;
    for (signature, l) in left {
        lost.insert(signature.clone(), l.minutes);
        let e = by.entry(signature).or_default();
        e.0.extend(l.evidence);
        e.1.extend(l.units);
    }
    let mut out = Vec::new();
    for (signature, (mut evidence, tasks, flaky)) in by {
        if flaky {
            continue;
        }
        evidence.truncate(MAX_EVIDENCE);
        let (minutes, paths) = if open {
            {
                let lost = lost.get(&signature).copied().unwrap_or(0.0);
                svc.read(|c| {
                    Ok((
                        lost + red_minutes(c, &tasks, &cost_from)?,
                        scopes(c, &tasks)?,
                    ))
                })?
            }
        } else {
            (0.0, vec![])
        };
        out.push(Cause {
            key: cause_key(CauseKind::Failure, &signature),
            kind: CauseKind::Failure,
            subject: Subject::Repo,
            count: tasks.len() as u32,
            minutes,
            summary: clip(&signature, 300),
            evidence,
            paths,
        });
    }
    Ok(out)
}

/// Minutes of red gate steps of the tasks' merge items since `from`.
fn red_minutes(c: &Conn, tasks: &BTreeSet<String>, from: &str) -> Result<f64> {
    let mut st = c.prepare_cached(
        "SELECT COALESCE(SUM(g.ms), 0) FROM gate_steps g JOIN merge_items m ON m.id = g.item_id
         WHERE m.task_id = ?1 AND g.ok = 0 AND g.cached = 0 AND g.at > ?2",
    )?;
    let mut ms = 0i64;
    for t in tasks {
        ms += st.query_row(params![t, from], |r| r.get::<_, i64>(0))?;
    }
    Ok(ms as f64 / 60_000.0)
}

/// The write scopes shared by most of the tasks, most shared first: where a fix starts looking.
fn scopes(c: &Conn, tasks: &BTreeSet<String>) -> Result<Vec<String>> {
    let mut n: HashMap<String, usize> = HashMap::new();
    for t in tasks {
        if let Some(task) = super::get_task(c, t)? {
            for s in task.write_scope {
                *n.entry(s).or_default() += 1;
            }
        }
    }
    let mut v: Vec<(String, usize)> = n.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    v.truncate(MAX_PATHS);
    Ok(v.into_iter().map(|(s, _)| s).collect())
}

/// Infrastructure failures of the gate by kind.
fn infra(svc: &Service<'_>, repo_root: &str, since: &str) -> Result<Vec<Cause>> {
    let everywhere = log::is_thrust_checkout(repo_root);
    let cost_from = days_ago(svc, COST_DAYS);
    svc.read(|c| {
        let mut st = c.prepare_cached(
            "SELECT e.id, json_extract(e.data_json, '$.infra'),
                    (SELECT COALESCE(SUM(g.ms), 0) FROM gate_steps g
                     WHERE g.item_id = json_extract(e.data_json, '$.item') AND g.ok = 0
                       AND g.cached = 0 AND g.at > ?4)
             FROM evidence e JOIN tasks t ON t.id = e.task_id JOIN boards b ON b.id = t.board_id
             WHERE (?1 OR b.repo_root = ?2) AND e.kind = 'merge' AND e.ok = 0 AND e.at > ?3
               AND json_valid(e.data_json) AND json_type(e.data_json, '$.infra') = 'text'
             ORDER BY e.id",
        )?;
        let rows: Vec<(i64, String, i64)> = st
            .query_map(params![everywhere, repo_root, since, cost_from], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<std::result::Result<_, _>>()?;
        let mut by: BTreeMap<String, (Vec<i64>, i64)> = BTreeMap::new();
        for (id, kind, ms) in rows {
            let e = by.entry(kind).or_default();
            e.0.push(id);
            e.1 += ms;
        }
        Ok(by
            .into_iter()
            .map(|(kind, (ids, ms))| Cause {
                key: cause_key(CauseKind::Infra, &kind),
                kind: CauseKind::Infra,
                subject: Subject::Thrust,
                count: ids.len() as u32,
                minutes: ms as f64 / 60_000.0,
                summary: clip(&format!("infra: {kind}"), 300),
                evidence: ids
                    .iter()
                    .take(MAX_EVIDENCE)
                    .map(|id| format!("evidence:{id}"))
                    .collect(),
                paths: vec![],
            })
            .collect())
    })
}

/// What an imported failure says about thrust, and where in thrust it is decided.
fn lesson(kind: &str, signature: &str) -> (String, &'static str) {
    const PLANNER: &str = "crates/thrust/src/service/unattended/planner.rs";
    match (kind, signature) {
        (import::BLOCK, "widen") => (
            "tasks were planned without files they needed".into(),
            PLANNER,
        ),
        (import::BLOCK, "after" | "waited") => (
            "tasks were planned without the work they had to wait for".into(),
            PLANNER,
        ),
        (import::BLOCK, "replace") => ("tasks could not be done as planned".into(), PLANNER),
        (import::BLOCK, "drop") => ("tasks were planned that were not needed".into(), PLANNER),
        (import::BLOCK, _) => (
            "blocked tasks got no answer".into(),
            "crates/thrust/src/runner/controller.rs",
        ),
        (import::START, s) => (
            format!("tasks could not be started: {s}"),
            "crates/thrust/src/service/integration.rs",
        ),
        (import::SCAFFOLD, s) => (
            format!("the scaffold failed at {s}"),
            "crates/thrust-core/src/scaffold/**",
        ),
        (import::INFRA, s) => (
            format!("merges failed on infrastructure: {s}"),
            "crates/thrust/src/service/merge/**",
        ),
        (import::FINDING, s) => (
            format!("a finding was declined: {s}"),
            "crates/thrust/src/service/unattended/findings.rs",
        ),
        (_, s) => (format!("reviews failed on {s}"), PLANNER),
    }
}

/// Failures of finished study boards ([`import`]): each cause counts the tasks it hit. They are
/// thrust's to fix, whatever project the board was for.
fn imported(svc: &Service<'_>, repo_root: &str, since: &str) -> Result<Vec<Cause>> {
    type Row = (i64, String, String, String, f64);
    let rows: Vec<Row> = svc.read(|c| {
        let mut st = c.prepare_cached(
            "SELECT id, kind, signature, board_id || '/' || task_key,
                    COALESCE(json_extract(detail, '$.minutes'), 0.0) FROM imported_failures
             WHERE repo_root = ?1 AND at > ?2 ORDER BY id",
        )?;
        let rows = st
            .query_map(params![repo_root, since], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<std::result::Result<_, _>>()?;
        Ok(rows)
    })?;
    type Hits = (Vec<i64>, BTreeSet<String>, f64);
    let mut by: BTreeMap<(String, String), Hits> = BTreeMap::new();
    for (id, kind, signature, task, minutes) in rows {
        let e = by.entry((kind, signature)).or_default();
        e.0.push(id);
        e.1.insert(task);
        e.2 += minutes;
    }
    // Elsewhere thrust's files are not there to change; the cause waits for its own checkout.
    let here = !by.is_empty() && log::is_thrust_checkout(repo_root);
    Ok(by
        .into_iter()
        .map(|((what, signature), (ids, tasks, minutes))| {
            let kind = if import::mechanical(&what) {
                CauseKind::Mechanical
            } else {
                CauseKind::Board
            };
            let (summary, path) = lesson(&what, &signature);
            Cause {
                key: cause_key(kind, &format!("{what}:{signature}")),
                kind,
                subject: Subject::Thrust,
                count: tasks.len() as u32,
                minutes,
                summary: clip(&format!("on a study board, {summary}"), 300),
                evidence: ids
                    .iter()
                    .take(MAX_EVIDENCE)
                    .map(|id| format!("imported_failures:{id}"))
                    .collect(),
                paths: if here { vec![path.into()] } else { vec![] },
            }
        })
        .collect())
}

/// A landing that was reverted, or fixed soon after.
struct Bad {
    sha: String,
    task: Option<String>,
    paths: BTreeSet<String>,
}

fn bad_landings(svc: &Service<'_>, repo_root: &str, since: &str) -> Result<Vec<Bad>> {
    svc.read(|c| {
        let mut st = c.prepare_cached(
            "SELECT sha, task_id, paths_json FROM landings
             WHERE repo_root = ?1 AND landed_at > ?2
               AND (reverted_by IS NOT NULL OR fixed_by IS NOT NULL)
             ORDER BY landed_at, sha",
        )?;
        let rows = st
            .query_map(params![repo_root, since], |r| {
                let paths: String = r.get(2)?;
                Ok(Bad {
                    sha: r.get(0)?,
                    task: r.get(1)?,
                    paths: serde_json::from_str::<Vec<String>>(&paths)
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|p| !is_noise(p))
                        .collect(),
                })
            })?
            .collect::<std::result::Result<_, _>>()?;
        Ok(rows)
    })
}

/// Bad landings grouped by the file they share: the file in most of them first, and each landing
/// counted once, so one bad week is not a cause per file. A file since renamed or deleted is not
/// one: there is nothing left to fix in it.
fn landings(svc: &Service<'_>, repo_root: &str, since: &str) -> Result<Vec<Cause>> {
    let mut left = bad_landings(svc, repo_root, since)?;
    if let Some(files) = (!left.is_empty())
        .then(|| super::landings::files_on_main(repo_root))
        .flatten()
    {
        for l in &mut left {
            l.paths.retain(|p| files.contains(p));
        }
    }
    let mut out = Vec::new();
    loop {
        let mut n: BTreeMap<&str, u32> = BTreeMap::new();
        for p in left.iter().flat_map(|l| &l.paths) {
            *n.entry(p).or_default() += 1;
        }
        // The first path wins a tie: `max_by_key` alone would take the last.
        let Some(path) = n
            .into_iter()
            .rev()
            .max_by_key(|(_, n)| *n)
            .map(|(p, _)| p.to_owned())
        else {
            return Ok(out);
        };
        let (hit, rest): (Vec<Bad>, Vec<Bad>) =
            left.into_iter().partition(|l| l.paths.contains(&path));
        left = rest;
        let tasks: BTreeSet<String> = hit.iter().filter_map(|l| l.task.clone()).collect();
        let minutes = svc.read(|c| red_minutes(c, &tasks, since))?;
        out.push(Cause {
            key: cause_key(CauseKind::Landing, &path),
            kind: CauseKind::Landing,
            subject: Subject::Repo,
            count: hit.len() as u32,
            minutes,
            summary: clip(
                &format!("landings of {path} were reverted or fixed soon after"),
                300,
            ),
            evidence: hit
                .iter()
                .take(MAX_EVIDENCE)
                .map(|l| format!("landings:{}", l.sha))
                .collect(),
            paths: vec![path],
        });
    }
}

/// Predictions that did not come true. A study's own rules and a tuned parameter's regression
/// name their next step themselves, so only boards' and workers' predictions count here.
/// Metrics that follow a goal's score, which its watch and its explorations settle.
pub(super) fn is_goal_metric(m: &str) -> bool {
    [super::explore::SCORE_METRIC, super::goalwatch::WORSE_METRIC].contains(&m)
}

fn missed(svc: &Service<'_>, repo_root: &str) -> Result<Vec<Cause>> {
    use thrust_core::evlog::EntryKind::{Change, Decision};
    Ok(log::list(svc, repo_root, None, usize::MAX)?
        .into_iter()
        .filter(|e| e.verdict == Some(Verdict::Miss) && matches!(e.kind, Change | Decision))
        // A goal comes back through its own score.
        .filter(|e| !e.metric.as_deref().is_some_and(is_goal_metric))
        .map(|e| Cause {
            key: cause_key(CauseKind::Prediction, &e.id),
            kind: CauseKind::Prediction,
            subject: e.subject,
            count: 1,
            minutes: 0.0,
            summary: clip(&format!("a prediction was missed: {}", e.choice), 300),
            evidence: vec![format!("log_entries:{}", e.id)],
            paths: vec![],
        })
        .collect())
}
