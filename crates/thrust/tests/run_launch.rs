//! A worker's launch: the plugin, no web tools, its tier's model and fallback, the searcher
//! subagent, and a private temp dir and port block per attempt, on start and on resume.

#[path = "common/fake_claude.rs"]
mod fake_claude;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use thrust_board::runner::claude::{CliSupport, DISALLOWED_TOOLS};
use thrust_board::runner::spawn::{self, End, PORT_BLOCK, Session, SessionConfig};
use thrust_board::service::Task;
use thrust_core::plan::PlannedTask;
use thrust_core::state::TaskStatus;
use thrust_store::{OpenMode, Store};

/// A `claude --help` that lists every launch flag.
const FULL_HELP: &str = "Options:
  --agent <agent>                       Agent for the current session
  --agents <json>                       JSON object defining custom agents
  --disallowedTools, --disallowed-tools <tools...>
      Comma or space-separated list of tool names to deny
  --fallback-model <model>              Enable automatic fallback to the specified model
  --model <model>                       Model for the current session
  --plugin-dir <paths...>               Load plugins from directories for this session only
  --strict-mcp-config                   Only use MCP servers from --mcp-config
  --tools <tools...>                    Built-in tools to make available
";

const SETTINGS: &str = r#"{"tiers": {
    "cheap": {"model": "claude-haiku-5-5"},
    "standard": {"model": "claude-sonnet-5-5"},
    "frontier": {"model": "claude-opus-5-5"}
}}"#;

struct Env {
    dir: tempfile::TempDir,
    /// The session's worktree, with the repo settings.
    wt: PathBuf,
    db: PathBuf,
    _store: Store,
}

impl Env {
    fn new() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("board.sqlite");
        let store = Store::open(&db, OpenMode::ReadWrite).unwrap();
        let wt = dir.path().join("wt");
        std::fs::create_dir_all(wt.join(".thrust")).unwrap();
        std::fs::write(wt.join(".thrust/settings.json"), SETTINGS).unwrap();
        Env {
            dir,
            wt,
            db,
            _store: store,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// A config running `script`; `full` primes it with [`FULL_HELP`].
    fn config(&self, script: &str, name: &str, full: bool) -> SessionConfig {
        let script_path = self.path(&format!("{name}.script"));
        std::fs::write(&script_path, script).unwrap();
        let cfg = SessionConfig {
            claude: fake_claude::fake_claude().into(),
            thrust: PathBuf::from(env!("CARGO_BIN_EXE_thrust")),
            db: self.db.clone(),
            turn_cap: None,
            timeout: Duration::from_secs(60),
            env: vec![
                ("FAKE_CLAUDE_SCRIPT".into(), script_path.into()),
                (
                    "FAKE_CLAUDE_ARGV_LOG".into(),
                    self.path("argv.jsonl").into(),
                ),
                (spawn::PLUGIN_DIR_ENV.into(), plugin().into()),
            ],
        };
        if full {
            spawn::prime_cli_support(&cfg, CliSupport::from_help(FULL_HELP));
        }
        cfg
    }

    fn argvs(&self, sid: &str) -> Vec<Vec<String>> {
        std::fs::read_to_string(self.path("argv.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str::<Vec<String>>(l).unwrap())
            .filter(|a| a.iter().any(|x| x == sid))
            .collect()
    }
}

fn plugin() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/thrust-board")
}

fn task(extra: Value) -> Task {
    let plan = PlannedTask {
        key: "launch".into(),
        title: "Task launch".into(),
        acceptance: "do it".into(),
        write_scope: vec!["src/**".into()],
        depends_on_keys: vec![],
        workflow_id: "default".into(),
        criteria: None,
        extra: extra.as_object().unwrap().clone(),
    };
    Task {
        id: "t_launch".into(),
        board_id: "b_launch".into(),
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

fn finish(s: &mut Session) -> End {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(end) = s.poll() {
            return end;
        }
        assert!(Instant::now() < deadline, "session {} never ended", s.id);
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn value_of<'a>(argv: &'a [String], flag: &str) -> Option<&'a str> {
    argv.windows(2)
        .find(|w| w[0] == flag)
        .map(|w| w[1].as_str())
}

/// The argv after `--session-id <sid>` / `--resume <sid>`: every flag a launch passes.
fn launch_flags(argv: &[String]) -> Vec<String> {
    let at = argv
        .iter()
        .position(|a| a == "--session-id" || a == "--resume")
        .expect("a session flag");
    argv[at + 2..].to_vec()
}

/// C1: a cheap-tier task starts and resumes with the plugin, no web tools, the tier's model
/// and the standard tier's as its fallback.
#[test]
fn launch_and_resume_pass_plugin_tools_and_tier_models() {
    let env = Env::new();
    let cfg = env.config("init\nresult\n", "full", true);
    let t = task(json!({"tier": "cheap"}));
    let mut s = spawn::claude_session(&cfg, &t, &env.wt, "s-cheap", "").unwrap();
    assert_eq!(finish(&mut s), End::Done);
    assert!(s.warnings.is_empty(), "{:?}", s.warnings);
    drop(s);
    let mut r = spawn::claude_resume(&cfg, &t, &env.wt, "s-cheap").unwrap();
    assert_eq!(finish(&mut r), End::Done);

    let argvs = env.argvs("s-cheap");
    assert_eq!(argvs.len(), 2, "{argvs:?}");
    let (first, resumed) = (&argvs[0], &argvs[1]);
    assert_eq!(value_of(first, "--session-id"), Some("s-cheap"));
    assert_eq!(value_of(resumed, "--resume"), Some("s-cheap"));
    assert!(!resumed.iter().any(|a| a == "--session-id"));
    assert_eq!(
        value_of(first, "--plugin-dir").map(PathBuf::from),
        Some(plugin())
    );
    assert_eq!(
        value_of(first, "--disallowedTools"),
        Some(DISALLOWED_TOOLS.join(",").as_str())
    );
    assert_eq!(value_of(first, "--model"), Some("claude-haiku-5-5"));
    assert_eq!(
        value_of(first, "--fallback-model"),
        Some("claude-sonnet-5-5")
    );
    assert_eq!(
        launch_flags(first),
        launch_flags(resumed),
        "a resume re-passes every launch flag"
    );

    // The top tier has no tier above it: no fallback.
    let mut s = spawn::claude_session(
        &cfg,
        &task(json!({"tier": "frontier"})),
        &env.wt,
        "s-top",
        "",
    )
    .unwrap();
    assert_eq!(finish(&mut s), End::Done);
    let argv = &env.argvs("s-top")[0];
    assert_eq!(value_of(argv, "--model"), Some("claude-opus-5-5"));
    assert!(!argv.iter().any(|a| a == "--fallback-model"), "{argv:?}");

    // No tier: no model flags.
    let mut s = spawn::claude_session(&cfg, &task(json!({})), &env.wt, "s-none", "").unwrap();
    assert_eq!(finish(&mut s), End::Done);
    let argv = &env.argvs("s-none")[0];
    assert!(!argv.iter().any(|a| a == "--model"), "{argv:?}");
}

/// C1: a claude whose `--help` lacks the flags gets none of them, and the tier's model is a
/// run warning; the session still runs.
#[test]
fn flags_the_cli_lacks_are_skipped() {
    let env = Env::new();
    let cfg = env.config("init\nresult\n", "bare", false);
    let t = task(json!({"tier": "cheap", "agent": "impl"}));
    let mut s = spawn::claude_session(&cfg, &t, &env.wt, "s-bare", "").unwrap();
    assert_eq!(finish(&mut s), End::Done);
    let warned: Vec<&str> = s.warnings.iter().map(|w| w.option).collect();
    assert_eq!(warned, ["model"]);
    drop(s);
    let mut r = spawn::claude_resume(&cfg, &t, &env.wt, "s-bare").unwrap();
    assert_eq!(finish(&mut r), End::Done);
    for argv in env.argvs("s-bare") {
        for flag in [
            "--plugin-dir",
            "--disallowedTools",
            "--model",
            "--fallback-model",
            "--agents",
        ] {
            assert!(!argv.iter().any(|a| a == flag), "{flag} in {argv:?}");
        }
        assert_eq!(value_of(&argv, "--agent"), Some("impl"), "{argv:?}");
    }
}

/// C2: two live sessions each get their own temp dir under the board's run dir and a port
/// block the other does not hold; a block frees when its session ends.
#[test]
fn each_attempt_gets_a_private_temp_dir_and_disjoint_ports() {
    let env = Env::new();
    let dump = |n: &str| env.path(&format!("env-{n}.json"));
    let cfg_a = env.config(
        &format!("init\nenv {}\nresult\n", dump("a").display()),
        "a",
        true,
    );
    let cfg_b = env.config(
        &format!("init\nenv {}\nresult\n", dump("b").display()),
        "b",
        true,
    );
    let t = task(json!({}));
    let mut a = spawn::claude_session(&cfg_a, &t, &env.wt, "s-a", "").unwrap();
    let mut b = spawn::claude_session(&cfg_b, &t, &env.wt, "s-b", "").unwrap();
    assert_eq!(finish(&mut a), End::Done);
    assert_eq!(finish(&mut b), End::Done);

    let run_dir = env.path("run").join("b_launch");
    let mut blocks = Vec::new();
    for (s, n) in [(&a, "a"), (&b, "b")] {
        let vars: Value = serde_json::from_str(&std::fs::read_to_string(dump(n)).unwrap()).unwrap();
        let tmp = vars["TMPDIR"].as_str().unwrap();
        assert_eq!(vars["TMP"], tmp);
        assert_eq!(vars["TEMP"], tmp);
        assert_eq!(Path::new(tmp), s.tmp_dir);
        // The port slot's temp dir, outside the session dir: it outlives the session so Git
        // Bash's shared `/tmp` mount never points at a removed dir.
        assert_eq!(s.tmp_dir, spawn::slot_tmp(&env.db, s.ports.base));
        assert!(!s.tmp_dir.starts_with(run_dir.join(&s.id)));
        assert!(s.tmp_dir.is_dir());
        let base: u16 = vars["THRUST_PORT_BASE"].as_str().unwrap().parse().unwrap();
        assert_eq!(base, s.ports.base);
        assert_eq!(s.ports.count, PORT_BLOCK);
        assert_eq!(
            vars["THRUST_PORTS"],
            format!("{}-{}", base, base + PORT_BLOCK - 1)
        );
        blocks.push(base..base + PORT_BLOCK);
    }
    assert_ne!(a.tmp_dir, b.tmp_dir);
    assert!(
        blocks[0].end <= blocks[1].start || blocks[1].end <= blocks[0].start,
        "{blocks:?}"
    );

    // A's block frees with A; a new attempt may take it while B still holds its own.
    let a_base = a.ports.base;
    let a_tmp = a.tmp_dir.clone();
    std::fs::write(a_tmp.join("left-over"), "x").unwrap();
    drop(a);
    assert!(a_tmp.is_dir(), "the slot's temp dir outlives the session");
    assert_eq!(
        std::fs::read_dir(&a_tmp).unwrap().count(),
        0,
        "and is emptied when it ends"
    );
    let cfg_c = env.config("init\nresult\n", "c", true);
    let mut c = spawn::claude_session(&cfg_c, &t, &env.wt, "s-c", "").unwrap();
    assert_eq!(c.ports.base, a_base);
    assert_eq!(
        c.tmp_dir, a_tmp,
        "the next holder of the slot reuses its temp dir"
    );
    assert_ne!(c.ports.base, b.ports.base);
    assert_eq!(finish(&mut c), End::Done);

    // A slot whose owner is gone (a runner that died) is taken over.
    let owner = env.path("gone");
    std::fs::create_dir_all(&owner).unwrap();
    let held = spawn::claim_ports(&env.db, &owner).unwrap();
    let taken: Vec<u16> = vec![b.ports.base, c.ports.base, held.base];
    std::fs::remove_dir_all(&owner).unwrap();
    let next = spawn::claim_ports(&env.db, &env.path("next")).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(next.base, held.base, "{taken:?}");
}

/// C3: the searcher reaches `--agents` only for a task that sets `agent` or `subagents`.
#[test]
fn the_searcher_is_passed_only_for_agent_tasks() {
    let env = Env::new();
    let cfg = env.config("init\nresult\n", "agents", true);
    let cases = [
        ("s-plain", json!({}), false),
        ("s-empty", json!({"subagents": []}), false),
        ("s-agent", json!({"agent": "impl"}), true),
        ("s-subs", json!({"subagents": ["a", "b"]}), true),
    ];
    for (sid, extra, want) in cases {
        let t = task(extra);
        let mut s = spawn::claude_session(&cfg, &t, &env.wt, sid, "").unwrap();
        assert_eq!(finish(&mut s), End::Done);
        drop(s);
        let mut r = spawn::claude_resume(&cfg, &t, &env.wt, sid).unwrap();
        assert_eq!(finish(&mut r), End::Done);
        for argv in env.argvs(sid) {
            match value_of(&argv, "--agents") {
                None => assert!(!want, "{sid}: no --agents in {argv:?}"),
                Some(json) => {
                    assert!(want, "{sid}: --agents in {argv:?}");
                    let v: Value = serde_json::from_str(json).unwrap();
                    let searcher = &v["searcher"];
                    assert_eq!(searcher["model"], "haiku");
                    assert_eq!(searcher["tools"], json!(["Read", "Grep", "Glob"]));
                    assert!(
                        searcher["prompt"]
                            .as_str()
                            .unwrap()
                            .contains("never change")
                    );
                    let tools = value_of(&argv, "--tools").unwrap();
                    assert!(tools.split(',').any(|t| t == "Agent"), "{tools}");
                }
            }
        }
    }
}
