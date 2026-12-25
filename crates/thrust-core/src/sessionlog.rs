//! What an ordinary session teaches the evidence loop: the pure rules.
//!
//! A command is reduced to its program and subcommand, a hash of the whole text, how it ended,
//! and the test names and compiler codes in its output. Arguments, environment values, message
//! text and file contents never leave this module. A failure counts only when the same command
//! was still failing at the end of the session; one that passed later is a candidate fix made of
//! the files edited in between.

use std::collections::BTreeSet;

use crate::outcome::hash_hex;

/// Minutes one failure may cost, whatever the clock says: a session can sit idle overnight.
pub const MAX_FAILURE_MINUTES: f64 = 30.0;
/// Failing tests and compiler codes kept from one output.
pub const MAX_NAMES: usize = 5;
/// Files kept for one candidate fix.
pub const MAX_FIX_PATHS: usize = 20;
/// Longest program, subcommand or test name kept.
const MAX_WORD: usize = 40;
const MAX_TEST: usize = 160;

/// Programs whose second word is a subcommand. For any other program it is an argument, which
/// is never recorded.
const WITH_SUBCOMMAND: &[&str] = &[
    "bun",
    "bundle",
    "cargo",
    "composer",
    "deno",
    "docker",
    "dotnet",
    "git",
    "go",
    "gradle",
    "gradlew",
    "just",
    "kubectl",
    "make",
    "mvn",
    "npm",
    "pnpm",
    "poetry",
    "rustup",
    "swift",
    "task",
    "terraform",
    "uv",
    "yarn",
];
/// Modules worth naming after `python -m`.
const PYTHON_MODULES: &[&str] = &["build", "mypy", "pytest", "ruff", "unittest"];
/// Programs that say "no" with exit 1: nothing found, or a difference. Not a failure.
const ANSWERS_WITH_ONE: &[&str] = &[
    "[",
    "cmp",
    "diff",
    "egrep",
    "fgrep",
    "findstr",
    "grep",
    "pgrep",
    "rg",
    "select-string",
    "test",
    "where",
    "which",
];
/// Words that only set the scene for the command after them.
const PRELUDE: &[&str] = &["cd", "export", "pushd", "set", "set-location", "source"];
/// Subcommands that test, build or lint.
const CHECK_SUBCOMMANDS: &[&str] = &[
    "bench",
    "build",
    "check",
    "clippy",
    "fmt",
    "lint",
    "nextest",
    "test",
    "typecheck",
    "verify",
    "vet",
    "xtask",
];
/// Programs that test, build or lint whatever their arguments are.
const CHECK_PROGRAMS: &[&str] = &[
    "biome",
    "eslint",
    "jest",
    "make",
    "mypy",
    "playwright",
    "pyright",
    "pytest",
    "ruff",
    "tsc",
    "vitest",
];

/// A command line reduced to what may be stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    pub program: String,
    pub sub: Option<String>,
    /// One command with no pipe or chain, so its exit code is its own. Only such a command can
    /// count as a pass.
    pub plain: bool,
    /// Of the whole command text.
    pub hash: String,
}

impl Command {
    /// `None` when no program can be named safely.
    pub fn parse(text: &str) -> Option<Command> {
        let segments = segments(text);
        let words = segments.iter().map(|s| &s[..]).find(|s| {
            !s.is_empty() && !sets_value(&s[0]) && !PRELUDE.contains(&program(&s[0]).as_str())
        })?;
        let name = program(&words[0]);
        if !safe_word(&name) {
            return None;
        }
        Some(Command {
            sub: subcommand(&name, &words[1..]),
            program: name,
            plain: segments.len() == 1,
            hash: hash_hex(text.trim().as_bytes()),
        })
    }

    /// `cargo test`, or just the program.
    pub fn label(&self) -> String {
        match &self.sub {
            Some(s) => format!("{} {s}", self.program),
            None => self.program.clone(),
        }
    }

    /// A test, build or lint run: its passes are recorded too.
    pub fn is_check(&self) -> bool {
        CHECK_PROGRAMS.contains(&self.program.as_str())
            || self
                .sub
                .as_deref()
                .is_some_and(|s| CHECK_SUBCOMMANDS.contains(&s) || PYTHON_MODULES.contains(&s))
    }

    /// Whether ending with `exit` means the command failed. A search that found nothing did not.
    pub fn failed_with(&self, exit: Option<i64>) -> bool {
        match exit {
            Some(0) => false,
            Some(1) => !ANSWERS_WITH_ONE.contains(&self.program.as_str()),
            _ => true,
        }
    }
}

/// The unquoted words of each command in `text`, without leading `NAME=value` assignments.
fn segments(text: &str) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = vec![Vec::new()];
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut prev = ' ';
    let mut chars = text.trim().chars().peekable();
    let end_word = |word: &mut String, out: &mut Vec<Vec<String>>| {
        let w = std::mem::take(word);
        let seg = out.last_mut().expect("never empty");
        // The rest of `X=$(cat a/b)` is not a command either, so its first word stays to say so.
        let open = w.matches('(').count() > w.matches(')').count() || w.matches('`').count() == 1;
        if !w.is_empty() && !(seg.is_empty() && is_assignment(&w) && !open) {
            seg.push(w);
        }
    };
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => word.push(c),
            (None, '"' | '\'') => quote = Some(c),
            // `2>&1` and `&>file` redirect; they do not chain.
            (None, '&') if prev == '>' || chars.peek() == Some(&'>') => word.push(c),
            // The call operator of PowerShell: `& "C:\x.exe"`.
            (None, '&') if word.is_empty() && out.len() == 1 && out[0].is_empty() => {}
            (None, '|' | ';' | '&' | '\n') => {
                end_word(&mut word, &mut out);
                if !out.last().is_some_and(Vec::is_empty) || out.len() == 1 {
                    out.push(Vec::new());
                }
            }
            (None, c) if c.is_whitespace() => end_word(&mut word, &mut out),
            (None, c) => word.push(c),
        }
        prev = c;
    }
    end_word(&mut word, &mut out);
    out
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(n, _)| {
        !n.is_empty()
            && !n.starts_with(|c: char| c.is_ascii_digit())
            && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// `$env:TOKEN="a/b"` or `X=$(cat`: what follows the last slash is part of a value, not a program.
fn sets_value(word: &str) -> bool {
    word.starts_with('$') || word.contains('=')
}

/// The file name of a program, lower case, without `.exe`, `.cmd` and the like.
fn program(word: &str) -> String {
    let name = word.rsplit(['/', '\\']).next().unwrap_or(word);
    let name = name.to_ascii_lowercase();
    for ext in [".exe", ".cmd", ".bat", ".ps1", ".sh"] {
        if let Some(n) = name.strip_suffix(ext) {
            return n.to_owned();
        }
    }
    name
}

fn safe_word(w: &str) -> bool {
    !w.is_empty()
        && w.len() <= MAX_WORD
        && w.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '+' | '['))
}

fn subcommand(program: &str, rest: &[String]) -> Option<String> {
    if matches!(program, "python" | "python3" | "py") {
        let at = rest.iter().position(|w| w == "-m")?;
        let m = rest.get(at + 1)?;
        return PYTHON_MODULES.contains(&m.as_str()).then(|| m.clone());
    }
    if !WITH_SUBCOMMAND.contains(&program) {
        return None;
    }
    // `cargo +nightly test`. A flag before the subcommand may take a value, so stop there.
    let w = rest.iter().find(|w| !w.starts_with('+'))?;
    let plain = w.starts_with(|c: char| c.is_ascii_lowercase())
        && w.len() <= 24
        && w.chars()
            .all(|c| c.is_ascii_lowercase() || matches!(c, '-' | ':'));
    plain.then(|| w.clone())
}

/// The failing tests an output names, sorted: nextest, libtest, pytest and go lines.
pub fn failing_tests(output: &str) -> Vec<String> {
    let mut out = BTreeSet::new();
    for line in output.lines() {
        let line = line.trim();
        let name = libtest(line)
            .or_else(|| nextest(line))
            .or_else(|| pytest(line))
            .or_else(|| go_test(line));
        if let Some(n) = name.filter(|n| safe_test(n)) {
            out.insert(n.to_owned());
        }
    }
    out.into_iter().take(MAX_NAMES).collect()
}

fn libtest(line: &str) -> Option<&str> {
    let (name, status) = line.strip_prefix("test ")?.rsplit_once(" ... ")?;
    status.starts_with("FAILED").then_some(name)
}

fn nextest(line: &str) -> Option<&str> {
    let (head, rest) = line.split_once('[')?;
    if head.split_whitespace().last()? != "FAIL" {
        return None;
    }
    let (secs, name) = rest.split_once(']')?;
    secs.trim().strip_suffix('s')?;
    // Without the `(  1/20)` progress of newer versions.
    let name = name.trim();
    let name = match name.strip_prefix('(') {
        Some(r) => r.split_once(')')?.1.trim(),
        None => name,
    };
    Some(name)
}

/// `FAILED tests/test_a.py::test_b - AssertionError`: the message after ` - ` is dropped, and so
/// is the parameter id in brackets, which can hold any value.
fn pytest(line: &str) -> Option<&str> {
    let id = line.strip_prefix("FAILED ")?;
    let id = id.split(" - ").next()?.split('[').next()?.trim();
    id.contains("::").then_some(id)
}

fn go_test(line: &str) -> Option<&str> {
    line.strip_prefix("--- FAIL: ")?.split_whitespace().next()
}

/// A test name is an identifier or a path. Anything else may be free text.
fn safe_test(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= MAX_TEST
        && n.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '/' | '$' | ' ')
        })
}

/// The compiler and linter codes an output names, sorted: `E0308`, `TS2322`, `CS1002`.
pub fn error_codes(output: &str) -> Vec<String> {
    let mut out = BTreeSet::new();
    for line in output.lines().filter(|l| l.contains("error")) {
        for w in line.split(|c: char| !c.is_ascii_alphanumeric()) {
            let digits = w.trim_start_matches(|c: char| c.is_ascii_uppercase());
            let prefix = &w[..w.len() - digits.len()];
            let known = match prefix {
                "E" | "CS" | "C" | "LNK" => digits.len() == 4,
                "TS" => (4..=5).contains(&digits.len()),
                _ => false,
            };
            if known && digits.bytes().all(|b| b.is_ascii_digit()) {
                out.insert(w.to_owned());
            }
        }
    }
    out.into_iter().take(MAX_NAMES).collect()
}

/// What identifies a failure across sessions. Built only from recorded fields. Without a test or
/// a code to name, two different command lines are two failures.
pub fn signature(cmd: &Command, exit: Option<i64>, tests: &[String], codes: &[String]) -> String {
    let label = cmd.label();
    if !tests.is_empty() {
        return format!("{label}: {}", tests.join(", "));
    }
    if !codes.is_empty() {
        return format!("{label}: {}", codes.join(", "));
    }
    let exit = exit.map_or("error".to_owned(), |e| format!("exit {e}"));
    let hash = &cmd.hash[..cmd.hash.len().min(8)];
    format!("{label}: {exit} [{hash}]")
}

/// One recorded fact of a session, in the order it happened.
#[derive(Debug, Clone, PartialEq)]
pub enum Fact {
    Failed {
        hash: String,
        signature: String,
        tests: Vec<String>,
        at: i64,
    },
    /// Only of a [plain](Command::plain) command.
    Passed {
        hash: String,
        at: i64,
    },
    Edited {
        path: String,
        at: i64,
    },
}

impl Fact {
    fn at(&self) -> i64 {
        match self {
            Fact::Failed { at, .. } | Fact::Passed { at, .. } | Fact::Edited { at, .. } => *at,
        }
    }
}

/// How one failure of a session ended.
#[derive(Debug, Clone, PartialEq)]
pub struct Settled {
    pub hash: String,
    pub signature: String,
    pub tests: Vec<String>,
    pub first_at: i64,
    pub minutes: f64,
    /// The files edited between the first failure and the pass; `None` while still failing.
    pub fixed_by: Option<Vec<String>>,
}

/// The failures of a finished session, by command. Times are unix seconds. A failure that went
/// away with no edit in between was not fixed by the session (a flake, or a service that came
/// back) and is left out. The signature is that of the last failure: earlier ones were steps on
/// the way.
pub fn settle(facts: &[Fact]) -> Vec<Settled> {
    let last = facts.iter().map(Fact::at).max().unwrap_or(0);
    let mut open: Vec<(Settled, Vec<String>)> = Vec::new();
    let mut out = Vec::new();
    for f in facts {
        match f {
            Fact::Failed {
                hash,
                signature,
                tests,
                at,
            } => match open.iter_mut().find(|(s, _)| s.hash == *hash) {
                Some((s, _)) => {
                    s.signature = signature.clone();
                    s.tests = tests.clone();
                }
                None => open.push((
                    Settled {
                        hash: hash.clone(),
                        signature: signature.clone(),
                        tests: tests.clone(),
                        first_at: *at,
                        minutes: 0.0,
                        fixed_by: None,
                    },
                    Vec::new(),
                )),
            },
            Fact::Edited { path, .. } => {
                for (_, paths) in &mut open {
                    if !paths.contains(path) && paths.len() < MAX_FIX_PATHS {
                        paths.push(path.clone());
                    }
                }
            }
            Fact::Passed { hash, at } => {
                if let Some(i) = open.iter().position(|(s, _)| s.hash == *hash) {
                    let (mut s, paths) = open.remove(i);
                    if !paths.is_empty() {
                        s.minutes = minutes(s.first_at, *at);
                        s.fixed_by = Some(paths);
                        out.push(s);
                    }
                }
            }
        }
    }
    out.extend(open.into_iter().map(|(mut s, _)| {
        s.minutes = minutes(s.first_at, last);
        s
    }));
    out
}

fn minutes(from: i64, to: i64) -> f64 {
    ((to - from).max(0) as f64 / 60.0).min(MAX_FAILURE_MINUTES)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn label(cmd: &str) -> Option<String> {
        Command::parse(cmd).map(|c| c.label())
    }

    #[test]
    fn only_the_program_and_a_known_subcommand_are_kept() {
        for (cmd, want) in [
            ("cargo test -p secret", Some("cargo test")),
            ("cargo +nightly test", Some("cargo test")),
            ("TOKEN=abc cargo build", Some("cargo build")),
            ("curl hunter2", Some("curl")),
            ("docker --host x ps", Some("docker")),
            ("git Hunter2", Some("git")),
            ("python -m pytest -k x", Some("python pytest")),
            ("python -m private_thing", Some("python")),
            ("cd /x && cargo test", Some("cargo test")),
            (r#"& "C:\Program Files\Go\go.exe" vet"#, Some("go vet")),
            ("./gradlew.bat build", Some("gradlew build")),
            ("$(echo hi)", None),
            (
                r#"$env:TOKEN="ab/CD/tail"; cargo build"#,
                Some("cargo build"),
            ),
            (
                r#"$env:TOKEN = "ab/CD/tail"; cargo build"#,
                Some("cargo build"),
            ),
            (r#"$env:TOKEN="ab/CD/tail""#, None),
            ("X.Y=ab/CD/tail", None),
            ("TOKEN=$(printf ab/CD/tail x)", None),
            ("TOKEN=`printf ab/CD/tail`", None),
            ("NOW=$(date) cargo build", Some("cargo build")),
            ("", None),
        ] {
            assert_eq!(label(cmd).as_deref(), want, "{cmd}");
        }
    }

    #[test]
    fn a_pipe_or_chain_is_not_plain() {
        for (cmd, plain) in [
            ("cargo test", true),
            ("cargo test 2>&1", true),
            ("cargo test > 'a|b;c'", true),
            ("cargo test | tail", false),
            ("cargo test; echo done", false),
            ("cargo test && echo ok", false),
            ("cargo test || true", false),
            ("cargo test\necho ok", false),
            ("cargo test &", false),
        ] {
            assert_eq!(Command::parse(cmd).unwrap().plain, plain, "{cmd}");
        }
    }

    #[test]
    fn a_search_with_no_match_did_not_fail() {
        let c = |s| Command::parse(s).unwrap();
        assert!(!c("grep x y").failed_with(Some(1)));
        assert!(c("grep x y").failed_with(Some(2)));
        assert!(c("cargo test").failed_with(Some(1)));
        assert!(c("cargo test").failed_with(None));
        assert!(!c("cargo test").failed_with(Some(0)));
    }

    #[test]
    fn checks_are_tests_builds_and_lints() {
        for (cmd, want) in [
            ("cargo clippy", true),
            ("pytest -q", true),
            ("python -m pytest", true),
            ("npm run dev", false),
            ("git status", false),
        ] {
            assert_eq!(Command::parse(cmd).unwrap().is_check(), want, "{cmd}");
        }
    }

    #[test]
    fn failing_tests_come_from_each_runner_without_messages() {
        let out = "test a::b ... FAILED\ntest a::c ... ok\n\
                   \x20       FAIL [   0.021s] (  3/20) krate mod::t\n\
                   FAILED tests/t.py::test_x[secret] - AssertionError: hunter2\n\
                   --- FAIL: TestGo (0.00s)\nFAILED: something else";
        assert_eq!(
            failing_tests(out),
            ["TestGo", "a::b", "krate mod::t", "tests/t.py::test_x"]
        );
    }

    #[test]
    fn codes_are_read_from_error_lines_only() {
        let out = "error[E0308]: mismatched types\na.ts(1,2): error TS2322: no\nE1234 is a part\n\
                   Program.cs(3,1): error CS1002: ; expected";
        assert_eq!(error_codes(out), ["CS1002", "E0308", "TS2322"]);
    }

    #[test]
    fn a_signature_without_names_is_tied_to_the_command() {
        let (a, b) = (
            Command::parse("cargo run a").unwrap(),
            Command::parse("cargo run b").unwrap(),
        );
        let s = |c: &Command, t: &[String]| signature(c, Some(1), t, &[]);
        assert_ne!(s(&a, &[]), s(&b, &[]));
        let t = ["x::y".to_owned()];
        assert_eq!(s(&a, &t), s(&b, &t));
        assert_eq!(s(&a, &t), "cargo run: x::y");
    }

    fn fail(hash: &str, sig: &str, at: i64) -> Fact {
        Fact::Failed {
            hash: hash.into(),
            signature: sig.into(),
            tests: vec![],
            at,
        }
    }
    fn pass(hash: &str, at: i64) -> Fact {
        Fact::Passed {
            hash: hash.into(),
            at,
        }
    }
    fn edit(path: &str, at: i64) -> Fact {
        Fact::Edited {
            path: path.into(),
            at,
        }
    }

    #[test]
    fn still_failing_at_the_end_counts() {
        let s = settle(&[fail("h", "one", 0), edit("a", 60), fail("h", "two", 600)]);
        assert_eq!(s.len(), 1);
        assert_eq!((s[0].signature.as_str(), s[0].minutes), ("two", 10.0));
        assert_eq!(s[0].fixed_by, None);
    }

    #[test]
    fn a_pass_after_edits_is_a_fix_and_without_edits_is_nothing() {
        let s = settle(&[
            edit("before", 0),
            fail("h", "x", 0),
            edit("a", 60),
            edit("a", 70),
            pass("h", 120),
        ]);
        assert_eq!(s[0].fixed_by.as_deref(), Some(&["a".to_owned()][..]));
        assert_eq!(s[0].minutes, 2.0);
        assert!(settle(&[fail("h", "x", 0), pass("h", 5)]).is_empty());
        // Another command passing says nothing about this one.
        assert_eq!(settle(&[fail("h", "x", 0), pass("g", 5)])[0].fixed_by, None);
    }

    #[test]
    fn the_time_lost_is_capped() {
        let s = settle(&[fail("h", "x", 0), edit("a", 86_400)]);
        assert_eq!(s[0].minutes, MAX_FAILURE_MINUTES);
    }
}
