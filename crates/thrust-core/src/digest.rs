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

    #[test]
    fn head_tail_respects_multibyte_chars() {
        let s = "é".repeat(500);
        let h = head_tail(&s, 100);
        assert!(h.chars().count() <= 100);
    }
}
