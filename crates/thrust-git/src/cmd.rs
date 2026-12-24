use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use fs4::fs_std::FileExt;

use crate::GitError;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
/// Backoff for another git process holding `index.lock` or a config lock.
const LOCK_RETRIES_MS: [u64; 3] = [100, 300, 900];
/// How long to keep reading output after git exits, for pipes a background child still holds.
const READER_GRACE: Duration = Duration::from_secs(2);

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

    /// Where git starts: `cwd`, or the folder holding it when `cwd` is a repository's `.git`.
    /// Both name the same repository, but git before 2.45 refuses to start inside `.git` when
    /// `safe.bareRepository` is `explicit`.
    fn start_dir(&self) -> &Path {
        match self.cwd.parent() {
            Some(dir) if self.cwd.file_name().is_some_and(|n| n == ".git") => dir,
            _ => &self.cwd,
        }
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
    /// `<common-dir>/thrust-worktree.lock`, so two thrust processes never add, move or prune
    /// worktrees of one repo at the same time. The lock is released when the call returns.
    pub fn run_admin(&self, args: &[&str]) -> Result<Output, GitError> {
        if args.first() != Some(&"worktree") {
            return self.run(args);
        }
        let lock = lock_file(&self.common_dir()?.join("thrust-worktree.lock"))?;
        let out = self.run(args);
        drop(lock);
        out
    }

    /// The repository's common git directory (`rev-parse --git-common-dir`), absolute. Asked of
    /// git once per directory and process: it never changes while the directory exists, and a
    /// merge asks for it several times per item, at one process start each.
    pub fn common_dir(&self) -> Result<PathBuf, GitError> {
        static CACHE: Mutex<Vec<(PathBuf, PathBuf)>> = Mutex::new(Vec::new());
        let cached = |cwd: &Path| {
            CACHE
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .find(|(k, _)| k == cwd)
                .map(|(_, v)| v.clone())
        };
        if let Some(c) = cached(&self.cwd).filter(|c| c.is_dir()) {
            return Ok(c);
        }
        let common = self
            .run(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?
            .text();
        // Git < 2.31 echoes `--path-format=absolute` instead of a path.
        let common = crate::repo::absolute_or_too_old(common.trim())?;
        let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        cache.retain(|(k, _)| k != &self.cwd);
        cache.push((self.cwd.clone(), common.clone()));
        Ok(common)
    }

    /// Starts `git maintenance run --auto` and does not wait for it. Best effort: git decides
    /// whether there is anything to do, and a failure only leaves it for the next time.
    pub fn maintain(&self) {
        let Ok(hooks) = hooks_path_option() else {
            return;
        };
        let mut cmd = Command::new(git_program());
        cmd.args(["-c", &hooks, "maintenance", "run", "--auto", "--quiet"])
            .current_dir(self.start_dir())
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        hide_window(&mut cmd);
        if let Ok(mut child) = cmd.spawn() {
            thread::spawn(move || child.wait());
        }
    }

    fn run_once(&self, args: &[&str]) -> Result<Output, GitError> {
        let mut cmd = Command::new(git_program());
        cmd.arg("-c").arg(hooks_path_option()?).args([
            "-c",
            "core.autocrlf=false",
            "-c",
            "core.quotepath=false",
            // Housekeeping after a commit or merge is a process each time: a merge run starts it
            // once at its end instead ([`Git::maintain`]).
            "-c",
            "maintenance.auto=false",
        ]);
        if cfg!(windows) {
            cmd.args(["-c", "core.longpaths=true"]);
        }
        cmd.args(args)
            .current_dir(self.start_dir())
            .env("GIT_TERMINAL_PROMPT", "0")
            // Callers match stderr text ("not a git repository", "index.lock"), so git must
            // speak untranslated English whatever the user's locale is.
            .env("LC_ALL", "C")
            .env("LANGUAGE", "C")
            .env("LANG", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        hide_window(&mut cmd);

        let mut child = cmd.spawn().map_err(GitError::Spawn)?;
        // Drain both pipes on threads so a chatty git never blocks on a full pipe while we wait.
        let (closed_tx, closed_rx) = mpsc::channel::<()>();
        let out_reader = drain(child.stdout.take(), Some(closed_tx));
        let err_reader = drain(child.stderr.take(), None);

        let start = Instant::now();
        let mut poll = Duration::from_millis(1);
        // Until git closes stdout, wait on that (it wakes us the moment git exits) instead of
        // sleeping a whole poll interval; after it, git is exiting: poll at 1 ms.
        let mut stdout_open = true;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            let elapsed = start.elapsed();
            if elapsed >= self.timeout {
                // TODO: this kills only git, not the children it started (sh, ssh, helpers);
                // the process-tree kill (Job Object / process group) lives in `thrust::proc`.
                let _ = child.kill();
                let _ = child.wait();
                // The readers are not joined: a grandchild (ssh, a credential helper) may
                // still hold the pipes open, and the caller must not wait on it.
                return Err(GitError::Timeout {
                    args: args.join(" "),
                    after: self.timeout,
                });
            }
            let wait = poll.min(self.timeout - elapsed);
            if stdout_open {
                if let Err(mpsc::RecvTimeoutError::Disconnected) = closed_rx.recv_timeout(wait) {
                    stdout_open = false;
                    poll = Duration::from_millis(1);
                    continue;
                }
                poll = (poll * 2).min(Duration::from_millis(20));
            } else {
                thread::sleep(wait);
            }
        };

        // git has exited, but a background child it started (fsmonitor, a credential helper,
        // `gc --auto`) may inherit the pipes and keep them open: wait a bounded time for EOF,
        // then return what was read.
        let deadline = Instant::now() + READER_GRACE;
        let stdout = out_reader.finish(deadline);
        let stderr = String::from_utf8_lossy(&err_reader.finish(deadline)).into_owned();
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

/// A pipe being read to EOF on its own thread. Bytes arrive in chunks so that a reader
/// stuck behind a pipe held open by a grandchild still hands back what it has read.
struct Drain {
    rx: mpsc::Receiver<Vec<u8>>,
}

impl Drain {
    /// Everything read until EOF or `deadline`, whichever comes first. A reader still blocked
    /// at the deadline is left detached; it ends when the last holder closes the pipe.
    fn finish(self, deadline: Instant) -> Vec<u8> {
        let mut buf = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(chunk) => buf.extend_from_slice(&chunk),
                Err(_) => return buf,
            }
        }
    }
}

/// Reads `pipe` to its end on a thread. `closed` is dropped when the thread ends, so its
/// receiver learns the pipe closed (git exited, or closed its output) without polling.
fn drain<R: Read + Send + 'static>(pipe: Option<R>, closed: Option<mpsc::Sender<()>>) -> Drain {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _closed = closed;
        let Some(mut p) = pipe else { return };
        let mut chunk = [0u8; 8192];
        loop {
            match p.read(&mut chunk) {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    if tx.send(chunk[..n].to_vec()).is_err() {
                        return;
                    }
                }
            }
        }
    });
    Drain { rx }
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

/// The git binary to start. On Windows, Git for Windows puts a launcher on PATH
/// (`<prefix>\cmd\git.exe`) that starts the real `<prefix>\mingw64\bin\git.exe` as a second
/// process: about 13 ms more per call, and a merge makes ~30 calls per task. When PATH leads
/// to that launcher and the real binary sits beside it, thrust starts the real one. Thrust runs
/// no network git command, so the PATH entries the launcher adds for ssh and credential helpers
/// are not needed. Found by looking at files only: no process is started to find it.
fn git_program() -> &'static std::ffi::OsStr {
    static PROGRAM: OnceLock<PathBuf> = OnceLock::new();
    PROGRAM
        .get_or_init(|| {
            if cfg!(windows) {
                std::env::var_os("PATH")
                    .and_then(|p| real_git_beside_launcher(std::env::split_paths(&p)))
                    .unwrap_or_else(|| PathBuf::from("git"))
            } else {
                PathBuf::from("git")
            }
        })
        .as_os_str()
}

/// The first `git.exe` along `dirs`; when it is Git for Windows' launcher in `<prefix>\cmd` or
/// `<prefix>\bin`, the real `<prefix>\mingw64\bin\git.exe` (or `clangarm64`, `mingw32`) if
/// present. `None` when the first `git.exe` is not a launcher, or git is not on PATH.
fn real_git_beside_launcher(dirs: impl Iterator<Item = PathBuf>) -> Option<PathBuf> {
    let first = dirs.map(|d| d.join("git.exe")).find(|f| f.is_file())?;
    let dir = first.parent()?;
    let name = dir.file_name()?.to_str()?.to_ascii_lowercase();
    if name != "cmd" && name != "bin" {
        return None;
    }
    let prefix = dir.parent()?;
    // `<prefix>\bin` is a launcher only in the Git for Windows layout, next to `mingw64` etc.
    ["mingw64", "clangarm64", "mingw32"]
        .iter()
        .map(|m| prefix.join(m).join("bin").join("git.exe"))
        .find(|real| real.is_file() && real != &first)
}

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
        let dir = base.join(format!(
            "thrust-nohooks-{}-{nanos:x}-{i}",
            std::process::id()
        ));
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

#[cfg(test)]
mod git_program_tests {
    use super::*;

    #[test]
    fn the_real_git_replaces_the_git_for_windows_launcher() {
        let t = tempfile::tempdir().unwrap();
        let mk = |rel: &str| {
            let p = t.path().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, b"").unwrap();
            p
        };
        let launcher = mk("Git/cmd/git.exe");
        let real = mk("Git/mingw64/bin/git.exe");
        let other = mk("other/git.exe");
        let none = t.path().join("empty");
        let found = |ds: &[&Path]| {
            real_git_beside_launcher(
                ds.iter()
                    .map(|d| d.to_path_buf())
                    .collect::<Vec<_>>()
                    .into_iter(),
            )
        };
        assert_eq!(
            found(&[&none, launcher.parent().unwrap()]),
            Some(real.clone())
        );
        // The first git on PATH wins: a git that is not a launcher is used as it is.
        assert_eq!(
            found(&[other.parent().unwrap(), launcher.parent().unwrap()]),
            None
        );
        assert_eq!(
            found(&[real.parent().unwrap()]),
            None,
            "already the real binary"
        );
        assert_eq!(found(&[&none]), None, "no git on PATH");
        std::fs::remove_file(&real).unwrap();
        assert_eq!(
            found(&[launcher.parent().unwrap()]),
            None,
            "launcher alone stays"
        );
    }
}
