use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use fs4::fs_std::FileExt;

use crate::GitError;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
/// Backoff for another git process holding `index.lock` or a config lock.
const LOCK_RETRIES_MS: [u64; 3] = [100, 300, 900];

/// A git invocation context: a working directory and a timeout per call.
#[derive(Debug, Clone)]
pub struct Git {
    cwd: PathBuf,
    timeout: Duration,
}

/// A finished git call. `stdout` stays bytes because blobs and diffs need not be UTF-8
/// (use [`Output::text`]); `stderr` is only ever shown or matched, so it is decoded lossily.
#[derive(Debug, Clone)]
pub struct Output {
    /// Exit code; `None` when the process was ended by a signal.
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

impl Output {
    /// stdout decoded lossily, with trailing newlines removed.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout)
            .trim_end_matches(['\n', '\r'])
            .to_string()
    }
}

impl Git {
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            timeout: DEFAULT_TIMEOUT,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// Runs `git <hardening options> <args>` in `cwd`. A non-zero exit is
    /// [`GitError::Failed`]; a lock held by another git process is retried after 100, 300
    /// and 900 ms before it is reported.
    pub fn run(&self, args: &[&str]) -> Result<Output, GitError> {
        let mut delays = LOCK_RETRIES_MS.iter();
        loop {
            let r = self.run_once(args);
            if let Err(GitError::Failed { stderr, .. }) = &r
                && is_lock_contention(stderr)
                && let Some(ms) = delays.next()
            {
                thread::sleep(Duration::from_millis(*ms));
                continue;
            }
            return r;
        }
    }

    /// As [`Git::run`], but `worktree` subcommands hold the per-repo lock file
    /// `<common-dir>/tide-worktree.lock`, so two tide processes never add, move or prune
    /// worktrees of one repo at the same time. The lock is released when the call returns.
    pub fn run_admin(&self, args: &[&str]) -> Result<Output, GitError> {
        if args.first() != Some(&"worktree") {
            return self.run(args);
        }
        let common = self
            .run(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?
            .text();
        let lock = lock_file(&Path::new(&common).join("tide-worktree.lock"))?;
        let out = self.run(args);
        drop(lock);
        out
    }

    fn run_once(&self, args: &[&str]) -> Result<Output, GitError> {
        let mut cmd = Command::new("git");
        cmd.arg("-c").arg(hooks_path_option()?).args([
            "-c",
            "core.autocrlf=false",
            "-c",
            "core.quotepath=false",
        ]);
        if cfg!(windows) {
            cmd.args(["-c", "core.longpaths=true"]);
        }
        cmd.args(args)
            .current_dir(&self.cwd)
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        hide_window(&mut cmd);

        let mut child = cmd.spawn().map_err(GitError::Spawn)?;
        // Drain both pipes on threads so a chatty git never blocks on a full pipe while we wait.
        let out_reader = drain(child.stdout.take());
        let err_reader = drain(child.stderr.take());

        let start = Instant::now();
        let mut poll = Duration::from_millis(1);
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if start.elapsed() >= self.timeout {
                let _ = child.kill();
                let _ = child.wait();
                // The readers are not joined: a grandchild (ssh, a credential helper) may
                // still hold the pipes open, and the caller must not wait on it.
                return Err(GitError::Timeout {
                    args: args.join(" "),
                    after: self.timeout,
                });
            }
            thread::sleep(poll);
            poll = (poll * 2).min(Duration::from_millis(20));
        };

        let stdout = out_reader.join().unwrap_or_default();
        let stderr = String::from_utf8_lossy(&err_reader.join().unwrap_or_default()).into_owned();
        if status.success() {
            Ok(Output {
                code: status.code(),
                stdout,
                stderr,
            })
        } else {
            Err(GitError::Failed {
                args: args.join(" "),
                code: status.code(),
                stderr,
            })
        }
    }
}

fn is_lock_contention(stderr: &str) -> bool {
    stderr.contains("index.lock") || stderr.contains("could not lock config file")
}

fn drain<R: Read + Send + 'static>(pipe: Option<R>) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut p) = pipe {
            let _ = p.read_to_end(&mut buf);
        }
        buf
    })
}

fn lock_file(path: &Path) -> Result<File, GitError> {
    let f = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    FileExt::lock_exclusive(&f)?;
    Ok(f)
}

#[cfg(windows)]
fn hide_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_window(_: &mut Command) {}

static HOOKS_DIR: OnceLock<Result<PathBuf, String>> = OnceLock::new();

/// `core.hooksPath=<dir>` pointing at an empty directory this process created itself, so
/// no repo, global or template hook ever runs. The directory is made fresh (never reused)
/// with owner-only permissions on unix: a shared `/tmp` path someone else pre-created could
/// otherwise hold hooks of their choosing.
fn hooks_path_option() -> Result<String, GitError> {
    let dir = HOOKS_DIR
        .get_or_init(|| make_empty_dir().map_err(|e| e.to_string()))
        .as_ref()
        .map_err(|e| GitError::Io(io::Error::other(format!("hooks dir: {e}"))))?;
    let mut opt = String::from("core.hooksPath=");
    opt.push_str(&dir.to_string_lossy().replace('\\', "/"));
    Ok(opt)
}

fn make_empty_dir() -> io::Result<PathBuf> {
    let base = std::env::temp_dir();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    for i in 0..100u32 {
        let dir = base.join(format!("tide-nohooks-{}-{nanos:x}-{i}", std::process::id()));
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut b = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            b.mode(0o700);
        }
        match b.create(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("no free name for the empty hooks dir"))
}

/// Removes this process's empty hooks directory. Best effort; the binary calls it on exit so
/// short-lived hook processes do not leave one empty directory each in the temp dir.
pub fn cleanup() {
    if let Some(Ok(dir)) = HOOKS_DIR.get() {
        let _ = fs::remove_dir(dir);
    }
}
