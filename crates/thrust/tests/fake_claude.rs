//! The fake `claude` speaks the stream-json the runner's parser reads, runs hooks from
//! `--settings`, and dumps what the runner gave it.

#[path = "common/fake_claude.rs"]
mod fake_claude;

use std::io::Write;
use std::process::{Command, Stdio};

use jiff::Timestamp;
use jiff::tz::TimeZone;
use thrust_board::runner::claude::{API_KEY_BILLING, Block, Outcome, Stream, StreamEvent};
use thrust_board::runner::limits::LimitScope;

struct Run {
    events: Vec<StreamEvent>,
    stream: Stream,
    code: Option<i32>,
}

fn run(dir: &std::path::Path, script: &str, args: &[&str]) -> Run {
    let script_path = dir.join("script.txt");
    std::fs::write(&script_path, script).unwrap();
    let mut child = Command::new(fake_claude::fake_claude())
        .args(["-p", "--output-format", "stream-json", "--verbose"])
        .args(args)
        .current_dir(dir)
        .env("FAKE_CLAUDE_SCRIPT", &script_path)
        .env("FAKE_MARKER", "seen")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"do the task")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let now: Timestamp = "2026-11-05T12:00:00Z".parse().unwrap();
    let mut stream = Stream::default();
    let events = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .filter_map(|l| stream.stdout_line_at(l, now, &TimeZone::UTC))
        .collect();
    for l in String::from_utf8(out.stderr).unwrap().lines() {
        stream.stderr_line(l);
    }
    Run {
        events,
        stream,
        code: out.status.code(),
    }
}

#[test]
fn scripted_session_parses_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let deny = format!(
        "\"{}\" --fake-hook-deny outside-scope",
        fake_claude::fake_claude().display()
    );
    let settings = serde_json::json!({"hooks": {"PreToolUse": [
        {"matcher": "Write", "hooks": [{"type": "command", "command": deny}]},
    ]}});
    let settings_path = dir.path().join("settings.json");
    std::fs::write(&settings_path, settings.to_string()).unwrap();
    let env_path = dir.path().join("env.json");
    let stdin_path = dir.path().join("stdin.txt");
    let script = format!(
        "# a normal session\ninit\ntext editing\ntool Edit {{\"file_path\":\"a.rs\"}}\n\
         tool Write {{\"file_path\":\"../b.rs\"}}\nraw not json at all\nstderr warn: x\n\
         env {}\nstdin {}\nresult success all done\n",
        env_path.display(),
        stdin_path.display()
    );
    let r = run(
        dir.path(),
        &script,
        &["--settings", settings_path.to_str().unwrap()],
    );
    assert_eq!(r.code, Some(0));
    assert!(
        matches!(&r.events[0], StreamEvent::Init { api_key_source: Some(s), .. } if s == "none")
    );
    assert!(r.events.iter().all(|e| e.abort().is_none()));
    assert_eq!(
        r.events[1],
        StreamEvent::Assistant(vec![Block::Text("editing".into())])
    );
    let results: Vec<_> = r
        .events
        .iter()
        .filter_map(|e| match e {
            StreamEvent::ToolResults(rs) => Some(rs[0].clone()),
            _ => None,
        })
        .collect();
    assert_eq!(results.len(), 2);
    assert!(!results[0].is_error, "Edit has no matching hook");
    assert!(results[1].is_error, "the deny hook ran for Write");
    assert_eq!(results[1].error_text.as_deref(), Some("outside-scope"));
    assert!(matches!(
        r.events.last(),
        Some(StreamEvent::Result {
            outcome: Outcome::Done,
            ..
        })
    ));
    assert_eq!(
        r.stream.tail.lines().collect::<Vec<_>>(),
        ["not json at all", "[stderr] warn: x"]
    );
    let env: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(env_path).unwrap()).unwrap();
    assert_eq!(env["FAKE_MARKER"], "seen");
    assert_eq!(std::fs::read_to_string(stdin_path).unwrap(), "do the task");
}

#[test]
fn api_key_source_init_asks_for_an_abort() {
    let dir = tempfile::tempdir().unwrap();
    let r = run(dir.path(), "init ANTHROPIC_API_KEY\nresult\n", &[]);
    let abort = r.events[0].abort().expect("an API-key session is killed");
    assert_eq!(abort.code, API_KEY_BILLING);
}

#[test]
fn limits_and_max_turns() {
    let dir = tempfile::tempdir().unwrap();
    let r = run(
        dir.path(),
        "init\nlimit Claude AI usage limit reached|1793000000\n",
        &[],
    );
    assert_eq!(r.code, Some(1));
    match r.events.last() {
        Some(StreamEvent::Result {
            outcome: Outcome::PlanLimit(l),
            ..
        }) => {
            assert_eq!(
                l.reset_at,
                Some(Timestamp::from_second(1_793_000_000).unwrap())
            );
            assert_eq!(l.scope, LimitScope::Provider);
        }
        other => panic!("{other:?}"),
    }

    let r = run(dir.path(), "init\nratelimit 1793000000\nexit 1\n", &[]);
    assert!(matches!(r.events.last(), Some(StreamEvent::PlanLimit(_))));

    // A limit the CLI prints outside the stream is read from the tail.
    let r = run(
        dir.path(),
        "init\nstderr You've hit your 5-hour limit · resets 4:10am (America/New_York)\nexit 1\n",
        &[],
    );
    let now: Timestamp = "2026-11-18T07:41:02Z".parse().unwrap();
    let l = r.stream.tail_plan_limit(now, &TimeZone::UTC).unwrap();
    assert_eq!(l.reset_at, Some("2026-11-18T09:10:00Z".parse().unwrap()));

    let r = run(dir.path(), "init\nresult error_max_turns\n", &[]);
    assert_eq!(r.code, Some(1));
    match r.events.last() {
        Some(StreamEvent::Result {
            outcome: Outcome::Failed { code, .. },
            ..
        }) => {
            assert_eq!(code.as_str(), "MAX_TURNS")
        }
        other => panic!("{other:?}"),
    }
}
