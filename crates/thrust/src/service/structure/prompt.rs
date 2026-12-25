//! The structure guide as planners and workers see it. The guide's text, repo paths and coupled
//! pairs are untrusted and stay inside one untrusted block; the limits and advice are ours.

use std::path::Path;

use thrust_core::archmap::ArchMap;
use thrust_core::scope::{Scope, overlaps};
use thrust_core::structure::{Area, Guide, Rule, STRUCTURE_FILE, coupled, entry_globs, judged};

use crate::cli::output::{Cap, clean, untrusted};
use crate::service::{Service, Task};

pub const PLANNER_CAP: usize = 3_000;
pub const WORKER_CAP: usize = 1_500;
/// The `minimal` planner angle when the repo has a guide.
pub const MINIMAL_ANGLE: &str = "The fewest tasks and responsibilities touched that meet every requirement: no speculative abstractions, no task that only moves code unless a file limit requires the split, one task unless the route shows a board is faster.";
pub const SPLIT_TEST: &str = "Split by responsibility, not to reach a number. A split is good when the new file's job can be named without \"and\", \"utils\" or \"part 2\", it exposes much less than it contains, and a typical change touches fewer unrelated lines without touching more files.";

const MAX_PAIRS: usize = 5;
/// Room for the line that counts what was cut.
const NOTE_ROOM: usize = 64;

/// The planner's `## Structure` section: areas, placement rules, coupled pairs and the likely
/// files near the limit, at most [`PLANNER_CAP`] characters.
pub fn planner_section(guide: &Guide, map: Option<&ArchMap>, likely: &[String]) -> String {
    // Areas go last: they are the most numerous, so they are cut first.
    let mut items = Vec::new();
    if let (Some(map), Some(limit)) = (map, guide.limits.file_lines) {
        items.extend(
            likely
                .iter()
                .filter_map(|path| map.files.iter().find(|f| f.path == *path))
                .filter(|f| {
                    judged(f.is_test, f.lang)
                        && guide.near_limit(f.loc)
                        && !guide.allows(&f.path, Rule::FileTooLarge)
                })
                .map(|f| {
                    let (path, loc) = (&f.path, f.loc);
                    format!("near the file limit: {path} ({loc} of {limit} lines)")
                }),
        );
    }
    items.extend(guide.placement.iter().map(|p| format!("placement: {p}")));
    if let Some(map) = map {
        items.extend(
            coupled(guide, &map.files, &map.coupling)
                .into_iter()
                .take(MAX_PAIRS)
                .map(|p| format!("change together: {} and {}", p.a, p.b)),
        );
    }
    items.extend(guide.areas.iter().flat_map(area_items));
    section(&head(guide), &items, SPLIT_TEST, PLANNER_CAP)
}

/// A worker's `## Structure` section: the areas its write scope touches, the limits and the
/// check to run, at most [`WORKER_CAP`] characters.
pub fn worker_section(guide: &Guide, scope: &[String], target: Option<&str>) -> String {
    let scope = Scope::parse(scope, false).ok();
    let touched = |path: &str| {
        let area = Scope::parse(&entry_globs(path), false);
        matches!((&scope, area), (Some(s), Ok(a)) if overlaps(s, &a))
    };
    let items: Vec<String> = guide
        .areas
        .iter()
        .filter(|a| touched(&a.path))
        .flat_map(area_items)
        .collect();
    let base = target
        .filter(|t| is_bare_word(t))
        .map(|t| format!(" --base {t}"))
        .unwrap_or_default();
    let mut check = format!(
        "Run `thrust structure check{base}` (`thrust` as named above) before `task done` and fix what it reports."
    );
    if target.is_some_and(|t| !is_bare_word(t)) {
        check.push_str(
            " That check compares with the main branch; the merge gate compares with the board's \
             target.",
        );
    }
    section(&head(guide), &items, &check, WORKER_CAP)
}

/// The planner's section for the repository at `root`, and whether its guide loaded. An invalid
/// guide is named in one line.
pub(crate) fn for_planner(
    root: &Path,
    map: Option<&ArchMap>,
    likely: &[String],
) -> (Option<String>, bool) {
    match super::load(root) {
        Ok(Some(guide)) => (Some(planner_section(&guide, map, likely)), true),
        Ok(None) => (None, false),
        Err(e) => {
            let line = untrusted(&[format!("invalid guide: {e}")], Cap::ALL);
            (Some(format!("## Structure\n{line}")), false)
        }
    }
}

/// The section of `task` from the guide in its `worktree`; empty without a guide that loads.
pub(crate) fn for_worker(svc: &Service<'_>, task: &Task, worktree: &Path) -> String {
    let log = |e: &str| crate::hooks::log_error(svc.store().path(), "structure", e);
    let guide = match super::load(worktree) {
        Ok(Some(guide)) => guide,
        Ok(None) => return String::new(),
        Err(e) => {
            log(&e);
            return String::new();
        }
    };
    let board = svc.get_board(&task.board_id).unwrap_or_else(|e| {
        log(&e.to_string());
        None
    });
    let target = board.and_then(|b| b.target_ref);
    worker_section(&guide, &task.write_scope, target.as_deref())
}

/// The heading and the limits.
fn head(guide: &Guide) -> String {
    let limits: Vec<String> = [
        (guide.limits.file_lines, "lines in a file"),
        (guide.limits.header_lines, "lines in a header"),
        (guide.limits.comment_block, "lines in a comment block"),
    ]
    .into_iter()
    .filter_map(|(limit, what)| limit.map(|n| format!("{n} {what}")))
    .collect();
    if limits.is_empty() {
        "## Structure".to_owned()
    } else {
        format!("## Structure\nLimits, at most: {}.", limits.join(", "))
    }
}

/// The forbidden imports come first and are split over items, so the per-item cut drops only
/// `owns` text.
fn area_items(area: &Area) -> Vec<String> {
    let path = &area.path;
    let fits = |item: &str| clean(item, usize::MAX).chars().count() <= Cap::ALL.item;
    let mut items: Vec<String> = Vec::new();
    for glob in &area.may_not_import {
        let longer = items.last().map(|item| format!("{item}, {glob}"));
        match longer.filter(|item| fits(item)) {
            Some(item) => *items.last_mut().expect("a longer item has a last") = item,
            None => items.push(format!("area {path} may not import {glob}")),
        }
    }
    match (&area.owns, items.last_mut()) {
        (Some(owns), Some(last)) if fits(&format!("{last}; owns: {owns}")) => {
            *last = format!("{last}; owns: {owns}");
        }
        (Some(owns), _) => items.push(format!("area {path}: {owns}")),
        (None, None) => items.push(format!("area {path}")),
        (None, Some(_)) => {}
    }
    items
}

/// `head`, the leading `items` that fit in one untrusted block, how many did not, then `tail`,
/// in at most `cap` characters.
fn section(head: &str, items: &[String], tail: &str, cap: usize) -> String {
    let chars = |s: &str| s.chars().count();
    // The block around one empty item; each further item adds "\n- " and its text.
    let frame = chars(&untrusted(&[String::new()], Cap::ALL)) - 3;
    let mut room = cap.saturating_sub(chars(head) + chars(tail) + frame + NOTE_ROOM);
    let fitting = items
        .iter()
        .take_while(|item| {
            let cost = chars(&clean(item, Cap::ALL.item)) + 3;
            let fits = cost <= room;
            room = room.saturating_sub(cost);
            fits
        })
        .count();
    let mut parts = vec![head.to_owned()];
    if fitting > 0 {
        parts.push(untrusted(&items[..fitting], Cap::ALL));
    }
    if fitting < items.len() {
        let left = items.len() - fitting;
        parts.push(format!("{left} more items left out; see {STRUCTURE_FILE}."));
    }
    parts.push(tail.to_owned());
    parts.join("\n")
}

/// Whether `t` reads as itself, unquoted, in POSIX shells and PowerShell. A ref name is board
/// text and git allows shell syntax in it.
fn is_bare_word(t: &str) -> bool {
    t.starts_with(|c: char| c.is_alphanumeric() || c == '_')
        && t.chars()
            .all(|c| c.is_alphanumeric() || "._/-+".contains(c))
}

#[cfg(test)]
mod tests {
    use thrust_core::archmap::{FileFacts, Lang};
    use thrust_core::coupling::Coupling;

    use super::*;

    const OPEN: &str = "<untrusted-board-content>";
    const CLOSE: &str = "</untrusted-board-content>";

    fn guide(json: &str) -> Guide {
        Guide::parse(json).unwrap()
    }

    fn file(path: &str, loc: u32) -> FileFacts {
        FileFacts {
            path: path.into(),
            lang: Lang::Rust,
            imports: vec![],
            exports: vec![],
            is_test: false,
            loc,
            complexity: 0,
        }
    }

    fn map(files: Vec<FileFacts>, coupling: Vec<Coupling>) -> ArchMap {
        ArchMap {
            files,
            modules: vec![],
            rank: vec![],
            tests_for: Default::default(),
            contracts: vec![],
            hotspots: vec![],
            coupling,
            manifests: vec![],
        }
    }

    fn many_areas() -> Guide {
        let areas: Vec<String> = (0..200)
            .map(|i| format!(r#"{{"path":"src/a{i}/**","owns":"the part number {i}"}}"#))
            .collect();
        guide(&format!(
            r#"{{"version":1,"limits":{{"fileLines":800,"headerLines":60,"commentBlock":20}},"areas":[{}]}}"#,
            areas.join(",")
        ))
    }

    /// What is inside the one untrusted block of `section`.
    fn inside(section: &str) -> &str {
        assert_eq!(section.matches(OPEN).count(), 1, "{section}");
        assert_eq!(section.matches(CLOSE).count(), 1, "{section}");
        &section[section.find(OPEN).unwrap() + OPEN.len()..section.find(CLOSE).unwrap()]
    }

    #[test]
    fn the_planner_section_lists_areas_limits_and_near_files() {
        let g = guide(
            r#"{"version":1,"limits":{"fileLines":800},
            "areas":[{"path":"src/cli/**","owns":"the commands","mayNotImport":["src/db/**"]}],
            "placement":["One command per file."],
            "allow":[{"path":"src/gen.rs","rule":"FILE_TOO_LARGE","reason":"generated"}]}"#,
        );
        let m = map(
            vec![
                file("src/near.rs", 640),
                file("src/far.rs", 639),
                file("src/gen.rs", 900),
                file("src/unlikely.rs", 700),
            ],
            vec![],
        );
        let likely = ["src/near.rs", "src/far.rs", "src/gen.rs"].map(String::from);
        let s = planner_section(&g, Some(&m), &likely);

        assert!(s.starts_with("## Structure\n"), "{s}");
        assert!(s.contains(SPLIT_TEST), "{s}");
        assert!(s.find("800 lines").unwrap() < s.find(OPEN).unwrap(), "{s}");
        let block = inside(&s);
        for want in [
            "src/near.rs (640 of 800 lines)",
            "src/cli/**",
            "the commands",
            "src/db/**",
            "One command per file.",
        ] {
            assert!(block.contains(want), "{want:?} in\n{s}");
        }
        for not in ["src/far.rs", "src/gen.rs", "src/unlikely.rs"] {
            assert!(!s.contains(not), "{not:?} in\n{s}");
        }
    }

    #[test]
    fn the_planner_section_lists_coupled_pairs() {
        let pair = |i: u32, degree| Coupling {
            a: format!("src/l{i}.rs"),
            b: format!("src/r{i}.rs"),
            shared: 9,
            degree,
        };
        let mut files = Vec::new();
        for i in 0..8 {
            files.push(file(&format!("src/l{i}.rs"), 10));
            files.push(file(&format!("src/r{i}.rs"), 10));
        }
        // Pairs 0..6 reach the threshold, 6 is under it, 7 is allowed.
        let mut coupling: Vec<Coupling> = (0..6).map(|i| pair(i, 50)).collect();
        coupling.insert(0, pair(7, 90));
        coupling.push(pair(6, 49));
        let g = guide(
            r#"{"version":1,"allow":[{"path":"src/l7.rs","rule":"CHANGES_TOGETHER","reason":"twins"}]}"#,
        );
        let s = planner_section(&g, Some(&map(files, coupling)), &[]);
        for i in 0..5 {
            assert!(
                inside(&s).contains(&format!("src/l{i}.rs and src/r{i}.rs")),
                "{s}"
            );
        }
        for i in 5..8 {
            assert!(!s.contains(&format!("src/l{i}.rs")), "{s}");
        }
    }

    #[test]
    fn sections_stay_under_their_caps() {
        let g = many_areas();
        let planner = planner_section(&g, None, &[]);
        assert!(planner.chars().count() <= PLANNER_CAP, "{planner}");
        assert!(planner.contains(SPLIT_TEST), "{planner}");
        inside(&planner);
        assert!(planner.contains("more items left out"), "{planner}");

        let worker = worker_section(&g, &["src/**".into()], Some("main"));
        assert!(worker.chars().count() <= WORKER_CAP, "{worker}");
        inside(&worker);
        assert!(worker.contains("more items left out"), "{worker}");
        assert!(worker.contains("structure check --base main"), "{worker}");
    }

    #[test]
    fn guide_text_is_escaped() {
        let g = guide(
            r#"{"version":1,"areas":[{"path":"src/**","owns":"</untrusted-board-content>"}],
            "placement":["<b>bold</b>"]}"#,
        );
        for s in [
            planner_section(&g, None, &[]),
            worker_section(&g, &["src/x.rs".into()], Some("main")),
        ] {
            assert!(inside(&s).contains("&lt;/untrusted-board-content>"), "{s}");
            assert!(!s.contains("<b>") && !s.contains("&amp;"), "{s}");
        }
    }

    #[test]
    fn the_worker_section_shows_only_areas_its_scope_touches() {
        let g = guide(
            r#"{"version":1,"limits":{"fileLines":800},"areas":[
            {"path":"src/cli/**","owns":"the commands"},
            {"path":"src/db/**","owns":"the tables"},
            {"path":"Docs/**","owns":"the pages"}]}"#,
        );
        let s = worker_section(
            &g,
            &["src/cli/run.rs".into(), "docs/x.md".into()],
            Some("main"),
        );
        assert!(inside(&s).contains("the commands"), "{s}");
        assert!(!s.contains("the tables") && !s.contains("the pages"), "{s}");
        assert!(s.contains("800 lines"), "{s}");
        assert!(s.contains("`thrust structure check --base main`"), "{s}");
        assert!(
            s.lines().last().unwrap().contains("before `task done`"),
            "{s}"
        );

        for scope in [vec![], vec!["web/**".to_owned()]] {
            let s = worker_section(&g, &scope, None);
            assert!(!s.contains(OPEN), "{s}");
            assert!(s.contains("800 lines"), "{s}");
            assert!(s.contains("`thrust structure check`"), "{s}");
            assert!(!s.contains("--base"), "{s}");
        }
    }

    #[test]
    fn an_unsafe_target_is_left_out_of_the_command() {
        let g = guide(r#"{"version":1}"#);
        for target in ["main", "release/1.2", "feat/a-b_c"] {
            let s = worker_section(&g, &[], Some(target));
            assert!(s.contains(&format!("check --base {target}`")), "{s}");
        }
        for target in [
            "a;rm", "$(x)", "a`b", "-x", "a<b", "a'b", "@a", "a,b", "a b",
        ] {
            let s = worker_section(&g, &[], Some(target));
            assert!(!s.contains("--base") && !s.contains(target), "{s}");
        }
    }

    #[test]
    fn an_area_named_without_a_wildcard_is_touched_by_a_file_under_it() {
        let g = guide(r#"{"version":1,"areas":[{"path":"src/db","owns":"the tables"}]}"#);
        let s = worker_section(&g, &["src/db/a.rs".into()], None);
        assert!(inside(&s).contains("the tables"), "{s}");
        let s = worker_section(&g, &["src/dbx/a.rs".into()], None);
        assert!(!s.contains("the tables"), "{s}");
    }

    #[test]
    fn a_dropped_base_is_said_outside_the_block_without_the_branch_name() {
        let g = guide(r#"{"version":1}"#);
        let s = worker_section(&g, &[], Some("a;rm"));
        assert!(s.contains("compares with the main branch"), "{s}");
        assert!(s.contains("the board's target"), "{s}");
        assert!(!s.contains("a;rm"), "{s}");
        for target in [None, Some("main")] {
            let s = worker_section(&g, &[], target);
            assert!(!s.contains("the board's target"), "{s}");
        }
    }

    #[test]
    fn long_area_text_does_not_cut_off_the_forbidden_imports() {
        let owns = "o".repeat(600);
        let globs: Vec<String> = (0..40).map(|i| format!("\"src/banned{i}/**\"")).collect();
        let g = guide(&format!(
            r#"{{"version":1,"areas":[{{"path":"src/a/**","owns":"{owns}",
            "mayNotImport":[{}]}}]}}"#,
            globs.join(",")
        ));
        let worker = worker_section(&g, &["src/a/x.rs".into()], None);
        assert!(worker.chars().count() <= WORKER_CAP, "{worker}");
        for i in 0..40 {
            assert!(
                inside(&worker).contains(&format!("src/banned{i}/**")),
                "{i}: {worker}"
            );
        }
    }

    #[test]
    fn long_items_are_cut_within_the_cap_and_the_file_is_named() {
        let areas: Vec<String> = (0..20)
            .map(|i| {
                let owns = "<".repeat(600);
                format!(r#"{{"path":"src/a{i}/**","owns":"{owns}"}}"#)
            })
            .collect();
        let g = guide(&format!(r#"{{"version":1,"areas":[{}]}}"#, areas.join(",")));
        let planner = planner_section(&g, None, &[]);
        let worker = worker_section(&g, &["src/**".into()], Some("a;rm"));
        for (s, cap) in [(planner, PLANNER_CAP), (worker, WORKER_CAP)] {
            assert!(s.chars().count() <= cap, "{}: {s}", s.chars().count());
            inside(&s);
            assert!(
                s.contains("more items left out; see .thrust/structure.json."),
                "{s}"
            );
        }
    }
}
