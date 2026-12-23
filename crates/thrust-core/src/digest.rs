//! Test output digests: a test runner's output reduced to its tally, the failing tests and a
//! bounded excerpt, for a worker's context and the merge gate's record. Pure.
//!
//! Reads libtest output (`test x ... FAILED`, `---- x stdout ----`, `failures:`,
//! `test result:`) and `--message-format=short` compiler diagnostics
//! (`src/a.rs:3:5: error[E0308]: ...`). Every failing test id is kept; traces are shortened
//! first (backtrace frames, then head and tail), and output nothing here recognizes is reduced
//! to its head and tail.

use serde::{Deserialize, Serialize};

/// A test run in brief.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TestDigest {
    pub passed: u32,
    pub failed: u32,
    pub ignored: u32,
    /// Failing test ids, in output order.
    pub failing: Vec<String>,
    /// The excerpt: the tally and each failure's message, within the caller's limit.
    pub text: String,
}

/// The smallest budget a single failure's trace is cut to.
const MIN_TRACE: usize = 120;

/// The digest of a test runner's `output`, its text at most `max_chars` characters.
/// `max_chars` must be at least 1.
pub fn digest(output: &str, max_chars: usize) -> Result<TestDigest, String> {
    if max_chars == 0 {
        return Err("digest: max_chars must be at least 1".to_owned());
    }
    let p = parse(output);
    let mut d = TestDigest {
        passed: p.passed,
        failed: p.failed,
        ignored: p.ignored,
        failing: p.failing.clone(),
        text: String::new(),
    };
    if !p.tally && d.failed == 0 {
        d.failed = u32::try_from(d.failing.len()).unwrap_or(u32::MAX);
    }
    let recognized = p.tally || !p.failing.is_empty() || !p.diagnostics.is_empty();
    if !recognized {
        d.text = head_tail(output.trim_end(), max_chars);
        return Ok(d);
    }

    let mut head = String::new();
    if p.tally || !p.failing.is_empty() {
        head.push_str(&format!(
            "{} passed, {} failed, {} ignored\n",
            d.passed, d.failed, d.ignored
        ));
    }
    if !p.failing.is_empty() {
        head.push_str(&format!("failing: {}\n", p.failing.join(", ")));
    }

    let traces: Vec<(String, String)> = p
        .sections
        .iter()
        .map(|(id, body)| (id.clone(), shorten_trace(body)))
        .collect();
    let diags = if p.diagnostics.is_empty() {
        String::new()
    } else {
        format!("diagnostics:\n{}\n", p.diagnostics.join("\n"))
    };

    let full = assemble(&head, &traces, &diags);
    if chars(&full) <= max_chars {
        d.text = full.trim_end().to_owned();
        return Ok(d);
    }

    // Over budget: the head stays, the diagnostics take at most a third of what is left when
    // there are traces, and the traces share the rest evenly.
    let rest = max_chars.saturating_sub(chars(&head));
    let diag_budget = if traces.is_empty() {
        rest
    } else {
        chars(&diags).min(rest / 3)
    };
    let diags = if diags.is_empty() {
        diags
    } else {
        head_tail(&diags, diag_budget)
    };
    let mut cut = traces;
    if !cut.is_empty() {
        // Each trace also carries a `--- id\n` line.
        let labels: usize = cut.iter().map(|(id, _)| chars(id) + 6).sum();
        let left = rest.saturating_sub(chars(&diags)).saturating_sub(labels);
        let each = (left / cut.len()).max(MIN_TRACE);
        for (_, body) in &mut cut {
            *body = head_tail(body, each);
        }
    }
    let text = assemble(&head, &cut, &diags);
    d.text = head_tail(text.trim_end(), max_chars);
    Ok(d)
}

/// Each failure's captured output (`---- id stdout ----` sections), in output order, as
/// written.
pub fn failures(output: &str) -> Vec<(String, String)> {
    parse(output).sections
}

/// One test target of a cargo run to rerun: cargo's own selector for it, as printed after
/// "to rerun pass" (`-p pkg --test name`), and the ids that failed in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RerunTarget {
    pub selector: Vec<String>,
    pub tests: Vec<String>,
}

/// The most failing tests a targeted rerun takes; more is no flake.
pub const RERUN_MAX_TESTS: usize = 32;

/// The failing tests of a cargo test run grouped by target, for a rerun of just those: each
/// `Running ...` block with failures, paired in order with cargo's "to rerun pass `...`" (or
/// "N targets failed:") selectors. `None` when the output does not say exactly which tests
/// failed where: no failures, a failing doctest, a count that does not pair up, an id or
/// selector word that is not a plain name, or more than [`RERUN_MAX_TESTS`] tests.
///
/// cargo-nextest output has no `Running` blocks: there the `FAIL [..] binary test` lines name
/// target and test themselves (see [`nextest_targets`]).
pub fn rerun_targets(output: &str) -> Option<Vec<RerunTarget>> {
    // Each block: whether it is a doctest run, and its lines.
    let mut blocks: Vec<(bool, Vec<&str>)> = Vec::new();
    let mut selectors: Vec<Vec<String>> = Vec::new();
    let mut summary = false;
    for raw in output.lines() {
        let line = raw.trim_end_matches('\r');
        let t = line.trim();
        if t.starts_with("Running ") {
            blocks.push((false, Vec::new()));
            continue;
        }
        if t.starts_with("Doc-tests ") {
            blocks.push((true, Vec::new()));
            continue;
        }
        if let Some(i) = t.find("to rerun pass `") {
            let rest = &t[i + "to rerun pass `".len()..];
            selectors.push(selector(rest.strip_suffix('`')?)?);
            continue;
        }
        if t.starts_with("error: ") && t.ends_with(" targets failed:") {
            summary = true;
            continue;
        }
        if summary {
            if let Some(s) = t.strip_prefix('`').and_then(|s| s.strip_suffix('`')) {
                selectors.push(selector(s)?);
                continue;
            }
            summary = false;
        }
        if let Some((_, lines)) = blocks.last_mut() {
            lines.push(line);
        }
    }
    if blocks.iter().all(|(doc, _)| *doc) {
        let found = nextest_failures(output);
        if !found.is_empty() {
            // A failing doctest beside them stays with the full verify.
            let doc_failed = blocks
                .iter()
                .any(|(_, lines)| !parse(&lines.join("\n")).failing.is_empty());
            if doc_failed || !selectors.is_empty() {
                return None;
            }
            return nextest_targets(output, &found);
        }
    }
    let mut failing: Vec<Vec<String>> = Vec::new();
    for (doc, lines) in &blocks {
        let ids = parse(&lines.join("\n")).failing;
        if ids.is_empty() {
            continue;
        }
        if *doc {
            return None;
        }
        failing.push(ids);
    }
    if failing.is_empty() || failing.len() != selectors.len() {
        return None;
    }
    bounded(
        selectors
            .into_iter()
            .zip(failing)
            .map(|(selector, tests)| RerunTarget { selector, tests })
            .collect(),
    )
}

/// `targets`, unless they hold too many tests or an id that is not a plain name.
fn bounded(targets: Vec<RerunTarget>) -> Option<Vec<RerunTarget>> {
    let total: usize = targets.iter().map(|t| t.tests.len()).sum();
    let plain_id = |id: &String| {
        !id.starts_with('-') && !id.chars().any(|c| c.is_whitespace() || c.is_control())
    };
    let ok = total <= RERUN_MAX_TESTS && targets.iter().flat_map(|t| &t.tests).all(plain_id);
    ok.then_some(targets)
}

/// A nextest result line, `FAIL [   0.012s] binary test` (with an optional `TRY n` before the
/// status and `(n/m)` before the binary), as whether it failed, the binary id and the test.
fn nextest_result(line: &str) -> Option<(bool, &str, &str)> {
    let (head, rest) = line.trim().split_once('[')?;
    let (duration, name) = rest.split_once(']')?;
    duration.trim().strip_suffix('s')?.parse::<f64>().ok()?;
    let mut status = head.trim();
    if let Some(retry) = status.strip_prefix("TRY ") {
        status = retry.split_once(' ')?.1.trim();
    }
    let failed = ["FAIL", "TIMEOUT", "ABORT", "SIG"]
        .iter()
        .any(|s| status.contains(s));
    if !failed && !matches!(status, "PASS" | "LEAK") && !status.starts_with("FLAKY") {
        return None;
    }
    let mut name = name.trim();
    if name.starts_with('(') {
        name = name.split_once(')')?.1;
    }
    let mut words = name.split_whitespace();
    let (binary, test) = (words.next()?, words.next()?);
    words.next().is_none().then_some((failed, binary, test))
}

/// `(binary id, test)` of every test whose last nextest result is a failure, once each (nextest
/// repeats failures in its summary; a retry may pass).
fn nextest_failures(output: &str) -> Vec<(&str, &str)> {
    let mut failing: Vec<(&str, &str)> = Vec::new();
    for (failed, binary, test) in output.lines().filter_map(nextest_result) {
        let id = (binary, test);
        if !failed {
            failing.retain(|f| *f != id);
        } else if !failing.contains(&id) {
            failing.push(id);
        }
    }
    failing
}

/// The targets of nextest's `failures`: a binary id is `pkg` (the library), `pkg::name` (an
/// integration test) or `pkg::bin/name` (likewise `example/`, `bench/`). `None` when the
/// `Summary` line counts another number of failures, or an id is not readable.
fn nextest_targets(output: &str, failures: &[(&str, &str)]) -> Option<Vec<RerunTarget>> {
    if nextest_summary(output).is_some_and(|(_, failed)| failed as usize != failures.len()) {
        return None;
    }
    let mut targets: Vec<RerunTarget> = Vec::new();
    for (binary, test) in failures {
        let words = match binary.split_once("::") {
            None => format!("-p {binary} --lib"),
            Some((package, target)) => {
                let (flag, name) = match target.split_once('/') {
                    None => ("--test", target),
                    Some(("bin", name)) => ("--bin", name),
                    Some(("example", name)) => ("--example", name),
                    Some(("bench", name)) => ("--bench", name),
                    Some(_) => return None,
                };
                format!("-p {package} {flag} {name}")
            }
        };
        let selector = selector(&words)?;
        match targets.iter_mut().find(|t| t.selector == selector) {
            Some(t) => t.tests.push((*test).to_owned()),
            None => targets.push(RerunTarget {
                selector,
                tests: vec![(*test).to_owned()],
            }),
        }
    }
    bounded(targets)
}

/// A selector like `-p pkg --test name` as argv words; `None` for a doctest (`--doc`) or a word
/// that is neither a known target flag nor a plain name.
fn selector(s: &str) -> Option<Vec<String>> {
    const FLAGS: [&str; 7] = [
        "-p",
        "--package",
        "--lib",
        "--bin",
        "--test",
        "--example",
        "--bench",
    ];
    let words: Vec<String> = s.split_whitespace().map(str::to_owned).collect();
    let ok = !words.is_empty()
        && words.iter().all(|w| {
            FLAGS.contains(&w.as_str())
                || (!w.starts_with('-')
                    && w.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
        });
    ok.then_some(words)
}

/// How many tests ran and how many failed: libtest's `test result:` lines added up, else
/// cargo-nextest's `Summary [..] N tests run: P passed, F failed` line. `None` when the output
/// has neither.
pub fn run_counts(output: &str) -> Option<(u32, u32)> {
    let p = parse(output);
    if p.tally {
        return Some((p.passed.saturating_add(p.failed), p.failed));
    }
    nextest_summary(output)
}

/// `(run, failed)` of nextest's last `Summary` line.
fn nextest_summary(output: &str) -> Option<(u32, u32)> {
    let line = output
        .lines()
        .map(str::trim)
        .rfind(|t| t.starts_with("Summary ["))?;
    let (_, rest) = line.split_once(']')?;
    let (run, rest) = rest.split_once(" run:")?;
    let run = run.split_whitespace().next()?.parse::<u32>().ok()?;
    let mut failed = 0u32;
    for part in rest.split(',') {
        let mut words = part.split_whitespace();
        let (Some(n), Some(what)) = (words.next(), words.next()) else {
            continue;
        };
        let Ok(n) = n.parse::<u32>() else { continue };
        if matches!(what, "failed" | "timed") {
            failed = failed.saturating_add(n);
        }
    }
    Some((run, failed))
}

/// `s` cut to at most `max` characters: its head and tail around a marker naming the cut.
pub fn head_tail(s: &str, max: usize) -> String {
    let n = chars(s);
    if n <= max {
        return s.to_owned();
    }
    let marker = |cut: usize| format!("\n[... {cut} chars cut ...]\n");
    let room = max.saturating_sub(chars(&marker(n)));
    if room == 0 {
        return s.chars().take(max).collect();
    }
    let head = room * 2 / 5;
    let tail = room - head;
    let cut = n - head - tail;
    let mut out: String = s.chars().take(head).collect();
    out.push_str(&marker(cut));
    out.extend(s.chars().skip(n - tail));
    out
}

fn chars(s: &str) -> usize {
    s.chars().count()
}

fn assemble(head: &str, traces: &[(String, String)], diags: &str) -> String {
    let mut s = head.to_owned();
    for (id, body) in traces {
        s.push_str(&format!("--- {id}\n{body}\n"));
    }
    s.push_str(diags);
    s
}

/// A trace without its backtrace frames and the `RUST_BACKTRACE` hint.
fn shorten_trace(body: &str) -> String {
    let kept: Vec<&str> = body
        .lines()
        .filter(|l| {
            let t = l.trim_start();
            !(t == "stack backtrace:"
                || t.starts_with("note: run with `RUST_BACKTRACE")
                || t.starts_with("at ")
                || is_frame(t))
        })
        .collect();
    kept.join("\n").trim().to_owned()
}

/// `12: std::panicking::begin_panic` (a backtrace frame).
fn is_frame(t: &str) -> bool {
    let digits = t.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0 && t[digits..].starts_with(": ")
}

#[derive(Default)]
struct Parsed {
    tally: bool,
    passed: u32,
    failed: u32,
    ignored: u32,
    failing: Vec<String>,
    sections: Vec<(String, String)>,
    diagnostics: Vec<String>,
}

impl Parsed {
    fn fail(&mut self, id: &str) {
        let id = id.trim();
        if !id.is_empty() && !self.failing.iter().any(|f| f == id) {
            self.failing.push(id.to_owned());
        }
    }
}

fn parse(output: &str) -> Parsed {
    let mut p = Parsed::default();
    let mut errors: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    // The open `---- id stdout ----` section and its lines.
    let mut open: Option<(String, Vec<&str>)> = None;
    // Inside the second `failures:` block (the indented list of ids).
    let mut listing = false;
    let close = |open: &mut Option<(String, Vec<&str>)>, p: &mut Parsed| {
        if let Some((id, lines)) = open.take() {
            p.sections
                .push((id, lines.join("\n").trim_end().to_owned()));
        }
    };

    for raw in output.lines() {
        let line = raw.trim_end_matches('\r');
        let t = line.trim();
        if let Some(id) = section_header(t) {
            close(&mut open, &mut p);
            listing = false;
            p.fail(id);
            open = Some((id.to_owned(), Vec::new()));
            continue;
        }
        if t == "failures:" {
            close(&mut open, &mut p);
            listing = true;
            continue;
        }
        if let Some(rest) = t.strip_prefix("test result:") {
            close(&mut open, &mut p);
            listing = false;
            tally(rest, &mut p);
            continue;
        }
        if let Some((_, lines)) = open.as_mut() {
            lines.push(line);
            continue;
        }
        if listing {
            if line.starts_with("    ") && !t.is_empty() {
                p.fail(t);
            } else if !t.is_empty() {
                listing = false;
            }
            if listing {
                continue;
            }
        }
        if let Some(id) = t
            .strip_prefix("test ")
            .and_then(|r| r.strip_suffix(" ... FAILED"))
        {
            p.fail(id);
            continue;
        }
        match diagnostic(t) {
            Some(true) => push_unique(&mut errors, t),
            Some(false) => push_unique(&mut warnings, t),
            None => {}
        }
    }
    close(&mut open, &mut p);
    p.diagnostics = errors;
    p.diagnostics.extend(warnings);
    p
}

fn push_unique(v: &mut Vec<String>, s: &str) {
    if !v.iter().any(|x| x == s) {
        v.push(s.to_owned());
    }
}

/// `---- id stdout ----` (or `stderr`) gives `id`.
fn section_header(t: &str) -> Option<&str> {
    let inner = t.strip_prefix("---- ")?.strip_suffix(" ----")?;
    inner
        .strip_suffix(" stdout")
        .or_else(|| inner.strip_suffix(" stderr"))
        .filter(|id| !id.trim().is_empty())
}

/// Adds ` FAILED. 1 passed; 2 failed; 0 ignored; ...` to the tally.
fn tally(rest: &str, p: &mut Parsed) {
    p.tally = true;
    for part in rest.split([';', '.']) {
        let mut words = part.split_whitespace().rev();
        let (Some(what), Some(n)) = (words.next(), words.next()) else {
            continue;
        };
        let Ok(n) = n.parse::<u32>() else { continue };
        match what {
            "passed" => p.passed = p.passed.saturating_add(n),
            "failed" => p.failed = p.failed.saturating_add(n),
            "ignored" => p.ignored = p.ignored.saturating_add(n),
            _ => {}
        }
    }
}

/// `Some(true)` for an error line, `Some(false)` for a warning, of either the short format
/// (`path:line:col: error[E1]: msg`) or cargo's own (`error: could not compile`).
fn diagnostic(t: &str) -> Option<bool> {
    let level = |s: &str| {
        if s.starts_with("error:") || s.starts_with("error[") {
            Some(true)
        } else if s.starts_with("warning:") || s.starts_with("warning[") {
            Some(false)
        } else {
            None
        }
    };
    if let Some(l) = level(t) {
        // A summary like `warning: 3 warnings emitted` says nothing new.
        let noise = !l && (t.ends_with("warnings emitted") || t.ends_with("warning emitted"));
        return (!noise).then_some(l);
    }
    // `path:line:col: level...`
    let (pos, rest) = t.split_once(": ")?;
    let mut parts = pos.rsplitn(3, ':');
    let col = parts.next()?;
    let line = parts.next()?;
    let path = parts.next()?;
    let numeric = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if path.is_empty() || !numeric(col) || !numeric(line) {
        return None;
    }
    level(rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIBTEST: &str = "\
running 3 tests
test a::ok ... ok
test a::bad ... FAILED
test a::ign ... ignored

failures:

---- a::bad stdout ----
thread 'a::bad' panicked at src/lib.rs:5:9:
assertion `left == right` failed
  left: 1
 right: 2
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace


failures:
    a::bad

test result: FAILED. 1 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s
";

    #[test]
    fn libtest_failure_is_tallied_with_its_message() {
        let d = digest(LIBTEST, 2000).unwrap();
        assert_eq!((d.passed, d.failed, d.ignored), (1, 1, 1));
        assert_eq!(d.failing, vec!["a::bad"]);
        assert!(
            d.text.starts_with("1 passed, 1 failed, 1 ignored"),
            "{}",
            d.text
        );
        assert!(
            d.text.contains("--- a::bad\nthread 'a::bad' panicked"),
            "{}",
            d.text
        );
        assert!(d.text.contains("right: 2"));
        assert!(!d.text.contains("RUST_BACKTRACE"));
    }

    #[test]
    fn results_add_up_across_binaries() {
        let out = "test result: ok. 4 passed; 0 failed; 2 ignored; 0 measured\n\
                   test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured\n";
        let d = digest(out, 500).unwrap();
        assert_eq!((d.passed, d.failed, d.ignored), (7, 0, 2));
        assert!(d.failing.is_empty());
        assert_eq!(d.text, "7 passed, 0 failed, 2 ignored");
    }

    #[test]
    fn every_failing_id_is_kept_and_traces_are_cut_first() {
        let mut out = String::new();
        for i in 0..30 {
            out.push_str(&format!("test m::t{i} ... FAILED\n"));
        }
        out.push_str("\nfailures:\n\n");
        for i in 0..30 {
            out.push_str(&format!("---- m::t{i} stdout ----\npanicked: boom {i}\n"));
            for f in 0..40 {
                out.push_str(&format!(
                    "  {f}: frame::{f}\n             at src/x.rs:{f}\n"
                ));
            }
            out.push_str(&"x".repeat(500));
            out.push('\n');
        }
        out.push_str("\nfailures:\n");
        for i in 0..30 {
            out.push_str(&format!("    m::t{i}\n"));
        }
        out.push_str("\ntest result: FAILED. 0 passed; 30 failed; 0 ignored\n");
        let d = digest(&out, 3000).unwrap();
        assert_eq!(d.failing.len(), 30);
        assert_eq!(d.failed, 30);
        assert!(d.text.chars().count() <= 3000, "{}", d.text.len());
        for i in 0..30 {
            assert!(d.text.contains(&format!("m::t{i}")), "t{i}");
        }
        assert!(!d.text.contains("frame::"));
        assert!(d.text.contains("chars cut"));
    }

    #[test]
    fn short_diagnostics_put_errors_before_warnings() {
        let out = "\
   Compiling x v0.1.0
src/a.rs:3:5: warning: unused variable: `y`
src/b.rs:10:1: error[E0308]: mismatched types
error: could not compile `x` (lib) due to 1 previous error; 1 warning emitted
warning: 1 warning emitted
";
        let d = digest(out, 1000).unwrap();
        assert_eq!(d.failed, 0);
        let e = d.text.find("src/b.rs:10:1: error[E0308]").unwrap();
        let w = d.text.find("src/a.rs:3:5: warning").unwrap();
        assert!(e < w, "{}", d.text);
        assert!(d.text.contains("could not compile"));
        assert!(!d.text.contains("warning: 1 warning emitted"));
    }

    #[test]
    fn unrecognized_output_falls_back_to_head_and_tail() {
        let out: String = (0..1000).map(|i| format!("line {i}\n")).collect();
        let d = digest(&out, 400).unwrap();
        assert!(d.text.chars().count() <= 400);
        assert!(d.text.starts_with("line 0\n"));
        assert!(d.text.ends_with("line 999"));
        assert!(d.text.contains("chars cut"));
    }

    #[test]
    fn tiny_budgets_never_overflow() {
        for max in [1, 5, 30, 64] {
            let d = digest(LIBTEST, max).unwrap();
            assert!(d.text.chars().count() <= max, "{max}: {}", d.text);
            assert_eq!(d.failing, vec!["a::bad"]);
        }
        assert!(digest(LIBTEST, 0).is_err());
    }

    #[test]
    fn failures_returns_each_section() {
        let f = failures(LIBTEST);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].0, "a::bad");
        assert!(f[0].1.contains("right: 2"));
    }

    const CARGO_FAIL_FAST: &str = "\
     Running unittests src/lib.rs (target/debug/deps/thrust_core-0a1b)

running 2 tests
test a::ok ... ok
test a::bad ... FAILED

failures:

---- a::bad stdout ----
boom

failures:
    a::bad

test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out
error: test failed, to rerun pass `-p thrust-core --lib`
";

    #[test]
    fn rerun_targets_pair_blocks_with_cargo_selectors() {
        let t = rerun_targets(CARGO_FAIL_FAST).unwrap();
        assert_eq!(
            t,
            vec![RerunTarget {
                selector: vec!["-p".into(), "thrust-core".into(), "--lib".into()],
                tests: vec!["a::bad".into()],
            }]
        );

        let many = "\
     Running unittests src/lib.rs (target/debug/deps/x-1)
test m::one ... FAILED
test result: FAILED. 0 passed; 1 failed; 0 ignored
     Running tests/merge.rs (target/debug/deps/merge-2)
test result: ok. 3 passed; 0 failed; 0 ignored
     Running tests/gate.rs (target/debug/deps/gate-3)
test g::two ... FAILED
test g::three ... FAILED
test result: FAILED. 0 passed; 2 failed; 0 ignored
   Doc-tests x
test result: ok. 1 passed; 0 failed; 0 ignored
error: 2 targets failed:
    `-p x --lib`
    `-p x --test gate`
";
        let t = rerun_targets(many).unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].selector, vec!["-p", "x", "--lib"]);
        assert_eq!(t[0].tests, vec!["m::one"]);
        assert_eq!(t[1].selector, vec!["-p", "x", "--test", "gate"]);
        assert_eq!(t[1].tests, vec!["g::two", "g::three"]);
    }

    #[test]
    fn rerun_targets_refuse_what_they_cannot_pin() {
        // No selector line.
        assert_eq!(rerun_targets(LIBTEST), None);
        // A failing doctest stays with the full verify.
        let doc = "\
   Doc-tests x
test src/lib.rs - f (line 3) ... FAILED
test result: FAILED. 0 passed; 1 failed; 0 ignored
error: test failed, to rerun pass `-p x --doc`
";
        assert_eq!(rerun_targets(doc), None);
        // A selector word that is no plain name.
        let odd = CARGO_FAIL_FAST.replace("--lib`", "--lib; rm`");
        assert_eq!(rerun_targets(&odd), None);
        // More failing blocks than selectors.
        let extra = format!(
            "     Running tests/b.rs (target/debug/deps/b-1)\ntest z ... FAILED\n{CARGO_FAIL_FAST}"
        );
        assert_eq!(rerun_targets(&extra), None);
        // Nothing failed.
        assert_eq!(rerun_targets("test result: ok. 1 passed; 0 failed"), None);
    }

    fn target(selector: &[&str], tests: &[&str]) -> RerunTarget {
        let owned = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect();
        RerunTarget {
            selector: owned(selector),
            tests: owned(tests),
        }
    }

    #[test]
    fn rerun_targets_digest_nextest_failures_once_each() {
        let out = "\
        PASS [   0.001s] thrust-core digest::tests::ok
        FAIL [   0.012s] thrust-board::merge lands_twice
        FAIL [   0.004s] ( 3/45) thrust-core digest::tests::x
     Summary [   1.000s] 3 tests run: 1 passed, 2 failed, 0 skipped
        FAIL [   0.012s] thrust-board::merge lands_twice
        FAIL [   0.004s] thrust-core digest::tests::x
error: test run failed
   Doc-tests thrust_core
test result: ok. 1 passed; 0 failed; 0 ignored
";
        assert_eq!(
            rerun_targets(out).unwrap(),
            vec![
                target(&["-p", "thrust-board", "--test", "merge"], &["lands_twice"]),
                target(&["-p", "thrust-core", "--lib"], &["digest::tests::x"]),
            ]
        );
        let bin = "TRY 2 SIGSEGV [ 1.0s] xtask::bin/xtask a::b\n";
        assert_eq!(
            rerun_targets(bin).unwrap(),
            vec![target(&["-p", "xtask", "--bin", "xtask"], &["a::b"])]
        );
    }

    #[test]
    fn nextest_reruns_refuse_what_they_cannot_pin() {
        // A retry that passed leaves nothing to rerun.
        let flaky = "TRY 1 FAIL [ 0.1s] p t\nTRY 2 PASS [ 0.1s] p t\n";
        assert_eq!(rerun_targets(flaky), None);
        // The summary counts a failure no line names.
        let short = "FAIL [ 0.1s] p t\nSummary [ 1s] 3 tests run: 1 passed, 2 failed\n";
        assert_eq!(rerun_targets(short), None);
        // A doctest failed too.
        let doc = "FAIL [ 0.1s] p t\n   Doc-tests p\ntest src/lib.rs - f (line 3) ... FAILED\n";
        assert_eq!(rerun_targets(doc), None);
        assert_eq!(rerun_targets("FAIL [ 0.1s] p;rm t\n"), None);
    }

    #[test]
    fn run_counts_read_libtest_and_nextest() {
        assert_eq!(run_counts(LIBTEST), Some((2, 1)));
        assert_eq!(
            run_counts("     Summary [   0.012s] 3 tests run: 2 passed, 1 failed, 0 skipped"),
            Some((3, 1))
        );
        assert_eq!(
            run_counts("     Summary [   0.012s] 1 test run: 1 passed (1 flaky), 4 skipped"),
            Some((1, 0))
        );
        assert_eq!(run_counts("error: no such package"), None);
    }

    #[test]
    fn head_tail_respects_multibyte_chars() {
        let s = "é".repeat(500);
        let h = head_tail(&s, 100);
        assert!(h.chars().count() <= 100);
    }
}
