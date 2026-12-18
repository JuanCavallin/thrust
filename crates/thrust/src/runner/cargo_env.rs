//! Cargo settings for a headless session in a Rust repo: a warm target dir per worker slot and
//! a share of the machine's build jobs.
//!
//! Every task gets a fresh worktree, so with the default `target/` inside it each session built
//! the whole workspace cold (several GB and minutes per task). A session instead builds in
//! `<git common dir>/thrust-target/w<slot>`, where `<slot>` is its port block: no other live
//! session holds it, so two sessions never share a dir (a shared dir fails on Windows when one
//! build replaces an `.exe` another is running). Registry dependencies, most of a cold build,
//! stay warm from task to task. Inside the git dir no `git status` ever sees the dir, so the
//! main checkout stays clean for the merge queue whatever the repo ignores.
//!
//! A dir last used by another worktree first loses the workspace's own packages
//! (`cargo clean -p <member>...`): their artifacts were built from the other worktree's paths
//! (fixtures, `CARGO_MANIFEST_DIR`), and a run against them fails on files that are gone. The
//! clean is `--locked`: a repo without a committed lockfile gets no new one in the worktree, and
//! its sessions build in the worktree's own target dir instead.
//!
//! A worktree-pool slot (`.thrust/worktrees/pool-<n>` or `pool-base`) gets no slot dir: it keeps
//! its own persistent `target/` from task to task, needs no `cargo clean -p`, and the merge gate's
//! verify in the same slot reuses those artifacts.
//!
//! A `CARGO_TARGET_DIR`, `CARGO_BUILD_JOBS` or `CARGO_INCREMENTAL` the run already has is left
//! alone.
//!
//! The cargo calls made here (`cargo clean`, `cargo metadata`) run bounded, in their own process
//! tree: a hung rustc holding the build-dir lock (seen after a full disk) makes cargo print
//! "Blocking waiting for file lock" and wait for ever, and the runner calls them before it
//! starts a session. After [`PREP_TIMEOUT`] the tree is killed and the dir is not used.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::Value;

use crate::proc::{EnvPolicy, RunSpec, run_bounded};

/// The longest a cargo call made while readying a session's target dir may take: both are
/// local and fast, so more than this means a lock a hung build holds.
pub const PREP_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// What `cargo metadata` of a large workspace may print.
const METADATA_CAP: usize = 16 * 1024 * 1024;

/// Whose worktree a slot dir last built, inside the dir.
const MARKER: &str = ".thrust-worktree";

/// The build jobs a session gets when it shares the machine with `others` sessions: the CPUs
/// split evenly, at least 2.
pub fn build_jobs(cpus: usize, others: usize) -> usize {
    (cpus / (others + 1)).max(2)
}

/// Whether the run's environment (or the session's extra variables) already sets `var`.
pub fn is_set(extra: &[(OsString, OsString)], var: &str) -> bool {
    extra.iter().any(|(k, _)| k == var) || std::env::var_os(var).is_some()
}

/// The slot's warm target dir for a session in `worktree`, or `None` when the worktree is not a
/// Cargo project, is a worktree-pool slot (it builds in its own `target/`) or its git dir cannot
/// be found.
pub fn slot_target(worktree: &Path, slot: u16) -> Option<PathBuf> {
    if !worktree.join("Cargo.toml").is_file() || is_pool_slot(worktree) {
        return None;
    }
    let out = Command::new("git")
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .current_dir(worktree)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let common = PathBuf::from(String::from_utf8(out.stdout).ok()?.trim());
    Some(common.join("thrust-target").join(format!("w{slot}")))
}

/// Whether `worktree` is a worktree-pool slot of its repo.
fn is_pool_slot(worktree: &Path) -> bool {
    let git = thrust_git::Git::new(worktree);
    crate::service::merge::main_worktree(&git)
        .is_ok_and(|main| crate::service::merge::pool::is_slot(&main, worktree))
}

/// Readies `target` for `worktree`: when another worktree built in it last, removes the
/// workspace's own packages (dependencies stay), then records `worktree`. An error leaves the
/// dir unmarked, so the next session cleans again.
pub fn prepare(target: &Path, worktree: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(target)?;
    let marker = target.join(MARKER);
    let me = worktree.to_string_lossy().into_owned();
    let last = std::fs::read_to_string(&marker).ok();
    if last.as_deref().is_some_and(|l| l.trim() != me) {
        let _ = std::fs::remove_file(&marker);
        clean_members(target, worktree)?;
    }
    std::fs::write(&marker, me)
}

/// `cargo clean -p <member>...` for the workspace members of `worktree`, in `target`.
fn clean_members(target: &Path, worktree: &Path) -> std::io::Result<()> {
    let names = members(worktree)?;
    if names.is_empty() {
        return Ok(());
    }
    let mut argv: Vec<OsString> = ["cargo", "clean", "--offline", "--locked"]
        .map(OsString::from)
        .into();
    for n in &names {
        argv.extend([OsString::from("-p"), OsString::from(n)]);
    }
    bounded(
        argv,
        worktree,
        vec![("CARGO_TARGET_DIR".into(), target.as_os_str().to_owned())],
        PREP_TIMEOUT,
        64 * 1024,
    )
    .map(|_| ())
    .map_err(|e| {
        io::Error::new(
            e.kind(),
            format!(
                "cargo clean of the workspace packages failed in {}: {e}",
                target.display()
            ),
        )
    })
}

/// The workspace's own package names (`cargo metadata --no-deps`).
fn members(worktree: &Path) -> io::Result<Vec<String>> {
    let argv = [
        "cargo",
        "metadata",
        "--no-deps",
        "--offline",
        "--format-version",
        "1",
    ]
    .map(OsString::from)
    .into();
    let out = bounded(argv, worktree, Vec::new(), PREP_TIMEOUT, METADATA_CAP)
        .map_err(|e| io::Error::new(e.kind(), format!("cargo metadata failed: {e}")))?;
    // The JSON is the one line that starts with `{`; cargo's warnings share the stream.
    let json = out.lines().find(|l| l.starts_with('{')).unwrap_or_default();
    Ok(package_names(json.as_bytes()))
}

/// Runs `argv` in `cwd` with `set` on top of the environment, no shell, in its own process tree,
/// killed (the whole tree) after `timeout`. Its combined output on success; an error carrying
/// the output's tail on a failed exit, and `TimedOut` when the tree had to be killed.
fn bounded(
    argv: Vec<OsString>,
    cwd: &Path,
    set: Vec<(OsString, OsString)>,
    timeout: Duration,
    output_cap: usize,
) -> io::Result<String> {
    let r = run_bounded(RunSpec {
        argv,
        cwd: cwd.to_path_buf(),
        env: EnvPolicy::Inherit.with_overrides(set, Vec::new()),
        stdin: None,
        timeout,
        output_cap,
    });
    if r.timed_out {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!(
                "timed out after {}s and was killed (a hung build may hold cargo's build-dir lock)",
                timeout.as_secs()
            ),
        ));
    }
    if r.exit != 0 {
        let tail: String = r.output_tail.trim().chars().rev().take(300).collect();
        let tail: String = tail.chars().rev().collect();
        return Err(io::Error::other(format!("exit {}: {tail}", r.exit)));
    }
    Ok(r.output_tail)
}

fn package_names(metadata: &[u8]) -> Vec<String> {
    serde_json::from_slice::<Value>(metadata)
        .ok()
        .and_then(|v| v.get("packages").and_then(Value::as_array).cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|p| p.get("name").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_split_the_cpus_and_keep_two() {
        assert_eq!(build_jobs(16, 0), 16);
        assert_eq!(build_jobs(16, 1), 8);
        assert_eq!(build_jobs(16, 5), 2);
        assert_eq!(build_jobs(16, 12), 2);
        assert_eq!(build_jobs(1, 0), 2);
    }

    #[test]
    fn a_hung_cargo_call_is_killed_at_its_timeout() {
        let dir = tempfile::tempdir().unwrap();
        // Stands in for cargo blocked on a lock a hung rustc holds.
        let hung: Vec<OsString> = if cfg!(windows) {
            [
                "powershell",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Start-Sleep 60",
            ]
            .map(OsString::from)
            .into()
        } else {
            ["sh", "-c", "sleep 60"].map(OsString::from).into()
        };
        let t = std::time::Instant::now();
        let e = bounded(
            hung,
            dir.path(),
            Vec::new(),
            Duration::from_millis(400),
            1024,
        )
        .expect_err("it never ends by itself");
        assert_eq!(e.kind(), io::ErrorKind::TimedOut, "{e}");
        assert!(e.to_string().contains("build-dir lock"), "{e}");
        assert!(t.elapsed() < Duration::from_secs(30), "{:?}", t.elapsed());
    }

    #[test]
    fn a_failed_call_says_how_and_a_good_one_returns_its_output() {
        let dir = tempfile::tempdir().unwrap();
        let echo: Vec<OsString> = if cfg!(windows) {
            ["cmd", "/c", "echo", "hello"].map(OsString::from).into()
        } else {
            ["sh", "-c", "echo hello"].map(OsString::from).into()
        };
        let out = bounded(echo, dir.path(), Vec::new(), PREP_TIMEOUT, 1024).unwrap();
        assert!(out.contains("hello"), "{out}");
        let fail: Vec<OsString> = if cfg!(windows) {
            ["cmd", "/c", "exit", "3"].map(OsString::from).into()
        } else {
            ["sh", "-c", "exit 3"].map(OsString::from).into()
        };
        let e = bounded(fail, dir.path(), Vec::new(), PREP_TIMEOUT, 1024).unwrap_err();
        assert!(e.to_string().contains("exit 3"), "{e}");
        let missing: Vec<OsString> = vec!["thrust-no-such-program".into()];
        assert!(bounded(missing, dir.path(), Vec::new(), PREP_TIMEOUT, 1024).is_err());
    }

    #[test]
    fn package_names_read_cargo_metadata() {
        let m = br#"{"packages":[{"name":"thrust-core"},{"name":"thrust-board"}]}"#;
        assert_eq!(package_names(m), ["thrust-core", "thrust-board"]);
        assert!(package_names(b"not json").is_empty());
    }

    #[test]
    fn prepare_marks_a_new_dir_and_keeps_it_for_the_same_worktree() {
        let d = tempfile::tempdir().unwrap();
        let target = d.path().join("t");
        let wt = d.path().join("wt");
        prepare(&target, &wt).unwrap();
        let mark = std::fs::read_to_string(target.join(MARKER)).unwrap();
        assert_eq!(mark, wt.to_string_lossy());
        // The same worktree again: nothing to clean, still marked.
        std::fs::write(target.join("keep"), "x").unwrap();
        prepare(&target, &wt).unwrap();
        assert!(target.join("keep").exists());
    }

    #[test]
    fn slot_target_needs_a_cargo_project() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(slot_target(d.path(), 1), None);
    }
}
