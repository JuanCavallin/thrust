//! `cargo xtask brief`: cargo output cut down to what a reader acts on. Compile errors, failing
//! tests with their captured output, `rustfmt` diff locations and panics are kept; `Compiling`,
//! `Running`, passing tests and warnings are dropped, and a one-line count ends it. The whole raw
//! output is saved to a log file whose path the last line names, for a closer look.
//!
//! `cargo xtask brief [--max-lines N] [--log <file|->] [-- <cargo args>]`: run `cargo <args>`
//! (default `test --workspace`) and exit with its code, or with `--log` filter saved output.
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;

/// Lines kept for one failing test or one error block before the rest is counted, not shown.
const DEFAULT_MAX_LINES: usize = 30;
/// Raw lines shown when a failing command left nothing the filter recognizes.
const TAIL_LINES: usize = 20;

pub fn run(root: &Path, args: &[String]) -> anyhow::Result<()> {
    let mut max = DEFAULT_MAX_LINES;
    let mut log: Option<String> = None;
    let mut cargo_args: Vec<String> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--max-lines" => {
                max = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .ok_or_else(|| anyhow::anyhow!("--max-lines needs a number"))?;
            }
            "--log" => {
                log = Some(
                    it.next()
                        .cloned()
                        .ok_or_else(|| anyhow::anyhow!("--log needs a file or -"))?,
                );
            }
            "--" => {
                cargo_args.extend(it.by_ref().cloned());
            }
            other => anyhow::bail!(
                "unknown argument {other}; usage: cargo xtask brief [--max-lines N] \
                 [--log <file|->] [-- <cargo args>]"
            ),
        }
    }
    if let Some(src) = log {
        let mut text = String::new();
        if src == "-" {
            std::io::stdin().read_to_string(&mut text)?;
        } else {
            text = String::from_utf8_lossy(&std::fs::read(&src)?).into_owned();
        }
        print!("{}", filter(&text, max, None).render());
        return Ok(());
    }
    if cargo_args.is_empty() {
        cargo_args = vec!["test".into(), "--workspace".into()];
    }
    let refs: Vec<&str> = cargo_args.iter().map(String::as_str).collect();
    let code = run_cargo(root, &refs, max)?;
    if code != 0 {
        std::process::exit(code);
    }
    Ok(())
}

/// Runs `cargo <args>` in `root`, prints the brief and returns cargo's exit code (1 when it had
/// none, as when killed). The raw output goes to `target/xtask-brief/<subcommand>.log`.
pub fn run_cargo(root: &Path, args: &[&str], max: usize) -> anyhow::Result<i32> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let mut child = Command::new(&cargo)
        .args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // Both pipes feed one channel so `Running <binary>` (stderr) lands before that binary's
    // test lines (stdout), the order cargo wrote them in.
    let (tx, rx) = mpsc::channel::<String>();
    let readers = [
        pipe_lines(child.stdout.take(), tx.clone()),
        pipe_lines(child.stderr.take(), tx),
    ];
    let lines: Vec<String> = rx.iter().collect();
    for r in readers {
        let _ = r.join();
    }
    let status = child.wait()?;
    let code = status.code().unwrap_or(1);
    let text = lines.join("\n");
    let log = log_path(root, args.first().copied().unwrap_or("cargo"));
    let saved = save_log(&log, &text).then_some(log.as_path());
    print!("{}", filter(&text, max, Some((code, saved))).render());
    std::io::stdout().flush()?;
    Ok(code)
}

fn pipe_lines<R: Read + Send + 'static>(
    pipe: Option<R>,
    tx: mpsc::Sender<String>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let Some(pipe) = pipe else { return };
        for line in BufReader::new(pipe).lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    })
}

fn log_path(root: &Path, sub: &str) -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target"));
    target.join("xtask-brief").join(format!("{sub}.log"))
}

/// Whether the log was written; a failure to save never hides the brief itself.
fn save_log(path: &Path, text: &str) -> bool {
    path.parent()
        .is_some_and(|d| std::fs::create_dir_all(d).is_ok())
        && std::fs::write(path, text).is_ok()
}

/// What the filter kept from one run.
#[derive(Debug, Default, PartialEq)]
pub struct Brief {
    /// Kept blocks in output order, each already capped.
    pub blocks: Vec<Vec<String>>,
    pub passed: u64,
    pub failed: u64,
    pub ignored: u64,
    /// `test name ... FAILED` names, or nextest's `binary test`, for the summary.
    pub failed_names: Vec<String>,
    /// The command's exit code and raw log, when the brief ran it.
    pub exit: Option<(i32, Option<PathBuf>)>,
    /// The last raw lines, kept only for a failed command whose blocks came out empty.
    pub tail: Vec<String>,
}

impl Brief {
    pub fn render(&self) -> String {
        let mut out = String::new();
        for b in &self.blocks {
            for l in b {
                out.push_str(l);
                out.push('\n');
            }
        }
        if !self.tail.is_empty() {
            out.push_str("(nothing recognized; last lines of output)\n");
            for l in &self.tail {
                out.push_str(l);
                out.push('\n');
            }
        }
        // A nextest run cut short names failures but has no summary to count them.
        let ok = self.failed == 0
            && self.failed_names.is_empty()
            && self.exit.as_ref().is_none_or(|(c, _)| *c == 0);
        out.push_str(if ok { "ok" } else { "FAILED" });
        // Steps that run no tests (fmt, clippy, build) get no count.
        if self.passed + self.failed + self.ignored > 0 {
            out.push_str(&format!(
                ": {} passed, {} failed, {} ignored",
                self.passed, self.failed, self.ignored
            ));
        }
        if !self.failed_names.is_empty() {
            out.push_str(&format!(" [{}]", self.failed_names.join(", ")));
        }
        if let Some((code, log)) = &self.exit {
            out.push_str(&format!(" (exit {code})"));
            if let Some(log) = log {
                out.push_str(&format!(" full log: {}", log.display()));
            }
        }
        out.push('\n');
        out
    }
}

/// Where the filter is in the output.
enum State {
    Skip,
    /// A `---- name stdout ----` section of a failing test.
    TestOutput,
    /// An `error...` block, which runs to the next blank line.
    Error,
}

/// Filters cargo output (stdout and stderr in order). `exit` is the command's code and log path
/// when the brief ran it; a failure that leaves no block keeps the last raw lines instead.
pub fn filter(text: &str, max: usize, exit: Option<(i32, Option<&Path>)>) -> Brief {
    let mut b = Brief {
        exit: exit.map(|(c, p)| (c, p.map(Path::to_path_buf))),
        ..Default::default()
    };
    let mut state = State::Skip;
    let mut binary = String::new();
    let mut cur: Vec<String> = Vec::new();
    let mut hidden = 0usize;
    let flush = |b: &mut Brief, cur: &mut Vec<String>, hidden: &mut usize| {
        if *hidden > 0 {
            cur.push(format!("  ... {hidden} more lines"));
        }
        if !cur.is_empty() {
            b.blocks.push(std::mem::take(cur));
        }
        *hidden = 0;
    };
    // Inside a nextest run libtest's own lines are captured output of a failing test, and the
    // last `Summary` line has the counts. Doctests run by libtest may follow.
    let mut in_nextest = false;
    let mut summary = None;
    for raw in text.lines() {
        let line = raw.trim_end();
        let t = line.trim_start();
        let result = nextest_result(t);
        let totals = nextest_summary(t);
        // A section ends where the next starts or at libtest's trailing summary.
        let ends_test_output = t.starts_with("---- ")
            || t == "failures:"
            || t.starts_with("test result:")
            || t.starts_with("Running ");
        match state {
            State::TestOutput if !ends_test_output => {
                if !t.is_empty() {
                    push_capped(&mut cur, &mut hidden, max, format!("  {line}"));
                }
                continue;
            }
            State::Error if !t.is_empty() && result.is_none() && totals.is_none() => {
                push_capped(&mut cur, &mut hidden, max, line.to_owned());
                continue;
            }
            State::TestOutput | State::Error => {
                flush(&mut b, &mut cur, &mut hidden);
                state = State::Skip;
            }
            State::Skip => {}
        }
        if let Some((failed, name)) = result {
            in_nextest = true;
            if !failed {
                // A retry that passed.
                b.failed_names.retain(|n| n != name);
            } else if !b.failed_names.iter().any(|n| n == name) {
                // nextest repeats its failures after the summary; one line each is enough.
                b.failed_names.push(name.to_owned());
                b.blocks.push(vec![t.to_owned()]);
            }
        } else if totals.is_some() {
            in_nextest = true;
            summary = totals;
            b.blocks.push(vec![t.to_owned()]);
        } else if t.starts_with("Doc-tests ") {
            in_nextest = false;
        } else if in_nextest && (t.starts_with("test ") || t.starts_with("test result:")) {
            // Counted by the summary.
        } else if let Some(rest) = t.strip_prefix("Running ") {
            // `Running unittests src/lib.rs (target/debug/deps/x-hash)` or `Running tests/a.rs (...)`.
            binary = rest
                .split(" (")
                .next()
                .unwrap_or(rest)
                .trim_start_matches("unittests ")
                .to_owned();
        } else if let Some(name) = t
            .strip_prefix("---- ")
            .and_then(|r| r.strip_suffix(" ----"))
        {
            let name = name
                .strip_suffix(" stdout")
                .or_else(|| name.strip_suffix(" stderr"))
                .unwrap_or(name);
            let head = if binary.is_empty() {
                format!("FAIL {name}")
            } else {
                format!("FAIL {name} ({binary})")
            };
            cur.push(head);
            state = State::TestOutput;
        } else if let Some(name) = t
            .strip_prefix("test ")
            .and_then(|r| r.strip_suffix(" ... FAILED"))
        {
            b.failed_names.push(name.to_owned());
        } else if let Some(r) = t.strip_prefix("test result:") {
            b.passed += count(r, "passed");
            b.failed += count(r, "failed");
            b.ignored += count(r, "ignored");
        } else if t.starts_with("error") || t.contains("panicked at") {
            cur.push(line.to_owned());
            state = State::Error;
        } else if t.starts_with("Diff in ") {
            // rustfmt --check: the place is enough; the diff itself is noise to a reader.
            b.blocks.push(vec![line.to_owned()]);
        }
    }
    flush(&mut b, &mut cur, &mut hidden);
    if let Some((passed, failed, skipped)) = summary {
        b.passed += passed;
        b.failed += failed;
        b.ignored += skipped;
    }
    let failed_run = b.exit.as_ref().is_some_and(|(c, _)| *c != 0);
    if failed_run && b.blocks.is_empty() {
        let lines: Vec<&str> = text.lines().collect();
        let from = lines.len().saturating_sub(TAIL_LINES);
        b.tail = lines[from..].iter().map(|l| (*l).to_owned()).collect();
    }
    b
}

fn push_capped(cur: &mut Vec<String>, hidden: &mut usize, max: usize, line: String) {
    // The block's first line is its header; `max` counts the lines after it.
    if cur.len() <= max {
        cur.push(line);
    } else {
        *hidden += 1;
    }
}

/// A cargo-nextest result line, `FAIL [   0.012s] binary test` (with an optional `TRY n` before
/// the status and `(n/m)` before the binary), as whether it failed and `binary test`.
fn nextest_result(t: &str) -> Option<(bool, &str)> {
    let (status, rest) = t.split_once('[')?;
    let (duration, name) = rest.split_once(']')?;
    duration.trim().strip_suffix('s')?.parse::<f64>().ok()?;
    let mut status = status.trim();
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
        name = name.split_once(')')?.1.trim();
    }
    (name.split_whitespace().count() == 2).then_some((failed, name))
}

/// `(passed, failed, skipped)` of a cargo-nextest `Summary [..] N tests run: ...` line; tests
/// that timed out or could not start count as failed.
fn nextest_summary(t: &str) -> Option<(u64, u64, u64)> {
    let (_, tail) = t.strip_prefix("Summary [")?.split_once(" run:")?;
    let (mut passed, mut failed, mut skipped) = (0, 0, 0);
    for part in tail.split(',') {
        let mut w = part.split_whitespace();
        let Some(n) = w.next().and_then(|n| n.parse::<u64>().ok()) else {
            continue;
        };
        match w.next() {
            Some("passed") => passed += n,
            Some("failed" | "timed" | "exec") => failed += n,
            Some("skipped") => skipped += n,
            _ => {}
        }
    }
    Some((passed, failed, skipped))
}

/// The number before `word` in a `test result:` tail, as `3 passed; 1 failed; 0 ignored`.
fn count(tail: &str, word: &str) -> u64 {
    tail.split(';')
        .filter_map(|part| {
            let mut w = part.split_whitespace();
            let n = w.find_map(|x| x.parse::<u64>().ok())?;
            (w.next() == Some(word)).then_some(n)
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAILING_TEST: &str = "   Compiling foo v0.1.0 (C:\\foo)
    Finished `test` profile [unoptimized + debuginfo] target(s) in 1.20s
     Running unittests src/lib.rs (target\\debug\\deps\\foo-1a2b)

running 3 tests
test a ... ok
test b ... FAILED
test c ... ignored

failures:

---- b stdout ----

thread 'b' panicked at src/lib.rs:10:5:
assertion `left == right` failed
  left: 1
 right: 2
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace


failures:
    b

test result: FAILED. 1 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s

error: test failed, to rerun pass `-p foo --lib`
";

    #[test]
    fn keeps_a_failing_test_and_its_output_and_drops_the_rest() {
        let b = filter(FAILING_TEST, 30, Some((101, None)));
        let out = b.render();
        assert!(out.starts_with("FAIL b (src/lib.rs)\n"), "{out}");
        assert!(out.contains("panicked at src/lib.rs:10:5"), "{out}");
        assert!(out.contains("right: 2"), "{out}");
        assert!(
            out.contains("error: test failed, to rerun pass `-p foo --lib`"),
            "{out}"
        );
        assert!(
            out.ends_with("FAILED: 1 passed, 1 failed, 1 ignored [b] (exit 101)\n"),
            "{out}"
        );
        for noise in ["Compiling", "Finished", "test a ... ok", "running 3"] {
            assert!(!out.contains(noise), "{noise} in {out}");
        }
    }

    #[test]
    fn a_passing_run_is_one_line_summed_over_binaries() {
        let text = "     Running tests/a.rs (x)\n\nrunning 2 tests\ntest a ... ok\ntest b ... ok\n\n\
                    test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n\
                    \x20    Running tests/b.rs (y)\n\ntest result: ok. 5 passed; 0 failed; 3 ignored; \
                    0 measured; 1 filtered out\n";
        let out = filter(text, 30, Some((0, None))).render();
        assert_eq!(out, "ok: 7 passed, 0 failed, 3 ignored (exit 0)\n");
    }

    #[test]
    fn keeps_nextest_fail_and_summary_lines_and_counts_from_the_summary() {
        let text = "\
        PASS [   0.001s] foo a::ok
        FAIL [   0.012s] (2/4) foo::merge lands
  stdout ───

    running 1 test
    test lands ... FAILED

    test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 3 filtered out

  stderr ───

    thread 'lands' panicked at tests/merge.rs:10:5:
    boom
        PASS [   0.002s] foo b::ok
     TIMEOUT [  60.000s] foo c::slow
------------
     Summary [  60.100s] 4 tests run: 2 passed (1 slow), 1 failed, 1 timed out, 5 skipped
        FAIL [   0.012s] (2/4) foo::merge lands
     TIMEOUT [  60.000s] foo c::slow
error: test run failed
";
        let out = filter(text, 30, Some((100, None))).render();
        assert_eq!(
            out,
            "FAIL [   0.012s] (2/4) foo::merge lands\n\
             \x20   thread 'lands' panicked at tests/merge.rs:10:5:\n\
             \x20   boom\n\
             TIMEOUT [  60.000s] foo c::slow\n\
             Summary [  60.100s] 4 tests run: 2 passed (1 slow), 1 failed, 1 timed out, 5 skipped\n\
             error: test run failed\n\
             FAILED: 2 passed, 2 failed, 5 ignored [foo::merge lands, foo c::slow] (exit 100)\n"
        );
    }

    #[test]
    fn nextest_retries_doctests_and_a_missing_summary() {
        let text = "TRY 1 FAIL [ 0.1s] p t\nTRY 2 PASS [ 0.1s] p t\n\
                    Summary [ 0.2s] 1 test run: 1 passed (1 flaky), 0 skipped\n\
                    Doc-tests p\ntest result: ok. 2 passed; 0 failed; 1 ignored\n";
        let out = filter(text, 30, None).render();
        assert!(
            out.ends_with("\nok: 3 passed, 0 failed, 1 ignored\n"),
            "{out}"
        );
        let out = filter("FAIL [ 0.1s] p t\n", 30, None).render();
        assert_eq!(out, "FAIL [ 0.1s] p t\nFAILED [p t]\n");
    }

    #[test]
    fn keeps_compile_errors_to_the_blank_line_and_drops_warnings() {
        let text = "warning: unused variable: `x`\n --> src/a.rs:1:5\n\n\
                    error[E0308]: mismatched types\n --> src/lib.rs:3:5\n  |\n3 |     1u8\n\n\
                    error: could not compile `foo` (lib) due to 1 previous error\n";
        let out = filter(text, 30, Some((101, None))).render();
        assert!(
            out.starts_with("error[E0308]: mismatched types\n --> src/lib.rs:3:5\n"),
            "{out}"
        );
        assert!(out.contains("error: could not compile"), "{out}");
        assert!(!out.contains("unused variable"), "{out}");
    }

    #[test]
    fn caps_long_sections_and_counts_what_it_hid() {
        let mut text = String::from("---- t stdout ----\n");
        for i in 0..50 {
            text.push_str(&format!("line {i}\n"));
        }
        text.push_str("\nfailures:\n");
        let b = filter(&text, 5, None);
        assert_eq!(b.blocks[0].len(), 1 + 5 + 1);
        assert_eq!(b.blocks[0][6], "  ... 45 more lines");
    }

    #[test]
    fn rustfmt_keeps_only_the_diff_locations() {
        let text = "Diff in C:\\r\\src\\a.rs:12:\n-    let a=1;\n+    let a = 1;\n";
        let out = filter(text, 30, Some((1, None))).render();
        assert_eq!(out, "Diff in C:\\r\\src\\a.rs:12:\nFAILED (exit 1)\n");
    }

    #[test]
    fn an_unrecognized_failure_shows_the_tail_and_the_log() {
        let text = "something odd\nand it died\n";
        let log = Path::new("target/xtask-brief/test.log");
        let out = filter(text, 30, Some((3, Some(log)))).render();
        assert!(
            out.contains(
                "(nothing recognized; last lines of output)\nsomething odd\nand it died\n"
            )
        );
        assert!(out.contains("(exit 3) full log: target"), "{out}");
    }
}
