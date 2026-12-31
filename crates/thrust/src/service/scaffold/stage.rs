//! The commands that check a scaffold in its worktree.

use std::collections::{BTreeSet, HashSet};
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use thrust_core::scaffold::rust::MARKER;
use thrust_git::Git;

use super::{Fail, fail, tail};
use crate::proc::{DEFAULT_OUTPUT_CAP, EnvPolicy, RunResult, RunSpec, run_bounded};

const DEAD_CODE: &str = "dead_code";

/// A file and a line of it.
type At = (String, u32);

/// Where the checks of one scaffold run.
pub(super) struct Stages<'a> {
    pub main: &'a Path,
    pub timeout: Duration,
}

impl Stages<'_> {
    /// Runs `argv` in `dir`; a non-zero exit is the stage's failure with the output tail.
    pub fn run(
        &self,
        stage: &'static str,
        argv: &[String],
        dir: &Path,
    ) -> std::result::Result<(), Fail> {
        let r = self.output(argv, dir, DEFAULT_OUTPUT_CAP);
        if r.exit == 0 {
            Ok(())
        } else {
            Err(refused(stage, argv, &r))
        }
    }

    /// Runs clippy in the worktree at `dir`, where `files` were written. Only what it says of
    /// lines the scaffold added counts: other lints are not the scaffold's doing. Those a stub
    /// cannot avoid are allowed in place ([`stub_allow`]); any other refuses the scaffold.
    /// No task may write a `frozen` file, so an allow there is not marked for removal.
    pub fn lint(
        &self,
        packages: &[String],
        dir: &Path,
        files: &[&str],
        frozen: &[String],
    ) -> std::result::Result<(), Fail> {
        let own = self.own_lints(packages, dir, files)?;
        if own.is_empty() {
            return Ok(());
        }
        let Some(allows) = own
            .iter()
            .map(|(at, line)| Some((at.clone(), stub_allow(line)?)))
            .collect::<Option<BTreeSet<_>>>()
        else {
            return Err(refused_lints(&own));
        };
        add_allows(dir, &allows, frozen).map_err(|e| fail("clippy", e.to_string()))?;
        let left = self.own_lints(packages, dir, files)?;
        if left.is_empty() {
            Ok(())
        } else {
            Err(refused_lints(&left))
        }
    }

    /// What clippy says of the lines the scaffold added.
    fn own_lints(
        &self,
        packages: &[String],
        dir: &Path,
        files: &[&str],
    ) -> std::result::Result<Vec<(At, String)>, Fail> {
        let mut argv: Vec<String> = ["cargo", "clippy", "--all-targets", "--message-format=short"]
            .map(str::to_owned)
            .into();
        for p in packages {
            argv.extend(["-p".to_owned(), p.clone()]);
        }
        let added = added_lines(dir, files).map_err(|e| fail("clippy", e.to_string()))?;
        let r = self.output(&argv, dir, 16 * DEFAULT_OUTPUT_CAP);
        let said: Vec<(At, bool, &str)> = r.output_tail.lines().filter_map(located).collect();
        // A failure that points at no line is no lint: clippy could not run.
        if r.timed_out || (r.exit != 0 && !said.iter().any(|(_, error, _)| *error)) {
            return Err(refused("clippy", &argv, &r));
        }
        Ok(said
            .into_iter()
            .filter(|(at, _, _)| added.contains(at))
            .map(|(at, _, line)| (at, line.to_owned()))
            .collect())
    }

    /// With no `CARGO_TARGET_DIR` set, the command builds in the main worktree's `target/` when
    /// it exists, so a scaffold of a big workspace reuses its dependencies' build.
    fn output(&self, argv: &[String], dir: &Path, output_cap: usize) -> RunResult {
        let mut env = EnvPolicy::StripBilling;
        let shared = self.main.join("target");
        if std::env::var_os("CARGO_TARGET_DIR").is_none() && shared.is_dir() {
            env = env.with_overrides(
                vec![(OsString::from("CARGO_TARGET_DIR"), shared.into_os_string())],
                Vec::new(),
            );
        }
        run_bounded(RunSpec {
            argv: argv.iter().map(OsString::from).collect(),
            cwd: dir.to_path_buf(),
            env,
            stdin: None,
            timeout: self.timeout,
            output_cap,
        })
    }
}

fn refused(stage: &'static str, argv: &[String], r: &RunResult) -> Fail {
    let head = format!("`{}` exited {}", argv.join(" "), r.exit);
    fail(stage, format!("{head}\n{}", tail(&r.output_tail)))
}

fn refused_lints(own: &[(At, String)]) -> Fail {
    let lines: Vec<&str> = own.iter().map(|(_, line)| line.as_str()).collect();
    fail("clippy", tail(&lines.join("\n")))
}

/// The lint to allow for what a stub cannot avoid: code nothing uses until the tasks are done,
/// and the shape of a signature the plan fixed. `None` for any other lint. Short messages do not
/// name the lint, so its text decides.
fn stub_allow(line: &str) -> Option<&'static str> {
    let says = |words: &[&str]| words.iter().any(|w| line.contains(w));
    if says(&["never read", "never used", "never constructed"]) {
        Some(DEAD_CODE)
    } else if says(&["too many arguments"]) {
        Some("clippy::too_many_arguments")
    } else if says(&["very complex type"]) {
        Some("clippy::type_complexity")
    } else {
        None
    }
}

/// Puts an `#[allow]` above each place in `allows`. That of dead code carries the scaffold's
/// marker, so the task that implements the file drops it, except in a `frozen` file.
fn add_allows(
    dir: &Path,
    allows: &BTreeSet<(At, &'static str)>,
    frozen: &[String],
) -> std::io::Result<()> {
    let files: BTreeSet<&str> = allows.iter().map(|((f, _), _)| f.as_str()).collect();
    for file in files {
        let path = dir.join(file);
        let text = std::fs::read_to_string(&path)?;
        let mut out = String::with_capacity(text.len());
        for (n, line) in (1u32..).zip(text.split_inclusive('\n')) {
            let indent = &line[..line.len() - line.trim_start().len()];
            // Reversed, so the marked allow is the one next to the item.
            for (_, lint) in allows
                .iter()
                .rev()
                .filter(|((f, l), _)| f == file && *l == n)
            {
                let marked = *lint == DEAD_CODE && !frozen.iter().any(|f| f == file);
                let mark = if marked { " // " } else { "" };
                let marker = if marked { MARKER } else { "" };
                out.push_str(&format!("{indent}#[allow({lint})]{mark}{marker}\n"));
            }
            out.push_str(line);
        }
        std::fs::write(&path, out)?;
    }
    Ok(())
}

/// Reads `src/a.rs:3:5: warning: text`: the place, whether it is an error, and the line.
fn located(line: &str) -> Option<(At, bool, &str)> {
    let mut parts = line.splitn(4, ':');
    let (path, row, col, text) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    col.parse::<u32>().ok()?;
    let error = text.trim_start().starts_with("error");
    (error || text.trim_start().starts_with("warning")).then_some((
        (path.replace('\\', "/"), row.parse().ok()?),
        error,
        line,
    ))
}

/// The lines that `files` have in the worktree at `dir` and not in its commit.
fn added_lines(
    dir: &Path,
    files: &[&str],
) -> std::result::Result<HashSet<At>, thrust_git::GitError> {
    let git = Git::new(dir);
    let mut out = HashSet::new();
    for file in files {
        git.run(&["add", "--", file])?;
        let diff = git.run(&[
            "diff",
            "--cached",
            "-U0",
            "--no-color",
            "--no-ext-diff",
            "--",
            file,
        ])?;
        for hunk in diff.text().lines().filter(|l| l.starts_with("@@ ")) {
            let Some(new) = hunk.split(' ').find_map(|w| w.strip_prefix('+')) else {
                continue;
            };
            let (from, count) = new.split_once(',').unwrap_or((new, "1"));
            let (from, count): (u32, u32) = (from.parse().unwrap_or(0), count.parse().unwrap_or(0));
            out.extend((from..from + count).map(|n| ((*file).to_owned(), n)));
        }
    }
    Ok(out)
}
