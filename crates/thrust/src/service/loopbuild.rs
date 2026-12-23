//! The binary `thrust loop` runs from in thrust's own checkout: a copy per commit under
//! `~/.thrust/loop/bin`, so landing a change never replaces the loop that landed it. A new build
//! is adopted between boards, after the approved verify command passed on it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thrust_git::Git;

use super::setup::write_atomic;
use crate::proc::{EnvPolicy, RunSpec, run_bounded};

/// The exit code of a loop that wants to be started again on the build it adopted.
pub const EXIT_ADOPT: i32 = 86;
/// The exit code of a loop that found another one running: no fault of its build.
pub const EXIT_HELD: i32 = 87;
/// Set for the loop process the supervisor starts.
pub const CHILD_ENV: &str = "THRUST_LOOP_CHILD";

const CHECK_TIMEOUT: Duration = Duration::from_secs(2 * 60 * 60);
const SCHEMA_FILE: &str = "crates/thrust-store/src/schema.rs";

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Builds {
    /// The commit the loop runs.
    pub current: Option<String>,
    pub previous: Option<String>,
    /// The last commit that was not adopted; it is not tried again.
    pub refused: Option<String>,
}

fn dir(home: &Path) -> PathBuf {
    home.join("loop")
}

pub fn read(home: &Path) -> Builds {
    std::fs::read_to_string(dir(home).join("builds.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn write(home: &Path, b: &Builds) -> Result<(), String> {
    std::fs::create_dir_all(dir(home)).map_err(|e| e.to_string())?;
    let text = serde_json::to_string_pretty(b).map_err(|e| e.to_string())?;
    write_atomic(&dir(home).join("builds.json"), &text).map_err(|e| e.to_string())
}

/// Where the build of a commit is.
pub fn binary(home: &Path, build: &str) -> PathBuf {
    dir(home)
        .join("bin")
        .join(build)
        .join(format!("thrust{}", std::env::consts::EXE_SUFFIX))
}

/// The tip of the main branch, when the loop does not run it and did not refuse it. What is
/// checked out in `root` does not matter: it may be a branch that never lands.
pub fn newer(root: &Path, home: &Path) -> Option<String> {
    let head = super::landings::main_tip(&Git::new(root)).ok()??;
    let b = read(home);
    let known = [&b.current, &b.refused]
        .into_iter()
        .flatten()
        .any(|k| *k == head);
    (!known && !head.is_empty()).then_some(head)
}

/// Drops a build that does not start, for the one before it. `None` when there is none: the loop
/// then runs from the installed binary.
pub fn roll_back(home: &Path) -> Result<Option<PathBuf>, String> {
    let b = read(home);
    write(
        home,
        &Builds {
            refused: b.current,
            current: b.previous.clone(),
            previous: None,
        },
    )?;
    Ok(b.previous.map(|p| binary(home, &p)))
}

/// Checks and builds a commit in a worktree of its own and makes it the loop's binary.
pub fn adopt(root: &Path, home: &Path, build: &str, verify: &[String]) -> Result<PathBuf, String> {
    let out = make(root, home, build, verify);
    let mut b = read(home);
    match &out {
        Ok(_) => {
            b.previous = b.current.take();
            b.current = Some(build.to_owned());
            b.refused = None;
        }
        Err(_) => b.refused = Some(build.to_owned()),
    }
    write(home, &b)?;
    if out.is_ok() {
        prune(home, &b);
    }
    out
}

fn make(root: &Path, home: &Path, build: &str, verify: &[String]) -> Result<PathBuf, String> {
    let git = Git::new(root);
    let schema = git
        .run(&["show", &format!("{build}:{SCHEMA_FILE}")])
        .map_err(|e| e.to_string())?;
    if schema_version(&schema.text()) != Some(thrust_store::SCHEMA_VERSION) {
        return Err("it changes the database schema; install it yourself".into());
    }
    let tree = dir(home).join("build");
    let path = tree.to_string_lossy().into_owned();
    // Left by a crash.
    let _ = git.run(&["worktree", "remove", "--force", &path]);
    let _ = git.run(&["worktree", "prune"]);
    git.run(&["worktree", "add", "--detach", &path, build])
        .map_err(|e| e.to_string())?;
    let built = check_and_copy(&tree, home, build, verify);
    let _ = git.run(&["worktree", "remove", "--force", &path]);
    built
}

fn check_and_copy(
    tree: &Path,
    home: &Path,
    build: &str,
    verify: &[String],
) -> Result<PathBuf, String> {
    let target = dir(home).join("target");
    let run = |argv: &[&str]| {
        let out = run_bounded(RunSpec {
            argv: argv.iter().map(Into::into).collect(),
            cwd: tree.to_owned(),
            env: EnvPolicy::StripBilling.with_overrides(
                vec![("CARGO_TARGET_DIR".into(), target.clone().into())],
                vec!["THRUST_SESSION".into(), "THRUST_BOARD_DB".into()],
            ),
            stdin: None,
            timeout: CHECK_TIMEOUT,
            output_cap: 64 << 10,
        });
        if out.timed_out || out.exit != 0 {
            let tail = out.output_tail.trim();
            let mut at = tail.len().saturating_sub(300);
            while !tail.is_char_boundary(at) {
                at += 1;
            }
            return Err(format!("{} failed: {}", argv.join(" "), &tail[at..]));
        }
        Ok(())
    };
    let verify: Vec<&str> = verify.iter().map(String::as_str).collect();
    run(&verify)?;
    run(&["cargo", "build", "--release", "-p", "thrust-board"])?;
    let to = binary(home, build);
    let from = target
        .join("release")
        .join(to.file_name().unwrap_or_default());
    std::fs::create_dir_all(to.parent().unwrap_or(home)).map_err(|e| e.to_string())?;
    std::fs::copy(&from, &to).map_err(|e| format!("{}: {e}", from.display()))?;
    Ok(to)
}

fn schema_version(text: &str) -> Option<i64> {
    let (_, rest) = text.split_once("const SCHEMA_VERSION")?;
    let (_, value) = rest.split_once('=')?;
    value.split(';').next()?.trim().parse().ok()
}

/// Removes every copy but the current and the previous one.
fn prune(home: &Path, b: &Builds) {
    let Ok(list) = std::fs::read_dir(dir(home).join("bin")) else {
        return;
    };
    for d in list.flatten() {
        let name = d.file_name().to_string_lossy().into_owned();
        if ![&b.current, &b.previous]
            .into_iter()
            .flatten()
            .any(|k| *k == name)
        {
            // One still running on Windows stays until the next time.
            let _ = std::fs::remove_dir_all(d.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_first_build_that_does_not_start_leaves_the_installed_binary() {
        let home = tempfile::tempdir().unwrap();
        let set = |current: &str, previous: Option<&str>| {
            let b = Builds {
                current: Some(current.into()),
                previous: previous.map(Into::into),
                refused: None,
            };
            write(home.path(), &b).unwrap();
        };
        set("b", Some("a"));
        assert_eq!(
            roll_back(home.path()).unwrap(),
            Some(binary(home.path(), "a"))
        );
        assert_eq!(read(home.path()).refused.as_deref(), Some("b"));
        set("b", None);
        assert_eq!(roll_back(home.path()).unwrap(), None);
        let b = read(home.path());
        assert_eq!((b.current, b.refused.as_deref()), (None, Some("b")));
    }

    #[test]
    fn only_what_landed_on_main_is_a_newer_build() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let git = Git::new(repo.path());
        let commit = |m: &str| {
            let who = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
            let mut args = who.to_vec();
            args.extend(["commit", "-q", "--allow-empty", "-m", m]);
            git.run(&args).unwrap();
            let head = git.run(&["rev-parse", "HEAD"]).unwrap();
            head.text().trim().to_owned()
        };
        git.run(&["init", "-q", "-b", "main"]).unwrap();
        let landed = commit("one");
        git.run(&["checkout", "-q", "-b", "feature"]).unwrap();
        commit("two");
        assert_eq!(newer(repo.path(), home.path()), Some(landed.clone()));
        let b = Builds {
            refused: Some(landed),
            ..Builds::default()
        };
        write(home.path(), &b).unwrap();
        assert_eq!(newer(repo.path(), home.path()), None);
    }
}
