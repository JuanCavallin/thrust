//! The fake `claude` speaks the stream-json the runner's parser reads, runs hooks from
//! `--settings`, and dumps what the runner gave it.

#[path = "common/fake_claude.rs"]
mod fake_claude;

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde_json::{Value, json};
use thrust_board::runner::claude::{API_KEY_BILLING, Block, Outcome, Stream, StreamEvent};
use thrust_board::runner::limits::LimitScope;
use thrust_board::runner::spawn::{self, End, SessionConfig};
use thrust_board::service::Task;
use thrust_core::plan::PlannedTask;
use thrust_core::state::TaskStatus;
use thrust_store::{OpenMode, Store};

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

/// A board DB, the fake's script and argv log, for sessions started with `spawn::claude_session`.
struct Sessions {
    dir: tempfile::TempDir,
    db: PathBuf,
    store: Store,
}

impl Sessions {
    fn new() -> Sessions {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("board.sqlite");
        let store = Store::open(&db, OpenMode::ReadWrite).unwrap();
        std::fs::write(dir.path().join("script.txt"), "init\nresult\n").unwrap();
        Sessions { dir, db, store }
    }

    /// The session config; `help_env` sets the fake's `--help` variables.
    fn config(&self, help_env: &[(&str, &str)]) -> SessionConfig {
        let mut env: Vec<(std::ffi::OsString, std::ffi::OsString)> = vec![
            ("FAKE_CLAUDE_SCRIPT".into(), self.path("script.txt").into()),
            (
                "FAKE_CLAUDE_ARGV_LOG".into(),
                self.path("argv.jsonl").into(),
            ),
        ];
        env.extend(help_env.iter().map(|(k, v)| ((*k).into(), (*v).into())));
        SessionConfig {
            claude: fake_claude::fake_claude().into(),
            thrust: PathBuf::from(env!("CARGO_BIN_EXE_thrust")),
            db: self.db.clone(),
            turn_cap: None,
            timeout: Duration::from_secs(60),
            env,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Starts a session on a task whose plan carries `extra`, runs it to its end, and returns
    /// the end and the warnings it started with.
    fn session(&self, cfg: &SessionConfig, sid: &str, extra: Value) -> (End, Vec<String>) {
        let mut s = spawn::claude_session(cfg, &task(extra), self.dir.path(), sid, "").unwrap();
        let warnings = s.warnings.iter().map(|w| w.option.to_owned()).collect();
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(end) = s.poll() {
                return (end, warnings);
            }
            assert!(Instant::now() < deadline, "session {sid} never ended");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Every argv the fake received, in order.
    fn argvs(&self) -> Vec<Vec<String>> {
        std::fs::read_to_string(self.path("argv.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    /// The argv of the session `sid`.
    fn session_argv(&self, sid: &str) -> Vec<String> {
        self.argvs()
            .into_iter()
            .find(|a| a.iter().any(|x| x == sid))
            .unwrap_or_else(|| panic!("no session {sid} in {:?}", self.argvs()))
    }

    fn help_probes(&self) -> usize {
        self.argvs()
            .iter()
            .filter(|a| a.iter().any(|x| x == "--help"))
            .count()
    }

    /// `(type, task, session, data)` of the board's events.
    fn events(&self) -> Vec<(String, Option<String>, Option<String>, Value)> {
        self.store
            .read(|c| {
                let mut st = c.prepare(
                    "SELECT type, task_id, session_id, data_json FROM events ORDER BY seq",
                )?;
                let rows = st
                    .query_map([], |r| {
                        let data: String = r.get(3)?;
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            serde_json::from_str(&data).unwrap(),
                        ))
                    })?
                    .collect::<Result<_, _>>()?;
                Ok(rows)
            })
            .unwrap()
    }
}

fn task(extra: Value) -> Task {
    let plan = PlannedTask {
        key: "opts".into(),
        title: "Task opts".into(),
        acceptance: "do opts".into(),
        write_scope: vec!["src/**".into()],
        depends_on_keys: vec![],
        workflow_id: "default".into(),
        criteria: None,
        extra: extra.as_object().unwrap().clone(),
    };
    Task {
        id: "t_opts".into(),
        board_id: "b_opts".into(),
        key: plan.key.clone(),
        title: plan.title.clone(),
        acceptance: plan.acceptance.clone(),
        write_scope: plan.write_scope.clone(),
        depends_on: vec![],
        status: TaskStatus::Running,
        reason: None,
        claimed_by: None,
        agent_label: None,
        lease_expires_at: None,
        note: None,
        plan: Some(plan),
        review_worktree: None,
        review_branch: None,
        review_head: None,
        created_at: String::new(),
        updated_at: String::new(),
        running_with: None,
        display_status: None,
        created_by: Default::default(),
        executor: Default::default(),
        claim_token: None,
    }
}

/// `flag value` appear next to each other in `argv`.
fn has_pair(argv: &[String], flag: &str, value: &str) -> bool {
    argv.windows(2).any(|w| w[0] == flag && w[1] == value)
}

/// C1: the plan's agent and effort reach the fake as `--agent` / `--effort`, its `--help` read
/// once for every session of the run (the isolation flags need it even without options).
#[test]
fn task_options_reach_the_fake_claude() {
    let s = Sessions::new();
    let cfg = s.config(&[]);
    let (end, warnings) = s.session(&cfg, "s-none", json!({}));
    assert_eq!(end, End::Done);
    assert!(warnings.is_empty());
    assert_eq!(s.help_probes(), 1, "isolation flags read help once");
    let argv = s.session_argv("s-none");
    assert!(!argv.iter().any(|a| a == "--agent" || a == "--effort"));

    let opts = json!({"effort": "high", "agent": "impl", "skills": []});
    for sid in ["s-1", "s-2"] {
        let (end, warnings) = s.session(&cfg, sid, opts.clone());
        assert_eq!(end, End::Done);
        assert!(warnings.is_empty(), "{warnings:?}");
        let argv = s.session_argv(sid);
        assert!(has_pair(&argv, "--agent", "impl"), "{argv:?}");
        assert!(has_pair(&argv, "--effort", "high"), "{argv:?}");
        assert_eq!(argv[0], "-p", "options follow the fixed flags: {argv:?}");
    }
    assert_eq!(s.help_probes(), 1, "help is read once per run");
    assert!(s.events().is_empty(), "nothing skipped, nothing recorded");
}

/// C2: an option the installed claude does not list is skipped with a run warning (on the
/// session and as a board event) and the session still starts; so is every option when
/// `--help` cannot be read.
#[test]
fn unsupported_option_becomes_a_run_warning() {
    let s = Sessions::new();
    let cfg = s.config(&[("FAKE_CLAUDE_HELP_OMIT", "--effort")]);
    let opts = json!({"effort": "max", "agent": "impl", "skills": ["tdd"]});
    let (end, warnings) = s.session(&cfg, "s-old", opts.clone());
    assert_eq!(end, End::Done, "the session still starts and runs");
    assert_eq!(warnings, ["effort", "skills"]);
    let argv = s.session_argv("s-old");
    assert!(has_pair(&argv, "--agent", "impl"), "{argv:?}");
    assert!(
        !argv
            .iter()
            .any(|a| a == "--effort" || a == "max" || a == "tdd")
    );

    let events = s.events();
    assert_eq!(events.len(), 2, "{events:?}");
    for ((ty, task, sid, data), option) in events.iter().zip(["effort", "skills"]) {
        assert_eq!(ty, "observed");
        assert_eq!(task.as_deref(), Some("t_opts"));
        assert_eq!(sid.as_deref(), Some("s-old"));
        assert_eq!(data["action"], "run-warning");
        assert_eq!(data["option"], option);
    }
    assert_eq!(
        events[0].3["warning"],
        "task option effort skipped: the installed claude has no --effort flag"
    );

    // A claude whose --help fails: nothing passed, everything warned, the session starts.
    let broken = s.config(&[("FAKE_CLAUDE_HELP_EXIT", "2")]);
    let (end, warnings) = s.session(&broken, "s-broken", opts);
    assert_eq!(end, End::Done);
    assert_eq!(warnings, ["agent", "effort", "skills"]);
    let argv = s.session_argv("s-broken");
    assert!(!argv.iter().any(|a| a == "--agent" || a == "--effort"));
    assert_eq!(s.events().len(), 5);
}

#[test]
fn unsafe_plan_values_never_reach_argv() {
    let s = Sessions::new();
    let cfg = s.config(&[]);
    let evil = "--dangerously-skip-permissions";
    let (end, warnings) = s.session(
        &cfg,
        "s-evil",
        json!({"agent": evil, "effort": "ultra", "skills": ["a;b"]}),
    );
    assert_eq!(end, End::Done);
    assert_eq!(warnings, ["effort", "agent", "skills"]);
    let argv = s.session_argv("s-evil");
    assert!(
        !argv
            .iter()
            .any(|a| a == evil || a == "--agent" || a == "--effort")
    );
    let text = serde_json::to_string(&s.events()).unwrap();
    assert!(!text.contains(evil) && !text.contains("ultra") && !text.contains("a;b"));
}

#[test]
fn fake_help_lists_the_option_flags_unless_omitted() {
    let help = |omit: &str| {
        let out = Command::new(fake_claude::fake_claude())
            .arg("--help")
            .env("FAKE_CLAUDE_HELP_OMIT", omit)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let full = help("");
    assert!(full.contains("  --agent <agent>") && full.contains("  --effort <level>"));
    assert!(full.contains("(low, medium, high, xhigh, max)"));
    let bare = help("--agent, --effort");
    assert!(
        !bare.contains("--agent") && !bare.contains("--effort"),
        "{bare}"
    );
    assert!(bare.contains("--settings"));
}
