//! Warning-only checks of the same committed tree the merge gate verified.

use std::collections::BTreeMap;
use std::time::Duration;

use thrust_core::archmap::quality::{Location, clones, long_clones, raw_process_commands};
use thrust_core::setup::Settings;
use thrust_git::Git;

use super::main_worktree;
use crate::service::verifier::read_settings;

const SOURCE_PATHS: &[&str] = &[
    ":(glob)**/*.rs",
    ":(exclude,glob)**/tests/**",
    ":(exclude,glob)**/fixtures/**",
    ":(exclude,glob)**/vendor/**",
    ":(exclude,glob)**/target/**",
    ":(exclude,glob)**/generated/**",
    ":(exclude,glob)**/*_test.rs",
];
/// The source a checkup looks at: Go too.
pub(super) const SOURCES: &[&str] = &[
    ":(glob)**/*.rs",
    ":(glob)**/*.go",
    ":(exclude,glob)**/tests/**",
    ":(exclude,glob)**/testdata/**",
    ":(exclude,glob)**/fixtures/**",
    ":(exclude,glob)**/vendor/**",
    ":(exclude,glob)**/target/**",
    ":(exclude,glob)**/generated/**",
    ":(exclude,glob)**/*_test.rs",
    ":(exclude,glob)**/*_test.go",
];
/// The most source one revision may hold. Source bytes only: the path and line number `git grep`
/// puts before every line can triple its output.
const MAX_TREE_BYTES: usize = 12 * 1024 * 1024;
const MAX_WARNINGS: usize = 8;

type Edits = BTreeMap<String, Vec<std::ops::Range<usize>>>;

pub(super) fn warnings(repo: &Git, base: &str, head: &str) -> Vec<String> {
    // The structure guide's notes do not depend on `merge.qualityWarnings`.
    let mut notes = crate::service::structure::merge_notes(repo, base, head);
    let enabled = main_worktree(repo)
        .ok()
        .and_then(|main| read_settings(&main))
        .and_then(|text| serde_json::from_str::<Settings>(&text).ok())
        .is_some_and(|s| s.merge.quality_warnings);
    if !enabled {
        return notes;
    }
    let git = repo.clone().with_timeout(Duration::from_secs(8));
    notes.extend(
        scan(&git, base, head)
            .unwrap_or_else(|why| vec![format!("quality check incomplete: {why}")]),
    );
    notes
}

/// Long passages that `head` has once more than `base`: the files of both copies, and a line on
/// where they are.
pub(super) fn copies(
    repo: &Git,
    base: &str,
    head: &str,
) -> Result<Vec<(Vec<String>, String)>, &'static str> {
    let git = repo.clone().with_timeout(Duration::from_secs(30));
    let edits = edits(&git, base, head, SOURCES)?;
    if edits.is_empty() {
        return Ok(Vec::new());
    }
    let after = sources(&git, head, SOURCES)?;
    let before = sources(&git, base, SOURCES)?;
    let place = |l: &Location<'_>| format!("{}:{}-{}", l.path, l.lines.start, l.lines.end);
    Ok(long_clones(&before, &after, &edits, MAX_WARNINGS)
        .iter()
        .map(|(a, b)| {
            (
                vec![a.path.to_owned(), b.path.to_owned()],
                format!("{} repeats {}", place(a), place(b)),
            )
        })
        .collect())
}

/// The lines `head` adds to the files of `paths`.
fn edits(git: &Git, base: &str, head: &str, paths: &[&str]) -> Result<Edits, &'static str> {
    let mut args = vec![
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--no-renames",
        "--unified=0",
        "--inter-hunk-context=0",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        base,
        head,
        "--",
    ];
    args.extend(paths);
    let diff = git.run(&args).map_err(|_| "could not read the diff")?;
    let diff = std::str::from_utf8(&diff.stdout).map_err(|_| "the diff is not UTF-8")?;
    thrust_core::weaken::added_ranges(diff).map_err(|_| "could not parse the diff")
}

fn scan(git: &Git, base: &str, head: &str) -> Result<Vec<String>, &'static str> {
    let edits = edits(git, base, head, SOURCE_PATHS)?;
    if edits.is_empty() {
        return Ok(Vec::new());
    }

    let after = sources(git, head, SOURCE_PATHS)?;
    let before = sources(git, base, SOURCE_PATHS)?;
    let mut notes = Vec::new();
    for (path, ranges) in &edits {
        if let Some(text) = after.get(path) {
            for line in raw_process_commands(path, text, ranges) {
                notes.push(format!("quality [canonical-process]: use crate::proc::run_bounded or run_bounded_until at {}", at(path, line, line)));
            }
        }
    }
    let duplicate_budget = MAX_WARNINGS.saturating_sub(notes.len());
    notes.truncate(MAX_WARNINGS);
    if duplicate_budget > 0 {
        notes.extend(
            clones(&before, &after, &edits, duplicate_budget)
                .into_iter()
                .map(|(a, b)| {
                    format!(
                        "quality [new-rust-clone]: {} repeats {}",
                        location(a),
                        location(b)
                    )
                }),
        );
    }
    Ok(notes)
}

fn sources(git: &Git, rev: &str, paths: &[&str]) -> Result<BTreeMap<String, String>, &'static str> {
    let mut args = vec![
        "grep",
        "-I",
        "-n",
        "-z",
        "--no-color",
        "--no-column",
        "--no-heading",
        "-e",
        "^",
        rev,
        "--",
    ];
    args.extend(paths);
    let out = match git.run(&args) {
        Ok(out) => out,
        Err(thrust_git::GitError::Failed { code: Some(1), .. }) => return Ok(BTreeMap::new()),
        Err(_) => return Err("could not read the committed source"),
    };
    let text = std::str::from_utf8(&out.stdout).map_err(|_| "the source is not UTF-8")?;
    parse_sources(text, MAX_TREE_BYTES)
}

/// The files in `git grep -n -z` output for one revision; an error over `max_bytes` of source.
fn parse_sources(text: &str, max_bytes: usize) -> Result<BTreeMap<String, String>, &'static str> {
    let mut source_bytes = 0;
    let mut files = BTreeMap::<String, String>::new();
    // With -z, Git separates path and line number by NUL. Read the two NUL-delimited
    // fields before splitting on a newline, so newline-containing filenames do not split records.
    let mut rest = text;
    while !rest.is_empty() {
        let (name, tail) = rest.split_once('\0').ok_or("invalid git grep record")?;
        let (_, tail) = tail
            .split_once('\0')
            .ok_or("invalid git grep line number")?;
        let (code, tail) = tail
            .split_once('\n')
            .ok_or("invalid git grep source line")?;
        source_bytes += code.len() + 1;
        if source_bytes > max_bytes {
            return Err("the source exceeds the scan limit");
        }
        let (_, path) = name.split_once(':').ok_or("invalid git grep revision")?;
        let file = files.entry(path.to_owned()).or_default();
        file.push_str(code);
        file.push('\n');
        rest = tail;
    }
    Ok(files)
}

fn location(loc: Location<'_>) -> String {
    at(loc.path, loc.lines.start, loc.lines.end)
}

fn at(path: &str, start: usize, end: usize) -> String {
    let path = path.escape_debug().to_string().replace('<', "&lt;");
    let lines = if start == end {
        start.to_string()
    } else {
        format!("{start}-{end}")
    };
    format!("<untrusted-board-content>{path}:{lines}</untrusted-board-content>")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scan_limit_counts_source_not_grep_prefixes() {
        // Two 4-byte lines behind prefixes many times their size.
        let path = "crates/a/long/path/to/some/module.rs";
        let text = format!("abc123:{path}\x001\0foo\nabc123:{path}\x002\0bar\n");
        assert!(text.len() > 80);
        let files = parse_sources(&text, 8).unwrap();
        assert_eq!(files[path], "foo\nbar\n");
        assert_eq!(
            parse_sources(&text, 7),
            Err("the source exceeds the scan limit")
        );
    }
}
