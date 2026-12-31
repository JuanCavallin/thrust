//! What an unattended run does besides starting workers: it has held merges reviewed, the board
//! planned and the goals checked, and it decides when the run ends. One model call at a time, on
//! its own thread, so that workers and merges go on meanwhile. [`next`] makes the decision from a
//! [`Snapshot`] of the board; nothing is remembered outside the database but the run's clock.

mod pace;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use serde_json::{Value, json};
use thrust_core::executor::Executor;
use thrust_core::state::{BoardStatus, TaskStatus};
use thrust_git::{Git, worktree};
use thrust_store::{OpenMode, Store};

use super::admit::{Decision, Inputs};
use super::limits::{self, PlanLimit};
use super::{RunError, Runner, UnattendedOptions, admit, failed, pause_until, quote_untrusted};
use crate::clock::{self, Clock};
use crate::service::decision::DecisionStatus;
use crate::service::judge::Judge;
use crate::service::merge::queue::MergeItem;
use crate::service::unattended::calls::{self, Kind, Past, Spent};
use crate::service::unattended::findings::{Finding, FindingState};
use crate::service::unattended::goals::GoalStatus;
use crate::service::unattended::planner::{Desk, Why};
use crate::service::unattended::review::{HoldVerdict, review_hold, unreviewed};
use crate::service::unattended::reviewer::Look;
use crate::service::unattended::stuck::unfinished;
use crate::service::unattended::upkeep::{Need as MergeNeed, needs};
use crate::service::unattended::{MAX_UNFINISHED, facts};
use crate::service::{ProposalStatus, Service, list_tasks};

pub use pace::Pace;

/// What an unattended board's worker is told of the command gate, which has nobody to ask there.
pub const UNATTENDED_COMMANDS: &str = "Nobody is there to approve a command, so one that the gate \
     cannot check is refused: a program you compiled or found on this computer, `cargo run`, \
     `go run`, `cargo add`, `cargo install` and `git add -f`. The project's build, check, lint, \
     format and test commands work from the top of the repository, a package is added by editing \
     the manifest, and a test may start the program it tests.";

/// One planner or reviewer session.
const CALL_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Failed reviews of one held merge after which the planner decides about it.
const MAX_REVIEWS: usize = 3;
/// Applied plans for the same needs after which a run without a time limit ends.
const MAX_REPEATS: u32 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Call {
    ReviewHold,
    Plan(Vec<Why>),
    ReviewGoals(Look),
    /// Every goal is met: the board is done.
    Close,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    Do(Call),
    Wait,
    End,
}

/// How often in a row a kind of call failed, and how long ago the last time was.
#[derive(Debug, Clone, Copy, Default)]
struct Failing {
    times: usize,
    since: Duration,
}

/// Something the planner has to answer. The key names this very state of it, so a plan that left
/// it as it was is noticed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Need {
    key: String,
    why: Why,
}

#[derive(Debug, Clone, Default)]
struct Snapshot {
    /// A call is running.
    open: bool,
    /// A plan limit pauses the board until its reset.
    paused: bool,
    /// The run has a time limit, so it may wait as long as it takes.
    limited: bool,
    winding_down: bool,
    at_least_passed: bool,
    failing: [Failing; 3],
    /// Merges that wait for a reviewer.
    held: usize,
    goals: usize,
    unmet: usize,
    /// Unmet goals that wait for nothing.
    reviewable: usize,
    needs: Vec<Need>,
    /// The last plan was not asked about all of `needs`.
    fresh: bool,
    /// The last plans in a row that were asked about all of `needs`.
    repeats: u32,
    since_plan: Option<Duration>,
    since_review: Option<Duration>,
    /// There is work or a plan that no goal review has seen.
    unseen: bool,
    /// The last review looked at the whole list and nothing has finished since.
    whole: bool,
    /// Reviews in a row that looked for deeper gaps and found none.
    deeper: u32,
    ready: usize,
    active: usize,
    merging: bool,
    unfinished: usize,
    /// Another session would fit in memory.
    room: bool,
}

impl Snapshot {
    fn failing(&self, k: Kind) -> Failing {
        self.failing[k as usize]
    }

    fn gave_up(&self, k: Kind, p: &Pace) -> bool {
        !self.limited && self.failing(k).times > p.retry.len()
    }

    /// Whether a call of kind `k` may be made, as far as its failures go.
    fn can(&self, k: Kind, p: &Pace) -> bool {
        let f = self.failing(k);
        match f.times {
            0 => true,
            n => !self.gave_up(k, p) && f.since >= *p.retry.get(n - 1).unwrap_or(&p.retry_last),
        }
    }
}

/// The next step for a board in state `s`.
fn next(s: &Snapshot, p: &Pace) -> Step {
    if s.open || s.paused {
        return Step::Wait;
    }
    if s.held > 0 && s.can(Kind::Hold, p) {
        return Step::Do(Call::ReviewHold);
    }
    let idle = s.active == 0 && !s.merging && s.ready == 0;
    let settled = idle && s.held == 0;
    let past = |since: Option<Duration>, gap| since.is_none_or(|t| t >= gap);

    if s.goals > 0 && s.unmet == 0 && settled && s.unfinished == 0 {
        if s.whole && (s.at_least_passed || s.winding_down) {
            return Step::Do(Call::Close);
        }
        let (look, due) = if s.whole {
            let gap = p.doubled(p.review_gap, s.deeper);
            (Look::Deeper, past(s.since_review, gap))
        } else {
            (Look::Whole, true)
        };
        return if s.gave_up(Kind::Goals, p) {
            Step::End
        } else if due && s.can(Kind::Goals, p) {
            Step::Do(Call::ReviewGoals(look))
        } else {
            Step::Wait
        };
    }

    // What finished is reviewed first, so that the planner knows what is still missing.
    if s.unseen && s.reviewable > 0 && s.ready == 0 && !s.gave_up(Kind::Goals, p) {
        let due = !s.winding_down && s.room && past(s.since_review, p.review_gap);
        if (settled || due) && s.can(Kind::Goals, p) {
            return Step::Do(Call::ReviewGoals(Look::Finished));
        }
        if settled {
            return Step::Wait;
        }
    }
    if s.winding_down {
        return if settled { Step::End } else { Step::Wait };
    }

    if !s.needs.is_empty() && s.can(Kind::Plan, p) {
        let due = if s.fresh {
            settled || past(s.since_plan, p.plan_gap)
        } else {
            let gap = p.doubled(p.plan_gap, s.repeats.saturating_sub(1));
            (s.limited || !idle || s.repeats < MAX_REPEATS) && past(s.since_plan, gap)
        };
        if due {
            let mut whys: Vec<Why> = Vec::new();
            for n in &s.needs {
                if !whys.contains(&n.why) {
                    whys.push(n.why);
                }
            }
            return Step::Do(Call::Plan(whys));
        }
    }
    // Without a time limit nothing else would end a run that gets nowhere.
    let nowhere = if s.held > 0 {
        s.gave_up(Kind::Hold, p)
    } else {
        s.needs.is_empty() || s.gave_up(Kind::Plan, p) || (!s.fresh && s.repeats >= MAX_REPEATS)
    };
    if idle && !s.limited && nowhere {
        Step::End
    } else {
        Step::Wait
    }
}

/// How a planner or reviewer call ended: what to log, and the usage limit that refused it.
struct Ended {
    lines: Vec<String>,
    limit: Option<PlanLimit>,
}

/// The unattended side of a [`Runner`].
pub(super) struct Controller {
    started: Instant,
    limit: Option<Duration>,
    at_least: Duration,
    pace: Pace,
    judge: Judge,
    call: Option<JoinHandle<Ended>>,
    looked: Option<Instant>,
    winding: bool,
    /// When the clock was last read, and how much of the time since the start went into waiting
    /// for a usage limit with no session at work: a run's limits don't count that.
    read: Instant,
    waited: Duration,
    /// The last landing seen, and what `waited` was then.
    landed: (Option<String>, Duration),
    /// Since when changes in the target's checkout have kept merges out.
    blocked: Option<Instant>,
}

impl Controller {
    pub fn new(u: &UnattendedOptions, judge: Judge) -> Controller {
        Controller {
            started: Instant::now(),
            limit: u.limit,
            at_least: u.at_least.unwrap_or_default(),
            pace: u.pace.clone(),
            judge,
            call: None,
            looked: None,
            winding: false,
            read: Instant::now(),
            waited: Duration::ZERO,
            landed: (None, Duration::ZERO),
            blocked: None,
        }
    }

    /// The time since `landed`, the end of the last finished task, that the run could work in.
    fn quiet(&mut self, landed: Option<&str>, now: Timestamp) -> Duration {
        if self.landed.0.as_deref() != landed {
            self.landed = (landed.map(str::to_owned), self.waited);
        }
        let run = self.started.elapsed();
        let since = landed
            .and_then(clock::parse_iso)
            .map_or(run, |t| age(now, Some(t)).min(run));
        since.saturating_sub(self.waited - self.landed.1)
    }

    /// How long the run has been able to work, now that it either waits for a usage limit or not.
    fn worked(&mut self, waiting: bool) -> Duration {
        let now = Instant::now();
        if waiting {
            self.waited += now - self.read;
        }
        self.read = now;
        now - self.started - self.waited
    }

    /// The judge of a run whose sessions start `claude` with `env`.
    pub fn judge(
        claude: &std::ffi::OsStr,
        env: &[(std::ffi::OsString, std::ffi::OsString)],
    ) -> Option<Judge> {
        let mut judge = Judge::program(&claude.to_string_lossy(), CALL_TIMEOUT)?;
        judge.env.extend(env.iter().cloned());
        Some(judge)
    }

    /// The controller sessions running now.
    pub fn sessions(&self) -> usize {
        usize::from(self.call.is_some())
    }

    /// Waits for the running call until `deadline`; the caller has set the stop flag. True when
    /// none is left.
    pub fn join(&mut self, deadline: Instant) -> bool {
        let Some(h) = self.call.take() else {
            return true;
        };
        while !h.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        let done = h.is_finished();
        if done {
            let _ = h.join();
        }
        done
    }
}

/// How long ago `t` was.
fn age(now: Timestamp, t: Option<Timestamp>) -> Duration {
    t.and_then(|t| Duration::try_from(now.duration_since(t)).ok())
        .unwrap_or_default()
}

fn needs_of(p: &Past) -> Vec<&str> {
    p.input["needs"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// How often the review of the held merge `item` failed since it last worked, and when.
fn failing_review(past: &[Past], item: &str, now: Timestamp) -> Failing {
    let failed: Vec<&Past> = past
        .iter()
        .rev()
        .filter(|p| p.kind == Kind::Hold && p.input["item"] == item)
        .take_while(|p| !p.applied)
        .collect();
    Failing {
        times: failed.len(),
        since: age(now, failed.first().and_then(|p| p.ended)),
    }
}

impl Snapshot {
    /// Fills in what the calls so far say about the board as it is now.
    fn remember(&mut self, past: &[Past], done: usize, now: Timestamp) {
        for k in Kind::ALL {
            let failed: Vec<&Past> = past
                .iter()
                .rev()
                .filter(|p| p.kind == k)
                .take_while(|p| !p.applied)
                .collect();
            self.failing[k as usize] = Failing {
                times: failed.len(),
                since: age(now, failed.first().and_then(|p| p.ended)),
            };
        }
        let last = |k: Kind| past.iter().rposition(|p| p.kind == k && p.applied);
        let (plan, review) = (last(Kind::Plan), last(Kind::Goals));
        self.since_plan = plan.map(|i| age(now, past[i].ended));
        self.since_review = review.map(|i| age(now, past[i].ended));

        let seen = |p: &Past| p.input["finished"].as_u64() == Some(done as u64);
        let look = |p: &Past| p.input["look"].as_str().map(str::to_owned);
        self.unseen = match review {
            Some(i) if seen(&past[i]) => past[i].more || (plan > review && self.unfinished == 0),
            _ => done > 0 || self.unfinished == 0,
        };
        self.whole = review.is_some_and(|i| {
            seen(&past[i]) && look(&past[i]).as_deref() != Some(Look::Finished.as_str())
        });
        self.deeper = past
            .iter()
            .rev()
            .filter(|p| p.kind == Kind::Goals && p.applied)
            .take_while(|p| seen(p) && look(p).as_deref() == Some(Look::Deeper.as_str()))
            .count() as u32;

        if self.unmet > 0 && self.unfinished < MAX_UNFINISHED {
            if review > plan {
                self.need(format!("goals:{done}:{}", self.unmet), Why::Goals);
            }
            if plan.is_some_and(|i| past[i].more) {
                self.need(format!("more:{done}:{}", self.unfinished), Why::More);
            }
            if self.active == 0 && !self.merging && self.ready == 0 && self.held == 0 {
                self.need(format!("idle:{done}:{}", self.unmet), Why::Idle);
            }
        }
        let covers = |p: &Past| {
            let asked = needs_of(p);
            self.needs.iter().all(|n| asked.contains(&n.key.as_str()))
        };
        self.repeats = past
            .iter()
            .rev()
            .filter(|p| p.kind == Kind::Plan && p.applied)
            .take_while(|p| covers(p))
            .count() as u32;
        self.fresh = self.repeats == 0;
    }

    fn need(&mut self, key: String, why: Why) {
        self.needs.push(Need { key, why });
    }
}

/// Everything a call needs on its own thread.
struct Job {
    db: PathBuf,
    exe: PathBuf,
    fold_case: bool,
    board: String,
    run: String,
    judge: Judge,
    stop: Arc<AtomicBool>,
    call: Call,
    needs: Vec<String>,
    /// The tasks that were done when it was decided.
    done: usize,
    held: Option<MergeItem>,
    /// How often its review has failed already.
    failed: usize,
}

impl Job {
    fn work(self) -> Ended {
        let only = |line| Ended {
            lines: vec![line],
            limit: None,
        };
        let mut store = match Store::open(&self.db, OpenMode::ReadWrite) {
            Ok(s) => s,
            Err(e) => return only(format!("the board could not be opened: {e}")),
        };
        clock::install(&mut store);
        let svc = Service::new(&store, self.fold_case);
        match self.ask(&svc) {
            Ok(ended) => ended,
            Err(e) => only(format!("a planner or reviewer call failed: {}", e.message)),
        }
    }

    fn ask(&self, svc: &Service<'_>) -> crate::service::Result<Ended> {
        let (kind, input) = match &self.call {
            Call::ReviewHold => (
                Kind::Hold,
                json!({"item": self.held.as_ref().map(|i| i.id.as_str())}),
            ),
            Call::Plan(_) => (Kind::Plan, json!({ "needs": self.needs })),
            Call::ReviewGoals(look) => (Kind::Goals, calls::looked(look.as_str(), self.done)),
            Call::Close => {
                return Ok(Ended {
                    lines: Vec::new(),
                    limit: None,
                });
            }
        };
        let id = svc.call_started(&self.board, &self.run, kind, &input)?;
        let desk = Desk {
            svc,
            judge: &self.judge,
            exe: &self.exe,
            board: &self.board,
            stop: &self.stop,
        };
        let mut spent = Spent::default();
        let done = match &self.call {
            Call::Plan(whys) => desk.plan(id, whys),
            Call::ReviewGoals(look) => desk.review_goals(id, *look),
            Call::ReviewHold | Call::Close => match &self.held {
                Some(item) => {
                    review_hold(svc, &self.judge, item, &self.stop, &mut spent).map(|v| {
                        Ok(vec![match v {
                            HoldVerdict::Merge => "a held merge was cleared".to_owned(),
                            HoldVerdict::Fix(_) => "a held merge goes back for a fix".to_owned(),
                            HoldVerdict::Planner(_) => {
                                "a held merge goes to the planner".to_owned()
                            }
                        }])
                    })
                }
                None => Ok(Ok(Vec::new())),
            },
        };
        if kind == Kind::Hold {
            svc.call_spent(id, spent)?;
        }
        let error = match done {
            Ok(Ok(lines)) => {
                svc.call_ended(id, None)?;
                return Ok(Ended { lines, limit: None });
            }
            Ok(Err(e)) => e,
            Err(e) => e.message,
        };
        let mut lines = vec![format!(
            "the {} call failed: {}",
            kind.as_str(),
            quote_untrusted(&error)
        )];
        let limit = limits::detect(&error);
        // Stopped or refused, not failed: it is asked again.
        if limit.is_some() {
            svc.call_ended(id, Some(calls::REFUSED))?;
        } else if !self.stop.load(Ordering::SeqCst) {
            svc.call_ended(id, Some(&error))?;
            if let (Kind::Hold, Some(item)) = (kind, &self.held)
                && self.failed + 1 >= MAX_REVIEWS
            {
                lines.push(match unreviewed(svc, item, &error) {
                    Ok(()) => "a held merge that nobody could review goes to the planner".into(),
                    Err(e) => format!("the held merge stays: {}", e.message),
                });
            }
        }
        Ok(Ended { lines, limit })
    }
}

impl Runner<'_> {
    /// One look at an unattended board: collects a finished call, then starts the next one or
    /// ends the run. True when the run is over.
    pub(super) fn control(
        &mut self,
        merging: bool,
        paused: bool,
        log: &mut dyn FnMut(&str),
    ) -> Result<bool, RunError> {
        let Some(c) = self.controller.as_mut() else {
            return Ok(false);
        };
        let mut limit = None;
        if let Some(h) = c.call.take_if(|h| h.is_finished()) {
            match h.join() {
                Ok(ended) => {
                    ended.lines.iter().for_each(|l| log(l));
                    limit = ended.limit;
                }
                Err(_) => log("a planner or reviewer call panicked"),
            }
            // One that could not record its end.
            let why = if self.opts.stop.load(Ordering::SeqCst) {
                calls::INTERRUPTED
            } else {
                calls::DIED
            };
            self.svc
                .close_open_calls(&self.board_id, why)
                .map_err(failed)?;
            c.looked = None;
        }
        if let Some(l) = limit {
            let until = pause_until(&l, Clock::now());
            self.pause_executor(Executor::Claude, until, "usage_limit", log)?;
        }
        // The planner and the reviewer run on Claude too, so its limit stops them.
        let pauses = self.svc.pauses(&self.board_id).map_err(failed)?;
        let mut claude = pauses.iter().filter(|p| p.provider == Executor::Claude);
        let refused = claude.next();
        // A login that needs a person is no wait for a limit: its time counts.
        let resets = paused || refused.is_some_and(|p| p.reason != "auth");
        let paused = paused || refused.is_some();
        let c = self.controller.as_mut().expect("checked above");
        let elapsed = c.worked(resets && self.active.is_empty());
        if c.limit.is_some_and(|l| elapsed >= l) {
            log("the time is up");
            return Ok(true);
        }
        if c.looked.is_some_and(|t| t.elapsed() < c.pace.look) {
            return Ok(false);
        }
        c.looked = Some(Instant::now());
        let wind_down = c
            .limit
            .is_some_and(|l| elapsed >= l - c.pace.wind_down.min(l / 4));
        if wind_down && !c.winding {
            c.winding = true;
            log("no new task starts any more");
        }
        let (open, winding, pace) = (c.call.is_some(), c.winding, c.pace.clone());
        if let Some(why) = self.kept_out(merging, pace.blocked)? {
            log(&why);
            self.report.aborted = Some(why);
            return Ok(true);
        }
        let idle = self.active.is_empty() && !merging && !open;

        let status = self.board()?.status;
        let aborted = self.stop_claiming && !winding;
        self.stop_claiming |= winding;
        if aborted || (status != BoardStatus::Running && !paused) {
            return Ok(idle);
        }
        if open {
            return Ok(false);
        }
        if idle {
            self.retry_blocked(log);
            if self.upkeep(log) {
                return Ok(false);
            }
        }
        let (snapshot, held, done) = self.snapshot(merging, paused, log)?;
        match next(&snapshot, &pace) {
            Step::Wait => Ok(false),
            // A last checkup of the target can find work.
            Step::End | Step::Do(Call::Close) if self.checkup(true, log) => Ok(false),
            Step::End => {
                if !snapshot.limited {
                    self.report.aborted =
                        Some("nothing more could be done and goals are open".into());
                }
                log("nothing more can be done");
                Ok(true)
            }
            Step::Do(Call::Close) => {
                match self.svc.complete_board(&self.board_id) {
                    Ok(_) => log("every goal is met: the board is done"),
                    Err(e) => {
                        log(&format!("the board could not be closed: {}", e.message));
                        self.report.aborted = Some("the board could not be closed".into());
                    }
                }
                Ok(true)
            }
            Step::Do(call) => {
                if self.disk_low("planner or reviewer", log) {
                    return Ok(false);
                }
                log(match &call {
                    Call::ReviewHold => "reviewing a held merge",
                    Call::Plan(_) => "planning",
                    Call::ReviewGoals(_) | Call::Close => "reviewing the goals",
                });
                self.start_call(call, &snapshot, held, done);
                Ok(false)
            }
        }
    }

    /// Why nothing can land any more: merges wait, and for at least `most` the checkout that has
    /// the target branch has had changes in it, which are not this run's to touch.
    fn kept_out(&mut self, merging: bool, most: Duration) -> Result<Option<String>, RunError> {
        let dirty = if merging { self.target_dirty()? } else { None };
        let c = self.controller.as_mut().expect("an unattended run has one");
        let Some(at) = dirty else {
            c.blocked = None;
            return Ok(None);
        };
        let since = *c.blocked.get_or_insert_with(Instant::now);
        Ok((since.elapsed() >= most).then(|| {
            format!(
                "uncommitted changes in {} keep every merge out",
                at.display()
            )
        }))
    }

    /// The checkout of the target branch, when it has changes in it.
    fn target_dirty(&self) -> Result<Option<PathBuf>, RunError> {
        let board = self.board()?;
        let Some(target) = board.target_ref.as_deref() else {
            return Ok(None);
        };
        let git = Git::new(&board.repo_root);
        // Git is busy or a file is in use: the next look tells.
        let at = worktree::checked_out_at(&git, target).ok().flatten();
        Ok(at.filter(|w| worktree::is_dirty(w).unwrap_or(false)))
    }

    fn start_call(&mut self, call: Call, s: &Snapshot, held: Option<MergeItem>, done: usize) {
        let Some(c) = self.controller.as_mut() else {
            return;
        };
        let job = Job {
            db: self.opts.session.db.clone(),
            exe: self.opts.session.thrust.clone(),
            fold_case: self.fold_case,
            board: self.board_id.clone(),
            run: self.run_id.clone(),
            judge: c.judge.clone(),
            stop: self.opts.stop.clone(),
            call,
            needs: s.needs.iter().map(|n| n.key.clone()).collect(),
            done,
            failed: s.failing[Kind::Hold as usize].times,
            held,
        };
        c.call = Some(std::thread::spawn(move || job.work()));
    }

    /// The board as [`next`] sees it, the oldest merge that waits for a reviewer, and how many
    /// tasks are done.
    fn snapshot(
        &mut self,
        merging: bool,
        paused: bool,
        log: &mut dyn FnMut(&str),
    ) -> Result<(Snapshot, Option<MergeItem>, usize), RunError> {
        let ready = if self.stop_claiming {
            0
        } else {
            self.ready_tasks(false)?.len()
        };
        let room = self.has_room(log);
        let board = self.board_id.clone();
        let (tasks, past, stuck, held) = self
            .svc
            .read(|c| {
                Ok((
                    list_tasks(c, &board)?,
                    calls::ended(c, &board)?,
                    facts::stuck(c, &board)?,
                    needs(c, &board)?,
                ))
            })
            .map_err(failed)?;
        let goals = self.svc.list_goals(&board).map_err(failed)?;
        let proposals = self
            .svc
            .proposals(&board, Some(ProposalStatus::Proposed))
            .map_err(failed)?;
        let decisions = self
            .svc
            .decisions(&board, Some(DecisionStatus::Open))
            .map_err(failed)?;
        let mut findings = self.svc.findings(&board).map_err(failed)?;
        findings.retain(Finding::undecided);
        let now = Clock::now();
        let done = tasks.iter().filter(|t| t.status == TaskStatus::Done);
        let landed = done.clone().map(|t| t.updated_at.as_str()).max();
        let c = self.controller.as_mut().expect("an unattended run has one");
        let quiet = c.quiet(landed, now);

        let unmet = || goals.iter().filter(|g| g.status != GoalStatus::Met);
        let held: Vec<MergeItem> = held
            .into_iter()
            .filter(|(_, n)| *n == MergeNeed::Review)
            .map(|(it, _)| it)
            .collect();
        // One whose review fails lets the others go first; `min_by_key` keeps the oldest.
        let count = held.len();
        let first = held
            .into_iter()
            .map(|it| (failing_review(&past, &it.id, now), it))
            .min_by_key(|(f, _)| f.times);
        let mut s = Snapshot {
            paused,
            limited: c.limit.is_some(),
            winding_down: c.winding,
            at_least_passed: c.started.elapsed() - c.waited >= c.at_least,
            held: count,
            goals: goals.len(),
            unmet: unmet().count(),
            reviewable: unmet().filter(|g| g.waiting_for.is_none()).count(),
            ready,
            active: self.active.len(),
            merging,
            // A finding that nobody has decided is work left too.
            unfinished: tasks.iter().filter(|t| unfinished(t)).count() + findings.len(),
            room,
            ..Snapshot::default()
        };
        if goals.is_empty() {
            s.need("request".into(), Why::Request);
        }
        for t in &stuck {
            s.need(
                format!("stuck:{}:{}", t.task.id, t.task.updated_at),
                Why::Stuck,
            );
        }
        for p in &proposals {
            s.need(format!("proposal:{}", p.id), Why::Proposal);
        }
        for d in &decisions {
            s.need(format!("decision:{}", d.id), Why::Decision);
        }
        for f in findings.iter().filter(|f| f.state == FindingState::Planner) {
            s.need(format!("finding:{}", f.id), Why::Finding);
        }
        let times = quiet.as_secs_f64() / c.pace.no_merge.as_secs_f64().max(0.001);
        if s.active > 0 && times >= 1.0 {
            s.need(
                format!("no-merge:{}:{}", landed.unwrap_or(""), times as u64),
                Why::NoMerge,
            );
        }
        let done = done.count();
        s.remember(&past, done, now);
        let first = first.map(|(failing, it)| {
            s.failing[Kind::Hold as usize] = failing;
            it
        });
        Ok((s, first, done))
    }

    /// Whether admission would start one more session now.
    fn has_room(&mut self, log: &mut dyn FnMut(&str)) -> bool {
        let load = self.machine_load().unwrap_or_default();
        let inputs = Inputs {
            mem: self.memory(),
            reserve: self.opts.reserve,
            per_session: self.session_charge(log),
            cpus: self.opts.machine.cpus,
            ready: 1,
            active: self.active.len(),
            others: load.others,
            warming: load.warming,
        };
        let workers = self.workers(log);
        matches!(admit::decide(workers, &inputs), Decision::Claim(n) if n > 0)
    }
}

#[cfg(test)]
mod tests;
