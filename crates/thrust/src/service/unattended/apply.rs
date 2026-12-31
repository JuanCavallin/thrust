//! Puts a planner's reply on the board. Every part goes through the path a person's command
//! takes, with its checks, and is applied or refused on its own; what was refused goes back to
//! the planner with the reason.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use thrust_core::edit::{EditOp, parse_edit_ops_value};
use thrust_core::plan::{parse_plan_check, parse_plan_file_lenient};
use thrust_store::rusqlite::params;

use super::goals::{GoalStatus, NewGoal, bad_check};
use super::stuck::{Stuck, unfinished};
use super::upkeep::REPAIRS;
use super::{MAX_UNFINISHED, facts};
use crate::proc::{EnvPolicy, RunSpec, run_bounded_until};
use crate::service::merge::gate::tail_chars;
use crate::service::{Code, Result, Service, err, list_tasks};

/// A plan command builds at most the scaffold's stubs.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Characters of a command's output in a refusal.
const MAX_SAID: usize = 4000;

/// This binary, run on the same database as a person would run it in `root`.
pub(super) struct Cli<'a> {
    pub exe: &'a Path,
    pub db: &'a Path,
    pub root: PathBuf,
    pub stop: &'a AtomicBool,
}

impl Cli<'_> {
    pub fn call(&self, args: &[&str]) -> std::result::Result<String, String> {
        let mut argv: Vec<OsString> = vec![self.exe.into()];
        argv.extend(args.iter().map(OsString::from));
        let out = run_bounded_until(
            RunSpec {
                argv,
                cwd: self.root.clone(),
                env: EnvPolicy::StripBilling.with_overrides(
                    vec![("THRUST_BOARD_DB".into(), self.db.into())],
                    vec!["THRUST_SESSION".into(), "THRUST_HEADLESS".into()],
                ),
                stdin: None,
                timeout: COMMAND_TIMEOUT,
                output_cap: 1 << 20,
            },
            self.stop,
        );
        let what = args.iter().take(2).copied().collect::<Vec<_>>().join(" ");
        if out.timed_out {
            return Err(format!("`{what}` took too long"));
        }
        if out.exit != 0 {
            let said = tail_chars(out.output_tail.trim(), MAX_SAID);
            return Err(format!("`{what}` refused it: {said}"));
        }
        Ok(out.output_tail)
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct Reply {
    goals: Vec<GoalIn>,
    /// The whole list of what waits, or none when the reply doesn't speak of it; with a
    /// plan, that means nothing waits.
    waiting: Option<Vec<WaitIn>>,
    retry: Vec<String>,
    plan: Option<Value>,
    edits: Vec<Value>,
    stuck: Vec<StuckIn>,
    proposals: Vec<ProposalIn>,
    answers: Vec<AnswerIn>,
    findings: Vec<FindingIn>,
}

#[derive(Debug, Deserialize)]
struct GoalIn {
    quote: String,
    title: String,
    check: Vec<String>,
    #[serde(default)]
    parent: Option<String>,
}

#[derive(Debug, Deserialize)]
struct WaitIn {
    goal: String,
    #[serde(rename = "for")]
    what: String,
}

#[derive(Debug, Deserialize)]
struct StuckIn {
    task: String,
    action: String,
    #[serde(default)]
    paths: Vec<String>,
    #[serde(default)]
    keys: Vec<String>,
    reason: String,
}

impl StuckIn {
    fn how(&self) -> Option<Stuck> {
        Some(match self.action.as_str() {
            "widen" => Stuck::Widen(self.paths.clone()),
            "after" => Stuck::After(self.keys.clone()),
            "replace" => Stuck::Replace(self.keys.clone()),
            "drop" => Stuck::Drop,
            _ => return None,
        })
    }

    /// Whether it names tasks, which this same reply may add.
    fn needs_tasks(&self) -> bool {
        matches!(self.action.as_str(), "after" | "replace")
    }
}

#[derive(Debug, Deserialize)]
struct ProposalIn {
    id: String,
    accept: bool,
    reason: String,
}

#[derive(Debug, Deserialize)]
struct AnswerIn {
    id: String,
    choice: String,
    reason: String,
}

#[derive(Debug, Deserialize)]
struct FindingIn {
    id: i64,
    #[serde(default)]
    task: Option<String>,
    reason: String,
}

/// What became of a reply.
#[derive(Debug, Default)]
pub(super) struct Applied {
    /// How many parts were applied.
    pub parts: usize,
    /// The keys of the tasks it added.
    pub added: Vec<String>,
    /// What was refused, and why.
    pub refused: Vec<String>,
}

impl Applied {
    fn take<T>(&mut self, what: &str, r: Result<T>) -> bool {
        match r {
            Ok(_) => {
                self.parts += 1;
                true
            }
            Err(e) => {
                self.refused.push(format!("{what}: {}", e.message));
                false
            }
        }
    }
}

pub(super) struct Apply<'a> {
    pub svc: &'a Service<'a>,
    pub cli: &'a Cli<'a>,
    pub board: &'a str,
    /// The session the planner acts as.
    pub planner: &'a str,
    /// The stuck tasks the planner was shown: each needs an answer before new work is taken.
    pub asked: &'a [String],
    /// Where the plan is written.
    pub file: &'a Path,
    /// Whether the planner gets another turn to correct what is refused.
    pub again: bool,
}

impl Apply<'_> {
    pub fn run(&self, reply: &Reply) -> Result<Applied> {
        let mut out = Applied::default();
        self.goals(reply, &mut out)?;
        for p in &reply.proposals {
            let r = if p.accept && self.room()? == 0 {
                err(
                    Code::Conflict,
                    "the board has no room for it now: leave it undecided",
                )
            } else if p.accept {
                self.svc
                    .accept_proposal(&p.id, Some(self.planner), None)
                    .map(drop)
            } else {
                self.svc
                    .dismiss_proposal(&p.id, Some(self.planner), Some(&p.reason))
                    .map(drop)
            };
            out.take(&format!("proposal {}", p.id), r);
        }
        for a in &reply.answers {
            let r = self.svc.planner_answers(&a.id, &a.choice, &a.reason);
            out.take(&format!("decision {}", a.id), r);
        }
        self.stuck(reply, false, &mut out)?;
        self.edits(reply, &mut out);
        if let Some(plan) = reply.plan.as_ref().filter(|p| has_tasks(p)) {
            match self.tasks(plan, reply)? {
                Ok(added) => {
                    out.parts += 1;
                    out.added = added;
                }
                Err(why) => out.refused.push(format!("plan: {why}")),
            }
        }
        self.stuck(reply, true, &mut out)?;
        for f in &reply.findings {
            let r = self.svc.planner_finding(f.id, f.task.as_deref(), &f.reason);
            out.take(&format!("finding {}", f.id), r);
        }
        Ok(out)
    }

    /// How many more unfinished tasks the board may take.
    fn room(&self) -> Result<usize> {
        let tasks = self.svc.read(|c| list_tasks(c, self.board))?;
        Ok(MAX_UNFINISHED.saturating_sub(tasks.iter().filter(|t| unfinished(t)).count()))
    }

    fn goals(&self, reply: &Reply, out: &mut Applied) -> Result<()> {
        for g in &reply.goals {
            let new = [NewGoal {
                quote: g.quote.clone(),
                title: g.title.clone(),
                check: g.check.clone(),
            }];
            let r = match g.parent.as_deref().filter(|p| !p.is_empty()) {
                Some(p) => self.svc.split_goal(self.board, p, &new),
                None => self.svc.add_goals(self.board, &new),
            };
            out.take(&format!("goal \"{}\"", g.title), r);
        }
        for id in &reply.retry {
            let r = self.svc.retry_goal(self.board, id);
            out.take(&format!("retry of goal {id}"), r);
        }
        let waiting = match &reply.waiting {
            Some(w) => w.as_slice(),
            // A plan that names nothing that waits.
            None if reply.plan.is_some() => &[],
            None => return Ok(()),
        };
        // The list is the whole answer: a goal it leaves out waits for nothing any more.
        let goals = self.svc.list_goals(self.board)?;
        for g in goals.iter().filter(|g| g.status != GoalStatus::Met) {
            // A goal this reply adds has no id the planner could know: its title names it.
            let what = waiting
                .iter()
                .find(|w| w.goal == g.id || w.goal == g.title)
                .map(|w| w.what.as_str());
            if what != g.waiting_for.as_deref() {
                self.svc.goal_waits(self.board, &g.id, what)?;
            }
        }
        Ok(())
    }

    fn stuck(&self, reply: &Reply, needs_tasks: bool, out: &mut Applied) -> Result<()> {
        for s in reply
            .stuck
            .iter()
            .filter(|s| s.needs_tasks() == needs_tasks)
        {
            let what = format!("stuck task {}", s.task);
            let Some(how) = s.how() else {
                out.refused
                    .push(format!("{what}: no such action {}", s.action));
                continue;
            };
            let tasks = self.svc.read(|c| list_tasks(c, self.board))?;
            let Some(t) = tasks.iter().find(|t| t.key == s.task || t.id == s.task) else {
                out.refused.push(format!("{what}: not on this board"));
                continue;
            };
            let r = self
                .svc
                .resolve_stuck_for(&t.id, how, &s.reason, &out.added);
            out.take(&what, r);
        }
        Ok(())
    }

    fn edits(&self, reply: &Reply, out: &mut Applied) {
        for raw in &reply.edits {
            let ops = match parse_edit_ops_value(&json!([raw])) {
                Ok(ops) => ops,
                Err(e) => {
                    out.refused.push(format!("edit: {e}"));
                    continue;
                }
            };
            if ops.iter().any(|o| matches!(o, EditOp::Add { .. })) {
                out.refused.push("edit: new tasks go in `plan`".into());
                continue;
            }
            out.take("edit", self.svc.edit(self.board, &ops));
        }
    }

    /// Adds the plan's tasks; the keys of the new ones, or why none was added.
    fn tasks(
        &self,
        plan: &Value,
        reply: &Reply,
    ) -> Result<std::result::Result<Vec<String>, String>> {
        let answered = |key: &str, id: &str| {
            reply
                .stuck
                .iter()
                .any(|s| s.needs_tasks() && (s.task == key || s.task == id))
        };
        let (before, open) = self.svc.read(|c| {
            let open: Vec<String> = facts::stuck(c, self.board)?
                .into_iter()
                .filter(|s| self.asked.contains(&s.task.key) && !answered(&s.task.key, &s.task.id))
                .map(|s| s.task.key)
                .collect();
            Ok((list_tasks(c, self.board)?, open))
        })?;
        if !open.is_empty() {
            return Ok(Err(format!(
                "answer these stuck tasks in `stuck` before adding work: {}",
                open.join(", ")
            )));
        }
        let mut plan = plan.clone();
        for t in plan["tasks"].as_array_mut().into_iter().flatten() {
            // Only the runner says which tasks repair the target.
            if let Some(t) = t.as_object_mut() {
                t.remove(REPAIRS);
            }
        }
        let text = plan.to_string();
        let parsed = match parse_plan_file_lenient(&text) {
            Ok(p) => p,
            Err(e) => return Ok(Err(e.to_string())),
        };
        if let Some(t) = parsed.tasks.iter().find(|t| t.deferred()) {
            return Ok(Err(format!(
                "task {} is deferred: leave the goal in `waiting` instead",
                t.key
            )));
        }
        let new: Vec<String> = parsed
            .tasks
            .iter()
            .filter(|t| !before.iter().any(|b| b.key == t.key))
            .map(|t| t.key.clone())
            .collect();
        let room = self.room()?;
        if new.len() > room {
            return Ok(Err(format!(
                "it adds {} tasks and the board has room for {room}: plan the ones that unblock \
                 the most",
                new.len()
            )));
        }
        let check = match parse_plan_check(&text) {
            Ok(c) => c,
            Err(e) => return Ok(Err(e.to_string())),
        };
        if let Some(why) = self.set_checks(parsed.verify.as_deref(), check.as_deref())? {
            return Ok(Err(why));
        }
        if let Err(e) = std::fs::write(self.file, &text) {
            return Ok(Err(format!("the plan could not be written: {e}")));
        }
        if let Err(why) = self.commands(&plan) {
            return Ok(Err(why));
        }
        let now = self.svc.read(|c| list_tasks(c, self.board))?;
        let lost: Vec<&str> = new
            .iter()
            .filter(|k| !now.iter().any(|t| t.key == **k))
            .map(String::as_str)
            .collect();
        Ok(if lost.is_empty() {
            Ok(new)
        } else {
            Err(format!("these tasks were not added: {}", lost.join(", ")))
        })
    }

    fn commands(&self, plan: &Value) -> std::result::Result<(), String> {
        let file = self.file.to_string_lossy();
        self.cli.call(&["plan", "repair", &file, "--write"])?;
        let mut apply = vec![
            "plan",
            "apply",
            &file,
            "--board",
            self.board,
            "--keep-tasks",
            "--session",
            self.planner,
            "--json",
        ];
        // Without --yes it only checks, so that no stub lands for a plan that is refused.
        self.cli.call(&apply)?;
        if has_spec(plan) {
            let landed = self
                .cli
                .call(&[
                    "plan", "scaffold", &file, "--write", "--board", self.board, "--json",
                ])
                .and_then(|said| match serde_json::from_str::<Value>(said.trim()) {
                    Ok(v) if v["status"] == "failed" => Err(format!(
                        "the stubs of its `interfaces.spec` do not land: {}",
                        tail_chars(&v.to_string(), MAX_SAID)
                    )),
                    _ => Ok(()),
                });
            // The tasks can do without the stubs, so a second failure doesn't stop them.
            if self.again {
                landed?;
            }
        }
        apply.push("--yes");
        self.cli.call(&apply).map(drop)
    }

    /// Gives a board without a verify or a check the plan's; why the plan needs others.
    fn set_checks(
        &self,
        verify: Option<&[String]>,
        check: Option<&[String]>,
    ) -> Result<Option<String>> {
        for (name, argv) in [("verify", verify), ("check", check)] {
            if let Some(bad) = argv.and_then(bad_check) {
                return Ok(Some(format!("`{name}`: {bad}")));
            }
        }
        let has = self
            .svc
            .read(|c| crate::service::must_board(c, self.board))?
            .verify
            .is_some_and(|v| v.as_array().is_some_and(|a| !a.is_empty()));
        if !has && verify.is_none() && self.again {
            return Ok(Some(
                "the board has no `verify` yet: name the full test command".into(),
            ));
        }
        self.svc.tx(|tx| {
            for (column, argv) in [("verify_json", verify), ("check_json", check)] {
                if let Some(argv) = argv {
                    tx.execute(
                        &format!(
                            "UPDATE boards SET {column} = ?2
                             WHERE id = ?1 AND coalesce({column}, '[]') IN ('[]', 'null')"
                        ),
                        params![self.board, json!(argv).to_string()],
                    )?;
                }
            }
            Ok(())
        })?;
        Ok(None)
    }
}

fn has_tasks(plan: &Value) -> bool {
    plan["tasks"].as_array().is_some_and(|t| !t.is_empty())
}

fn has_spec(plan: &Value) -> bool {
    plan["tasks"].as_array().is_some_and(|tasks| {
        tasks.iter().any(|t| {
            t["interfaces"]["spec"]
                .as_array()
                .is_some_and(|s| !s.is_empty())
        })
    })
}
