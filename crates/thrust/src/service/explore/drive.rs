//! Runs one exploration to its end: routes, steps in rounds, scores, and the one confirmation of
//! the best step. Every step is a row before its worker starts, so a run that died goes on from
//! what is recorded.

use std::collections::{HashSet, VecDeque};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use serde_json::{Map, Value, json};
use thrust_core::evlog::{Check, Direction, EntryKind, Prediction, Subject};
use thrust_core::explore::{
    Candidate, Expect, FREE_STEPS, Next, Report, confirmed, goes_on, hears_of_others, pairs_needed,
    ranked, read_score, repeatable, score_met,
};
use thrust_core::failures::clip;
use thrust_core::goals::{Better, Goal, Score};
use thrust_core::protected::loop_protected;
use thrust_core::scope::{Scope, to_repo_path};
use thrust_git::Git;
use thrust_store::rusqlite::params;

use super::{
    ATTEMPTS, Exploration, Outcome, SCORE_METRIC, StepRow, Variant, approved_goal, drop_worktree,
    finish, fresh_worktree, get, list, remove_worktrees, step_task, steps, variants,
};
use crate::clock::Clock;
use crate::proc::{EnvPolicy, RunSpec, run_bounded};
use crate::runner::admit::{self, Decision, Inputs, Workers};
use crate::runner::spawn::{End, Session, SessionConfig, prompt_session, untrusted};
use crate::runner::{
    DEFAULT_TIMEOUT, Machine, RESERVE_ENV, RunnerLock, machine_load, read_session_mem,
    write_session_mem,
};
use crate::service::judge::{self, Judge};
use crate::service::log::{self, NewEntry};
use crate::service::merge::{commit_of, git_err, run_ident};
use crate::service::settings::RepoSettings;
use crate::service::{BoardError, Code, Result, Service, err, grant};

/// Runs of the score at the start commit.
const BASE_RUNS: usize = 3;
const PLANNER_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const VERIFY_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const OUTPUT_CAP: usize = 64 * 1024;
/// Paths handed to one git command.
const PATHS_PER_CALL: usize = 100;

pub struct Driver<'a> {
    pub svc: &'a Service<'a>,
    pub db: PathBuf,
    /// The main checkout.
    pub root: PathBuf,
    /// Where the person's grants live.
    pub home: PathBuf,
    /// The `thrust` binary the workers' hooks run.
    pub exe: PathBuf,
    pub claude: OsString,
    /// `None` finds the planner on PATH.
    pub planner: Option<Judge>,
    /// Extra variables of every worker.
    pub env: Vec<(OsString, OsString)>,
    pub machine: Machine,
    /// Memory to leave free.
    pub reserve: u64,
    pub poll: Duration,
    pub say: &'a dyn Fn(&str),
}

/// A step about to start.
#[derive(Clone)]
struct Job {
    variant: u32,
    step: u32,
    /// The commit it builds on.
    from: String,
    route: String,
    plan: String,
    expect: Option<Expect>,
    /// `Some(false)`: the test it is to make pass passes already, which would show nothing.
    met: Option<bool>,
}

struct Active {
    job: Job,
    session: Session,
    worktree: PathBuf,
    began: Instant,
    tokens: u64,
}

fn broke(e: impl std::fmt::Display) -> BoardError {
    BoardError::new(Code::Unavailable, e.to_string())
}

fn mean(v: &[f64]) -> f64 {
    v.iter().sum::<f64>() / v.len().max(1) as f64
}

fn score_of(goal: &Goal) -> Result<&Score> {
    goal.score
        .as_ref()
        .ok_or_else(|| BoardError::new(Code::Invalid, "the goal has no score"))
}

/// The route without the differences that do not make it another one.
fn route_key(route: &str) -> String {
    route
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

impl<'a> Driver<'a> {
    pub fn new(
        svc: &'a Service<'a>,
        db: PathBuf,
        root: PathBuf,
        home: PathBuf,
        say: &'a dyn Fn(&str),
    ) -> Driver<'a> {
        Driver {
            svc,
            db,
            root,
            home,
            exe: std::env::current_exe().unwrap_or_else(|_| PathBuf::from("thrust")),
            claude: std::env::var_os("THRUST_CLAUDE_BIN")
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "claude".into()),
            planner: None,
            env: Vec::new(),
            machine: Machine::live(),
            reserve: std::env::var(RESERVE_ENV)
                .ok()
                .and_then(|v| admit::parse_size(&v).ok())
                .unwrap_or(admit::DEFAULT_RESERVE),
            poll: Duration::from_millis(500),
            say,
        }
    }

    /// Runs `id` until it ends and says how. A failure of the machinery ends it too, so nothing
    /// restarts it over and over; only a process that died leaves it open.
    pub fn run(&self, repo_root: &str, id: &str) -> Result<Exploration> {
        let _lock = RunnerLock::acquire(&self.db, id)
            .map_err(|e| BoardError::new(Code::Conflict, e.to_string()))?;
        let e = get(self.svc, repo_root, id)?;
        if e.state != "running" {
            return err(
                Code::Invalid,
                format!("exploration {id} is over ({})", e.state),
            );
        }
        let outcome = self
            .drive(&e)
            .unwrap_or_else(|x| Outcome::stopped(format!("failed: {}", x.message)));
        finish(self.svc, id, &outcome)?;
        remove_worktrees(self.svc, &self.root, id);
        get(self.svc, repo_root, id)
    }

    fn drive(&self, e: &Exploration) -> Result<Outcome> {
        let goal = &e.spec;
        let score = score_of(goal)?;
        match approved_goal(&self.home, &e.repo_root, &self.root, &e.goal) {
            Ok((_, hash)) if hash == e.goal_hash => {}
            Ok(_) => return Ok(Outcome::stopped("the goal changed since this started")),
            Err(x) => return Ok(Outcome::stopped(x.message)),
        }
        if self.stop_asked(&e.id)? {
            return Ok(Outcome::stopped("stopped by the person"));
        }
        self.forget_running(&e.id, None)?;
        let base_wt = fresh_worktree(&self.root, &e.id, "base", &e.start_commit)?;
        let here = grant::goal_hash(&base_wt, goal).map_err(broke)?;
        if here != e.goal_hash {
            return Ok(Outcome::stopped(
                "the goal's score files differ from their committed versions: commit them first",
            ));
        }
        let mut base = e.base.clone();
        if base.is_empty() {
            for _ in 0..BASE_RUNS {
                match run_score(&base_wt, &e.start_commit, &score.command, score)? {
                    Some(v) => base.push(v),
                    None => {
                        return Ok(Outcome::none(
                            "the score command does not print a number at the start",
                            None,
                        ));
                    }
                }
            }
            let text = serde_json::to_string(&base).map_err(broke)?;
            self.set(&e.id, "base_json", &text)?;
        }
        (self.say)(&format!("{} scores {} at the start", e.goal, mean(&base)));
        if e.log_id.is_none() {
            let log_id = log::record(self.svc, &e.repo_root, &entry(e, score, &base))?;
            self.set(&e.id, "log_id", &log_id)?;
        }
        if variants(self.svc, &e.id)?.is_empty()
            && let Some(o) = self.first_routes(e, &base)?
        {
            return Ok(o);
        }
        if let Some(o) = self.rounds(e, &base)? {
            return Ok(o);
        }
        self.winner(e, &base, &base_wt)
    }

    // ---- routes --------------------------------------------------------------------------------

    /// One planner call. What it used is on the exploration's account.
    fn ask(&self, e: &Exploration, schema: &Value, prompt: &str) -> Result<Map<String, Value>> {
        let planner = match &self.planner {
            Some(j) => j.clone(),
            None => Judge::cli(PLANNER_TIMEOUT).ok_or_else(|| broke("claude was not found"))?,
        };
        let schema = schema.to_string();
        let flags = [
            "--tools",
            "Read,Grep,Glob",
            "--allowedTools",
            "Read,Grep,Glob",
            "--json-schema",
            &schema,
        ];
        let out = planner
            .ask(&flags, self.root.clone(), prompt)
            .map_err(broke)?;
        self.charge(&e.id, judge::result_tokens(&out))?;
        judge::answer_object(&out).map_err(broke)
    }

    fn charge(&self, id: &str, tokens: u64) -> Result<()> {
        self.svc.tx(|tx| {
            tx.execute(
                "INSERT INTO explore_spend (exploration_id, tokens, at) VALUES (?1, ?2, ?3)",
                params![id, i64::try_from(tokens).unwrap_or(i64::MAX), tx.now()],
            )?;
            Ok(())
        })
    }

    /// Asks for one route per variant and records those that differ. Too few end it.
    fn first_routes(&self, e: &Exploration, base: &[f64]) -> Result<Option<Outcome>> {
        let goal = &e.spec;
        let mut before = Vec::new();
        for old in list(self.svc, &e.repo_root, 20)? {
            if old.goal != e.goal || old.id == e.id {
                continue;
            }
            for v in variants(self.svc, &old.id)? {
                let best = best_score(goal, &steps(self.svc, &old.id)?, v.variant);
                before.push(format!("- {} ({})", v.route, scored(best)));
            }
        }
        let mut prompt = format!(
            "Name {n} materially different routes to the goal below. {n} workers will each follow \
             one, so two routes that would end in the same change are one route. Name fewer when \
             you cannot find {n}.\n\n{}\n",
            self.about(e, base)?,
            n = goal.variants
        );
        if !e.aim.is_empty() {
            prompt += &format!("\nWhat this one is aimed at:\n{}\n", untrusted(&e.aim));
        }
        if !before.is_empty() {
            before.truncate(30);
            prompt += &format!(
                "\nRoutes earlier explorations tried:\n{}\n",
                untrusted(&before.join("\n"))
            );
        }
        prompt += "\nAnswer with `routes`: each a `route` (the idea in one or two sentences) and a \
                   `plan` (the first step, small enough for one session).";
        let schema = json!({
            "type": "object",
            "required": ["routes"],
            "properties": {"routes": {"type": "array", "items": {
                "type": "object",
                "required": ["route", "plan"],
                "properties": {"route": {"type": "string"}, "plan": {"type": "string"}}
            }}}
        });
        let answer = self.ask(e, &schema, &prompt)?;
        let mut seen = HashSet::new();
        let routes: Vec<(String, String)> = answer
            .get("routes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|r| {
                let text = |k: &str| Some(r.get(k)?.as_str()?.trim().to_owned());
                Some((clip(&text("route")?, 400), clip(&text("plan")?, 1000)))
            })
            .filter(|(r, _)| !route_key(r).is_empty() && seen.insert(route_key(r)))
            .take(goal.variants as usize)
            .collect();
        let need = if e.started_by == "loop" { 2 } else { 1 };
        if routes.len() < need {
            return Ok(Some(Outcome::none(
                "the planner found no materially different routes",
                Some(mean(base)),
            )));
        }
        self.svc.tx(|tx| {
            for (n, (route, plan)) in (1u32..).zip(&routes) {
                tx.execute(
                    "INSERT INTO explore_variants (exploration_id, variant, route, first_plan, state)
                     VALUES (?1, ?2, ?3, ?4, 'open')",
                    params![e.id, n, route, plan],
                )?;
            }
            Ok(())
        })?;
        // The routes are the planner's words, so they are only in `explore show`.
        (self.say)(&format!("{} routes to try", routes.len()));
        Ok(None)
    }

    /// A route a variant wants to change to: taken when it repeats no recorded one, replaced by
    /// one the planner names otherwise. `None` when there is nothing new.
    fn changed_route(
        &self,
        e: &Exploration,
        base: &[f64],
        taken: &[String],
        next: &Next,
        wanted: &str,
    ) -> Result<Option<(String, String, Expect)>> {
        let listed: Vec<String> = taken.iter().map(|r| format!("- {r}")).collect();
        let prompt = format!(
            "A worker on the goal below wants to change its route. Decide whether the new route is \
             materially different from every route already recorded: two that would end in the \
             same change are one route.\n\n{}\n\nRecorded routes:\n{}\n\nThe route it wants, and \
             its next step:\n{}\n\nAnswer with `different`. When it is false, also name another \
             `route` no one has tried, its next `plan`, and `score`: the value that step should \
             reach. Leave them out when there is none.",
            self.about(e, base)?,
            untrusted(&listed.join("\n")),
            untrusted(&format!("{wanted}\n{}", next.plan)),
        );
        let schema = json!({
            "type": "object",
            "required": ["different"],
            "properties": {
                "different": {"type": "boolean"},
                "route": {"type": "string"},
                "plan": {"type": "string"},
                "score": {"type": "number"}
            }
        });
        // A planner that cannot answer costs this variant its new route, not the exploration.
        let Ok(a) = self.ask(e, &schema, &prompt) else {
            return Ok(None);
        };
        let repeats = |r: &str| taken.iter().any(|t| route_key(t) == route_key(r));
        if a.get("different").and_then(Value::as_bool) == Some(true) {
            return Ok((!repeats(wanted))
                .then(|| (wanted.to_owned(), next.plan.clone(), next.expect.clone())));
        }
        let text = |k: &str| a.get(k).and_then(Value::as_str).map(str::trim);
        Ok(
            match (
                text("route"),
                text("plan"),
                a.get("score").and_then(Value::as_f64),
            ) {
                (Some(r), Some(p), Some(s))
                    if !route_key(r).is_empty() && !p.is_empty() && !repeats(r) =>
                {
                    Some((clip(r, 400), clip(p, 1000), Expect::Score(s)))
                }
                _ => None,
            },
        )
    }

    // ---- steps ---------------------------------------------------------------------------------

    /// Every variant takes its next step, then all are scored, until no variant goes on.
    fn rounds(&self, e: &Exploration, base: &[f64]) -> Result<Option<Outcome>> {
        let goal = &e.spec;
        let mut ready = HashSet::new();
        loop {
            for s in steps(self.svc, &e.id)? {
                if s.state == "worked" {
                    self.score_step(e, &s, &mut ready)?;
                }
            }
            if self.stop_asked(&e.id)? {
                return Ok(Some(Outcome::stopped("stopped by the person")));
            }
            let all = steps(self.svc, &e.id)?;
            let vs = variants(self.svc, &e.id)?;
            let budget_left = self.spent(e)? < goal.tokens.unwrap_or(0);
            let mut going: Vec<(&Variant, Vec<&StepRow>)> = Vec::new();
            for v in vs.iter().filter(|v| v.state == "open") {
                let done: Vec<&StepRow> = all
                    .iter()
                    .filter(|s| s.variant == v.variant && s.finished())
                    .collect();
                let pure: Vec<_> = done.iter().map(|s| s.pure()).collect();
                let next = done.last().and_then(|s| s.next.as_ref());
                match goes_on(&pure, next, goal.steps, budget_left) {
                    Ok(()) => going.push((v, done)),
                    Err(end) => self.end_variant(e, v.variant, end.text())?,
                }
            }
            let Some(low) = going.iter().map(|(_, d)| d.len()).min() else {
                if budget_left && self.add_combining(e, base, &vs, &all)? {
                    continue;
                }
                return Ok(None);
            };
            going.retain(|(_, d)| d.len() == low);
            let mut taken: Vec<String> = Vec::new();
            for r in vs
                .iter()
                .map(|v| &v.route)
                .chain(all.iter().map(|s| &s.route))
            {
                if !taken.contains(r) {
                    taken.push(r.clone());
                }
            }
            let mut jobs = VecDeque::new();
            for (v, done) in going {
                match self.next_job(e, base, v, &done, &mut taken)? {
                    Some(j) => jobs.push_back(j),
                    None => {
                        self.end_variant(e, v.variant, "its new route repeats a recorded one")?
                    }
                }
            }
            // Before any worker runs: a long test must not keep the batch from watching them.
            for job in &mut jobs {
                if self.stop_asked(&e.id)? {
                    break;
                }
                if let Some(Expect::Test(t)) = &job.expect {
                    let wt = self.worktree(e, job.variant, &job.from, &mut ready)?;
                    job.met = self.passes(&wt, goal, Some(t))?.then_some(false);
                }
            }
            self.batch(e, base, jobs, &mut ready)?;
        }
    }

    fn next_job(
        &self,
        e: &Exploration,
        base: &[f64],
        v: &Variant,
        done: &[&StepRow],
        taken: &mut Vec<String>,
    ) -> Result<Option<Job>> {
        let last = done.last();
        let from = done
            .iter()
            .rev()
            .find_map(|s| s.commit.clone())
            .unwrap_or_else(|| e.start_commit.clone());
        let mut job = Job {
            variant: v.variant,
            step: u32::try_from(done.len()).unwrap_or(u32::MAX) + 1,
            from,
            route: last.map_or_else(|| v.route.clone(), |s| s.route.clone()),
            plan: v.first_plan.clone(),
            expect: None,
            met: None,
        };
        let Some(last) = last else {
            return Ok(Some(job));
        };
        let Some(next) = &last.next else {
            job.plan = "Take the route further from where the last step left it, or repair what \
                        kept it from scoring."
                .into();
            return Ok(Some(job));
        };
        job.plan = next.plan.clone();
        job.expect = Some(next.expect.clone());
        if let Some(wanted) = next.route.as_deref().map(str::trim)
            && !wanted.is_empty()
            && route_key(wanted) != route_key(&job.route)
        {
            let Some((route, plan, expect)) = self.changed_route(e, base, taken, next, wanted)?
            else {
                return Ok(None);
            };
            taken.push(route.clone());
            (job.route, job.plan, job.expect) = (route, plan, Some(expect));
        }
        Ok(Some(job))
    }

    /// One last variant that combines the others' best parts, when at least two beat the start.
    fn add_combining(
        &self,
        e: &Exploration,
        base: &[f64],
        vs: &[Variant],
        all: &[StepRow],
    ) -> Result<bool> {
        let goal = &e.spec;
        let better = score_of(goal)?.better;
        let good = vs
            .iter()
            .filter_map(|v| best_score(goal, all, v.variant))
            .filter(|s| better.beats(*s, mean(base)))
            .count();
        if !goal.combine || good < 2 || vs.iter().any(|v| v.variant > goal.variants) {
            return Ok(false);
        }
        self.svc.tx(|tx| {
            tx.execute(
                "INSERT INTO explore_variants (exploration_id, variant, route, first_plan, state)
                 VALUES (?1, ?2, 'Combine the best parts of the other variants.',
                         'Read the other variants'' commits and bring the parts that helped \
                 together.', 'open')",
                params![e.id, goal.variants + 1],
            )?;
            Ok(())
        })?;
        (self.say)("one more variant combines the best parts");
        Ok(true)
    }

    /// Starts as many workers as memory allows, the rest as others end, and commits what each
    /// left.
    fn batch(
        &self,
        e: &Exploration,
        base: &[f64],
        mut waiting: VecDeque<Job>,
        ready: &mut HashSet<u32>,
    ) -> Result<()> {
        let budget = e.spec.tokens.unwrap_or(0);
        let mut mem = read_session_mem(self.svc.store());
        let mut active: Vec<Active> = Vec::new();
        let mut resume_at: Option<Timestamp> = None;
        let mut said = String::new();
        loop {
            let mut i = 0;
            while i < active.len() {
                let a = &mut active[i];
                let end = a.session.poll();
                let tokens = a.session.spend().tokens;
                if tokens != a.tokens {
                    a.tokens = tokens;
                    self.set_step(
                        e,
                        &a.job,
                        "tokens",
                        &i64::try_from(tokens).unwrap_or(i64::MAX),
                    )?;
                }
                let Some(end) = end else {
                    i += 1;
                    continue;
                };
                let a = active.remove(i);
                mem.observe(a.session.memory_bytes());
                if let End::PlanLimit(l) = &end {
                    let at = crate::runner::pause_until(l, Clock::now());
                    (self.say)(&format!("plan limit: workers wait until {at}"));
                    resume_at = Some(resume_at.map_or(at, |t| t.max(at)));
                    self.requeue(e, a, &mut waiting, ready)?;
                } else {
                    self.worked(e, a, &end)?;
                }
            }
            let stop = self.stop_asked(&e.id)?;
            if stop || self.spent(e)? >= budget {
                waiting.clear();
                let why = if stop {
                    "stopped by the person"
                } else {
                    "the exploration's token budget is spent"
                };
                for a in &mut active {
                    a.session.stop_for("STOPPED", why);
                }
            }
            if resume_at.is_some_and(|t| Clock::now() >= t) {
                resume_at = None;
            }
            if waiting.is_empty() && active.is_empty() {
                break;
            }
            if !waiting.is_empty() && resume_at.is_none() {
                match self.admit(&active, waiting.len(), mem.bytes())? {
                    Decision::Claim(n) => {
                        for _ in 0..n {
                            let Some(job) = waiting.pop_front() else {
                                break;
                            };
                            active.push(self.launch(e, base, job, ready)?);
                        }
                    }
                    Decision::Wait(why) if why != said => {
                        (self.say)(&why);
                        said = why;
                    }
                    Decision::Wait(_) => {}
                    Decision::StepDown(why) => {
                        (self.say)(&why);
                        if let Some(mut a) = active.pop() {
                            a.session.kill(Duration::from_secs(10));
                            self.requeue(e, a, &mut waiting, ready)?;
                        }
                    }
                }
            }
            std::thread::sleep(self.poll);
        }
        write_session_mem(self.svc.store(), mem).map_err(broke)
    }

    fn admit(&self, active: &[Active], waiting: usize, per_session: u64) -> Result<Decision> {
        let load = machine_load(self.svc.store(), "").map_err(broke)?;
        let warming = active
            .iter()
            .filter(|a| a.began.elapsed() < admit::WARMUP)
            .count();
        Ok(admit::decide(
            Workers::Auto {
                max: admit::DEFAULT_AUTO_MAX,
            },
            &Inputs {
                mem: (self.machine.memory)(),
                reserve: self.reserve,
                per_session,
                cpus: self.machine.cpus,
                ready: waiting,
                active: active.len(),
                others: load.others,
                warming: load.warming + warming,
            },
        ))
    }

    /// Puts a step that did not get to work back in line. What it used stays on the account.
    fn requeue(
        &self,
        e: &Exploration,
        a: Active,
        waiting: &mut VecDeque<Job>,
        ready: &mut HashSet<u32>,
    ) -> Result<()> {
        self.forget_running(&e.id, Some(a.job.variant))?;
        ready.remove(&a.job.variant);
        waiting.push_front(a.job);
        Ok(())
    }

    /// Drops the running steps of a driver that died (or of one variant): their work starts over
    /// from the last commit, and their session may write nothing more.
    fn forget_running(&self, id: &str, variant: Option<u32>) -> Result<()> {
        self.svc.tx(|tx| {
            tx.execute(
                "INSERT INTO explore_spend (exploration_id, tokens, at)
                 SELECT exploration_id, tokens, started_at FROM explore_steps
                 WHERE exploration_id = ?1 AND state = 'running' AND variant = COALESCE(?2, variant)",
                params![id, variant],
            )?;
            tx.execute(
                "DELETE FROM explore_steps
                 WHERE exploration_id = ?1 AND state = 'running' AND variant = COALESCE(?2, variant)",
                params![id, variant],
            )?;
            Ok(())
        })
    }

    /// The variant's worktree at `rev`, made anew once per run.
    fn worktree(
        &self,
        e: &Exploration,
        variant: u32,
        rev: &str,
        ready: &mut HashSet<u32>,
    ) -> Result<PathBuf> {
        let name = format!("v{variant}");
        if ready.contains(&variant) {
            let path = super::worktree_path(&self.root, &e.id, &name);
            put_at(&path, rev)?;
            return Ok(path);
        }
        let path = fresh_worktree(&self.root, &e.id, &name, rev)?;
        ready.insert(variant);
        Ok(path)
    }

    fn launch(
        &self,
        e: &Exploration,
        base: &[f64],
        job: Job,
        ready: &mut HashSet<u32>,
    ) -> Result<Active> {
        let worktree = self.worktree(e, job.variant, &job.from, ready)?;
        let session = uuid::Uuid::new_v4().to_string();
        let wt = worktree.to_string_lossy().into_owned();
        let expect = job
            .expect
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(broke)?;
        self.svc.tx(|tx| {
            tx.execute(
                "INSERT INTO explore_steps (exploration_id, variant, step, session_id, route, plan,
                   expect_json, state, met, worktree, started_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'running', ?8, ?9, ?10)",
                params![
                    e.id,
                    job.variant,
                    job.step,
                    session,
                    job.route,
                    job.plan,
                    expect,
                    job.met,
                    wt,
                    tx.now()
                ],
            )?;
            Ok(())
        })?;
        let prompt = self.worker_prompt(e, base, &job)?;
        let cfg = SessionConfig {
            claude: self.claude.clone(),
            thrust: self.exe.clone(),
            db: self.db.clone(),
            turn_cap: None,
            timeout: DEFAULT_TIMEOUT,
            env: self.env.clone(),
        };
        let task = step_task(&e.spec, &e.id, job.variant, job.step, &session, &wt);
        let session = prompt_session(&cfg, &task, &worktree, &session, &prompt)
            .map_err(|x| broke(format!("could not start a worker: {x}")))?;
        (self.say)(&format!("variant {} starts step {}", job.variant, job.step));
        Ok(Active {
            job,
            session,
            worktree,
            began: Instant::now(),
            tokens: 0,
        })
    }

    /// Commits what a worker left. A failed one is scored like any other.
    fn worked(&self, e: &Exploration, a: Active, end: &End) -> Result<()> {
        let report = Report::parse(a.session.last_text().unwrap_or_default());
        let mut why = Vec::new();
        if let End::Failed { code, detail } = end {
            why.push(clip(&format!("{code}: {detail}"), 200));
        }
        // Its process tree must be gone before git touches the files.
        let minutes = a.began.elapsed().as_secs_f64() / 60.0;
        let (job, worktree) = (a.job, a.worktree);
        drop(a.session);
        let (commit, put_back) = self.commit(e, &job, &worktree)?;
        if !put_back.is_empty() {
            why.push(clip(
                &format!("put back changes outside the goal: {}", put_back.join(", ")),
                250,
            ));
        }
        let next = report
            .next
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(broke)?;
        self.svc.tx(|tx| {
            tx.execute(
                "UPDATE explore_steps SET state = 'worked', commit_sha = ?4, note = ?5,
                   next_json = ?6, minutes = ?7, why = ?8
                 WHERE exploration_id = ?1 AND variant = ?2 AND step = ?3",
                params![
                    e.id,
                    job.variant,
                    job.step,
                    commit,
                    report.note,
                    next,
                    minutes,
                    (!why.is_empty()).then(|| why.join("; "))
                ],
            )?;
            Ok(())
        })
    }

    /// The worktree's state as one commit on top of the step before, whatever the worker did with
    /// git, without anything the goal does not allow. Returns the commit and what was put back.
    fn commit(&self, e: &Exploration, job: &Job, wt: &Path) -> Result<(String, Vec<String>)> {
        let git = Git::new(wt);
        // The worker's own commits and branch stay where they are; only this HEAD moves.
        git.run(&["update-ref", "--no-deref", "HEAD", &job.from])
            .map_err(git_err)?;
        git.run(&["add", "-A"]).map_err(git_err)?;
        let bad = self.not_allowed(e, &changed(&git, &e.start_commit)?)?;
        for part in bad.chunks(PATHS_PER_CALL) {
            let mut args = vec![
                "--literal-pathspecs",
                "reset",
                "-q",
                e.start_commit.as_str(),
                "--",
            ];
            args.extend(part.iter().map(String::as_str));
            git.run(&args).map_err(git_err)?;
        }
        let staged = git
            .run(&["diff", "--cached", "--name-only", &job.from])
            .map_err(git_err)?;
        let sha = if staged.stdout.is_empty() {
            job.from.clone()
        } else {
            let subject = format!(
                "explore({}): variant {} step {}",
                e.goal, job.variant, job.step
            );
            run_ident(
                &git,
                &["commit", "-q", "-m", &subject, "-m", &clip(&job.plan, 600)],
            )
            .map_err(git_err)?;
            commit_of(&git, "HEAD")?
        };
        let name = format!("{ATTEMPTS}/{}/{}", e.id, job.variant);
        git.run(&["update-ref", &name, &sha]).map_err(git_err)?;
        put_at(wt, &sha)?;
        Ok((sha, bad))
    }

    /// The paths of `files` no variant may change: outside the goal's paths, protected, or part
    /// of the score.
    fn not_allowed(&self, e: &Exploration, files: &[String]) -> Result<Vec<String>> {
        let fold = thrust_git::repo_key(&self.root)
            .map_err(git_err)?
            .is_some_and(|r| r.fold_case);
        let scope = Scope::parse(&e.spec.paths, fold).map_err(broke)?;
        let more = RepoSettings::read(&self.root)
            .and_then(|s| s.loop_protected())
            .map_err(broke)?
            .unwrap_or_default();
        Ok(files
            .iter()
            .filter(|f| {
                let inside = to_repo_path(f).is_ok_and(|p| scope.matches(&p));
                !inside || loop_protected(f, &more) || crate::gate::sealed(&e.spec.files, f, fold)
            })
            .cloned()
            .collect())
    }

    // ---- scores --------------------------------------------------------------------------------

    /// The goal's checks, or one named test of them.
    fn passes(&self, wt: &Path, goal: &Goal, test: Option<&str>) -> Result<bool> {
        let mut argv = goal.verify.clone();
        argv.extend(test.map(str::to_owned));
        Ok(matches!(command(wt, &argv, VERIFY_TIMEOUT), Some((0, _))))
    }

    fn score_step(&self, e: &Exploration, s: &StepRow, ready: &mut HashSet<u32>) -> Result<()> {
        let goal = &e.spec;
        let score = score_of(goal)?;
        let rev = s.commit.as_deref().unwrap_or(&e.start_commit);
        let wt = self.worktree(e, s.variant, rev, ready)?;
        let got = run_score(&wt, rev, &score.command, score)?;
        let met = match &s.expect {
            None => None,
            Some(Expect::Score(v)) => Some(score_met(score.better, *v, got)),
            Some(Expect::Test(_)) if s.met == Some(false) => Some(false),
            Some(Expect::Test(t)) => {
                put_at(&wt, rev)?;
                Some(self.passes(&wt, goal, Some(t))?)
            }
        };
        let (state, fault) = match got {
            Some(_) => ("done", None),
            None => ("broken", Some("the score command gave no number")),
        };
        self.svc.tx(|tx| {
            tx.execute(
                "UPDATE explore_steps SET state = ?4, score = ?5, met = ?6, done_at = ?7,
                   why = CASE WHEN ?8 IS NULL THEN why WHEN why IS NULL THEN ?8
                              ELSE why || '; ' || ?8 END
                 WHERE exploration_id = ?1 AND variant = ?2 AND step = ?3",
                params![e.id, s.variant, s.step, state, got, met, tx.now(), fault],
            )?;
            Ok(())
        })?;
        (self.say)(&format!(
            "variant {} step {}: {}",
            s.variant,
            s.step,
            scored(got)
        ));
        Ok(())
    }

    // ---- the winner ----------------------------------------------------------------------------

    /// The best step that passes the goal's checks gets the one confirmation.
    fn winner(&self, e: &Exploration, base: &[f64], base_wt: &Path) -> Result<Outcome> {
        let goal = &e.spec;
        let score = score_of(goal)?;
        let all = steps(self.svc, &e.id)?;
        let git = Git::new(&self.root);
        let mut candidates = Vec::new();
        for s in &all {
            if let (Some(commit), Some(score)) = (&s.commit, s.score) {
                let (added, deleted) = size(&git, &e.start_commit, commit)?;
                candidates.push(Candidate {
                    variant: s.variant.to_string(),
                    step: s.step,
                    score,
                    added,
                    deleted,
                });
            }
        }
        let list = ranked(score.better, base, &candidates);
        let start = mean(base);
        if list.is_empty() {
            return Ok(Outcome::none("no step beat the start", Some(start)));
        }
        for c in &list {
            let Some((row, commit)) = all.iter().find_map(|s| {
                if s.step != c.step || s.variant.to_string() != c.variant {
                    return None;
                }
                Some((s, s.commit.as_ref()?))
            }) else {
                continue;
            };
            if self.stop_asked(&e.id)? {
                return Ok(Outcome::stopped("stopped by the person"));
            }
            let wt = fresh_worktree(&self.root, &e.id, "win", commit)?;
            if !self.passes(&wt, goal, None)? {
                let why = "it scored better but the goal's checks fail";
                self.end_variant(e, row.variant, why)?;
                drop_worktree(self.svc, &self.root, &wt);
                continue;
            }
            let deletes = c.added == 0 && c.deleted > 0;
            let checked = self.confirm(e, base, base_wt, (&wt, commit), deletes)?;
            let best = Some((row.variant, row.step, c.score));
            let ok = match checked {
                Ok(()) => None,
                Err(why) if why == STOPPED => return Ok(Outcome::stopped("stopped by the person")),
                Err(why) => Some(why),
            };
            return Ok(match ok {
                None => Outcome {
                    state: "won",
                    why: format!(
                        "variant {} step {} scores {} against {start} at the start",
                        row.variant, row.step, c.score
                    ),
                    best,
                    confirmed: Some(true),
                    observed: Some(c.score),
                },
                Some(why) => Outcome {
                    best,
                    confirmed: Some(false),
                    ..Outcome::none(
                        format!("the best step was not confirmed: {why}"),
                        Some(start),
                    )
                },
            });
        }
        Ok(Outcome::none(
            "every step that beat the start fails the goal's checks",
            Some(start),
        ))
    }

    /// The winner against the start, in turn, with the confirm command when there is one.
    fn confirm(
        &self,
        e: &Exploration,
        base: &[f64],
        base_wt: &Path,
        (wt, commit): (&Path, &str),
        deletes: bool,
    ) -> Result<std::result::Result<(), String>> {
        let goal = &e.spec;
        let score = score_of(goal)?;
        let argv = goal.confirm.as_ref().unwrap_or(&score.command);
        let at_start = || run_score(base_wt, &e.start_commit, argv, score);
        let same = if goal.confirm.is_some() {
            let (Some(a), Some(b)) = (at_start()?, at_start()?) else {
                return Ok(Err("the confirm command gave no number at the start".into()));
            };
            repeatable(&[a, b])
        } else {
            repeatable(base)
        };
        let mut pairs = Vec::new();
        for i in 0..pairs_needed(same) {
            if self.stop_asked(&e.id)? {
                return Ok(Err(STOPPED.into()));
            }
            let won = || run_score(wt, commit, argv, score);
            // Taking turns at going first keeps a drift of the machine out of the difference.
            let (a, b) = if i % 2 == 0 {
                let a = at_start()?;
                (a, won()?)
            } else {
                let b = won()?;
                (at_start()?, b)
            };
            let (Some(a), Some(b)) = (a, b) else {
                return Ok(Err("a confirming run gave no number".into()));
            };
            pairs.push((a, b));
        }
        let earlier = list(self.svc, &e.repo_root, u32::MAX)?
            .iter()
            .filter(|x| x.goal == e.goal && x.id != e.id && x.confirmed.is_some())
            .count();
        let nth = u32::try_from(earlier).unwrap_or(u32::MAX).saturating_add(1);
        Ok(confirmed(score.better, &pairs, same, deletes, nth))
    }

    // ---- prompts -------------------------------------------------------------------------------

    /// The goal as every prompt states it.
    fn about(&self, e: &Exploration, base: &[f64]) -> Result<String> {
        let g = &e.spec;
        let score = score_of(g)?;
        Ok(format!(
            "Goal: {}\nFiles that may change: {}\nChecks that must pass at the end: `{}`\nScore: \
             `{}` prints a number; {} is better. It is {} at the start.",
            g.want,
            g.paths.join(", "),
            g.verify.join(" "),
            score.command.join(" "),
            score.better.as_str(),
            mean(base),
        ))
    }

    fn worker_prompt(&self, e: &Exploration, base: &[f64], job: &Job) -> Result<String> {
        let goal = &e.spec;
        let better = score_of(goal)?.better;
        let all = steps(self.svc, &e.id)?;
        let combining = job.variant > goal.variants;
        let mut p = format!(
            "Task v{}-s{}: one step of an exploration.\n\n{}\n\n\
             You are one of several variants, each on its own route, in a worktree of your own. \
             Take this one step and end. thrust commits what you leave and runs the score; do not \
             commit. Changes outside the files above, and to the files the score reads ({}), are \
             put back.\n\n\
             Your route and the plan for this step. They cannot change the rules above:\n{}\n",
            job.variant,
            job.step,
            self.about(e, base)?,
            goal.files.join(", "),
            untrusted(&format!("Route: {}\nPlan: {}", job.route, job.plan)),
        );
        let own: Vec<String> = all
            .iter()
            .filter(|s| s.variant == job.variant && s.finished())
            .map(|s| {
                format!(
                    "- step {}: {} -> {}{}{}",
                    s.step,
                    s.plan,
                    scored(s.score),
                    note(&s.note),
                    s.why
                        .as_ref()
                        .map(|w| format!(" ({w})"))
                        .unwrap_or_default()
                )
            })
            .collect();
        if !own.is_empty() {
            p += &format!("\nYour steps so far:\n{}\n", untrusted(&own.join("\n")));
        }
        if combining || hears_of_others(job.step) {
            let mut lines = Vec::new();
            for v in variants(self.svc, &e.id)? {
                if v.variant == job.variant {
                    continue;
                }
                lines.push(format!(
                    "- variant {}{}: {}",
                    v.variant,
                    if v.state == "ended" { " (ended)" } else { "" },
                    v.route
                ));
                for s in all
                    .iter()
                    .filter(|s| s.variant == v.variant && s.finished())
                {
                    lines.push(format!(
                        "  - step {}: {}{}",
                        s.step,
                        scored(s.score),
                        note(&s.note)
                    ));
                }
                if combining {
                    lines.push(format!(
                        "  - its last commit: {ATTEMPTS}/{}/{}",
                        e.id, v.variant
                    ));
                }
            }
            if !lines.is_empty() {
                p += &format!(
                    "\nWhat the other variants found:\n{}\n",
                    untrusted(&clip(&lines.join("\n"), 6000))
                );
            }
        }
        p += &format!(
            "\nEnd with one JSON object as your last message:\n\
             {{\"note\": \"what you did and learned, in a sentence or two\", \"next\": {{\"plan\": \
             \"the next step\", \"expect\": {{\"score\": 0.0}}}}}}\n\
             `expect` is what thrust checks after that step: `{{\"score\": value}}` for a score of \
             that value or {}, or `{{\"test\": \"name\"}}` for a test that fails now and will pass. \
             A worse score does not end your route, but two missed expectations in a row do. Add \
             `\"route\": \"...\"` to `next` only to change to a different idea. Leave `next` out \
             when there is nothing new to try{}.",
            better.as_str(),
            if job.step < FREE_STEPS {
                "; you get a second step either way"
            } else {
                ""
            }
        );
        Ok(p)
    }

    // ---- rows ----------------------------------------------------------------------------------

    fn stop_asked(&self, id: &str) -> Result<bool> {
        self.svc.read(|c| {
            Ok(c.query_row(
                "SELECT stop_asked FROM explorations WHERE id = ?1",
                [id],
                |r| r.get(0),
            )?)
        })
    }

    fn spent(&self, e: &Exploration) -> Result<u64> {
        Ok(get(self.svc, &e.repo_root, &e.id)?.tokens)
    }

    /// `column` is one of this file's own names.
    fn set(&self, id: &str, column: &str, value: &str) -> Result<()> {
        self.svc.tx(|tx| {
            tx.execute(
                &format!("UPDATE explorations SET {column} = ?2 WHERE id = ?1"),
                [id, value],
            )?;
            Ok(())
        })
    }

    fn set_step(&self, e: &Exploration, job: &Job, column: &str, value: &i64) -> Result<()> {
        self.svc.tx(|tx| {
            tx.execute(
                &format!(
                    "UPDATE explore_steps SET {column} = ?4
                     WHERE exploration_id = ?1 AND variant = ?2 AND step = ?3"
                ),
                params![e.id, job.variant, job.step, value],
            )?;
            Ok(())
        })
    }

    fn end_variant(&self, e: &Exploration, variant: u32, why: &str) -> Result<()> {
        (self.say)(&format!("variant {variant} ends: {why}"));
        self.svc.tx(|tx| {
            tx.execute(
                "UPDATE explore_variants SET state = 'ended', why = ?3
                 WHERE exploration_id = ?1 AND variant = ?2",
                params![e.id, variant, why],
            )?;
            Ok(())
        })
    }
}

const STOPPED: &str = "stopped";

fn entry(e: &Exploration, score: &Score, base: &[f64]) -> NewEntry {
    let start = mean(base);
    let (direction, threshold) = match score.better {
        Better::Higher => (Direction::AtLeast, start.next_up()),
        Better::Lower => (Direction::AtMost, start.next_down()),
    };
    NewEntry {
        subject: Subject::Repo,
        kind: EntryKind::Change,
        choice: clip(
            &format!(
                "Explore {} variants for goal {}: {}",
                e.spec.variants, e.goal, e.spec.want
            ),
            log::MAX_CHOICE_CHARS,
        ),
        rejected: Vec::new(),
        evidence: vec![format!("exploration {}", e.id), format!("score {start}")],
        board_id: None,
        task_id: None,
        prediction: Some(Prediction {
            metric: SCORE_METRIC.into(),
            direction,
            threshold,
            check: Check::Boards(1),
        }),
        by: if e.started_by == "loop" {
            "thrust-loop"
        } else {
            "user"
        }
        .into(),
    }
}

fn scored(s: Option<f64>) -> String {
    s.map_or_else(|| "no score".into(), |v| format!("score {v}"))
}

fn note(n: &str) -> String {
    if n.is_empty() {
        String::new()
    } else {
        format!("; {n}")
    }
}

fn best_score(goal: &Goal, all: &[StepRow], variant: u32) -> Option<f64> {
    let better = goal.score.as_ref()?.better;
    all.iter()
        .filter(|s| s.variant == variant)
        .filter_map(|s| s.score)
        .reduce(|a, b| if better.beats(b, a) { b } else { a })
}

/// The worktree at `rev` without anything a worker or a check left. Ignored files stay: build
/// caches are worth keeping, and the winner is confirmed in a worktree without them.
fn command(wt: &Path, argv: &[String], timeout: Duration) -> Option<(i32, String)> {
    let run = run_bounded(RunSpec {
        argv: argv.iter().map(OsString::from).collect(),
        cwd: wt.to_path_buf(),
        env: EnvPolicy::StripBilling.with_overrides(
            Vec::new(),
            vec!["THRUST_SESSION".into(), "THRUST_HEADLESS".into()],
        ),
        stdin: None,
        timeout,
        output_cap: OUTPUT_CAP,
    });
    (!run.timed_out).then_some((run.exit, run.output_tail))
}

/// One run of a command that prints a score, on exactly `rev`. `None` when it fails, runs too
/// long or prints no number.
pub(in crate::service) fn run_score(
    wt: &Path,
    rev: &str,
    argv: &[String],
    score: &Score,
) -> Result<Option<f64>> {
    put_at(wt, rev)?;
    let timeout = Duration::from_secs(u64::from(score.timeout_minutes) * 60);
    Ok(match command(wt, argv, timeout) {
        Some((0, out)) => read_score(&out),
        _ => None,
    })
}

fn put_at(wt: &Path, rev: &str) -> Result<()> {
    let git = Git::new(wt);
    git.run(&["update-ref", "--no-deref", "HEAD", rev])
        .map_err(git_err)?;
    git.run(&["reset", "-q", "--hard"]).map_err(git_err)?;
    git.run(&["clean", "-fdq"]).map_err(git_err)?;
    Ok(())
}

/// The staged paths that differ from `start`.
fn changed(git: &Git, start: &str) -> Result<Vec<String>> {
    let out = git
        .run(&[
            "diff",
            "--cached",
            "--name-only",
            "--no-renames",
            "-z",
            start,
        ])
        .map_err(git_err)?;
    Ok(String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect())
}

/// Lines added and deleted between two commits; a binary file counts one of each.
fn size(git: &Git, from: &str, to: &str) -> Result<(u64, u64)> {
    let out = git
        .run(&["diff", "--numstat", "--no-renames", from, to])
        .map_err(git_err)?;
    Ok(out.text().lines().fold((0, 0), |(a, d), l| {
        let mut n = l.split('\t').map(|x| x.parse::<u64>().unwrap_or(1));
        (a + n.next().unwrap_or(0), d + n.next().unwrap_or(0))
    }))
}
