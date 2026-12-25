//! The structure guide's plan lints: a scope that would lead its worker into a violation.

use std::collections::BTreeSet;

use super::{Analysis, LintCode, LintContext, Out, Severity, literal_path};
use crate::archmap::{is_test_path, lang_of};
use crate::structure::{Mode, Rule, STRUCTURE_FILE, covers_siblings, judged, sibling_glob};

/// Only literal scope paths are checked: a glob names no one file.
pub(super) fn lint_structure(a: &Analysis<'_>, ctx: &LintContext<'_>, out: &mut Out) {
    let Some(guide) = ctx.structure else { return };
    // No map, so no file list: every existing file would look new.
    let known: Option<BTreeSet<&str>> = ctx
        .files
        .filter(|f| !f.is_empty())
        .map(|f| f.iter().map(String::as_str).collect());
    // The map leaves some files out; `tracked` has them.
    let is_new = |p: &str| {
        known.as_ref().is_some_and(|k| !k.contains(p))
            && !ctx.tracked.is_some_and(|t| t.contains(p))
    };
    for (i, t) in a.tasks.iter().enumerate() {
        let paths: BTreeSet<String> = t
            .write_scope
            .iter()
            .filter_map(|g| literal_path(g))
            .collect();
        for p in paths {
            if !judged(is_test_path(&p), lang_of(&p)) {
                continue;
            }
            let mut push = |code, severity, message| {
                out.push(i, code, severity, vec![a.key(i)], message);
            };
            let loc = ctx.locs.and_then(|l| l.get(&p)).copied();
            if let (Some(loc), Some(limit)) = (loc, guide.limits.file_lines)
                && guide.near_limit(loc)
                && !guide.allows(&p, Rule::FileTooLarge)
                && let (Some(scope), Some(parts)) = (&a.scopes[i], sibling_glob(&p))
                && !covers_siblings(scope, &p)
            {
                let head = format!(
                    "task {} writes {p}, which has {loc} lines (limit {limit})",
                    t.key
                );
                if loc > limit {
                    push(
                        LintCode::FileTooLarge,
                        Severity::Warn,
                        format!(
                            "{head}: plan a task that splits it first, or add {parts} to the scope"
                        ),
                    );
                } else {
                    push(
                        LintCode::FileNearLimit,
                        Severity::Warn,
                        format!("{head} and leaves no room to split it: add {parts} to the scope"),
                    );
                }
            }
            if is_new(&p)
                && !guide.areas.is_empty()
                && guide.area_for(&p).is_none()
                && !guide.allows(&p, Rule::MisplacedFile)
            {
                let severity = match guide.mode {
                    Mode::Block => Severity::Error,
                    Mode::Warn => Severity::Warn,
                };
                push(
                    LintCode::MisplacedFile,
                    severity,
                    format!(
                        "task {} adds {p}, which is in no area of {STRUCTURE_FILE}: move it into one",
                        t.key
                    ),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use crate::plan::{PlanFile, parse_plan_file};
    use crate::planlint::{Lint, LintCode, LintContext, Severity, lint_plan};
    use crate::structure::Guide;

    fn guide(mode: &str, rest: &str) -> Guide {
        let text = format!(r#"{{"version":1,"mode":"{mode}","limits":{{"fileLines":800}}{rest}}}"#);
        Guide::parse(&text).unwrap()
    }

    const AREAS: &str = r#","areas":[{"path":"lib/**"}]"#;

    fn plan(scope: &[&str]) -> PlanFile {
        let v = serde_json::json!({"tasks": [{
            "key": "a", "title": "A", "acceptance": "w", "writeScope": scope,
            "dependsOnKeys": [], "workflowId": "default",
        }]});
        parse_plan_file(&v.to_string()).unwrap()
    }

    fn structure_lints(scope: &[&str], ctx: &LintContext<'_>) -> Vec<Lint> {
        let mut found = lint_plan(&plan(scope), ctx);
        found.retain(|l| {
            matches!(
                l.code,
                LintCode::FileNearLimit | LintCode::FileTooLarge | LintCode::MisplacedFile
            )
        });
        found
    }

    fn sized(guide: &Guide, scope: &[&str], loc: u32) -> Vec<Lint> {
        let locs = BTreeMap::from([("src/foo.rs".to_owned(), loc)]);
        let ctx = LintContext {
            structure: Some(guide),
            locs: Some(&locs),
            ..LintContext::default()
        };
        structure_lints(scope, &ctx)
    }

    /// `scope` against a repo whose only file is `lib/a.rs`.
    fn placed(guide: Option<&Guide>, scope: &[&str]) -> Vec<Lint> {
        let files = ["lib/a.rs".to_owned()];
        let ctx = LintContext {
            structure: guide,
            files: Some(&files),
            ..LintContext::default()
        };
        structure_lints(scope, &ctx)
    }

    fn found(lints: &[Lint]) -> Vec<(LintCode, Severity)> {
        lints.iter().map(|l| (l.code, l.severity)).collect()
    }

    #[test]
    fn a_full_file_warns_without_its_siblings() {
        let g = guide("block", "");
        let at = |loc| found(&sized(&g, &["src/foo.rs"], loc));
        assert_eq!(at(639), []);
        assert_eq!(at(640), [(LintCode::FileNearLimit, Severity::Warn)]);
        assert_eq!(at(800), [(LintCode::FileNearLimit, Severity::Warn)]);
        assert_eq!(at(801), [(LintCode::FileTooLarge, Severity::Warn)]);
        assert_eq!(found(&sized(&g, &["src/foo.rs", "src/foo/**"], 801)), []);
        let hit = sized(&g, &["./src/foo.rs", "src/foo.rs"], 801);
        assert_eq!(hit.len(), 1, "{hit:?}");
        assert_eq!(hit[0].keys, ["a"]);
        assert!(
            hit[0]
                .message
                .ends_with("plan a task that splits it first, or add src/foo/** to the scope"),
            "{}",
            hit[0].message
        );
        assert!(
            sized(&g, &["src/foo.rs"], 700)[0]
                .message
                .contains("src/foo/**")
        );
    }

    #[test]
    fn a_new_file_outside_every_area_is_misplaced() {
        let block = guide("block", AREAS);
        let hit = placed(Some(&block), &["src/new.rs"]);
        assert_eq!(found(&hit), [(LintCode::MisplacedFile, Severity::Error)]);
        assert!(hit[0].message.contains("src/new.rs"), "{}", hit[0].message);
        let warn = guide("warn", AREAS);
        assert_eq!(
            found(&placed(Some(&warn), &["src/new.rs"])),
            [(LintCode::MisplacedFile, Severity::Warn)]
        );
        // Tests, non-source files, areas, existing files, globs and other repos' files.
        for scope in [
            "src/new_test.rs",
            "notes.md",
            "lib/new.rs",
            "lib/a.rs",
            "src/**",
            "api:src/new.rs",
        ] {
            assert_eq!(found(&placed(Some(&block), &[scope])), [], "{scope}");
        }
        assert_eq!(found(&placed(None, &["src/new.rs"])), []);
        assert_eq!(
            found(&placed(Some(&guide("block", "")), &["src/new.rs"])),
            []
        );
    }

    #[test]
    fn unknown_repo_files_report_nothing_misplaced() {
        let g = guide("block", AREAS);
        for files in [None, Some(&[][..])] {
            let ctx = LintContext {
                structure: Some(&g),
                files,
                ..LintContext::default()
            };
            assert_eq!(found(&structure_lints(&["src/new.rs"], &ctx)), []);
        }
    }

    #[test]
    fn a_tracked_file_missing_from_the_map_is_not_new() {
        let g = guide("block", AREAS);
        let files = ["lib/a.rs".to_owned()];
        let tracked = BTreeSet::from(["src/big.rs".to_owned()]);
        let ctx = LintContext {
            structure: Some(&g),
            files: Some(&files),
            tracked: Some(&tracked),
            ..LintContext::default()
        };
        assert_eq!(found(&structure_lints(&["src/big.rs"], &ctx)), []);
    }

    #[test]
    fn allow_entries_apply() {
        let g = guide(
            "block",
            r#","areas":[{"path":"lib/**"}],"allow":[
                {"path":"src/foo.rs","rule":"FILE_TOO_LARGE","reason":"table"},
                {"path":"src/new.rs","rule":"MISPLACED_FILE","reason":"entry"}]"#,
        );
        assert_eq!(found(&sized(&g, &["src/foo.rs"], 700)), []);
        assert_eq!(found(&sized(&g, &["src/foo.rs"], 801)), []);
        assert_eq!(found(&placed(Some(&g), &["src/new.rs"])), []);
    }
}
