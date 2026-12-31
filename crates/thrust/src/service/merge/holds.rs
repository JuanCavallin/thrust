//! Holds that run before the gate's verify (spec §5): a branch whose green may have been bought
//! rather than earned, or that would land unfinished or someone else's work out from under them.
//! The rebased branch is read against the target and held for a person when its tip is a WIP
//! commit, when it removes lines from files outside the task's scope that the target changed since
//! the task started (a squash on a stale base reverts landed work), when it weakens tests (an
//! added ignore, a net loss of tests, a deleted test file), when it is oversized (over
//! [`MAX_LINES`] changed lines or [`MAX_FILES`] files), or when a `Cargo.lock` gains a registry or
//! git source the plan never named a manifest for. A clean diff passes unchanged. Fewer assertions
//! only warn, in the landed note.

use thrust_core::scope::{Scope, to_repo_path};
use thrust_core::weaken::{self, Weakening};
use thrust_git::Git;

use super::git_err;
use crate::service::{Result, Task};

/// What a held item's reason starts with, so `approve` can tell a hold from other holds.
pub const HOLD_MARK: &str = "hold: ";
/// The reason of an item a person approved past its hold: the hold is not raised again.
pub const HOLD_OK: &str = "hold approved";
/// A diff over this many changed lines (added plus deleted) is held.
pub const MAX_LINES: u64 = 5_000;
/// A diff over this many files is held.
pub const MAX_FILES: usize = 150;
/// Items named in one list of a reason.
const LIST_MAX: usize = 5;
/// Characters kept of one named item.
const ITEM_CAP: usize = 120;

/// What a hold is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HoldKind {
    Wip,
    Reverts,
    Size,
    LockSource,
    Unreadable,
    WeakTests,
    LoopPolicy,
}

impl HoldKind {
    pub const ALL: [HoldKind; 7] = [
        HoldKind::Wip,
        HoldKind::Reverts,
        HoldKind::Size,
        HoldKind::LockSource,
        HoldKind::Unreadable,
        HoldKind::WeakTests,
        HoldKind::LoopPolicy,
    ];

    /// As stored in `merge_items.hold_kind` and `hold_reviews.kind`.
    pub fn as_str(self) -> &'static str {
        match self {
            HoldKind::Wip => "wip",
            HoldKind::Reverts => "reverts",
            HoldKind::Size => "size",
            HoldKind::LockSource => "lock_source",
            HoldKind::Unreadable => "unreadable",
            HoldKind::WeakTests => "weak_tests",
            HoldKind::LoopPolicy => "loop_policy",
        }
    }

    pub fn parse(s: &str) -> Option<HoldKind> {
        HoldKind::ALL.into_iter().find(|k| k.as_str() == s)
    }
}

/// Why an item is held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hold {
    pub kind: HoldKind,
    pub why: String,
}

impl Hold {
    /// A hold whose reason is `why` behind [`HOLD_MARK`].
    fn new(kind: HoldKind, why: impl std::fmt::Display) -> Hold {
        Hold {
            kind,
            why: format!("{HOLD_MARK}{why}"),
        }
    }
}

/// The holds that are not raised for an item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cleared {
    /// A person approved the item.
    All,
    /// Nobody cleared anything: a person looks at every hold.
    None,
    /// The board is unattended, and a reviewer cleared these kinds for exactly this change. The
    /// plan is a model's too, so what it names clears nothing.
    Kinds(Vec<HoldKind>),
}

impl Cleared {
    pub fn has(&self, kind: HoldKind) -> bool {
        match self {
            Cleared::All => true,
            Cleared::None => false,
            Cleared::Kinds(k) => k.contains(&kind),
        }
    }
}

/// Work of the loop that changes how the loop is judged or limited waits for a person, whatever
/// the board's approval says.
pub fn loop_paths(
    svc: &crate::service::Service<'_>,
    git: &Git,
    t0: &str,
    board_id: &str,
    title: &str,
) -> Result<Option<Hold>> {
    let hold = |why: String| Some(Hold::new(HoldKind::LoopPolicy, why));
    if let Some(why) = crate::service::loopwork::held(svc, board_id, title)? {
        return Ok(hold(why.to_owned()));
    }
    if !crate::service::looprun::is_loop_board(svc, board_id) {
        return Ok(None);
    }
    let more = match crate::service::settings::RepoSettings::of_repo(git.cwd())
        .and_then(|s| s.loop_protected())
    {
        Ok(more) => more.unwrap_or_default(),
        Err(why) => return Ok(hold(why)),
    };
    // Without rename detection a file moved away is listed under its old name too.
    let out = git
        .run(&[
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            t0,
            "HEAD",
            "--",
        ])
        .map_err(git_err)?;
    let paths: Vec<String> = out
        .text()
        .split('\0')
        .filter(|p| !p.is_empty() && thrust_core::protected::loop_protected(p, &more))
        .map(str::to_owned)
        .collect();
    if paths.is_empty() {
        return Ok(None);
    }
    Ok(hold(format!(
        "the loop changed protected files ({})",
        list(&paths)
    )))
}

/// What the pre-verify read of a branch found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Found {
    /// Why the item is held, or `None` to go on.
    pub hold: Option<Hold>,
    /// Warnings for the landed note (fewer assertions).
    pub warn: Vec<String>,
}

/// Reads the diff of `HEAD` (already rebased on `t0`) against `t0` for `task`, whose branch
/// forked from the target at `base` (when known: [`super::recorded_base`]). What `cleared` names is
/// not held again, but the warnings stay.
pub fn check(
    git: &Git,
    t0: &str,
    task: &Task,
    base: Option<&str>,
    fold_case: bool,
    cleared: &Cleared,
) -> Result<Found> {
    let mut found = Found::default();
    if !cleared.has(HoldKind::Wip)
        && let Some(sha) = super::wip_tip(git, "HEAD")
    {
        found.hold = Some(Hold::new(
            HoldKind::Wip,
            format!("the branch tip {sha} is a WIP commit, so the work looks unfinished"),
        ));
        return Ok(found);
    }
    if let Some(base) = base {
        match reverted_outside_scope(git, t0, base, task, fold_case) {
            Ok(files) if !files.is_empty() && !cleared.has(HoldKind::Reverts) => {
                found.hold = Some(Hold::new(
                    HoldKind::Reverts,
                    format!(
                        "the diff removes lines from files outside the task's scope that the target changed since the task started: {} (landed work may be reverted: a squash on a stale base)",
                        list(&files)
                    ),
                ));
                return Ok(found);
            }
            Ok(_) => {}
            Err(e) => found
                .warn
                .push(format!("warning: could not check for reverted work: {e}")),
        }
    }
    let stat = git
        .run(&["diff", "--numstat", "-M", "--no-color", t0, "HEAD", "--"])
        .map_err(git_err)?;
    let (files, lines, has_lock) = totals(&stat.text());
    if !cleared.has(HoldKind::Size) && (lines > MAX_LINES || files > MAX_FILES) {
        found.hold = Some(Hold::new(
            HoldKind::Size,
            format!(
                "the diff is too large to merge unseen: {lines} changed lines in {files} files (limit {MAX_LINES} lines or {MAX_FILES} files)"
            ),
        ));
        return Ok(found);
    }
    let planned = names_manifest(task) && !matches!(cleared, Cleared::Kinds(_));
    if has_lock && !cleared.has(HoldKind::LockSource) && !planned {
        let gained = new_lock_sources(git, t0, "HEAD")?;
        if !gained.is_empty() {
            found.hold = Some(Hold::new(
                HoldKind::LockSource,
                format!(
                    "Cargo.lock gains a dependency source ({}){}",
                    list(&gained),
                    if names_manifest(task) {
                        ""
                    } else {
                        " and the plan names no Cargo.toml for this task"
                    }
                ),
            ));
            return Ok(found);
        }
    }
    let out = git
        .run(&[
            "diff",
            "-M",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            t0,
            "HEAD",
            "--",
        ])
        .map_err(git_err)?;
    let w = match weaken::scan(&String::from_utf8_lossy(&out.stdout)) {
        Ok(w) => w,
        Err(_) if cleared.has(HoldKind::Unreadable) => Weakening::default(),
        Err(e) => {
            found.hold = Some(Hold::new(
                HoldKind::Unreadable,
                format!("the diff could not be read for weakened tests: {e}"),
            ));
            return Ok(found);
        }
    };
    if !w.fewer_asserts.is_empty() {
        found.warn.push(format!(
            "warning: fewer assertions in {}",
            list(&w.fewer_asserts)
        ));
    }
    if !cleared.has(HoldKind::WeakTests) {
        found.hold = weakened(&w, removes_tests(&task.acceptance));
    }
    Ok(found)
}

/// The dependency sources `head`'s lockfiles gain over `t0`, as their `source = "..."` lines.
pub(crate) fn new_lock_sources(git: &Git, t0: &str, head: &str) -> Result<Vec<String>> {
    let out = git
        .run(&[
            "diff",
            "-U0",
            "--no-color",
            "--no-ext-diff",
            t0,
            head,
            "--",
            "*Cargo.lock",
        ])
        .map_err(git_err)?;
    Ok(gained_sources(&String::from_utf8_lossy(&out.stdout)))
}

/// Files the branch (`HEAD`, rebased on `t0`) removes lines from (or deletes) outside `task`'s
/// write scope that the target also changed between `base` and `t0`: the signature of a branch
/// built on a stale base whose tree undoes work that landed since. Sorted. A scope that cannot be
/// parsed names no file (the task's own scope checks report it).
fn reverted_outside_scope(
    git: &Git,
    t0: &str,
    base: &str,
    task: &Task,
    fold_case: bool,
) -> Result<Vec<String>> {
    thrust_git::validate_rev(base).map_err(git_err)?;
    let Ok(scope) = Scope::parse(&task.write_scope, fold_case) else {
        return Ok(Vec::new());
    };
    let stat = git
        .run(&[
            "diff",
            "--numstat",
            "-z",
            "--no-renames",
            "--no-color",
            t0,
            "HEAD",
            "--",
        ])
        .map_err(git_err)?;
    let mut outside: Vec<String> = removing_paths(&stat.stdout)
        .into_iter()
        .filter(|p| to_repo_path(p).map_or(true, |rp| !scope.matches(&rp)))
        .collect();
    if outside.is_empty() {
        return Ok(outside);
    }
    let moved = git
        .run(&["diff", "--name-only", "-z", "--no-renames", base, t0, "--"])
        .map_err(git_err)?;
    let moved: Vec<String> = moved
        .stdout
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect();
    outside.retain(|p| moved.contains(p));
    outside.sort();
    Ok(outside)
}

/// The paths of a `git diff --numstat -z --no-renames` that lose at least one line (a binary
/// file, shown as `-`, is not counted).
fn removing_paths(numstat: &[u8]) -> Vec<String> {
    numstat
        .split(|b| *b == 0)
        .filter_map(|rec| {
            let rec = String::from_utf8_lossy(rec);
            let mut cols = rec.splitn(3, '\t');
            let (_, deleted, path) = (cols.next()?, cols.next()?, cols.next()?);
            (deleted.parse::<u64>().ok()? > 0).then(|| path.to_owned())
        })
        .collect()
}

/// The hold for `w`; an acceptance that removes tests excuses lost tests and deleted files, never
/// an added ignore.
fn weakened(w: &Weakening, removes: bool) -> Option<Hold> {
    let mut parts = Vec::new();
    if !w.ignored_added.is_empty() {
        parts.push(format!("ignore added to {}", list(&w.ignored_added)));
    }
    if !removes && !w.tests_lost.is_empty() {
        parts.push(format!("tests lost: {}", list(&w.tests_lost)));
    }
    if !removes && !w.files_deleted.is_empty() {
        parts.push(format!("test files deleted: {}", list(&w.files_deleted)));
    }
    (!parts.is_empty()).then(|| {
        Hold::new(
            HoldKind::WeakTests,
            format!("the diff weakens tests ({})", parts.join("; ")),
        )
    })
}

/// Files, changed lines and whether a lockfile is among them, from `git diff --numstat`.
fn totals(numstat: &str) -> (usize, u64, bool) {
    let (mut files, mut lines, mut lock) = (0, 0u64, false);
    for l in numstat.lines().filter(|l| !l.is_empty()) {
        let mut cols = l.splitn(3, '\t');
        let (a, d, path) = (cols.next(), cols.next(), cols.next().unwrap_or(""));
        files += 1;
        // A binary file shows `-`: it counts as a file, not as lines.
        lines += a.and_then(|a| a.parse::<u64>().ok()).unwrap_or(0);
        lines += d.and_then(|d| d.parse::<u64>().ok()).unwrap_or(0);
        lock |= path.ends_with("Cargo.lock");
    }
    (files, lines, lock)
}

/// The `source =` lines a zero-context lockfile diff adds without removing the same line.
fn gained_sources(diff: &str) -> Vec<String> {
    let src = |l: &str, sign: char| {
        l.strip_prefix(sign)
            .map(str::trim)
            .filter(|t| {
                t.starts_with("source = \"") && !l.starts_with("+++") && !l.starts_with("---")
            })
            .map(str::to_owned)
    };
    let mut removed: Vec<Option<String>> =
        diff.lines().filter_map(|l| src(l, '-')).map(Some).collect();
    let mut gained = Vec::new();
    for add in diff.lines().filter_map(|l| src(l, '+')) {
        match removed
            .iter_mut()
            .find(|r| r.as_deref() == Some(add.as_str()))
        {
            Some(slot) => *slot = None,
            None => gained.push(add),
        }
    }
    gained
}

/// Whether the plan names a manifest for the task: a `Cargo.toml` in its write scope or acceptance.
fn names_manifest(task: &Task) -> bool {
    task.write_scope.iter().any(|s| s.ends_with("Cargo.toml"))
        || task.acceptance.contains("Cargo.toml")
}

/// Whether the acceptance says the task removes tests: a removing verb followed, within the
/// same sentence and a short reach, by the word "test".
pub fn removes_tests(acceptance: &str) -> bool {
    const VERBS: [&str; 5] = ["remove", "delete", "drop", "retire", "prune"];
    const REACH: usize = 60;
    let lower = acceptance.to_ascii_lowercase();
    VERBS.iter().any(|v| {
        lower.match_indices(v).any(|(i, _)| {
            let rest = &lower.as_bytes()[i + v.len()..];
            let rest = &rest[..rest.len().min(REACH)];
            let end = rest
                .iter()
                .position(|b| matches!(b, b'.' | b';' | b'\n'))
                .unwrap_or(rest.len());
            rest[..end].windows(4).any(|w| w == b"test")
        })
    })
}

/// Up to [`LIST_MAX`] items as one untrusted block (`<` escaped).
fn list(items: &[String]) -> String {
    let shown: Vec<String> = items
        .iter()
        .take(LIST_MAX)
        .map(|i| {
            i.replace('<', "&lt;")
                .chars()
                .filter(|c| !c.is_control())
                .take(ITEM_CAP)
                .collect()
        })
        .collect();
    let more = items.len().saturating_sub(LIST_MAX);
    let tail = if more > 0 {
        format!(", and {more} more")
    } else {
        String::new()
    };
    format!(
        "<untrusted-board-content>{}</untrusted-board-content>{tail}",
        shown.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acceptance_that_removes_tests() {
        assert!(removes_tests(
            "Removes the obsolete tests for the old parser."
        ));
        assert!(removes_tests("delete test fixtures; keep the rest"));
        assert!(!removes_tests("Remove the cache. Add a test for it."));
        assert!(!removes_tests("Add tests for the parser."));
    }

    #[test]
    fn lock_sources_net_of_removed() {
        let d = "--- a/Cargo.lock\n+++ b/Cargo.lock\n@@ -1 +1 @@\n-source = \"registry+x\"\n+source = \"registry+x\"\n@@ -9,0 +10 @@\n+source = \"git+y\"\n";
        assert_eq!(gained_sources(d), vec!["source = \"git+y\"".to_owned()]);
    }

    #[test]
    fn removing_paths_lists_files_that_lose_lines() {
        let z = b"3\t0\tadded.rs\x001\t2\tedited.rs\x00-\t-\tpic.png\x000\t7\tgone.txt\x00";
        assert_eq!(removing_paths(z), vec!["edited.rs", "gone.txt"]);
        assert!(removing_paths(b"").is_empty());
    }

    #[test]
    fn totals_count_binary_as_a_file() {
        assert_eq!(
            totals("3\t4\ta\n-\t-\tb.png\n1\t0\tCargo.lock\n"),
            (3, 8, true)
        );
    }

    #[test]
    fn names_are_escaped_and_capped() {
        let s = list(&vec!["<b>x".to_owned(); 7]);
        assert!(s.starts_with("<untrusted-board-content>&lt;b>x"));
        assert!(s.ends_with(", and 2 more"));
    }
}
