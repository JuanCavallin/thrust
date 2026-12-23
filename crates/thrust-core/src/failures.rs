//! The failure ledger's pure half (schema v14): what a recorded failure is, what resolved it,
//! when a repeated failure counts as known and how a known one is shown to a worker.
//!
//! A known failure is evidence, not advice: it names the task that landed after hitting the
//! same signature, the commit, the paths it changed and the tests that flipped to passing.
//! The service records and reads the rows; this module decides and renders.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// What kind of record a failure came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    /// The merge gate's tests or checks went red.
    GateRed,
    /// The gate failed for a reason outside the change (disk, network, toolchain).
    Infra,
    /// The scope or command gate refused a worker's call.
    Refusal,
}

impl FailureKind {
    /// The column value (`gate_red`, `infra`, `refusal`).
    pub fn as_str(self) -> &'static str {
        match self {
            FailureKind::GateRed => "gate_red",
            FailureKind::Infra => "infra",
            FailureKind::Refusal => "refusal",
        }
    }

    /// The kind a column value names, if any.
    pub fn parse(s: &str) -> Option<FailureKind> {
        match s {
            "gate_red" => Some(FailureKind::GateRed),
            "infra" => Some(FailureKind::Infra),
            "refusal" => Some(FailureKind::Refusal),
            _ => None,
        }
    }

    /// Whose failure it is: an infra failure says something about how thrust ran the gate,
    /// the others about the repo.
    pub fn subject(self) -> &'static str {
        match self {
            FailureKind::Infra => "thrust",
            FailureKind::GateRed | FailureKind::Refusal => "repo",
        }
    }
}

/// The key of a red gate whose output names neither a test nor an error: counted, but never
/// known and never shown, since two of them need not be the same failure.
pub const UNCLASSIFIED: &str = "unclassified";
/// Test names in one key.
const KEY_TESTS: usize = 5;
/// Output lines in one key.
const KEY_LINES: usize = 6;
/// Crates in one key.
const KEY_CRATES: usize = 3;

/// The ledger key of a red gate, from its signature (the telling output lines, hashes and
/// numbers already taken out) and its failing tests. The first of these that says something:
/// - the build errors with the crates they broke, when the output says a build broke (it then ran
///   no tests, so `tests` is from an earlier gate). A lone `error:` line does not say so: it may
///   be what a failing test's program printed;
/// - the names of the failing tests;
/// - the other lines that are not generic;
/// - [`UNCLASSIFIED`].
///
/// Paths are taken out of the lines, so one failure in two worktrees has one key. A key maps to
/// itself.
pub fn failure_key(signature: &str, tests: &[String]) -> String {
    let lines: Vec<&str> = signature.lines().filter(|l| !is_generic(l)).collect();
    let build: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| is_build_error(l))
        .collect();
    let broken = broken_crates(signature);
    if !build.is_empty() && (!broken.is_empty() || build.iter().any(|l| is_compilers_own(l))) {
        let mut key = key_lines(&build);
        // A linker fails for the machine's reasons, whichever crate it was at.
        if !build.iter().any(|l| is_linker_error(l)) {
            for c in broken.iter().take(KEY_CRATES) {
                key.push_str(&format!("\nerror: could not compile `{c}`"));
            }
        }
        return key;
    }
    let names: BTreeSet<&str> = tests
        .iter()
        .map(|t| t.trim())
        .filter(|t| !t.is_empty())
        .collect();
    if !names.is_empty() {
        let shown: Vec<&str> = names.iter().copied().take(KEY_TESTS).collect();
        let more = names.len() - shown.len();
        let mut key = format!("failing tests: {}", shown.join(", "));
        if more > 0 {
            key.push_str(&format!(" (+{more} more)"));
        }
        return key;
    }
    if lines.is_empty() {
        return UNCLASSIFIED.to_owned();
    }
    key_lines(&lines)
}

/// The crates cargo says it could not compile.
fn broken_crates(signature: &str) -> BTreeSet<&str> {
    signature
        .lines()
        .filter(|l| squeezed(l).starts_with("error:couldnotcompile"))
        .filter_map(|l| l.split('`').nth(1))
        .collect()
}

/// The lines without paths, in a fixed order (parallel tests print in any order).
fn key_lines(lines: &[&str]) -> String {
    let set: BTreeSet<String> = lines.iter().map(|l| without_paths(l)).collect();
    set.into_iter()
        .take(KEY_LINES)
        .collect::<Vec<_>>()
        .join("\n")
}

/// `line` lowercased without whitespace: signatures recorded before schema v20 lost some.
fn squeezed(line: &str) -> String {
    line.chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Whether a line says only that something failed: a runner's summary, or an assertion's two
/// sides without the test they belong to.
fn is_generic(line: &str) -> bool {
    const STARTS: &[&str] = &[
        "unclassified",
        "error:testfailed",
        "error:couldnotcompile",
        "error:aborting",
        "error:buildfailed",
        "error:testrunfailed",
        "error:processdidn'texitsuccessfully",
        "processdidn'texitsuccessfully",
        "testresult:",
        "failures:",
        "xtaskci:",
        "error:cargo",
        "error:commandfailed",
        "npmerr!",
        "npmerror",
        "assertion`left==right`failed",
        "assertion`left!=right`failed",
        "assertionfailed",
        "left:",
        "right:",
    ];
    let s = squeezed(line);
    // `error: 3 targets failed:`, digits already `N`.
    let targets = s.starts_with("error:") && s.trim_end_matches(':').ends_with("targetsfailed");
    // A bare `FAILED` or `error`, whatever its punctuation.
    let bare = matches!(
        s.trim_matches(|c: char| !c.is_alphanumeric()),
        "" | "error" | "failed" | "fail" | "testfailed" | "testsfailed"
    );
    targets || bare || STARTS.iter().any(|p| s.starts_with(p))
}

/// Whether a line can be a compiler's or linker's error. `Error:` with a capital is what test
/// frameworks and `main` print, so the case counts.
fn is_build_error(line: &str) -> bool {
    line.trim_start().starts_with("error:") || is_compilers_own(line)
}

/// Whether only a compiler or a linker prints such a line.
fn is_compilers_own(line: &str) -> bool {
    let s: String = line.chars().filter(|c| !c.is_whitespace()).collect();
    s.starts_with("error[")
        || s.contains(":errorTS")
        || s.contains(":errorC")
        || s.contains(":fatalerrorC")
        || is_linker_error(line)
}

fn is_linker_error(line: &str) -> bool {
    let s = squeezed(line);
    s.contains("fatalerrorlnk") || s.starts_with("error:linkingwith")
}

/// `line` with each path as `PATH`: a quoted text or a word with a `/` or `\\` inside it.
fn without_paths(line: &str) -> String {
    let is_path =
        |s: &str| s.contains(['/', '\\']) && s.chars().filter(|c| c.is_alphanumeric()).count() >= 2;
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(c) = rest.chars().next() {
        let len = if matches!(c, '\'' | '"' | '`') {
            // The quoted text with its quotes, or the quote alone when nothing closes it.
            rest[1..].find(c).map_or(1, |i| i + 2)
        } else if c.is_whitespace() {
            c.len_utf8()
        } else {
            rest.find(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | '`'))
                .unwrap_or(rest.len())
        };
        let (part, tail) = rest.split_at(len);
        if is_path(part) {
            out.push_str("PATH");
        } else {
            out.push_str(part);
        }
        rest = tail;
    }
    out.trim().to_owned()
}

/// One failure a task hit: its normalized signature and the failing test ids, if any.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FailureEvent {
    pub repo_root: String,
    pub kind: FailureKind,
    pub signature: String,
    pub task_id: String,
    pub tests: Vec<String>,
    /// A failing test also passed on a rerun of the same gate (test_results).
    pub flaky: bool,
}

/// What fixed a signature: a task that hit it and then landed, or (with no task) a commit made
/// straight on the main branch after which its tests passed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Resolution {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    pub commit: String,
    pub paths: Vec<String>,
    pub tests_flipped: Vec<String>,
}

/// A signature seen across tasks, with the resolutions that still hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnownFailure {
    pub signature: String,
    pub kind: FailureKind,
    pub seen_tasks: u32,
    pub resolutions: Vec<Resolution>,
    /// Tasks shown this failure that went red on the same signature again.
    pub failed_reuse: u32,
}

/// Tasks that must have hit a signature before it is known.
pub const MIN_SEEN_TASKS: u32 = 2;
/// Failed reuses after which a known failure is no longer shown.
pub const MAX_FAILED_REUSE: u32 = 3;

/// Whether a signature counts as known: seen in two or more tasks, resolved at least once and
/// shown without success fewer than three times. Flaky signatures and resolutions whose paths
/// changed since are filtered out before this is asked.
pub fn is_known(seen_tasks: u32, resolutions: usize, failed_reuse: u32) -> bool {
    seen_tasks >= MIN_SEEN_TASKS && resolutions >= 1 && failed_reuse < MAX_FAILED_REUSE
}

/// Where a lesson stands after its reuses and resolutions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LessonState {
    /// Tasks shown the lesson as it is now that hit the failure again.
    pub failed_reuse: u32,
    /// Retired: it failed [`MAX_FAILED_REUSE`] tasks and nothing new has been learned since.
    pub retired: bool,
    /// Per resolution, whether it is evidence for the lesson as it is now.
    pub live: Vec<bool>,
}

/// Replays a lesson's life. `reuses` are the tasks that were shown it and failed again, with
/// when; `resolutions` the tasks (or direct commits, `None`) that resolved it. The lesson
/// retires at the third failed reuse. A later resolution by a task that was not one of those
/// reusers is new evidence: the lesson returns with that resolution and later ones only, and
/// the count starts over.
pub fn lesson_state(
    reuses: &[(String, String)],
    resolutions: &[(Option<String>, String)],
) -> LessonState {
    // At the same time a failure comes first, so a tie never brings a lesson back early.
    let mut events: Vec<(&str, bool, usize)> = reuses
        .iter()
        .enumerate()
        .map(|(i, (_, at))| (at.as_str(), false, i))
        .chain(
            resolutions
                .iter()
                .enumerate()
                .map(|(i, (_, at))| (at.as_str(), true, i)),
        )
        .collect();
    events.sort_unstable();
    let mut st = LessonState {
        failed_reuse: 0,
        retired: false,
        live: vec![false; resolutions.len()],
    };
    let mut reusers: Vec<&str> = Vec::new();
    for (_, resolved, i) in events {
        if resolved {
            let task = resolutions[i].0.as_deref();
            if st.retired {
                if task.is_some_and(|t| reusers.contains(&t)) {
                    continue;
                }
                st.retired = false;
                st.failed_reuse = 0;
                st.live.fill(false);
            }
            st.live[i] = true;
        } else {
            reusers.push(&reuses[i].0);
            st.failed_reuse += 1;
            st.retired |= st.failed_reuse >= MAX_FAILED_REUSE;
        }
    }
    st
}

/// Whether a resolution still describes the code: every path it changed has the same blob at
/// HEAD as at the resolution (`at_head` lacks a path that was deleted since). A resolution that
/// recorded no blobs proves nothing and does not hold.
pub fn resolution_holds(
    at_resolution: &BTreeMap<String, String>,
    at_head: &BTreeMap<String, String>,
) -> bool {
    !at_resolution.is_empty()
        && at_resolution
            .iter()
            .all(|(path, blob)| at_head.get(path) == Some(blob))
}

/// A known failure as plain text for a worker's prompt, at most `max_chars` characters (cut on
/// a char boundary with a trailing `…`). The caller wraps it as untrusted content: the
/// signature and the paths come from tool output and task diffs.
pub fn render_known(k: &KnownFailure, max_chars: usize) -> String {
    let mut s = format!(
        "known failure ({}, seen in {} tasks): {}\n",
        k.kind.as_str(),
        k.seen_tasks,
        k.signature.trim()
    );
    for r in &k.resolutions {
        let short = r.commit.get(..12).unwrap_or(&r.commit);
        let by = match &r.task_id {
            Some(t) => format!("task {t} at {short}"),
            None => format!("commit {short}"),
        };
        s.push_str(&format!("  resolved by {by}: changed {}", list(&r.paths)));
        if !r.tests_flipped.is_empty() {
            s.push_str(&format!("; tests now passing: {}", list(&r.tests_flipped)));
        }
        s.push('\n');
    }
    clip(&s, max_chars)
}

fn list(items: &[String]) -> String {
    const SHOWN: usize = 6;
    let mut out = items
        .iter()
        .take(SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if items.len() > SHOWN {
        out.push_str(&format!(" (+{} more)", items.len() - SHOWN));
    }
    if out.is_empty() {
        out.push('-');
    }
    out
}

/// `s` cut to at most `max` chars, ending in `…` when cut.
pub fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    if max == 0 {
        return String::new();
    }
    let mut out: String = s.chars().take(max - 1).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known() -> KnownFailure {
        KnownFailure {
            signature: "test foo::bar failed".into(),
            kind: FailureKind::GateRed,
            seen_tasks: 2,
            resolutions: vec![Resolution {
                task_id: Some("t1".into()),
                commit: "0123456789abcdef".into(),
                paths: vec!["src/a.rs".into()],
                tests_flipped: vec!["foo::bar".into()],
            }],
            failed_reuse: 0,
        }
    }

    #[test]
    fn known_needs_two_tasks_a_resolution_and_few_failed_reuses() {
        assert!(is_known(2, 1, 0));
        assert!(is_known(3, 2, 1));
        assert!(!is_known(1, 1, 0));
        assert!(!is_known(2, 0, 0));
        assert!(!is_known(2, 1, 3));
    }

    #[test]
    fn render_names_the_evidence_and_respects_the_cap() {
        let s = render_known(&known(), 1000);
        assert!(s.contains("seen in 2 tasks"), "{s}");
        assert!(s.contains("0123456789ab"), "{s}");
        assert!(s.contains("src/a.rs") && s.contains("foo::bar"), "{s}");
        let short = render_known(&known(), 20);
        assert_eq!(short.chars().count(), 20);
        assert!(short.ends_with('…'));
    }

    #[test]
    fn kinds_round_trip() {
        for k in [
            FailureKind::GateRed,
            FailureKind::Infra,
            FailureKind::Refusal,
        ] {
            assert_eq!(FailureKind::parse(k.as_str()), Some(k));
        }
        assert_eq!(FailureKind::parse("x"), None);
    }
}
