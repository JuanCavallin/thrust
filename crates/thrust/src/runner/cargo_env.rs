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
//! A `CARGO_TARGET_DIR` or `CARGO_BUILD_JOBS` the run already has is left alone.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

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
    let mut c = Command::new("cargo");
    c.arg("clean").arg("--offline").arg("--locked");
    for n in &names {
        c.args(["-p", n]);
    }
    let status = c
        .current_dir(worktree)
        .env("CARGO_TARGET_DIR", target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "cargo clean of the workspace packages failed in {}",
            target.display()
        )))
    }
}

/// The workspace's own package names (`cargo metadata --no-deps`).
fn members(worktree: &Path) -> std::io::Result<Vec<String>> {
    let out = Command::new("cargo")
        .args([
            "metadata",
            "--no-deps",
            "--offline",
            "--format-version",
            "1",
        ])
        .current_dir(worktree)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;
    if !out.status.success() {
        return Err(std::io::Error::other("cargo metadata failed"));
    }
    Ok(package_names(&out.stdout))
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
