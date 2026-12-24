//! `thrust plan apply <plan> [--yes] [--parent <taskId> | --board <id>]`: picks where a plan
//! goes (spec 7) and prints the choice, the reason and the exact commands; `--yes` runs them.
//!
//! The target, in order:
//! - `child`: `--parent` names a task, or the session holds the task the plan is for (a
//!   worker's only running task, or a held task whose scope contains every scope of the plan).
//!   A deferred task held by the session goes through `plan subplan`; otherwise `board create
//!   --parent`, then `task block <parent> --until board:<child>` (a child board does not block
//!   its parent by itself).
//! - `add` or `replan` on an open board: `--board`, else the open board whose tasks the related
//!   matcher (titles, acceptance and scopes) ties to the plan most. Plan keys that name pending
//!   tasks there make it a replan (`board replan`, previewed with its dry run); otherwise the
//!   new tasks are added (`board edit` with an add op). New tasks get dependency edges on the
//!   board's tasks whose scopes overlap theirs and on related unfinished tasks, so they never
//!   write next to running work.
//!
//!   A board whose tasks are all done or cancelled is skipped, and so is a worktree-mode board
//!   whose target branch does not contain this checkout's HEAD (its tasks would branch from code
//!   the plan was not written against). Skipped boards are printed with the reason; `--board`
//!   naming such a board is a conflict, never a silent switch. Shared boards have no target
//!   branch, so only the first check applies to them.
//! - `new`: `board create`.
//!
//! A `single` route turns the plan into one task (unless it revises pending tasks). Files the
//! commands need (the one-task plan, the add op, the replan) are written next to the plan as
//! `<stem>.single.json` or `<stem>.apply.json`, with or without `--yes`, so the printed commands
//! run as they are. `--yes` runs each command through the same command table (and role gate)
//! as typing it, and stops at the first failure, naming what already ran.
//!
//! Preflight runs on every apply (the lints, the repo's lint policy, the session cap and the
//! context findings): the preview prints its verdict and findings; `--yes` refuses a `Block`
//! unless `--override <CODE,...>` names every blocking code, records that override as a
//! `board.override` event, and records the route's forecast as a `plan.forecast` event on the
//! board the plan went to. `board start` runs the same preflight over the board's tasks.
//!
//! Plan keys and titles are the caller's text and board titles another session's: the text form
//! prints them only inside the untrusted block. Ids, counts and commands stay outside.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use thrust_core::plan::PlannedTask;
use thrust_core::planlint::scaffold_mode;
use thrust_core::related::{RelatedHit, RelatedQuery, Strength};
use thrust_core::scope::{Scope, overlaps};
use thrust_core::sim::Route;
use thrust_core::state::TaskStatus;
use thrust_core::subplan::{SubplanCode, check_subplan};
use thrust_core::treecaps::TreeLimits;
use thrust_git::worktree;

use super::prompt::quote;
use super::scaffold::scaffold_text;
use crate::cli::*;
use crate::service::Role;
use crate::service::calibrate::{RouteOpts, merge_batch, route_out};
use crate::service::merge::main_worktree;
use crate::service::preflight::{
    PreflightInputs, PreflightOut, forecast_data, fuse_candidates, parse_overrides,
};
use crate::service::scaffold::{self, LandCx, ScaffoldOut};

/// The most tasks a plan file (and so a replan file) holds.
const MAX_PLAN_TASKS: usize = 32;
/// One task's limits (the plan schema's).
const MAX_CRITERIA: usize = 12;
const MAX_SCOPE: usize = 50;
const MAX_TITLE: usize = 200;
const MAX_ACCEPTANCE: usize = 2000;
const MAX_CRITERION_ID: usize = 40;
/// The parent's block reason while its child board runs.
const BLOCK_REASON: &str = "waiting for its child board";
/// Stands for the child board's id in a printed command until `--yes` knows it.
const CHILD_ID: &str = "<child board id>";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Target {
    Add,
    Replan,
    Child,
    New,
}

/// Where the plan goes, before the commands are built.
enum Pick {
    Child { parent: Box<Task>, why: String },
    Board { view: Box<BoardView>, why: String },
    New { why: String },
}

/// An open board plan apply passed over, and why.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Skipped {
    board_id: String,
    title: String,
    reason: String,
}

/// `plan apply --json`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ApplyOut {
    target: Target,
    reason: String,
    /// `single`, `board` or `skeleton`, from `plan route`.
    route: &'static str,
    /// The single route turned the plan into one task.
    one_task: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    board_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_task_id: Option<String>,
    /// The file the commands read.
    file: String,
    /// That file was written by this command.
    written: bool,
    /// Keys of the tasks added or created.
    tasks: Vec<String>,
    /// Keys of pending tasks the replan revises.
    replanned: Vec<String>,
    /// New task key -> board task keys it now waits for.
    edges: BTreeMap<String, Vec<String>>,
    /// The replan's dry run, one line per op.
    diff: Vec<String>,
    /// Open boards that could not take the plan.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    skipped: Vec<Skipped>,
    warnings: Vec<String>,
    commands: Vec<String>,
    argv: Vec<Vec<String>>,
    applied: bool,
    /// Each command's `--json` output, with `--yes`.
    results: Vec<Value>,
    /// The scaffold landed (or not) on a new worktree board, with `--yes` and the scaffold on.
    #[serde(skip_serializing_if = "Option::is_none")]
    scaffold: Option<ScaffoldOut>,
    preflight: PreflightOut,
    /// The `plan.forecast` event recorded with `--yes` (minutes).
    #[serde(skip_serializing_if = "Option::is_none")]
    forecast: Option<Value>,
}

impl Cx {
    pub(in crate::cli) fn plan_apply(&self, e: &Emit) -> Out {
        let file = resolve(&self.cwd, self.a.need(2, "plan file")?);
        let plan = load_plan(&file)?;
        let title = plan_title(&file);
        let repo = self.need_repo()?.clone();
        let fold = self.fold_case();
        let session = self.a.nonempty("session").map(str::to_owned);
        if self.a.nonempty("parent").is_some() && self.a.nonempty("board").is_some() {
            return Err(usage(
                "--parent and --board name different targets; pass one",
            ));
        }
        // The route needs a valid plan and refuses an invalid one with its problems.
        let (facts, priors) = self.plan_context(true)?;
        let tuning = self.plan_route_tuning(&plan)?;
        let svc = self.svc()?;
        // Picked first for the target's merge approval; its error waits until after the route's.
        let picked = self.pick_target(&svc, &repo, &plan, session.as_deref(), fold);
        let auto = match &picked {
            Ok((Pick::Board { view, .. }, _)) => view.board.merge_approval == "auto",
            Ok((Pick::Child { parent, .. }, _)) => svc
                .get_board(&parent.board_id)?
                .is_none_or(|b| b.merge_approval == "auto"),
            Ok((Pick::New { .. }, _)) => self.a.value("approval") != Some("manual"),
            Err(_) => true,
        };
        let opts = RouteOpts {
            // A manual-approval board merges one task per check.
            merge_batch: if auto {
                merge_batch(Some(&repo.toplevel))
            } else {
                1
            },
            ..RouteOpts::default()
        };
        let mut routed = route_out(&plan, &facts, &priors, opts, &tuning, fold)?;
        let preserve = self.a.has("keep-tasks")
            && matches!(routed.report.route, Route::Single)
            && plan.tasks.len() > 1;
        if preserve {
            routed.report.route = Route::Board { workers: 1 };
        }
        let route = match routed.report.route {
            Route::Single => "single",
            Route::Board { .. } => "board",
            Route::Skeleton { .. } => "skeleton",
        };
        let single = route == "single" && plan.tasks.len() > 1;

        let fuse = fuse_candidates(&routed.suggestions);
        let preflight = svc.plan_preflight(
            &plan,
            PreflightInputs {
                facts: &facts,
                priors: &priors,
                root: Some(&repo.toplevel),
                repo_key: Some(&repo.key),
                fuse: &fuse,
                overrides: parse_overrides(&self.a.values("override")),
            },
        )?;
        let (pick, skipped) = picked?;
        let board_flags: Vec<(&str, &str)> = ["mode", "target", "approval"]
            .into_iter()
            .filter_map(|f| self.a.value(f).map(|v| (f, v)))
            .collect();
        if !board_flags.is_empty() && !matches!(pick, Pick::New { .. }) {
            return Err(usage(
                "--mode, --target and --approval only apply to a new board; this plan goes to \
                 an existing board or a child board",
            ));
        }
        let sess: Vec<String> = session
            .iter()
            .flat_map(|s| ["--session".to_owned(), s.clone()])
            .collect();
        let with_session = |mut v: Vec<String>| {
            v.extend(sess.iter().cloned());
            v
        };

        let mut out = ApplyOut {
            target: Target::New,
            reason: String::new(),
            route,
            one_task: false,
            board_id: None,
            parent_task_id: None,
            file: file.display().to_string(),
            written: false,
            tasks: Vec::new(),
            replanned: Vec::new(),
            edges: BTreeMap::new(),
            diff: Vec::new(),
            skipped,
            warnings: Vec::new(),
            commands: Vec::new(),
            argv: Vec::new(),
            applied: false,
            results: Vec::new(),
            scaffold: None,
            preflight,
            forecast: None,
        };
        if preserve {
            out.warnings.push(
                "The route favors one session. Keeping the task graph for board execution.".into(),
            );
        }
        // The plan a new board is made from, for the scaffold.
        let mut created: Option<PlanFile> = None;

        match pick {
            Pick::New { why } => {
                out.reason = why;
                let p = if single {
                    out.one_task = true;
                    let p = collapse(&plan, &[], title.as_deref())?;
                    out.file =
                        write_json(&derived(&file, "single"), &titled(&p, title.as_deref()))?;
                    out.written = true;
                    p
                } else {
                    plan.clone()
                };
                out.tasks = p.tasks.iter().map(|t| t.key.clone()).collect();
                created = Some(p);
                let mut argv = vec!["board".into(), "create".into(), out.file.clone()];
                for (f, v) in board_flags {
                    argv.extend([format!("--{f}"), v.to_owned()]);
                }
                out.argv.push(with_session(argv));
            }
            Pick::Child { parent, why } => {
                let Some(sid) = session.as_deref() else {
                    return Err(usage(
                        "--session <id> is required: a child board is made by the session \
                         holding its parent task or by the parent board's planner",
                    ));
                };
                out.target = Target::Child;
                out.reason = why;
                out.parent_task_id = Some(parent.id.clone());
                out.board_id = Some(parent.board_id.clone());
                let p = if single {
                    out.one_task = true;
                    out.warnings.push(format!(
                        "the route is one session: the work may fit inside task {} itself \
                         instead of a child board",
                        parent.id
                    ));
                    let p = collapse(&plan, &[], title.as_deref())?;
                    out.file =
                        write_json(&derived(&file, "single"), &titled(&p, title.as_deref()))?;
                    out.written = true;
                    p
                } else {
                    plan.clone()
                };
                out.tasks = p.tasks.iter().map(|t| t.key.clone()).collect();
                let holder = parent.status == TaskStatus::Running
                    && parent.claimed_by.as_deref() == Some(sid);
                if holder && parent.plan_or_fallback().deferred() {
                    out.reason
                        .push_str("; the task is deferred, so its sub-plan goes through the gate");
                    out.argv.push(with_session(vec![
                        "plan".into(),
                        "subplan".into(),
                        parent.id.clone(),
                        out.file.clone(),
                    ]));
                } else {
                    out.argv.push(with_session(vec![
                        "board".into(),
                        "create".into(),
                        out.file.clone(),
                        "--parent".into(),
                        parent.id.clone(),
                    ]));
                    out.argv.push(with_session(vec![
                        "task".into(),
                        "block".into(),
                        parent.id.clone(),
                        BLOCK_REASON.into(),
                        "--until".into(),
                        format!("board:{CHILD_ID}"),
                    ]));
                }
            }
            Pick::Board { view, why } => {
                out.reason = why;
                out.board_id = Some(view.board.id.clone());
                let revises = plan.tasks.iter().any(|p| {
                    view.tasks
                        .iter()
                        .any(|t| t.key == p.key && editable(t.status))
                });
                let mut p = if single && !revises {
                    out.one_task = true;
                    let taken: Vec<String> = view.tasks.iter().map(|t| t.key.clone()).collect();
                    collapse(&plan, &taken, title.as_deref())?
                } else {
                    if single {
                        out.warnings.push(
                            "the route is one session, but the plan revises pending tasks, so \
                             its tasks are kept"
                                .to_owned(),
                        );
                    }
                    plan.clone()
                };
                // The added tasks go to the board without the plan file around them.
                p.tasks = p.tasks_with_rules();
                let hits = related_hits(&svc, &view, &p.tasks)?;
                let change = board_change(&view, &p, &hits, fold)?;
                for t in &change.added {
                    for h in hits.get(&t.key).into_iter().flatten() {
                        if h.strength == Strength::Strong && h.status == TaskStatus::Done {
                            out.warnings.push(format!(
                                "plan task {} strongly matches done task {}: check it is not \
                                 already done",
                                t.key, h.task_id
                            ));
                        }
                    }
                }
                out.tasks = change.added.iter().map(|t| t.key.clone()).collect();
                out.replanned = change.matched.clone();
                out.edges = change.edges.clone();
                let board = ["--board".to_owned(), view.board.id.clone()];
                if change.matched.is_empty() {
                    out.target = Target::Add;
                    let ops = json!([{ "op": "add", "tasks": change.added }]);
                    out.file = write_json(&derived(&file, "apply"), &ops)?;
                    out.written = true;
                    let mut argv = vec!["board".into(), "edit".into(), out.file.clone()];
                    argv.extend(board.iter().cloned());
                    out.argv.push(with_session(argv));
                } else {
                    out.target = Target::Replan;
                    if change.revised.len() > MAX_PLAN_TASKS {
                        return Err(board_err(
                            Code::Invalid,
                            format!(
                                "board {} would hold {} tasks with this plan; a replan holds at \
                                 most {MAX_PLAN_TASKS}: apply the new work to a new board \
                                 (--board) or drop tasks",
                                view.board.id,
                                change.revised.len()
                            ),
                        ));
                    }
                    let dry = svc.replan(&view.board.id, &change.revised, true)?;
                    let key_of = |id: &str| {
                        view.tasks
                            .iter()
                            .find(|t| t.id == id)
                            .map_or_else(|| id.to_owned(), |t| t.key.clone())
                    };
                    out.diff = describe_ops(&dry.diff.ops, &key_of);
                    let revised = PlanFile {
                        request: p.request.clone(),
                        verify: None,
                        workspace: None,
                        tasks: change.revised.clone(),
                        // On the plan's own tasks already: here they would reach the
                        // board's other tasks too.
                        requirements: None,
                        constraints: None,
                        decisions: p.decisions.clone(),
                    };
                    out.file = write_json(&derived(&file, "apply"), &revised)?;
                    out.written = true;
                    let mut argv = vec!["board".into(), "replan".into(), out.file.clone()];
                    argv.extend(board.iter().cloned());
                    let argv = with_session(argv);
                    if change.two_pass {
                        // A revised task cannot name a task the same replan adds: the second
                        // pass sets those dependencies.
                        out.warnings.push(
                            "a revised task depends on a task this replan adds: the replan runs \
                             twice, the second time to set that dependency"
                                .to_owned(),
                        );
                        out.argv.push(argv.clone());
                    }
                    out.argv.push(argv);
                }
            }
        }
        for key in ["provider", "executor"] {
            if let Some(value) = self.a.value(key) {
                for argv in &mut out.argv {
                    argv.extend([format!("--{key}"), value.to_owned()]);
                }
            }
        }
        out.commands = out.argv.iter().map(|a| command_line(a)).collect();

        if self.a.has("yes") {
            out.preflight.check("plan apply --yes")?;
            let mut child: Option<String> = None;
            for argv in out.argv.clone() {
                let argv: Vec<String> = match &child {
                    Some(id) => argv.iter().map(|a| a.replace(CHILD_ID, id)).collect(),
                    None => argv,
                };
                let value = run_step(&self.cwd, &argv).map_err(|err| {
                    let ran: Vec<&str> = out
                        .commands
                        .iter()
                        .take(out.results.len())
                        .map(String::as_str)
                        .collect();
                    stopped(err, &argv, &ran)
                })?;
                if out.target == Target::Child && argv[..2] == ["board", "create"] {
                    child = value
                        .get("board")
                        .and_then(|b| b.get("id"))
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
                out.results.push(value);
            }
            if let Some(id) = &child {
                out.commands = out
                    .argv
                    .iter()
                    .map(|a| command_line(a).replace(CHILD_ID, id))
                    .collect();
            }
            out.applied = true;
            let board = match out.target {
                Target::New => out
                    .results
                    .first()
                    .and_then(|v| v.get("board"))
                    .and_then(|b| b.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                Target::Child => child.clone(),
                Target::Add | Target::Replan => out.board_id.clone(),
            };
            if let Some(id) = &board {
                if out.preflight.overridden() {
                    svc.record_override(id, &out.preflight, "plan.apply", session.as_deref())?;
                }
                let data = forecast_data(&routed.report);
                svc.record_forecast(id, data.clone())?;
                out.forecast = Some(data);
            }
            if out.target == Target::New
                && let Some(p) = &created
            {
                out.scaffold = self.scaffold_new_board(&svc, &repo, &out.results, p)?;
            }
        }
        e.ok(&out, || apply_text(&out))
    }

    /// Lands the scaffold of `plan` on the new board of `results` (its `board create` output)
    /// before the board starts: only for a worktree-mode board with a target, a plan with
    /// `interfaces.spec` entries, and the scaffold on in the settings. A failure is in the
    /// outcome, never an error: the board then runs without a scaffold.
    fn scaffold_new_board(
        &self,
        svc: &Service<'_>,
        repo: &RepoId,
        results: &[Value],
        plan: &PlanFile,
    ) -> Result<Option<ScaffoldOut>, CliError> {
        if !scaffold_mode(plan) {
            return Ok(None);
        }
        let Some(id) = results
            .first()
            .and_then(|v| v.get("board"))
            .and_then(|b| b.get("id"))
            .and_then(Value::as_str)
        else {
            return Ok(None);
        };
        let Some(board) = svc.get_board(id)? else {
            return Ok(None);
        };
        let git = Git::new(&repo.toplevel);
        let (BoardMode::Worktree, Some(target)) = (board.mode, board.target_ref.as_deref()) else {
            return Ok(None);
        };
        if !scaffold::enabled(&main_worktree(&git)?) {
            return Ok(None);
        }
        let cx = LandCx {
            git: &git,
            board_id: Some(id),
            target,
            check: svc.board_check(id)?,
            timeout: scaffold::DEFAULT_TIMEOUT,
        };
        Ok(Some(svc.land_scaffold(&cx, plan)?))
    }

    /// `--parent`, then `--board`, then the session's own task, then the best related open
    /// board that can take the plan, else a new board. Also returns the open boards skipped.
    fn pick_target(
        &self,
        svc: &Service<'_>,
        repo: &RepoId,
        plan: &PlanFile,
        session: Option<&str>,
        fold: bool,
    ) -> Result<(Pick, Vec<Skipped>), CliError> {
        let git = Git::new(&repo.toplevel);
        if let Some(p) = self.a.nonempty("parent") {
            let parent = svc
                .get_task(p)?
                .ok_or_else(|| board_err(Code::NotFound, format!("task {p} not found")))?;
            let pick = Pick::Child {
                why: format!(
                    "--parent names task {}: the plan becomes its child board",
                    parent.id
                ),
                parent: Box::new(parent),
            };
            return Ok((pick, Vec::new()));
        }
        if let Some(b) = self.a.nonempty("board") {
            let id = svc.resolve_board("", Some(b))?.id;
            let view = svc.show(&id)?;
            // Named on purpose, so a board that cannot take the plan is refused, never swapped
            // for another.
            if let Some(why) = unfit(&view, &git) {
                return Err(board_err(
                    Code::Conflict,
                    format!(
                        "board {id} cannot take this plan: {why}; name another board, or leave \
                         out --board to pick one"
                    ),
                ));
            }
            let pick = Pick::Board {
                why: format!("--board names board {id}"),
                view: Box::new(view),
            };
            return Ok((pick, Vec::new()));
        }
        if let Some(sid) = session {
            let role = svc.role_of(sid, Some(&repo.key))?;
            let mut held = Vec::new();
            for id in &role.own_tasks {
                held.extend(svc.get_task(id)?);
            }
            if let Some(t) = own_task(role.role, &held, plan, fold)? {
                let why = match role.role {
                    Role::Worker => format!(
                        "this session is a worker holding task {}: a worker's plan for its own \
                         task becomes a child board",
                        t.id
                    ),
                    Role::Planner => format!(
                        "the plan lies inside the scope of task {}, which this session holds: \
                         it becomes that task's child board",
                        t.id
                    ),
                };
                let pick = Pick::Child {
                    parent: Box::new(t.clone()),
                    why,
                };
                return Ok((pick, Vec::new()));
            }
        }
        let views = svc.open_boards(&repo.key)?;
        let open = views.len();
        let mut skipped = Vec::new();
        let mut best: Option<(f64, usize, usize)> = None;
        for (i, v) in views.iter().enumerate() {
            if v.board.managed_on().is_some() {
                continue;
            }
            if let Some(reason) = unfit(v, &git) {
                skipped.push(Skipped {
                    board_id: v.board.id.clone(),
                    title: v.board.title.clone(),
                    reason,
                });
                continue;
            }
            let hits = related_hits(svc, v, &plan.tasks)?;
            let mut score = 0.0;
            let mut related = 0;
            for t in &plan.tasks {
                if let Some(top) = hits.get(&t.key).and_then(|h| h.first()) {
                    score += top.score;
                    related += 1;
                }
            }
            if related > 0 && best.is_none_or(|(s, _, _)| score > s) {
                best = Some((score, related, i));
            }
        }
        let pick = match best {
            Some((score, related, i)) => {
                let view = views.into_iter().nth(i).expect("index from the same list");
                Pick::Board {
                    why: format!(
                        "{related} of {} plan tasks relate to work on open board {} (score \
                         {score:.2}); an existing board comes before a new one",
                        plan.tasks.len(),
                        view.board.id
                    ),
                    view: Box::new(view),
                }
            }
            None => Pick::New {
                why: if open == 0 {
                    "no open board in this repository".to_owned()
                } else if skipped.is_empty() {
                    format!("none of the {open} open boards holds related work")
                } else {
                    format!(
                        "none of the {open} open boards holds related work it can take ({} \
                         skipped)",
                        skipped.len()
                    )
                },
            },
        };
        Ok((pick, skipped))
    }
}

fn editable(s: TaskStatus) -> bool {
    matches!(s, TaskStatus::Pending | TaskStatus::Ready)
}

/// Why a board cannot take more work from this checkout, or `None` when it can: it is not
/// open, every task is done or cancelled, or (worktree mode) its target branch does not contain
/// the checkout's HEAD. The reason names the target branch, so it is printed as untrusted text.
fn unfit(view: &BoardView, git: &Git) -> Option<String> {
    if !view.board.status.is_open() {
        return Some(format!("the board is {}", view.board.status.as_str()));
    }
    if !view.tasks.is_empty()
        && view
            .tasks
            .iter()
            .all(|t| matches!(t.status, TaskStatus::Done | TaskStatus::Cancelled))
    {
        return Some("every task is done or cancelled".to_owned());
    }
    if view.board.mode != BoardMode::Worktree {
        return None;
    }
    let Some(target) = view.board.target_ref.as_deref() else {
        return Some("the worktree-mode board has no target branch".to_owned());
    };
    match worktree::is_ancestor(git, "HEAD", target) {
        Ok(true) => None,
        Ok(false) => Some(format!(
            "its target branch {target} does not contain this checkout's HEAD"
        )),
        Err(e) => Some(format!(
            "cannot tell whether its target branch {target} contains this checkout's HEAD: {e}"
        )),
    }
}

/// The held task a plan is for: a worker's only running task, else the one held task whose
/// scope contains every scope of the plan. `None` for a planner whose held tasks do not contain
/// the plan; a usage error when the choice is ambiguous.
fn own_task<'t>(
    role: Role,
    held: &'t [Task],
    plan: &PlanFile,
    fold: bool,
) -> Result<Option<&'t Task>, CliError> {
    if role == Role::Worker && held.len() == 1 {
        return Ok(held.first());
    }
    let fits: Vec<&Task> = held.iter().filter(|t| contains(t, plan, fold)).collect();
    match fits.as_slice() {
        [] if role == Role::Worker => Err(usage(
            "this worker session holds several tasks and the plan lies inside none of them: \
             pass --parent <taskId>",
        )),
        [] => Ok(None),
        [one] => Ok(Some(*one)),
        many => {
            let ids: Vec<&str> = many.iter().map(|t| t.id.as_str()).collect();
            Err(usage(format!(
                "the plan lies inside several held tasks ({}): pass --parent <taskId>",
                ids.join(", ")
            )))
        }
    }
}

/// Every scope of the plan lies inside the task's scope (the sub-plan gate's containment).
fn contains(t: &Task, plan: &PlanFile, fold: bool) -> bool {
    !check_subplan(
        &t.plan_or_fallback(),
        &plan.tasks,
        1,
        &TreeLimits::default(),
        fold,
    )
    .iter()
    .any(|i| i.code == SubplanCode::ScopeEscapes)
}

/// Related hits on one board per plan task key (title and acceptance as text, scope as paths).
fn related_hits(
    svc: &Service<'_>,
    view: &BoardView,
    tasks: &[PlannedTask],
) -> Result<BTreeMap<String, Vec<RelatedHit>>, CliError> {
    let mut out = BTreeMap::new();
    for t in tasks {
        let hits = svc.related(
            &view.board.id,
            &RelatedQuery {
                text: Some(format!("{}\n{}", t.title, t.acceptance)),
                paths: t.write_scope.clone(),
                ..Default::default()
            },
        )?;
        if !hits.is_empty() {
            out.insert(t.key.clone(), hits);
        }
    }
    Ok(out)
}

/// What the plan does to a board.
#[derive(Debug, Default, PartialEq)]
struct BoardChange {
    /// Plan keys that revise pending or ready tasks.
    matched: Vec<String>,
    /// New tasks, with their dependency edges.
    added: Vec<PlannedTask>,
    /// New task key -> board keys added as dependencies.
    edges: BTreeMap<String, Vec<String>>,
    /// The whole board after the change, as a plan (the replan file).
    revised: Vec<PlannedTask>,
    /// A revised task depends on an added one (a second replan pass sets it).
    two_pass: bool,
}

/// Matches plan keys to the board, adds edges and checks the board as it would be. A plan key
/// naming started work is a conflict: started work is never replanned.
fn board_change(
    view: &BoardView,
    plan: &PlanFile,
    hits: &BTreeMap<String, Vec<RelatedHit>>,
    fold: bool,
) -> Result<BoardChange, CliError> {
    let key_of = |id: &str| {
        view.tasks
            .iter()
            .find(|t| t.id == id)
            .map_or_else(|| id.to_owned(), |t| t.key.clone())
    };
    let plan_keys: BTreeSet<&str> = plan.tasks.iter().map(|t| t.key.as_str()).collect();
    let mut change = BoardChange::default();
    let mut current: Vec<PlannedTask> = Vec::new();
    for t in &view.tasks {
        let mut p = t.plan_or_fallback();
        p.key = t.key.clone();
        p.title = t.title.clone();
        p.acceptance = t.acceptance.clone();
        p.write_scope = t.write_scope.clone();
        p.depends_on_keys = t.depends_on.iter().map(|d| key_of(d)).collect();
        current.push(p);
    }
    for p in &plan.tasks {
        let Some(t) = view.tasks.iter().find(|t| t.key == p.key) else {
            continue;
        };
        if !editable(t.status) {
            return Err(board_err(
                Code::Conflict,
                format!(
                    "plan key {} is task {} on board {}, which is {}; started work is not \
                     replanned: give the new work a new key",
                    p.key,
                    t.id,
                    view.board.id,
                    t.status.as_str()
                ),
            ));
        }
        change.matched.push(p.key.clone());
        let slot = current
            .iter_mut()
            .find(|c| c.key == p.key)
            .expect("every board task has an entry");
        let mut deps = p.depends_on_keys.clone();
        for d in &slot.depends_on_keys {
            if !deps.contains(d) {
                deps.push(d.clone());
            }
        }
        *slot = PlannedTask {
            depends_on_keys: deps,
            ..p.clone()
        };
    }
    let scopes: Vec<Option<Scope>> = view
        .tasks
        .iter()
        .map(|t| Scope::parse(&t.write_scope, fold).ok())
        .collect();
    for p in plan
        .tasks
        .iter()
        .filter(|p| !change.matched.contains(&p.key))
    {
        let mine = Scope::parse(&p.write_scope, fold).ok();
        let related: BTreeSet<&str> = hits
            .get(&p.key)
            .into_iter()
            .flatten()
            .map(|h| h.task_id.as_str())
            .collect();
        let mut task = p.clone();
        let mut added = Vec::new();
        for (t, scope) in view.tasks.iter().zip(&scopes) {
            if plan_keys.contains(t.key.as_str()) || t.status == TaskStatus::Cancelled {
                continue;
            }
            let overlap = matches!((&mine, scope), (Some(a), Some(b)) if overlaps(a, b));
            let unfinished = t.status != TaskStatus::Done && related.contains(t.id.as_str());
            if (overlap || unfinished) && !task.depends_on_keys.contains(&t.key) {
                task.depends_on_keys.push(t.key.clone());
                added.push(t.key.clone());
            }
        }
        if !added.is_empty() {
            change.edges.insert(task.key.clone(), added);
        }
        change.added.push(task);
    }
    let new_keys: BTreeSet<&str> = change.added.iter().map(|t| t.key.as_str()).collect();
    change.two_pass = current.iter().any(|c| {
        change.matched.contains(&c.key)
            && c.depends_on_keys
                .iter()
                .any(|d| new_keys.contains(d.as_str()))
    });
    change.revised = current;
    change.revised.extend(change.added.iter().cloned());
    let report = check_plan(&change.revised, fold);
    if !report.ok {
        return Err(CliError::Board(BoardError {
            code: Code::Invalid,
            message: format!(
                "the plan does not fit board {} as it stands: fix the plan, or apply it to a new \
                 board",
                view.board.id
            ),
            problems: report.problems,
        }));
    }
    Ok(change)
}

/// The plan as one task (a `single` route): the union of scopes, criteria, covers and
/// interfaces, the summed estimate, every acceptance; decisions that block a plan task now block
/// the one task. A key from the request (else the first task's), unique among `taken`.
fn collapse(plan: &PlanFile, taken: &[String], title: Option<&str>) -> Result<PlanFile, CliError> {
    let tasks = &plan.tasks;
    if tasks.len() <= 1 {
        return Ok(plan.clone());
    }
    let too_big = |what: String| {
        board_err(
            Code::Invalid,
            format!(
                "the route is one session, but one task holds {what}: merge them, or pass the \
                 plan through plan repair and route again"
            ),
        )
    };
    let title_src = title
        .map(str::to_owned)
        .or_else(|| plan.request.clone())
        .filter(|r| !r.trim().is_empty())
        .unwrap_or_else(|| format!("{} (+{} more)", tasks[0].title, tasks.len() - 1));
    let title = output::slice_utf16(&output::collapse(&title_src), MAX_TITLE).to_owned();
    let key = unique_key(&title, taken);

    let mut scope: Vec<String> = Vec::new();
    let mut criteria = Vec::new();
    let mut ids = BTreeSet::new();
    let mut covers: Vec<Value> = Vec::new();
    let (mut consumes, mut produces): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    let mut estimate = Some((0.0, 0.0, 0.0));
    for (i, t) in tasks.iter().enumerate() {
        for g in &t.write_scope {
            if !scope.contains(g) {
                scope.push(g.clone());
            }
        }
        for c in t.criteria.iter().flatten() {
            let mut c = c.clone();
            if !ids.insert(c.id.clone()) {
                c.id = format!("{}.{}", i + 1, c.id)
                    .chars()
                    .take(MAX_CRITERION_ID)
                    .collect();
                ids.insert(c.id.clone());
            }
            criteria.push(c);
        }
        for c in t.covers() {
            if !covers.contains(&Value::String(c.clone())) {
                covers.push(Value::String(c));
            }
        }
        let (con, pro) = t.interfaces();
        for (from, to) in [(con, &mut consumes), (pro, &mut produces)] {
            for s in from {
                if !to.contains(&s) {
                    to.push(s);
                }
            }
        }
        estimate = match (estimate, t.estimate()) {
            (Some((l, m, h)), Some(e)) => Some((l + e.low, m + e.mode, h + e.high)),
            _ => None,
        };
    }
    if scope.len() > MAX_SCOPE {
        return Err(too_big(format!(
            "at most {MAX_SCOPE} scope globs and the plan has {}",
            scope.len()
        )));
    }
    if criteria.len() > MAX_CRITERIA {
        return Err(too_big(format!(
            "at most {MAX_CRITERIA} criteria and the plan has {}",
            criteria.len()
        )));
    }
    // What one task produces for another is internal now.
    consumes.retain(|c| !produces.contains(c));
    let full: Vec<String> = tasks
        .iter()
        .map(|t| format!("- {}: {}", t.title, t.acceptance))
        .collect();
    let mut acceptance = full.join("\n");
    if acceptance.chars().count() > MAX_ACCEPTANCE {
        let titles: Vec<String> = tasks.iter().map(|t| format!("- {}", t.title)).collect();
        acceptance = format!("Every criterion passes:\n{}", titles.join("\n"));
    }
    let acceptance: String = acceptance.chars().take(MAX_ACCEPTANCE).collect();

    let mut extra = serde_json::Map::new();
    if !covers.is_empty() {
        extra.insert("covers".into(), Value::Array(covers));
    }
    if !consumes.is_empty() || !produces.is_empty() {
        extra.insert(
            "interfaces".into(),
            json!({ "consumes": consumes, "produces": produces }),
        );
    }
    if let Some((low, mode, high)) = estimate {
        extra.insert(
            "estimate".into(),
            json!({ "low": low, "mode": mode, "high": high }),
        );
    }
    let task = PlannedTask {
        key: key.clone(),
        title,
        acceptance,
        write_scope: scope,
        depends_on_keys: Vec::new(),
        workflow_id: tasks[0].workflow_id.clone(),
        criteria: (!criteria.is_empty()).then_some(criteria),
        extra,
    };
    let keys: BTreeSet<&str> = tasks.iter().map(|t| t.key.as_str()).collect();
    let decisions = plan.decisions.clone().map(|ds| {
        ds.into_iter()
            .map(|mut d| {
                let mut blocks = Vec::new();
                for b in d.blocks {
                    let b = if keys.contains(b.as_str()) {
                        key.clone()
                    } else {
                        b
                    };
                    if !blocks.contains(&b) {
                        blocks.push(b);
                    }
                }
                d.blocks = blocks;
                d
            })
            .collect()
    });
    Ok(PlanFile {
        tasks: vec![task],
        decisions,
        ..plan.clone()
    })
}

/// `p` as JSON with the plan's `title` (not a [`PlanFile`] field) put back.
fn titled(p: &PlanFile, title: Option<&str>) -> Value {
    let mut v = serde_json::to_value(p).expect("plans serialize");
    if let (Some(t), Some(o)) = (title, v.as_object_mut()) {
        o.insert("title".to_owned(), Value::String(t.to_owned()));
    }
    v
}

/// `<dir>/<stem>.<what>.json` next to the plan.
fn derived(plan: &Path, what: &str) -> PathBuf {
    let stem = plan
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "plan".to_owned());
    plan.with_file_name(format!("{stem}.{what}.json"))
}

/// Writes pretty JSON with a final newline; returns the path as printed.
fn write_json(path: &Path, value: &impl Serialize) -> Result<String, CliError> {
    let text = serde_json::to_string_pretty(value).expect("plans serialize") + "\n";
    std::fs::write(path, text).map_err(|e| {
        board_err(
            Code::Unavailable,
            format!("cannot write {}: {}", path.display(), io_text(&e)),
        )
    })?;
    Ok(path.display().to_string())
}

fn command_line(argv: &[String]) -> String {
    let words: Vec<String> = argv.iter().map(|a| quote(a)).collect();
    format!("thrust {}", words.join(" "))
}

/// Runs one command through the command table, as typed, with `--json`.
fn run_step(cwd: &Path, argv: &[String]) -> Result<Value, CliError> {
    let mut full = argv.to_vec();
    full.push("--json".to_owned());
    let (text, code) = Cx::new(cwd.to_path_buf()).dispatch(&full)?;
    if code != 0 {
        return Err(board_err(
            Code::Invalid,
            format!("exit {code}: {}", output::clean(&text, 600)),
        ));
    }
    Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
}

/// The error of the step that failed, naming it and the steps that already ran.
fn stopped(err: CliError, argv: &[String], ran: &[&str]) -> CliError {
    let done = if ran.is_empty() {
        "nothing ran before it".to_owned()
    } else {
        format!("already ran: {}", ran.join("; "))
    };
    let at = command_line(argv);
    match err {
        CliError::Usage(m) => board_err(
            Code::Invalid,
            format!("plan apply stopped at `{at}`: {m}; {done}"),
        ),
        CliError::Board(mut b) => {
            b.message = format!("plan apply stopped at `{at}`: {}; {done}", b.message);
            CliError::Board(b)
        }
    }
}

/// A serialized enum's string (`block` for `Verdict::Block`).
fn word(v: &impl Serialize) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

impl Cx {
    /// `board start [--override <CODE,...>]`: preflight over the board's tasks first (see the
    /// module doc); a block refuses the start unless every blocking code is overridden.
    pub(in crate::cli) fn board_start(&self, e: &Emit) -> Out {
        let svc = self.svc()?;
        let id = self.board_id(&svc)?;
        let (facts, priors) = self.plan_context(false)?;
        let repo = self.repo()?.cloned();
        let (v, _) = svc.start_checked(
            &id,
            PreflightInputs {
                facts: &facts,
                priors: &priors,
                root: repo.as_ref().map(|r| r.toplevel.as_path()),
                repo_key: repo.as_ref().map(|r| r.key.as_str()),
                fuse: &[],
                overrides: parse_overrides(&self.a.values("override")),
            },
            self.a.nonempty("session"),
        )?;
        e.ok(&v, || summary(&v))
    }
}

fn apply_text(o: &ApplyOut) -> String {
    let n = |k: usize| {
        if k == 1 {
            "1 task".to_owned()
        } else {
            format!("{k} tasks")
        }
    };
    let board = o.board_id.as_deref().unwrap_or("");
    let what = match o.target {
        Target::Add => format!("add {} to board {board}", n(o.tasks.len())),
        Target::Replan => format!(
            "replan board {board}: revise {}, add {}",
            n(o.replanned.len()),
            n(o.tasks.len())
        ),
        Target::Child => format!(
            "child board for task {} ({})",
            o.parent_task_id.as_deref().unwrap_or(""),
            n(o.tasks.len())
        ),
        Target::New => format!("new board with {}", n(o.tasks.len())),
    };
    let mut lines = vec![if o.applied {
        format!("plan apply: {what}: done")
    } else {
        format!("plan apply: {what} (nothing changed; run again with --yes to apply)")
    }];
    lines.push(format!(
        "route: {}{}",
        match o.route {
            "single" => "one session",
            "skeleton" => "skeleton board",
            _ => "board",
        },
        if o.one_task {
            "; the plan becomes one task"
        } else {
            ""
        }
    ));
    lines.push(format!("reason: {}", o.reason));
    let pf = &o.preflight;
    lines.push(format!(
        "preflight: {}, {} findings{}",
        word(&pf.preflight.verdict),
        pf.preflight.findings.len(),
        if pf.blocking.is_empty() {
            String::new()
        } else {
            format!(
                "; blocking {} (--override {} to apply anyway)",
                pf.blocking.join(", "),
                pf.blocking.join(",")
            )
        }
    ));
    if let Some(f) = &o.forecast {
        lines.push(format!(
            "forecast recorded: P50 {:.0} min, P80 {:.0} min",
            f["p50"].as_f64().unwrap_or(0.0),
            f["p80"].as_f64().unwrap_or(0.0)
        ));
    }
    if o.written {
        lines.push(format!("wrote {}", o.file));
    }
    lines.push(if o.applied { "ran:" } else { "commands:" }.to_owned());
    lines.extend(o.commands.iter().map(|c| format!("  {c}")));
    let mut items: Vec<String> = o
        .edges
        .iter()
        .map(|(k, after)| format!("{k} waits for {}", after.join(", ")))
        .collect();
    if !o.replanned.is_empty() {
        items.push(format!("revises {}", o.replanned.join(", ")));
    }
    items.extend(o.diff.iter().map(|d| format!("replan: {d}")));
    items.extend(
        o.skipped
            .iter()
            .map(|s| format!("skipped board {} ({}): {}", s.board_id, s.title, s.reason)),
    );
    items.extend(o.warnings.iter().map(|w| format!("warning: {w}")));
    items.extend(pf.preflight.findings.iter().map(|f| {
        format!(
            "{} {}: {}",
            if f.blocking { "block" } else { "advice" },
            f.code.name(),
            f.message
        )
    }));
    let block = untrusted(&items, Cap::ALL);
    if !block.is_empty() {
        lines.push(block);
    }
    if let Some(sc) = &o.scaffold {
        lines.push(scaffold_text(sc));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use thrust_core::plan::parse_plan_file;

    fn plan(json: &str) -> PlanFile {
        parse_plan_file(json).unwrap()
    }

    fn task(id: &str, key: &str, scope: &[&str], status: TaskStatus) -> Task {
        Task {
            id: id.into(),
            board_id: "b".into(),
            key: key.into(),
            title: key.into(),
            acceptance: "x".into(),
            write_scope: scope.iter().map(|s| (*s).to_owned()).collect(),
            depends_on: Vec::new(),
            status,
            reason: None,
            claimed_by: None,
            agent_label: None,
            lease_expires_at: None,
            note: None,
            plan: None,
            review_worktree: None,
            review_branch: None,
            review_head: None,
            created_at: String::new(),
            updated_at: String::new(),
            running_with: None,
            display_status: None,
            created_by: Default::default(),
            executor: Default::default(),
            claim_token: None,
        }
    }

    const TWO: &str = r#"{"request":"Ship the parser","tasks":[
        {"key":"a","title":"A","acceptance":"a done","writeScope":["src/a.rs"],"dependsOnKeys":[],
         "workflowId":"default","criteria":[{"id":"c1","text":"t","test":"cargo test a"}],
         "covers":["R1"],"interfaces":{"consumes":[],"produces":["fn a()"]},
         "estimate":{"low":5,"mode":10,"high":20}},
        {"key":"b","title":"B","acceptance":"b done","writeScope":["src/b.rs","src/a.rs"],
         "dependsOnKeys":["a"],"workflowId":"default",
         "criteria":[{"id":"c1","text":"u","test":"cargo test b"}],
         "covers":["R1","R2"],"interfaces":{"consumes":["fn a()","fn z()"],"produces":[]},
         "estimate":{"low":5,"mode":15,"high":30}}],
        "decisions":[{"id":"D1","question":"q","options":["x","y"],"default":"x","blocks":["b","other"]}]}"#;

    #[test]
    fn a_worker_plan_for_its_only_task_is_a_child() {
        let p = plan(TWO);
        let held = [task("t1", "mine", &["docs/**"], TaskStatus::Running)];
        let got = own_task(Role::Worker, &held, &p, false).unwrap();
        assert_eq!(got.map(|t| t.id.as_str()), Some("t1"));
    }

    #[test]
    fn a_planner_holding_a_containing_task_gets_a_child_else_none() {
        let p = plan(TWO);
        let held = [
            task("t1", "other", &["docs/**"], TaskStatus::Running),
            task("t2", "mine", &["src/**"], TaskStatus::Running),
        ];
        let got = own_task(Role::Planner, &held, &p, false).unwrap();
        assert_eq!(got.map(|t| t.id.as_str()), Some("t2"));
        assert!(
            own_task(Role::Planner, &held[..1], &p, false)
                .unwrap()
                .is_none()
        );
        // Two workers' tasks: only containment decides, and none contains the plan.
        assert!(own_task(Role::Worker, &[held[0].clone(), held[0].clone()], &p, false).is_err());
    }

    #[test]
    fn collapse_merges_into_one_valid_task() {
        let p = collapse(&plan(TWO), &["ship-the-parser".to_owned()], None).unwrap();
        assert_eq!(p.tasks.len(), 1);
        let t = &p.tasks[0];
        assert_ne!(t.key, "ship-the-parser");
        assert_eq!(t.title, "Ship the parser");
        assert_eq!(t.write_scope, ["src/a.rs", "src/b.rs"]);
        let ids: Vec<&str> = t.criteria.iter().flatten().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["c1", "2.c1"]);
        assert_eq!(t.covers(), ["R1", "R2"]);
        assert_eq!(
            t.interfaces(),
            (vec!["fn z()".to_owned()], vec!["fn a()".to_owned()])
        );
        assert_eq!(t.estimate().map(|e| e.mode), Some(25.0));
        let d = &p.decisions.as_ref().unwrap()[0];
        assert_eq!(d.blocks, [t.key.clone(), "other".to_owned()]);
        // It still parses and checks as a plan.
        let text = serde_json::to_string(&p).unwrap();
        let again = parse_plan_file(&text).unwrap();
        assert!(check_plan(&again.tasks, false).ok);
    }

    #[test]
    fn derived_files_sit_next_to_the_plan() {
        let d = derived(Path::new("/w/plans/x.json"), "apply");
        assert_eq!(d, Path::new("/w/plans/x.apply.json"));
    }
}
