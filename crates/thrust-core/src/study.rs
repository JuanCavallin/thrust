//! Studies (`.thrust/studies.json`): long experiments a repository declares, such as a training
//! job on a cluster. This is the pure part: the file, the run key that keeps a job from being
//! submitted twice, the run's state machine, and what a result means for the next run.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::evlog::{Check, Direction, Prediction, Verdict, names};
use crate::limits::{Limits, Room, Spend, job_room};

pub const STUDIES_FILE: &str = ".thrust/studies.json";
/// Exit code of a study command: no capacity, try later.
pub const EXIT_CAPACITY: i32 = 75;
/// Exit code of a study command: a person has to log in.
pub const EXIT_LOGIN: i32 = 77;
/// Checks of an unknown state before it is reported.
pub const MAX_UNKNOWN: u32 = 4;
/// Times one run key may be launched: once, and once more after an infrastructure failure.
pub const MAX_ATTEMPTS: u32 = 2;
/// Misses that retire a hypothesis. One miss is a whole exploration: every code variant tried.
pub const MAX_MISSES: usize = 2;
/// Code variants one hypothesis may have.
pub const MAX_VARIANTS: usize = 8;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StudyFile {
    pub schema_version: u32,
    pub studies: Vec<Study>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Study {
    pub name: String,
    /// The result metric runs are compared by.
    pub metric: String,
    pub hypotheses: Vec<Hypothesis>,
    pub budget: Budget,
    pub commands: Commands,
    /// Files the commands run, hashed with this file for approval.
    pub scripts: Vec<String>,
    /// Every one must hold on the facts before a launch.
    #[serde(default)]
    pub launch_when: Vec<Cond>,
    /// First match wins.
    #[serde(default)]
    pub results: Vec<Rule>,
    #[serde(default)]
    pub params: BTreeMap<String, Range>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hypothesis {
    pub id: String,
    pub text: String,
    pub direction: Direction,
    pub threshold: f64,
    /// Full commit ids whose code is compared: each gets its own run. They are part of what the
    /// person approves, and running them needs `--code-variants` as well.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variants: Vec<String>,
}

/// The most one run may use.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    pub gpus: u32,
    pub hours: f64,
}

impl Budget {
    pub fn gpu_hours(&self) -> f64 {
        f64::from(self.gpus) * self.hours
    }
}

/// Argument lists, run without a shell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Commands {
    pub facts: Vec<String>,
    pub launch: Vec<String>,
    pub status: Vec<String>,
    pub collect: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cond {
    pub metric: String,
    pub op: Op,
    pub value: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Op {
    #[serde(rename = "<")]
    Lt,
    #[serde(rename = "<=")]
    Le,
    #[serde(rename = ">")]
    Gt,
    #[serde(rename = ">=")]
    Ge,
    #[serde(rename = "==")]
    Eq,
}

impl Op {
    fn as_str(self) -> &'static str {
        match self {
            Op::Lt => "<",
            Op::Le => "<=",
            Op::Gt => ">",
            Op::Ge => ">=",
            Op::Eq => "==",
        }
    }
}

impl Cond {
    /// Whether it holds. A metric that is missing or not a number never holds.
    pub fn holds(&self, m: &BTreeMap<String, f64>) -> bool {
        m.get(&self.metric).is_some_and(|v| match self.op {
            Op::Lt => *v < self.value,
            Op::Le => *v <= self.value,
            Op::Gt => *v > self.value,
            Op::Ge => *v >= self.value,
            Op::Eq => *v == self.value,
        })
    }
}

impl std::fmt::Display for Cond {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {} {}", self.metric, self.op.as_str(), self.value)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub when: Vec<Cond>,
    /// The next piece of work, in the study's words.
    pub next: String,
    /// No launch of this study until that work has landed.
    #[serde(default)]
    pub blocks_launch: bool,
}

/// The values a parameter may take: `default`, then steps of `step` within `min..=max`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Range {
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub default: f64,
}

pub type Params = BTreeMap<String, f64>;

/// What `facts` prints.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Facts {
    pub metrics: BTreeMap<String, f64>,
    /// Hash of the inputs a run would read.
    pub manifest: String,
    /// The numbered series the manifest starts; results compare only inside one.
    #[serde(default)]
    pub series: u32,
    /// Hash of the held-out set, which never changes between runs of a study.
    #[serde(default)]
    pub heldout: String,
}

impl StudyFile {
    pub fn parse(text: &str) -> Result<StudyFile, String> {
        let f: StudyFile = serde_json::from_str(text).map_err(|e| e.to_string())?;
        if f.schema_version != 1 {
            return Err(format!("schema_version {} is not 1", f.schema_version));
        }
        let mut names = std::collections::BTreeSet::new();
        for s in &f.studies {
            s.check().map_err(|e| format!("study {}: {e}", s.name))?;
            if !names.insert(&s.name) {
                return Err(format!("study {} appears twice", s.name));
            }
        }
        Ok(f)
    }
}

impl Study {
    fn check(&self) -> Result<(), String> {
        let name_ok = |s: &str| {
            (1..=60).contains(&s.len())
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        };
        if !name_ok(&self.name) {
            return Err("a name is 1-60 letters, digits, - or _".into());
        }
        for (what, argv) in [
            ("facts", &self.commands.facts),
            ("launch", &self.commands.launch),
            ("status", &self.commands.status),
            ("collect", &self.commands.collect),
        ] {
            if argv.first().is_none_or(|p| p.trim().is_empty()) {
                return Err(format!("commands.{what} is empty"));
            }
        }
        if self.scripts.is_empty() {
            return Err("scripts is empty: name every file the commands run".into());
        }
        if let Some(p) = self
            .scripts
            .iter()
            .find(|p| crate::scope::to_repo_path(p).is_err())
        {
            return Err(format!("script {p} is not a path in the repository"));
        }
        if self.budget.gpus == 0 || !(self.budget.hours.is_finite() && self.budget.hours > 0.0) {
            return Err("budget needs gpus and hours above 0".into());
        }
        if self.hypotheses.is_empty() {
            return Err("no hypotheses".into());
        }
        let mut ids = std::collections::BTreeSet::new();
        for h in &self.hypotheses {
            if !name_ok(&h.id) || !ids.insert(&h.id) || h.text.trim().is_empty() {
                return Err(format!("hypothesis {}: needs a unique id and a text", h.id));
            }
            let commit = |c: &String| {
                matches!(c.len(), 40 | 64)
                    && c.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            };
            let unique: std::collections::BTreeSet<_> = h.variants.iter().collect();
            if h.variants.len() > MAX_VARIANTS
                || unique.len() != h.variants.len()
                || !h.variants.iter().all(commit)
            {
                return Err(format!(
                    "hypothesis {}: variants are at most {MAX_VARIANTS} different full commit ids",
                    h.id
                ));
            }
        }
        for (n, r) in &self.params {
            let ok = [r.min, r.max, r.step, r.default]
                .iter()
                .all(|v| v.is_finite())
                && r.step > 0.0
                && r.min <= r.default
                && r.default <= r.max;
            if !name_ok(n) || !ok {
                return Err(format!(
                    "param {n}: needs step above 0 and min <= default <= max"
                ));
            }
        }
        if self.results.iter().any(|r| r.when.is_empty()) {
            return Err("a result rule needs at least one condition".into());
        }
        Ok(())
    }

    pub fn prediction(&self, h: &Hypothesis, run_key: &str) -> Prediction {
        Prediction {
            metric: format!("{}:{}", self.name, self.metric),
            direction: h.direction,
            threshold: h.threshold,
            check: Check::Study(run_key.to_owned()),
        }
    }

    /// The first result rule that holds.
    pub fn next_step(&self, result: &BTreeMap<String, f64>) -> Option<&Rule> {
        self.results
            .iter()
            .find(|r| r.when.iter().all(|c| c.holds(result)))
    }
}

/// The key of a run: study, hypothesis, parameters, input manifest and, for a code variant, its
/// commit; nothing else. The same ones always give the same key, which is also the job's name.
pub fn run_key(
    study: &str,
    hypothesis: &str,
    params: &Params,
    manifest: &str,
    commit: &str,
) -> String {
    let v: Value = if commit.is_empty() {
        serde_json::json!([study, hypothesis, params, manifest])
    } else {
        serde_json::json!([study, hypothesis, params, manifest, commit])
    };
    let text = v.to_string();
    // Two differently salted halves: one 64-bit hash is thin for a key that stops a paid job.
    format!(
        "{}{}",
        crate::outcome::hash_hex(text.as_bytes()),
        &crate::outcome::hash_hex(format!("run\n{text}").as_bytes())[..8]
    )
}

names!(
/// Where a run is. `launching` is written before the launch command runs.
RunState {
    Launching => "launching",
    Running => "running",
    Done => "done",
    Collected => "collected",
    Infra => "infra_failed",
    Failed => "failed",
    Unknown => "unknown",
});

impl RunState {
    /// Holds a job slot and its reservation.
    pub fn open(self) -> bool {
        matches!(
            self,
            RunState::Launching | RunState::Running | RunState::Done | RunState::Unknown
        )
    }
}

/// What `status` printed for a run key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    /// No job has this name: the launch never reached the scheduler.
    Absent,
    Queued,
    Running,
    Done,
    /// The job itself failed.
    Failed,
    /// Preempted, a node failure, out of time in the queue.
    InfraFailed,
    #[serde(other)]
    Unknown,
}

/// A run as the state machine sees it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Run {
    pub key: String,
    pub study: String,
    pub hypothesis: String,
    pub params: Params,
    pub manifest: String,
    /// The code variant it ran; empty for the approved code.
    pub commit: String,
    pub series: u32,
    pub heldout: String,
    pub state: RunState,
    pub attempt: u32,
    pub unknown_checks: u32,
    pub verdict: Option<Verdict>,
    /// The study's metric in the result.
    pub value: Option<f64>,
    /// The next step a result rule named, while its work has not landed.
    pub blocked_by: Option<String>,
}

/// The state after asking `status`, with its attempt and unknown-check counters.
pub fn after_status(run: &Run, seen: JobState) -> (RunState, u32) {
    match seen {
        JobState::Queued | JobState::Running => (RunState::Running, 0),
        JobState::Done => (RunState::Done, 0),
        JobState::Failed => (RunState::Failed, 0),
        JobState::InfraFailed => (RunState::Infra, 0),
        // The intent was written and no job exists: the launch did not happen. A job that was
        // seen running and is now gone is not that; nobody knows how it ended.
        JobState::Absent if run.state == RunState::Launching => (RunState::Infra, 0),
        JobState::Absent | JobState::Unknown => {
            // Launching stays launching, so a restart keeps asking and never launches blind.
            let state = if run.state == RunState::Launching {
                RunState::Launching
            } else {
                RunState::Unknown
            };
            (state, run.unknown_checks.saturating_add(1))
        }
    }
}

/// Why a study does not launch now, or the run to launch.
#[derive(Debug, Clone, PartialEq)]
pub enum Plan {
    Launch {
        key: String,
        hypothesis: String,
        params: Params,
        /// The code variant to run; empty for the approved code.
        commit: String,
        attempt: u32,
    },
    Wait(String),
    /// Nothing left to try without a person or new work.
    Exhausted(String),
}

/// Decides the next run of `study` from its facts and every run it ever had. `code` is the
/// person's separate permission to run code variants.
pub fn plan_run(
    study: &Study,
    facts: &Facts,
    runs: &[Run],
    code: bool,
    l: &Limits,
    s: &Spend,
) -> Plan {
    let runs: Vec<&Run> = runs.iter().filter(|r| r.study == study.name).collect();
    let open: Vec<&Run> = runs.iter().copied().filter(|r| r.state.open()).collect();
    let busy = |r: &Run| Plan::Wait(format!("run {} is {}", r.key, r.state.as_str()));
    // Only variants run next to each other. A result that waits to be read may settle the rest.
    if let Some(r) = open
        .iter()
        .find(|r| !code || r.commit.is_empty() || r.state == RunState::Done)
    {
        return busy(r);
    }
    if let Some(why) = runs.iter().find_map(|r| r.blocked_by.as_deref()) {
        return Plan::Wait(format!("work named by a result has not landed: {why}"));
    }
    if facts.manifest.trim().is_empty() {
        return Plan::Wait("facts names no input manifest".into());
    }
    if let Some(r) = runs.iter().find(|r| r.heldout != facts.heldout) {
        return Plan::Exhausted(format!(
            "the held-out set differs from run {}; results would not compare",
            r.key
        ));
    }
    if let Some(c) = study.launch_when.iter().find(|c| !c.holds(&facts.metrics)) {
        let now = facts
            .metrics
            .get(&c.metric)
            .map_or("not reported".to_owned(), |v| v.to_string());
        return Plan::Wait(format!("needs {c} (now {now})"));
    }
    let allowed = |h: &&Hypothesis| code || h.variants.is_empty();
    let Some(next) = study
        .hypotheses
        .iter()
        .filter(allowed)
        .find_map(|h| next_for(study, h, facts, &runs, &open))
    else {
        if let Some(r) = open.first() {
            return busy(r);
        }
        if let Some(h) = study.hypotheses.iter().find(|h| !allowed(h)) {
            return Plan::Wait(format!(
                "hypothesis {} runs code variants, which needs \
                 `thrust loop allow --study {} --code-variants`",
                h.id, study.name
            ));
        }
        return Plan::Exhausted("every hypothesis is settled or out of parameters to try".into());
    };
    match job_room(l, s, study.budget.gpu_hours()) {
        Room::Fits => Plan::Launch {
            key: run_key(
                &study.name,
                &next.hypothesis,
                &next.params,
                &facts.manifest,
                &next.commit,
            ),
            hypothesis: next.hypothesis,
            params: next.params,
            commit: next.commit,
            attempt: next.attempt,
        },
        Room::Wait(why) => Plan::Wait(why),
        Room::Stop(why) => Plan::Exhausted(why),
    }
}

struct Next {
    hypothesis: String,
    params: Params,
    commit: String,
    attempt: u32,
}

/// The next run to try for a hypothesis, `None` when it is confirmed, retired, or out of
/// values. One exploration is a set of parameters and an input manifest, tried by every code
/// variant (by the one approved code when there are none). A started exploration is finished
/// before another begins, and another begins only when no run is open. The first uses the
/// defaults; after a miss the neighbours of the best run of this series are tried, one step of
/// one parameter at a time.
fn next_for(
    study: &Study,
    h: &Hypothesis,
    facts: &Facts,
    runs: &[&Run],
    open: &[&Run],
) -> Option<Next> {
    let commits: Vec<&str> = if h.variants.is_empty() {
        vec![""]
    } else {
        h.variants.iter().map(String::as_str).collect()
    };
    if open
        .iter()
        .any(|r| r.hypothesis != h.id || r.manifest != facts.manifest)
    {
        return None;
    }
    // Runs of code that is no longer a variant say nothing about the code that is.
    let mine: Vec<&Run> = runs
        .iter()
        .copied()
        .filter(|r| r.hypothesis == h.id && commits.contains(&r.commit.as_str()))
        .collect();
    let mut tried: Vec<(&Params, &str)> = Vec::new();
    for r in &mine {
        if !tried.contains(&(&r.params, r.manifest.as_str())) {
            tried.push((&r.params, &r.manifest));
        }
    }
    let retry = |r: &Run| r.state == RunState::Infra && r.attempt < MAX_ATTEMPTS;
    let missed = |(p, manifest): &&(&Params, &str)| {
        let of = |c: &&str| {
            mine.iter()
                .find(|r| r.commit == **c && r.params == **p && r.manifest == *manifest)
        };
        let whole = commits
            .iter()
            .all(|c| of(c).is_some_and(|r| !r.state.open() && !retry(r)));
        whole
            && commits
                .iter()
                .any(|c| of(c).is_some_and(|r| r.verdict == Some(Verdict::Miss)))
            && !commits
                .iter()
                .any(|c| of(c).is_some_and(|r| r.verdict == Some(Verdict::Hit)))
    };
    if tried.iter().filter(missed).count() >= MAX_MISSES {
        return None;
    }
    let series: Vec<&Run> = mine
        .iter()
        .copied()
        .filter(|r| r.series == facts.series)
        .collect();
    if series.iter().any(|r| r.verdict == Some(Verdict::Hit)) {
        return None;
    }
    let mut tries: Vec<Params> = tried
        .iter()
        .filter(|(p, m)| *m == facts.manifest && open.iter().all(|r| r.params == **p))
        .map(|(p, _)| (*p).clone())
        .collect();
    if open.is_empty() {
        tries.extend(neighbours(study, h, &series));
    }
    tries.into_iter().find_map(|p| {
        commits.iter().find_map(|c| {
            let key = run_key(&study.name, &h.id, &p, &facts.manifest, c);
            let attempt = match runs.iter().find(|r| r.key == key) {
                None => 1,
                Some(r) if retry(r) => r.attempt + 1,
                Some(_) => return None,
            };
            Some(Next {
                hypothesis: h.id.clone(),
                params: p.clone(),
                commit: (*c).to_owned(),
                attempt,
            })
        })
    })
}

/// The defaults, then every step from the best run of the series.
fn neighbours(study: &Study, h: &Hypothesis, series: &[&Run]) -> Vec<Params> {
    let defaults: Params = study
        .params
        .iter()
        .map(|(n, r)| (n.clone(), r.default))
        .collect();
    let better = |a: f64, b: f64| match h.direction {
        Direction::AtLeast => a > b,
        Direction::AtMost => a < b,
    };
    let mut best: Option<(&Params, f64)> = None;
    for r in series {
        if let Some(v) = r.value
            && best.is_none_or(|(_, b)| better(v, b))
        {
            best = Some((&r.params, v));
        }
    }
    let base = best.map_or(&defaults, |(p, _)| p);
    let mut tries = vec![defaults.clone()];
    for (name, range) in &study.params {
        for sign in [1.0, -1.0] {
            let v = base.get(name).copied().unwrap_or(range.default) + sign * range.step;
            // Past the edge by float error is still the edge.
            if v < range.min - range.step * 1e-9 || v > range.max + range.step * 1e-9 {
                continue;
            }
            let mut p = base.clone();
            p.insert(name.clone(), v.clamp(range.min, range.max));
            tries.push(p);
        }
    }
    tries
}

#[cfg(test)]
mod tests {
    use super::*;

    fn study() -> Study {
        StudyFile::parse(
            r#"{"schema_version":1,"studies":[{"name":"s","metric":"gain",
              "hypotheses":[{"id":"h1","text":"a","direction":"at_least","threshold":0.1},
                            {"id":"h2","text":"b","direction":"at_least","threshold":0.1}],
              "budget":{"gpus":2,"hours":12},
              "commands":{"facts":["f"],"launch":["l"],"status":["s"],"collect":["c"]},
              "scripts":["tools/s.py"],
              "launch_when":[{"metric":"pairs","op":">=","value":6}],
              "results":[{"when":[{"metric":"pairs","op":"<","value":6}],"next":"collect live runs"},
                         {"when":[{"metric":"gain","op":">=","value":0.1}],"next":"propose promotion","blocks_launch":true}],
              "params":{"lr":{"min":1,"max":2,"step":1,"default":1}}}]}"#,
        )
        .unwrap()
        .studies
        .remove(0)
    }

    fn facts() -> Facts {
        Facts {
            metrics: [("pairs".to_owned(), 6.0)].into(),
            manifest: "m1".into(),
            series: 1,
            heldout: "x".into(),
        }
    }

    fn limits() -> Limits {
        Limits {
            tokens_per_day: Some(1),
            gpu_hours_per_week: Some(100.0),
            study_jobs: Some(1),
            boards_per_day: Some(1),
            max_failures: Some(2),
        }
    }

    fn run(h: &str, lr: f64, state: RunState, verdict: Option<Verdict>) -> Run {
        let params: Params = [("lr".to_owned(), lr)].into();
        Run {
            key: run_key("s", h, &params, "m1", ""),
            study: "s".into(),
            hypothesis: h.into(),
            params,
            manifest: "m1".into(),
            commit: String::new(),
            series: 1,
            heldout: "x".into(),
            state,
            attempt: 1,
            unknown_checks: 0,
            verdict,
            value: verdict.map(|_| 0.0),
            blocked_by: None,
        }
    }

    fn plan(runs: &[Run]) -> Plan {
        plan_run(
            &study(),
            &facts(),
            runs,
            false,
            &limits(),
            &Spend::default(),
        )
    }

    fn launched(p: Plan) -> (String, f64, u32) {
        match p {
            Plan::Launch {
                hypothesis,
                params,
                attempt,
                ..
            } => (hypothesis, params["lr"], attempt),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_miss_moves_a_parameter_and_two_misses_retire_the_hypothesis() {
        assert_eq!(launched(plan(&[])), ("h1".into(), 1.0, 1));
        let miss = Some(Verdict::Miss);
        let one = run("h1", 1.0, RunState::Collected, miss);
        assert_eq!(
            launched(plan(std::slice::from_ref(&one))),
            ("h1".into(), 2.0, 1)
        );
        let two = run("h1", 2.0, RunState::Collected, miss);
        assert_eq!(launched(plan(&[one, two])), ("h2".into(), 1.0, 1));
    }

    #[test]
    fn an_open_run_or_unlanded_next_step_blocks_a_launch() {
        for s in [
            RunState::Launching,
            RunState::Running,
            RunState::Done,
            RunState::Unknown,
        ] {
            assert!(
                matches!(plan(&[run("h1", 1.0, s, None)]), Plan::Wait(_)),
                "{s:?}"
            );
        }
        let mut r = run("h1", 1.0, RunState::Collected, Some(Verdict::Hit));
        r.blocked_by = Some("refit".into());
        assert!(matches!(plan(&[r]), Plan::Wait(_)));
    }

    #[test]
    fn the_same_key_runs_again_once_and_only_after_an_infra_failure() {
        let mut r = run("h1", 1.0, RunState::Infra, None);
        assert_eq!(launched(plan(&[r.clone()])), ("h1".into(), 1.0, 2));
        r.attempt = 2;
        assert_eq!(launched(plan(&[r])), ("h1".into(), 2.0, 1));
        let failed = run("h1", 1.0, RunState::Failed, None);
        assert_eq!(launched(plan(&[failed])), ("h1".into(), 2.0, 1));
    }

    #[test]
    fn conditions_heldout_and_budget_hold_a_launch() {
        let mut f = facts();
        f.metrics.insert("pairs".into(), 5.0);
        let go = |f: &Facts, l: &Limits| plan_run(&study(), f, &[], false, l, &Spend::default());
        assert_eq!(
            go(&f, &limits()),
            Plan::Wait("needs pairs >= 6 (now 5)".into())
        );
        f.metrics.clear();
        assert!(matches!(go(&f, &limits()), Plan::Wait(_)));
        let small = Limits {
            gpu_hours_per_week: Some(23.0),
            ..limits()
        };
        assert!(matches!(go(&facts(), &small), Plan::Exhausted(_)));
        let mut other = run("h1", 1.0, RunState::Collected, Some(Verdict::Miss));
        other.heldout = "y".into();
        assert!(matches!(plan(&[other]), Plan::Exhausted(_)));
    }

    #[test]
    fn status_answers_move_the_run_and_unknown_never_means_finished() {
        let l = run("h1", 1.0, RunState::Launching, None);
        assert_eq!(after_status(&l, JobState::Absent), (RunState::Infra, 0));
        assert_eq!(
            after_status(&l, JobState::Unknown),
            (RunState::Launching, 1)
        );
        assert_eq!(after_status(&l, JobState::Queued), (RunState::Running, 0));
        let r = run("h1", 1.0, RunState::Running, None);
        assert_eq!(after_status(&r, JobState::Absent), (RunState::Unknown, 1));
        assert_eq!(after_status(&r, JobState::Done), (RunState::Done, 0));
        assert_eq!(
            serde_json::from_str::<JobState>("\"zombie\"").unwrap(),
            JobState::Unknown
        );
    }

    #[test]
    fn the_file_is_checked() {
        let ok = serde_json::json!({"schema_version":1,"studies":[study()]});
        assert!(StudyFile::parse(&ok.to_string()).is_ok());
        for (ptr, bad) in [
            ("/schema_version", serde_json::json!(2)),
            ("/studies/0/scripts", serde_json::json!([])),
            ("/studies/0/scripts", serde_json::json!(["../x.py"])),
            ("/studies/0/commands/launch", serde_json::json!([])),
            ("/studies/0/budget/gpus", serde_json::json!(0)),
            ("/studies/0/params/lr/default", serde_json::json!(9)),
            ("/studies/0/hypotheses", serde_json::json!([])),
        ] {
            let mut v = ok.clone();
            *v.pointer_mut(ptr).unwrap() = bad;
            assert!(StudyFile::parse(&v.to_string()).is_err(), "{ptr}");
        }
    }

    #[test]
    fn the_first_matching_rule_names_the_next_step() {
        let s = study();
        let m = |p: f64, g: f64| BTreeMap::from([("pairs".to_owned(), p), ("gain".to_owned(), g)]);
        assert_eq!(s.next_step(&m(5.0, 1.0)).unwrap().next, "collect live runs");
        assert_eq!(s.next_step(&m(6.0, 1.0)).unwrap().next, "propose promotion");
        assert!(s.next_step(&m(6.0, 0.0)).is_none());
    }

    fn varied() -> Study {
        let mut s = study();
        s.hypotheses[0].variants = vec!["a".repeat(40), "b".repeat(40)];
        s
    }

    fn coded(c: &str, lr: f64, state: RunState, verdict: Option<Verdict>) -> Run {
        let mut r = run("h1", lr, state, verdict);
        r.commit = c.repeat(40);
        r.key = run_key("s", "h1", &r.params, "m1", &r.commit);
        r
    }

    fn plan_code(runs: &[Run], code: bool) -> Plan {
        let two = Limits {
            study_jobs: Some(2),
            ..limits()
        };
        plan_run(&varied(), &facts(), runs, code, &two, &Spend::default())
    }

    fn code(p: Plan) -> (String, String, f64) {
        match p {
            Plan::Launch {
                hypothesis,
                commit,
                params,
                ..
            } => (hypothesis, commit.chars().take(1).collect(), params["lr"]),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn variants_of_one_exploration_run_side_by_side_and_need_their_own_grant() {
        // Without the grant the hypothesis is passed over; alone, it says what it needs.
        assert_eq!(code(plan_code(&[], false)), ("h2".into(), "".into(), 1.0));
        let mut only = varied();
        only.hypotheses.truncate(1);
        let p = plan_run(&only, &facts(), &[], false, &limits(), &Spend::default());
        assert!(matches!(p, Plan::Wait(w) if w.contains("--code-variants")));

        let a = coded("a", 1.0, RunState::Running, None);
        assert_eq!(code(plan_code(&[], true)), ("h1".into(), "a".into(), 1.0));
        assert_eq!(
            code(plan_code(std::slice::from_ref(&a), true)),
            ("h1".into(), "b".into(), 1.0)
        );
        // Taken back, the grant launches nothing next to what runs.
        assert!(matches!(
            plan_code(std::slice::from_ref(&a), false),
            Plan::Wait(_)
        ));
        // Both out: no other parameters and no other hypothesis start beside them.
        let b = coded("b", 1.0, RunState::Running, None);
        assert!(matches!(plan_code(&[a.clone(), b], true), Plan::Wait(_)));
        // A finished job may settle the hypothesis, so it is read first.
        let done = coded("a", 1.0, RunState::Done, None);
        assert!(matches!(plan_code(&[done], true), Plan::Wait(_)));
        // The inputs changed while a run is out: it ends before the next exploration.
        let mut old = a;
        old.manifest = "m0".into();
        assert!(matches!(plan_code(&[old], true), Plan::Wait(_)));
    }

    #[test]
    fn two_missed_explorations_retire_a_hypothesis_not_two_missed_variants() {
        let miss = Some(Verdict::Miss);
        let a = coded("a", 1.0, RunState::Collected, miss);
        let b = coded("b", 1.0, RunState::Collected, miss);
        assert_eq!(
            code(plan_code(std::slice::from_ref(&a), true)),
            ("h1".into(), "b".into(), 1.0)
        );
        assert_eq!(
            code(plan_code(&[a.clone(), b.clone()], true)),
            ("h1".into(), "a".into(), 2.0)
        );
        let c = coded("a", 2.0, RunState::Collected, miss);
        let first = [a.clone(), b.clone(), c.clone()];
        assert_eq!(
            code(plan_code(&first, true)),
            ("h1".into(), "b".into(), 2.0)
        );
        let d = coded("b", 2.0, RunState::Failed, None);
        assert_eq!(
            code(plan_code(&[a.clone(), b, c, d], true)).0,
            "h2",
            "one miss and one failure is a missed exploration"
        );
        // One variant that works settles it.
        let hit = coded("b", 1.0, RunState::Collected, Some(Verdict::Hit));
        assert_eq!(code(plan_code(&[a, hit], true)).0, "h2");
        // Runs of commits that are no longer variants do not count.
        let gone = [1.0, 2.0].map(|lr| coded("c", lr, RunState::Collected, miss));
        assert_eq!(code(plan_code(&gone, true)), ("h1".into(), "a".into(), 1.0));
    }

    #[test]
    fn a_commit_is_part_of_the_key_and_only_full_ids_are_variants() {
        let p = Params::new();
        let plain = run_key("s", "h", &p, "m", "");
        assert_ne!(plain, run_key("s", "h", &p, "m", &"a".repeat(40)));
        let text = |v: Study| serde_json::json!({"schema_version": 1, "studies": [v]}).to_string();
        assert!(!text(study()).contains("variants"), "old approvals hold");
        assert!(StudyFile::parse(&text(varied())).is_ok());
        for bad in ["main", "abc1234", &"A".repeat(40), &"b".repeat(40)] {
            let mut s = varied();
            s.hypotheses[0].variants[0] = bad.to_owned();
            assert!(StudyFile::parse(&text(s)).is_err(), "{bad}");
        }
    }
}
