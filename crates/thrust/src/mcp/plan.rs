//! The planner's MCP tools (spec 2026-12-15 planner, section 7): `map_arch`, `plan_prompt`,
//! `plan_lint`, `plan_repair`, `plan_route`, `plan_apply`, `plan_reeval`, `plan_subplan`,
//! `decision_raise`, `decision_answer` and `decision_ls`, declared in `tools.rs`. Each takes a
//! plan as a JSON value where the CLI takes a file, runs the same service and core functions as
//! the CLI under the same role rules, and returns the CLI's `--json` shape.
//!
//! The tools without a plan argument are the CLI command itself, run in-process like the other
//! tools (`super::run_command`). `plan_lint`, `plan_repair`, `plan_route` and `plan_subplan` parse
//! the plan value with `parse_plan_file` and call the shared service functions
//! (`service::calibrate`, `Service::submit_subplan`) after the CLI's role gate. `plan_apply`
//! writes the plan under `<THRUST_BOARD_DB dir>/plans/` and runs `plan apply` on that file: its
//! target choice and its commands are the CLI's, and the commands it prints read files it writes
//! next to the plan, so they run as printed.
//!
//! Sessions, as in the CLI: `plan_subplan`, `decision_raise`, `decision_answer` and
//! `plan_reeval` with `apply` need one; the rest run without one and pass the role gate when
//! the server has one.

use std::cell::OnceCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;
use serde_json::{Map, Value, json};
use thrust_core::plan::{PlanFile, parse_plan_file};
use thrust_core::sim::estimate::Priors;
use thrust_core::subplan::SubplanIssue;
use thrust_git::RepoId;
use thrust_store::{OpenMode, Store};

use super::tools;
use crate::cli::output::{INTRO, json_line};
use crate::cli::{CliError, db_path};
use crate::service::calibrate::{
    MAX_RUNS, MAX_WORKERS, RepoFacts, RouteOpts, lint_out, repair_out, route_out,
};
use crate::service::nest::{Nesting, SubplanOutcome};
use crate::service::{BoardAction, BoardError, BoardView, Code, Counts, Service, Task, authorize};

const NO_SESSION: &str = "INVALID: no session; set THRUST_SESSION in this server's environment";

/// One `tools/call` of a plan tool (`tools::is_plan_tool(name)`), for the server at `cwd` with
/// `session` from `THRUST_SESSION`. Returns the call's result; a failed command is a result with
/// `isError`, as for the other tools.
pub fn call(cwd: &Path, session: Option<&str>, name: &str, args: &Map<String, Value>) -> Value {
    if let Err(m) = check_args(name, args) {
        return tools::error_result("INVALID: the arguments were refused", &[m]);
    }
    let cx = Cx::new(cwd, session);
    let out = match name {
        "plan_lint" => cx.lint(args),
        "plan_repair" => cx.repair(args),
        "plan_route" => cx.route(args),
        "plan_subplan" => match session {
            Some(_) => cx.subplan(args),
            None => return tools::error_result(NO_SESSION, &[]),
        },
        "plan_apply" => return cx.apply(args),
        _ => return command(cwd, session, name, args),
    };
    match out {
        Ok(r) => r,
        Err(e) => refused(e),
    }
}

/// A plan tool with a command-line form: the CLI command itself.
fn command(cwd: &Path, session: Option<&str>, name: &str, args: &Map<String, Value>) -> Value {
    let mut argv = match tools::argv(name, args) {
        Ok(Some(a)) => a,
        Ok(None) => return tools::error_result("INVALID: unknown tool", &[name.to_owned()]),
        Err(e) => return tools::error_result("INVALID: the arguments were refused", &[e.0]),
    };
    if name == "decision_raise" {
        argv = repeat_flags(argv, &["--option", "--touch"]);
    }
    let needs_session = match name {
        "decision_raise" | "decision_answer" => true,
        "plan_reeval" => args.get("apply") == Some(&Value::Bool(true)),
        _ => false,
    };
    match session {
        Some(s) => argv.extend(["--session".to_owned(), s.to_owned()]),
        None if needs_session => return tools::error_result(NO_SESSION, &[]),
        None => {}
    }
    super::run_command(cwd, &argv)
}

/// `tools::argv` passes a list as one comma-joined value, but `decision raise` reads `--option`
/// and `--touch` once per item: each such value becomes one flag per item. `tools::argv`
/// refuses items with a comma, so the split gives the items back.
fn repeat_flags(argv: Vec<String>, flags: &[&str]) -> Vec<String> {
    let mut out = Vec::with_capacity(argv.len());
    let mut it = argv.into_iter();
    while let Some(a) = it.next() {
        if flags.contains(&a.as_str())
            && let Some(v) = it.next()
        {
            for item in v.split(',') {
                out.extend([a.clone(), item.to_owned()]);
            }
        } else {
            out.push(a);
        }
    }
    out
}

/// The arguments against the tool's input schema: no unknown names, the required ones present
/// and each of its type. `null` counts as absent, as in `tools::argv`.
fn check_args(name: &str, args: &Map<String, Value>) -> Result<(), String> {
    let tool = tools::list()
        .into_iter()
        .find(|t| t["name"] == name)
        .ok_or_else(|| format!("unknown tool {name}"))?;
    let schema = &tool["inputSchema"];
    let props = schema["properties"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    if let Some(k) = args.keys().find(|k| !props.contains_key(*k)) {
        return Err(format!("{name}: unknown argument {k}"));
    }
    for req in schema["required"].as_array().into_iter().flatten() {
        let req = req.as_str().unwrap_or_default();
        if args.get(req).is_none_or(Value::is_null) {
            return Err(format!("{name}: {req} is required"));
        }
    }
    for (k, v) in args {
        if v.is_null() {
            continue;
        }
        let ok = match &props[k]["type"] {
            Value::String(t) => match t.as_str() {
                "string" => v.is_string(),
                "integer" => v.is_i64() || v.is_u64(),
                "boolean" => v.is_boolean(),
                "array" => v.as_array().is_some_and(|a| a.iter().all(Value::is_string)),
                _ => true,
            },
            // The plan: a task array or a plan object.
            Value::Array(_) => v.is_array() || v.is_object(),
            _ => true,
        };
        if !ok {
            return Err(format!("{name}: {k} has the wrong type"));
        }
    }
    Ok(())
}

/// A refused call, as `super::run_command` reports one.
fn refused(e: CliError) -> Value {
    match e {
        CliError::Usage(m) => {
            tools::error_result("INVALID: the command was refused as malformed", &[m])
        }
        CliError::Board(e) => {
            let mut details = vec![e.message.clone()];
            details.extend(e.problems.iter().map(|p| p.message.clone()));
            tools::error_result(
                &format!("{}: the board refused this call", e.code.as_str()),
                &details,
            )
        }
    }
}

fn board_err(code: Code, msg: impl Into<String>) -> CliError {
    CliError::Board(BoardError::new(code, msg))
}

/// The plan argument as the CLI would read it from a file; parse errors name it `plan`.
fn plan_arg(args: &Map<String, Value>) -> Result<PlanFile, CliError> {
    let text = args.get("plan").map(Value::to_string).unwrap_or_default();
    parse_plan_file(&text).map_err(|e| board_err(Code::Invalid, e.message_for("plan")))
}

/// A string argument, `None` when absent or empty.
fn str_arg<'a>(args: &'a Map<String, Value>, k: &str) -> Option<&'a str> {
    args.get(k)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

/// An integer argument within `lo..=hi`, refused with `what` otherwise.
fn int_arg(args: &Map<String, Value>, k: &str, lo: u64, hi: u64) -> Result<Option<u64>, CliError> {
    match args.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .filter(|n| (lo..=hi).contains(n))
            .map(Some)
            .ok_or_else(|| CliError::Usage(format!("{k} must be {lo} to {hi}"))),
    }
}

/// The CLI's command context for the plan tools that run in this module: the cwd's repo
/// (looked up once) and the store (opened on first use, so lint without a DB never makes one).
struct Cx<'a> {
    cwd: &'a Path,
    session: Option<&'a str>,
    repo: OnceCell<Option<RepoId>>,
    store: OnceCell<Store>,
}

impl<'a> Cx<'a> {
    fn new(cwd: &'a Path, session: Option<&'a str>) -> Self {
        Cx {
            cwd,
            session,
            repo: OnceCell::new(),
            store: OnceCell::new(),
        }
    }

    fn repo(&self) -> Result<Option<&RepoId>, CliError> {
        if self.repo.get().is_none() {
            let r = thrust_git::repo_key(self.cwd)
                .map_err(|e| board_err(Code::Unavailable, e.to_string()))?;
            let _ = self.repo.set(r);
        }
        Ok(self.repo.get().and_then(Option::as_ref))
    }

    fn fold_case(&self) -> bool {
        match self.repo() {
            Ok(Some(r)) => r.fold_case,
            _ => cfg!(any(windows, target_os = "macos")),
        }
    }

    fn svc(&self) -> Result<Service<'_>, CliError> {
        if self.store.get().is_none() {
            let mut s = Store::open(&db_path(), OpenMode::ReadWrite)?;
            crate::clock::install(&mut s);
            let _ = self.store.set(s);
        }
        let store = self.store.get().expect("just opened");
        Ok(Service::new(store, self.fold_case()))
    }

    /// The CLI's role gate: it runs when the caller names itself.
    fn gate(&self, action: BoardAction, task: Option<&str>) -> Result<(), CliError> {
        let Some(sid) = self.session else {
            return Ok(());
        };
        let key = self.repo()?.map(|r| r.key.clone());
        let role = self.svc()?.role_of(sid, key.as_deref())?;
        authorize(&role, action, task)?;
        Ok(())
    }

    /// `plan lint|route`'s repo facts and priors: from the git toplevel of the server's cwd;
    /// `build` builds a missing map (route), else only the cache is read and a missing DB is
    /// not created (lint).
    fn plan_context(&self, build: bool) -> Result<(RepoFacts, Priors), CliError> {
        let Some(repo) = self.repo()?.cloned() else {
            return Ok((RepoFacts::default(), Priors::default()));
        };
        if !build && !db_path().exists() {
            return Ok((RepoFacts::default(), Priors::default()));
        }
        let svc = self.svc()?;
        let map = if build {
            Some(svc.arch_map(&repo.toplevel, false)?)
        } else {
            svc.arch_map_cached(&repo.toplevel)?
        };
        let priors = svc.calibrate_priors(&repo.key)?;
        Ok((RepoFacts::from_map(map.as_ref()), priors))
    }

    fn lint(&self, args: &Map<String, Value>) -> Result<Value, CliError> {
        self.gate(BoardAction::PlanLint, None)?;
        let plan = plan_arg(args)?;
        let (repo, priors) = self.plan_context(false)?;
        let r = lint_out(&plan, &repo, &priors);
        Ok(tools::result(&json_line(&r), !r.ok))
    }

    /// The repaired plan comes back under `plan` instead of being written to a file. It is the
    /// caller's own submission with mechanical fixes, so it stays unwrapped and can be passed to
    /// the next plan tool as is; the rest of the result is guarded as usual.
    fn repair(&self, args: &Map<String, Value>) -> Result<Value, CliError> {
        self.gate(BoardAction::PlanRepair, None)?;
        let plan = plan_arg(args)?;
        let r = repair_out(plan, self.fold_case());
        let mut v: Value = serde_json::from_str(&json_line(&r)).expect("a repair serializes");
        let repaired = v
            .as_object_mut()
            .and_then(|m| m.remove("plan"))
            .unwrap_or(Value::Null);
        let wrapped = tools::guard(&mut v);
        v["plan"] = repaired;
        let mut content = Vec::new();
        if wrapped {
            content.push(json!({"type": "text", "text": INTRO}));
        }
        content.push(json!({"type": "text", "text": v.to_string()}));
        Ok(json!({"content": content, "isError": !r.check.ok}))
    }

    fn route(&self, args: &Map<String, Value>) -> Result<Value, CliError> {
        self.gate(BoardAction::PlanRoute, None)?;
        let mut opts = RouteOpts::default();
        if let Some(n) = int_arg(args, "workersMax", 1, MAX_WORKERS.into())? {
            opts.max_workers = n as u32;
        }
        if let Some(n) = int_arg(args, "runs", 1, MAX_RUNS.into())? {
            opts.runs = n as u32;
        }
        if let Some(n) = int_arg(args, "seed", 0, u64::MAX)? {
            opts.seed = n;
        }
        let plan = plan_arg(args)?;
        let (repo, priors) = self.plan_context(true)?;
        let r = route_out(&plan, &repo, &priors, opts, self.fold_case())?;
        Ok(tools::result(&json_line(&r), false))
    }

    /// `plan subplan`: accepted and degraded are results, rejected is an error result (the
    /// CLI's exit 1), each in the CLI's `--json` shape.
    fn subplan(&self, args: &Map<String, Value>) -> Result<Value, CliError> {
        let task_id = str_arg(args, "taskId")
            .ok_or_else(|| CliError::Usage("taskId must not be empty".to_owned()))?;
        self.gate(BoardAction::PlanSubplan, Some(task_id))?;
        let sid = self.session.expect("checked by call");
        let repo = self
            .repo()?
            .cloned()
            .ok_or_else(|| CliError::Usage("not inside a git repository".to_owned()))?;
        let plan = plan_arg(args)?;
        let svc = self.svc()?;
        let outcome = svc.submit_subplan(&repo, sid, task_id, &plan)?;
        let (word, board, issues, is_error): (_, _, &[SubplanIssue], _) = match &outcome {
            SubplanOutcome::Accepted { board } => {
                let nest = svc.nesting(&board.board.id)?;
                ("accepted", Some((board.as_ref(), nest)), &[], false)
            }
            SubplanOutcome::Rejected { issues } => ("rejected", None, issues, true),
            SubplanOutcome::Degraded { issues } => ("degraded", None, issues, false),
        };
        let value = SubplanOut {
            outcome: word,
            task_id,
            board: board.as_ref().map(|(v, n)| NestedView::new(v, n)),
            issues,
        };
        Ok(tools::result(&json_line(&value), is_error))
    }

    /// `plan apply` on the plan written to a file, so the target choice, the derived files and
    /// the commands (run with `yes` through the CLI's command table and role gate) are the CLI's.
    fn apply(&self, args: &Map<String, Value>) -> Value {
        let file = match plan_arg(args).and_then(|_| write_plan(&args["plan"])) {
            Ok(f) => f,
            Err(e) => return refused(e),
        };
        let mut argv = vec![
            "plan".to_owned(),
            "apply".to_owned(),
            file.display().to_string(),
        ];
        if args.get("yes") == Some(&Value::Bool(true)) {
            argv.push("--yes".to_owned());
        }
        if let Some(b) = str_arg(args, "board") {
            argv.extend(["--board".to_owned(), b.to_owned()]);
        }
        argv.push("--json".to_owned());
        if let Some(s) = self.session {
            argv.extend(["--session".to_owned(), s.to_owned()]);
        }
        super::run_command(self.cwd, &argv)
    }
}

/// Where `plan_apply` keeps the plans it is given: `plans/` next to the DB.
fn plans_dir() -> PathBuf {
    db_path()
        .parent()
        .map_or_else(|| PathBuf::from("plans"), |p| p.join("plans"))
}

/// Writes `plan` as `plans/mcp-<ms>-<pid>-<n>.json` (pretty, LF) and returns its path.
fn write_plan(plan: &Value) -> Result<PathBuf, CliError> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = plans_dir();
    let unavailable = |what: &Path, e: std::io::Error| {
        board_err(
            Code::Unavailable,
            format!("cannot write {}: {}", what.display(), e.kind()),
        )
    };
    std::fs::create_dir_all(&dir).map_err(|e| unavailable(&dir, e))?;
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!("mcp-{ms}-{}-{n}.json", std::process::id()));
    let mut text = serde_json::to_string_pretty(plan).expect("a JSON value serializes");
    text.push('\n');
    std::fs::write(&path, text).map_err(|e| unavailable(&path, e))?;
    Ok(path)
}

/// `plan subplan --json` (the CLI's `SubplanOut`).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SubplanOut<'a> {
    outcome: &'static str,
    task_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    board: Option<NestedView<'a>>,
    issues: &'a [SubplanIssue],
}

/// A board view with the board's place in the tree (the CLI's `NestedView`): the board
/// serializes as [`BoardView`] does, plus `parentTaskId` and `depth` for a child.
#[derive(Serialize)]
struct NestedView<'a> {
    board: NestedBoard<'a>,
    tasks: &'a [Task],
    counts: Counts,
    waves: &'a [Vec<String>],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct NestedBoard<'a> {
    #[serde(flatten)]
    board: &'a crate::service::Board,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_task_id: Option<&'a str>,
    #[serde(skip_serializing_if = "is_root_depth")]
    depth: u32,
}

fn is_root_depth(d: &u32) -> bool {
    *d == 0
}

impl<'a> NestedView<'a> {
    fn new(v: &'a BoardView, n: &'a Nesting) -> Self {
        NestedView {
            board: NestedBoard {
                board: &v.board,
                parent_task_id: n.parent_task_id.as_deref(),
                depth: n.depth,
            },
            tasks: &v.tasks,
            counts: v.counts,
            waves: &v.waves,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn args_are_checked_against_the_schema() {
        assert!(check_args("plan_lint", &obj(json!({"plan": []}))).is_ok());
        assert!(check_args("plan_lint", &obj(json!({"plan": {"tasks": []}}))).is_ok());
        let e = check_args("plan_lint", &obj(json!({}))).unwrap_err();
        assert!(e.contains("plan is required"), "{e}");
        let e = check_args("plan_lint", &obj(json!({"plan": "x"}))).unwrap_err();
        assert!(e.contains("wrong type"), "{e}");
        let e = check_args("plan_route", &obj(json!({"plan": [], "runs": "5"}))).unwrap_err();
        assert!(e.contains("runs"), "{e}");
        let e = check_args("plan_apply", &obj(json!({"plan": [], "nope": 1}))).unwrap_err();
        assert!(e.contains("unknown argument nope"), "{e}");
        assert!(check_args("plan_apply", &obj(json!({"plan": [], "yes": null}))).is_ok());
    }

    #[test]
    fn list_flags_repeat_per_item() {
        let raise = json!({"task": "t_1", "question": "q", "options": ["a", "b"],
                           "touches": ["x.rs"]});
        let args = obj(raise);
        let argv = tools::argv("decision_raise", &args).unwrap().unwrap();
        let argv = repeat_flags(argv, &["--option", "--touch"]);
        assert_eq!(
            argv,
            [
                "decision",
                "raise",
                "--task",
                "t_1",
                "--question",
                "q",
                "--option",
                "a",
                "--option",
                "b",
                "--touch",
                "x.rs",
                "--json"
            ]
        );
    }

    #[test]
    fn int_args_keep_their_range() {
        let a = obj(json!({"runs": 0, "seed": 7, "workersMax": -1}));
        assert!(int_arg(&a, "runs", 1, 10).is_err());
        assert!(int_arg(&a, "workersMax", 1, 10).is_err());
        assert_eq!(int_arg(&a, "seed", 0, u64::MAX).unwrap(), Some(7));
        assert_eq!(int_arg(&a, "absent", 0, 1).unwrap(), None);
    }
}
