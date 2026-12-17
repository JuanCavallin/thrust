//! The gate's tiers (ADR 0001): which commands a worker may run without the gate reading them,
//! because the repo or the board declared them.
//!
//! T1, the declared commands: the board's verify and check argv, each criterion `test` of the
//! held tasks split into argv, and `.thrust/commands.json`. With the tiered gate (settings
//! `gate.interactive` is `tiered`), a shell command the classifier leaves unknown passes when it
//! runs inside the task's worktree and starts with one of them (extra filter arguments allowed,
//! no redirections), matches a runner profile whose writes go only to scratch dirs, or is a
//! board command on the bound task: [`super::shell::write_targets_tiered`].
//!
//! T3: what is still refused says how to go on ([`reroute`]).

use std::path::Path;

use super::HeldTask;
use super::shell::{self, Dialect};
use crate::service::Service;

/// The declared argv for the held tasks, read for the worktree at `root`. Within the PreToolUse
/// budget: a few DB reads and one small file, no git, no process. Errors drop a source.
pub fn declared(svc: &Service<'_>, held: &[HeldTask], root: &Path) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = Vec::new();
    let mut push = |argv: Vec<String>| {
        if !argv.is_empty() && argv.iter().all(|w| !w.is_empty()) && !out.contains(&argv) {
            out.push(argv);
        }
    };
    let mut boards: Vec<&str> = Vec::new();
    for h in held {
        let board = h.task.board_id.as_str();
        if !boards.contains(&board) {
            boards.push(board);
            if let Ok(Some(b)) = svc.get_board(board)
                && let Some(v) = b.verify_argv()
            {
                push(v);
            }
            if let Ok(Some(c)) = svc.board_check(board) {
                push(c);
            }
        }
        let criteria = h.task.plan.as_ref().and_then(|p| p.criteria.as_ref());
        for c in criteria.into_iter().flatten() {
            if let Some(argv) = c.test.as_deref().and_then(criterion_argv) {
                push(argv);
            }
        }
    }
    if let Ok(Some(c)) = thrust_core::commands::load(root) {
        for argv in [c.setup, c.test, c.build, c.lint, c.format, c.test_related]
            .into_iter()
            .flatten()
        {
            push(argv);
        }
    }
    out
}

/// A criterion's `test` as argv. A lone file name (`tests/x.test.ts`) names a test, not a
/// program: running it is not declared.
fn criterion_argv(test: &str) -> Option<Vec<String>> {
    let argv = shell::argv(test)?;
    let file = argv.len() == 1 && argv[0].contains(['/', '\\', '.']);
    (!file).then_some(argv)
}

/// The words of `argv` as a person would type them.
fn shown(argv: &[String]) -> String {
    let s = argv
        .iter()
        .map(|w| {
            if w.contains(char::is_whitespace) || w.is_empty() {
                format!("\"{w}\"")
            } else {
                w.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    crate::cli::output::slice_utf16(&s, 120).to_string()
}

/// T3: the ways forward for a shell command the gate refuses. Names the declared command that
/// runs the same program (or the declared ones, or `run_check`), Edit/Write, `task propose
/// --scope` and `task block --until needs:<program>`.
pub fn reroute(cmd: &str, dialect: Dialect, declared: &[Vec<String>], task: &str) -> String {
    let progs = shell::programs(cmd, dialect);
    let base = |p: &str| {
        let p = p.rsplit(['/', '\\']).next().unwrap_or(p);
        p.strip_suffix(".exe").unwrap_or(p).to_ascii_lowercase()
    };
    let same: Vec<&Vec<String>> = declared
        .iter()
        .filter(|d| progs.iter().any(|p| base(p) == base(&d[0])))
        .collect();
    let check = if let Some(d) = same.first() {
        format!(
            "run the declared command `{}` as declared (extra filter arguments allowed, no redirections, from inside the worktree; pipe its output instead of writing a file), or call the `run_check` MCP tool",
            shown(d)
        )
    } else if declared.is_empty() {
        "run the repo's checks with the `run_check` MCP tool".to_owned()
    } else {
        let list: Vec<String> = declared
            .iter()
            .take(4)
            .map(|d| format!("`{}`", shown(d)))
            .collect();
        format!(
            "run a declared command ({}; extra filter arguments allowed, no redirections) or call the `run_check` MCP tool",
            list.join(", ")
        )
    };
    let prog = progs
        .iter()
        .map(|p| base(p))
        .find(|p| {
            !p.is_empty()
                && p.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        })
        .unwrap_or_else(|| "<program>".to_owned());
    format!(
        " Ways forward: {check}; change files with the Edit/Write tools; for paths outside your scope `thrust task propose --update {task} --scope \"<paths>\" --reason \"<why>\"`; when the work needs a program the gate cannot allow, `thrust task block {task} \"<why>\" --until needs:{prog}`."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn criteria_split_into_argv_and_test_files_are_skipped() {
        assert_eq!(
            criterion_argv("cargo test -p thrust-board --test gate_tiers"),
            Some(v(&[
                "cargo",
                "test",
                "-p",
                "thrust-board",
                "--test",
                "gate_tiers"
            ]))
        );
        assert_eq!(
            criterion_argv("pytest -k 'a and b'"),
            Some(v(&["pytest", "-k", "a and b"]))
        );
        assert_eq!(criterion_argv("tests/x.test.ts"), None);
        assert_eq!(criterion_argv("cargo test && rm -rf src"), None);
        assert_eq!(criterion_argv("cargo test > out.log"), None);
        assert_eq!(criterion_argv("FOO=$HOME cargo test"), None);
    }

    #[test]
    fn reroute_names_the_matching_declared_command() {
        let d = vec![v(&["cargo", "xtask", "ci"]), v(&["npm", "test"])];
        let r = reroute("cargo xtask ci > out.log", Dialect::Bash, &d, "t1");
        assert!(r.contains("`cargo xtask ci`"), "{r}");
        assert!(r.contains("run_check"), "{r}");
        assert!(r.contains("Edit/Write"), "{r}");
        assert!(r.contains("task propose --update t1 --scope"), "{r}");
        assert!(r.contains("--until needs:cargo"), "{r}");
        let r = reroute("make lint", Dialect::Bash, &d, "t1");
        assert!(r.contains("`npm test`") && r.contains("needs:make"), "{r}");
        let r = reroute("$(x)", Dialect::Bash, &[], "t1");
        assert!(
            r.contains("needs:<program>") && r.contains("run_check"),
            "{r}"
        );
    }
}
