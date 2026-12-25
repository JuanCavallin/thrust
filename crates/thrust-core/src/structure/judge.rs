//! Judges files against the guide: changes against their base, or every file for a report.

use std::collections::BTreeSet;

use serde::Serialize;

use super::{Guide, Mode, Rule, STRUCTURE_FILE, matches, sibling_glob};
use crate::archmap::{CommentRun, Comments, FileFacts, Lang};
use crate::coupling::Coupling;
use crate::learned::MIN_COCHANGE_DEGREE;

/// A new file under this many non-blank lines with one importer is thin.
const THIN_LINES: u32 = 30;

/// What one version of a file looks like.
pub struct Shape {
    pub facts: FileFacts,
    pub comments: Comments,
}

/// A changed file; `base` is at the old path if renamed, and `None` for a new file.
pub struct Change<'a> {
    pub head: &'a Shape,
    pub base: Option<&'a Shape>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Fail,
    Warn,
}

/// `actual` and `base` are lines for size rules, and violation counts for comment blocks and
/// imports. `THIN_FILE` has lines, `CHANGES_TOGETHER` the coupling degree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    pub rule: Rule,
    pub level: Level,
    pub path: String,
    pub line: Option<u32>,
    pub actual: u32,
    pub limit: Option<u32>,
    pub base: Option<u32>,
    pub message: String,
}

/// What the changes add or worsen. Importers are counted among the changed files only,
/// because an unchanged file cannot import a new one.
pub fn judge(guide: &Guide, changes: &[Change<'_>]) -> Vec<Finding> {
    let mut out = Vec::new();
    for change in changes.iter().filter(|c| has_rules(c.head)) {
        // A file entering the judged set has no base.
        let base = change.base.filter(|b| has_rules(b));
        file(guide, change.head, base, &mut out);
        if base.is_none() {
            thin(guide, change.head, changes, &mut out);
        }
    }
    out
}

/// Every current violation of `files`, and the pairs of them that change together.
pub fn survey(guide: &Guide, files: &[Shape], coupling: &[Coupling]) -> Vec<Finding> {
    let mut out = Vec::new();
    for shape in files.iter().filter(|s| has_rules(s)) {
        file(guide, shape, None, &mut out);
    }
    for pair in coupled(guide, files.iter().map(|s| &s.facts), coupling) {
        let Coupling { a, b, degree, .. } = pair;
        out.push(Finding {
            rule: Rule::ChangesTogether,
            level: Level::Warn,
            path: a.clone(),
            line: None,
            actual: *degree,
            limit: None,
            base: None,
            message: format!(
                "{a} and {b} change together (degree {degree}): check the boundary between them"
            ),
        });
    }
    out
}

/// The pairs of source files among `files` that change together often enough to report.
pub fn coupled<'a, 'f>(
    guide: &Guide,
    files: impl IntoIterator<Item = &'f FileFacts>,
    coupling: &'a [Coupling],
) -> Vec<&'a Coupling> {
    let known: BTreeSet<&str> = files
        .into_iter()
        .filter(|f| judged(f.is_test, f.lang))
        .map(|f| f.path.as_str())
        .collect();
    let reported = |path: &str| known.contains(path) && !guide.allows(path, Rule::ChangesTogether);
    coupling
        .iter()
        .filter(|p| p.degree >= MIN_COCHANGE_DEGREE && reported(&p.a) && reported(&p.b))
        .collect()
}

/// Tests are exempt, and only source files have rules.
pub fn judged(is_test: bool, lang: Lang) -> bool {
    !is_test && lang != Lang::Other
}

fn has_rules(shape: &Shape) -> bool {
    judged(shape.facts.is_test, shape.facts.lang)
}

/// The rules that compare a file with its base.
fn file(guide: &Guide, head: &Shape, base: Option<&Shape>, out: &mut Vec<Finding>) {
    let path = head.facts.path.as_str();
    let level = match guide.mode {
        Mode::Block => Level::Fail,
        Mode::Warn => Level::Warn,
    };
    let mut add = |rule, line, actual, limit, base, message| {
        if !guide.allows(path, rule) {
            out.push(Finding {
                rule,
                level,
                path: path.to_owned(),
                line,
                actual,
                limit,
                base,
                message,
            });
        }
    };
    let was = |n: Option<u32>| n.map_or(String::new(), |n| format!(" (base {n})"));

    if let Some(limit) = guide.limits.file_lines {
        let loc = head.facts.loc;
        let old = base.map(|b| b.facts.loc);
        if loc > limit && old.is_none_or(|old| loc > old) {
            let into = sibling_glob(path).map_or(String::new(), |g| format!(" into {g}"));
            let message = format!(
                "{path} has {loc} lines, limit {limit}{}: split it by responsibility{into}",
                was(old)
            );
            add(Rule::FileTooLarge, None, loc, Some(limit), old, message);
        }
    }

    if let Some(limit) = guide.limits.header_lines
        && let Some(CommentRun { line, len }) = head.comments.header
    {
        let old = base.map(|b| b.comments.header.map_or(0, |h| h.len));
        if len > limit && old.is_none_or(|old| len > old) {
            let message = format!(
                "{path} has a header of {len} comment lines, limit {limit}{}: \
                 shorten it and link to the spec",
                was(old)
            );
            add(
                Rule::HeaderTooLong,
                Some(line),
                len,
                Some(limit),
                old,
                message,
            );
        }
    }

    if let Some(limit) = guide.limits.comment_block {
        let long = |s: &Shape| -> Vec<u32> {
            let over = s.comments.blocks.iter().filter(|r| r.len > limit);
            over.map(|r| r.line).collect()
        };
        let lines = long(head);
        let count = lines.len() as u32;
        let old = base.map(|b| long(b).len() as u32);
        if count > old.unwrap_or(0) {
            let at: Vec<String> = lines.iter().map(u32::to_string).collect();
            let message = format!(
                "{path} has {count} comment blocks over {limit} lines{}, at lines {}: shorten them",
                was(old),
                at.join(", ")
            );
            let first = lines.first().copied();
            add(
                Rule::CommentTooLong,
                first,
                count,
                Some(limit),
                old,
                message,
            );
        }
    }

    let banned = forbidden(guide, head);
    let count = banned.len() as u32;
    let old = base.map(|b| forbidden(guide, b).len() as u32);
    if count > old.unwrap_or(0)
        && let Some(area) = guide.area_for(path)
    {
        let message = format!(
            "{path} imports {}, which its area {} may not import{}",
            banned.join(", "),
            area.path,
            was(old)
        );
        add(Rule::ForbiddenImport, None, count, None, old, message);
    }

    // New, or renamed out of an area.
    if !guide.areas.is_empty()
        && guide.area_for(path).is_none()
        && base.is_none_or(|b| guide.area_for(&b.facts.path).is_some())
    {
        let message = format!("{path} is in no area of {STRUCTURE_FILE}: move it into one");
        add(Rule::MisplacedFile, None, 1, None, None, message);
    }
}

/// The imports of `shape` that the area of its own path may not have.
fn forbidden<'a>(guide: &Guide, shape: &'a Shape) -> Vec<&'a str> {
    let Some(area) = guide.area_for(&shape.facts.path) else {
        return Vec::new();
    };
    let imports = shape.facts.imports.iter().map(String::as_str);
    imports
        .filter(|i| area.may_not_import.iter().any(|glob| matches(glob, i)))
        .collect()
}

/// Warns about a new small file with one importer. Module roots and binaries are exempt.
fn thin(guide: &Guide, head: &Shape, changes: &[Change<'_>], out: &mut Vec<Finding>) {
    let FileFacts { path, loc, .. } = &head.facts;
    // A module root is where `sibling_glob` stays in the same directory.
    let root = sibling_glob(path).is_some_and(|g| !g.ends_with("/**"));
    let binary = path.starts_with("src/bin/") || path.contains("/src/bin/");
    if *loc >= THIN_LINES || root || binary || guide.allows(path, Rule::ThinFile) {
        return;
    }
    let mut importers = changes
        .iter()
        .filter(|c| c.head.facts.imports.contains(path));
    let (Some(user), None) = (importers.next(), importers.next()) else {
        return;
    };
    out.push(Finding {
        rule: Rule::ThinFile,
        level: Level::Warn,
        path: path.clone(),
        line: None,
        actual: *loc,
        limit: Some(THIN_LINES),
        base: None,
        message: format!(
            "{path} has {loc} lines and only {} imports it: consider keeping it there",
            user.head.facts.path
        ),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archmap::lang_of;

    fn guide(mode: &str, rest: &str) -> Guide {
        let text = format!(
            r#"{{"version":1,"mode":"{mode}",
            "limits":{{"fileLines":800,"headerLines":10,"commentBlock":5}}{rest}}}"#
        );
        Guide::parse(&text).unwrap()
    }

    fn block() -> Guide {
        guide("block", "")
    }

    const AREAS: &str = r#","areas":[
        {"path":"src/service/**","mayNotImport":["src/cli/**"]},
        {"path":"src/cli/**"}]"#;

    fn shape(path: &str, loc: u32) -> Shape {
        Shape {
            facts: FileFacts {
                path: path.to_owned(),
                lang: lang_of(path),
                imports: Vec::new(),
                exports: Vec::new(),
                is_test: false,
                loc,
                complexity: 0,
            },
            comments: Comments::default(),
        }
    }

    fn header(len: u32) -> Shape {
        let mut s = shape("src/a.rs", 100);
        s.comments.header = Some(CommentRun { line: 1, len });
        s
    }

    fn blocks(lens: &[u32]) -> Shape {
        let mut s = shape("src/a.rs", 100);
        s.comments.blocks = lens
            .iter()
            .zip(1..)
            .map(|(&len, i)| CommentRun { line: i * 20, len })
            .collect();
        s
    }

    fn importing(path: &str, imports: &[&str]) -> Shape {
        let mut s = shape(path, 100);
        s.facts.imports = imports.iter().map(|&p| p.to_owned()).collect();
        s
    }

    fn one(guide: &Guide, head: &Shape, base: Option<&Shape>) -> Vec<Finding> {
        judge(guide, &[Change { head, base }])
    }

    fn rules(found: &[Finding]) -> Vec<Rule> {
        found.iter().map(|f| f.rule).collect()
    }

    fn large(head: u32, base: Option<u32>) -> Vec<Finding> {
        let base = base.map(|n| shape("src/a.rs", n));
        one(&block(), &shape("src/a.rs", head), base.as_ref())
    }

    #[test]
    fn large_files_compare_lines() {
        assert!(large(800, None).is_empty());
        assert_eq!(large(801, None).len(), 1);
        assert!(large(900, Some(900)).is_empty());
        assert!(large(850, Some(900)).is_empty());
        assert_eq!(large(901, Some(900)).len(), 1);
        let found = large(912, Some(850));
        assert_eq!(rules(&found), [Rule::FileTooLarge]);
        assert_eq!(found[0].level, Level::Fail);
        assert_eq!(
            (found[0].actual, found[0].limit, found[0].base),
            (912, Some(800), Some(850))
        );
        assert_eq!(
            found[0].message,
            "src/a.rs has 912 lines, limit 800 (base 850): split it by responsibility into src/a/**"
        );
    }

    #[test]
    fn long_headers_compare_lines() {
        let found = |head, base: Option<u32>| {
            let base = base.map(header);
            one(&block(), &header(head), base.as_ref())
        };
        assert!(found(10, None).is_empty());
        assert_eq!(rules(&found(11, None)), [Rule::HeaderTooLong]);
        assert!(found(15, Some(15)).is_empty());
        assert!(found(12, Some(15)).is_empty());
        assert_eq!(found(16, Some(15)).len(), 1);
        assert_eq!(found(11, None)[0].line, Some(1));
    }

    #[test]
    fn comment_blocks_compare_counts() {
        let found = |head: &[u32], base: &[u32]| one(&block(), &blocks(head), Some(&blocks(base)));
        assert!(found(&[5], &[]).is_empty());
        assert_eq!(rules(&found(&[6], &[])), [Rule::CommentTooLong]);
        assert!(found(&[6, 9], &[7, 8]).is_empty());
        let three = found(&[6, 5, 6, 6], &[6, 6]);
        assert_eq!(
            (three[0].actual, three[0].base, three[0].line),
            (3, Some(2), Some(20))
        );
        assert!(three[0].message.contains("lines 20, 60, 80"));
    }

    #[test]
    fn forbidden_imports_compare_counts() {
        let g = guide("block", AREAS);
        let path = "src/service/x.rs";
        let old = importing(path, &["src/cli/a.rs"]);
        let found = one(&g, &old, Some(&importing(path, &[])));
        assert_eq!(rules(&found), [Rule::ForbiddenImport]);
        assert!(found[0].message.contains("src/cli/a.rs"));
        assert!(one(&g, &old, Some(&old)).is_empty());
        assert_eq!(one(&g, &old, None).len(), 1);
        // A move into the restricted area adds the violation.
        let outside = importing("src/cli/x.rs", &["src/cli/a.rs"]);
        assert_eq!(one(&g, &old, Some(&outside)).len(), 1);
    }

    #[test]
    fn a_new_file_outside_every_area_is_misplaced() {
        let g = guide("block", AREAS);
        let new = shape("src/x.rs", 100);
        assert_eq!(rules(&one(&g, &new, None)), [Rule::MisplacedFile]);
        assert!(one(&block(), &new, None).is_empty());
        assert!(one(&g, &new, Some(&new)).is_empty());
        let inside = shape("src/cli/x.rs", 100);
        assert_eq!(one(&g, &new, Some(&inside)).len(), 1);
        assert!(one(&g, &shape("docs/a.md", 100), None).is_empty());
    }

    #[test]
    fn tests_are_exempt() {
        let mut s = shape("src/x.rs", 900);
        s.facts.is_test = true;
        assert!(one(&guide("block", AREAS), &s, None).is_empty());
        assert!(survey(&guide("block", AREAS), &[s], &[]).is_empty());
    }

    #[test]
    fn an_allowed_rule_is_skipped() {
        let g = guide(
            "block",
            r#","allow":[{"path":"src/a.rs","rule":"FILE_TOO_LARGE","reason":"table"}]"#,
        );
        let mut s = header(11);
        s.facts.loc = 900;
        assert_eq!(rules(&one(&g, &s, None)), [Rule::HeaderTooLong]);
    }

    #[test]
    fn thin_files_only_warn() {
        let thin = |path: &str, loc, importers: usize| {
            let new = shape(path, loc);
            let users: Vec<Shape> = (0..importers)
                .map(|i| importing(&format!("src/u{i}.rs"), &[path]))
                .collect();
            let mut changes = vec![Change {
                head: &new,
                base: None,
            }];
            changes.extend(users.iter().map(|u| Change {
                head: u,
                base: Some(u),
            }));
            judge(&block(), &changes)
        };
        let found = thin("src/a.rs", 29, 1);
        assert_eq!(rules(&found), [Rule::ThinFile]);
        assert_eq!(found[0].level, Level::Warn);
        assert!(found[0].message.contains("src/u0.rs"));
        assert!(thin("src/a.rs", 30, 1).is_empty());
        assert!(thin("src/a.rs", 29, 0).is_empty());
        assert!(thin("src/a.rs", 29, 2).is_empty());
        for root in ["src/a/mod.rs", "src/lib.rs", "src/main.rs", "src/bin/x.rs"] {
            assert!(thin(root, 29, 1).is_empty(), "{root}");
        }
    }

    #[test]
    fn warn_mode_never_fails() {
        let g = guide("warn", AREAS);
        let mut s = importing("src/service/x.rs", &["src/cli/a.rs"]);
        s.facts.loc = 900;
        s.comments = header(11).comments;
        s.comments.blocks = blocks(&[6]).comments.blocks;
        let mut found = one(&g, &s, None);
        found.extend(one(&g, &shape("src/x.rs", 100), None));
        assert_eq!(found.len(), 5);
        assert!(found.iter().all(|f| f.level == Level::Warn));
    }

    #[test]
    fn survey_lists_old_violations_and_coupled_pairs() {
        let mut test = shape("tests/t.rs", 100);
        test.facts.is_test = true;
        let files = [
            shape("src/a.rs", 900),
            shape("src/b.rs", 10),
            shape("src/c.rs", 100),
            test,
        ];
        let pair = |a: &str, b: &str, degree| Coupling {
            a: a.to_owned(),
            b: b.to_owned(),
            shared: 5,
            degree,
        };
        let coupling = [
            pair("src/a.rs", "src/b.rs", MIN_COCHANGE_DEGREE),
            pair("src/a.rs", "src/c.rs", MIN_COCHANGE_DEGREE - 1),
            pair("src/a.rs", "tests/t.rs", 90),
            pair("src/a.rs", "src/gone.rs", 90),
        ];
        let found = survey(&block(), &files, &coupling);
        assert_eq!(rules(&found), [Rule::FileTooLarge, Rule::ChangesTogether]);
        assert_eq!((found[0].level, found[1].level), (Level::Fail, Level::Warn));
        assert!(found[1].message.contains("src/b.rs"));
    }

    #[test]
    fn findings_serialize_in_camel_case() {
        let json = serde_json::to_value(&large(801, None)[0]).unwrap();
        assert_eq!(json["rule"], "FILE_TOO_LARGE");
        assert_eq!(json["level"], "fail");
        assert_eq!(json["actual"], 801);
    }

    #[test]
    fn a_file_that_stops_being_a_test_has_no_base() {
        let mut old = shape("tests/a.rs", 900);
        old.facts.is_test = true;
        let new = shape("src/a.rs", 900);
        let found = one(&block(), &new, Some(&old));
        assert_eq!(rules(&found), [Rule::FileTooLarge]);
        assert_eq!(found[0].base, None);
    }
}
