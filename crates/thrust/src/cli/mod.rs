//! The `thrust` command line: board-lite's commands with its flag names, exit codes (0 ok, 1 a
//! board error or a failed check, 2 a usage error) and text formats, plus `board map` and the
//! board create modes. `--json` prints one line.

pub mod args;
mod check;
pub mod dbcheck;
mod decision;
pub mod doctor;
mod explore;
mod failures;
mod gate;
mod help;
mod log;
mod loopcmd;
mod map;
pub mod output;
mod plan;
mod registry;
mod remote;
mod replay;
mod report;
mod scope;
mod session_window;
mod setup;
mod skill;
mod stats;
mod structure;
#[cfg(unix)]
mod terminal;
mod tune;
mod ui;
#[cfg_attr(unix, path = "viewer_unix.rs")]
mod viewer;
mod wait;
mod watch;

use std::cell::OnceCell;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};
use thrust_core::edit::{EditOp, Update, parse_edit_ops_value};
use thrust_core::map::{MapTask, layout, render_json, render_text};
use thrust_core::plan::{
    PlanError, PlanFile, check_plan, parse_plan_check, parse_plan_file, parse_plan_title,
};
use thrust_core::related::{RelatedHit, RelatedQuery};
use thrust_git::{Git, RepoId};
use thrust_store::{OpenMode, Store, StoreError};

use crate::clock;
use crate::service::nest::Nesting;
use crate::service::settings::RepoSettings;
use crate::service::{
    BoardAction, BoardError, BoardMode, BoardView, Code, DEFAULT_VERIFY_TIMEOUT, MemoryItem,
    MemoryKind, MemoryStatus, Message, NewMemory, NewProposal, NewTask, Proposal, ProposalOp,
    ProposalStatus, ProposeOutcome, Role, RouteMode, Service, Task, WorktreeInfo, allowed_modes,
    authorize, mode_state, unique_key,
};
use args::{Args, UsageError, list};
use output::{Cap, JsNum, clean, json_line, summary, task_line, untrusted};

const MESSAGE_CAP: Cap = Cap::MESSAGES;

/// Why a command stopped.
#[derive(Debug)]
pub enum CliError {
    Usage(String),
    Board(BoardError),
}

impl From<UsageError> for CliError {
    fn from(e: UsageError) -> Self {
        CliError::Usage(e.0)
    }
}

impl From<BoardError> for CliError {
    fn from(e: BoardError) -> Self {
        CliError::Board(e)
    }
}

impl From<StoreError> for CliError {
    fn from(e: StoreError) -> Self {
        CliError::Board(e.into())
    }
}

fn usage(msg: impl Into<String>) -> CliError {
    CliError::Usage(msg.into())
}

fn board_err(code: Code, msg: impl Into<String>) -> CliError {
    CliError::Board(BoardError::new(code, msg))
}

type Out = Result<(String, i32), CliError>;

/// What a command prints on success: JSON with `--json`, else the text.
struct Emit {
    json: bool,
}

impl Emit {
    fn ok(&self, value: &impl Serialize, text: impl FnOnce() -> String) -> Out {
        self.with(value, text, 0)
    }

    fn with(&self, value: &impl Serialize, text: impl FnOnce() -> String, code: i32) -> Out {
        Ok((if self.json { json_line(value) } else { text() }, code))
    }
}

/// Runs one command line (without the program name) and returns the exit code. Output goes to
/// this process's stdout and stderr.
pub fn run(argv: &[String]) -> i32 {
    // Hooks must exit 0 whatever they are given: a non-zero exit can erase a user prompt. Their
    // stdout is the hook's answer, so `--help` there is not a usage request.
    if argv.first().is_some_and(|s| s == "hook") {
        return crate::hooks::run(&argv[1..]);
    }
    // Before anything opens the DB: a usage request must never create or migrate it.
    if let Some(topic) = args::help_topic(argv) {
        print_out(&help::text(&topic));
        return 0;
    }
    if argv.first().is_some_and(|s| s == "ui") {
        match argv.get(1).map(String::as_str) {
            Some("viewer") => return viewer::run(argv),
            #[cfg(unix)]
            Some("viewer-window") => return viewer::window(argv),
            #[cfg(unix)]
            Some("session-window") => return session_window::window(),
            _ => {}
        }
    }
    match argv.first().map(String::as_str) {
        Some("mcp") => return crate::mcp::run(&argv[1..]),
        Some("run") => return crate::runner::cli(&argv[1..]),
        Some("--version" | "-V") if argv.len() == 1 => {
            print_out(&format!("thrust {}", env!("CARGO_PKG_VERSION")));
            return 0;
        }
        _ => {}
    }
    let cwd = match std::env::current_dir() {
        Ok(d) => d,
        Err(e) => {
            print_err(&format!("cannot read the current directory: {e}\n"));
            return 1;
        }
    };
    let mut cx = Cx::new(cwd);
    match cx.dispatch(argv) {
        Ok((text, code)) => {
            print_out(&text);
            code
        }
        Err(CliError::Usage(m)) => {
            print_err(&format!("{m}\n{}\n", registry::usage()));
            2
        }
        Err(CliError::Board(e)) => {
            if e.problems.is_empty() {
                print_err(&format!("{e}\n"));
            } else {
                // A refused plan: its message, then every problem (TS `PlanInvalidError`).
                let mut s = format!("{}\n", e.message);
                for p in &e.problems {
                    s.push_str(&format!("  {}: {}\n", problem_code(p), p.message));
                }
                print_err(&s);
            }
            1
        }
    }
}

/// Runs one command line without printing: its output and exit code, or why it stopped. The
/// MCP server runs its tools this way.
pub fn exec(cwd: &Path, argv: &[String]) -> Result<(String, i32), CliError> {
    Cx::new(cwd.to_path_buf()).dispatch(argv)
}

fn problem_code(p: &thrust_core::plan::Problem) -> String {
    serde_json::to_value(p.code)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// A closed pipe is not an error worth a panic: the reader is gone.
fn print_out(s: &str) {
    let mut o = std::io::stdout().lock();
    let _ = writeln!(o, "{s}");
    let _ = o.flush();
}

fn print_err(s: &str) {
    let mut e = std::io::stderr().lock();
    let _ = e.write_all(s.as_bytes());
    let _ = e.flush();
}

/// `thrust gate refusals`: the refusal record grouped by kind, program and reason, most frequent
/// first. Inputs and reasons can hold a worker's text, so the text form shows them only inside
/// the untrusted block.
fn gate_refusals(e: &Emit, db: &Path, since: Option<&str>) -> Out {
    use crate::hooks::refusals;
    let window = since.unwrap_or("7d");
    let dur = refusals::parse_since(window).ok_or_else(|| {
        usage(format!(
            "--since takes 30m, 12h, 7d or seconds, not {window}"
        ))
    })?;
    let cutoff = jiff::SignedDuration::try_from(dur)
        .ok()
        .and_then(|d| crate::clock::Clock::now().checked_sub(d).ok());
    let groups = refusals::group(&refusals::read(db), cutoff);
    let total: usize = groups.iter().map(|g| g.count).sum();
    let headless: usize = groups.iter().map(|g| g.headless).sum();
    let value = json!({
        "since": window,
        "total": total,
        "headless": headless,
        "file": refusals::path(db).display().to_string(),
        "groups": groups,
    });
    e.ok(&value, || {
        let head = format!(
            "gate refusals in the last {window}: {total} ({headless} headless), {} groups",
            groups.len()
        );
        let items: Vec<String> = groups
            .iter()
            .map(|g| {
                let kind = g.kind.as_str();
                format!(
                    "{}x {kind} {} -- {} -- e.g. {}",
                    g.count, g.program, g.reason, g.example
                )
            })
            .collect();
        let body = untrusted(
            &items,
            Cap {
                item: 600,
                max_items: 50,
            },
        );
        if body.is_empty() {
            head
        } else {
            format!("{head}\n{body}")
        }
    })
}

/// `THRUST_BOARD_DB`, else `~/.thrust/board.sqlite`. The store owns the rule, since it guards
/// the default file against a debug build's migration.
pub fn db_path() -> PathBuf {
    thrust_store::db_path()
}

fn home_dir() -> PathBuf {
    thrust_store::home_dir()
}

/// `path.resolve(cwd, p)`: absolute, with `.` and `..` folded lexically.
pub fn resolve(cwd: &Path, p: &str) -> PathBuf {
    let joined = cwd.join(p);
    let mut out = PathBuf::new();
    for c in joined.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    out.components().next_back(),
                    None | Some(Component::RootDir | Component::Prefix(_))
                ) {
                    out.pop();
                }
            }
            other => out.push(other),
        }
    }
    out
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Reads and parses a plan file; every failure is `INVALID` naming the file.
fn load_plan(path: &Path) -> Result<PlanFile, CliError> {
    load_plan_with_check(path).map(|(plan, _)| plan)
}

/// [`load_plan`] and the plan's optional `check` argv, read from the same text.
fn load_plan_with_check(path: &Path) -> Result<(PlanFile, Option<Vec<String>>), CliError> {
    let label = path.display().to_string();
    let text = std::fs::read_to_string(path).map_err(|e| {
        board_err(
            Code::Invalid,
            format!("Cannot read {label}: {}", io_text(&e)),
        )
    })?;
    let invalid = |e: PlanError| board_err(Code::Invalid, e.message_for(&label));
    let plan = parse_plan_file(&text).map_err(invalid)?;
    let check = parse_plan_check(&text).map_err(invalid)?;
    Ok((plan, check))
}

/// The plan file's optional `title` (`parse_plan_title`); `None` when it cannot be read.
fn plan_title(path: &Path) -> Option<String> {
    parse_plan_title(&std::fs::read_to_string(path).ok()?)
}

/// An io error by its kind (`entity not found`): the same words on every platform, where the
/// OS text and code are not.
fn io_text(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::NotFound => "no such file".to_owned(),
        k => k.to_string(),
    }
}

/// The JS `Number(s)` of a `--timeout` value, as milliseconds.
fn parse_ms(s: &str) -> Option<f64> {
    let t = s.trim();
    let v = if t.is_empty() {
        0.0
    } else if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        u64::from_str_radix(h, 16).ok()? as f64
    } else if t.chars().all(|c| c.is_ascii_digit() || "+-.eE".contains(c)) {
        t.parse::<f64>().ok()?
    } else {
        return None;
    };
    (v.is_finite() && v > 0.0).then_some(v)
}

/// The remote a board was pushed to: TS `remoteOf` (a `url` and a `boardId`).
fn remote_of(b: &crate::service::Board) -> Option<(String, String, Option<bool>)> {
    let r = b.remote.as_ref()?;
    let url = r.get("url")?.as_str()?.to_owned();
    let id = r.get("boardId")?.as_str()?.to_owned();
    Some((url, id, r.get("started").and_then(Value::as_bool)))
}

/// One related hit, in the Node field order with JS numbers.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HitOut<'a> {
    task_id: &'a str,
    status: &'a str,
    score: JsNum,
    strength: thrust_core::related::Strength,
    signals: SignalsOut,
    shas: &'a [String],
}

#[derive(Serialize)]
struct SignalsOut {
    text: Option<JsNum>,
    paths: Option<JsNum>,
    symbols: Option<JsNum>,
}

impl<'a> From<&'a RelatedHit> for HitOut<'a> {
    fn from(h: &'a RelatedHit) -> Self {
        HitOut {
            task_id: &h.task_id,
            status: h.status.as_str(),
            score: JsNum(h.score),
            strength: h.strength,
            signals: SignalsOut {
                text: h.signals.text.map(JsNum),
                paths: h.signals.paths.map(JsNum),
                symbols: h.signals.symbols.map(JsNum),
            },
            shas: &h.shas,
        }
    }
}

fn js_num_text(f: f64) -> String {
    serde_json::to_string(&JsNum(f)).expect("numbers serialize")
}

/// One hit as a line; the title and scope are another session's text, so it goes inside the
/// untrusted block.
fn hit_line(h: &RelatedHit, t: &Task) -> String {
    let title = output::slice_utf16(&output::collapse(&t.title), 120).to_owned();
    let scope: Vec<&str> = t.write_scope.iter().take(3).map(String::as_str).collect();
    format!(
        "{} [{}, {} {}] {} (scope {})",
        t.id,
        h.status.as_str(),
        strength_str(h.strength),
        js_num_text(h.score),
        title,
        scope.join(", ")
    )
}

/// A memory item as a line; its title is another session's text, so it goes in the block.
fn memory_line(i: &MemoryItem) -> String {
    format!("{} ({}, {})", i.id, i.kind.as_str(), i.status.as_str())
}

fn strength_str(s: thrust_core::related::Strength) -> &'static str {
    match s {
        thrust_core::related::Strength::Weak => "weak",
        thrust_core::related::Strength::Strong => "strong",
    }
}

/// One line per replan op, naming tasks by key. Titles come from the caller's own plan file.
fn describe_ops(ops: &[EditOp], key_of: &dyn Fn(&str) -> String) -> Vec<String> {
    let mut out = Vec::new();
    for op in ops {
        match op {
            EditOp::Add { tasks } => {
                for t in tasks {
                    out.push(format!("add {}: {}", t.key, clean(&t.title, 200)));
                }
            }
            EditOp::Remove { task_id } => out.push(format!("remove {}", key_of(task_id))),
            EditOp::Scope {
                task_id,
                write_scope,
            } => {
                let s: Vec<String> = write_scope.iter().map(|s| clean(s, 200)).collect();
                out.push(format!("scope {}: {}", key_of(task_id), s.join(", ")));
            }
            EditOp::Update(u) => {
                let mut f = Vec::new();
                if u.title.is_some() {
                    f.push("title");
                }
                if u.acceptance.is_some() {
                    f.push("acceptance");
                }
                if u.depends_on.is_some() {
                    f.push("dependsOn");
                }
                out.push(format!("update {}: {}", key_of(&u.task_id), f.join(", ")));
            }
        }
    }
    out
}

/// `merge run`'s text: one line per item, reasons (git output, paths) in the untrusted block.
fn merge_report_text(r: &crate::service::merge::runner::DrainReport) -> String {
    let mut lines = Vec::new();
    for x in &r.recovered {
        lines.push(format!(
            "recovered {}: {}{}",
            x.task_id,
            if x.landed { "landed" } else { "re-queued" },
            if x.aborted_rebase {
                " (rebase aborted)"
            } else {
                ""
            }
        ));
    }
    for i in &r.items {
        let fix = i
            .fix_task
            .as_deref()
            .map(|f| format!(" -> fix task {f}"))
            .unwrap_or_default();
        lines.push(format!("{}  {}{fix}", i.task_id, i.state));
    }
    for p in &r.paused {
        lines.push(format!(
            "board {} paused: base red at {}",
            p.board_id, p.target_sha
        ));
    }
    for b in &r.board_paused {
        lines.push(format!(
            "board {b} is paused: its merges wait for board resume"
        ));
    }
    if r.items.is_empty()
        && r.recovered.is_empty()
        && r.paused.is_empty()
        && r.board_paused.is_empty()
    {
        lines.push("merge queue: nothing queued".to_owned());
    }
    let reasons: Vec<String> = r
        .items
        .iter()
        .filter_map(|i| i.reason.as_ref().map(|why| format!("{}: {why}", i.task_id)))
        .chain(r.stopped.iter().map(|s| format!("stopped: {s}")))
        .collect();
    let block = untrusted(&reasons, output::Cap::ALL);
    if !block.is_empty() {
        lines.push(block);
    }
    lines.join("\n")
}

/// One process's command context: the cwd, its repo (looked up once) and the store (opened on
/// first use, as TS does, so `plan check` never touches the DB).
struct Cx {
    cwd: PathBuf,
    repo: OnceCell<Option<RepoId>>,
    store: OnceCell<Store>,
    a: Args,
}

impl Cx {
    fn new(cwd: PathBuf) -> Cx {
        Cx {
            cwd,
            repo: OnceCell::new(),
            store: OnceCell::new(),
            a: Args::default(),
        }
    }

    fn repo(&self) -> Result<Option<&RepoId>, CliError> {
        if self.repo.get().is_none() {
            let r = thrust_git::repo_key(&self.cwd)
                .map_err(|e| board_err(Code::Unavailable, e.to_string()))?;
            let _ = self.repo.set(r);
        }
        Ok(self.repo.get().and_then(Option::as_ref))
    }

    fn need_repo(&self) -> Result<&RepoId, CliError> {
        self.repo()?
            .ok_or_else(|| usage("not inside a git repository"))
    }

    fn repo_key(&self) -> Result<Option<String>, CliError> {
        Ok(self.repo()?.map(|r| r.key.clone()))
    }

    /// The repo's `core.ignorecase`; outside a repo, the platform's usual filesystem.
    fn fold_case(&self) -> bool {
        match self.repo() {
            Ok(Some(r)) => r.fold_case,
            _ => cfg!(any(windows, target_os = "macos")),
        }
    }

    fn store(&self) -> Result<&Store, CliError> {
        if self.store.get().is_none() {
            let mut s = Store::open(&db_path(), OpenMode::ReadWrite)?;
            clock::install(&mut s);
            let _ = self.store.set(s);
        }
        Ok(self.store.get().expect("just opened"))
    }

    fn svc(&self) -> Result<Service<'_>, CliError> {
        let fold = self.fold_case();
        let parse = |key| {
            self.a
                .value(key)
                .map(|v| {
                    thrust_core::executor::Executor::parse(v)
                        .ok_or_else(|| usage(format!("--{key} must be claude or codex")))
                })
                .transpose()
        };
        Ok(Service::new(self.store()?, fold).with_routing(parse("provider")?, parse("executor")?))
    }

    fn session(&self) -> Result<String, CliError> {
        self.a
            .nonempty("session")
            .map(str::to_owned)
            .ok_or_else(|| usage("--session <id> is required"))
    }

    /// `--board`, else the repo's open board, else its newest one.
    fn board_id(&self, svc: &Service<'_>) -> Result<String, CliError> {
        if let Some(id) = self.a.nonempty("board") {
            return Ok(svc.resolve_board("", Some(id))?.id);
        }
        let key = self.need_repo()?.key.clone();
        Ok(svc.resolve_board(&key, None)?.id)
    }

    fn dispatch(&mut self, argv: &[String]) -> Out {
        self.a = Args::parse(argv)?;
        let e = Emit {
            json: self.a.has("json"),
        };
        let group = self.a.pos.first().cloned().unwrap_or_default();
        let cmd = self.a.pos.get(1).cloned().unwrap_or_default();
        // `check <kind>` and `check output` are task actions; `task scope-request` spells its
        // action `task.scope_request`.
        let action_name = match group.as_str() {
            "check" if cmd == "output" => BoardAction::TaskCheckOutput.as_str().to_owned(),
            "check" => BoardAction::TaskCheck.as_str().to_owned(),
            _ => format!("{group}.{}", cmd.replace('-', "_")),
        };
        if group == "handoff" {
            let svc = self.svc()?;
            let board = self.board_id(&svc)?;
            if cmd == "answer" {
                if self.a.has("session")
                    || std::env::var_os("THRUST_HEADLESS").is_some()
                    || std::env::var_os("THRUST_SESSION").is_some()
                {
                    return Err(usage("only a user can answer a handoff"));
                }
                let id = self
                    .a
                    .need(2, "handoff id")?
                    .parse()
                    .map_err(|_| usage("expected numeric handoff id"))?;
                let accept = match self.a.need(3, "accept or decline")? {
                    "accept" => true,
                    "decline" => false,
                    _ => return Err(usage("expected accept or decline")),
                };
                svc.answer_handoff(&board, id, accept)?;
            } else if cmd != "list" {
                return Err(usage("expected handoff list or answer"));
            }
            let pauses = svc.pauses(&board)?;
            return e.ok(&pauses, || handoff_lines(&pauses));
        }
        if group == "ui" && cmd == "watch" {
            return self.watch();
        }
        if group == "ui" {
            return self.ui(&cmd);
        }
        if action_name == "board.map" {
            return self.board_map(&e);
        }
        if action_name == "board.replay" {
            return self.board_replay(&e);
        }
        if action_name == "db.check" {
            return dbcheck::cmd(&e, &db_path());
        }
        if action_name == "doctor." {
            return doctor::cmd(&e, &self.cwd, &db_path());
        }
        if action_name == "gate.refusals" {
            return gate_refusals(&e, &db_path(), self.a.nonempty("since"));
        }
        if group == "gate" {
            return self.gate(&e, &cmd);
        }
        if action_name == "stats.export" {
            return self.stats_export(&e);
        }
        if group == "tune" {
            return self.tune(&e, &cmd);
        }
        // Reads of the learning tables; none creates the DB.
        if group == "log" {
            return self.log(&e);
        }
        if group == "loop" {
            return self.loop_cmd(&e);
        }
        if group == "explore" {
            return self.explore(&e);
        }
        if group == "study" {
            return self.study(&e);
        }
        if action_name == "failures.ls" {
            return self.failures_ls(&e);
        }
        if action_name == "plan.recall" {
            return self.plan_recall(&e);
        }
        if action_name == "structure.check" {
            return self.structure_check(&e);
        }
        // A read of a plan file and a file list; the DB only caches the architecture map.
        if action_name == "plan.score" {
            return self.plan_score(&e);
        }
        // Before the role gate: neither opens the board DB, even with --session.
        if group == "setup" {
            return self.setup(&e);
        }
        if group == "skill" {
            return self.skill(&e, &cmd);
        }
        let Ok(action) = BoardAction::from_str(&action_name) else {
            return Err(usage(if self.a.pos.is_empty() {
                "no command".to_owned()
            } else {
                format!("unknown command: {}", self.a.pos.join(" "))
            }));
        };
        // Advisory: the gate runs only when the caller says who it is. `plan check` never
        // needs the DB. `board create --parent` is checked by its service: the holder of the
        // parent task (a worker) or the parent board's planner.
        let nested_create = action == BoardAction::BoardCreate && self.a.value("parent").is_some();
        if let Some(sid) = self.a.nonempty("session")
            && action != BoardAction::PlanCheck
            && !nested_create
        {
            let key = self.repo_key()?;
            let role = self.svc()?.role_of(sid, key.as_deref())?;
            // A check names its task with `--task`, else runs for the one task the session holds.
            let target = match action {
                BoardAction::TaskCheck => {
                    self.a.nonempty("task").or(match role.own_tasks.as_slice() {
                        [one] => Some(one.as_str()),
                        _ => None,
                    })
                }
                // Without an id a finding is the held task's, so it is checked as that task's.
                BoardAction::MemoryPropose
                    if self.a.pos.get(2).is_none_or(String::is_empty)
                        && role.own_tasks.len() == 1 =>
                {
                    Some(role.own_tasks[0].as_str())
                }
                _ => self
                    .a
                    .pos
                    .get(2)
                    .map(String::as_str)
                    .filter(|s| !s.is_empty()),
            };
            authorize(&role, action, target)?;
        }
        use BoardAction as A;
        match action {
            A::PlanCheck => self.plan_check(&e),
            A::BoardCreate => self.board_create(&e),
            A::BoardList => self.board_list(&e),
            A::BoardStart => self.board_start(&e),
            A::BoardPause => self.lifecycle(&e, |s, id| s.pause(id)),
            A::BoardResume => self.lifecycle(&e, |s, id| s.resume(id)),
            A::BoardCancel => self.lifecycle(&e, |s, id| s.cancel(id)),
            A::BoardShow => self.board_show(&e),
            A::BoardPush => self.board_push(&e),
            A::BoardEdit => self.board_edit(&e),
            A::BoardReplan => self.board_replan(&e),
            A::BoardContext => self.board_context(&e),
            A::BoardIntent => self.board_intent(&e),
            A::BoardReport => self.board_report(&e),
            A::BoardWait => self.board_wait(&e),
            A::TaskShow => self.task_show(&e),
            A::TaskClaim => self.task_claim(&e),
            A::TaskRelease => {
                let sid = self.session()?;
                let id = self.a.need(2, "task id")?.to_owned();
                let t = self.svc()?.release(&id, &sid)?;
                e.ok(&t, || task_line(&t))
            }
            A::TaskDone => self.task_done(&e),
            A::TaskStart => self.task_start(&e),
            A::TaskNote | A::TaskAmend => {
                let sid = self.session()?;
                let id = self.a.need(2, "task id")?.to_owned();
                let text = self.a.rest(3);
                let note = action == A::TaskNote;
                if text.is_empty() {
                    return Err(usage(if note {
                        "missing note text"
                    } else {
                        "missing amend text"
                    }));
                }
                let svc = self.svc()?;
                let t = if note {
                    svc.note(&id, &sid, &text)?
                } else {
                    svc.amend(&id, &sid, &text)?
                };
                e.ok(&t, || task_line(&t))
            }
            A::TaskVerify => self.task_verify(&e),
            A::TaskRetry | A::TaskCancel => {
                let id = self.a.need(2, "task id")?.to_owned();
                let svc = self.svc()?;
                let t = if action == A::TaskRetry {
                    svc.retry(&id)?
                } else {
                    svc.cancel_task(&id)?
                };
                e.ok(&t, || task_line(&t))
            }
            A::TaskAdd => self.task_add(&e),
            A::TaskRelated => self.task_related(&e),
            A::TaskUpdate => self.task_update(&e),
            A::TaskPropose => self.task_propose(&e),
            A::TaskProposals => self.task_proposals(&e),
            A::TaskAccept => self.task_accept(&e),
            A::TaskDismiss => self.task_dismiss(&e),
            A::TaskRm => {
                let id = self.a.need(2, "task id")?.to_owned();
                let svc = self.svc()?;
                let bid = self.task_board(&svc, &id)?;
                let v = svc.edit(&bid, &[EditOp::Remove { task_id: id }])?;
                e.ok(&v, || summary(&v))
            }
            A::TaskBlock => {
                let id = self.a.need(2, "task id")?.to_owned();
                let reason = self.a.rest(3);
                if reason.is_empty() {
                    return Err(usage("missing reason"));
                }
                let svc = self.svc()?;
                let until = self.a.value("until");
                let t = match until {
                    // A worker of `thrust run`: the runner tells its block from a person's.
                    _ if std::env::var_os("THRUST_HEADLESS").is_some_and(|v| !v.is_empty()) => {
                        svc.block_by_worker(&id, &reason, until)?
                    }
                    Some(until) => svc.block_until(&id, &reason, until)?,
                    None => svc.block(&id, &reason)?,
                };
                e.ok(&t, || task_line(&t))
            }
            A::MergeRun => self.merge_run(&e),
            A::MergeCheck => self.merge_check(&e),
            A::MergeStatus => self.merge_status(&e),
            A::MergeApprove => {
                let id = self.a.need(2, "task id")?.to_owned();
                let svc = self.svc()?;
                self.person_for(&svc, &id, "approve work of the loop", "approve")?;
                let it = crate::service::merge::approve(&svc, &id)?;
                e.ok(&it, || {
                    format!("{} re-queued for the merge gate", it.task_id)
                })
            }
            A::MergeReject => {
                let id = self.a.need(2, "task id")?.to_owned();
                let reason = self.a.rest(3);
                if reason.is_empty() {
                    return Err(usage("missing reason"));
                }
                let svc = self.svc()?;
                self.person_for(&svc, &id, "reject work of the loop", "reject")?;
                let it = crate::service::merge::reject(&svc, &id, &reason)?;
                e.ok(&it, || format!("{} rejected; its task failed", it.task_id))
            }
            A::MemoryPropose => self.memory_propose(&e),
            A::MemoryLs => self.memory_ls(&e),
            A::MemoryShow => self.memory_show(&e),
            A::MemoryReject => {
                let id = self.a.need(2, "memory id")?.to_owned();
                let reason = self.a.rest(3);
                let item = self
                    .svc()?
                    .memory_reject(&id, Some(reason.as_str()).filter(|r| !r.is_empty()))?;
                e.ok(&item, || format!("rejected {}", memory_line(&item)))
            }
            A::MemoryRestore => {
                let id = self.a.need(2, "memory id")?.to_owned();
                let item = crate::service::restore_at_head(&self.svc()?, &id)?;
                e.ok(&item, || format!("restored {}", memory_line(&item)))
            }
            A::MemoryApprove => {
                let id = self.a.need(2, "memory id")?.to_owned();
                self.person("approve a finding for every later session", "approve")?;
                let item = crate::service::approve_at_head(&self.svc()?, &id)?;
                e.ok(&item, || match &item.status_reason {
                    Some(why) => format!("not approved, {why}: {}", memory_line(&item)),
                    None => format!("approved {}", memory_line(&item)),
                })
            }
            A::MsgSend => self.msg_send(&e),
            A::MsgInbox => self.msg_inbox(&e),
            A::MapArch => self.map_arch(&e),
            A::PlanLint => self.plan_lint(&e),
            A::PlanRepair => self.plan_repair(&e),
            A::PlanRoute => self.plan_route(&e),
            A::PlanPrompt => self.plan_prompt(&e),
            A::PlanApply => self.plan_apply(&e),
            A::PlanScaffold => self.plan_scaffold(&e),
            A::PlanReeval => self.plan_reeval(&e),
            A::PlanSubplan => self.plan_subplan(&e),
            A::PlanBacktest => self.plan_backtest(&e),
            A::DecisionRaise => self.decision_raise(&e),
            A::DecisionAnswer => self.decision_answer(&e),
            A::DecisionLs => self.decision_ls(&e),
            A::TaskCheck => self.check(&e),
            A::TaskCheckOutput => self.check_output(&e),
            A::TaskScopeRequest => self.task_scope_request(&e),
            A::TaskJoin => self.task_join(&e),
            A::TaskSiblingDiff => self.task_sibling_diff(&e),
        }
    }

    fn lifecycle(
        &self,
        e: &Emit,
        f: impl Fn(&Service<'_>, &str) -> crate::service::Result<BoardView>,
    ) -> Out {
        let svc = self.svc()?;
        let id = self.board_id(&svc)?;
        let v = f(&svc, &id)?;
        e.ok(&v, || summary(&v))
    }

    /// The board a task id names, else the usual resolution.
    fn task_board(&self, svc: &Service<'_>, id: &str) -> Result<String, CliError> {
        match svc.get_task(id)? {
            Some(t) => Ok(t.board_id),
            None => self.board_id(svc),
        }
    }

    fn plan_check(&self, e: &Emit) -> Out {
        let file = resolve(&self.cwd, self.a.need(2, "plan file")?);
        let plan = load_plan(&file)?;
        let r = check_plan(&plan.tasks, self.fold_case());
        let code = if r.ok { 0 } else { 1 };
        e.with(
            &r,
            || {
                if r.ok {
                    let waves = r.waves.as_ref().map_or(0, Vec::len);
                    format!("plan ok: {} tasks in {waves} waves", plan.tasks.len())
                } else {
                    let lines: Vec<String> = r
                        .problems
                        .iter()
                        .map(|p| format!("  {}: {}", problem_code(p), p.message))
                        .collect();
                    format!("plan invalid:\n{}", lines.join("\n"))
                }
            },
            code,
        )
    }

    fn board_create(&self, e: &Emit) -> Out {
        let repo = self.need_repo()?.clone();
        let file = resolve(&self.cwd, self.a.need(2, "plan file")?);
        let (plan, check) = load_plan_with_check(&file)?;
        if let Some(parent) = self.a.value("parent") {
            return self.board_create_child(e, &repo, &plan, check.as_deref(), &file, parent);
        }
        // What the flags leave open comes from `.thrust/settings.json`, copied onto the board.
        let main = crate::service::merge::main_worktree(&thrust_git::Git::new(&self.cwd))?;
        let invalid = |e: String| board_err(Code::Invalid, e);
        let settings = RepoSettings::read(&main).map_err(invalid)?;
        let mode = match self.a.value("mode") {
            None => settings
                .mode()
                .map_err(invalid)?
                .unwrap_or(BoardMode::Shared),
            Some(m) => BoardMode::parse(m)
                .ok_or_else(|| usage("--mode must be one of shared, worktree"))?,
        };
        // Worktree mode merges into the branch checked out here unless --target names one.
        let target = match (mode, self.a.value("target")) {
            (BoardMode::Worktree, None) => Some(
                crate::service::merge::current_branch(&self.cwd).ok_or_else(|| {
                    board_err(
                        Code::Invalid,
                        "HEAD is detached here; pass --target <branch> for the merge target",
                    )
                })?,
            ),
            (_, t) => t.map(str::to_owned),
        };
        let approval = self.a.value("approval");
        let mut defaults = settings
            .board_defaults(mode == BoardMode::Worktree && approval.is_none())
            .map_err(invalid)?;
        if let Some(a) = approval {
            defaults.approval = match a {
                "auto" if mode == BoardMode::Worktree => Some("auto"),
                "manual" if mode == BoardMode::Worktree => Some("manual"),
                _ => return Err(usage("--approval auto|manual needs --mode worktree")),
            };
        }
        let svc = self.svc()?;
        let title = self
            .a
            .value("title")
            .map(str::to_owned)
            .or_else(|| plan_title(&file));
        let v = svc.create_board_with_check(
            &repo,
            &plan,
            check.as_deref(),
            title.as_deref(),
            &file_name(&file),
            mode,
            target.as_deref(),
            self.a.nonempty("session"),
            &defaults,
        )?;
        e.ok(&v, || summary(&v))
    }

    /// `board create <plan> --parent <taskId>`: mode, target and approval come from the parent
    /// board, so the flags that set them are refused.
    fn board_create_child(
        &self,
        e: &Emit,
        repo: &RepoId,
        plan: &PlanFile,
        check: Option<&[String]>,
        file: &Path,
        parent: &str,
    ) -> Out {
        if ["mode", "target", "approval"]
            .iter()
            .any(|f| self.a.value(f).is_some())
        {
            return Err(usage(
                "--parent inherits the parent board's mode, target and approval; drop --mode, \
                 --target and --approval",
            ));
        }
        let sid = self.session()?;
        let svc = self.svc()?;
        let title = self
            .a
            .value("title")
            .map(str::to_owned)
            .or_else(|| plan_title(file));
        let v =
            svc.create_child_board(repo, plan, title.as_deref(), &file_name(file), parent, &sid)?;
        if check.is_some() {
            svc.set_board_check(&v.board.id, check)?;
        }
        let nest = svc.nesting(&v.board.id)?;
        e.ok(&NestedView::new(&v, &nest), || nested_summary(&v, &nest))
    }

    fn board_list(&self, e: &Emit) -> Out {
        let svc = self.svc()?;
        let repo = if self.a.has("all") {
            None
        } else {
            Some(self.need_repo()?.key.clone())
        };
        let rows = svc.list(repo.as_deref())?;
        e.ok(&rows, || {
            if rows.is_empty() {
                return "no boards".to_owned();
            }
            // Titles are session text: they go in the block, ids and statuses stay outside.
            let mut lines: Vec<String> = rows
                .iter()
                .map(|b| format!("{}  {}", b.id, b.status.as_str()))
                .collect();
            let items: Vec<String> = rows
                .iter()
                .map(|b| format!("{}: {}", b.id, b.title))
                .collect();
            lines.push(untrusted(&items, Cap::ALL));
            lines.join("\n")
        })
    }

    fn board_show(&self, e: &Emit) -> Out {
        let svc = self.svc()?;
        let id = self.board_id(&svc)?;
        let mut v = svc.show(&id)?;
        let Some((url, rid, _)) = remote_of(&v.board) else {
            // A local board: blocks whose `--until` condition now holds are released first.
            if !svc.release_satisfied(&id)?.is_empty() {
                v = svc.show(&id)?;
            }
            let open = svc.proposals(&id, Some(ProposalStatus::Proposed))?.len();
            let until = svc.unblock_conditions(&id)?;
            let nest = svc.nesting(&id)?;
            let pauses = svc.pauses(&id)?;
            svc.annotate_routing(&mut v, &pauses)?;
            let mut view = NestedView::new(&v, &nest);
            view.usage_pauses = &pauses;
            return e.ok(&view, || {
                let mut text = output::summary_routing(&v, open, &until, &pauses);
                if !pauses.is_empty() {
                    text.push_str(&format!("\n{}", handoff_lines(&pauses)));
                }
                match nest_line(&nest) {
                    Some(line) => format!("{text}\n{line}"),
                    None => text,
                }
            });
        };
        // The server is optional for `show`: an unreachable one only costs the remote section.
        let (results, extra) = match remote::results(&url, &rid) {
            Ok(r) => {
                let text = remote::format_results(&r);
                (r, text)
            }
            Err(why) => (
                Value::Null,
                // The server's error text is not ours: one escaped line, capped.
                format!(
                    "(remote {url} board {rid}: results unavailable: {})",
                    clean(&why, 200)
                ),
            ),
        };
        let value = ShowOut {
            view: &v,
            remote_results: results,
        };
        e.ok(&value, || format!("{}\n{extra}", summary(&v)))
    }

    fn board_push(&self, e: &Emit) -> Out {
        let svc = self.svc()?;
        let id = self.board_id(&svc)?;
        let base = self
            .a
            .value("api")
            .map(str::to_owned)
            .or_else(|| std::env::var("THRUST_URL").ok())
            .unwrap_or_else(|| remote::DEFAULT_API.to_owned());
        let r = remote::push(&svc, &id, &base, self.a.has("plan-only"))?;
        e.ok(&r, || {
            format!(
                "pushed to {} as {}{}",
                r.url,
                r.remote_board_id,
                if r.started {
                    "; local claims are closed, manage it on the server"
                } else {
                    " (not started)"
                }
            )
        })
    }

    fn board_edit(&self, e: &Emit) -> Out {
        let file = resolve(&self.cwd, self.a.need(2, "ops file")?);
        let ops: Value = std::fs::read_to_string(&file)
            .map_err(|err| io_text(&err))
            .and_then(|t| serde_json::from_str(&t).map_err(|err| err.to_string()))
            .map_err(|why| usage(format!("cannot read {}: {why}", file.display())))?;
        if !ops.is_array() {
            return Err(usage("ops file must hold a JSON array"));
        }
        let parsed = parse_edit_ops_value(&ops).map_err(BoardError::from)?;
        let svc = self.svc()?;
        let id = self.board_id(&svc)?;
        let v = svc.edit(&id, &parsed)?;
        e.ok(&v, || summary(&v))
    }

    fn board_replan(&self, e: &Emit) -> Out {
        let plan = load_plan(&resolve(&self.cwd, self.a.need(2, "plan file")?))?;
        let svc = self.svc()?;
        let bid = self.board_id(&svc)?;
        let before = svc.show(&bid)?;
        let dry = self.a.has("dry-run");
        let r = svc.replan(&bid, &plan.tasks_with_rules(), dry)?;
        let key_of = |id: &str| {
            before
                .tasks
                .iter()
                .find(|t| t.id == id)
                .map_or_else(|| id.to_owned(), |t| t.key.clone())
        };
        let mut lines = describe_ops(&r.diff.ops, &key_of);
        for n in &r.diff.not_in_plan {
            lines.push(format!(
                "not in the plan, left alone ({}): {}",
                n.status.as_str(),
                n.key.as_deref().unwrap_or(&n.id)
            ));
        }
        for u in &r.diff.unmatched {
            lines.push(format!("no plan key, left alone: {u}"));
        }
        let value = ReplanOut {
            dry_run: dry,
            ops: &r.diff.ops,
            not_in_plan: r
                .diff
                .not_in_plan
                .iter()
                .map(|n| NotInPlanOut {
                    id: &n.id,
                    key: n.key.as_deref(),
                    status: n.status.as_str(),
                })
                .collect(),
            unmatched: &r.diff.unmatched,
            board: r.board.as_ref(),
        };
        e.ok(&value, || {
            let mut out = vec![if dry {
                "replan (dry run, nothing changed):".to_owned()
            } else {
                "replan:".to_owned()
            }];
            if lines.is_empty() {
                out.push("  no changes".to_owned());
            }
            out.extend(lines.iter().map(|l| format!("  {l}")));
            out.join("\n")
        })
    }

    fn board_context(&self, e: &Emit) -> Out {
        let sid = self.session()?;
        let svc = self.svc()?;
        let key = self.repo_key()?;
        let role = svc.role_of(&sid, key.as_deref())?;
        let views = match &key {
            Some(k) => svc.open_boards(k)?,
            None => Vec::new(),
        };
        let modes = allowed_modes(&role, &mode_state(&views, &role.own_tasks));
        let nests: Vec<Nesting> = views
            .iter()
            .map(|v| svc.nesting(&v.board.id))
            .collect::<Result<_, _>>()?;
        let boards: Vec<ContextBoard<'_>> = views
            .iter()
            .zip(&nests)
            .map(|(v, n)| ContextBoard {
                id: &v.board.id,
                title: &v.board.title,
                status: v.board.status.as_str(),
                parent_task_id: n.parent_task_id.as_deref(),
                depth: n.depth,
                counts: v.counts,
                backend: if v.board.managed_on().is_some() {
                    "server"
                } else {
                    "lite"
                },
                remote: remote_of(&v.board).and(v.board.remote.as_ref()),
            })
            .collect();
        let bound = role.own_tasks.first().cloned();
        let value = ContextOut {
            repo_key: key.clone(),
            session: ContextSession {
                id: sid.clone(),
                role: role.role,
                bound_task_id: bound.clone(),
            },
            boards,
            held: role.own_tasks.clone(),
            allowed_modes: modes.clone(),
        };
        e.ok(&value, || {
            let role_name = match role.role {
                crate::service::Role::Planner => "planner",
                crate::service::Role::Worker => "worker",
            };
            let mut lines = vec![format!(
                "session {sid}: {role_name}{}",
                bound.map(|b| format!(", bound to {b}")).unwrap_or_default()
            )];
            let held = role.own_tasks.join(", ");
            lines.push(format!(
                "held: {}",
                if held.is_empty() { "none" } else { &held }
            ));
            let modes: Vec<&str> = modes.iter().map(|m| m.as_str()).collect();
            lines.push(format!("modes: {}", modes.join(", ")));
            for v in &views {
                lines.push(format!(
                    "{}  {}  {}  {}",
                    v.board.id,
                    v.board.status.as_str(),
                    if v.board.managed_on().is_some() {
                        "server"
                    } else {
                        "lite"
                    },
                    output::counts_line(&v.counts)
                ));
            }
            let items: Vec<String> = views
                .iter()
                .map(|v| format!("{}: {}", v.board.id, v.board.title))
                .collect();
            let block = untrusted(&items, Cap::ALL);
            if !block.is_empty() {
                lines.push(block);
            }
            lines.join("\n")
        })
    }

    fn board_intent(&self, e: &Emit) -> Out {
        let sid = self.session()?;
        let explicit = self.a.has("explicit");
        if explicit == self.a.has("inferred") {
            return Err(usage("pass exactly one of --explicit or --inferred"));
        }
        let mode = self
            .a
            .value("mode")
            .and_then(RouteMode::parse)
            .ok_or_else(|| {
                let all: Vec<&str> = RouteMode::ALL.iter().map(|m| m.as_str()).collect();
                usage(format!("--mode must be one of {}", all.join(", ")))
            })?;
        let svc = self.svc()?;
        let key = self.repo_key()?;
        let current = match &key {
            Some(k) => svc.board_for_repo(k)?.map(|v| v.board.id),
            None => None,
        };
        let bid = self.a.value("board").map(str::to_owned).or(current);
        let seq = svc.record_intent(
            &sid,
            mode.as_str(),
            explicit,
            bid.as_deref(),
            key.as_deref(),
        )?;
        e.ok(
            &IntentOut {
                seq,
                mode: mode.as_str(),
                explicit,
            },
            || format!("intent {} recorded (event {seq})", mode.as_str()),
        )
    }

    fn task_show(&self, e: &Emit) -> Out {
        let id = self.a.need(2, "task id")?;
        let svc = self.svc()?;
        let task = svc
            .get_task(id)?
            .ok_or_else(|| board_err(Code::NotFound, format!("no task {id}")))?;
        let board = svc.get_board(&task.board_id)?;
        let value = task_detail(&task, board.as_ref());
        e.ok(&value, || {
            let details = [
                task.acceptance.clone(),
                format!("Write scope: {}", task.write_scope.join(", ")),
            ];
            format!("{}\n{}", task_line(&task), untrusted(&details, Cap::ALL))
        })
    }

    fn task_claim(&self, e: &Emit) -> Out {
        let sid = self.session()?;
        let svc = self.svc()?;
        let task_id = self
            .a
            .pos
            .get(2)
            .map(String::as_str)
            .filter(|s| !s.is_empty());
        // A task id names its board: with several open boards in the repo it need not be the
        // first-ranked one. Only a board of this repo counts; `--board` still wins.
        let own_board = match (self.a.nonempty("board"), task_id) {
            (None, Some(id)) => match (svc.get_task(id)?, self.repo()?) {
                (Some(t), Some(r)) => svc
                    .list(Some(&r.key))?
                    .iter()
                    .any(|b| b.id == t.board_id)
                    .then_some(t.board_id),
                _ => None,
            },
            _ => None,
        };
        let bid = match own_board {
            Some(b) => b,
            None => self.board_id(&svc)?,
        };
        let t = svc.claim(&bid, &sid, task_id, self.a.nonempty("agent"))?;
        match &t {
            Some(t) => {
                // Worktree mode: `task done` from this checkout is refused; work in a task
                // worktree instead (`task start` injects the memory there).
                let board = svc.get_board(&t.board_id)?;
                let worktree = board
                    .as_ref()
                    .is_some_and(|b| b.mode == BoardMode::Worktree);
                let items = if worktree {
                    Vec::new()
                } else {
                    let dir = self.repo().ok().flatten().map(|r| r.toplevel.clone());
                    dir.map(|d| self.memory_for(&svc, &d, t))
                        .unwrap_or_default()
                };
                let mut json = task_detail(t, board.as_ref());
                if !items.is_empty() {
                    json["memory"] = serde_json::to_value(&items).expect("memory serializes");
                }
                e.ok(&json, || {
                    let mut text = format!("claimed {}", task_line(t));
                    if worktree {
                        text = format!(
                            "{text}\nthis board runs in worktree mode: run `thrust task start {}` and work in the printed worktree",
                            t.id
                        );
                    }
                    let block = crate::service::memory_block(&items);
                    if !block.is_empty() {
                        text = format!("{text}\n{block}");
                    }
                    text
                })
            }
            None => e.with(&Value::Null, || "nothing to claim".to_owned(), 1),
        }
    }

    /// Repo memory for a task that was just claimed or started. The claim has committed, so a
    /// failure here injects nothing and is logged instead of failing the command.
    fn memory_for(&self, svc: &Service<'_>, dir: &Path, t: &Task) -> Vec<MemoryItem> {
        match crate::service::memory_for_task(svc, &Git::new(dir), t) {
            Ok(items) => items,
            Err(err) => {
                crate::hooks::log_error(&db_path(), "memory", &err.to_string());
                Vec::new()
            }
        }
    }

    fn memory_propose(&self, e: &Emit) -> Out {
        let sid = self.session()?;
        let svc = self.svc()?;
        let repo = self.repo_key()?;
        // Without an id: the task the session holds, else a finding of the session itself.
        let task_id = match self.a.pos.get(2).filter(|s| !s.is_empty()) {
            Some(id) => Some(id.to_owned()),
            None => match svc.role_of(&sid, repo.as_deref())?.own_tasks.as_slice() {
                [] => None,
                [one] => Some(one.to_owned()),
                _ => return Err(usage("task id is required: you hold more than one task")),
            },
        };
        let kind = self
            .a
            .nonempty("kind")
            .ok_or_else(|| usage("--kind fact|convention|interface|gotcha is required"))?;
        let kind = MemoryKind::parse(kind)
            .ok_or_else(|| usage("--kind must be fact, convention, interface or gotcha"))?;
        let title = self
            .a
            .nonempty("title")
            .ok_or_else(|| usage("--title is required"))?
            .to_owned();
        let body = self
            .a
            .nonempty("body")
            .ok_or_else(|| usage("--body is required"))?
            .to_owned();
        let paths = list(self.a.value("paths"));
        if paths.is_empty() {
            return Err(usage("--paths a,b is required"));
        }
        let item = NewMemory {
            kind,
            title,
            body,
            paths,
        };
        let outcome = match task_id {
            Some(id) => svc.memory_propose(&id, &sid, &item)?,
            None => svc.memory_propose_untasked(&self.need_repo()?.key, &sid, &item)?,
        };
        e.ok(&outcome, || {
            let (verb, item) = match &outcome {
                ProposeOutcome::Created { item } => ("proposed", item),
                ProposeOutcome::Reinforced { item } => ("reinforced", item),
            };
            format!("{verb} {}", memory_line(item))
        })
    }

    fn memory_ls(&self, e: &Emit) -> Out {
        if self.a.has("judge") {
            return self.memory_judge(e);
        }
        let status =
            match self.a.nonempty("status") {
                Some(s) => Some(MemoryStatus::parse(s).ok_or_else(|| {
                    usage("--status must be quarantined, active, stale or rejected")
                })?),
                None => None,
            };
        let svc = self.svc()?;
        let board = match self.a.nonempty("board") {
            Some(id) => Some(svc.resolve_board("", Some(id))?.id),
            None => None,
        };
        let repo = self.need_repo()?.key.clone();
        let items = svc.memory_list(&repo, status, board.as_deref())?;
        e.ok(&items, || {
            if items.is_empty() {
                return "no memory items".to_owned();
            }
            let mut lines: Vec<String> = items
                .iter()
                .map(|i| {
                    format!(
                        "{}  {}  {}  reinforced {}",
                        i.id,
                        i.status.as_str(),
                        i.kind.as_str(),
                        i.reinforced
                    )
                })
                .collect();
            let texts: Vec<String> = items
                .iter()
                .map(|i| format!("{}: {} ({})", i.id, i.title, i.paths.join(", ")))
                .collect();
            lines.push(untrusted(&texts, Cap::ALL));
            lines.join("\n")
        })
    }

    /// `memory ls --judge`: the shadow judge's memory dedupe answers and the rule's, scored
    /// against what the planner later accepted or rejected (service/judge.rs).
    fn memory_judge(&self, e: &Emit) -> Out {
        let repo = self.need_repo()?.key.clone();
        let s = self.svc()?.judge_memory_score(&repo)?;
        e.ok(&s, || {
            let pct = |n: usize, d: usize| {
                if d == 0 {
                    "-".to_owned()
                } else {
                    format!("{:.0}%", 100.0 * n as f64 / d as f64)
                }
            };
            format!(
                "judge shadow ({}): {} cases, {} decided, {} pending\n\
                 rule right {}/{} ({}), judge right {}/{} ({}), agree {}/{}, judge failed {}",
                s.subject,
                s.cases,
                s.decided,
                s.pending,
                s.rule_right,
                s.decided,
                pct(s.rule_right, s.decided),
                s.judge_right,
                s.judged,
                pct(s.judge_right, s.judged),
                s.agree,
                s.judged,
                s.judge_failed
            )
        })
    }

    fn memory_show(&self, e: &Emit) -> Out {
        let id = self.a.need(2, "memory id")?.to_owned();
        let item = self.svc()?.memory_get(&id)?;
        e.ok(&item, || {
            let mut texts = vec![
                format!("title: {}", item.title),
                format!("body: {}", item.body),
                format!("paths: {}", item.paths.join(", ")),
                format!("proposed by: {}", item.proposed_by),
            ];
            if let Some(r) = &item.status_reason {
                texts.push(format!("reason: {r}"));
            }
            format!(
                "{} [{}, {}] reinforced {} (task {})\n{}",
                item.id,
                item.status.as_str(),
                item.kind.as_str(),
                item.reinforced,
                item.origin_task_id,
                untrusted(&texts, Cap::ALL)
            )
        })
    }

    fn task_done(&self, e: &Emit) -> Out {
        let sid = self.session()?;
        let id = self.a.need(2, "task id")?.to_owned();
        let svc = self.svc()?;
        let wt = self.task_worktree(&svc, &id, "done")?;
        let t = svc.mark_review(&id, &sid, wt.as_ref())?;
        e.ok(&t, || task_line(&t))
    }

    fn task_join(&self, e: &Emit) -> Out {
        let sid = self.session()?;
        let id = self.a.need(2, "task id")?.to_owned();
        let svc = self.svc()?;
        let wt = self.task_worktree(&svc, &id, "join")?;
        let j = crate::service::merge::join_owed(&svc, &id, &sid, wt.as_ref())?;
        e.ok(&j, || {
            let Some(key) = &j.joined else {
                return "nothing to join: this task owes no other branch".to_owned();
            };
            let mut text = format!("merged the branch of {key} into this one");
            for (head, paths) in [
                ("resolve the conflict markers in:", &j.conflicts),
                (
                    "one side deleted these or they are binary; decide which version to keep:",
                    &j.undecided,
                ),
            ] {
                if !paths.is_empty() {
                    text = format!("{text}\n{head}\n{}", untrusted(paths, Cap::ALL));
                }
            }
            text
        })
    }

    /// The worktree the command runs in, for `task <what>` of task `id`.
    fn task_worktree(
        &self,
        svc: &Service<'_>,
        id: &str,
        what: &str,
    ) -> Result<Option<WorktreeInfo>, CliError> {
        // Recorded so verify runs in this worktree, wherever the verifier stands. A checkout of
        // another repository would make verify run, and pass, on unrelated code.
        let here = self.repo()?.cloned();
        if let Some(t) = svc.get_task(id)?
            && let Some(b) = svc.get_board(&t.board_id)?
            && here.as_ref().map(|h| h.key.as_str()) != Some(b.repo_root.as_str())
        {
            return Err(board_err(
                Code::Conflict,
                format!("run task {what} inside a worktree of this board's repository"),
            ));
        }
        Ok(here.map(|h| {
            let git = Git::new(&h.toplevel);
            let out = |args: &[&str]| {
                git.run(args)
                    .ok()
                    .map(|o| o.text().trim().to_owned())
                    .filter(|s| !s.is_empty())
            };
            WorktreeInfo {
                main: crate::service::merge::is_main_worktree(&h.toplevel),
                worktree: h.toplevel.display().to_string(),
                branch: out(&["rev-parse", "--abbrev-ref", "HEAD"]),
                head: out(&["rev-parse", "HEAD"]),
            }
        }))
    }

    fn task_start(&self, e: &Emit) -> Out {
        let sid = self.session()?;
        let id = self.a.need(2, "task id")?.to_owned();
        let svc = self.svc()?;
        let (t, wt) = svc.start_task(&id, &sid, self.a.nonempty("agent"), &self.cwd)?;
        let items = self.memory_for(&svc, &wt.path, &t);
        let mut json =
            json!({ "task": t, "worktree": wt.path, "branch": wt.branch, "created": wt.created });
        if !items.is_empty() {
            json["memory"] = serde_json::to_value(&items).expect("memory serializes");
        }
        e.ok(&json, || {
            let mut text = format!(
                "started {}\nworktree: {}\nbranch: {}\ncd into the worktree and work there; task done from inside it",
                task_line(&t),
                wt.path.display(),
                wt.branch
            );
            let block = crate::service::memory_block(&items);
            if !block.is_empty() {
                text = format!("{text}\n{block}");
            }
            text
        })
    }

    /// `merge run`: takes the merge lock (a held lock names its holder and exits 0) and drains
    /// the queue: one board with `--board`, else every board in the DB. `--force` also gates the
    /// items of a board a person paused, which the automatic drains leave queued.
    /// `--merged` only records the items a person already merged into the target by hand.
    fn merge_run(&self, e: &Emit) -> Out {
        use crate::service::merge::lock::{Acquire, MergeLock};
        let merged = self.a.has("merged");
        if merged {
            self.person_only("only a user can record hand-merged work")?;
        }
        if merged && self.a.nonempty("board").is_none() {
            return Err(usage("merge run --merged needs --board <id>"));
        }
        let db = db_path();
        let svc = self.svc()?;
        let board = match self.a.nonempty("board") {
            Some(id) => Some(svc.resolve_board("", Some(id))?.id),
            None => None,
        };
        let io = |e: std::io::Error| board_err(Code::Unavailable, format!("merge lock: {e}"));
        let lock = match MergeLock::acquire(&db).map_err(io)? {
            Acquire::Got(l) => l,
            Acquire::Held(h) => {
                let who = h.as_ref().map_or_else(
                    || "another process".to_owned(),
                    |h| format!("pid {} since {}", h.pid, h.started_at),
                );
                return e.ok(&json!({ "running": false, "holder": h }), || {
                    format!("merge run already running ({who}); nothing to do")
                });
            }
        };
        if let (true, Some(id)) = (merged, &board) {
            let r = crate::service::merge::runner::merged::land_merged(&svc, &lock, id)?;
            return e.ok(&r, || merge_report_text(&r));
        }
        let mut o = crate::service::merge::runner::DrainOptions::new(self.a.has("once"));
        o.board = board;
        o.prefetch = true;
        o.force = self.a.has("force");
        let r = crate::service::merge::runner::drain_with(&svc, &lock, o)?;
        e.ok(&r, || merge_report_text(&r))
    }

    /// `merge check`: what the board's merges run before the last one. A person's alone, and
    /// never shown to a worker.
    fn merge_check(&self, e: &Emit) -> Out {
        self.person_only("only a user can choose the merge check")?;
        let Some(id) = self.a.nonempty("board") else {
            return Err(usage("merge check needs --board <id>"));
        };
        let svc = self.svc()?;
        let id = svc.resolve_board("", Some(id))?.id;
        let argv: Option<Vec<String>> = match (self.a.value("related"), self.a.has("full")) {
            (Some(j), false) => Some(
                serde_json::from_str(j)
                    .ok()
                    .filter(|a: &Vec<String>| {
                        a.first().is_some_and(|p| !p.is_empty())
                            && a.iter()
                                .any(|w| w == thrust_core::commands::FILES_PLACEHOLDER)
                    })
                    .ok_or_else(|| {
                        usage("--related takes a JSON array of strings with a \"{files}\" item")
                    })?,
            ),
            (None, true) => None,
            _ => return Err(usage("merge check needs --related <json> or --full")),
        };
        crate::service::merge::set_related_check(&svc, &id, argv.as_deref())?;
        e.ok(&json!({ "related": argv.is_some() }), || {
            if argv.is_some() {
                "merges run the related check; the last one runs the board's verify".to_owned()
            } else {
                "every merge runs the board's verify".to_owned()
            }
        })
    }

    /// Refuses a worker session.
    fn person_only(&self, why: &str) -> std::result::Result<(), CliError> {
        let worker = ["THRUST_HEADLESS", "THRUST_SESSION"]
            .iter()
            .any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()));
        if worker { Err(usage(why)) } else { Ok(()) }
    }

    fn merge_status(&self, e: &Emit) -> Out {
        let svc = self.svc()?;
        let board = match self.a.nonempty("board") {
            Some(id) => Some(svc.resolve_board("", Some(id))?.id),
            None => match self.repo_key()? {
                Some(k) => svc.resolve_board(&k, None).ok().map(|b| b.id),
                None => None,
            },
        };
        let items = crate::service::merge::runner::status(&svc, board.as_deref())?;
        e.ok(&items, || {
            if items.is_empty() {
                return "merge queue: empty".to_owned();
            }
            let mut lines: Vec<String> = items
                .iter()
                .map(|i| format!("{}  {}  attempt {}", i.task_id, i.state, i.attempt))
                .collect();
            let reasons: Vec<String> = items
                .iter()
                .filter_map(|i| i.reason.as_ref().map(|r| format!("{}: {r}", i.task_id)))
                .collect();
            let block = untrusted(&reasons, output::Cap::ALL);
            if !block.is_empty() {
                lines.push(block);
            }
            lines.join("\n")
        })
    }

    fn task_verify(&self, e: &Emit) -> Out {
        let id = self.a.need(2, "task id")?.to_owned();
        let timeout = match self.a.value("timeout") {
            None => DEFAULT_VERIFY_TIMEOUT,
            Some(ms) => parse_ms(ms)
                .map(|ms| Duration::from_secs_f64(ms / 1000.0))
                .ok_or_else(|| usage("--timeout must be a positive number of milliseconds"))?,
        };
        let svc = self.svc()?;
        let explicit = self.a.nonempty("cwd").map(|d| resolve(&self.cwd, d));
        let recorded = svc.get_task(&id)?.and_then(|t| t.review_worktree);
        let toplevel = if explicit.is_none() && recorded.is_none() {
            Some(self.need_repo()?.toplevel.clone())
        } else {
            None
        };
        let r = svc.verify(&id, explicit.as_deref(), toplevel.as_deref(), timeout)?;
        let code = if r.ok { 0 } else { 1 };
        e.with(
            &VerifyOut {
                ok: r.ok,
                task: &r.task,
            },
            || {
                format!(
                    "ran {} in {}\n{}: {}",
                    serde_json::to_string(&r.argv).expect("strings serialize"),
                    r.cwd.display(),
                    if r.ok { "verified" } else { "verify failed" },
                    task_line(&r.task)
                )
            },
            code,
        )
    }

    fn task_add(&self, e: &Emit) -> Out {
        let title = self.a.nonempty("title").map(str::to_owned);
        let acceptance = self.a.nonempty("acceptance").map(str::to_owned);
        let scope = list(self.a.value("scope"));
        let Some(title) = title else {
            return Err(usage("--title is required"));
        };
        let Some(acceptance) = acceptance else {
            return Err(usage("--acceptance is required"));
        };
        if scope.is_empty() {
            return Err(usage("--scope a,b is required"));
        }
        let related = self.a.nonempty("related");
        let reason = self.a.nonempty("reason");
        if related.is_some() != reason.is_some() {
            return Err(usage("--related and --reason go together"));
        }
        let svc = self.svc()?;
        let bid = self.board_id(&svc)?;
        let taken: Vec<String> = svc.show(&bid)?.tasks.into_iter().map(|t| t.key).collect();
        let key = match self.a.value("key") {
            Some(k) => k.to_owned(),
            None => unique_key(&title, &taken),
        };
        let t = svc.add_task(
            &bid,
            &NewTask {
                key,
                title,
                acceptance,
                write_scope: scope,
                depends_on_keys: list(self.a.value("after")),
            },
            self.a.value("session"),
            related.zip(reason),
        )?;
        e.ok(&t, || format!("added {}", task_line(&t)))
    }

    fn task_related(&self, e: &Emit) -> Out {
        let text = self.a.nonempty("text").map(str::to_owned);
        let paths = list(self.a.value("paths"));
        let symbols = list(self.a.value("symbols"));
        if text.is_none() && paths.is_empty() && symbols.is_empty() {
            return Err(usage("pass --text, --paths or --symbols"));
        }
        let svc = self.svc()?;
        let bid = self.board_id(&svc)?;
        let hits = svc.related(
            &bid,
            &RelatedQuery {
                text,
                paths,
                symbols,
                exclude_task_ids: Vec::new(),
            },
        )?;
        let out: Vec<HitOut<'_>> = hits.iter().map(HitOut::from).collect();
        let mut items = Vec::new();
        for h in &hits {
            if let Some(t) = svc.get_task(&h.task_id)? {
                items.push(hit_line(h, &t));
            }
        }
        e.ok(&out, || {
            if hits.is_empty() {
                return "no related tasks".to_owned();
            }
            let mut lines: Vec<String> = hits
                .iter()
                .map(|h| {
                    format!(
                        "{}  {}  {} {}",
                        h.task_id,
                        h.status.as_str(),
                        strength_str(h.strength),
                        js_num_text(h.score)
                    )
                })
                .collect();
            lines.push(untrusted(&items, Cap::ALL));
            lines.join("\n")
        })
    }

    fn task_update(&self, e: &Emit) -> Out {
        let id = self.a.need(2, "task id")?.to_owned();
        let svc = self.svc()?;
        let bid = self.task_board(&svc, &id)?;
        let title = self.a.value("title").map(str::to_owned);
        let acceptance = self.a.value("acceptance").map(str::to_owned);
        let mut ops = Vec::new();
        if title.is_some() || acceptance.is_some() {
            ops.push(EditOp::Update(Update {
                task_id: id.clone(),
                title,
                acceptance,
                ..Default::default()
            }));
        }
        if let Some(scope) = self.a.value("scope") {
            ops.push(EditOp::Scope {
                task_id: id.clone(),
                write_scope: list(Some(scope)),
            });
        }
        if ops.is_empty() && !self.a.has("executor") {
            return Err(usage(
                "nothing to update: pass --title, --acceptance, --scope or --executor",
            ));
        }
        let v = svc.edit_routing(&bid, &id, &ops)?;
        e.ok(&v, || summary(&v))
    }

    fn task_propose(&self, e: &Emit) -> Out {
        let sid = self.session()?;
        let Some(reason) = self.a.nonempty("reason").map(str::to_owned) else {
            return Err(usage("--reason is required"));
        };
        let title = self.a.nonempty("title").map(str::to_owned);
        let acceptance = self.a.nonempty("acceptance").map(str::to_owned);
        let scope = list(self.a.value("scope"));
        let update = self.a.nonempty("update").map(str::to_owned);
        let proposal = if let Some(task_id) = update {
            if title.is_none() && acceptance.is_none() && scope.is_empty() {
                return Err(usage(
                    "nothing to propose: pass --title, --acceptance or --scope",
                ));
            }
            NewProposal {
                op: ProposalOp::Update,
                task_id: Some(task_id),
                title,
                acceptance,
                write_scope: (!scope.is_empty()).then_some(scope),
                depends_on_keys: Vec::new(),
                reason,
            }
        } else {
            let Some(title) = title else {
                return Err(usage("--title is required"));
            };
            let Some(acceptance) = acceptance else {
                return Err(usage("--acceptance is required"));
            };
            if scope.is_empty() {
                return Err(usage("--scope a,b is required"));
            }
            NewProposal {
                op: ProposalOp::Add,
                task_id: None,
                title: Some(title),
                acceptance: Some(acceptance),
                write_scope: Some(scope),
                depends_on_keys: list(self.a.value("after")),
                reason,
            }
        };
        let svc = self.svc()?;
        let bid = match &proposal.task_id {
            Some(id) => self.task_board(&svc, id)?,
            None => self.board_id(&svc)?,
        };
        let key = self.repo_key()?;
        let role = svc.role_of(&sid, key.as_deref())?;
        let from_task = if role.role == Role::Worker {
            let mut own = None;
            for id in &role.own_tasks {
                if svc.get_task(id)?.is_some_and(|t| t.board_id == bid) {
                    own = Some(id.clone());
                    break;
                }
            }
            Some(own.ok_or_else(|| {
                BoardError::new(
                    Code::Forbidden,
                    "workers may only propose on the board of their own task",
                )
            })?)
        } else {
            None
        };
        let p = svc.propose(&bid, &sid, from_task.as_deref(), &proposal)?;
        e.ok(&p, || {
            let head = if p.status == ProposalStatus::Accepted {
                "accepted automatically: the scope now includes the added paths; carry on"
            } else {
                "proposed"
            };
            format!("{head}\n{}", proposal_lines(std::slice::from_ref(&p)))
        })
    }

    fn task_proposals(&self, e: &Emit) -> Out {
        let status = match self.a.nonempty("status") {
            None | Some("proposed") => Some(ProposalStatus::Proposed),
            Some("all") => None,
            Some(s) => Some(ProposalStatus::parse(s).ok_or_else(|| {
                usage("--status must be proposed, accepted, dismissed, duplicate or all")
            })?),
        };
        let svc = self.svc()?;
        let bid = self.board_id(&svc)?;
        let rows = svc.proposals(&bid, status)?;
        e.ok(&rows, || {
            if rows.is_empty() {
                "no proposals".to_owned()
            } else {
                proposal_lines(&rows)
            }
        })
    }

    fn task_accept(&self, e: &Emit) -> Out {
        let id = self.a.need(2, "proposal id")?.to_owned();
        let related = self.a.nonempty("related");
        let reason = self.a.nonempty("reason");
        if related.is_some() != reason.is_some() {
            return Err(usage("--related and --reason go together"));
        }
        let by = self.a.nonempty("session");
        let svc = self.svc()?;
        self.person_for_proposal(&svc, &id, "accept")?;
        let (p, v) = svc.accept_proposal(&id, by, related.zip(reason))?;
        e.ok(&json!({"proposal": p, "board": v}), || {
            format!(
                "accepted\n{}\n{}",
                proposal_lines(std::slice::from_ref(&p)),
                summary(&v)
            )
        })
    }

    fn task_dismiss(&self, e: &Emit) -> Out {
        let id = self.a.need(2, "proposal id")?.to_owned();
        let reason = match self.a.rest(3) {
            r if r.is_empty() => self.a.nonempty("reason").unwrap_or_default().to_owned(),
            r => r,
        };
        let by = self.a.nonempty("session");
        let svc = self.svc()?;
        self.person_for_proposal(&svc, &id, "dismiss")?;
        let p = svc.dismiss_proposal(&id, by, (!reason.is_empty()).then_some(reason.as_str()))?;
        e.ok(&p, || {
            format!("dismissed\n{}", proposal_lines(std::slice::from_ref(&p)))
        })
    }

    fn msg_send(&self, e: &Emit) -> Out {
        let sid = self.session()?;
        let svc = self.svc()?;
        let bid = self.board_id(&svc)?;
        let to = self.a.value("to").map(str::to_owned);
        let body = self.a.rest(2);
        if body.is_empty() {
            return Err(usage("missing message text"));
        }
        let id = svc.send(&bid, &sid, to.as_deref(), &body)?;
        e.ok(&json!({"id": id, "to": to}), || {
            format!(
                "sent message {id}{}",
                to.as_deref()
                    .filter(|t| !t.is_empty())
                    .map(|t| format!(" to {t}"))
                    .unwrap_or_default()
            )
        })
    }

    fn msg_inbox(&self, e: &Emit) -> Out {
        let sid = self.session()?;
        let svc = self.svc()?;
        let bid = self.board_id(&svc)?;
        let rows: Vec<Message> = svc.inbox(&sid, &bid)?;
        if let Some(last) = rows.last() {
            svc.mark_read(&sid, last.id)?;
        }
        e.ok(&rows, || {
            let items: Vec<String> = rows
                .iter()
                .map(|m| format!("from {}: {}", m.from_session, m.body))
                .collect();
            let block = untrusted(&items, MESSAGE_CAP);
            if block.is_empty() {
                "no unread messages".to_owned()
            } else {
                block
            }
        })
    }

    /// `thrust board map`: the board laid out by dependency depth (spec §7). With no open board
    /// it still exits 0 (`{"v":1,"board":null}`): the UI mod reads that as "no board".
    fn board_map(&self, e: &Emit) -> Out {
        let width = match self.a.value("width") {
            Some(w) => w
                .trim()
                .parse::<u16>()
                .ok()
                .filter(|w| *w > 0)
                .ok_or_else(|| usage("--width must be a positive number of columns"))?,
            None => std::env::var("COLUMNS")
                .ok()
                .and_then(|c| c.trim().parse::<u16>().ok())
                .filter(|w| *w > 0)
                .unwrap_or(80),
        };
        let ascii = self.a.has("ascii")
            || std::env::var("THRUST_ASCII").is_ok_and(|v| !v.is_empty() && v != "0");
        let Some((view, open)) = self.map_board()? else {
            let text = if e.json {
                r#"{"v":1,"board":null}"#
            } else {
                "no open board in this repository"
            };
            return Ok((text.to_owned(), 0));
        };
        let tasks: Vec<MapTask> = view
            .tasks
            .iter()
            .map(|t| MapTask {
                id: t.id.clone(),
                key: t.key.clone(),
                title: t.title.clone(),
                status: t.status,
                depends_on: t
                    .depends_on
                    .iter()
                    .filter_map(|d| view.tasks.iter().position(|x| x.id == *d))
                    .collect(),
            })
            .collect();
        // The merge queue (Task 18) has no entries yet.
        let model = layout(&tasks, &[]);
        let mut json = render_json(&model, &tasks, &view.board.id);
        json["proposals"] = json!({ "open": open });
        e.ok(&json, || {
            let text = render_text(&model, &tasks, width, ascii);
            format!(
                "{}  {}\n{}",
                view.board.id,
                view.board.status.as_str(),
                text.trim_end_matches('\n')
            )
        })
    }

    /// The board `board map` draws: `--board`, else the repo's open board. Never creates the
    /// DB: the mod calls this on a timer. Also returns the count of open worker proposals.
    fn map_board(&self) -> Result<Option<(BoardView, usize)>, CliError> {
        let explicit = self.a.nonempty("board");
        let key = match explicit {
            Some(_) => None,
            None => match self.repo_key()? {
                Some(k) => Some(k),
                None => return Ok(None),
            },
        };
        let store = match Store::open(&db_path(), OpenMode::NoCreate) {
            Ok(s) => s,
            Err(StoreError::NotFound(_)) => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        let svc = Service::new(&store, self.fold_case());
        let view = match (explicit, key) {
            (Some(id), _) => Some(svc.show(id)?),
            (None, Some(k)) => svc.board_for_repo(&k)?,
            (None, None) => None,
        };
        let Some(view) = view else { return Ok(None) };
        let open = svc
            .proposals(&view.board.id, Some(ProposalStatus::Proposed))?
            .len();
        Ok(Some((view, open)))
    }
}

// JSON shapes, in the Node field order.

/// A board view whose `board` also carries `parentTaskId` and `depth` for a child board. A root
/// board serializes exactly as [`BoardView`] does.
#[derive(Serialize)]
struct NestedView<'a> {
    #[serde(rename = "usagePauses", skip_serializing_if = "<[_]>::is_empty")]
    usage_pauses: &'a [thrust_core::executor::UsagePause],
    board: NestedBoard<'a>,
    tasks: &'a [Task],
    counts: crate::service::Counts,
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

fn handoff_lines(pauses: &[thrust_core::executor::UsagePause]) -> String {
    if pauses.is_empty() {
        return "No active usage pauses".into();
    }
    pauses
        .iter()
        .map(|p| {
            format!(
                "{}  {} paused ({}) until {}  handoff to {}: {}{}{}",
                p.id,
                p.provider.name(),
                p.reason,
                p.until,
                p.provider.other().name(),
                p.decision,
                match p.decided_by.as_deref() {
                    Some("policy") => " (usage.onLimit)",
                    Some(_) => " (by the user)",
                    None => "",
                },
                if p.decision == "pending" {
                    format!("  thrust handoff answer {} accept|decline", p.id)
                } else {
                    String::new()
                }
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn is_root_depth(d: &u32) -> bool {
    *d == 0
}

impl<'a> NestedView<'a> {
    fn new(v: &'a BoardView, n: &'a Nesting) -> Self {
        NestedView {
            usage_pauses: &[],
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

/// `child of task <id>, depth <n>` for a child board; ids only, no session text.
fn nest_line(n: &Nesting) -> Option<String> {
    n.parent_task_id
        .as_ref()
        .map(|t| format!("child of task {t}, depth {}", n.depth))
}

fn nested_summary(v: &BoardView, n: &Nesting) -> String {
    match nest_line(n) {
        Some(line) => format!("{}\n{line}", summary(v)),
        None => summary(v),
    }
}

#[derive(Serialize)]
struct ShowOut<'a> {
    #[serde(flatten)]
    view: &'a BoardView,
    #[serde(rename = "remoteResults")]
    remote_results: Value,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ReplanOut<'a> {
    dry_run: bool,
    ops: &'a [EditOp],
    not_in_plan: Vec<NotInPlanOut<'a>>,
    unmatched: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    board: Option<&'a BoardView>,
}

#[derive(Serialize)]
struct NotInPlanOut<'a> {
    id: &'a str,
    key: Option<&'a str>,
    status: &'a str,
}

#[derive(Serialize)]
struct VerifyOut<'a> {
    ok: bool,
    task: &'a Task,
}

#[derive(Serialize)]
struct IntentOut<'a> {
    seq: i64,
    mode: &'a str,
    explicit: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ContextBoard<'a> {
    id: &'a str,
    title: &'a str,
    status: &'a str,
    parent_task_id: Option<&'a str>,
    depth: u32,
    counts: crate::service::Counts,
    backend: &'a str,
    remote: Option<&'a Value>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ContextOut<'a> {
    repo_key: Option<String>,
    session: ContextSession,
    boards: Vec<ContextBoard<'a>>,
    held: Vec<String>,
    allowed_modes: Vec<RouteMode>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ContextSession {
    id: String,
    role: crate::service::Role,
    bound_task_id: Option<String>,
}

fn task_detail(task: &Task, board: Option<&crate::service::Board>) -> Value {
    let mut value = serde_json::to_value(task).expect("task serializes");
    if let Some(board) = board {
        value["boardMode"] = json!(board.mode);
        value["verify"] = json!(board.verify_argv());
    }
    value
}

/// One entry per proposal: `<id>  <status>  <op>  ` and, in one untrusted block, its title,
/// reason and (when set) acceptance and scope, then any duplicate note.
fn proposal_lines(rows: &[Proposal]) -> String {
    let mut lines = Vec::new();
    for p in rows {
        let title = match (&p.title, &p.task_id) {
            (Some(t), _) => t.clone(),
            (None, Some(id)) => format!("update {id}"),
            (None, None) => "update".to_owned(),
        };
        let mut items = vec![title, format!("reason: {}", p.reason)];
        if let Some(a) = &p.acceptance {
            items.push(format!("acceptance: {a}"));
        }
        if let Some(s) = &p.write_scope {
            items.push(format!("scope: {}", s.join(", ")));
        }
        lines.push(format!(
            "{}  {}  {}  {}",
            p.id,
            p.status.as_str(),
            p.op.as_str(),
            untrusted(&items, Cap::ALL)
        ));
        if let Some(d) = &p.duplicate_of {
            lines.push(format!("  duplicate of {d}"));
        } else if let Some(d) = &p.possible_duplicate_of {
            lines.push(format!("  possible duplicate of {d}"));
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_like_js_number() {
        assert_eq!(parse_ms("1500"), Some(1500.0));
        assert_eq!(parse_ms(" 2e3 "), Some(2000.0));
        assert_eq!(parse_ms("0"), None);
        assert_eq!(parse_ms("soon"), None);
        assert_eq!(parse_ms(""), None);
        assert_eq!(parse_ms("-5"), None);
    }

    #[test]
    fn resolve_folds_dots() {
        let base = if cfg!(windows) {
            Path::new(r"C:\a\b")
        } else {
            Path::new("/a/b")
        };
        assert_eq!(resolve(base, "./c/../d"), base.join("d"));
        assert_eq!(resolve(base, "."), base.to_path_buf());
    }
}
