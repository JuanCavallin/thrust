//! One headless `claude` session (spec §10.4): `claude -p --output-format stream-json --verbose
//! --settings <tmp>` in the task's worktree, the prompt on stdin, billing env stripped, in its
//! own process tree so a timeout or an abort kills everything it started.
//!
//! The settings route every hook to `thrust hook <Event>`; the child env carries `THRUST_HEADLESS=1`
//! (the gate fails closed) and `THRUST_SESSION`. stdout is read with [`read_line_capped`], so a
//! session cannot grow the runner's memory with one huge line.
//!
//! `--mcp-config` names this binary's `thrust mcp` server (as `thrust`) with the session's
//! `THRUST_SESSION` and DB, so the board tools the prompt mentions (`task_propose`,
//! `memory_propose`) exist in a headless session as they do with the plugin. `thrust` is a
//! server name the headless gate allows board tools from.
//!
//! Each session records its worktree's HEAD and status when it starts ([`WorkState`]), so the
//! runner can tell a session that changed nothing from one that made progress.
//!
//! A plan's per-task `effort` and `agent` become `--effort` / `--agent` when `claude --help`
//! lists them ([`cli_support`]); each option the session starts without (`skills` always, as
//! claude has no flag for them) is a warning on the [`Session`] and an event on the board.
//!
//! The settings file decides which commands run as hooks, so it lives in a directory only the
//! user can write: `<db dir>/run/<boardId>/<sessionId>/`, created `0700` on unix, refused when
//! another user owns it (a shared temp dir would let them swap it).
//!
//! The session's `timeout` is a budget of *active* time ([`Budget`]): its clock stops while a
//! tool call is out (a `tool_use` without its `tool_result`: builds, tests, benches) and while the
//! CLI waits out an API retry or rate limit (`system/api_retry`). A subagent's own tool call
//! (`Task`/`Agent`) does not stop it, as the subagent's model time is the session's. A wall
//! clock cap of [`WALL_CAP_FACTOR`] times the budget still kills a session hung in a tool.

use std::collections::HashSet;
use std::ffi::OsString;
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use jiff::tz::TimeZone;
use serde_json::{Value, json};
use thrust_git::Git;
use thrust_store::{EventType, OpenMode, Store};

use super::claude::{
    API_KEY_BILLING, Abort, Block, CliSupport, MAX_LINE_BYTES, OptionWarning, Outcome, ReadLine,
    Stream, StreamEvent, TaskOptions, line_abort, read_line_capped,
};
use super::limits::PlanLimit;
use crate::clock::Clock;
use crate::proc::{EnvPolicy, RunSpec, TreeChild, TreeKiller, run_bounded, spawn_tree};
use crate::service::{Activity, Task};

/// Bytes kept of one stderr line.
const STDERR_LINE_BYTES: usize = 64 * 1024;
/// How long `claude --help` may take, and how much of it is read.
const HELP_TIMEOUT: Duration = Duration::from_secs(30);
const HELP_CAP: usize = 256 * 1024;
/// How long the pipes may stay open after the root exits (a grandchild holding them).
const PIPE_GRACE: Duration = Duration::from_secs(2);
/// How often a running session's tree memory is sampled for its peak.
const MEM_SAMPLE_EVERY: Duration = Duration::from_secs(5);
/// Characters kept of the session's last assistant text.
const LAST_TEXT_CHARS: usize = 2000;
/// The wall-clock cap of a session, as a multiple of its active-time budget.
pub const WALL_CAP_FACTOR: u32 = 3;
/// Tools whose call runs a subagent: its model time is the session's, so they do not pause the
/// active clock (the subagent's own tool calls do).
const SUBAGENT_TOOLS: &[&str] = &["Task", "Agent"];
/// The name the board's MCP server has in a headless session (`mcp__thrust__*` tools): one of
/// the gate's board servers, so the gate allows its tools.
pub const MCP_SERVER: &str = "thrust";

/// The hook events a headless session reports, each to `thrust hook <Event>`.
const HOOK_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "Stop",
    "SessionEnd",
    "SubagentStart",
    "SubagentStop",
    "TaskCreated",
    "TaskCompleted",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
];

/// What every session of a run shares.
#[derive(Debug, Clone)]
pub struct SessionConfig {
    /// The `claude` program (resolved through PATH and npm shims at spawn).
    pub claude: OsString,
    /// The `thrust` binary the hooks run.
    pub thrust: PathBuf,
    /// The board DB, handed to the hooks.
    pub db: PathBuf,
    pub turn_cap: Option<u32>,
    pub timeout: Duration,
    /// Extra variables for every session (after billing ones are stripped); tests use it to
    /// script the fake `claude`.
    pub env: Vec<(OsString, OsString)>,
}

/// How a session ended.
#[derive(Debug, Clone, PartialEq)]
pub enum End {
    Done,
    PlanLimit(PlanLimit),
    /// `code` is `API_KEY_BILLING`, `TIMEOUT`, `MAX_TURNS` or `CLI_ERROR`.
    Failed {
        code: String,
        detail: String,
    },
}

enum Msg {
    Stdout(ReadLine),
    Stderr(ReadLine),
    Closed,
}

/// Which limit ended a session that ran out of time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limit {
    /// The active-time budget.
    Active,
    /// The wall-clock cap ([`WALL_CAP_FACTOR`] times the budget).
    Wall,
}

/// A session's clocks: active time against its budget, wall time against the cap. Time counts
/// as active unless a tool call is out or an API retry wait is running; it is attributed in
/// [`Budget::tick`] with the state before the lines that arrived since the last tick.
#[derive(Debug, Clone)]
pub struct Budget {
    budget: Duration,
    wall_cap: Duration,
    started: Instant,
    last: Instant,
    active: Duration,
    /// `tool_use` ids without their `tool_result` yet (subagent tools excluded).
    tools: HashSet<String>,
    /// A retry wait ends at this instant or at the CLI's next stdout line, whichever is first.
    retry_until: Option<Instant>,
    /// The final `result` arrived: what is left (`SessionEnd` hooks, shutdown) is not active.
    finished: bool,
}

impl Budget {
    pub fn new(budget: Duration, now: Instant) -> Budget {
        Budget {
            budget,
            wall_cap: budget.saturating_mul(WALL_CAP_FACTOR),
            started: now,
            last: now,
            active: Duration::ZERO,
            tools: HashSet::new(),
            retry_until: None,
            finished: false,
        }
    }

    pub fn budget(&self) -> Duration {
        self.budget
    }

    pub fn wall_cap(&self) -> Duration {
        self.wall_cap
    }

    /// Active time counted up to the last tick.
    pub fn active(&self) -> Duration {
        self.active
    }

    pub fn wall(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.started)
    }

    /// Whether the active clock is stopped now.
    pub fn paused(&self) -> bool {
        self.finished || !self.tools.is_empty() || self.retry_until.is_some()
    }

    /// Counts the time since the last tick: active unless a tool call was out or the session
    /// had finished, minus the part an API retry wait covered.
    pub fn tick(&mut self, now: Instant) {
        let now = now.max(self.last);
        let span = now - self.last;
        let mut paused = Duration::ZERO;
        if let Some(t) = self.retry_until {
            paused = t.clamp(self.last, now) - self.last;
            if t <= now {
                self.retry_until = None;
            }
        }
        if self.finished || !self.tools.is_empty() {
            paused = span;
        }
        self.active += span - paused;
        self.last = now;
    }

    /// A `tool_use` the CLI is now running (a subagent's own tool does not pause the clock).
    pub fn tool_use(&mut self, id: &str, name: &str) {
        if !SUBAGENT_TOOLS.contains(&name) {
            self.tools.insert(id.to_owned());
        }
    }

    pub fn tool_result(&mut self, id: &str) {
        self.tools.remove(id);
    }

    /// The final `result`: nothing is out any more, and the active clock stops for good (the
    /// wall cap still bounds a session that never exits).
    pub fn result(&mut self) {
        self.tools.clear();
        self.retry_until = None;
        self.finished = true;
    }

    /// Any stdout line but a retry ends a retry wait (the CLI is talking again).
    pub fn line(&mut self) {
        self.retry_until = None;
    }

    /// An API retry or rate-limit wait from `now`, for `delay` when the CLI states one (else
    /// until its next line); never past the wall cap.
    pub fn retry(&mut self, now: Instant, delay: Option<Duration>) {
        let d = delay.map_or(self.wall_cap, |d| d.min(self.wall_cap));
        self.retry_until = now.checked_add(d).or(Some(now));
    }

    /// The limit the session has hit at `now`, if any; the active budget first.
    pub fn exceeded(&self, now: Instant) -> Option<Limit> {
        if self.active >= self.budget {
            Some(Limit::Active)
        } else if self.wall(now) >= self.wall_cap {
            Some(Limit::Wall)
        } else {
            None
        }
    }
}

/// `Some(delay)` for a `system/api_retry` line (the CLI waiting out an overload or a rate
/// limit), the delay `None` when the line states none; `None` for any other line.
fn api_retry(line: &str) -> Option<Option<Duration>> {
    if !line.contains("api_retry") {
        return None;
    }
    let v: Value = serde_json::from_str(line.trim_start_matches('\u{feff}').trim()).ok()?;
    let is_retry = v.get("type").and_then(Value::as_str) == Some("system")
        && v.get("subtype").and_then(Value::as_str) == Some("api_retry");
    is_retry.then(|| {
        v.get("retry_delay_ms")
            .and_then(Value::as_u64)
            .map(Duration::from_millis)
    })
}

/// What a timed-out session had used when it was killed.
#[derive(Debug, Clone, Copy)]
struct TimedOut {
    limit: Limit,
    active: Duration,
    wall: Duration,
}

/// A running session. [`Session::poll`] pumps its output and says when it has ended.
pub struct Session {
    pub id: String,
    pub task_id: String,
    pub task_key: String,
    pub worktree: PathBuf,
    pub pid: u32,
    child: TreeChild,
    rx: Receiver<Msg>,
    open_pipes: usize,
    pub stream: Stream,
    /// Tool steps, tokens and cost for the board; the runner drains it each tick.
    pub activity: Activity,
    /// Active and wall time against the session's budget.
    pub budget: Budget,
    abort: Option<Abort>,
    timed_out: Option<TimedOut>,
    result: Option<Outcome>,
    limit: Option<PlanLimit>,
    exited: Option<(ExitStatus, Instant)>,
    settings_dir: PathBuf,
    /// The plan's per-task options the session started without (also recorded on the board).
    pub warnings: Vec<OptionWarning>,
    /// The largest tree memory seen so far, and when it was last sampled.
    peak_mem: Option<u64>,
    mem_sampled: Option<Instant>,
    /// The worktree when the session started; `None` when git could not read it.
    start_state: Option<WorkState>,
    /// The last non-empty assistant (or result) text, at most [`LAST_TEXT_CHARS`] characters.
    last_text: Option<String>,
}

/// A worktree's HEAD and `git status` output: what a session that did anything changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkState {
    pub head: String,
    pub status: Vec<u8>,
}

impl WorkState {
    /// Reads `worktree`'s state; `None` when git fails (no worktree, no commit yet).
    pub fn read(worktree: &Path) -> Option<WorkState> {
        let git = Git::new(worktree);
        let head = git.run(&["rev-parse", "HEAD"]).ok()?;
        let status = git
            .run(&["status", "--porcelain=v1", "-z", "--untracked-files=all"])
            .ok()?;
        (head.code == Some(0) && status.code == Some(0)).then(|| WorkState {
            head: head.text(),
            status: status.stdout,
        })
    }
}

/// Where a board's session settings live: `<db dir>/run/<boardId>`.
pub fn settings_root(db: &Path, board_id: &str) -> PathBuf {
    db.parent()
        .unwrap_or_else(|| Path::new("."))
        .join("run")
        .join(board_id)
}

/// Creates `dir` (and `run/` above it) private to this user: `0700` on unix, refusing a
/// symlink or a directory another user owns. Windows: the DB dir's ACL already applies.
fn private_dir(dir: &Path) -> std::io::Result<()> {
    if let Some(parent) = dir.parent()
        && parent.file_name().is_some_and(|n| n == "run")
    {
        private_one(parent)?;
    }
    private_one(dir)
}

fn private_one(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    let b = {
        let mut b = std::fs::DirBuilder::new();
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        b
    };
    #[cfg(not(unix))]
    let b = std::fs::DirBuilder::new();
    match b.create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let meta = std::fs::symlink_metadata(dir)?;
    if !meta.is_dir() {
        return Err(std::io::Error::other(format!(
            "{} is not a directory",
            dir.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        // SAFETY: geteuid has no preconditions.
        let me = unsafe { libc::geteuid() };
        if meta.uid() != me {
            return Err(std::io::Error::other(format!(
                "{} belongs to another user; refusing to keep session settings there",
                dir.display()
            )));
        }
        if meta.mode() & 0o077 != 0 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

/// Removes the settings of `board_id`'s earlier sessions (the caller holds the runner lock, so
/// none of them is in use).
pub fn sweep_settings(db: &Path, board_id: &str) -> std::io::Result<()> {
    let root = settings_root(db, board_id);
    let entries = match std::fs::read_dir(&root) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for e in entries {
        let p = e?.path();
        if std::fs::symlink_metadata(&p)?.is_dir() {
            std::fs::remove_dir_all(&p)?;
        } else {
            std::fs::remove_file(&p)?;
        }
    }
    Ok(())
}

/// Starts `claude` on `task` in `worktree` as session `session_id`.
pub fn claude_session(
    cfg: &SessionConfig,
    task: &Task,
    worktree: &Path,
    session_id: &str,
    memory: &str,
) -> std::io::Result<Session> {
    let root = settings_root(&cfg.db, &task.board_id);
    private_dir(&root)?;
    let settings_dir = root.join(session_id);
    private_one(&settings_dir)?;
    let settings = settings_dir.join("settings.json");
    std::fs::write(&settings, settings_json(&cfg.thrust).to_string())?;
    let mcp = settings_dir.join("mcp.json");
    let mcp_json = mcp_config_json(&cfg.thrust, session_id, &cfg.db);
    std::fs::write(&mcp, mcp_json.to_string())?;

    let mut argv: Vec<OsString> = [
        cfg.claude.clone(),
        "-p".into(),
        "--output-format".into(),
        "stream-json".into(),
        "--verbose".into(),
        "--settings".into(),
        settings.clone().into_os_string(),
        "--mcp-config".into(),
        mcp.into_os_string(),
        "--session-id".into(),
        session_id.into(),
    ]
    .into();
    if let Some(n) = cfg.turn_cap {
        argv.extend(["--max-turns".into(), n.to_string().into()]);
    }
    let (options, mut warnings) = match &task.plan {
        Some(p) => TaskOptions::from_plan(&p.extra),
        None => Default::default(),
    };
    if !options.is_empty() {
        let (args, skipped) = options.args(&cli_support(cfg, worktree));
        argv.extend(args.into_iter().map(OsString::from));
        warnings.extend(skipped);
    }
    let mut extra: Vec<(OsString, OsString)> = cfg.env.clone();
    extra.extend([
        ("THRUST_HEADLESS".into(), "1".into()),
        ("THRUST_SESSION".into(), session_id.into()),
        ("THRUST_BOARD_DB".into(), cfg.db.clone().into_os_string()),
    ]);
    // Before the spawn: anything different at the end is the session's doing.
    let start_state = WorkState::read(worktree);
    let mut child = match spawn_tree(&argv, worktree, &EnvPolicy::StripBilling, &extra) {
        Ok(c) => c,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&settings_dir);
            return Err(e);
        }
    };
    let pid = child.child.id();
    record_warnings(&cfg.db, task, session_id, &warnings);

    let prompt = prompt(task, worktree, session_id, &cfg.thrust, memory);
    if let Some(mut stdin) = child.child.stdin.take() {
        // A child that never reads stdin must not block the runner.
        std::thread::spawn(move || {
            let _ = stdin.write_all(prompt.as_bytes());
        });
    }
    let (tx, rx) = mpsc::channel();
    let mut open_pipes = 0;
    if let Some(out) = child.child.stdout.take() {
        pump(
            out,
            MAX_LINE_BYTES,
            tx.clone(),
            Msg::Stdout,
            Some(child.killer()),
        );
        open_pipes += 1;
    }
    if let Some(err) = child.child.stderr.take() {
        pump(err, STDERR_LINE_BYTES, tx, Msg::Stderr, None);
        open_pipes += 1;
    }
    Ok(Session {
        id: session_id.to_owned(),
        task_id: task.id.clone(),
        task_key: task.key.clone(),
        worktree: worktree.to_path_buf(),
        pid,
        child,
        rx,
        open_pipes,
        stream: Stream::default(),
        activity: Activity::new(Some(&worktree.to_string_lossy())),
        budget: Budget::new(cfg.timeout, Instant::now()),
        abort: None,
        timed_out: None,
        result: None,
        limit: None,
        exited: None,
        settings_dir,
        peak_mem: None,
        mem_sampled: None,
        warnings,
        start_state,
        last_text: None,
    })
}

/// The `--mcp-config` file: this binary's `thrust mcp` as [`MCP_SERVER`], acting as the session.
pub fn mcp_config_json(thrust: &Path, session_id: &str, db: &Path) -> Value {
    json!({ "mcpServers": { MCP_SERVER: {
        "type": "stdio",
        "command": thrust.to_string_lossy(),
        "args": ["mcp"],
        "env": {
            "THRUST_SESSION": session_id,
            "THRUST_BOARD_DB": db.to_string_lossy(),
            "THRUST_HEADLESS": "1",
        },
    }}})
}

/// What `claude --help` lists, keyed by program and session env.
type SupportCache = Vec<((OsString, Vec<(OsString, OsString)>), CliSupport)>;
static SUPPORT: Mutex<SupportCache> = Mutex::new(Vec::new());

/// What the installed `claude` supports, read from `claude --help` (run in `cwd`) the first time
/// a session of this process needs it: once per run, as the CLI runs one run per process.
/// Keyed by the program and the session env, so tests with different fakes do not share it.
pub fn cli_support(cfg: &SessionConfig, cwd: &Path) -> CliSupport {
    let key = (cfg.claude.clone(), cfg.env.clone());
    // Held while probing: sessions start one at a time, and a second caller waits for the read.
    let mut cache = SUPPORT.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, s)) = cache.iter().find(|(k, _)| *k == key) {
        return s.clone();
    }
    let r = run_bounded(RunSpec {
        argv: vec![cfg.claude.clone(), "--help".into()],
        cwd: cwd.to_path_buf(),
        env: EnvPolicy::StripBilling.with_overrides(cfg.env.clone(), Vec::new()),
        stdin: None,
        timeout: HELP_TIMEOUT,
        output_cap: HELP_CAP,
    });
    let support = if r.timed_out {
        CliSupport::unreadable(format!("timed out after {}s", HELP_TIMEOUT.as_secs()))
    } else if r.exit != 0 {
        CliSupport::unreadable(format!("exited with {}", r.exit))
    } else {
        CliSupport::from_help(&r.output_tail)
    };
    cache.push((key, support.clone()));
    support
}

/// Records each skipped option as an `observed` event `{action: "run-warning", option,
/// warning}` on the task's board. Best effort: a failure goes to the hook log, never stops the
/// session (the runner's own connection is outside any transaction while sessions start).
fn record_warnings(db: &Path, task: &Task, session_id: &str, warnings: &[OptionWarning]) {
    if warnings.is_empty() {
        return;
    }
    let res = Store::open(db, OpenMode::NoCreate).and_then(|mut store| {
        crate::clock::install(&mut store);
        store.write(|tx| {
            for w in warnings {
                tx.append_event(
                    &task.board_id,
                    EventType::Observed,
                    Some(&task.id),
                    Some(session_id),
                    json!({"action": "run-warning", "option": w.option,
                        "warning": w.to_string()}),
                )?;
            }
            Ok(())
        })
    });
    if let Err(e) = res {
        crate::hooks::log_error(db, "run", &format!("could not record run warnings: {e}"));
    }
}

/// Forwards `pipe` line by line. With `abort_kill` (stdout), an init that reports API-key
/// billing kills the tree right here, so the kill never waits for the runner's loop.
fn pump(
    pipe: impl Read + Send + 'static,
    cap: usize,
    tx: Sender<Msg>,
    wrap: fn(ReadLine) -> Msg,
    abort_kill: Option<TreeKiller>,
) {
    std::thread::spawn(move || {
        let mut r = BufReader::new(pipe);
        while let Ok(Some(line)) = read_line_capped(&mut r, cap) {
            if let Some(k) = &abort_kill
                && line_abort(&line.text).is_some()
            {
                k.kill();
            }
            if tx.send(wrap(line)).is_err() {
                return;
            }
        }
        let _ = tx.send(Msg::Closed);
    });
}

/// The `--settings` file: every hook event to `"<thrust>" hook <Event>`, for all tools.
pub fn settings_json(thrust: &Path) -> Value {
    // Forward slashes: Claude Code runs hook commands through a shell (Git Bash on Windows),
    // where a backslash path is fragile; Windows accepts either.
    let exe = thrust.to_string_lossy().replace('\\', "/");
    let mut hooks = serde_json::Map::new();
    for ev in HOOK_EVENTS {
        hooks.insert(
            (*ev).to_owned(),
            json!([{ "matcher": "", "hooks": [{
                "type": "command",
                "command": format!("\"{exe}\" hook {ev}"),
                "timeout": 30,
            }]}]),
        );
    }
    json!({ "hooks": hooks })
}

/// The task as the session's prompt.
pub fn prompt(
    task: &Task,
    worktree: &Path,
    session_id: &str,
    thrust: &Path,
    memory: &str,
) -> String {
    let exe = thrust.to_string_lossy().replace('\\', "/");
    let memory = if memory.is_empty() {
        String::new()
    } else {
        format!("\n{memory}\n")
    };
    format!(
        "You are a headless thrust worker. Work on exactly one task, then stop.\n\n\
         Task {key}: {title}\n\
         Acceptance: {acceptance}\n\
         Write scope (edits outside it are denied): {scope}\n\n\
         Work only in {wt}. Commit your changes with git when the acceptance is met.\n\
         If you find needed work outside your write scope, propose it with the `task_propose` \
         tool. Record durable repo facts with the `memory_propose` tool, citing the files.\n\
         When you are finished, run: \"{exe}\" task done {id} --session {sid}\n{memory}",
        key = task.key,
        title = task.title,
        acceptance = task.acceptance,
        scope = task.write_scope.join(", "),
        wt = worktree.display(),
        id = task.id,
        sid = session_id,
        memory = memory,
    )
}

impl Session {
    /// Pumps what arrived, applies an abort or the timeout, and returns the end once the
    /// process has exited and its output is read.
    pub fn poll(&mut self) -> Option<End> {
        let tz = TimeZone::system();
        // The time since the last poll counts with the state before what arrived since.
        self.budget.tick(Instant::now());
        loop {
            match self.rx.try_recv() {
                Ok(Msg::Stdout(line)) => {
                    match api_retry(&line.text) {
                        Some(delay) => self.budget.retry(Instant::now(), delay),
                        None => self.budget.line(),
                    }
                    if let Some(ev) = self.stream.stdout_read_line(&line, Clock::now(), &tz) {
                        self.observe(ev);
                    }
                }
                Ok(Msg::Stderr(line)) => self.stream.stderr_line(&line.text),
                Ok(Msg::Closed) => self.open_pipes = self.open_pipes.saturating_sub(1),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.open_pipes = 0;
                    break;
                }
            }
        }
        let now = Instant::now();
        let since = self.mem_sampled.map(|t| now.duration_since(t));
        if self.exited.is_none() && since.is_none_or(|d| d >= MEM_SAMPLE_EVERY) {
            self.peak_mem = self.peak_mem.max(self.tree_memory());
            self.mem_sampled = Some(now);
        }
        if self.abort.is_none()
            && self.timed_out.is_none()
            && self.exited.is_none()
            && let Some(limit) = self.budget.exceeded(now)
        {
            self.timed_out = Some(TimedOut {
                limit,
                active: self.budget.active(),
                wall: self.budget.wall(now),
            });
            self.child.kill_tree();
        }
        if self.exited.is_none()
            && let Ok(Some(st)) = self.child.child.try_wait()
        {
            self.exited = Some((st, now));
        }
        let (status, at) = self.exited?;
        if self.open_pipes > 0 && now.duration_since(at) < PIPE_GRACE {
            return None;
        }
        // Whatever the session started (a grandchild holding the pipes, a detached server)
        // ends with it, as `run_bounded` does.
        self.child.kill_tree();
        Some(self.end(status))
    }

    fn observe(&mut self, ev: StreamEvent) {
        self.activity.observe(&ev, Clock::now());
        if self.abort.is_none()
            && let Some(a) = ev.abort()
        {
            self.abort = Some(a);
            self.child.kill_tree();
            return;
        }
        match ev {
            StreamEvent::Assistant(blocks) => {
                let tools = blocks.iter().filter_map(|b| match b {
                    Block::ToolUse { id, name, .. } => Some((id.as_deref()?, name)),
                    _ => None,
                });
                for (id, name) in tools {
                    self.budget.tool_use(id, name);
                }
                let text = blocks.into_iter().rev().find_map(|b| match b {
                    Block::Text(t) if !t.trim().is_empty() => Some(t),
                    _ => None,
                });
                if let Some(t) = text {
                    self.set_last_text(&t);
                }
            }
            StreamEvent::ToolResults(results) => {
                for id in results.iter().filter_map(|r| r.id.as_deref()) {
                    self.budget.tool_result(id);
                }
            }
            StreamEvent::Result { outcome, text, .. } => {
                self.budget.result();
                if !text.trim().is_empty() {
                    self.set_last_text(&text);
                }
                self.result = Some(outcome);
            }
            StreamEvent::PlanLimit(l) => self.limit = Some(l),
            _ => {}
        }
    }

    fn set_last_text(&mut self, text: &str) {
        self.last_text = Some(text.trim().chars().take(LAST_TEXT_CHARS).collect());
    }

    /// The session's last assistant text (the `result` text when it had one); untrusted.
    pub fn last_text(&self) -> Option<&str> {
        self.last_text.as_deref()
    }

    /// Whether the worktree's HEAD or status differs from when the session started. A state
    /// git cannot read, now or then, counts as progress: the guard must not block on a guess.
    pub fn made_progress(&self) -> bool {
        match (&self.start_state, WorkState::read(&self.worktree)) {
            (Some(before), Some(now)) => *before != now,
            _ => true,
        }
    }

    fn end(&self, status: ExitStatus) -> End {
        if let Some(a) = &self.abort {
            return End::Failed {
                code: a.code.to_owned(),
                detail: a.detail.clone(),
            };
        }
        if let Some(t) = &self.timed_out {
            let hit = match t.limit {
                Limit::Active => format!("active budget {}s hit", self.budget.budget().as_secs()),
                Limit::Wall => format!("wall-clock cap {}s hit", self.budget.wall_cap().as_secs()),
            };
            return End::Failed {
                code: "TIMEOUT".into(),
                detail: format!(
                    "{hit}: {}s active, {}s wall",
                    t.active.as_secs(),
                    t.wall.as_secs()
                ),
            };
        }
        if let Some(l) = &self.limit {
            return End::PlanLimit(l.clone());
        }
        let tail_limit = || {
            self.stream
                .tail_plan_limit(Clock::now(), &TimeZone::system())
        };
        match &self.result {
            Some(Outcome::Done) => End::Done,
            Some(Outcome::PlanLimit(l)) => End::PlanLimit(l.clone()),
            Some(Outcome::Failed { code, detail }) => match tail_limit() {
                Some(l) => End::PlanLimit(l),
                None => End::Failed {
                    code: code.as_str().to_owned(),
                    detail: detail.clone(),
                },
            },
            None => match tail_limit() {
                Some(l) => End::PlanLimit(l),
                None => {
                    let last: Vec<&str> = self.stream.tail.lines().collect();
                    let tail = last[last.len().saturating_sub(3)..].join(" | ");
                    End::Failed {
                        code: "CLI_ERROR".into(),
                        detail: format!(
                            "exited with {} and no result: {}",
                            status.code().map_or("a signal".into(), |c| c.to_string()),
                            tail.chars().take(400).collect::<String>()
                        ),
                    }
                }
            },
        }
    }

    /// Whether the session's root process has exited (its output may still be unread).
    pub fn has_exited(&mut self) -> bool {
        matches!(self.child.child.try_wait(), Ok(Some(_)))
    }

    /// Kills the session's tree and waits up to `wait` for its root to exit (the runner is
    /// stopping; the worktree is reset next, so nothing may still write to it).
    pub fn kill(&mut self, wait: Duration) {
        self.child.kill_tree();
        let deadline = Instant::now() + wait;
        while !self.has_exited() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The session tree's peak memory: the largest of the samples taken while it ran (every
    /// [`MEM_SAMPLE_EVERY`] in [`Session::poll`]) and a reading now (Windows keeps the job's
    /// peak after its processes exit; Linux only sees live ones). `None` when the OS gives none.
    pub fn memory_bytes(&self) -> Option<u64> {
        self.peak_mem.max(self.tree_memory())
    }

    /// A reading of the tree now; zero (nothing left to measure) is no reading.
    fn tree_memory(&self) -> Option<u64> {
        self.child.memory_bytes().filter(|&b| b > 0)
    }

    /// Whether the session was aborted for API-key billing.
    pub fn billing_abort(&self) -> bool {
        self.abort
            .as_ref()
            .is_some_and(|a| a.code == API_KEY_BILLING)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.settings_dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Duration = Duration::from_secs(1);

    #[test]
    fn tool_calls_pause_the_active_clock() {
        let t0 = Instant::now();
        let mut b = Budget::new(10 * S, t0);
        b.tick(t0 + 2 * S);
        b.tool_use("t1", "Bash");
        assert!(b.paused());
        b.tick(t0 + 50 * S);
        assert_eq!(b.active(), 2 * S);
        assert_eq!(b.exceeded(t0 + 25 * S), None);
        b.tool_result("t1");
        b.tick(t0 + 51 * S);
        assert_eq!(b.active(), 3 * S);
        // After the result only the wall cap is left.
        b.result();
        b.tick(t0 + 60 * S);
        assert_eq!(b.active(), 3 * S);
    }

    #[test]
    fn subagent_tools_do_not_pause() {
        let t0 = Instant::now();
        let mut b = Budget::new(10 * S, t0);
        b.tool_use("t1", "Task");
        b.tool_use("t2", "Agent");
        b.tick(t0 + 4 * S);
        assert_eq!(b.active(), 4 * S);
    }

    #[test]
    fn active_budget_then_wall_cap() {
        let t0 = Instant::now();
        let mut b = Budget::new(10 * S, t0);
        b.tick(t0 + 10 * S);
        assert_eq!(b.exceeded(t0 + 10 * S), Some(Limit::Active));
        let mut b = Budget::new(10 * S, t0);
        b.tool_use("t1", "Bash");
        b.tick(t0 + 29 * S);
        assert_eq!(b.exceeded(t0 + 29 * S), None);
        b.tick(t0 + 30 * S);
        assert_eq!(b.exceeded(t0 + 30 * S), Some(Limit::Wall));
    }

    #[test]
    fn retry_wait_pauses_until_its_delay_or_the_next_line() {
        let t0 = Instant::now();
        let mut b = Budget::new(100 * S, t0);
        b.retry(t0, Some(5 * S));
        b.tick(t0 + 8 * S);
        assert_eq!(b.active(), 3 * S, "the wait's 5 s are not counted");
        assert!(!b.paused());
        b.retry(t0 + 8 * S, None);
        b.tick(t0 + 20 * S);
        assert_eq!(b.active(), 3 * S);
        b.line();
        b.tick(t0 + 21 * S);
        assert_eq!(b.active(), 4 * S);
    }

    #[test]
    fn api_retry_lines() {
        let line = r#"{"type":"system","subtype":"api_retry","attempt":1,"retry_delay_ms":1500}"#;
        assert_eq!(api_retry(line), Some(Some(Duration::from_millis(1500))));
        assert_eq!(
            api_retry(r#"{"type":"system","subtype":"api_retry"}"#),
            Some(None)
        );
        assert_eq!(
            api_retry(r#"{"type":"assistant","text":"api_retry"}"#),
            None
        );
        assert_eq!(api_retry("api_retry in plain text"), None);
    }
}
