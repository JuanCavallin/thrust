//! `thrust check` and the `run_check` / `check_output` MCP tools: a worker runs one of the repo's
//! commands (`.thrust/commands.json`) in its worktree and reads a digest; the full output stays
//! behind a handle, paged on request.
//!
//! The command comes from the repo's `.thrust/commands.json`, else the board (`verify`, then
//! `check`, for tests; `check` for a build or lint); the caller adds only a filter word. It runs
//! in the caller's checkout (the git toplevel of the working directory) without a shell and
//! without billing keys. The full output goes to `.thrust/out/<handle>.log`, kept out of
//! `git status` and dropped after [`LOG_TTL`].

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use thrust_core::{commands, digest};
use thrust_git::Git;

use super::{BoardError, Code, Result, Service};
use crate::proc::{EnvPolicy, RunSpec, run_bounded};

/// Where the logs go, relative to the checkout.
pub const OUT_DIR: &str = ".thrust/out";
/// How long a log stays readable.
pub const LOG_TTL: Duration = Duration::from_secs(30 * 60);
/// How long a check may run.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Bytes of output a run keeps (the tail, when longer).
const OUTPUT_CAP: usize = 8 * 1024 * 1024;
/// Characters of digest text a check returns.
const DIGEST_CHARS: usize = 4_000;
/// Characters of one page of `check_output`.
const PAGE_CHARS: usize = 8_000;
/// The longest filter accepted.
const FILTER_MAX: usize = 200;

fn invalid(msg: impl Into<String>) -> BoardError {
    BoardError::new(Code::Invalid, msg)
}

fn io_err(what: &str, path: &Path, e: std::io::Error) -> BoardError {
    BoardError::new(
        Code::Unavailable,
        format!("cannot {what} {}: {e}", path.display()),
    )
}

/// The checkout a check runs in: the git toplevel of the working directory, else the
/// directory itself.
fn checkout() -> Result<PathBuf> {
    let cwd = std::env::current_dir()
        .map_err(|e| BoardError::new(Code::Unavailable, format!("no working directory: {e}")))?;
    let top = Git::new(&cwd)
        .run(&["rev-parse", "--show-toplevel"])
        .ok()
        .map(|o| PathBuf::from(o.text().trim()))
        .filter(|p| p.is_dir());
    Ok(top.unwrap_or(cwd))
}

/// The argv for `kind`: the repo's command, else the board's.
fn command_for(svc: &Service<'_>, board_id: &str, root: &Path, kind: &str) -> Result<Vec<String>> {
    let repo = commands::load(root).map_err(invalid)?;
    let from_repo = repo.and_then(|c| match kind {
        "test" => c.test,
        "build" => c.build,
        "lint" => c.lint,
        _ => None,
    });
    if let Some(argv) = from_repo {
        return Ok(argv);
    }
    let verify = if kind == "test" {
        svc.get_board(board_id)?.and_then(|b| b.verify_run_argv())
    } else {
        None
    };
    let argv = match verify {
        Some(v) => Some(v),
        None => svc.board_check(board_id)?,
    };
    argv.ok_or_else(|| {
        invalid(format!(
            "no {kind} command: add \"{kind}\" to {}",
            commands::COMMANDS_FILE
        ))
    })
}

/// A filter as one argv word: not empty, not a flag, no control characters.
fn check_filter(f: &str) -> Result<&str> {
    let f = f.trim();
    if f.is_empty() || f.starts_with('-') || f.chars().any(char::is_control) || f.len() > FILTER_MAX
    {
        return Err(invalid(format!(
            "--filter must be a test name or path: not empty, not starting with '-', at most {FILTER_MAX} bytes"
        )));
    }
    Ok(f)
}

/// A handle names a log file: ASCII letters, digits and dashes only.
fn check_handle(h: &str) -> Result<&str> {
    let ok =
        !h.is_empty() && h.len() <= 64 && h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if !ok {
        return Err(invalid(format!("not a check handle: {h}")));
    }
    Ok(h)
}

fn new_handle(kind: &str) -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    format!("{kind}-{ms}-{}", std::process::id())
}

fn expired(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_none_or(|age| age > LOG_TTL)
}

/// Removes the expired logs in `dir`; best effort.
fn prune(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x == "log") && expired(&p) {
            let _ = std::fs::remove_file(&p);
        }
    }
}

/// Runs the `kind` command (`test`, `build` or `lint`) for `task_id`, narrowed by `filter` when
/// given. Returns the digest and the handle of the full output.
pub fn run_check(
    svc: &Service<'_>,
    task_id: &str,
    kind: &str,
    filter: Option<&str>,
) -> Result<Value> {
    if !matches!(kind, "test" | "build" | "lint") {
        return Err(invalid(format!(
            "unknown check kind {kind}: test, build or lint"
        )));
    }
    let task = svc
        .get_task(task_id)?
        .ok_or_else(|| BoardError::new(Code::NotFound, format!("no task {task_id}")))?;
    let filter = filter.map(check_filter).transpose()?;
    let root = checkout()?;
    let mut argv = command_for(svc, &task.board_id, &root, kind)?;
    if let Some(f) = filter {
        argv.push(f.to_owned());
    }

    let r = run_bounded(RunSpec {
        argv: argv.iter().map(OsString::from).collect(),
        cwd: root.clone(),
        // A repo command may run `claude`: no billing key reaches it.
        env: EnvPolicy::StripBilling,
        stdin: None,
        timeout: CHECK_TIMEOUT,
        output_cap: OUTPUT_CAP,
    });
    let mut log = r.output_tail;
    if r.timed_out {
        log.push_str(&format!(
            "\n[thrust: timed out after {}s]\n",
            CHECK_TIMEOUT.as_secs()
        ));
    }

    // Keep the logs out of `git status` (rooted, so per worktree); a repo without git skips it.
    let _ = super::merge::ensure_excluded(&Git::new(&root), &[format!("/{OUT_DIR}/")]);
    let dir = root.join(OUT_DIR);
    std::fs::create_dir_all(&dir).map_err(|e| io_err("create", &dir, e))?;
    prune(&dir);
    let handle = new_handle(kind);
    let path = dir.join(format!("{handle}.log"));
    std::fs::write(&path, &log).map_err(|e| io_err("write", &path, e))?;

    let d = digest::digest(&log, DIGEST_CHARS).map_err(invalid)?;
    Ok(json!({
        "kind": kind,
        "task": task.id,
        "argv": argv,
        "exit": r.exit,
        "ok": r.exit == 0,
        "timedOut": r.timed_out,
        "truncated": log.len() >= OUTPUT_CAP,
        "handle": handle,
        "digest": d,
        "more": format!("check_output {handle} with failure <n> (1 to {}) or page <n>", d.failing.len().max(1)),
    }))
}

/// The output behind `handle`: one failure (1-based) or one page of it.
pub fn check_output(
    svc: &Service<'_>,
    handle: &str,
    failure: Option<usize>,
    page: Option<usize>,
) -> Result<Value> {
    let _ = svc;
    let handle = check_handle(handle)?;
    if failure.is_some() && page.is_some() {
        return Err(invalid("give --failure or --page, not both"));
    }
    let path = checkout()?.join(OUT_DIR).join(format!("{handle}.log"));
    let gone = || {
        BoardError::new(
            Code::NotFound,
            format!(
                "no output for handle {handle} (logs expire after 30 min): run the check again"
            ),
        )
    };
    if !path.is_file() || expired(&path) {
        return Err(gone());
    }
    let log = std::fs::read_to_string(&path).map_err(|e| io_err("read", &path, e))?;

    if let Some(n) = failure {
        let all = digest::failures(&log);
        let Some((id, body)) = all.get(n.saturating_sub(1)) else {
            return Err(BoardError::new(
                Code::NotFound,
                format!(
                    "{handle} has {} failure(s) with output; asked for {n}",
                    all.len()
                ),
            ));
        };
        return Ok(json!({
            "handle": handle,
            "failure": n,
            "failures": all.len(),
            "test": id,
            "text": digest::head_tail(body, PAGE_CHARS),
        }));
    }

    let pages = paginate(&log);
    let n = page.unwrap_or(1);
    let Some(text) = pages.get(n - 1) else {
        return Err(BoardError::new(
            Code::NotFound,
            format!("{handle} has {} page(s); asked for {n}", pages.len()),
        ));
    };
    Ok(json!({
        "handle": handle,
        "page": n,
        "pages": pages.len(),
        "text": text,
    }))
}

/// `log` in pages of at most [`PAGE_CHARS`] characters, split between lines (a longer line is
/// split inside). An empty log is one empty page.
fn paginate(log: &str) -> Vec<String> {
    let mut pages = Vec::new();
    let mut cur = String::new();
    let mut len = 0;
    for line in log.split_inclusive('\n') {
        let mut rest = line;
        loop {
            let n = rest.chars().count();
            if len + n <= PAGE_CHARS {
                cur.push_str(rest);
                len += n;
                break;
            }
            if len > 0 {
                pages.push(std::mem::take(&mut cur));
                len = 0;
                continue;
            }
            let cut = rest
                .char_indices()
                .nth(PAGE_CHARS)
                .map_or(rest.len(), |(i, _)| i);
            pages.push(rest[..cut].to_owned());
            rest = &rest[cut..];
        }
    }
    if len > 0 || pages.is_empty() {
        pages.push(cur);
    }
    pages
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_split_between_lines_and_cover_everything() {
        let log: String = (0..3000).map(|i| format!("line {i}\n")).collect();
        let pages = paginate(&log);
        assert!(pages.len() > 1);
        assert!(pages.iter().all(|p| p.chars().count() <= PAGE_CHARS));
        assert!(pages.iter().all(|p| p.ends_with('\n')));
        assert_eq!(pages.concat(), log);
        let long = "z".repeat(PAGE_CHARS * 2 + 5);
        let pages = paginate(&long);
        assert_eq!(pages.len(), 3);
        assert_eq!(pages.concat(), long);
        assert_eq!(paginate(""), vec![String::new()]);
    }

    #[test]
    fn filters_and_handles_are_checked() {
        assert!(check_filter("a::b").is_ok());
        assert!(check_filter("--config=x").is_err());
        assert!(check_filter("  ").is_err());
        assert!(check_filter("a\nb").is_err());
        assert!(check_handle("test-1-2").is_ok());
        assert!(check_handle("../x").is_err());
        assert!(check_handle("a/b").is_err());
        assert!(check_handle("").is_err());
    }
}
