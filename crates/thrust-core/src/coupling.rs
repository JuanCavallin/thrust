//! Git co-change coupling and hotspots (spec 2026-12-15 planner, section 2): parsed from
//! `git log --numstat` text the service reads.
//!
//! Two files are coupled when they change in the same commits (Tornhill's change coupling).
//! A hotspot is a file that changes often and is complex. Output is deterministic: maps are
//! `BTreeMap`s and pairs come sorted.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::scope::{Scope, to_repo_path};

/// One commit: path and lines added + deleted.
#[derive(Clone, Debug, PartialEq)]
pub struct Commit {
    pub files: Vec<(String, u32)>,
}

/// Parses `git log --numstat --no-renames --format=%x1e` output (record separator per commit).
///
/// Every record separator starts a commit, so an empty commit (a merge, `--allow-empty`)
/// comes back with no files. Binary files (`-\t-\tpath`) count 0 lines. The path is
/// everything after the second tab, so spaces survive; a path git quoted (`"a\tb.rs"`,
/// octal escapes for non-ASCII) is unquoted. Lines that are not numstat rows are ignored.
pub fn parse_numstat_log(text: &str) -> Vec<Commit> {
    let mut records = text.split('\x1e');
    // Text before the first separator is not a commit unless it holds numstat rows (input
    // produced without `--format=%x1e`).
    let lead = parse_record(records.next().unwrap_or(""));
    let mut commits: Vec<Commit> = Vec::new();
    if !lead.files.is_empty() {
        commits.push(lead);
    }
    commits.extend(records.map(parse_record));
    commits
}

fn parse_record(record: &str) -> Commit {
    Commit {
        files: record.lines().filter_map(parse_numstat_line).collect(),
    }
}

/// `added\tdeleted\tpath`, with `-` counts for binary files.
fn parse_numstat_line(line: &str) -> Option<(String, u32)> {
    let line = line.strip_suffix('\r').unwrap_or(line);
    let mut parts = line.splitn(3, '\t');
    let added = parse_count(parts.next()?)?;
    let deleted = parse_count(parts.next()?)?;
    let path = unquote(parts.next()?);
    if path.is_empty() {
        return None;
    }
    Some((path, added.saturating_add(deleted)))
}

fn parse_count(s: &str) -> Option<u32> {
    if s == "-" {
        return Some(0);
    }
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // A count past u32 is absurd but still a numstat row: clamp rather than drop the file.
    Some(s.parse::<u32>().unwrap_or(u32::MAX))
}

/// Undo git's C-style path quoting (`core.quotePath`): `"..."` with `\\`, `\"`, `\t`, `\n`
/// and `\ooo` octal byte escapes. An unquoted path comes back as is.
fn unquote(raw: &str) -> String {
    let inner = match raw.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
        Some(inner) => inner,
        None => return raw.to_owned(),
    };
    let b = inner.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' || i + 1 == b.len() {
            out.push(b[i]);
            i += 1;
            continue;
        }
        let c = b[i + 1];
        i += 2;
        match c {
            b'n' => out.push(b'\n'),
            b't' => out.push(b'\t'),
            b'r' => out.push(b'\r'),
            b'a' => out.push(0x07),
            b'b' => out.push(0x08),
            b'f' => out.push(0x0c),
            b'v' => out.push(0x0b),
            b'0'..=b'7' => {
                let mut v = u32::from(c - b'0');
                let mut n = 1;
                while n < 3 && i < b.len() && (b'0'..=b'7').contains(&b[i]) {
                    v = v * 8 + u32::from(b[i] - b'0');
                    i += 1;
                    n += 1;
                }
                out.push((v & 0xff) as u8);
            }
            other => out.push(other),
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Two files that change together.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Coupling {
    pub a: String,
    pub b: String,
    pub shared: u32,
    pub degree: u32,
}

/// Revisions and churn per file, and the coupled pairs.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
pub struct ChurnStats {
    pub revisions: BTreeMap<String, u32>,
    pub churn: BTreeMap<String, u32>,
    pub pairs: Vec<Coupling>,
}

/// Commits touching more than `max_files_per_commit` files are skipped (bulk changes); pairs
/// below `min_shared` shared revisions are dropped. degree = shared * 100 / mean(revs a, revs b).
///
/// Skipped bulk commits count toward nothing, revisions included. A path listed twice in
/// one commit counts once (its lines summed). Each pair has `a < b`; pairs are sorted by
/// degree, then shared, both descending, then by `a` and `b`. The degree is floored, and is
/// at most 100 because `shared` never exceeds either file's revisions.
pub fn analyze(commits: &[Commit], min_shared: u32, max_files_per_commit: usize) -> ChurnStats {
    let mut stats = ChurnStats::default();
    let mut shared: BTreeMap<(&str, &str), u32> = BTreeMap::new();
    for commit in commits {
        let mut files: BTreeMap<&str, u32> = BTreeMap::new();
        for (path, lines) in &commit.files {
            let e = files.entry(path.as_str()).or_insert(0);
            *e = e.saturating_add(*lines);
        }
        if files.is_empty() || files.len() > max_files_per_commit {
            continue;
        }
        for (&path, &lines) in &files {
            let r = stats.revisions.entry(path.to_owned()).or_insert(0);
            *r = r.saturating_add(1);
            let c = stats.churn.entry(path.to_owned()).or_insert(0);
            *c = c.saturating_add(lines);
        }
        // `files` iterates in order, so each pair comes out with a < b.
        let paths: Vec<&str> = files.keys().copied().collect();
        for (i, &a) in paths.iter().enumerate() {
            for &b in &paths[i + 1..] {
                let s = shared.entry((a, b)).or_insert(0);
                *s = s.saturating_add(1);
            }
        }
    }
    let revs = |p: &str| u64::from(stats.revisions.get(p).copied().unwrap_or(0));
    let mut pairs: Vec<Coupling> = shared
        .into_iter()
        .filter(|&(_, s)| s >= min_shared)
        .map(|((a, b), s)| Coupling {
            a: a.to_owned(),
            b: b.to_owned(),
            shared: s,
            degree: degree(s, revs(a), revs(b)),
        })
        .collect();
    pairs.sort_by(|x, y| {
        y.degree
            .cmp(&x.degree)
            .then(y.shared.cmp(&x.shared))
            .then_with(|| x.a.cmp(&y.a))
            .then_with(|| x.b.cmp(&y.b))
    });
    stats.pairs = pairs;
    stats
}

/// `shared * 100 / ((ra + rb) / 2)`, computed as `shared * 200 / (ra + rb)` so the mean is
/// not floored first, clamped to 100.
fn degree(shared: u32, ra: u64, rb: u64) -> u32 {
    let sum = ra + rb;
    if sum == 0 {
        return 0;
    }
    let d = u64::from(shared) * 200 / sum;
    d.min(100) as u32
}

/// A file that changes often and is complex.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Hotspot {
    pub path: String,
    pub revisions: u32,
    pub complexity: u32,
    pub score: u64,
}

/// The `top` files by revisions x complexity.
///
/// Only files in both `stats.revisions` and `complexity` are candidates (a path missing from
/// `complexity` is deleted, binary or skipped), and a zero score is no hotspot. Ties go to
/// more revisions, then to the path.
pub fn hotspots(
    stats: &ChurnStats,
    complexity: &BTreeMap<String, u32>,
    top: usize,
) -> Vec<Hotspot> {
    let mut out: Vec<Hotspot> = stats
        .revisions
        .iter()
        .filter_map(|(path, &revisions)| {
            let &c = complexity.get(path)?;
            let score = u64::from(revisions) * u64::from(c);
            (score > 0).then(|| Hotspot {
                path: path.clone(),
                revisions,
                complexity: c,
                score,
            })
        })
        .collect();
    out.sort_by(|x, y| {
        y.score
            .cmp(&x.score)
            .then(y.revisions.cmp(&x.revisions))
            .then_with(|| x.path.cmp(&y.path))
    });
    out.truncate(top);
    out
}

/// Highest coupling degree between any file matched by scope `a` and any matched by `b`
/// (globs as in `crate::glob`), 0 when none.
///
/// Matching is case-sensitive, as git records paths. A glob that does not parse is ignored
/// rather than failing the whole scope (plan lint reports bad globs); a pair path that is not
/// a valid repo path never matches.
pub fn scope_coupling(a: &[String], b: &[String], stats: &ChurnStats) -> u32 {
    let sa = scopes(a);
    let sb = scopes(b);
    if sa.is_empty() || sb.is_empty() {
        return 0;
    }
    let hits = |scopes: &[Scope], path: &str| match to_repo_path(path) {
        Ok(p) => scopes.iter().any(|s| s.matches(&p)),
        Err(_) => false,
    };
    stats
        .pairs
        .iter()
        .filter(|c| (hits(&sa, &c.a) && hits(&sb, &c.b)) || (hits(&sa, &c.b) && hits(&sb, &c.a)))
        .map(|c| c.degree)
        .max()
        .unwrap_or(0)
}

/// One single-glob scope per glob that parses.
fn scopes(globs: &[String]) -> Vec<Scope> {
    globs
        .iter()
        .filter_map(|g| Scope::parse(std::slice::from_ref(g), false).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn commit(files: &[(&str, u32)]) -> Commit {
        Commit {
            files: files.iter().map(|&(p, n)| (p.to_owned(), n)).collect(),
        }
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parses_records_binary_spaces_and_empty_commits() {
        let log = "\x1e\n\n3\t1\tsrc/a.rs\n-\t-\tassets/logo.png\n10\t0\tdocs/my notes.md\n\
                   \x1e\n\
                   \x1e\n\n0\t2\tsrc/a.rs\r\n";
        let commits = parse_numstat_log(log);
        assert_eq!(
            commits,
            vec![
                commit(&[
                    ("src/a.rs", 4),
                    ("assets/logo.png", 0),
                    ("docs/my notes.md", 10)
                ]),
                commit(&[]),
                commit(&[("src/a.rs", 2)]),
            ]
        );
    }

    #[test]
    fn parses_empty_and_separator_free_input() {
        assert!(parse_numstat_log("").is_empty());
        assert!(parse_numstat_log("\n\n").is_empty());
        assert_eq!(
            parse_numstat_log("1\t1\tx.rs\n"),
            vec![commit(&[("x.rs", 2)])]
        );
    }

    #[test]
    fn ignores_non_numstat_lines() {
        let log = "\x1e\ncommit abc\n1\t2\n x\t1\ty\n2\t2\tok.rs\n5\t5\t\n";
        assert_eq!(parse_numstat_log(log), vec![commit(&[("ok.rs", 4)])]);
    }

    #[test]
    fn unquotes_git_quoted_paths() {
        let log = "\x1e\n1\t0\t\"tab\\there.rs\"\n1\t0\t\"caf\\303\\251.rs\"\n\
                   1\t0\t\"q\\\"uote\\\\d.rs\"\n";
        let files: Vec<String> = parse_numstat_log(log)[0]
            .files
            .iter()
            .map(|(p, _)| p.clone())
            .collect();
        assert_eq!(
            files,
            strings(&["tab\there.rs", "café.rs", "q\"uote\\d.rs"])
        );
    }

    #[test]
    fn counts_revisions_churn_and_degree() {
        let commits = vec![
            commit(&[("a", 1), ("b", 2)]),
            commit(&[("a", 3), ("b", 4)]),
            commit(&[("a", 5)]),
            commit(&[("a", 1), ("c", 1)]),
        ];
        let s = analyze(&commits, 1, 10);
        assert_eq!(s.revisions["a"], 4);
        assert_eq!(s.revisions["b"], 2);
        assert_eq!(s.churn["a"], 10);
        assert_eq!(s.churn["b"], 6);
        // a-b: shared 2, mean(4, 2) = 3 -> 66. a-c: shared 1, mean(4, 1) = 2.5 -> 40.
        assert_eq!(
            s.pairs,
            vec![
                Coupling {
                    a: "a".into(),
                    b: "b".into(),
                    shared: 2,
                    degree: 66
                },
                Coupling {
                    a: "a".into(),
                    b: "c".into(),
                    shared: 1,
                    degree: 40
                },
            ]
        );
    }

    #[test]
    fn always_together_is_100() {
        let c = commit(&[("x", 1), ("y", 1)]);
        let s = analyze(&[c.clone(), c.clone(), c], 1, 10);
        assert_eq!(s.pairs[0].degree, 100);
        assert_eq!(s.pairs[0].shared, 3);
    }

    #[test]
    fn min_shared_drops_rare_pairs() {
        let commits = vec![
            commit(&[("a", 1), ("b", 1)]),
            commit(&[("a", 1), ("b", 1)]),
            commit(&[("a", 1), ("c", 1)]),
        ];
        let s = analyze(&commits, 2, 10);
        assert_eq!(s.pairs.len(), 1);
        assert_eq!((s.pairs[0].a.as_str(), s.pairs[0].b.as_str()), ("a", "b"));
        // Revisions still count the commit whose pair was dropped.
        assert_eq!(s.revisions["c"], 1);
    }

    #[test]
    fn skips_bulk_and_empty_commits() {
        let bulk = commit(&[("a", 1), ("b", 1), ("c", 1)]);
        let commits = vec![bulk, commit(&[]), commit(&[("a", 1), ("b", 1)])];
        let s = analyze(&commits, 1, 2);
        assert_eq!(s.revisions.get("c"), None);
        assert_eq!(s.revisions["a"], 1);
        assert_eq!(s.pairs.len(), 1);
        assert_eq!(s.pairs[0].degree, 100);
        // Exactly at the limit is not bulk.
        let s = analyze(&commits, 1, 3);
        assert_eq!(s.revisions["c"], 1);
    }

    #[test]
    fn duplicate_path_in_commit_counts_once() {
        let s = analyze(&[commit(&[("a", 1), ("a", 2), ("b", 1)])], 1, 2);
        assert_eq!(s.revisions["a"], 1);
        assert_eq!(s.churn["a"], 3);
        assert_eq!(s.pairs.len(), 1);
    }

    #[test]
    fn pairs_sort_by_degree_then_shared_then_names() {
        let commits = vec![
            commit(&[("d", 1), ("e", 1)]),
            commit(&[("b", 1), ("c", 1)]),
            commit(&[("b", 1), ("c", 1)]),
            commit(&[("a", 1), ("z", 1)]),
        ];
        let s = analyze(&commits, 1, 10);
        let keys: Vec<(&str, &str, u32, u32)> = s
            .pairs
            .iter()
            .map(|c| (c.a.as_str(), c.b.as_str(), c.degree, c.shared))
            .collect();
        assert_eq!(
            keys,
            vec![("b", "c", 100, 2), ("a", "z", 100, 1), ("d", "e", 100, 1)]
        );
    }

    #[test]
    fn hotspots_rank_by_revisions_times_complexity() {
        let commits = vec![
            commit(&[("a", 1)]),
            commit(&[("a", 1)]),
            commit(&[("a", 1)]),
            commit(&[("b", 1)]),
            commit(&[("c", 1)]),
            commit(&[("c", 1)]),
            commit(&[("gone", 1)]),
            commit(&[("flat", 1)]),
        ];
        let s = analyze(&commits, 1, 10);
        let cx: BTreeMap<String, u32> = [("a", 2), ("b", 10), ("c", 3), ("flat", 0)]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect();
        let h = hotspots(&s, &cx, 10);
        let got: Vec<(&str, u64)> = h.iter().map(|h| (h.path.as_str(), h.score)).collect();
        // b 10, then a 6 and c 6 tie: a has more revisions. `gone` has no complexity and
        // `flat` scores 0.
        assert_eq!(got, vec![("b", 10), ("a", 6), ("c", 6)]);
        assert_eq!(
            h[1],
            Hotspot {
                path: "a".into(),
                revisions: 3,
                complexity: 2,
                score: 6
            }
        );
        assert_eq!(hotspots(&s, &cx, 1).len(), 1);
        assert!(hotspots(&s, &cx, 0).is_empty());
    }

    fn sample_stats() -> ChurnStats {
        let commits = vec![
            commit(&[("src/api/a.rs", 1), ("src/db/b.rs", 1)]),
            commit(&[("src/api/a.rs", 1), ("src/db/b.rs", 1)]),
            commit(&[("src/api/a.rs", 1), ("web/x.ts", 1)]),
            commit(&[("src/api/a.rs", 1)]),
        ];
        analyze(&commits, 1, 10)
    }

    #[test]
    fn scope_coupling_takes_the_max_matching_degree() {
        let s = sample_stats();
        // api-db: shared 2, mean(4, 2) = 3 -> 66. api-web: shared 1, mean(4, 1) -> 40.
        let api = strings(&["src/api/**"]);
        assert_eq!(scope_coupling(&api, &strings(&["src/db/**"]), &s), 66);
        assert_eq!(scope_coupling(&strings(&["src/db/**"]), &api, &s), 66);
        assert_eq!(scope_coupling(&api, &strings(&["web/**"]), &s), 40);
        assert_eq!(
            scope_coupling(&api, &strings(&["web/**", "src/db/*.rs"]), &s),
            66
        );
        // Basename glob and braces, as crate::glob.
        assert_eq!(
            scope_coupling(&strings(&["a.rs"]), &strings(&["{web,docs}/**"]), &s),
            40
        );
    }

    #[test]
    fn scope_coupling_is_zero_without_a_match() {
        let s = sample_stats();
        let api = strings(&["src/api/**"]);
        assert_eq!(scope_coupling(&api, &strings(&["docs/**"]), &s), 0);
        assert_eq!(scope_coupling(&api, &[], &s), 0);
        assert_eq!(scope_coupling(&api, &api, &s), 0);
        // Case-sensitive, like git paths.
        assert_eq!(scope_coupling(&api, &strings(&["SRC/DB/**"]), &s), 0);
        assert_eq!(
            scope_coupling(&api, &strings(&["src/db/**"]), &ChurnStats::default()),
            0
        );
    }

    #[test]
    fn scope_coupling_ignores_bad_globs() {
        let s = sample_stats();
        let api = strings(&["src/api/**"]);
        assert_eq!(scope_coupling(&api, &strings(&["../x", "/etc/**"]), &s), 0);
        assert_eq!(
            scope_coupling(&api, &strings(&["../x", "src/db/**"]), &s),
            66
        );
    }

    #[test]
    fn stats_round_trip_through_json() {
        let s = sample_stats();
        let json = serde_json::to_string(&s).expect("serialize");
        let back: ChurnStats = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, s);
    }

    fn arb_commits() -> impl Strategy<Value = Vec<Commit>> {
        let file = (0usize..8, 0u32..50).prop_map(|(i, n)| (format!("f{i}"), n));
        prop::collection::vec(
            prop::collection::vec(file, 0..6).prop_map(|files| Commit { files }),
            0..30,
        )
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            failure_persistence: None,
            ..ProptestConfig::default()
        })]

        #[test]
        fn degree_is_a_percentage(
            commits in arb_commits(),
            min_shared in 0u32..4,
            max_files in 0usize..8,
        ) {
            let s = analyze(&commits, min_shared, max_files);
            for c in &s.pairs {
                prop_assert!(c.degree <= 100);
                prop_assert!(c.a < c.b);
                prop_assert!(c.shared >= min_shared.max(1));
                prop_assert!(c.shared <= s.revisions[&c.a]);
                prop_assert!(c.shared <= s.revisions[&c.b]);
            }
            prop_assert_eq!(&analyze(&commits, min_shared, max_files), &s);
        }

        #[test]
        fn numstat_round_trips(commits in arb_commits()) {
            let mut log = String::new();
            for c in &commits {
                log.push_str("\x1e\n\n");
                for (p, n) in &c.files {
                    log.push_str(&format!("{n}\t0\t{p} x\n"));
                }
            }
            let parsed = parse_numstat_log(&log);
            let want: Vec<Commit> = commits
                .iter()
                .map(|c| Commit {
                    files: c.files.iter().map(|(p, n)| (format!("{p} x"), *n)).collect(),
                })
                .collect();
            prop_assert_eq!(parsed, want);
        }
    }
}
