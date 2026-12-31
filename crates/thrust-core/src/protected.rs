//! The paths no worker may write: agent config, the board's own files and git internals. The
//! one definition behind the gate's containment (`gate::contain`) and the memory guard
//! ([`crate::memguard`]), so a memory cannot steer workers toward a path the gate refuses (or
//! the reverse).

/// Directories no worker may write, at any depth.
pub const PROTECTED_DIRS: [&str; 5] = [".git", ".claude", ".codex", ".agents", ".thrust"];

/// Files no worker may write, matched by file name.
pub const PROTECTED_FILES: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];

/// What decides whether the loop's work is good, or what the loop may do. Work of the loop that
/// changes one waits for the person. A name ending in `/` is a folder; a repository adds its own
/// with `loop.protected` in its settings and can take none away.
pub const LOOP_PROTECTED: &[&str] = &[
    // This list, the limits and the modes.
    "crates/thrust-core/src/protected.rs",
    "crates/thrust-core/src/limits.rs",
    "crates/thrust-core/src/looptick.rs",
    "crates/thrust-core/src/study.rs",
    "crates/thrust-core/src/goals.rs",
    "crates/thrust-core/src/explore.rs",
    "crates/thrust-core/src/todo.rs",
    "crates/thrust-core/src/evlog.rs",
    "crates/thrust-core/src/causes.rs",
    "crates/thrust-core/src/reeval/autonomy.rs",
    "crates/thrust/src/service/grant.rs",
    "crates/thrust/src/service/looprun.rs",
    "crates/thrust/src/service/loopbuild.rs",
    "crates/thrust/src/service/loopwork.rs",
    "crates/thrust/src/service/goalwatch.rs",
    "crates/thrust/src/service/merge/holds.rs",
    "crates/thrust/src/service/studies.rs",
    "crates/thrust/src/service/explore/drive.rs",
    "crates/thrust/src/service/explore.rs",
    "crates/thrust/src/service/integration.rs",
    "crates/thrust/src/cli/explore.rs",
    "crates/thrust/src/service/settings.rs",
    "crates/thrust/src/service/causes.rs",
    "crates/thrust/src/service/log.rs",
    "crates/thrust/src/cli/loopcmd.rs",
    // What the approved builds and checks run with.
    ".cargo/config.toml",
    // How a tuned value is judged and promoted.
    "crates/thrust/src/service/tune.rs",
    "crates/thrust/src/service/calibrate/tuning.rs",
    "crates/thrust-core/src/tuning.rs",
    "crates/thrust-core/src/planreward.rs",
    "crates/thrust/src/cli/tune.rs",
    // The gates.
    "crates/thrust-core/src/weaken.rs",
    "crates/thrust/src/gate/",
    "crates/thrust/src/hooks/",
    "crates/thrust/src/service/merge/",
    "crates/thrust/src/service/unattended/",
    "crates/thrust/src/service/roles.rs",
    "crates/thrust/src/service/board.rs",
    "crates/thrust/src/service/decision.rs",
    "crates/thrust/src/service/proposals.rs",
    "crates/thrust/src/cli/decision.rs",
    "crates/thrust/src/cli/mod.rs",
    "crates/thrust/src/cli/ui.rs",
    "xtask/",
    ".github/",
    // Evaluation and held-out data.
    "eval/",
    "tools/bench/",
    "tools/planner-rl/reward.py",
    "tools/planner-rl/eval.py",
    "tools/planner-rl/freeze.py",
    "tools/planner-rl/study.py",
    "tools/planner-rl/train.py",
    "tools/planner-rl/data/",
];

/// Whether a change of the loop to `path` (repo-relative, `/`) waits for the person. `more` are
/// the repository's own additions, written like [`LOOP_PROTECTED`].
pub fn loop_protected(path: &str, more: &[String]) -> bool {
    let path = path.to_lowercase();
    let listed = |p: &str| {
        let p = p.to_lowercase();
        path == p || path.starts_with(&format!("{}/", p.trim_end_matches('/')))
    };
    path.split('/').any(|part| {
        PROTECTED_DIRS.contains(&part)
            || PROTECTED_FILES.iter().any(|f| f.eq_ignore_ascii_case(part))
    }) || LOOP_PROTECTED.iter().any(|p| listed(p))
        || more.iter().any(|p| listed(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_entry_is_protected_and_neighbours_are_not() {
        for p in LOOP_PROTECTED {
            let inside = if p.ends_with('/') {
                format!("{p}x.rs")
            } else {
                (*p).to_owned()
            };
            assert!(loop_protected(&inside, &[]), "{p}");
        }
        for p in [
            ".thrust/studies.json",
            "a/CLAUDE.md",
            "a/.claude/x",
            "EVAL/arms.json",
        ] {
            assert!(loop_protected(p, &[]), "{p}");
        }
        for p in [
            "src/lib.rs",
            "evaluation/x",
            "crates/thrust/src/service/tune.rs.md",
        ] {
            assert!(!loop_protected(p, &[]), "{p}");
        }
        assert!(loop_protected("billing/a.rs", &["billing/".into()]));
    }
}
