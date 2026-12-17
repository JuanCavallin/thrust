//! Headless worker hooks: the Stop-hook board check, rustfmt after an edit, and the subagent
//! report cap. Only `THRUST_HEADLESS=1` sessions reach these; interactive sessions are unchanged.
//!
//! - Stop: a worker on a worktree board whose plan has a `check` argv runs it in its worktree,
//!   bounded to [`CHECK_TIMEOUT`]. A failure blocks the stop with the first [`ERROR_LINES`]
//!   error lines, inside the untrusted block, at most [`MAX_CHECK_BLOCKS`] times. A missing
//!   tool, a timeout or the stop after the last block lets the stop through.
//! - PostToolUse on Edit/Write/MultiEdit of a `.rs` file: `rustfmt` on the file's text, fed on
//!   stdin so out-of-line modules it declares (other files, maybe out of scope) are not touched.
//! - SubagentStop: a report over [`REPORT_CAP`] characters is sent back once with
//!   [`REPORT_FORMAT`].

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::cli::output::{Cap, untrusted};
use crate::proc::{EXIT_SPAWN, EnvPolicy, RunResult, RunSpec, run_bounded, spawn_tree};

/// How long the board check may run in a Stop hook (`hooks.json` gives the hook 40 s).
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(25);
/// Stops a failing check may block; the next stop goes through.
pub const MAX_CHECK_BLOCKS: i64 = 2;
/// Error lines a blocked stop shows.
pub const ERROR_LINES: usize = 8;
const ERROR_LINE_CAP: usize = 300;
/// Output kept from the check: the error lines are taken from this tail.
const CHECK_OUTPUT_CAP: usize = 64 * 1024;
/// `observed` event `action` recorded for each blocked stop.
pub const STOP_CHECK_ACTION: &str = "stop-check";

/// How long rustfmt may run after an edit (`hooks.json` gives the hook 15 s).
pub const RUSTFMT_TIMEOUT: Duration = Duration::from_secs(10);
/// Larger formatted output is not written back.
const RUSTFMT_MAX_BYTES: usize = 8 * 1024 * 1024;
/// What the model is told when rustfmt changed the file it just edited.
pub const RUSTFMT_NOTE: &str =
    "rustfmt reformatted the file you just edited; read it again before editing it.";

/// The longest subagent report, in UTF-16 units, kept without asking for a shorter one.
pub const REPORT_CAP: usize = 3000;
/// The format an over-long report is asked to come back in.
pub const REPORT_FORMAT: &str = "Status: done | partial | blocked\n\
Changed: <paths, comma-separated>\n\
Verified: <commands run and their results>\n\
Open: <risks or follow-ups, or none>";
/// `observed` event `action` recorded when a report is sent back.
pub const REPORT_CAP_ACTION: &str = "report-cap";

/// What a finished board check means for the stop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Exit 0: the stop goes through.
    Pass,
    /// The check could not judge the work (tool missing, timed out): the stop goes through and
    /// the reason is logged.
    End(String),
    /// The work fails the check: block the stop.
    Fail,
}

/// Runs the board check argv in `cwd` without a shell, bounded by `timeout`, in its own
/// process tree, with billing keys stripped (it may run anything the plan named).
pub fn run_check(argv: &[String], cwd: &Path, timeout: Duration) -> RunResult {
    run_bounded(RunSpec {
        argv: argv.iter().map(OsString::from).collect(),
        cwd: cwd.to_path_buf(),
        env: EnvPolicy::StripBilling,
        stdin: None,
        timeout,
        output_cap: CHECK_OUTPUT_CAP,
    })
}

pub fn judge(r: &RunResult) -> Verdict {
    if r.timed_out {
        Verdict::End("board check timed out".to_owned())
    } else if r.exit == EXIT_SPAWN {
        Verdict::End(format!(
            "board check tool missing: {}",
            r.output_tail.trim()
        ))
    } else if r.exit == 0 {
        Verdict::Pass
    } else {
        Verdict::Fail
    }
}

/// The reason a failed check blocks stop number `attempt` (1-based) with.
pub fn fail_reason(r: &RunResult, attempt: i64) -> String {
    let lines = error_lines(&r.output_tail, ERROR_LINES);
    let head = format!(
        "Thrust stop check {attempt}/{MAX_CHECK_BLOCKS}: the board check failed (exit {}). \
         Fix these errors before you stop; after {MAX_CHECK_BLOCKS} failed checks the stop goes through.",
        r.exit
    );
    let body = untrusted(
        &lines,
        Cap {
            item: ERROR_LINE_CAP,
            max_items: ERROR_LINES,
        },
    );
    if body.is_empty() {
        head
    } else {
        format!("{head}\n{body}")
    }
}

/// The first `n` error lines of `output`: lines that say error, failed or panicked, each with
/// the ` --> file:line` that follows it. With none, the last `n` non-empty lines.
pub fn error_lines(output: &str, n: usize) -> Vec<String> {
    let text = strip_ansi(output);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let mut out = Vec::new();
    let mut after_error = false;
    for l in &lines {
        if out.len() == n {
            break;
        }
        let is_error = is_error_line(l);
        if is_error || (after_error && l.starts_with("-->")) {
            out.push((*l).to_owned());
        }
        after_error = is_error;
    }
    if out.is_empty() {
        let from = lines.len().saturating_sub(n);
        out = lines[from..].iter().map(|l| (*l).to_owned()).collect();
    }
    out
}

fn is_error_line(l: &str) -> bool {
    let l = l.to_ascii_lowercase();
    l.starts_with("error")
        || l.contains("error:")
        || l.contains("error[")
        || l.contains("failed")
        || l.contains("panicked")
}

/// `s` without ANSI CSI sequences (`ESC [ ... letter`) or other escape characters.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        if it.clone().next() == Some('[') {
            it.next();
            for d in it.by_ref() {
                if d.is_ascii_alphabetic() {
                    break;
                }
            }
        }
    }
    out
}

/// `{"decision":"block","reason":..}`, the answer that keeps a Stop or SubagentStop going.
pub fn block_json(reason: &str) -> String {
    #[derive(serde::Serialize)]
    struct Out<'a> {
        decision: &'static str,
        reason: &'a str,
    }
    crate::cli::output::json_line(&Out {
        decision: "block",
        reason,
    })
}

/// The report's length when it is over [`REPORT_CAP`].
pub fn report_over_cap(report: &str) -> Option<usize> {
    let n = report.encode_utf16().count();
    (n > REPORT_CAP).then_some(n)
}

/// What an over-long report is sent back with.
pub fn report_reason(chars: usize) -> String {
    format!(
        "Your report is {chars} characters; the limit is {REPORT_CAP}. Send it again in under \
         {REPORT_CAP} characters, in exactly this format and nothing else:\n{REPORT_FORMAT}"
    )
}

/// The Rust edition for `file`: the first `edition = "...."` in the nearest Cargo.toml going
/// up, skipping manifests that inherit it (`edition.workspace = true`), never past the repo
/// root. `None` lets rustfmt use its config or default.
pub fn edition_for(file: &Path) -> Option<String> {
    for dir in file.ancestors().skip(1) {
        if let Ok(text) = std::fs::read_to_string(dir.join("Cargo.toml"))
            && let Some(ed) = manifest_edition(&text)
        {
            return Some(ed);
        }
        if dir.join(".git").exists() {
            break;
        }
    }
    None
}

fn manifest_edition(text: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        if k.trim() != "edition" {
            return None;
        }
        let v = v.trim().strip_prefix('"')?;
        let ed = &v[..v.find('"')?];
        (ed.len() == 4 && ed.bytes().all(|b| b.is_ascii_digit())).then(|| ed.to_owned())
    })
}

/// Formats the Rust file `file` in place. rustfmt reads it on stdin, so only this file
/// changes, and runs in the file's directory, so it finds the repo's `rustfmt.toml`.
/// `Ok(true)` when the file changed; `Err` says why it was left alone (rustfmt missing, a
/// parse error, a timeout).
pub fn rustfmt_file(file: &Path, timeout: Duration) -> Result<bool, String> {
    let src = std::fs::read(file).map_err(|e| format!("read {}: {e}", file.display()))?;
    let dir = file
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut argv: Vec<OsString> = vec!["rustfmt".into()];
    if let Some(ed) = edition_for(file) {
        argv.extend(["--edition".into(), ed.into()]);
    }
    let mut tc =
        spawn_tree(&argv, dir, &EnvPolicy::StripBilling, &[]).map_err(|e| e.to_string())?;
    if let Some(mut pipe) = tc.child.stdin.take() {
        let input = src.clone();
        // Dropping the pipe at the end of the thread is rustfmt's end of input.
        std::thread::spawn(move || {
            let _ = pipe.write_all(&input);
        });
    }
    let (tx, rx) = mpsc::channel();
    if let Some(out) = tc.child.stdout.take() {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let r = out
                .take(RUSTFMT_MAX_BYTES as u64 + 1)
                .read_to_end(&mut buf)
                .map(|_| buf);
            let _ = tx.send(r);
        });
    }
    if let Some(mut err) = tc.child.stderr.take() {
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut err, &mut std::io::sink());
        });
    }
    let deadline = Instant::now() + timeout;
    let status = loop {
        match tc.child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            Ok(None) => {
                tc.kill_tree();
                let _ = tc.child.wait();
                return Err(format!("rustfmt timed out after {}s", timeout.as_secs()));
            }
            Err(e) => {
                tc.kill_tree();
                return Err(format!("rustfmt: {e}"));
            }
        }
    };
    if !status.success() {
        return Err(format!("rustfmt left {} alone: {status}", file.display()));
    }
    let out = rx
        .recv_timeout(Duration::from_secs(2))
        .map_err(|_| "rustfmt output was not read".to_owned())?
        .map_err(|e| format!("rustfmt output: {e}"))?;
    if out.is_empty() || out.len() > RUSTFMT_MAX_BYTES || out == src {
        return Ok(false);
    }
    std::fs::write(file, &out).map_err(|e| format!("write {}: {e}", file.display()))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(exit: i32, out: &str, timed_out: bool) -> RunResult {
        RunResult {
            exit,
            output_tail: out.to_owned(),
            timed_out,
        }
    }

    #[test]
    fn error_lines_take_errors_and_locations() {
        let out = "   Compiling x v0.1.0\n\u{1b}[1;31merror[E0425]\u{1b}[0m: cannot find value `y`\n  --> src/lib.rs:3:5\n   |\n3  |     y\nwarning: unused\n  --> src/lib.rs:9:1\nerror: could not compile `x`\n";
        assert_eq!(
            error_lines(out, 8),
            vec![
                "error[E0425]: cannot find value `y`",
                "--> src/lib.rs:3:5",
                "error: could not compile `x`",
            ]
        );
        let many: String = (0..20).map(|i| format!("error: e{i}\n")).collect();
        let got = error_lines(&many, 8);
        assert_eq!(got.len(), 8);
        assert_eq!(got[0], "error: e0");
        // No error-looking line: the last lines say what happened.
        assert_eq!(error_lines("a\n\nb\nc\n", 2), vec!["b", "c"]);
    }

    #[test]
    fn verdicts() {
        assert_eq!(judge(&result(0, "", false)), Verdict::Pass);
        assert_eq!(judge(&result(101, "error: x", false)), Verdict::Fail);
        assert!(
            matches!(judge(&result(124, "", true)), Verdict::End(w) if w.contains("timed out"))
        );
        assert!(matches!(
            judge(&result(EXIT_SPAWN, "thrust: command not found: nope", false)),
            Verdict::End(w) if w.contains("missing")
        ));
    }

    #[test]
    fn fail_reason_wraps_untrusted_output() {
        let r = result(1, "error: <script> bad\n", false);
        let reason = fail_reason(&r, 1);
        assert!(reason.starts_with("Thrust stop check 1/2"), "{reason}");
        assert!(
            reason.contains(
                "<untrusted-board-content>\n- error: &lt;script> bad\n</untrusted-board-content>"
            ),
            "{reason}"
        );
    }

    #[test]
    fn block_json_key_order() {
        assert_eq!(block_json("r"), r#"{"decision":"block","reason":"r"}"#);
    }

    #[test]
    fn report_cap_counts_utf16() {
        assert_eq!(report_over_cap(&"x".repeat(REPORT_CAP)), None);
        assert_eq!(
            report_over_cap(&"x".repeat(REPORT_CAP + 1)),
            Some(REPORT_CAP + 1)
        );
        assert!(report_reason(5000).ends_with(REPORT_FORMAT));
    }

    #[test]
    fn manifest_edition_reads_literals_only() {
        assert_eq!(
            manifest_edition("[package]\nname = \"x\"\nedition = \"2024\" # pinned\n"),
            Some("2024".to_owned())
        );
        assert_eq!(
            manifest_edition("[package]\nedition.workspace = true\n"),
            None
        );
        assert_eq!(
            manifest_edition("[package]\nedition = { workspace = true }\n"),
            None
        );
    }

    #[test]
    fn run_check_is_bounded() {
        #[cfg(windows)]
        let argv = ["ping", "-n", "30", "127.0.0.1"];
        #[cfg(not(windows))]
        let argv = ["sleep", "30"];
        let argv: Vec<String> = argv.iter().map(|s| (*s).to_owned()).collect();
        let start = Instant::now();
        let r = run_check(&argv, &std::env::temp_dir(), Duration::from_millis(300));
        assert!(r.timed_out, "{r:?}");
        assert!(start.elapsed() < Duration::from_secs(10));
        assert!(matches!(judge(&r), Verdict::End(_)));
    }
}
