//! Runs of the studies a repository declares in `.thrust/studies.json`: launching one under its
//! run key, following it, and turning its result into a settled prediction and a next step. The
//! rules (what to launch, when a key may run again) are `thrust_core::study`.
//!
//! A study command prints one JSON object as its last line:
//! - `facts`: `{"metrics": {..}, "manifest": "..", "series": n, "heldout": ".."}`
//! - `launch`: `{"job_id": ".."}`
//! - `status`: `{"state": "absent|queued|running|done|failed|infra_failed"}`
//! - `collect`: `{"metrics": {..}, "artifacts": {name: hash}, "gpu_hours": n, "evals": [..]}`
//!
//! It gets its arguments from the environment (`THRUST_RUN_KEY`, `THRUST_STUDY_PARAMS`,
//! `THRUST_STUDY_HYPOTHESIS`, `THRUST_STUDY_TRY`, `THRUST_SSH_HOST`), never from a shell line.
//! A code variant's commands also get `THRUST_RUN_COMMIT`: the approved scripts run as they are,
//! and the job they submit has to run the code of that commit.
//! Exit 75 means no capacity, 77 a login the person has to do.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use thrust_core::causes::{Cause, CauseKind, cause_key};
use thrust_core::evlog::{Check, EntryKind, Subject, Verdict};
use thrust_core::failures::clip;
use thrust_core::study::{
    EXIT_CAPACITY, EXIT_LOGIN, Facts, JobState, Params, Run, RunState, Study, after_status,
};
use thrust_git::Git;
use thrust_store::rusqlite::params;

use super::{Result, Service, log};
use crate::cli::output::clean;
use crate::proc::{self, EnvPolicy, RunSpec};

const QUICK: Duration = Duration::from_secs(120);
const SLOW: Duration = Duration::from_secs(900);
const OUTPUT_CAP: usize = 256 * 1024;

/// Why a study command gave no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Miss {
    /// Exit 75: try later.
    Capacity,
    /// Exit 77: the person has to log in.
    Login,
    Failed(String),
}

impl std::fmt::Display for Miss {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Miss::Capacity => f.write_str("no capacity now"),
            Miss::Login => f.write_str("a login is needed; log in yourself, the loop then goes on"),
            Miss::Failed(e) => f.write_str(e),
        }
    }
}

/// Runs a study command in `root` and reads the JSON object it printed last.
fn command(
    root: &Path,
    argv: &[String],
    env: &[(&str, String)],
    timeout: Duration,
) -> std::result::Result<Value, Miss> {
    let r = proc::run_bounded(RunSpec {
        argv: argv.iter().map(OsString::from).collect(),
        cwd: root.to_path_buf(),
        env: EnvPolicy::StripBilling.with_overrides(
            env.iter()
                .map(|(k, v)| (OsString::from(k), OsString::from(v)))
                .collect(),
            vec!["THRUST_SESSION".into(), "THRUST_HEADLESS".into()],
        ),
        stdin: None,
        timeout,
        output_cap: OUTPUT_CAP,
    });
    if r.timed_out {
        return Err(Miss::Failed(format!("no answer in {}s", timeout.as_secs())));
    }
    match r.exit {
        0 => {}
        EXIT_CAPACITY => return Err(Miss::Capacity),
        EXIT_LOGIN => return Err(Miss::Login),
        n => {
            return Err(Miss::Failed(format!(
                "exit {n}: {}",
                clean(r.output_tail.trim(), 300)
            )));
        }
    }
    r.output_tail
        .lines()
        .rev()
        .find_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
        .filter(Value::is_object)
        .ok_or_else(|| Miss::Failed("it printed no JSON object".into()))
}

fn ssh(host: Option<&str>) -> Vec<(&'static str, String)> {
    host.map(|h| ("THRUST_SSH_HOST", h.to_owned()))
        .into_iter()
        .collect()
}

pub fn facts(root: &Path, s: &Study, host: Option<&str>) -> std::result::Result<Facts, Miss> {
    let v = command(root, &s.commands.facts, &ssh(host), QUICK)?;
    serde_json::from_value(v).map_err(|e| Miss::Failed(format!("facts: {e}")))
}

/// Every run of the repository, oldest first.
pub fn runs(svc: &Service<'_>, repo_root: &str) -> Result<Vec<Run>> {
    svc.read(|c| {
        let mut st = c.prepare_cached(
            "SELECT s.run_key, s.study, s.hypothesis, s.params_json, s.manifest, s.series,
                    s.heldout, s.state, s.attempt, s.unknown_checks, s.value, s.blocked_by,
                    l.verdict, s.commit_sha
             FROM study_runs s LEFT JOIN log_entries l ON l.id = s.log_id
             WHERE s.repo_root = ?1 ORDER BY s.launched_at, s.rowid",
        )?;
        let rows = st.query_map([repo_root], |r| {
            Ok(Run {
                key: r.get(0)?,
                study: r.get(1)?,
                hypothesis: r.get(2)?,
                params: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default(),
                manifest: r.get(4)?,
                series: r.get(5)?,
                heldout: r.get(6)?,
                // A state this build does not know is not one to act on.
                state: RunState::parse(&r.get::<_, String>(7)?).unwrap_or(RunState::Unknown),
                attempt: r.get(8)?,
                unknown_checks: r.get(9)?,
                value: r.get(10)?,
                blocked_by: r.get(11)?,
                verdict: r
                    .get::<_, Option<String>>(12)?
                    .and_then(|v| Verdict::parse(&v)),
                commit: r.get(13)?,
            })
        })?;
        Ok(rows.collect::<thrust_store::rusqlite::Result<_>>()?)
    })
}

/// A result's next step holds launches back until the inputs changed, which is what landing it
/// does (a refit reward or new data is a new manifest).
pub fn release_blocks(svc: &Service<'_>, repo_root: &str, study: &str, f: &Facts) -> Result<()> {
    svc.tx(|tx| {
        tx.execute(
            "UPDATE study_runs SET blocked_by = NULL
             WHERE repo_root = ?1 AND study = ?2 AND manifest <> ?3 AND blocked_by IS NOT NULL",
            params![repo_root, study, f.manifest],
        )?;
        Ok(())
    })
}

/// One launch, as `plan_run` chose it.
#[derive(Debug, Clone)]
pub struct Launch<'a> {
    pub key: &'a str,
    pub hypothesis: &'a str,
    pub params: &'a Params,
    /// The code variant's commit; empty for the approved code.
    pub commit: &'a str,
    pub attempt: u32,
    pub facts: &'a Facts,
}

/// Writes the prediction and the `launching` row, then submits. On a crash or an unclear error
/// the row stays `launching` and the next tick asks `status` about the key first; only the
/// command saying "no capacity" or "log in" takes it back.
pub fn launch(
    svc: &Service<'_>,
    repo_root: &str,
    root: &Path,
    s: &Study,
    host: Option<&str>,
    l: &Launch<'_>,
) -> Result<std::result::Result<String, Miss>> {
    let Some(h) = s.hypotheses.iter().find(|h| h.id == l.hypothesis) else {
        return super::err(super::Code::Invalid, "the study has no such hypothesis");
    };
    let check = Check::Study(l.key.to_owned()).to_string();
    // A launch that was taken back left its prediction open; it is the same prediction.
    let open = log::unsettled(svc, repo_root)?
        .into_iter()
        .find(|e| e.check.as_deref() == Some(check.as_str()));
    let log_id = match open {
        Some(e) => e.id,
        None => log::record(
            svc,
            repo_root,
            &log::NewEntry {
                subject: Subject::Repo,
                kind: EntryKind::Study,
                choice: clip(
                    &format!("run {} {}{}: {}", s.name, h.id, code_note(l.commit), h.text),
                    400,
                ),
                rejected: vec![],
                evidence: vec![format!("study_runs:{}", l.key)],
                board_id: None,
                task_id: None,
                prediction: Some(s.prediction(h, l.key)),
                by: super::looprun::LOOP_SESSION.to_owned(),
            },
        )?,
    };
    // The tuning values the run's baseline arm uses.
    let config = super::calibrate::tuning::load(root)?.fingerprint();
    let params_json = serde_json::to_string(l.params).unwrap_or_default();
    // Tries of this hypothesis on this held-out set, this one included: the adapter widens its
    // interval by it.
    let nth: u32 = svc.tx(|tx| {
        let at = tx.now();
        let n = tx.execute(
            "INSERT INTO study_runs(repo_root, run_key, study, hypothesis, params_json, manifest, config,
               series, heldout, state, attempt, gpu_hours, log_id, launched_at, updated_at,
               commit_sha)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?13, ?7, ?8, 'launching', ?9, ?10, ?11, ?12, ?12, ?14)
             ON CONFLICT(repo_root, run_key) DO UPDATE SET state = 'launching', attempt = ?9,
               unknown_checks = 0, job_id = NULL, log_id = ?11, launched_at = ?12, updated_at = ?12,
               config = ?13, prior_gpu_hours = prior_gpu_hours + gpu_hours
             WHERE state = 'infra_failed' AND attempt = ?9 - 1",
            params![
                repo_root,
                l.key,
                s.name,
                l.hypothesis,
                params_json,
                l.facts.manifest,
                l.facts.series,
                l.facts.heldout,
                l.attempt,
                s.budget.gpu_hours(),
                log_id,
                at,
                config,
                l.commit
            ],
        )?;
        if n == 0 {
            return super::err(
                super::Code::Conflict,
                format!("run {} exists; the same key never runs twice", l.key),
            );
        }
        Ok(tx.query_row(
            "SELECT count(*) FROM study_runs
             WHERE repo_root = ?1 AND study = ?2 AND hypothesis = ?3 AND heldout = ?4",
            params![repo_root, s.name, l.hypothesis, l.facts.heldout],
            |r| r.get(0),
        )?)
    })?;
    let mut env = ssh(host);
    env.push(("THRUST_RUN_KEY", l.key.to_owned()));
    env.push(("THRUST_STUDY_PARAMS", params_json));
    env.push(("THRUST_STUDY_HYPOTHESIS", l.hypothesis.to_owned()));
    env.push(("THRUST_STUDY_TRY", nth.to_string()));
    env.push(("THRUST_STUDY_ATTEMPT", l.attempt.to_string()));
    env.extend(run_commit(l.commit));
    match command(root, &s.commands.launch, &env, SLOW) {
        Ok(v) => {
            let job = match &v["job_id"] {
                Value::String(j) => j.clone(),
                Value::Number(n) => n.to_string(),
                _ => {
                    return Ok(Err(Miss::Failed(
                        "launch printed no job_id; its status is asked next".into(),
                    )));
                }
            };
            svc.tx(|tx| {
                tx.execute(
                    "UPDATE study_runs SET state = 'running', job_id = ?3, updated_at = ?4
                     WHERE repo_root = ?1 AND run_key = ?2 AND state = 'launching'",
                    params![repo_root, l.key, job, tx.now()],
                )?;
                Ok(())
            })?;
            Ok(Ok(job))
        }
        Err(why @ (Miss::Capacity | Miss::Login)) => {
            svc.tx(|tx| {
                if l.attempt > 1 {
                    tx.execute(
                        "UPDATE study_runs SET state = 'infra_failed', attempt = attempt - 1,
                           prior_gpu_hours = prior_gpu_hours - gpu_hours
                         WHERE repo_root = ?1 AND run_key = ?2 AND state = 'launching'",
                        params![repo_root, l.key],
                    )?;
                } else {
                    tx.execute(
                        "DELETE FROM study_runs
                         WHERE repo_root = ?1 AND run_key = ?2 AND state = 'launching'",
                        params![repo_root, l.key],
                    )?;
                }
                Ok(())
            })?;
            Ok(Err(why))
        }
        Err(why) => Ok(Err(why)),
    }
}

/// The environment of a command about an existing run: what its launch had.
fn run_env(host: Option<&str>, run: &Run, nth: usize) -> Vec<(&'static str, String)> {
    let mut env = ssh(host);
    env.push(("THRUST_RUN_KEY", run.key.clone()));
    env.push((
        "THRUST_STUDY_PARAMS",
        serde_json::to_string(&run.params).unwrap_or_default(),
    ));
    env.push(("THRUST_STUDY_HYPOTHESIS", run.hypothesis.clone()));
    env.push(("THRUST_STUDY_TRY", nth.to_string()));
    env.push(("THRUST_STUDY_ATTEMPT", run.attempt.to_string()));
    env.extend(run_commit(&run.commit));
    env
}

fn run_commit(commit: &str) -> Option<(&'static str, String)> {
    (!commit.is_empty()).then(|| ("THRUST_RUN_COMMIT", commit.to_owned()))
}

/// How a text names the code variant it is about.
fn code_note(commit: &str) -> String {
    match commit.get(..12) {
        Some(c) => format!(" (code variant {c})"),
        None => String::new(),
    }
}

/// Why a code variant of `s` cannot be compared: its commit is not here, or it changes the study
/// file or a script, so it would change how it is measured.
pub fn variants_problem(root: &Path, s: &Study) -> Option<String> {
    let git = Git::new(root);
    for c in s.hypotheses.iter().flat_map(|h| &h.variants) {
        let short = &c[..12];
        let out = match git.run(&[
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            &format!("HEAD...{c}"),
        ]) {
            Ok(o) => o,
            Err(e) => {
                return Some(format!(
                    "code variant {short} cannot be compared with HEAD: {}",
                    clean(&e.to_string(), 300)
                ));
            }
        };
        let changed = String::from_utf8_lossy(&out.stdout).into_owned();
        let changed = changed.split('\0').find(|p| {
            *p == thrust_core::study::STUDIES_FILE
                || s.scripts
                    .iter()
                    .any(|x| thrust_core::scope::to_repo_path(x).is_ok_and(|x| x.as_str() == *p))
        });
        if let Some(p) = changed {
            return Some(format!(
                "code variant {short} changes {p}, which measures it"
            ));
        }
    }
    None
}

fn find(svc: &Service<'_>, repo_root: &str, key: &str) -> Result<(Run, usize)> {
    let all = runs(svc, repo_root)?;
    let Some(i) = all.iter().position(|r| r.key == key) else {
        return super::err(super::Code::NotFound, format!("no run {key}"));
    };
    let nth = all[..=i]
        .iter()
        .filter(|r| {
            r.study == all[i].study
                && r.hypothesis == all[i].hypothesis
                && r.heldout == all[i].heldout
        })
        .count();
    Ok((all[i].clone(), nth))
}

/// What `status` said about a run.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Checked {
    pub state: RunState,
    /// It ended without a result and is not tried again.
    pub lost: bool,
}

/// Asks the scheduler about an open run and stores what it said. A command that could not answer
/// changes nothing: only an answer without a known state counts as unknown.
pub fn check(
    svc: &Service<'_>,
    repo_root: &str,
    root: &Path,
    s: &Study,
    host: Option<&str>,
    key: &str,
) -> Result<std::result::Result<Checked, Miss>> {
    let (run, nth) = find(svc, repo_root, key)?;
    if !run.state.open() {
        return Ok(Ok(Checked {
            state: run.state,
            lost: false,
        }));
    }
    let seen = match command(root, &s.commands.status, &run_env(host, &run, nth), QUICK) {
        Ok(v) => serde_json::from_value(v["state"].clone()).unwrap_or(JobState::Unknown),
        Err(why) => return Ok(Err(why)),
    };
    let (state, unknown) = after_status(&run, seen);
    svc.tx(|tx| {
        // The person may have closed it while the command ran.
        tx.execute(
            "UPDATE study_runs SET state = ?3, unknown_checks = ?4, updated_at = ?5
             WHERE repo_root = ?1 AND run_key = ?2 AND state = ?6",
            params![
                repo_root,
                key,
                state.as_str(),
                unknown,
                tx.now(),
                run.state.as_str()
            ],
        )?;
        Ok(())
    })?;
    let last_try = run.attempt >= thrust_core::study::MAX_ATTEMPTS;
    let lost = state == RunState::Failed || (state == RunState::Infra && last_try);
    if lost {
        settle(svc, repo_root, key, None, None)?;
    }
    Ok(Ok(Checked { state, lost }))
}

/// The person ends an open run without its result. Its job, if there is one, is theirs to cancel.
pub fn close(svc: &Service<'_>, repo_root: &str, key: &str) -> Result<()> {
    let (run, _) = find(svc, repo_root, key)?;
    if !run.state.open() {
        return super::err(
            super::Code::Conflict,
            format!("run {key} is already {}", run.state.as_str()),
        );
    }
    settle(svc, repo_root, key, None, None)?;
    svc.tx(|tx| {
        tx.execute(
            "UPDATE study_runs SET state = 'failed', updated_at = ?3
             WHERE repo_root = ?1 AND run_key = ?2",
            params![repo_root, key, tx.now()],
        )?;
        Ok(())
    })
}

fn settle(
    svc: &Service<'_>,
    repo_root: &str,
    key: &str,
    value: Option<f64>,
    lesson: Option<&str>,
) -> Result<Option<Verdict>> {
    let id: String = svc.read(|c| {
        Ok(c.query_row(
            "SELECT log_id FROM study_runs WHERE repo_root = ?1 AND run_key = ?2",
            [repo_root, key],
            |r| r.get(0),
        )?)
    })?;
    log::settle(svc, &id, value, lesson)
}

/// One score of a run's eval, as `collect` prints it.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct EvalRow {
    param: String,
    candidate: Value,
    #[serde(default)]
    screen: bool,
    fixture: String,
    arm: String,
    score: f64,
    landed: bool,
    #[serde(default)]
    tokens: u32,
}

#[derive(Debug, Clone, Deserialize)]
struct Collected {
    metrics: BTreeMap<String, f64>,
    #[serde(default)]
    artifacts: BTreeMap<String, String>,
    /// Of every attempt of the run.
    gpu_hours: Option<f64>,
    #[serde(default)]
    evals: Vec<EvalRow>,
}

/// Fetches a finished run's result, stores it, settles its prediction and names the next step.
pub fn collect(
    svc: &Service<'_>,
    repo_root: &str,
    root: &Path,
    s: &Study,
    host: Option<&str>,
    key: &str,
) -> Result<std::result::Result<Option<Verdict>, Miss>> {
    let (run, nth) = find(svc, repo_root, key)?;
    if run.state != RunState::Done {
        return super::err(super::Code::Conflict, format!("run {key} is not done"));
    }
    let v = match command(root, &s.commands.collect, &run_env(host, &run, nth), SLOW) {
        Ok(v) => v,
        Err(why) => return Ok(Err(why)),
    };
    let got: Collected = match serde_json::from_value(v) {
        Ok(g) => g,
        Err(e) => return Ok(Err(Miss::Failed(format!("collect: {e}")))),
    };
    if got
        .evals
        .iter()
        .any(|e| !e.score.is_finite() || !matches!(e.arm.as_str(), "baseline" | "candidate"))
    {
        return Ok(Err(Miss::Failed(
            "collect: an eval row has no finite score or an unknown arm".into(),
        )));
    }
    let value = got.metrics.get(&s.metric).copied();
    let rule = s.next_step(&got.metrics);
    let next = rule.map(|r| r.next.clone());
    let lesson = next.as_ref().map(|n| clip(&format!("next: {n}"), 300));
    // Settled before the row says so: a crash in between settles nothing twice, and the run is
    // collected again.
    let verdict = settle(svc, repo_root, key, value, lesson.as_deref())?.or(run.verdict);
    svc.tx(|tx| {
        let at = tx.now();
        tx.execute(
            "UPDATE study_runs SET state = 'collected', metrics_json = ?3, artifacts_json = ?4,
               value = ?5, next_step = ?6, blocked_by = ?7, gpu_hours = COALESCE(?8, gpu_hours),
               prior_gpu_hours = CASE WHEN ?8 IS NULL THEN prior_gpu_hours ELSE 0 END,
               updated_at = ?9, collected_at = ?9
             WHERE repo_root = ?1 AND run_key = ?2",
            params![
                repo_root,
                key,
                json!(got.metrics).to_string(),
                json!(got.artifacts).to_string(),
                value,
                next,
                rule.filter(|r| r.blocks_launch).map(|r| r.next.as_str()),
                got.gpu_hours.filter(|h| h.is_finite() && *h >= 0.0),
                at
            ],
        )?;
        for e in &got.evals {
            tx.execute(
                "INSERT OR IGNORE INTO eval_runs(repo_root, run_key, param, candidate_json, screen,
                   fixture, arm, score, landed, tokens, at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    repo_root,
                    key,
                    e.param,
                    e.candidate.to_string(),
                    e.screen,
                    e.fixture,
                    e.arm,
                    e.score,
                    e.landed,
                    e.tokens,
                    at
                ],
            )?;
        }
        Ok(())
    })?;
    Ok(Ok(verdict))
}

/// The step each study's latest result asks for.
pub fn causes(svc: &Service<'_>, repo_root: &str) -> Result<Vec<Cause>> {
    let latest: Vec<(String, String, Option<String>, String)> = svc.read(|c| {
        let mut st = c.prepare_cached(
            "SELECT study, run_key, next_step, commit_sha, max(collected_at) FROM study_runs
             WHERE repo_root = ?1 AND state = 'collected' GROUP BY study ORDER BY study",
        )?;
        let rows = st.query_map([repo_root], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?;
        Ok(rows.collect::<thrust_store::rusqlite::Result<_>>()?)
    })?;
    Ok(latest
        .into_iter()
        .filter_map(|(study, key, next, commit)| {
            let next = next?;
            Some(Cause {
                key: cause_key(CauseKind::Study, &format!("{study}:{key}")),
                kind: CauseKind::Study,
                subject: Subject::Repo,
                count: 1,
                minutes: 0.0,
                summary: clip(&format!("study {study}{}: {next}", code_note(&commit)), 200),
                evidence: vec![format!("study_runs:{key}")],
                paths: vec![],
            })
        })
        .collect())
}
