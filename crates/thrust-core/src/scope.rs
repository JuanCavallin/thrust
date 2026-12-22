//! Repo paths and write scopes.
//!
//! A [`RepoPath`] is a repo-relative POSIX path, optionally qualified with its workspace
//! repo (`api:src/index.ts`). A repo name is 2-39 characters of `[a-z0-9-]` starting with
//! a letter or digit, so a one-letter prefix stays a Windows drive (`C:/x`), which is
//! never repo-relative. Windows paths are normalised (`\` to `/`) by the boundary that
//! receives them, so a backslash here is that boundary's bug and is rejected.
//!
//! A [`Scope`] is a task's write scope: a list of globs (see [`crate::glob`]). With
//! `fold_case` (the repo's filesystem is case-insensitive) globs and paths compare
//! lowercased, so `SRC/a.ts` is judged like `src/a.ts` (spec §9.1).

use std::borrow::Cow;
use std::fmt;

use crate::glob::Glob;

/// Why a path or glob was refused. One variant per rejected input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ScopeError {
    #[error("path is empty")]
    Empty,
    #[error("path contains a NUL byte")]
    Nul,
    #[error("path must use forward slashes")]
    Backslash,
    #[error("path must be repo-relative, not absolute")]
    Absolute,
    #[error("path must be repo-relative, not on a drive")]
    Drive,
    #[error("path must not contain a `..` segment")]
    DotDot,
    #[error("repo prefix must be a lowercase repo name, and only one")]
    BadRepoPrefix,
    #[error("glob expands to more than 256 alternatives")]
    TooManyAlternatives,
    #[error("glob has an unclosed `{{`")]
    UnbalancedBrace,
    #[error("glob is longer than 4096 bytes")]
    TooLong,
    #[error("glob nests braces deeper than 32 levels")]
    TooDeep,
}

/// A validated, normalised repo path: no empty or `.` segments, no `..`, optionally
/// `repo:`-qualified.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RepoPath(String);

impl RepoPath {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The repo qualifier, if any.
    pub fn repo(&self) -> Option<&str> {
        split_repo(&self.0).0
    }

    /// The path after the repo qualifier.
    pub fn path(&self) -> &str {
        split_repo(&self.0).1
    }
}

impl fmt::Display for RepoPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for RepoPath {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// Validate and normalise a repo path: strips `./` segments and collapses `//`.
pub fn to_repo_path(raw: &str) -> Result<RepoPath, ScopeError> {
    if raw.is_empty() {
        return Err(ScopeError::Empty);
    }
    if raw.contains('\0') {
        return Err(ScopeError::Nul);
    }
    if raw.contains('\\') {
        return Err(ScopeError::Backslash);
    }
    let (repo, rest) = split_repo(raw);
    let rel = normalize_rel(rest)?;
    Ok(RepoPath(match repo {
        Some(r) => format!("{r}:{rel}"),
        None => rel,
    }))
}

fn is_repo_name(s: &str) -> bool {
    let b = s.as_bytes();
    (2..=39).contains(&b.len())
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter()
            .all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

/// Split `repo:path`. Only a prefix that is a valid repo name counts, so `C:/x`, `API:x`
/// and `src/x.ts` come back unqualified with the input as the path.
pub(crate) fn split_repo(raw: &str) -> (Option<&str>, &str) {
    match raw.find(':') {
        Some(i) if i > 0 && is_repo_name(&raw[..i]) => (Some(&raw[..i]), &raw[i + 1..]),
        _ => (None, raw),
    }
}

/// Check and normalise the part after the repo prefix (for paths and glob alternatives).
pub(crate) fn normalize_rel(rest: &str) -> Result<String, ScopeError> {
    if rest.starts_with('/') {
        return Err(ScopeError::Absolute);
    }
    let b = rest.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return Err(ScopeError::Drive);
    }
    let mut segs: Vec<&str> = Vec::new();
    for seg in rest.split('/') {
        match seg {
            "" | "." => {}
            ".." => return Err(ScopeError::DotDot),
            _ => segs.push(seg),
        }
    }
    match segs.first() {
        None => Err(ScopeError::Empty),
        // A second prefix (`api:web:x`) or a non-repo one (`API:x`).
        Some(first) if first.contains(':') => Err(ScopeError::BadRepoPrefix),
        Some(_) => Ok(segs.join("/")),
    }
}

/// A task's write scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    globs: Vec<Glob>,
    fold_case: bool,
}

impl Scope {
    /// Parse every glob; the first bad one fails the whole scope.
    pub fn parse<S: AsRef<str>>(globs: &[S], fold_case: bool) -> Result<Scope, ScopeError> {
        let globs = globs
            .iter()
            .map(|g| Glob::parse(g.as_ref(), fold_case))
            .collect::<Result<_, _>>()?;
        Ok(Scope { globs, fold_case })
    }

    pub fn globs(&self) -> &[Glob] {
        &self.globs
    }

    pub fn fold_case(&self) -> bool {
        self.fold_case
    }

    pub fn is_empty(&self) -> bool {
        self.globs.is_empty()
    }

    /// True when some glob of the scope matches `path`.
    pub fn matches(&self, path: &RepoPath) -> bool {
        let (repo, path) = split_repo(path.as_str());
        let rel = if self.fold_case {
            Cow::Owned(path.to_lowercase())
        } else {
            Cow::Borrowed(path)
        };
        let segs: Vec<&str> = rel.split('/').collect();
        self.globs.iter().any(|g| g.matches_parts(repo, &segs))
    }
}

/// True when some path could be written under both scopes. Conservative and symmetric:
/// a false overlap only costs parallelism, a false "disjoint" would let two agents edit
/// one file. If either scope folds case, both are compared folded.
pub fn overlaps(a: &Scope, b: &Scope) -> bool {
    let fold = a.fold_case || b.fold_case;
    fn prepare(s: &Scope, fold: bool) -> Cow<'_, [Glob]> {
        if fold && !s.fold_case {
            Cow::Owned(s.globs.iter().map(Glob::folded).collect())
        } else {
            Cow::Borrowed(&s.globs)
        }
    }
    let (ga, gb) = (prepare(a, fold), prepare(b, fold));
    ga.iter().any(|x| gb.iter().any(|y| x.overlaps(y)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::glob::{MAX_BRACE_DEPTH, MAX_GLOB_LEN, expand_braces};

    fn scope(globs: &[&str], fold: bool) -> Scope {
        Scope::parse(globs, fold).unwrap_or_else(|e| panic!("{globs:?}: {e}"))
    }

    fn path(raw: &str) -> RepoPath {
        to_repo_path(raw).unwrap_or_else(|e| panic!("{raw}: {e}"))
    }

    fn glob_match(p: &str, g: &str) -> bool {
        scope(&[g], false).matches(&path(p))
    }

    fn glob_overlap(a: &str, b: &str) -> bool {
        overlaps(&scope(&[a], false), &scope(&[b], false))
    }

    #[test]
    fn glob_matches_table() {
        // (path, glob, expected). From verify.check.ts, qualified.test.ts and glob.ts docs.
        let cases: &[(&str, &str, bool)] = &[
            ("a/b/c.snap", "**/*.snap", true),
            ("c.snap", "**/*.snap", true),
            ("a/b/c.ts", "a/*.ts", false),
            ("a/b.ts", "a/*.ts", true),
            ("a/b/c.ts", "a/**", true),
            ("a", "a/**", false),
            ("deep/pnpm-lock.yaml", "*.yaml", true),
            (".eslintrc.json", "{.eslintrc*,eslint.config.*}", true),
            ("eslint.config.js", "{.eslintrc*,eslint.config.*}", true),
            ("src/eslint.config.js", "{.eslintrc*,eslint.config.*}", true),
            ("src/a.ts", "src/?.ts", true),
            ("src/ab.ts", "src/?.ts", false),
            ("src/a/b.ts", "src/*", false),
            ("src/a/b.ts", "src/**/b.ts", true),
            ("src/b.ts", "src/**/b.ts", true),
            ("src/a/c/b.ts", "src/**/b.ts", true),
            ("x/src/b.ts", "src/**/b.ts", false),
            ("anything/at/all", "**", true),
            ("apps/api/x.ts", "apps/{web,api}/**", true),
            ("apps/docs/x.ts", "apps/{web,api}/**", false),
            ("src/a.ts", "./src/a.ts", true),
            ("src/a.ts", "src//a.ts", true),
            // Slash-less is decided on the raw glob, as in TS: these stay anchored.
            ("deep/foo.ts", "./foo.ts", false),
            ("foo.ts", "./foo.ts", true),
            ("x/a", "{a,b/c}", false),
            ("a", "{a,b/c}", true),
            ("b/c", "{a,b/c}", true),
            ("deep/foo", "foo/", false),
            ("foo/x", "foo/", false),
            // Repo qualifiers.
            ("api:src/a.ts", "api:src/**", true),
            ("app:src/a.ts", "api:src/**", false),
            ("src/a.ts", "api:src/**", false),
            ("api:deep/x/package.json", "api:package.json", true),
            ("app:package.json", "api:package.json", false),
            ("api:src/a.ts", "src/**", true),
            ("src/a.ts", "src/**", true),
            ("app:package.json", "package.json", true),
            ("app:.github/workflows/ci.yml", ".github/workflows/**", true),
            // Case-sensitive without fold_case.
            ("SRC/a.ts", "src/**", false),
        ];
        for &(p, g, want) in cases {
            assert_eq!(glob_match(p, g), want, "matches({p:?}, {g:?})");
        }
    }

    #[test]
    fn overlap_table() {
        // (a, b, expected). From board.check.ts and qualified.test.ts.
        let cases: &[(&str, &str, bool)] = &[
            ("src/**", "src/a/x.ts", true),
            ("src/a/x.ts", "src/**", true),
            ("src/a/**", "src/b/**", false),
            ("src/*.ts", "src/a.ts", true),
            ("src/*.ts", "src/a/b.ts", false),
            ("src/*.ts", "src/*.css", false),
            ("src/a*.ts", "src/*b.ts", true),
            ("**/*.test.ts", "apps/api/x.test.ts", true),
            ("apps/{web,api}/**", "apps/api/src/x.ts", true),
            ("apps/{web,api}/**", "apps/docs/x.md", false),
            ("index.ts", "src/a/index.ts", true),
            ("README.md", "src/**", true),
            ("src/a/x.ts", "src/a/y.ts", false),
            ("./foo.ts", "deep/foo.ts", false),
            ("{a,b/c}", "x/a", false),
            // Repo qualifiers.
            ("src/**", "api:src/**", true),
            ("api:src/**", "src/**", true),
            ("package.json", "app:package.json", true),
            ("docs/**", "api:src/**", false),
            ("api:src/**", "app:src/**", false),
            ("api:**", "app:**", false),
            ("api:src/**", "api:src/a.ts", true),
            ("api:src/*.ts", "api:src/{a,b}.ts", true),
            ("api:src/**", "api:docs/**", false),
            ("api:*.ts", "api:src/x.ts", true),
        ];
        for &(a, b, want) in cases {
            assert_eq!(glob_overlap(a, b), want, "overlaps({a:?}, {b:?})");
            assert_eq!(glob_overlap(b, a), want, "overlaps({b:?}, {a:?})");
        }
        let multi_a = scope(&["a/**", "b/x"], false);
        let multi_b = scope(&["c/**", "b/*"], false);
        assert!(overlaps(&multi_a, &multi_b));
        assert!(!overlaps(
            &scope(&["a/**"], false),
            &scope(&["c/**"], false)
        ));
        assert!(!overlaps(
            &scope(&["api:src/**", "api:docs/**"], false),
            &scope(&["app:src/**"], false)
        ));
        assert!(!overlaps(&scope(&[], false), &scope(&["**"], false)));
    }

    #[test]
    fn basename_glob_same_in_match_and_overlap() {
        let a = scope(&["foo.ts"], false);
        let b = scope(&["src/a/foo.ts"], false);
        assert!(overlaps(&a, &b));
        assert!(a.matches(&path("src/a/foo.ts")));
        assert!(a.matches(&path("foo.ts")));
        assert!(!a.matches(&path("src/a/bar.ts")));
    }

    #[test]
    fn casefold_scope_on_case_insensitive_fs() {
        assert!(scope(&["src/**"], true).matches(&path("SRC/a.ts")));
        assert!(overlaps(
            &scope(&["SRC/**"], true),
            &scope(&["src/x.ts"], true)
        ));
        assert!(!scope(&["src/**"], false).matches(&path("SRC/a.ts")));
        assert!(!overlaps(
            &scope(&["SRC/**"], false),
            &scope(&["src/x.ts"], false)
        ));
        // A folded scope stays conservative against an unfolded one.
        assert!(overlaps(
            &scope(&["SRC/**"], true),
            &scope(&["src/x.ts"], false)
        ));
        // The repo qualifier still decides.
        assert!(!scope(&["api:src/**"], true).matches(&path("app:SRC/a.ts")));
        assert!(scope(&["api:src/**"], true).matches(&path("api:SRC/a.ts")));
    }

    #[test]
    fn rejects_bad_paths() {
        let cases: &[(&str, ScopeError)] = &[
            ("", ScopeError::Empty),
            ("./", ScopeError::Empty),
            ("api:", ScopeError::Empty),
            ("src/a\0.ts", ScopeError::Nul),
            ("src\\a.ts", ScopeError::Backslash),
            ("/etc/passwd", ScopeError::Absolute),
            ("api:/etc/passwd", ScopeError::Absolute),
            ("C:/x", ScopeError::Drive),
            ("c:x", ScopeError::Drive),
            ("src/../x", ScopeError::DotDot),
            ("..", ScopeError::DotDot),
            ("api:web:src/a.ts", ScopeError::BadRepoPrefix),
            ("API:src/a.ts", ScopeError::BadRepoPrefix),
        ];
        for &(raw, want) in cases {
            assert_eq!(to_repo_path(raw), Err(want), "to_repo_path({raw:?})");
        }
        // Each of the 7 path variants has its own message.
        let mut msgs: Vec<String> = cases.iter().map(|(_, e)| e.to_string()).collect();
        msgs.sort();
        msgs.dedup();
        assert_eq!(msgs.len(), 7);
    }

    #[test]
    fn normalizes_good_paths() {
        assert_eq!(path("./src//a.ts").as_str(), "src/a.ts");
        assert_eq!(path("src/./a.ts/").as_str(), "src/a.ts");
        assert_eq!(path("api:./src/a.ts").as_str(), "api:src/a.ts");
        assert_eq!(path("api:src/a.ts").repo(), Some("api"));
        assert_eq!(path("api:src/a.ts").path(), "src/a.ts");
        assert_eq!(path("src/a.ts").repo(), None);
        assert_eq!(path("src/a:b.ts").as_str(), "src/a:b.ts");
    }

    #[test]
    fn scope_rejects_bad_globs() {
        let cases: &[(&str, ScopeError)] = &[
            ("", ScopeError::Empty),
            ("src\\**", ScopeError::Backslash),
            ("/src/**", ScopeError::Absolute),
            ("{/etc,src}/x", ScopeError::Absolute),
            ("{..,src}/x", ScopeError::DotDot),
            ("C:/**", ScopeError::Drive),
            ("api:web:**", ScopeError::BadRepoPrefix),
            ("src/{a,b", ScopeError::UnbalancedBrace),
            (&"a".repeat(MAX_GLOB_LEN + 1), ScopeError::TooLong),
            (
                &format!(
                    "{}{}",
                    "{".repeat(MAX_BRACE_DEPTH + 1),
                    "}".repeat(MAX_BRACE_DEPTH + 1)
                ),
                ScopeError::TooDeep,
            ),
            (
                "{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}",
                ScopeError::TooManyAlternatives,
            ),
        ];
        for &(raw, want) in cases {
            assert_eq!(Scope::parse(&[raw], false), Err(want), "parse({raw:?})");
        }
    }

    #[test]
    fn scope_expand_braces() {
        assert_eq!(expand_braces("src/a.ts").unwrap(), vec!["src/a.ts"]);
        assert_eq!(expand_braces("{a,b}x").unwrap(), vec!["ax", "bx"]);
        assert_eq!(
            expand_braces("{a,{b,c}d}/e").unwrap(),
            vec!["a/e", "bd/e", "cd/e"]
        );
        // A stray closing brace or comma outside braces is literal.
        assert_eq!(expand_braces("a}b,c").unwrap(), vec!["a}b,c"]);
        // 2^8 = 256 is allowed, 2^9 is not.
        let eight = "{a,b}".repeat(8);
        assert_eq!(expand_braces(&eight).unwrap().len(), 256);
        let nine = "{a,b}".repeat(9);
        assert_eq!(expand_braces(&nine), Err(ScopeError::TooManyAlternatives));
        // A huge product is refused without being built.
        let huge = "{a,b,c,d,e,f,g,h,i,j}".repeat(40);
        assert_eq!(expand_braces(&huge), Err(ScopeError::TooManyAlternatives));
        assert_eq!(expand_braces("{a"), Err(ScopeError::UnbalancedBrace));
        // Deep nesting is refused, never a stack overflow.
        assert_eq!(
            expand_braces(&"{".repeat(100_000)),
            Err(ScopeError::TooLong)
        );
        let deep = format!("{}a{}", "{".repeat(4000), "}".repeat(4000));
        assert_eq!(expand_braces(&deep), Err(ScopeError::TooLong));
        let at_cap = format!(
            "{}a{}",
            "{".repeat(MAX_BRACE_DEPTH),
            "}".repeat(MAX_BRACE_DEPTH)
        );
        assert_eq!(expand_braces(&at_cap).unwrap(), vec!["a"]);
        let over = format!(
            "{}a{}",
            "{".repeat(MAX_BRACE_DEPTH + 1),
            "}".repeat(MAX_BRACE_DEPTH + 1)
        );
        assert_eq!(expand_braces(&over), Err(ScopeError::TooDeep));
        let long_deep = "{".repeat(2000);
        assert_eq!(expand_braces(&long_deep), Err(ScopeError::TooDeep));
    }
}
