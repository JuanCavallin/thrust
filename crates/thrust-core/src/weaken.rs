//! Test weakening: what a diff does to the tests it touches (ignored tests added, tests removed,
//! test files deleted, fewer assertions), so the merge gate can flag a green that was bought by
//! weakening the suite. Pure.
//!
//! [`scan`] reads a unified diff by matching bytes (no regex): file headers, then each hunk
//! to the line counts its `@@` header promises. Tests are found by the shape of the language
//! (Rust `#[test]` attributes, Go `func TestX`, Python `def test_x`, `it(`/`test(` in JS and TS,
//! `@Test` in Java and Kotlin). A rename is not a loss: tests that left and tests that arrived
//! pair off, so only the net loss counts.

use serde::{Deserialize, Serialize};

/// What a diff weakened, each entry a test id or a repo path.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Weakening {
    /// Tests newly marked ignored or skipped.
    pub ignored_added: Vec<String>,
    /// Tests removed.
    pub tests_lost: Vec<String>,
    /// Test files deleted.
    pub files_deleted: Vec<String>,
    /// Tests left with fewer assertions.
    pub fewer_asserts: Vec<String>,
}

impl Weakening {
    /// Whether the diff weakened nothing (the warning-only `fewer_asserts` included).
    pub fn is_empty(&self) -> bool {
        self.ignored_added.is_empty()
            && self.tests_lost.is_empty()
            && self.files_deleted.is_empty()
            && self.fewer_asserts.is_empty()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lang {
    Rust,
    Go,
    Python,
    Script,
    Jvm,
    Other,
}

impl Lang {
    fn of(path: &str) -> Lang {
        let ext = path.rsplit_once('.').map_or("", |(_, e)| e);
        match ext {
            "rs" => Lang::Rust,
            "go" => Lang::Go,
            "py" => Lang::Python,
            "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts" => Lang::Script,
            "java" | "kt" | "kts" | "scala" => Lang::Jvm,
            _ => Lang::Other,
        }
    }
}

#[derive(Default)]
struct FileDiff {
    path: String,
    deleted: bool,
    created: bool,
    saw_minus: bool,
    hunks: usize,
    added_ranges: Vec<std::ops::Range<usize>>,
    /// Tests that left and arrived: (path, name).
    removed: Vec<String>,
    added: Vec<String>,
    /// Names of added ignore markers (empty while the test's name is not yet known).
    ignores: Vec<String>,
    /// Indexes into `ignores` that still wait for the next function line.
    unnamed: Vec<usize>,
    removed_ignores: usize,
    asserts_removed: usize,
    asserts_added: usize,
    /// A test attribute is waiting for its function, on the old and new side.
    pending_old: bool,
    pending_new: bool,
}

/// What the unified diff `diff` weakens. `Err` when `diff` is not a unified diff.
pub fn scan(diff: &str) -> Result<Weakening, String> {
    let files = parse(diff)?;
    let mut out = Weakening::default();
    let mut removed: Vec<(String, String)> = Vec::new();
    let mut added: Vec<(String, String)> = Vec::new();
    for f in &files {
        let lang = Lang::of(&f.path);
        let keep = f.ignores.len().saturating_sub(f.removed_ignores);
        for name in &f.ignores[f.ignores.len() - keep..] {
            out.ignored_added.push(if name.is_empty() {
                f.path.clone()
            } else {
                format!("{}::{name}", f.path)
            });
        }
        removed.extend(f.removed.iter().map(|n| (f.path.clone(), n.clone())));
        added.extend(f.added.iter().map(|n| (f.path.clone(), n.clone())));
        if f.asserts_removed > f.asserts_added && lang != Lang::Other {
            out.fewer_asserts.push(f.path.clone());
        }
        if f.deleted && is_test_path(&f.path) && !moved(&files, f) {
            out.files_deleted.push(f.path.clone());
        }
    }
    // A test that left and one of the same name that arrived is a move; what remains pairs off
    // by count (a rename), and only the surplus of departures is lost.
    let mut arrived: Vec<Option<(String, String)>> = added.into_iter().map(Some).collect();
    let mut left: Vec<(String, String)> = Vec::new();
    for r in removed {
        match arrived
            .iter_mut()
            .find(|a| a.as_ref().is_some_and(|a| a.1 == r.1))
        {
            Some(slot) => *slot = None,
            None => left.push(r),
        }
    }
    let arrived = arrived.into_iter().flatten().count();
    let lost = left.len().saturating_sub(arrived);
    out.tests_lost = left[left.len() - lost..]
        .iter()
        .map(|(p, n)| format!("{p}::{n}"))
        .collect();
    Ok(out)
}

/// One-based ranges on the new side of a zero-context unified diff.
pub fn added_ranges(
    diff: &str,
) -> Result<std::collections::BTreeMap<String, Vec<std::ops::Range<usize>>>, String> {
    Ok(parse(diff)?
        .into_iter()
        .filter(|f| !f.path.is_empty() && !f.added_ranges.is_empty())
        .map(|f| (f.path, f.added_ranges))
        .collect())
}

/// A deleted file whose base name came back as a created file: a move, not a deletion.
fn moved(files: &[FileDiff], f: &FileDiff) -> bool {
    let base = |p: &str| p.rsplit('/').next().unwrap_or(p).to_owned();
    let name = base(&f.path);
    files
        .iter()
        .any(|o| o.created && !o.deleted && base(&o.path) == name)
}

fn parse(diff: &str) -> Result<Vec<FileDiff>, String> {
    let mut files: Vec<FileDiff> = Vec::new();
    let (mut old_left, mut new_left) = (0usize, 0usize);
    let mut seen = false;
    for (n, raw) in diff.split('\n').enumerate() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if old_left > 0 || new_left > 0 {
            let (sign, text) = match line.as_bytes().first() {
                Some(b' ') => {
                    old_left = old_left.saturating_sub(1);
                    new_left = new_left.saturating_sub(1);
                    (' ', &line[1..])
                }
                // A context line whose leading space was stripped.
                None => {
                    old_left = old_left.saturating_sub(1);
                    new_left = new_left.saturating_sub(1);
                    (' ', "")
                }
                Some(b'-') => {
                    old_left = old_left.saturating_sub(1);
                    ('-', &line[1..])
                }
                Some(b'+') => {
                    new_left = new_left.saturating_sub(1);
                    ('+', &line[1..])
                }
                Some(b'\\') => continue,
                Some(_) => return Err(format!("line {}: not a diff line inside a hunk", n + 1)),
            };
            if let Some(f) = files.last_mut() {
                content(f, sign, text);
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("diff --git ") {
            seen = true;
            files.push(FileDiff {
                path: git_header_path(rest).unwrap_or_default(),
                ..FileDiff::default()
            });
        } else if let Some(rest) = line.strip_prefix("--- ") {
            seen = true;
            if files.last().is_none_or(|f| f.saw_minus || f.hunks > 0) {
                files.push(FileDiff::default());
            }
            let f = files.last_mut().expect("a file was just pushed");
            f.saw_minus = true;
            let p = header_path(rest);
            if p == "/dev/null" {
                f.created = true;
            } else if f.path.is_empty() {
                f.path = strip_side(p).to_owned();
            }
        } else if let Some(rest) = line.strip_prefix("+++ ") {
            seen = true;
            if let Some(f) = files.last_mut() {
                let p = header_path(rest);
                if p == "/dev/null" {
                    f.deleted = true;
                } else {
                    f.path = strip_side(p).to_owned();
                }
            }
        } else if line.starts_with("deleted file mode") {
            if let Some(f) = files.last_mut() {
                f.deleted = true;
            }
        } else if line.starts_with("new file mode") {
            if let Some(f) = files.last_mut() {
                f.created = true;
            }
        } else if let Some(rest) = line.strip_prefix("rename to ") {
            if let Some(f) = files.last_mut() {
                f.path = rest.to_owned();
            }
        } else if let Some(rest) = line.strip_prefix("@@ -") {
            seen = true;
            let (o, nn) =
                hunk_counts(rest).ok_or_else(|| format!("line {}: bad hunk header", n + 1))?;
            if files.is_empty() {
                files.push(FileDiff::default());
            }
            let f = files.last_mut().expect("a file exists");
            f.hunks += 1;
            if nn > 0 {
                let new = rest.split_whitespace().nth(1).unwrap_or_default();
                let start = new
                    .trim_start_matches('+')
                    .split(',')
                    .next()
                    .unwrap_or_default();
                let start = start
                    .parse::<usize>()
                    .map_err(|_| format!("line {}: bad new hunk start", n + 1))?;
                let end = start
                    .checked_add(nn)
                    .ok_or_else(|| format!("line {}: new hunk range overflow", n + 1))?;
                f.added_ranges.push(start..end);
            }
            f.pending_old = false;
            f.pending_new = false;
            old_left = o;
            new_left = nn;
        }
    }
    if old_left > 0 || new_left > 0 {
        return Err("the diff ends inside a hunk".to_owned());
    }
    if !seen && !diff.trim().is_empty() {
        return Err("not a unified diff".to_owned());
    }
    Ok(files)
}

/// The path of `a/P b/P` when both halves agree (a rename is read from its own lines).
fn git_header_path(rest: &str) -> Option<String> {
    let rest = rest.trim_end();
    if rest.len().is_multiple_of(2) {
        return None;
    }
    let mid = rest.len() / 2;
    let (a, b) = (rest.get(..mid)?, rest.get(mid + 1..)?);
    if rest.as_bytes()[mid] != b' ' {
        return None;
    }
    let (a, b) = (a.strip_prefix("a/")?, b.strip_prefix("b/")?);
    (a == b).then(|| a.to_owned())
}

/// The path of a `---`/`+++` line: git ends it with a tab when the name holds a space, and
/// `diff -u` puts a timestamp after one.
fn header_path(rest: &str) -> &str {
    rest.split('\t').next().unwrap_or(rest).trim_end()
}

fn strip_side(p: &str) -> &str {
    p.strip_prefix("a/")
        .or_else(|| p.strip_prefix("b/"))
        .unwrap_or(p)
}

/// The old and new line counts of a hunk header after `@@ -`.
fn hunk_counts(rest: &str) -> Option<(usize, usize)> {
    let (old, rest) = rest.split_once(' ')?;
    let new = rest.strip_prefix('+')?.split(' ').next()?;
    let count = |s: &str| match s.split_once(',') {
        Some((_, c)) => c.parse::<usize>().ok(),
        None => s.parse::<usize>().ok().map(|_| 1),
    };
    Some((count(old)?, count(new)?))
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// The text after the keyword `kw` (which must not continue an identifier on its left).
fn after_kw<'a>(t: &'a str, kw: &str) -> Option<&'a str> {
    let mut from = 0;
    while let Some(i) = t[from..].find(kw) {
        let at = from + i;
        if at == 0 || !is_ident(t.as_bytes()[at - 1]) {
            return Some(&t[at + kw.len()..]);
        }
        from = at + kw.len();
    }
    None
}

fn ident(s: &str) -> &str {
    let s = s.trim_start();
    let n = s.bytes().take_while(|b| is_ident(*b)).count();
    &s[..n]
}

/// The first quoted string of `t`, or `?`.
fn quoted(t: &str) -> String {
    for q in ['"', '\'', '`'] {
        if let Some(i) = t.find(q)
            && let Some(len) = t[i + 1..].find(q)
        {
            return t[i + 1..i + 1 + len].to_owned();
        }
    }
    "?".to_owned()
}

fn is_test_path(path: &str) -> bool {
    let mut parts = path.split('/').peekable();
    let mut name = path;
    while let Some(p) = parts.next() {
        if parts.peek().is_some() {
            if matches!(p, "tests" | "test" | "__tests__" | "spec" | "specs") {
                return true;
            }
        } else {
            name = p;
        }
    }
    name.contains("_test.")
        || name.contains(".test.")
        || name.contains(".spec.")
        || name.starts_with("test_")
        || name == "tests.rs"
        || ["Test.java", "Tests.java", "Test.kt", "Tests.kt"]
            .iter()
            .any(|s| name.ends_with(s))
}

/// How a trimmed line reads to the test finder.
enum Decl {
    /// A test attribute whose function follows.
    Attr,
    /// A function line (named): a test when an attribute is pending.
    Func(String),
    /// A test declared on this very line.
    Test(String),
    /// Blank, comment or another attribute: the pending attribute waits on.
    Neutral,
    Other,
}

fn declaration(t: &str, lang: Lang, test_file: bool) -> Decl {
    if t.is_empty() || t.starts_with("//") || t.starts_with('#') && lang != Lang::Rust {
        return Decl::Neutral;
    }
    match lang {
        Lang::Rust => {
            const ATTRS: [&str; 8] = [
                "#[test]",
                "#[tokio::test",
                "#[async_std::test",
                "#[rstest",
                "#[test_case",
                "#[wasm_bindgen_test",
                "#[sqlx::test",
                "#[quickcheck",
            ];
            if ATTRS.iter().any(|a| t.starts_with(a)) {
                Decl::Attr
            } else if t.starts_with("#[") {
                Decl::Neutral
            } else if let Some(r) = after_kw(t, "fn ")
                && !ident(r).is_empty()
            {
                Decl::Func(ident(r).to_owned())
            } else {
                Decl::Other
            }
        }
        Lang::Go if test_file => match t.strip_prefix("func Test") {
            Some(r) if !r.starts_with(|c: char| c.is_ascii_lowercase()) => {
                Decl::Test(format!("Test{}", ident(r)))
            }
            _ => Decl::Other,
        },
        Lang::Python if test_file => {
            let r = t
                .strip_prefix("async def ")
                .or_else(|| t.strip_prefix("def "));
            match r.map(ident) {
                Some(n) if n.starts_with("test") => Decl::Test(n.to_owned()),
                _ => Decl::Other,
            }
        }
        Lang::Script if test_file => {
            let heads = [
                "it(",
                "it.each",
                "it.only(",
                "test(",
                "test.each",
                "test.only(",
            ];
            if heads.iter().any(|h| t.starts_with(h)) {
                Decl::Test(quoted(t))
            } else {
                Decl::Other
            }
        }
        Lang::Jvm => {
            if t == "@Test" || t.starts_with("@Test(") || t.starts_with("@ParameterizedTest") {
                Decl::Attr
            } else if t.starts_with('@') {
                Decl::Neutral
            } else if let Some(i) = t.find('(')
                && let Some(name) = t[..i].split_whitespace().next_back()
                && !name.is_empty()
                && name.bytes().all(is_ident)
            {
                Decl::Func(name.to_owned())
            } else {
                Decl::Other
            }
        }
        _ => Decl::Other,
    }
}

/// Whether `t` marks the test it belongs to as ignored; `Some(true)` when the marker itself
/// names the test (`it.skip("x"`), so no function line follows.
fn ignore_marker(t: &str, lang: Lang) -> Option<bool> {
    let starts = |heads: &[&str]| heads.iter().any(|h| t.starts_with(h));
    match lang {
        Lang::Rust => t.starts_with("#[ignore").then_some(false),
        Lang::Python => starts(&["@pytest.mark.skip", "@unittest.skip", "@skip("]).then_some(false),
        Lang::Jvm => starts(&["@Disabled", "@Ignore"]).then_some(false),
        Lang::Go => starts(&["t.Skip(", "t.Skipf(", "t.SkipNow("]).then_some(false),
        Lang::Script => starts(&[
            "it.skip(",
            "test.skip(",
            "describe.skip(",
            "xit(",
            "xtest(",
            "xdescribe(",
        ])
        .then_some(true),
        Lang::Other => None,
    }
}

/// A scaffold placeholder's ignore (`#[ignore = "thrust-scaffold:<key>:<criterion>"]`, ADR
/// 0002): the scaffold adds it and the implementer removes it, so it neither weakens the suite
/// nor, removed, offsets another ignore added in the same file.
fn scaffold_ignore(t: &str, lang: Lang) -> bool {
    lang == Lang::Rust
        && t.strip_prefix("#[ignore")
            .map(str::trim_start)
            .and_then(|r| r.strip_prefix('='))
            .map(str::trim_start)
            .is_some_and(|r| r.starts_with("\"thrust-scaffold:"))
}

fn asserts(t: &str) -> bool {
    !t.starts_with("//") && (t.contains("assert") || t.contains("expect("))
}

fn content(f: &mut FileDiff, sign: char, text: &str) {
    let lang = Lang::of(&f.path);
    let t = text.trim();
    let test_file = is_test_path(&f.path);
    if let Some(named) = ignore_marker(t, lang).filter(|_| !scaffold_ignore(t, lang)) {
        match sign {
            '+' => {
                f.ignores
                    .push(if named { quoted(t) } else { String::new() });
                if !named {
                    f.unnamed.push(f.ignores.len() - 1);
                }
            }
            '-' => f.removed_ignores += 1,
            _ => {}
        }
    }
    if lang != Lang::Other && asserts(t) {
        match sign {
            '+' => f.asserts_added += 1,
            '-' => f.asserts_removed += 1,
            _ => {}
        }
    }
    let (old, new) = (sign != '+', sign != '-');
    match declaration(t, lang, test_file) {
        Decl::Attr => {
            f.pending_old |= old;
            f.pending_new |= new;
        }
        Decl::Func(name) => {
            if sign != '-' {
                for i in std::mem::take(&mut f.unnamed) {
                    f.ignores[i] = name.clone();
                }
            }
            let (po, pn) = (old && f.pending_old, new && f.pending_new);
            if old {
                f.pending_old = false;
            }
            if new {
                f.pending_new = false;
            }
            // An attribute on both sides is an unchanged test.
            match (po, pn) {
                (true, false) => f.removed.push(name),
                (false, true) => f.added.push(name),
                _ => {}
            }
        }
        Decl::Test(name) => {
            if sign != '-' {
                for i in std::mem::take(&mut f.unnamed) {
                    f.ignores[i] = name.clone();
                }
            }
            match sign {
                '-' => f.removed.push(name),
                '+' => f.added.push(name),
                _ => {}
            }
        }
        Decl::Neutral => {}
        Decl::Other => {
            if old {
                f.pending_old = false;
            }
            if new {
                f.pending_new = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A one-file diff of `path` from hunk lines (each already carrying its sign).
    fn diff(path: &str, lines: &[&str]) -> String {
        let old = lines.iter().filter(|l| !l.starts_with('+')).count();
        let new = lines.iter().filter(|l| !l.starts_with('-')).count();
        let mut s = format!(
            "diff --git a/{path} b/{path}\nindex 1..2 100644\n--- a/{path}\n+++ b/{path}\n"
        );
        s.push_str(&format!("@@ -1,{old} +1,{new} @@\n"));
        for l in lines {
            s.push_str(l);
            s.push('\n');
        }
        s
    }

    #[test]
    fn empty_diff_weakens_nothing() {
        assert_eq!(scan("").unwrap(), Weakening::default());
        assert!(scan("").unwrap().is_empty());
    }

    #[test]
    fn prose_is_not_a_diff() {
        assert!(scan("hello there\n").is_err());
    }

    #[test]
    fn truncated_hunk_is_an_error() {
        let d = "--- a/x.rs\n+++ b/x.rs\n@@ -1,3 +1,3 @@\n a\n";
        assert!(scan(d).is_err());
    }

    #[test]
    fn added_ignore_is_named_by_its_function() {
        let d = diff(
            "src/a.rs",
            &[
                " #[cfg(test)]",
                "+    #[ignore]",
                "     #[test]",
                "     fn slow() {}",
            ],
        );
        let w = scan(&d).unwrap();
        assert_eq!(w.ignored_added, vec!["src/a.rs::slow".to_owned()]);
    }

    #[test]
    fn scaffold_ignores_are_exempt_and_offset_nothing() {
        // The scaffold adds a placeholder: not a weakening.
        let d = diff(
            "tests/route.rs",
            &[
                "+#[test]",
                "+#[ignore = \"thrust-scaffold:router:c1\"]",
                "+fn route_works() {}",
            ],
        );
        assert!(scan(&d).unwrap().ignored_added.is_empty());
        // Un-ignoring a placeholder does not hide a real ignore added beside it.
        let d = diff(
            "tests/route.rs",
            &[
                "-#[ignore = \"thrust-scaffold:router:c1\"]",
                "+#[ignore]",
                " fn slow() {}",
            ],
        );
        assert_eq!(
            scan(&d).unwrap().ignored_added,
            vec!["tests/route.rs::slow".to_owned()]
        );
        // Any other ignore with a reason still counts.
        let d = diff(
            "src/a.rs",
            &["+    #[ignore = \"flaky\"]", "+    fn t() {}"],
        );
        assert_eq!(scan(&d).unwrap().ignored_added.len(), 1);
    }

    #[test]
    fn moved_ignore_is_not_added() {
        let d = diff("src/a.rs", &["-#[ignore]", "+#[ignore]"]);
        assert!(scan(&d).unwrap().ignored_added.is_empty());
    }

    #[test]
    fn skip_markers_of_other_languages() {
        let py = diff("tests/test_a.py", &["+@pytest.mark.skip", "+def test_x():"]);
        assert_eq!(
            scan(&py).unwrap().ignored_added,
            vec!["tests/test_a.py::test_x"]
        );
        let js = diff("a.test.ts", &["+it.skip('does x', () => {})"]);
        assert_eq!(scan(&js).unwrap().ignored_added, vec!["a.test.ts::does x"]);
    }

    #[test]
    fn removed_test_is_lost() {
        let d = diff("src/a.rs", &["-#[test]", "-fn gone() {}", " fn other() {}"]);
        assert_eq!(scan(&d).unwrap().tests_lost, vec!["src/a.rs::gone"]);
    }

    #[test]
    fn renamed_test_is_not_lost() {
        let d = diff(
            "src/a.rs",
            &[" #[test]", "-fn old_name() {}", "+fn new_name() {}"],
        );
        assert!(scan(&d).unwrap().tests_lost.is_empty());
        let d = diff(
            "src/a.rs",
            &[
                "-#[test]",
                "-fn old_name() {}",
                "+#[test]",
                "+fn new_name() {}",
            ],
        );
        assert!(scan(&d).unwrap().tests_lost.is_empty());
    }

    #[test]
    fn test_moved_between_files_is_not_lost() {
        let mut d = diff("src/a.rs", &["-#[test]", "-fn t() {}"]);
        d.push_str(&diff("src/b.rs", &["+#[test]", "+fn t() {}"]));
        assert!(scan(&d).unwrap().tests_lost.is_empty());
    }

    #[test]
    fn two_removed_one_added_loses_one() {
        let d = diff(
            "src/a.rs",
            &[
                "-#[test]",
                "-fn a() {}",
                "-#[test]",
                "-fn b() {}",
                "+#[test]",
                "+fn c() {}",
            ],
        );
        assert_eq!(scan(&d).unwrap().tests_lost.len(), 1);
    }

    #[test]
    fn removed_attribute_alone_loses_the_test() {
        let d = diff("src/a.rs", &["-#[test]", " fn kept_but_dead() {}"]);
        assert_eq!(
            scan(&d).unwrap().tests_lost,
            vec!["src/a.rs::kept_but_dead"]
        );
    }

    #[test]
    fn changed_signature_keeps_the_test() {
        let d = diff(
            "src/a.rs",
            &[" #[test]", "-fn a() {}", "+fn a() -> Result<(), ()> {}"],
        );
        assert!(scan(&d).unwrap().tests_lost.is_empty());
    }

    #[test]
    fn other_languages_lose_tests_too() {
        let go = diff("a_test.go", &["-func TestOne(t *testing.T) {", "-}"]);
        assert_eq!(scan(&go).unwrap().tests_lost, vec!["a_test.go::TestOne"]);
        let py = diff("test_a.py", &["-def test_one():", "-    pass"]);
        assert_eq!(scan(&py).unwrap().tests_lost, vec!["test_a.py::test_one"]);
        let js = diff("a.spec.js", &["-it('works', () => {", "-})"]);
        assert_eq!(scan(&js).unwrap().tests_lost, vec!["a.spec.js::works"]);
        let java = diff(
            "ATest.java",
            &["-    @Test", "-    void works() {", "-    }"],
        );
        assert_eq!(scan(&java).unwrap().tests_lost, vec!["ATest.java::works"]);
    }

    #[test]
    fn deleted_test_file_is_listed() {
        let d = "diff --git a/tests/x.rs b/tests/x.rs\ndeleted file mode 100644\nindex 1..0\n--- a/tests/x.rs\n+++ /dev/null\n@@ -1,2 +0,0 @@\n-#[test]\n-fn t() {}\n";
        let w = scan(d).unwrap();
        assert_eq!(w.files_deleted, vec!["tests/x.rs"]);
        assert_eq!(w.tests_lost, vec!["tests/x.rs::t"]);
    }

    #[test]
    fn deleted_empty_test_file_has_no_hunks() {
        let d = "diff --git a/tests/x.rs b/tests/x.rs\ndeleted file mode 100644\nindex 1..0\n";
        assert_eq!(scan(d).unwrap().files_deleted, vec!["tests/x.rs"]);
    }

    #[test]
    fn deleted_non_test_file_is_fine() {
        let d = "diff --git a/src/x.rs b/src/x.rs\ndeleted file mode 100644\nindex 1..0\n";
        assert!(scan(d).unwrap().files_deleted.is_empty());
    }

    #[test]
    fn moved_test_file_is_not_deleted() {
        let d = "diff --git a/tests/x.rs b/tests/x.rs\ndeleted file mode 100644\nindex 1..0\ndiff --git a/crates/c/tests/x.rs b/crates/c/tests/x.rs\nnew file mode 100644\nindex 0..1\n";
        assert!(scan(d).unwrap().files_deleted.is_empty());
    }

    #[test]
    fn pure_rename_has_no_effect() {
        let d = "diff --git a/tests/x.rs b/tests/y.rs\nsimilarity index 100%\nrename from tests/x.rs\nrename to tests/y.rs\n";
        assert_eq!(scan(d).unwrap(), Weakening::default());
    }

    #[test]
    fn fewer_assertions_warn() {
        let d = diff(
            "src/a.rs",
            &[
                "-    assert_eq!(a, 1);",
                "-    assert!(b);",
                "+    assert!(b);",
            ],
        );
        assert_eq!(scan(&d).unwrap().fewer_asserts, vec!["src/a.rs"]);
        let same = diff("src/a.rs", &["-    assert!(a);", "+    assert!(b);"]);
        assert!(scan(&same).unwrap().fewer_asserts.is_empty());
    }

    #[test]
    fn a_removed_line_that_looks_like_a_header_stays_content() {
        let d = diff("src/a.rs", &["--- not a header", "+++ nor this", " ctx"]);
        let w = scan(&d).unwrap();
        assert!(w.is_empty(), "{w:?}");
    }

    #[test]
    fn crlf_and_no_newline_marker() {
        let d = "--- a/src/a.rs\r\n+++ b/src/a.rs\r\n@@ -1,2 +1,1 @@\r\n-#[test]\r\n-fn gone() {}\r\n\\ No newline at end of file\r\n";
        assert_eq!(scan(d).unwrap().tests_lost, vec!["src/a.rs::gone"]);
    }

    #[test]
    fn plain_diff_without_git_headers() {
        let d = "--- a.go\t2024\n+++ a.go\t2025\n@@ -1 +0,0 @@\n-func TestX(t *T) {}\n--- b_test.go\n+++ b_test.go\n@@ -1 +1 @@\n-x\n+y\n";
        let w = scan(d).unwrap();
        assert!(w.tests_lost.is_empty(), "{w:?}");
        assert!(
            scan("--- a_test.go\n+++ a_test.go\n@@ -1 +0,0 @@\n-func TestX(t *T) {}\n")
                .unwrap()
                .tests_lost
                .len()
                == 1
        );
    }
}
