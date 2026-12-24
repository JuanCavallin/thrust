//! Bounded process execution (spec §10.4, §10.14).
//!
//! - No shell, ever: argv goes straight to the OS. On Windows an npm `.cmd` shim is resolved
//!   to the program it wraps (as `apps/api/src/core/runner/spawn.ts` does); a shim that does
//!   not resolve is a spawn error (127), never a `cmd.exe` fallback.
//! - The whole tree is killed: a Job Object with `KILL_ON_JOB_CLOSE` on Windows, a process
//!   group and `killpg(SIGKILL)` on unix.
//! - stdout and stderr are drained concurrently into one bounded tail, so large output cannot
//!   deadlock the child and memory stays at `output_cap`.
//! - Grandchildren that inherit the pipes cannot hang the call: the pipes are abandoned 2 s
//!   after the root exits, and the rest of the tree is killed.

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

mod disk;
pub use disk::{
    DEFAULT_MIN_FREE_GB, DiskGuard, DiskLow, DiskProbe, MIN_FREE_DISK_ENV, TEST_DISK_ENV,
    build_volume, free_bytes, human as disk_human, min_free_bytes,
};
pub mod load;
mod mem;
pub use mem::{MemInfo, TEST_MEM_ENV, fresh_path, system_memory};

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as sys;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as sys;

/// How much combined output a run keeps by default (spec §10.16: 64 KB).
pub const DEFAULT_OUTPUT_CAP: usize = 64 * 1024;
/// Exit code for a run killed by its timeout.
pub const EXIT_TIMEOUT: i32 = 124;
/// Exit code when the program could not be resolved or started.
pub const EXIT_SPAWN: i32 = 127;
/// Exit code when the root was killed by a signal.
pub const EXIT_SIGNAL: i32 = 128;
/// Exit of a run cancelled by its caller ([`run_bounded_until`]).
pub const EXIT_CANCELLED: i32 = 130;

/// How long the pipes may stay open after the root exits.
const PIPE_GRACE: Duration = Duration::from_secs(2);
/// How long to wait for the root to be reaped after the tree is killed.
const KILL_WAIT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(10);

/// The child's environment.
#[derive(Debug, Clone)]
pub enum EnvPolicy {
    /// The parent's environment, unchanged.
    Inherit,
    /// Only these variables (matched case-insensitively), and never a billing key.
    Allowlist(Vec<&'static str>),
    /// The parent's environment minus [`strip_billing_env`]'s list.
    StripBilling,
    /// `base`'s environment with `remove` taken out, then `set` put on top (names matched as
    /// the OS does: case-insensitively on Windows). The caller chose these, so they are not
    /// filtered; the program is resolved with the PATH they leave. See
    /// [`EnvPolicy::with_overrides`].
    Override {
        base: Box<EnvPolicy>,
        set: Vec<(OsString, OsString)>,
        remove: Vec<OsString>,
    },
}

impl EnvPolicy {
    /// This policy with `set` added and `remove` taken out of the child's environment.
    pub fn with_overrides(self, set: Vec<(OsString, OsString)>, remove: Vec<OsString>) -> Self {
        EnvPolicy::Override {
            base: Box::new(self),
            set,
            remove,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RunSpec {
    pub argv: Vec<OsString>,
    pub cwd: PathBuf,
    /// The child's environment; variables to set or remove on top of a policy go in
    /// [`EnvPolicy::Override`] (none by default).
    pub env: EnvPolicy,
    pub stdin: Option<Vec<u8>>,
    pub timeout: Duration,
    pub output_cap: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunResult {
    pub exit: i32,
    /// The last `output_cap` bytes of stdout and stderr, interleaved as they arrived.
    pub output_tail: String,
    pub timed_out: bool,
}

/// Variables that would make a subscription CLI bill an API account instead.
/// Copied from `apps/api/src/core/runner/spawn.ts` (`BILLING_ENV_VARS`).
const BILLING_ENV_VARS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_BEDROCK_BASE_URL",
    "ANTHROPIC_VERTEX_BASE_URL",
    "ANTHROPIC_VERTEX_PROJECT_ID",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "ANTHROPIC_FOUNDRY_API_KEY",
    "ANTHROPIC_FOUNDRY_RESOURCE",
    "ANTHROPIC_FOUNDRY_BASE_URL",
    "AWS_BEARER_TOKEN_BEDROCK",
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
    "CODEX_API_KEY",
    "CODEX_ACCESS_TOKEN",
    "AI_GATEWAY_API_KEY",
    "JEV_API_KEY",
];

/// Set when a CLI runs inside another Claude Code session; would confuse the child.
const NESTING_ENV_VARS: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_SSE_PORT",
];

/// Thrust's own secrets: an agent holding them could drive the board as its owner.
const THRUST_SECRET_ENV_VARS: &[&str] = &[
    "THRUST_OPERATOR_TOKEN",
    "THRUST_VAPID_PRIVATE_KEY",
    "THRUST_CLAUDE_LOCAL_TOKEN",
];

/// Thrust's own listener port; a dev server reading PORT would collide with it.
const THRUST_OWN_ENV_VARS: &[&str] = &["PORT"];

fn is_stripped(key: &OsStr) -> bool {
    let key = key.to_string_lossy();
    [
        BILLING_ENV_VARS,
        NESTING_ENV_VARS,
        THRUST_SECRET_ENV_VARS,
        THRUST_OWN_ENV_VARS,
    ]
    .iter()
    .flat_map(|list| list.iter())
    .any(|k| k.eq_ignore_ascii_case(&key))
}

/// The environment minus billing credentials, nesting markers, Thrust secrets and Thrust's PORT,
/// matched case-insensitively. HOME, USERPROFILE, APPDATA and CLAUDE_CONFIG_DIR pass through
/// so the user's own CLI login is found (it is never read here).
pub fn strip_billing_env<I>(env: I) -> Vec<(OsString, OsString)>
where
    I: IntoIterator<Item = (OsString, OsString)>,
{
    env.into_iter().filter(|(k, _)| !is_stripped(k)).collect()
}

/// The child's env for `policy`, or `None` to inherit the parent's unchanged.
fn build_env(
    policy: &EnvPolicy,
    base: Vec<(OsString, OsString)>,
) -> Option<Vec<(OsString, OsString)>> {
    match policy {
        EnvPolicy::Inherit => None,
        _ => Some(child_env(policy, base)),
    }
}

/// The full environment a child started under `policy` gets from this process.
pub fn env_for(policy: &EnvPolicy) -> Vec<(OsString, OsString)> {
    child_env(policy, std::env::vars_os().collect())
}

/// The child's full env for `policy`, `base` being the parent's.
fn child_env(policy: &EnvPolicy, base: Vec<(OsString, OsString)>) -> Vec<(OsString, OsString)> {
    match policy {
        EnvPolicy::Inherit => base,
        EnvPolicy::StripBilling => strip_billing_env(base),
        EnvPolicy::Allowlist(allow) => strip_billing_env(base.into_iter().filter(|(k, _)| {
            let k = k.to_string_lossy();
            allow.iter().any(|a| a.eq_ignore_ascii_case(&k))
        })),
        EnvPolicy::Override {
            base: under,
            set,
            remove,
        } => {
            let mut vars = child_env(under, base);
            vars.retain(|(k, _)| {
                !remove
                    .iter()
                    .chain(set.iter().map(|(s, _)| s))
                    .any(|r| same_key(k, r))
            });
            vars.extend(set.iter().cloned());
            vars
        }
    }
}

/// Whether two variable names are the same variable: case-insensitively on Windows.
fn same_key(a: &OsStr, b: &OsStr) -> bool {
    if cfg!(windows) {
        a.to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy())
    } else {
        a == b
    }
}

/// Whether a process with this pid is running (unix `kill(pid, 0)`, Windows
/// `OpenProcess` + `GetExitCodeProcess`). A pid that the OS has reused reads as alive.
pub fn pid_alive(pid: u32) -> bool {
    sys::pid_alive(pid)
}

/// Whether a stored pid (`runs.pid`) is a running process other than this one: this process's
/// own pid in an old row is a reused one.
pub fn other_pid_alive(pid: i64) -> bool {
    u32::try_from(pid).is_ok_and(|p| p != 0 && p != std::process::id() && pid_alive(p))
}

/// The names of the variables that would make a CLI bill an API account.
pub fn billing_env_vars() -> &'static [&'static str] {
    BILLING_ENV_VARS
}

/// Resolve `argv0` to a file that can run without a shell, searching `path_env` when it is a
/// bare name; a relative path is taken from the current directory. On Windows the `PATHEXT`
/// extensions are tried and an npm `.cmd`/`.bat` shim is resolved to the `.exe` or JS entry it
/// wraps; a shim that does not resolve gives `None`. A `.js`/`.mjs`/`.cjs` result is run by
/// `node` (see [`run_bounded`]).
pub fn resolve_binary(argv0: &str, path_env: &OsStr) -> Option<PathBuf> {
    let cwd = std::env::current_dir().ok()?;
    let pathext = std::env::var_os("PATHEXT");
    let lookup = Lookup {
        path_env,
        pathext: pathext.as_deref(),
        base: &cwd,
    };
    resolve(argv0, &lookup).map(|r| r.program)
}

/// Where a program is looked up: the child's PATH and PATHEXT, and the directory a relative
/// path is taken from (the child's cwd, so a worktree runs its own `./scripts/check.sh`).
struct Lookup<'a> {
    path_env: &'a OsStr,
    pathext: Option<&'a OsStr>,
    base: &'a Path,
}

#[derive(Debug, PartialEq, Eq)]
struct Resolved {
    program: PathBuf,
    /// The `node.exe` bundled next to the shim that led to a JS program, which the shim itself
    /// would have preferred over `node` on PATH.
    shim_node: Option<PathBuf>,
}

fn resolve(argv0: &str, lookup: &Lookup<'_>) -> Option<Resolved> {
    if argv0.is_empty() {
        return None;
    }
    let explicit = Path::new(argv0).is_absolute() || argv0.contains('/') || argv0.contains('\\');
    let found = if explicit {
        candidates(&lookup.base.join(argv0), lookup.pathext)
            .into_iter()
            .find(|c| sys::is_runnable(c))
    } else {
        let mut hits = std::env::split_paths(lookup.path_env)
            .filter(|d| !d.as_os_str().is_empty())
            .filter_map(|dir| {
                candidates(&dir.join(argv0), lookup.pathext)
                    .into_iter()
                    .find(|c| sys::is_runnable(c))
            });
        match hits.next() {
            Some(first) if is_wsl_launcher(&first) => hits
                .find(|h| !is_wsl_launcher(h))
                .or_else(|| git_bash(lookup))
                .or(Some(first)),
            first => first,
        }
    }?;
    let found = if found.is_absolute() {
        found
    } else {
        std::path::absolute(&found).ok()?
    };
    from_path(found, 0)
}

/// Windows' own `bash.exe`, which starts a Linux distribution. That has none of the repo's tools
/// and often no `/bin/bash`, so a check run by it is red whatever the code does.
fn is_wsl_launcher(path: &Path) -> bool {
    let name = |p: Option<&OsStr>| p.map(|n| n.to_string_lossy().to_ascii_lowercase());
    cfg!(windows)
        && name(path.file_name()).as_deref() == Some("bash.exe")
        && matches!(
            name(path.parent().and_then(Path::file_name)).as_deref(),
            Some("system32" | "sysnative" | "windowsapps")
        )
}

/// The bash that Git for Windows installs. Its installer puts only `Git\cmd` on PATH, so it is
/// found beside `git`.
fn git_bash(lookup: &Lookup<'_>) -> Option<PathBuf> {
    let git = resolve("git", lookup)?.program;
    git.ancestors()
        .skip(2)
        .take(2)
        .map(|root| root.join("bin").join("bash.exe"))
        .find(|p| p.is_file())
}

/// Extensions a bare name may take. Only what CreateProcess or a shim can run without a
/// shell, as spawn.ts does: a `foo.vbs` earlier on PATH must not shadow `foo.exe`.
const RUNNABLE_EXTS: &[&str] = &[".com", ".exe", ".bat", ".cmd"];

/// `base` itself (when it has an extension, or always on unix) and, on Windows, `base` plus
/// each runnable `PATHEXT` extension, in `PATHEXT` order.
fn candidates(base: &Path, pathext: Option<&OsStr>) -> Vec<PathBuf> {
    if !cfg!(windows) {
        return vec![base.to_path_buf()];
    }
    let mut out = Vec::new();
    if base.extension().is_some() {
        out.push(base.to_path_buf());
    }
    let pathext = pathext.map(|v| v.to_string_lossy().into_owned());
    let mut exts: Vec<&str> = pathext
        .as_deref()
        .unwrap_or("")
        .split(';')
        .filter(|e| RUNNABLE_EXTS.iter().any(|r| r.eq_ignore_ascii_case(e)))
        .collect();
    if exts.is_empty() {
        exts = vec![".COM", ".EXE", ".BAT", ".CMD"];
    }
    for ext in exts {
        let mut name = base.as_os_str().to_owned();
        name.push(ext);
        out.push(PathBuf::from(name));
    }
    out
}

fn ext_lower(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

fn is_js(path: &Path) -> bool {
    matches!(ext_lower(path).as_str(), "js" | "mjs" | "cjs")
}

fn from_path(path: PathBuf, depth: u8) -> Option<Resolved> {
    match ext_lower(&path).as_str() {
        // A shim that points at another shim is followed a few levels, never into a loop.
        "cmd" | "bat" if depth < 4 => {
            let mut inner = from_path(shim_target(&path)?, depth + 1)?;
            if is_js(&inner.program) && inner.shim_node.is_none() {
                inner.shim_node = path
                    .parent()
                    .map(|d| d.join("node.exe"))
                    .filter(|n| n.is_file());
            }
            Some(inner)
        }
        "cmd" | "bat" => None,
        _ => Some(Resolved {
            program: path,
            shim_node: None,
        }),
    }
}

/// The program an npm-generated `.cmd` shim runs: `"%dp0%\node_modules\…\claude.exe" %*`.
/// The first quoted `%dp0%`/`%~dp0` path that exists wins; a bundled `node.exe` is the
/// runtime the shim runs a script with, never the program.
fn shim_target(cmd_path: &Path) -> Option<PathBuf> {
    let text = std::fs::read(cmd_path).ok()?;
    let text = String::from_utf8_lossy(&text);
    let dir = cmd_path.parent()?;
    for quoted in text.split('"').skip(1).step_by(2) {
        let rel = if let Some(r) = strip_prefix_ci(quoted, "%dp0%\\") {
            r
        } else if let Some(r) = strip_prefix_ci(quoted, "%~dp0\\") {
            r
        } else {
            continue;
        };
        let lower = rel.to_ascii_lowercase();
        let is_program = [".exe", ".js", ".mjs", ".cjs"]
            .iter()
            .any(|e| lower.ends_with(e));
        if !is_program || lower == "node.exe" || lower.ends_with("\\node.exe") {
            continue;
        }
        let inner = dir.join(rel);
        if inner.is_file() {
            return Some(inner);
        }
    }
    None
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &s[prefix.len()..])
}

/// The `Command` for `argv` without a shell: the program resolved with the PATH and PATHEXT
/// the child will see (an npm shim to what it wraps, a JS entry through node), `cwd`, and the
/// env of `policy` plus `extra`. `Err` is the message of a spawn error.
fn command_for(
    argv: &[OsString],
    cwd: &Path,
    policy: &EnvPolicy,
    extra: &[(OsString, OsString)],
) -> Result<Command, String> {
    let Some(argv0) = argv.first() else {
        return Err("thrust: empty command".to_owned());
    };
    let env = build_env(policy, std::env::vars_os().collect());
    // Resolve with the PATH and PATHEXT the child will see, so an allowlist without PATH
    // cannot reach programs the child itself could not find.
    let child_var = |name: &str| match &env {
        None => std::env::var_os(name),
        Some(vars) => vars
            .iter()
            .find(|(k, _)| k.to_string_lossy().eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone()),
    };
    let path_env = child_var("PATH").unwrap_or_default();
    let pathext = child_var("PATHEXT");
    let lookup = Lookup {
        path_env: &path_env,
        pathext: pathext.as_deref(),
        base: cwd,
    };
    let argv0_text = argv0.to_string_lossy();
    let Some(resolved) = resolve(&argv0_text, &lookup) else {
        return Err(format!("thrust: command not found: {argv0_text}"));
    };
    let program = resolved.program;
    let mut cmd = if is_js(&program) {
        let node = resolved
            .shim_node
            .or_else(|| resolve("node", &lookup).map(|r| r.program));
        let Some(node) = node else {
            return Err(format!(
                "thrust: node not found to run {}",
                program.display()
            ));
        };
        let mut c = Command::new(node);
        c.arg(&program);
        c
    } else {
        Command::new(&program)
    };
    cmd.args(&argv[1..]).current_dir(cwd);
    if let Some(vars) = env {
        cmd.env_clear().envs(vars);
    }
    cmd.envs(extra.iter().map(|(k, v)| (k, v)));
    Ok(cmd)
}

/// A child in its own process tree (a Job Object on Windows, a process group on unix) with
/// stdin, stdout and stderr piped, for callers that stream its output themselves. Dropping it
/// on Windows closes the job, which kills what is left of the tree.
pub struct TreeChild {
    pub child: Child,
    tree: Arc<sys::Tree>,
}

impl TreeChild {
    /// Kills the whole tree: the child and everything it started.
    pub fn kill_tree(&self) {
        self.tree.kill();
    }

    /// A handle another thread can kill the tree with. It does not keep the tree alive: once
    /// the `TreeChild` is dropped it does nothing.
    pub fn killer(&self) -> TreeKiller {
        TreeKiller(Arc::downgrade(&self.tree))
    }
}

/// See [`TreeChild::killer`].
#[derive(Clone)]
pub struct TreeKiller(std::sync::Weak<sys::Tree>);

impl TreeKiller {
    pub fn kill(&self) {
        if let Some(t) = self.0.upgrade() {
            t.kill();
        }
    }
}

/// Kills the process group of `pid` when it is provably session `session` an earlier runner
/// left behind; `true` when the group was signalled.
///
/// Proof (Linux, macOS): `pid` leads its own group, as every runner session does, and its
/// environment (`/proc/<pid>/environ`, `KERN_PROCARGS2`) holds exactly
/// `THRUST_SESSION=<session>` (readable only for our own processes). Anything else is a reused
/// pid and is left alone. Other unix systems have no such proof, and Windows needs none (the dead runner's Job Object already ended its
/// sessions): both return `false`.
pub fn kill_orphan_group(pid: u32, session: &str) -> bool {
    sys::kill_orphan_group(pid, session)
}

/// Starts `argv` like [`run_bounded`] does (no shell, resolved program, `policy` env, plus
/// `extra` variables) in its own process tree, with piped stdio.
pub fn spawn_tree(
    argv: &[OsString],
    cwd: &Path,
    policy: &EnvPolicy,
    extra: &[(OsString, OsString)],
) -> std::io::Result<TreeChild> {
    let mut cmd = command_for(argv, cwd, policy, extra).map_err(std::io::Error::other)?;
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (child, tree) = sys::spawn(&mut cmd)?;
    Ok(TreeChild {
        child,
        tree: Arc::new(tree),
    })
}

/// Run `spec.argv` without a shell, bounded by `spec.timeout` and `spec.output_cap`.
///
/// Exit is the program's code, or 124 on timeout, 127 when it cannot be resolved or started,
/// 128 when killed by a signal, and 1 when no code is available. When the run ends, any
/// process left in the tree is killed.
pub fn run_bounded(spec: RunSpec) -> RunResult {
    run_bounded_until(spec, &AtomicBool::new(false))
}

/// [`run_bounded`] that also ends, killing the tree, once `cancel` is set; the exit is then
/// [`EXIT_CANCELLED`] and `timed_out` is false.
pub fn run_bounded_until(spec: RunSpec, cancel: &AtomicBool) -> RunResult {
    let tail = Arc::new(Mutex::new(Tail::new(spec.output_cap)));
    let spawn_error = |msg: String| RunResult {
        exit: EXIT_SPAWN,
        output_tail: msg,
        timed_out: false,
    };

    let mut cmd = match command_for(&spec.argv, &spec.cwd, &spec.env, &[]) {
        Ok(c) => c,
        Err(msg) => return spawn_error(msg),
    };
    cmd.stdin(if spec.stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let argv0_text = spec.argv[0].to_string_lossy();

    let (mut child, tree) = match sys::spawn(&mut cmd) {
        Ok(pair) => pair,
        Err(e) => return spawn_error(format!("thrust: cannot start {argv0_text}: {e}")),
    };

    let (done_tx, done_rx) = mpsc::channel::<()>();
    let mut readers = 0;
    if let Some(out) = child.stdout.take() {
        drain(out, Arc::clone(&tail), done_tx.clone());
        readers += 1;
    }
    if let Some(err) = child.stderr.take() {
        drain(err, Arc::clone(&tail), done_tx.clone());
        readers += 1;
    }
    drop(done_tx);
    if let (Some(mut pipe), Some(bytes)) = (child.stdin.take(), spec.stdin) {
        // A child that never reads stdin must not block us; a broken pipe is not our error.
        thread::spawn(move || {
            let _ = pipe.write_all(&bytes);
        });
    }

    let deadline = Instant::now() + spec.timeout;
    let mut timed_out = false;
    let mut cancelled = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(_) => break None,
        }
        if cancel.load(Ordering::SeqCst) {
            cancelled = true;
            tree.kill();
            break wait_for(&mut child, KILL_WAIT);
        }
        let now = Instant::now();
        if now >= deadline {
            timed_out = true;
            tree.kill();
            break wait_for(&mut child, KILL_WAIT);
        }
        thread::sleep(POLL.min(deadline - now));
    };

    // Give the pipes a short grace for the last bytes, then kill whatever is left of the tree
    // (a grandchild holding them) and stop waiting.
    let grace = Instant::now() + PIPE_GRACE;
    let mut closed = 0;
    while closed < readers {
        let left = grace.saturating_duration_since(Instant::now());
        if done_rx.recv_timeout(left).is_err() {
            break;
        }
        closed += 1;
    }
    tree.kill();
    // Killing the holders closes their pipe ends; collect what they flushed, briefly.
    let after = Instant::now() + Duration::from_millis(250);
    while closed < readers {
        let left = after.saturating_duration_since(Instant::now());
        if done_rx.recv_timeout(left).is_err() {
            break;
        }
        closed += 1;
    }

    let (code, signaled) = status.map(split_status).unwrap_or((None, false));
    let output_tail = std::mem::replace(&mut *lock(&tail), Tail::new(0)).into_string();
    RunResult {
        exit: if cancelled {
            EXIT_CANCELLED
        } else {
            map_exit(code, signaled, timed_out)
        },
        output_tail,
        timed_out,
    }
}

fn lock(tail: &Mutex<Tail>) -> std::sync::MutexGuard<'_, Tail> {
    // A reader thread cannot panic while holding the lock in a way that corrupts the tail.
    tail.lock().unwrap_or_else(|e| e.into_inner())
}

fn drain(mut pipe: impl Read + Send + 'static, tail: Arc<Mutex<Tail>>, done: mpsc::Sender<()>) {
    thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match pipe.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => lock(&tail).push(&buf[..n]),
            }
        }
        let _ = done.send(());
    });
}

fn wait_for(child: &mut Child, limit: Duration) -> Option<ExitStatus> {
    let until = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if Instant::now() < until => thread::sleep(POLL),
            _ => return None,
        }
    }
}

fn split_status(status: ExitStatus) -> (Option<i32>, bool) {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        (status.code(), status.signal().is_some())
    }
    #[cfg(not(unix))]
    {
        (status.code(), false)
    }
}

fn map_exit(code: Option<i32>, signaled: bool, timed_out: bool) -> i32 {
    match (timed_out, signaled, code) {
        (true, _, _) => EXIT_TIMEOUT,
        (false, true, _) => EXIT_SIGNAL,
        (false, false, Some(c)) => c,
        (false, false, None) => 1,
    }
}

/// The last `cap` bytes written, from any pipe.
struct Tail {
    cap: usize,
    buf: VecDeque<u8>,
}

impl Tail {
    fn new(cap: usize) -> Self {
        Tail {
            cap,
            buf: VecDeque::with_capacity(cap.min(DEFAULT_OUTPUT_CAP)),
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        let chunk = &chunk[chunk.len().saturating_sub(self.cap)..];
        let overflow = (self.buf.len() + chunk.len()).saturating_sub(self.cap);
        self.buf.drain(..overflow);
        self.buf.extend(chunk);
    }

    fn into_string(self) -> String {
        let bytes: Vec<u8> = self.buf.into();
        // The cut may land inside a UTF-8 sequence: drop its continuation bytes.
        let start = bytes
            .iter()
            .take(3)
            .take_while(|b| (**b & 0xC0) == 0x80)
            .count();
        String::from_utf8_lossy(&bytes[start..]).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[cfg(unix)]
    use unix::pid_alive;
    #[cfg(windows)]
    use windows::pid_alive;

    #[test]
    fn other_pid_alive_is_false_for_this_process_and_impossible_pids() {
        assert!(!other_pid_alive(i64::from(std::process::id())));
        assert!(!other_pid_alive(0));
        assert!(!other_pid_alive(-1));
        assert!(!other_pid_alive(i64::from(u32::MAX) + 1));
    }

    fn os(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }

    /// A platform script runner. The script text is fixed by the test, never user text.
    fn script(body: &str) -> Vec<OsString> {
        if cfg!(windows) {
            os(&[
                "powershell",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                body,
            ])
        } else {
            os(&["sh", "-c", body])
        }
    }

    fn spec(argv: Vec<OsString>, timeout: Duration) -> RunSpec {
        RunSpec {
            argv,
            cwd: std::env::temp_dir(),
            env: EnvPolicy::Inherit,
            stdin: None,
            timeout,
            output_cap: DEFAULT_OUTPUT_CAP,
        }
    }

    fn wait_dead(pid: u32) -> bool {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if !pid_alive(pid) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        !pid_alive(pid)
    }

    #[test]
    fn exit_code_mapping_table() {
        let table = [
            (Some(0), false, false, 0),
            (Some(3), false, false, 3),
            (Some(255), false, false, 255),
            (None, true, false, 128),
            (None, false, false, 1),
            (Some(0), false, true, 124),
            (None, true, true, 124),
        ];
        for (code, signaled, timed_out, want) in table {
            assert_eq!(
                map_exit(code, signaled, timed_out),
                want,
                "{code:?} {signaled} {timed_out}"
            );
        }

        let r = run_bounded(spec(script("exit 3"), Duration::from_secs(30)));
        assert_eq!((r.exit, r.timed_out), (3, false), "{}", r.output_tail);

        let r = run_bounded(spec(
            os(&["thrust-no-such-binary-xyz"]),
            Duration::from_secs(5),
        ));
        assert_eq!((r.exit, r.timed_out), (127, false));
        assert!(
            r.output_tail.contains("thrust-no-such-binary-xyz"),
            "{}",
            r.output_tail
        );

        let r = run_bounded(spec(Vec::new(), Duration::from_secs(5)));
        assert_eq!(r.exit, 127);
    }

    #[test]
    fn cancel_kills_the_tree() {
        let body = if cfg!(windows) {
            "Start-Sleep 60"
        } else {
            "sleep 60"
        };
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let c2 = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            c2.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        let start = Instant::now();
        let r = run_bounded_until(spec(script(body), Duration::from_secs(60)), &cancel);
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "{:?}",
            start.elapsed()
        );
        assert_eq!(
            (r.exit, r.timed_out),
            (EXIT_CANCELLED, false),
            "{}",
            r.output_tail
        );
    }

    #[test]
    fn timeout_kills_grandchildren() {
        let dir = tempfile::tempdir().unwrap();
        let pids = dir.path().join("pids.txt");
        let p = pids.display().to_string();
        let (body, timeout) = if cfg!(windows) {
            (
                format!(
                    "$g = Start-Process -FilePath ping -ArgumentList '-n','60','127.0.0.1' \
                     -PassThru -WindowStyle Hidden; \
                     Set-Content -LiteralPath '{p}' -Value @($g.Id, $PID); Start-Sleep 60"
                ),
                Duration::from_secs(10),
            )
        } else {
            (
                format!("sleep 60 & echo $! > '{p}'; echo $$ >> '{p}'; wait"),
                Duration::from_secs(3),
            )
        };
        let start = Instant::now();
        let r = run_bounded(spec(script(&body), timeout));
        let took = start.elapsed();
        assert!(r.timed_out);
        assert_eq!(r.exit, 124);
        assert!(took < timeout + Duration::from_secs(6), "took {took:?}");

        let text = std::fs::read_to_string(&pids).expect("script wrote its pids");
        let ids: Vec<u32> = text
            .split_whitespace()
            .map(|s| s.parse().unwrap())
            .collect();
        assert_eq!(ids.len(), 2, "{text}");
        for pid in ids {
            assert!(wait_dead(pid), "pid {pid} still alive");
        }
    }

    #[test]
    fn grandchild_holding_pipes_does_not_hang() {
        // The root exits at once; a background grandchild keeps stdout open for 60 s.
        let body = if cfg!(windows) {
            "Start-Process -FilePath ping -ArgumentList '-n','60','127.0.0.1' -NoNewWindow; \
             Write-Output started"
        } else {
            "sleep 60 & echo started"
        };
        let start = Instant::now();
        let r = run_bounded(spec(script(body), Duration::from_secs(40)));
        assert!(!r.timed_out, "{}", r.output_tail);
        assert_eq!(r.exit, 0, "{}", r.output_tail);
        assert!(r.output_tail.contains("started"), "{}", r.output_tail);
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "took {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn output_cap_keeps_tail() {
        let mut t = Tail::new(10);
        t.push(b"0123456789abc");
        assert_eq!(t.into_string(), "3456789abc");

        let mut t = Tail::new(5);
        t.push(b"abc");
        t.push(b"def");
        t.push(b"g");
        assert_eq!(t.into_string(), "cdefg");

        // A cut in the middle of a UTF-8 sequence drops the partial character.
        let mut t = Tail::new(4);
        t.push("a\u{e9}\u{20ac}".as_bytes());
        assert_eq!(t.into_string(), "\u{20ac}");

        // A real process writing far more than the cap on both pipes neither deadlocks
        // nor keeps more than the cap; the tail is the end of the output.
        let body = if cfg!(windows) {
            "[Console]::Error.Write('e' * 300000); [Console]::Out.Write('x' * 300000); \
             [Console]::Out.Write('END')"
        } else {
            "head -c 300000 /dev/zero | tr '\\0' e >&2; head -c 300000 /dev/zero | tr '\\0' x; \
             printf END"
        };
        let r = run_bounded(spec(script(body), Duration::from_secs(60)));
        assert_eq!(r.exit, 0);
        assert!(r.output_tail.len() <= DEFAULT_OUTPUT_CAP);
        assert!(r.output_tail.len() > DEFAULT_OUTPUT_CAP - 8);
        assert!(
            r.output_tail.trim_end().ends_with("xEND"),
            "{:?}",
            &r.output_tail[r.output_tail.len() - 20..]
        );
    }

    #[test]
    fn stdin_is_written() {
        let body = if cfg!(windows) {
            "[Console]::In.ReadToEnd()"
        } else {
            "cat"
        };
        let mut s = spec(script(body), Duration::from_secs(30));
        s.stdin = Some(b"hello from stdin".to_vec());
        let r = run_bounded(s);
        assert_eq!(r.exit, 0);
        assert!(
            r.output_tail.contains("hello from stdin"),
            "{}",
            r.output_tail
        );
    }

    fn pairs(v: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        v.iter()
            .map(|(k, x)| (OsString::from(k), OsString::from(x)))
            .collect()
    }

    fn keys(env: &[(OsString, OsString)]) -> Vec<String> {
        env.iter()
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn foundry_vars_are_billing() {
        for k in [
            "CLAUDE_CODE_USE_FOUNDRY",
            "ANTHROPIC_FOUNDRY_API_KEY",
            "ANTHROPIC_FOUNDRY_RESOURCE",
            "ANTHROPIC_FOUNDRY_BASE_URL",
        ] {
            assert!(billing_env_vars().contains(&k), "{k}");
        }
    }

    #[test]
    fn strip_billing_case_insensitive() {
        let env = pairs(&[
            ("anthropic_api_key", "a"),
            ("OpenAI_Api_Key", "b"),
            ("ANTHROPIC_BASE_URL", "c"),
            ("claude_code_use_bedrock", "1"),
            ("CLAUDECODE", "1"),
            ("thrust_operator_token", "t"),
            ("PORT", "8787"),
            ("HOME", "/home/me"),
            ("APPDATA", "C:\\Users\\me\\AppData\\Roaming"),
            ("CLAUDE_CONFIG_DIR", "/cfg"),
            ("Path", "/bin"),
        ]);
        assert_eq!(
            keys(&strip_billing_env(env)),
            ["HOME", "APPDATA", "CLAUDE_CONFIG_DIR", "Path"]
        );
    }

    #[test]
    fn env_policy_builds_child_env() {
        let base = pairs(&[
            ("HOME", "/h"),
            ("Path", "/bin"),
            ("ANTHROPIC_API_KEY", "k"),
            ("X", "1"),
        ]);
        assert_eq!(build_env(&EnvPolicy::Inherit, base.clone()), None);
        assert_eq!(
            keys(&build_env(&EnvPolicy::StripBilling, base.clone()).unwrap()),
            ["HOME", "Path", "X"]
        );
        // An allowlist is case-insensitive and can never let a billing key through.
        let allow = EnvPolicy::Allowlist(vec!["PATH", "anthropic_api_key"]);
        assert_eq!(keys(&build_env(&allow, base.clone()).unwrap()), ["Path"]);
        // Overrides remove, then set (replacing a variable of the same name), and are not
        // filtered; over `Inherit` they still give an explicit env.
        let over = EnvPolicy::StripBilling.with_overrides(
            pairs(&[("X", "2"), ("NEW", "n")]),
            vec![OsString::from("HOME")],
        );
        assert_eq!(
            build_env(&over, base.clone()).unwrap(),
            pairs(&[("Path", "/bin"), ("X", "2"), ("NEW", "n")])
        );
        let over = EnvPolicy::Inherit.with_overrides(Vec::new(), vec![OsString::from("X")]);
        assert_eq!(
            keys(&build_env(&over, base).unwrap()),
            ["HOME", "Path", "ANTHROPIC_API_KEY"]
        );
    }

    #[test]
    fn env_overrides_reach_the_child() {
        let argv = if cfg!(windows) {
            os(&["cmd", "/c", "echo", "[%THRUST_T_SET%][%THRUST_T_GONE%]"])
        } else {
            os(&[
                "sh",
                "-c",
                "echo \"[$THRUST_T_SET][${THRUST_T_GONE-unset}]\"",
            ])
        };
        // The variable to remove is set by an inner override, so no test touches the
        // process env.
        let env = EnvPolicy::StripBilling
            .with_overrides(pairs(&[("THRUST_T_GONE", "gone-marker")]), Vec::new())
            .with_overrides(
                pairs(&[("THRUST_T_SET", "set-marker")]),
                vec![OsString::from("THRUST_T_GONE")],
            );
        let r = run_bounded(RunSpec {
            env,
            ..spec(argv, Duration::from_secs(30))
        });
        assert_eq!(r.exit, 0, "{r:?}");
        assert!(r.output_tail.contains("[set-marker]"), "{r:?}");
        assert!(!r.output_tail.contains("gone-marker"), "{r:?}");
    }

    #[test]
    fn resolve_missing_and_explicit() {
        let path = std::env::var_os("PATH").unwrap_or_default();
        assert_eq!(resolve_binary("thrust-no-such-binary-xyz", &path), None);
        let sh = if cfg!(windows) { "powershell" } else { "sh" };
        let found = resolve_binary(sh, &path).expect("on PATH");
        assert!(found.is_absolute() && found.is_file(), "{found:?}");
        let again = resolve_binary(found.to_str().unwrap(), OsStr::new("")).unwrap();
        assert_eq!(again, found);
    }

    #[cfg(windows)]
    #[test]
    fn cmd_shim_resolves_without_shell() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let write = |rel: &str, text: &str| {
            let p = d.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, text).unwrap();
            p
        };
        // npm's JS shim: the optional bundled node.exe is the runtime, not the program.
        write(
            "fake.cmd",
            "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\n\
             SETLOCAL\r\nCALL :find_dp0\r\n\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  \
             SET \"_prog=%dp0%\\node.exe\"\r\n) ELSE (\r\n  SET \"_prog=node\"\r\n)\r\n\r\n\
             endLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & \"%_prog%\"  \
             \"%dp0%\\node_modules\\fake\\cli.js\" %*\r\n",
        );
        let js = write("node_modules/fake/cli.js", "console.log('fake')\n");
        // A native shim (claude.exe style) and a corepack-style `%~dp0` shim.
        write(
            "tool.cmd",
            "@ECHO off\r\n\"%dp0%\\node_modules\\tool\\bin\\tool.exe\" %*\r\n",
        );
        let exe = write("node_modules/tool/bin/tool.exe", "");
        write(
            "cp.cmd",
            "@ECHO off\r\n\"%~dp0\\node_modules\\cp\\cp.cjs\" %*\r\n",
        );
        let cjs = write("node_modules/cp/cp.cjs", "");
        // A first quoted path that does not exist is skipped.
        write(
            "two.cmd",
            "\"%dp0%\\missing.exe\" %*\r\n\"%dp0%\\node_modules\\tool\\bin\\tool.exe\" %*\r\n",
        );
        // Nothing resolvable: no cmd.exe fallback.
        write("broken.cmd", "@ECHO off\r\necho hi\r\n");

        let p = d.as_os_str();
        assert_eq!(resolve_binary("fake", p), Some(js));
        assert_eq!(resolve_binary("tool", p), Some(exe.clone()));
        assert_eq!(resolve_binary("cp", p), Some(cjs));
        assert_eq!(resolve_binary("two", p), Some(exe));
        assert_eq!(resolve_binary("broken", p), None);
        assert_eq!(
            resolve_binary("FAKE.CMD", p).map(|x| x.ends_with("cli.js")),
            Some(true)
        );

        // Run by explicit path: still no cmd.exe, so it cannot start.
        let broken = d.join("broken.cmd");
        let r = run_bounded(spec(vec![broken.into_os_string()], Duration::from_secs(5)));
        assert_eq!(r.exit, 127, "{}", r.output_tail);
    }

    #[test]
    fn relative_program_runs_from_spec_cwd() {
        // The test process's cwd has no `bin/`; the program must come from spec.cwd.
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        #[cfg(windows)]
        let argv = {
            let sys = std::env::var_os("SystemRoot").expect("SystemRoot");
            let src = PathBuf::from(sys).join("System32").join("hostname.exe");
            std::fs::copy(&src, bin.join("hostname.exe")).unwrap();
            std::fs::write(
                bin.join("tool.cmd"),
                "@ECHO off\r\n\"%dp0%\\hostname.exe\" %*\r\n",
            )
            .unwrap();
            os(&["bin\\tool.cmd"])
        };
        #[cfg(unix)]
        let argv = {
            use std::os::unix::fs::PermissionsExt;
            let script = bin.join("check.sh");
            std::fs::write(&script, "#!/bin/sh\necho from-worktree\n").unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            os(&["./bin/check.sh"])
        };
        assert_ne!(std::env::current_dir().unwrap(), dir.path());
        let mut s = spec(argv, Duration::from_secs(30));
        s.cwd = dir.path().to_path_buf();
        let r = run_bounded(s);
        assert_eq!(r.exit, 0, "{}", r.output_tail);
        if cfg!(unix) {
            assert!(r.output_tail.contains("from-worktree"), "{}", r.output_tail);
        } else {
            assert!(!r.output_tail.trim().is_empty());
        }
    }

    #[cfg(windows)]
    #[test]
    fn pathext_only_runnable_and_shim_node_preferred() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        for f in ["foo.vbs", "foo.exe", "node.exe", "app.js"] {
            std::fs::write(d.join(f), "").unwrap();
        }
        std::fs::write(
            d.join("app.cmd"),
            "\"%dp0%\\node.exe\" \"%dp0%\\app.js\" %*\r\n",
        )
        .unwrap();
        let lookup = Lookup {
            path_env: d.as_os_str(),
            pathext: Some(OsStr::new(".VBS;.JS;.EXE;.CMD")),
            base: d,
        };
        let foo = resolve("foo", &lookup).unwrap();
        // PATHEXT's own case is kept; the filesystem is case-insensitive.
        let lower = |p: &Path| p.to_string_lossy().to_ascii_lowercase();
        assert_eq!(lower(&foo.program), lower(&d.join("foo.exe")));
        let app = resolve("app", &lookup).unwrap();
        assert_eq!(app.program, d.join("app.js"));
        assert_eq!(app.shim_node, Some(d.join("node.exe")));
    }

    #[cfg(windows)]
    #[test]
    fn a_bare_bash_is_git_bash_never_the_wsl_launcher() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let file = |p: &str| {
            let p = d.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, "").unwrap();
            p
        };
        let wsl = file("Windows/System32/bash.exe");
        file("Microsoft/WindowsApps/bash.exe");
        file("Git/cmd/git.exe");
        let git_bash = file("Git/bin/bash.exe");
        let own = file("msys/bash.exe");
        let find = |name: &str, dirs: &[&str]| {
            let path = std::env::join_paths(dirs.iter().map(|x| d.join(x))).unwrap();
            let lookup = Lookup {
                path_env: &path,
                pathext: Some(OsStr::new(".exe")),
                base: d,
            };
            resolve(name, &lookup).unwrap().program
        };
        let (sys, apps) = ("Windows/System32", "Microsoft/WindowsApps");
        assert_eq!(find("bash", &[sys, apps, "Git/cmd"]), git_bash);
        assert_eq!(find("bash.exe", &[sys, "Git/cmd"]), git_bash);
        // A real bash on PATH wins, wherever the launcher stands.
        assert_eq!(find("bash", &[sys, "Git/cmd", "msys"]), own);
        // With nothing better, or by its full path, the launcher still runs.
        assert_eq!(find("bash", &[sys, "msys-none"]), wsl);
        assert_eq!(find(wsl.to_str().unwrap(), &["Git/cmd"]), wsl);
    }
}
