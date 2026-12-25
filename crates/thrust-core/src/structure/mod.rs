//! The structure guide (`.thrust/structure.json`): parsing, area lookup and sibling paths.

use serde::{Deserialize, Serialize};

use crate::glob::{Glob, expand_braces};
use crate::scope::{Scope, to_repo_path};

mod judge;

pub use judge::{Change, Finding, Level, Shape, coupled, judge, judged, survey};

/// The guide's repo-relative path.
pub const STRUCTURE_FILE: &str = ".thrust/structure.json";

/// Whether a finding only warns or fails the check.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Warn,
    Block,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Rule {
    FileTooLarge,
    HeaderTooLong,
    CommentTooLong,
    ForbiddenImport,
    MisplacedFile,
    ThinFile,
    ChangesTogether,
}

impl Rule {
    pub fn as_str(self) -> &'static str {
        match self {
            Rule::FileTooLarge => "FILE_TOO_LARGE",
            Rule::HeaderTooLong => "HEADER_TOO_LONG",
            Rule::CommentTooLong => "COMMENT_TOO_LONG",
            Rule::ForbiddenImport => "FORBIDDEN_IMPORT",
            Rule::MisplacedFile => "MISPLACED_FILE",
            Rule::ThinFile => "THIN_FILE",
            Rule::ChangesTogether => "CHANGES_TOGETHER",
        }
    }
}

/// A missing limit is not checked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Limits {
    pub file_lines: Option<u32>,
    pub header_lines: Option<u32>,
    pub comment_block: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Area {
    pub path: String,
    #[serde(default)]
    pub owns: Option<String>,
    #[serde(default)]
    pub may_not_import: Vec<String>,
}

/// An exception to one rule, with the reason a person gave.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Allow {
    pub path: String,
    pub rule: Rule,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Guide {
    pub version: u32,
    #[serde(default)]
    pub mode: Mode,
    #[serde(default)]
    pub limits: Limits,
    #[serde(default)]
    pub areas: Vec<Area>,
    #[serde(default)]
    pub placement: Vec<String>,
    #[serde(default)]
    pub allow: Vec<Allow>,
}

impl Guide {
    /// `text` as a guide; `Err` names what is wrong.
    pub fn parse(text: &str) -> Result<Guide, String> {
        let guide: Guide = serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(text))
            .map_err(|e| e.to_string())?;
        guide.check()?;
        Ok(guide)
    }

    fn check(&self) -> Result<(), String> {
        if self.version != 1 {
            return Err(format!("version {} is not supported", self.version));
        }
        let Limits {
            file_lines,
            header_lines,
            comment_block,
        } = self.limits;
        for (key, limit) in [
            ("fileLines", file_lines),
            ("headerLines", header_lines),
            ("commentBlock", comment_block),
        ] {
            if limit == Some(0) {
                return Err(format!("limits.{key} must be at least 1"));
            }
        }
        for (i, area) in self.areas.iter().enumerate() {
            check_glob(&area.path).map_err(|e| format!("areas[{i}].path: {e}"))?;
            for (j, glob) in area.may_not_import.iter().enumerate() {
                check_glob(glob).map_err(|e| format!("areas[{i}].mayNotImport[{j}]: {e}"))?;
            }
        }
        for (i, allow) in self.allow.iter().enumerate() {
            check_glob(&allow.path).map_err(|e| format!("allow[{i}].path: {e}"))?;
            if allow.reason.trim().is_empty() {
                return Err(format!("allow[{i}].reason is empty"));
            }
        }
        Ok(())
    }

    /// The area of `path`; the longest literal prefix wins, then file order.
    pub fn area_for(&self, path: &str) -> Option<&Area> {
        self.areas
            .iter()
            .filter(|a| matches(&a.path, path))
            .min_by_key(|a| std::cmp::Reverse(literal_prefix(&a.path)))
    }

    pub fn allows(&self, path: &str, rule: Rule) -> bool {
        self.allow
            .iter()
            .any(|a| a.rule == rule && matches(&a.path, path))
    }

    /// At 80% of `fileLines` or more.
    pub fn near_limit(&self, loc: u32) -> bool {
        self.limits
            .file_lines
            .is_some_and(|max| u64::from(loc) * 100 >= u64::from(max) * 80)
    }
}

/// A `repo:` prefix is refused: the guide belongs to one repo.
fn check_glob(raw: &str) -> Result<(), String> {
    let glob = Glob::parse(raw, false).map_err(|e| e.to_string())?;
    let expanded = expand_braces(raw).map_err(|e| e.to_string())?;
    if let Some(dir) = expanded.iter().find(|g| g.ends_with('/')) {
        return Err(format!("a trailing slash matches nothing: write `{dir}**`"));
    }
    match glob.repo() {
        Some(_) => Err("a `repo:` prefix is not allowed".to_owned()),
        None => Ok(()),
    }
}

/// The globs an area, `mayNotImport` or allow entry stands for: a last segment without a wildcard
/// also covers everything under it.
pub fn entry_globs(entry: &str) -> Vec<String> {
    let mut globs = Vec::new();
    for glob in expand_braces(entry).unwrap_or_else(|_| vec![entry.to_owned()]) {
        let last = glob.rsplit('/').next().unwrap_or_default();
        if !last.contains(['*', '?']) {
            globs.push(format!("{glob}/**"));
        }
        globs.push(glob);
    }
    globs
}

fn matches(entry: &str, path: &str) -> bool {
    match (Scope::parse(&entry_globs(entry), false), to_repo_path(path)) {
        (Ok(scope), Ok(path)) => scope.matches(&path),
        _ => false,
    }
}

/// Bytes before the first wildcard; a slash-less glob matches anywhere, so it has none.
fn literal_prefix(glob: &str) -> usize {
    if !glob.contains('/') {
        return 0;
    }
    let glob = glob.trim_start_matches("./");
    glob.find(['*', '?', '{']).unwrap_or(glob.len())
}

/// Where the parts of a split of `path` go: `foo/**` beside `foo.rs`, or the same directory
/// for a module root. `None` for a file without an extension.
pub fn sibling_glob(path: &str) -> Option<String> {
    let (dir, name) = match path.rsplit_once('/') {
        Some((dir, name)) => (Some(dir), name),
        None => (None, path),
    };
    let (stem, ext) = name.rsplit_once('.').filter(|(stem, _)| !stem.is_empty())?;
    let module_root = matches!(name, "mod.rs" | "lib.rs" | "main.rs" | "__init__.py")
        || (stem == "index" && matches!(ext, "ts" | "tsx" | "js" | "jsx"));
    Some(match (dir, module_root) {
        (Some(dir), true) => format!("{dir}/*.{ext}"),
        // The slash keeps the glob at the root: `*.rs` alone matches in any directory.
        (None, true) => format!("./*.{ext}"),
        (Some(dir), false) => format!("{dir}/{stem}/**"),
        (None, false) => format!("{stem}/**"),
    })
}

/// True when `scope` can create a new file where the parts of `path` would go.
pub fn covers_siblings(scope: &Scope, path: &str) -> bool {
    let Some(glob) = sibling_glob(path) else {
        return false;
    };
    let ext = path.rsplit_once('.').map_or("", |(_, ext)| ext);
    let dir = glob.rsplit_once('/').map_or("", |(dir, _)| dir);
    to_repo_path(format!("{dir}/new_part_0.{ext}").trim_start_matches('/'))
        .is_ok_and(|new| scope.matches(&new))
}

/// The guide `thrust setup` proposes.
pub fn starter() -> String {
    r#"{
  "version": 1,
  "mode": "warn",
  "limits": { "fileLines": 800, "headerLines": 10, "commentBlock": 5 }
}
"#
    .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC: &str = r#"{
  "version": 1,
  "mode": "block",
  "limits": { "fileLines": 800, "headerLines": 10, "commentBlock": 5 },
  "areas": [
    { "path": "crates/thrust-core/src/**", "owns": "pure logic, no I/O" },
    { "path": "crates/thrust/src/service/**", "owns": "board operations",
      "mayNotImport": ["crates/thrust/src/cli/**"] }
  ],
  "placement": ["New command: cli/<name>.rs, with its logic in service/<name>.rs"],
  "allow": [{ "path": "src/generated.rs", "rule": "FILE_TOO_LARGE", "reason": "generated table" }]
}"#;

    fn guide(text: &str) -> Guide {
        Guide::parse(text).unwrap_or_else(|e| panic!("{text}: {e}"))
    }

    fn covers(globs: &[&str], path: &str) -> bool {
        covers_siblings(&Scope::parse(globs, false).unwrap(), path)
    }

    #[test]
    fn parses_the_spec_example() {
        let g = guide(SPEC);
        assert_eq!((g.version, g.mode), (1, Mode::Block));
        assert_eq!(
            g.limits,
            Limits {
                file_lines: Some(800),
                header_lines: Some(10),
                comment_block: Some(5)
            }
        );
        assert_eq!(g.areas.len(), 2);
        assert_eq!(g.areas[0].owns.as_deref(), Some("pure logic, no I/O"));
        assert_eq!(g.areas[1].may_not_import, ["crates/thrust/src/cli/**"]);
        assert_eq!(g.placement.len(), 1);
        assert_eq!(g.allow[0].rule, Rule::FileTooLarge);
        assert!(g.allows("src/generated.rs", Rule::FileTooLarge));
        assert!(!g.allows("src/generated.rs", Rule::HeaderTooLong));
        assert!(!g.allows("src/Generated.rs", Rule::FileTooLarge));
    }

    #[test]
    fn errors_name_the_problem() {
        let cases = [
            (r#"{"version":1,"limit":{}}"#, "limit"),
            (r#"{"version":2}"#, "version 2"),
            (
                r#"{"version":1,"areas":[{"path":"a/{b"}]}"#,
                "areas[0].path",
            ),
            (
                r#"{"version":1,"areas":[{"path":"api:src/**"}]}"#,
                "areas[0].path",
            ),
            (
                r#"{"version":1,"areas":[{"path":"a/**","mayNotImport":["b/**","../c"]}]}"#,
                "areas[0].mayNotImport[1]",
            ),
            (
                r#"{"version":1,"allow":[{"path":"/a.rs","rule":"FILE_TOO_LARGE","reason":"x"}]}"#,
                "allow[0].path",
            ),
            (
                r#"{"version":1,"allow":[{"path":"a.rs","rule":"FILE_TOO_LARGE","reason":" "}]}"#,
                "allow[0].reason",
            ),
            (
                r#"{"version":1,"limits":{"fileLines":0}}"#,
                "limits.fileLines",
            ),
            (
                r#"{"version":1,"limits":{"headerLines":0}}"#,
                "limits.headerLines",
            ),
            (
                r#"{"version":1,"limits":{"commentBlock":0}}"#,
                "limits.commentBlock",
            ),
        ];
        for (text, want) in cases {
            let err = Guide::parse(text).unwrap_err();
            assert!(err.contains(want), "{text}: {err}");
        }
    }

    #[test]
    fn only_version_is_required() {
        let g = guide(r#"{"version":1}"#);
        assert_eq!((g.mode, g.limits.file_lines), (Mode::Warn, None));
        assert!(!g.near_limit(u32::MAX));
        assert!(Guide::parse("{}").is_err());
    }

    #[test]
    fn rule_names_match_their_json_form() {
        for rule in [
            Rule::FileTooLarge,
            Rule::HeaderTooLong,
            Rule::CommentTooLong,
            Rule::ForbiddenImport,
            Rule::MisplacedFile,
            Rule::ThinFile,
            Rule::ChangesTogether,
        ] {
            assert_eq!(
                serde_json::to_value(rule).unwrap(),
                serde_json::json!(rule.as_str())
            );
        }
    }

    #[test]
    fn the_longest_literal_prefix_wins() {
        let g = guide(r#"{"version":1,"areas":[{"path":"src/**"},{"path":"src/cli/**"}]}"#);
        assert_eq!(g.area_for("src/cli/a.rs").unwrap().path, "src/cli/**");
        assert_eq!(g.area_for("src/a.rs").unwrap().path, "src/**");
        assert!(g.area_for("tools/a.py").is_none());
        assert!(g.area_for("SRC/a.rs").is_none());
        // A slash-less glob matches anywhere, so it has no prefix; ties keep file order.
        let g = guide(
            r#"{"version":1,"areas":[{"path":"generated.rs"},{"path":"src/*"},{"path":"src/**"}]}"#,
        );
        assert_eq!(g.area_for("src/generated.rs").unwrap().path, "src/*");
    }

    #[test]
    fn near_limit_starts_at_80_percent() {
        let g = guide(r#"{"version":1,"limits":{"fileLines":800}}"#);
        assert!(!g.near_limit(639));
        assert!(g.near_limit(640));
    }

    #[test]
    fn sibling_paths() {
        let sib = |p| sibling_glob(p);
        assert_eq!(sib("src/foo.rs").as_deref(), Some("src/foo/**"));
        assert_eq!(sib("src/cli/mod.rs").as_deref(), Some("src/cli/*.rs"));
        assert_eq!(sib("src/lib.rs").as_deref(), Some("src/*.rs"));
        assert_eq!(sib("web/index.tsx").as_deref(), Some("web/*.tsx"));
        assert_eq!(sib("pkg/__init__.py").as_deref(), Some("pkg/*.py"));
        // `*.rs` alone would mean any directory.
        assert_eq!(sib("main.rs").as_deref(), Some("./*.rs"));
        assert_eq!(sib("Makefile"), None);
        assert_eq!(sib("src/.env"), None);
    }

    #[test]
    fn a_scope_covers_siblings_only_when_it_can_create_them() {
        assert!(!covers(&["src/foo.rs"], "src/foo.rs"));
        assert!(covers(&["src/foo.rs", "src/foo/**"], "src/foo.rs"));
        assert!(covers(&["src/**"], "src/cli/mod.rs"));
        assert!(covers(&["./*.rs"], "lib.rs"));
        assert!(!covers(&["src/**"], "Makefile"));
    }

    #[test]
    fn the_starter_parses() {
        let g = guide(&starter());
        assert_eq!(g.mode, Mode::Warn);
        assert_eq!(
            g.limits,
            Limits {
                file_lines: Some(800),
                header_lines: Some(10),
                comment_block: Some(5)
            }
        );
        assert!(g.areas.is_empty());
    }

    #[test]
    fn a_name_without_a_wildcard_covers_what_is_under_it() {
        let cases = [
            ("src/db", "src/db", true),
            ("src/db", "src/db/a.rs", true),
            ("src/db", "src/db/x/a.rs", true),
            ("src/db", "src/dbx/a.rs", false),
            ("src/{db,api}", "src/api/a.rs", true),
            ("src", "src/a.rs", true),
            ("src", "web/src", true),
            ("src", "web/src/a.rs", false),
            ("src", "srcx/a.rs", false),
            ("src/*", "src/db/a.rs", false),
        ];
        for (entry, path, want) in cases {
            let g = guide(&format!(
                r#"{{"version":1,"areas":[{{"path":"{entry}"}},
                {{"path":"**/*.zz","mayNotImport":["{entry}"]}}],
                "allow":[{{"path":"{entry}","rule":"THIN_FILE","reason":"r"}}]}}"#
            ));
            assert_eq!(g.area_for(path).is_some(), want, "{entry} {path}");
            assert_eq!(g.allows(path, Rule::ThinFile), want, "allow {entry} {path}");
            let banned = &g.areas[1].may_not_import[0];
            assert_eq!(matches(banned, path), want, "import {entry} {path}");
        }
    }

    #[test]
    fn a_trailing_slash_is_an_error_that_says_what_to_write() {
        let cases = [
            (r#""areas":[{"path":"{src/db/,lib}"}]"#, "areas[0].path"),
            (r#""areas":[{"path":"src/db/"}]"#, "areas[0].path"),
            (
                r#""areas":[{"path":"a/**","mayNotImport":["src/db/"]}]"#,
                "areas[0].mayNotImport[0]",
            ),
            (
                r#""allow":[{"path":"src/db/","rule":"THIN_FILE","reason":"r"}]"#,
                "allow[0].path",
            ),
        ];
        for (rest, key) in cases {
            let e = Guide::parse(&format!(r#"{{"version":1,{rest}}}"#)).unwrap_err();
            assert!(e.contains(key) && e.contains("`src/db/**`"), "{e}");
        }
    }

    #[test]
    fn a_byte_order_mark_is_ignored() {
        guide("\u{feff}{\"version\":1}");
        assert!(Guide::parse("\u{feff}\u{feff}{\"version\":1}").is_err());
    }
}
