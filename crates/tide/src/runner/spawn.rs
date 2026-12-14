//! One headless `claude` session (spec §10.4): `claude -p --output-format stream-json --verbose
//! --settings <tmp>` in the task's worktree, the prompt on stdin, billing env stripped, in its
//! own process tree so a timeout or an abort kills everything it started.
//!
//! The settings route every hook to `tide hook <Event>`; the child env carries `TIDE_HEADLESS=1`
//! (the gate fails closed) and `TIDE_SESSION`. stdout is read with [`read_line_capped`], so a
//! session cannot grow the runner's memory with one huge line.

use std::ffi::OsString;
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use jiff::tz::TimeZone;
use serde_json::{Value, json};

use super::claude::{
    API_KEY_BILLING, Abort, MAX_LINE_BYTES, Outcome, ReadLine, Stream, StreamEvent,
    read_line_capped,
};
use super::limits::PlanLimit;
use crate::clock::Clock;
use crate::proc::{EnvPolicy, TreeChild, spawn_tree};
use crate::service::Task;

/// Bytes kept of one stderr line.
const STDERR_LINE_BYTES: usize = 64 * 1024;
/// How long the pipes may stay open after the root exits (a grandchild holding them).
const PIPE_GRACE: Duration = Duration::from_secs(2);

/// The hook events a headless session reports, each to `tide hook <Event>`.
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
    /// The `tide` binary the hooks run.
    pub tide: PathBuf,
    /// The board DB, handed to the hooks.
    pub db: PathBuf,
    pub turn_cap: Option<u32>,
    pub timeout: Duration,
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
    deadline: Instant,
    timeout: Duration,
    abort: Option<Abort>,
    timed_out: bool,
    result: Option<Outcome>,
    limit: Option<PlanLimit>,
    exited: Option<(ExitStatus, Instant)>,
    settings_dir: PathBuf,
}

/// Starts `claude` on `task` in `worktree` as session `session_id`.
pub fn claude_session(
    cfg: &SessionConfig,
    task: &Task,
    worktree: &Path,
    session_id: &str,
) -> std::io::Result<Session> {
    let settings_dir = std::env::temp_dir().join("tide-run").join(session_id);
    std::fs::create_dir_all(&settings_dir)?;
    let settings = settings_dir.join("settings.json");
    std::fs::write(&settings, settings_json(&cfg.tide).to_string())?;

    let mut argv: Vec<OsString> = [
        cfg.claude.clone(),
        "-p".into(),
        "--output-format".into(),
        "stream-json".into(),
        "--verbose".into(),
        "--settings".into(),
        settings.clone().into_os_string(),
        "--session-id".into(),
        session_id.into(),
    ]
    .into();
    if let Some(n) = cfg.turn_cap {
        argv.extend(["--max-turns".into(), n.to_string().into()]);
    }
    let extra: Vec<(OsString, OsString)> = vec![
        ("TIDE_HEADLESS".into(), "1".into()),
        ("TIDE_SESSION".into(), session_id.into()),
        ("TIDE_BOARD_DB".into(), cfg.db.clone().into_os_string()),
    ];
    let mut child = match spawn_tree(&argv, worktree, &EnvPolicy::StripBilling, &extra) {
        Ok(c) => c,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&settings_dir);
            return Err(e);
        }
    };
    let pid = child.child.id();

    let prompt = prompt(task, worktree, session_id, &cfg.tide);
    if let Some(mut stdin) = child.child.stdin.take() {
        // A child that never reads stdin must not block the runner.
        std::thread::spawn(move || {
            let _ = stdin.write_all(prompt.as_bytes());
        });
    }
    let (tx, rx) = mpsc::channel();
    let mut open_pipes = 0;
    if let Some(out) = child.child.stdout.take() {
        pump(out, MAX_LINE_BYTES, tx.clone(), Msg::Stdout);
        open_pipes += 1;
    }
    if let Some(err) = child.child.stderr.take() {
        pump(err, STDERR_LINE_BYTES, tx, Msg::Stderr);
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
        deadline: Instant::now() + cfg.timeout,
        timeout: cfg.timeout,
        abort: None,
        timed_out: false,
        result: None,
        limit: None,
        exited: None,
        settings_dir,
    })
}

fn pump(pipe: impl Read + Send + 'static, cap: usize, tx: Sender<Msg>, wrap: fn(ReadLine) -> Msg) {
    std::thread::spawn(move || {
        let mut r = BufReader::new(pipe);
        while let Ok(Some(line)) = read_line_capped(&mut r, cap) {
            if tx.send(wrap(line)).is_err() {
                return;
            }
        }
        let _ = tx.send(Msg::Closed);
    });
}

/// The `--settings` file: every hook event to `"<tide>" hook <Event>`, for all tools.
pub fn settings_json(tide: &Path) -> Value {
    // Forward slashes: Claude Code runs hook commands through a shell (Git Bash on Windows),
    // where a backslash path is fragile; Windows accepts either.
    let exe = tide.to_string_lossy().replace('\\', "/");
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
pub fn prompt(task: &Task, worktree: &Path, session_id: &str, tide: &Path) -> String {
    let exe = tide.to_string_lossy().replace('\\', "/");
    format!(
        "You are a headless tide worker. Work on exactly one task, then stop.\n\n\
         Task {key}: {title}\n\
         Acceptance: {acceptance}\n\
         Write scope (edits outside it are denied): {scope}\n\n\
         Work only in {wt}. Commit your changes with git when the acceptance is met.\n\
         When you are finished, run: \"{exe}\" task done {id} --session {sid}\n",
        key = task.key,
        title = task.title,
        acceptance = task.acceptance,
        scope = task.write_scope.join(", "),
        wt = worktree.display(),
        id = task.id,
        sid = session_id,
    )
}

impl Session {
    /// Pumps what arrived, applies an abort or the timeout, and returns the end once the
    /// process has exited and its output is read.
    pub fn poll(&mut self) -> Option<End> {
        let tz = TimeZone::system();
        loop {
            match self.rx.try_recv() {
                Ok(Msg::Stdout(line)) => {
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
        if self.abort.is_none() && !self.timed_out && now >= self.deadline {
            self.timed_out = true;
            self.child.kill_tree();
        }
        if self.exited.is_none()
            && let Ok(Some(st)) = self.child.child.try_wait()
        {
            self.exited = Some((st, now));
        }
        let (status, at) = self.exited?;
        if self.open_pipes > 0 {
            if now.duration_since(at) < PIPE_GRACE {
                return None;
            }
            // A grandchild holds the pipes: end it with the rest of the tree.
            self.child.kill_tree();
        }
        Some(self.end(status))
    }

    fn observe(&mut self, ev: StreamEvent) {
        if self.abort.is_none()
            && let Some(a) = ev.abort()
        {
            self.abort = Some(a);
            self.child.kill_tree();
            return;
        }
        match ev {
            StreamEvent::Result { outcome, .. } => self.result = Some(outcome),
            StreamEvent::PlanLimit(l) => self.limit = Some(l),
            _ => {}
        }
    }

    fn end(&self, status: ExitStatus) -> End {
        if let Some(a) = &self.abort {
            return End::Failed {
                code: a.code.to_owned(),
                detail: a.detail.clone(),
            };
        }
        if self.timed_out {
            return End::Failed {
                code: "TIMEOUT".into(),
                detail: format!("session ran over {}s", self.timeout.as_secs()),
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

    /// Kills the session's tree now (the runner is stopping).
    pub fn kill(&self) {
        self.child.kill_tree();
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
