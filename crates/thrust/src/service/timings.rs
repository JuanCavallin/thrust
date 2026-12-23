//! Per-test timings from the merge gate: after each gate step the runner hands its output here,
//! and the tests it can read land in `test_results` (schema v11) for flake and slow-test
//! reports.
//!
//! Nextest lines (`PASS [   0.012s] binary test::name`) give an outcome and a duration; without
//! any, libtest lines (`test name ... ok`) give an outcome only. Output of `cargo xtask ci` also
//! carries `xtask ci: step <fmt|clippy|build|test> <ok|failed> <ms>ms` lines, which become
//! separate `gate_steps` rows.

use thrust_store::rusqlite;

use super::{Result, Service};

/// One test read from gate output: its id, `pass`, `fail` or `skip`, and its duration.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Seen {
    id: String,
    outcome: &'static str,
    ms: Option<u64>,
}

/// A nextest result line: `PASS [   0.012s] binary test::name` (also `FAIL`, `TIMEOUT`, `SIGSEGV`
/// and so on, with an optional `TRY n ` prefix).
fn nextest_line(line: &str) -> Option<Seen> {
    let line = line.trim();
    let (head, rest) = line.split_once('[')?;
    let (dur, name) = rest.split_once(']')?;
    let secs: f64 = dur.trim().strip_suffix('s')?.trim().parse().ok()?;
    let status = head.split_whitespace().last()?;
    let outcome = match status {
        "PASS" | "LEAK" | "FLAKY" => "pass",
        "SKIP" => "skip",
        s if s.len() >= 4
            && s.chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) =>
        {
            "fail"
        }
        _ => return None,
    };
    let id = name.trim();
    if id.is_empty() {
        return None;
    }
    let ms = (secs.is_finite() && secs >= 0.0).then(|| (secs * 1000.0).round() as u64);
    Some(Seen {
        id: id.to_owned(),
        outcome,
        ms,
    })
}

/// A libtest result line: `test a::b ... ok`.
fn libtest_line(line: &str) -> Option<Seen> {
    let rest = line.trim().strip_prefix("test ")?;
    let (name, status) = rest.rsplit_once(" ... ")?;
    let outcome = match status.split_whitespace().next()? {
        "ok" => "pass",
        "FAILED" => "fail",
        "ignored" => "skip",
        _ => return None,
    };
    Some(Seen {
        id: name.trim().to_owned(),
        outcome,
        ms: None,
    })
}

/// The tests in `output`: nextest lines when there are any, otherwise libtest lines.
fn parse_tests(output: &str) -> Vec<Seen> {
    let mut seen: Vec<Seen> = output.lines().filter_map(nextest_line).collect();
    if seen.is_empty() {
        seen = output.lines().filter_map(libtest_line).collect();
    }
    // A test reported twice (a retry) keeps its last line.
    let mut out: Vec<Seen> = Vec::new();
    for s in seen {
        match out.iter_mut().find(|o| o.id == s.id) {
            Some(o) => *o = s,
            None => out.push(s),
        }
    }
    out
}

/// A `cargo xtask ci` step timing line: `xtask ci: step clippy ok 1234ms`.
fn step_line(line: &str) -> Option<(&'static str, bool, u64)> {
    let mut w = line
        .trim()
        .strip_prefix("xtask ci: step ")?
        .split_whitespace();
    let name = match w.next()? {
        "fmt" => "fmt",
        "clippy" => "clippy",
        "build" => "build",
        "test" => "test",
        _ => return None,
    };
    let ok = match w.next()? {
        "ok" => true,
        "failed" => false,
        _ => return None,
    };
    let ms = w.next()?.strip_suffix("ms")?.parse().ok()?;
    Some((name, ok, ms))
}

/// Records the tests in one gate step's `output` for `merge_item`. Recording is advisory: the
/// gate never fails because of it.
pub fn record_gate_output(
    svc: &Service<'_>,
    merge_item: &str,
    step: &str,
    output: &str,
    duration_ms: u64,
    exit: i32,
) -> Result<()> {
    let _ = (step, duration_ms, exit);
    let tests = parse_tests(output);
    let steps: Vec<_> = output.lines().filter_map(step_line).collect();
    if tests.is_empty() && steps.is_empty() {
        return Ok(());
    }
    svc.tx(|tx| {
        let item: Option<(String, i64)> = tx
            .query_row(
                "SELECT task_id, attempt FROM merge_items WHERE id = ?1",
                [merge_item],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok();
        let Some((task_id, attempt)) = item else {
            return Ok(());
        };
        let at = tx.now();
        for t in &tests {
            tx.execute(
                "INSERT INTO test_results
                   (merge_item, task_id, test_id, outcome, attempt, duration_ms, recorded_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                rusqlite::params![
                    merge_item,
                    task_id,
                    t.id,
                    t.outcome,
                    attempt,
                    t.ms.map(|m| i64::try_from(m).unwrap_or(i64::MAX)),
                    at
                ],
            )?;
        }
        for (name, ok, ms) in &steps {
            tx.execute(
                "INSERT INTO gate_steps (item_id, step, ok, ms, cached, detail, at)
                 VALUES (?1, ?2, ?3, ?4, 0, NULL, ?5)",
                rusqlite::params![
                    merge_item,
                    name,
                    ok,
                    i64::try_from(*ms).unwrap_or(i64::MAX),
                    at
                ],
            )?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nextest_lines_carry_durations() {
        let s = nextest_line("        PASS [   0.012s] thrust-core outcome::tests::a").unwrap();
        assert_eq!(
            (s.id.as_str(), s.outcome, s.ms),
            ("thrust-core outcome::tests::a", "pass", Some(12))
        );
        let f = nextest_line("        FAIL [   1.500s] c t::b").unwrap();
        assert_eq!((f.outcome, f.ms), ("fail", Some(1500)));
        assert!(nextest_line("Starting 3 tests [ 0.1s]").is_none());
    }

    #[test]
    fn libtest_is_the_fallback_without_durations() {
        let t = parse_tests("test a::b ... ok\ntest a::c ... FAILED\ntest a::d ... ignored\n");
        let got: Vec<_> = t.iter().map(|s| (s.id.as_str(), s.outcome, s.ms)).collect();
        assert_eq!(
            got,
            [
                ("a::b", "pass", None),
                ("a::c", "fail", None),
                ("a::d", "skip", None)
            ]
        );
    }

    #[test]
    fn step_lines_parse() {
        assert_eq!(
            step_line("xtask ci: step clippy failed 42ms"),
            Some(("clippy", false, 42))
        );
        assert_eq!(
            step_line("xtask ci: step build ok 1234ms"),
            Some(("build", true, 1234))
        );
        assert_eq!(step_line("xtask ci: cargo fmt --all"), None);
    }
}
