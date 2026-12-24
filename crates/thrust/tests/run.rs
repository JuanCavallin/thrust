//! `thrust run` end to end with the fake `claude` (never the real one): billing guards, the
//! headless gate, plan limits, timeouts, recovery, the runner lock, the workers cap, memory
//! admission and step-downs, and `--until` releases.

#[path = "common/fake_claude.rs"]
mod fake_claude;
mod gitrepo;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gitrepo::*;
use thrust_board::clock;
use thrust_board::proc::MemInfo;
use thrust_board::runner::admit::Workers;
use thrust_board::runner::recover::{self, RecoverAction};
use thrust_board::runner::spawn::{self, SessionConfig};
use thrust_board::runner::{AdmitLock, Machine, RunOptions, run};
use thrust_board::service::{BoardMode, Service, Task};
use thrust_core::state::TaskStatus;
use thrust_store::rusqlite::{OptionalExtension, params};
use thrust_store::{OpenMode, Store};

struct Env {
    repo: Repo,
    db: PathBuf,
    store: Store,
    board: String,
}

impl Env {
    fn new(tasks: &[(&str, &str)]) -> Env {
        let repo = Repo::new();
        let db = repo.dir.path().join("board.sqlite");
        let mut store = Store::open(&db, OpenMode::ReadWrite).unwrap();
        clock::install(&mut store);
        let board = {
            let svc = Service::new(&store, repo.id().fold_case);
            gitrepo::board(
                &svc,
                &repo,
                BoardMode::Worktree,
                Some("main"),
                tasks,
                Some(&["git", "--version"]),
            )
        };
        Env {
            repo,
            db,
            store,
            board,
        }
    }

    fn svc(&self) -> Service<'_> {
        Service::new(&self.store, self.repo.id().fold_case)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.repo.dir.path().join(name)
    }

    /// A path as the fake's script and JSON want it.
    fn p(&self, name: &str) -> String {
        slash(&self.path(name))
    }

    fn task(&self, key: &str) -> Task {
        task_by_key(&self.svc(), &self.board, key)
    }

    fn command(&self, script: &str, args: &[&str]) -> Command {
        let script_path = self.path(&format!("script-{}.txt", rand_suffix()));
        std::fs::write(&script_path, script).unwrap();
        let mut c = Command::new(env!("CARGO_BIN_EXE_thrust"));
        c.arg("run")
            .args(["--board", &self.board])
            .args(args)
            .current_dir(&self.repo.root)
            .env("THRUST_BOARD_DB", &self.db)
            .env("THRUST_CLAUDE_BIN", fake_claude::fake_claude())
            .env("THRUST_CODEX_BIN", fake_claude::fake_claude())
            .env("FAKE_CLAUDE_SCRIPT", &script_path)
            // The admission reads the host's free memory and CPUs; pin a roomy machine so a
            // real run on the same box cannot change a test's worker count.
            .env("THRUST_TEST_MEM", format!("{},{}", 64 * GIB, 64 * GIB))
            .env("THRUST_TEST_CPUS", "8")
            .env_remove("THRUST_RUN_RESERVE")
            // A test run from inside a worker session must still act as the person's run.
            .env_remove("THRUST_SESSION")
            .env_remove("THRUST_HEADLESS")
            .env_remove("THRUST_PROVIDER")
            .stdin(Stdio::null());
        c
    }

    fn run(&self, script: &str, args: &[&str]) -> Output {
        self.command(script, args).output().unwrap()
    }

    fn sessions(&self) -> Vec<(String, String, Option<String>, i64, i64)> {
        self.store
            .read(|c| {
                let mut st = c.prepare(
                    "SELECT id, task_id, outcome, interruptions, plan_limit_requeues
                       FROM run_sessions ORDER BY started_at, rowid",
                )?;
                let rows = st
                    .query_map([], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                    })?
                    .collect::<Result<_, _>>()?;
                Ok(rows)
            })
            .unwrap()
    }
}

impl Env {
    /// Sessions of an in-process run: the fake with `script`, the built `thrust` for hooks.
    fn session_config(&self, script: &Path) -> SessionConfig {
        SessionConfig {
            claude: fake_claude::fake_claude().into(),
            thrust: PathBuf::from(env!("CARGO_BIN_EXE_thrust")),
            db: self.db.clone(),
            turn_cap: None,
            timeout: Duration::from_secs(60),
            env: vec![("FAKE_CLAUDE_SCRIPT".into(), script.into())],
        }
    }

    /// Options for an in-process run of `script` on one worker with plenty of memory.
    fn run_options(&self, script: &Path) -> RunOptions {
        let mut o = RunOptions::new(
            self.board.clone(),
            self.session_config(script),
            self.repo.root.clone(),
        );
        o.connected = |_, _| false;
        o.workers = Workers::Fixed(1);
        // The host's free disk is nobody's business here.
        o.disk = thrust_board::proc::DiskGuard::off();
        o.machine = machine(Arc::new(AtomicU64::new(12 * GIB)));
        o
    }

    fn session_mem_meta(&self) -> Option<String> {
        self.store
            .read(|c| {
                Ok(c.query_row(
                    "SELECT value FROM meta WHERE key = 'runner.sessionMem'",
                    [],
                    |r| r.get(0),
                )
                .optional()?)
            })
            .unwrap()
    }

    /// The peak-concurrency readings `enter <name>` appended.
    fn counts(&self, name: &str) -> Vec<usize> {
        std::fs::read_to_string(self.path(&format!("{name}.count")))
            .unwrap()
            .lines()
            .map(|l| l.parse().unwrap())
            .collect()
    }

    fn run_dir(&self) -> PathBuf {
        self.db.parent().unwrap().join("run")
    }

    fn pause_meta(&self) -> Option<String> {
        self.store
            .read(|c| {
                Ok(c.query_row(
                    "SELECT value FROM meta WHERE key = ?1",
                    [format!("runner.pausedUntil:{}", self.board)],
                    |r| r.get(0),
                )
                .optional()?)
            })
            .unwrap()
    }

    fn open_runs(&self) -> i64 {
        self.store
            .read(|c| {
                Ok(c.query_row(
                    "SELECT COUNT(*) FROM runs WHERE ended_at IS NULL",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap()
    }

    /// `runs.workers` of the board's only run.
    fn run_workers(&self) -> i64 {
        self.store
            .read(|c| {
                Ok(c.query_row(
                    "SELECT workers FROM runs WHERE board_id = ?1",
                    [&self.board],
                    |r| r.get(0),
                )?)
            })
            .unwrap()
    }

    /// Waits for the first session row, panicking after `secs`.
    fn wait_session(&self, secs: u64) {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while self.sessions().is_empty() {
            assert!(Instant::now() < deadline, "no session started");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Waits up to `secs` for `child` to exit; kills it and panics when it does not.
fn wait_exit(child: &mut std::process::Child, secs: u64) -> std::process::ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(st) = child.try_wait().unwrap() {
            return st;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("thrust run did not end within {secs}s");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Waits up to 10 s for the process in `pidfile` to be gone.
fn assert_dies(pidfile: &Path) {
    let pid: u32 = std::fs::read_to_string(pidfile)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while thrust_board::proc::pid_alive(pid) {
        assert!(
            Instant::now() < deadline,
            "process {pid} outlived its session"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

const GIB: u64 = 1 << 30;

/// The fake's step that commits work in the session's worktree: a worktree-mode `task done`
/// refuses a branch with no change against the target.
const WORK: &str = "commit src\n";

/// How long the fake's `await <dir> <n> <ms>` barrier waits for the other sessions of a test
/// before it lets its own go on. The barrier returns the moment all of them are in, so a passing
/// run never waits this long; the bound only has to outlast the slowest start of N sessions on a
/// machine that is busy compiling (starved, the runner took over a minute to start the third).
/// A runner that never starts them still fails the test, on the peak it reads afterwards.
const BARRIER_MS: u64 = 120_000;

/// A machine with 8 CPUs whose free memory is whatever `available` holds (16 GiB total).
fn machine(available: Arc<AtomicU64>) -> Machine {
    Machine {
        memory: Arc::new(move || {
            Some(MemInfo {
                available: available.load(Ordering::SeqCst),
                total: 16 * GIB,
            })
        }),
        cpus: 8,
    }
}

/// Waits up to `deadline` for `ok`, panicking after it.
fn wait_until(deadline: Instant, what: &str, mut ok: impl FnMut() -> bool) {
    while !ok() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn session_count(store: &Store) -> i64 {
    let sql = "SELECT COUNT(*) FROM run_sessions";
    store
        .read(|c| Ok(c.query_row(sql, [], |r| r.get(0))?))
        .unwrap()
}

/// Sets the flag when dropped, so a helper thread that panics still ends the run.
struct StopOnDrop(Arc<std::sync::atomic::AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn slash(p: &Path) -> String {
    p.display().to_string().replace('\\', "/")
}

fn rand_suffix() -> String {
    uuid::Uuid::new_v4().to_string()[..8].to_owned()
}

fn text(o: &Output) -> String {
    format!(
        "exit {:?}\nstdout: {}\nstderr: {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn task_by_key(svc: &Service<'_>, board: &str, key: &str) -> Task {
    svc.show(board)
        .unwrap()
        .tasks
        .into_iter()
        .find(|t| t.key == key)
        .unwrap()
}

fn dead_pid() -> u32 {
    let mut c = Command::new("git")
        .arg("--version")
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let pid = c.id();
    c.wait().unwrap();
    pid
}

#[test]
fn api_key_source_kills_session() {
    let env = Env::new(&[("a", "src/a/**")]);
    // The kill is timed from the init line to the process being gone, both read off the
    // clock by the fake and by this test, not from the spawn to the session row closing: a busy
    // machine takes seconds to start a process and the runner does its git bookkeeping before it
    // closes the row, and neither is the kill. `count` records the fake's pid, `stamp` the clock
    // right before the init line the runner kills on.
    let (stamps, pidfile) = (env.path("stamps.txt"), env.path("fake.pid"));
    let script = format!(
        "count {}\nstamp init\ninit ANTHROPIC_API_KEY\nhang\n",
        slash(&pidfile)
    );
    let (out_file, err_file) = (env.path("runner.out"), env.path("runner.err"));
    let mut child = env
        .command(&script, &["--timeout", "60s"])
        .env("FAKE_CLAUDE_STAMPS", &stamps)
        .stdout(std::fs::File::create(&out_file).unwrap())
        .stderr(std::fs::File::create(&err_file).unwrap())
        .spawn()
        .unwrap();
    let now_ms = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
    };
    // Generous: starting the session is not what this test times.
    let deadline = Instant::now() + Duration::from_secs(120);
    wait_until(deadline, "the fake's init stamp", || {
        std::fs::read_to_string(&stamps).is_ok_and(|s| s.ends_with('\n'))
    });
    let stamp = std::fs::read_to_string(&stamps).unwrap();
    let init_ms: u128 = stamp
        .split_whitespace()
        .next()
        .and_then(|ms| ms.parse().ok())
        .unwrap_or_else(|| panic!("no init stamp in {stamp:?}"));
    let pid: u32 = std::fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    wait_until(deadline, "the session process to die", || {
        !thrust_board::proc::pid_alive(pid)
    });
    let killed_after = now_ms().saturating_sub(init_ms);
    let status = wait_exit(&mut child, 120);
    let diag = format!(
        "exit {:?}\nstdout: {}\nstderr: {}",
        status.code(),
        std::fs::read_to_string(&out_file).unwrap_or_default(),
        std::fs::read_to_string(&err_file).unwrap_or_default()
    );
    assert!(
        killed_after <= 2000,
        "killed {killed_after} ms after the init line\n{diag}"
    );
    assert_eq!(status.code(), Some(1), "{diag}");
    // The abort did it, not the 60 s timeout, which would end the session as TIMEOUT.
    let t = env.task("a");
    assert_eq!(t.status, TaskStatus::Blocked);
    assert!(
        t.reason
            .as_deref()
            .unwrap_or("")
            .starts_with("API_KEY_BILLING"),
        "{t:?}"
    );
    let s = env.sessions();
    assert_eq!(s.len(), 1);
    assert_eq!(s[0].2.as_deref(), Some("API_KEY_BILLING"));
}

#[test]
fn api_key_abort_kills_within_2s_without_polling() {
    let env = Env::new(&[("a", "src/a/**")]);
    let script = env.path("script.txt");
    std::fs::write(&script, "init ANTHROPIC_API_KEY\nhang\n").unwrap();
    let cfg = env.session_config(&script);
    let wt = tempfile::tempdir().unwrap();
    let mut s = spawn::claude_session(&cfg, &env.task("a"), wt.path(), "direct", "").unwrap();
    // No `poll`: the runner's loop may be busy elsewhere (a worktree add, a merge).
    let started = Instant::now();
    while !s.has_exited() {
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "an API-key session must die within 2 s of its init, polled or not"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let end = loop {
        if let Some(end) = s.poll() {
            break end;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(
        matches!(&end, spawn::End::Failed { code, .. } if code == "API_KEY_BILLING"),
        "{end:?}"
    );
}

#[test]
fn billing_env_never_reaches_child() {
    let env = Env::new(&[("a", "src/a/**")]);
    let (envp, argsp, stdinp) = (env.p("env.json"), env.p("args.json"), env.p("stdin.txt"));
    let out = env
        .command(
            &format!("init\nenv {envp}\nargs {argsp}\nstdin {stdinp}\n{WORK}done\nresult\n"),
            &[],
        )
        .env("ANTHROPIC_API_KEY", "sk-ant-test")
        .env("Anthropic_Auth_Token", "tok")
        .env("CLAUDE_CODE_USE_BEDROCK", "1")
        .env("OPENAI_API_KEY", "sk-o")
        .env("THRUST_OPERATOR_TOKEN", "op")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let child_env: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&std::fs::read_to_string(env.path("env.json")).unwrap()).unwrap();
    for k in child_env.keys() {
        let up = k.to_ascii_uppercase();
        assert!(
            !thrust_board::proc::billing_env_vars().contains(&up.as_str())
                && up != "THRUST_OPERATOR_TOKEN",
            "{k} reached the session"
        );
    }
    assert_eq!(child_env["THRUST_HEADLESS"], "1");
    let args: Vec<String> =
        serde_json::from_str(&std::fs::read_to_string(env.path("args.json")).unwrap()).unwrap();
    let at = |f: &str| {
        args.iter()
            .position(|a| a == f)
            .map(|i| args[i + 1].clone())
    };
    assert!(args.contains(&"-p".to_owned()) && args.contains(&"--verbose".to_owned()));
    assert_eq!(at("--output-format").as_deref(), Some("stream-json"));
    assert!(at("--settings").is_some());
    let sid = at("--session-id").unwrap();
    assert_eq!(child_env["THRUST_SESSION"], sid.as_str());
    let prompt = std::fs::read_to_string(env.path("stdin.txt")).unwrap();
    let t = env.task("a");
    assert!(prompt.contains("Task a") && prompt.contains(&format!("task done {}", t.id)));
    assert!(
        ["scope_request", "task_propose", "memory_propose"]
            .iter()
            .all(|t| prompt.contains(t)),
        "{prompt}"
    );
    // The session ended well: review, then the merge queue (verify `git --version`) lands it.
    assert_eq!(t.status, TaskStatus::Done, "{t:?}\n{}", text(&out));
}

#[test]
fn headless_gate_denies_outside_scope_e2e() {
    let env = Env::new(&[("a", "src/a/**")]);
    let wt = slash(&env.repo.root.join(".thrust").join("worktrees").join("a"));
    let log = env.path("hooks.log");
    let script = format!(
        "init\n\
         tool Write {{\"file_path\":\"{wt}/src/a/new.txt\",\"content\":\"x\"}}\n\
         tool Write {{\"file_path\":\"{wt}/README.md\",\"content\":\"x\"}}\n\
         tool Bash {{\"command\":\"python -c \\\"open('x','w')\\\"\"}}\n\
         done\n\
         result\n"
    );
    let out = env
        .command(&script, &[])
        .env("FAKE_CLAUDE_HOOK_LOG", &log)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let entries: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(entries.len(), 3, "{entries:?}");
    assert_eq!(entries[0]["denied"], false, "in scope: {}", entries[0]);
    assert_eq!(
        entries[1]["denied"], true,
        "outside the scope: {}",
        entries[1]
    );
    assert!(
        entries[1]["reason"].as_str().unwrap().contains("src/a/**"),
        "{}",
        entries[1]
    );
    assert_eq!(
        entries[2]["denied"], true,
        "unknown shell, headless: {}",
        entries[2]
    );
}

#[test]
fn mixed_board_uses_one_runner_and_preserves_creator() {
    use thrust_core::executor::Executor;
    let env = Env::new(&[("a", "src/a/**"), ("b", "src/b/**")]);
    let b = env.task("b");
    env.svc()
        .with_routing(None, Some(Executor::Codex))
        .edit_routing(&env.board, &b.id, &[])
        .unwrap();
    let out = env
        .command("init\ncommit src/a\ndone\nresult\n", &["--workers", "2"])
        .env("OPENAI_API_KEY", "must-strip")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(env.task("b").created_by, Executor::Claude);
    assert_eq!(env.task("b").executor, Executor::Codex);
    assert_eq!(env.task("b").status, TaskStatus::Done, "{}", text(&out));
    assert_eq!(env.task("a").status, TaskStatus::Done, "{}", text(&out));
    assert_eq!(env.sessions().len(), 2);
}

#[test]
fn approval_transfers_checkpoint_and_keeps_task() {
    let env = Env::new(&[("b", "src/b/**")]);
    let reset = jiff::Timestamp::now().as_second() + 60;
    let script = format!("init\ntext handoff notes\nlimit Claude AI usage limit reached|{reset}\n");
    let mut child = env
        .command(&script, &[])
        .env("FAKE_CODEX_PROMPT", env.path("codex.txt"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let started = Instant::now();
    loop {
        if let Some(p) = env.svc().pauses(&env.board).unwrap().first() {
            assert_eq!(p.decision, "pending");
            env.svc().answer_handoff(&env.board, p.id, true).unwrap();
            assert!(env.svc().answer_handoff(&env.board, p.id, true).is_err());
            break;
        }
        assert!(child.try_wait().unwrap().is_none() && started.elapsed() < Duration::from_secs(25));
        std::thread::sleep(Duration::from_millis(100));
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(env.task("b").status, TaskStatus::Done, "{}", text(&out));
    let sessions = env.sessions();
    assert_eq!(sessions.len(), 2);
    assert_eq!(sessions[0].1, sessions[1].1);
    assert_eq!(sessions[0].2.as_deref(), Some("PLAN_LIMIT"));
    assert!(
        std::fs::read_to_string(env.path("codex.txt"))
            .unwrap()
            .contains("Previous attempt")
    );
}

/// The executors of the board's run sessions, oldest first.
fn session_executors(env: &Env) -> Vec<String> {
    env.store
        .read(|c| {
            let mut st =
                c.prepare("SELECT executor FROM run_sessions ORDER BY started_at, rowid")?;
            Ok(st
                .query_map([], |r| r.get(0))?
                .collect::<Result<Vec<String>, _>>()?)
        })
        .unwrap()
}

#[test]
fn switch_policy_hands_off_without_asking() {
    let env = Env::new(&[("b", "src/b/**")]);
    let reset = jiff::Timestamp::now().as_second() + 60;
    let script = format!("init\ntext handoff notes\nlimit Claude AI usage limit reached|{reset}\n");
    let out = env
        .command(&script, &["--on-usage-limit", "switch"])
        .env("FAKE_CODEX_PROMPT", env.path("codex.txt"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("continue with codex"), "{}", text(&out));
    assert!(!text(&out).contains("[y/N]"), "no question: {}", text(&out));
    let p = env.svc().pauses(&env.board).unwrap();
    assert_eq!(
        (p[0].decision.as_str(), p[0].decided_by.as_deref()),
        ("accepted", Some("policy"))
    );
    assert_eq!(env.task("b").status, TaskStatus::Done, "{}", text(&out));
    assert_eq!(session_executors(&env), ["claude", "codex"]);
    assert!(
        std::fs::read_to_string(env.path("codex.txt"))
            .unwrap()
            .contains("Previous attempt")
    );
}

#[test]
fn wait_policy_keeps_the_task_on_its_cli() {
    let env = Env::new(&[("a", "src/a/**")]);
    let marker = env.p("first");
    let script = format!(
        "init\nenv dirty.json\nfirst {marker} limit Claude AI usage limit reached|{{in:8}}\ndone\nresult\n"
    );
    let out = env.run(&script, &["--on-usage-limit", "wait"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("usage.onLimit wait"), "{}", text(&out));
    let decided: (String, Option<String>) = env
        .store
        .read(|c| {
            Ok(c.query_row(
                "SELECT decision, decided_by FROM usage_pauses WHERE board_id=?1",
                [&env.board],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .unwrap();
    assert_eq!(decided, ("declined".to_owned(), Some("policy".to_owned())));
    assert_eq!(
        env.task("a").status,
        TaskStatus::Done,
        "{:?}\n{}",
        env.task("a").reason,
        text(&out)
    );
    assert_eq!(session_executors(&env), ["claude", "claude"]);
}

#[test]
fn only_a_person_sets_the_usage_policy() {
    let env = Env::new(&[("a", "src/a/**")]);
    for (k, v) in [("THRUST_SESSION", "w1"), ("THRUST_HEADLESS", "1")] {
        let out = env
            .command("init\n", &["--on-usage-limit", "switch"])
            .env(k, v)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{k}: {}", text(&out));
        assert!(text(&out).contains("only a user"), "{}", text(&out));
    }
    let out = env.run("init\n", &["--on-usage-limit", "always"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    assert!(text(&out).contains("ask, switch or wait"), "{}", text(&out));
    assert!(env.sessions().is_empty(), "nothing ran");
}

#[test]
fn plan_limit_pauses_provider_until_reset() {
    let env = Env::new(&[("a", "src/a/**")]);
    // The reset counts from the limit itself: one already past when it lands records no pause.
    let marker = env.p("first");
    let script = format!(
        "init\nenv dirty.json\nfirst {marker} limit Claude AI usage limit reached|{{in:15}}\ndone\nresult\n"
    );
    let started = Instant::now();
    let out = env.run(&script, &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(
        started.elapsed() >= Duration::from_secs(2),
        "waited for the reset"
    );
    let s = env.sessions();
    let outcomes: Vec<_> = s.iter().map(|r| r.2.clone().unwrap_or_default()).collect();
    assert_eq!(outcomes, ["PLAN_LIMIT", "done"], "{}", text(&out));
    assert_eq!(s[0].4, 1, "one plan-limit requeue");
    assert_eq!(s[0].3, 0, "not an interruption");
    let provider: String = env
        .store
        .read(|c| {
            Ok(c.query_row(
                "SELECT provider FROM usage_pauses WHERE board_id=?1 AND reason='usage_limit'",
                [&env.board],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(provider, "claude");
    assert_eq!(env.pause_meta(), None);
    // The first session's leftovers were checkpointed, not lost.
    let saved = git(
        &env.repo.root,
        &["show", "refs/thrust/checkpoints/a/1:dirty.json"],
    );
    assert!(saved.contains("PATH") || saved.contains("Path"), "{saved}");
    let msg = git(
        &env.repo.root,
        &["log", "-1", "--format=%s", "refs/thrust/checkpoints/a/1"],
    );
    assert!(msg.starts_with("WIP: a attempt 1 (plan limit"), "{msg}");
    assert_eq!(env.task("a").status, TaskStatus::Done);
}

#[test]
fn misread_guard_blocks_after_5() {
    let env = Env::new(&[("a", "src/a/**")]);
    let count = env.p("count.txt");
    // A reset long past: every session "hits the limit" again at once.
    let out = env.run(
        &format!("init\ncount {count}\nlimit Claude AI usage limit reached|1000000000\n"),
        &[],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let sessions = std::fs::read_to_string(env.path("count.txt")).unwrap();
    assert_eq!(
        sessions.lines().count(),
        6,
        "five requeues, the sixth blocks"
    );
    let t = env.task("a");
    assert_eq!(t.status, TaskStatus::Blocked);
    assert!(
        t.reason
            .as_deref()
            .unwrap_or("")
            .starts_with("plan_limit_misread"),
        "{t:?}"
    );
}

#[test]
fn timeout_kills_tree() {
    let env = Env::new(&[("a", "src/a/**")]);
    let pidfile = env.p("grandchild.pid");
    let out = env.run(
        &format!("init\nchild {pidfile}\nhang\n"),
        &["--timeout", "2s"],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let pid: u32 = std::fs::read_to_string(env.path("grandchild.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while thrust_board::proc::pid_alive(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        !thrust_board::proc::pid_alive(pid),
        "the grandchild died with the tree"
    );
    let t = env.task("a");
    assert_eq!(t.status, TaskStatus::Blocked);
    assert!(
        t.reason.as_deref().unwrap_or("").starts_with("TIMEOUT"),
        "{t:?}"
    );
}

/// Inserts a run of a dead runner with an open session of `sid` on `task`.
fn dead_run(env: &Env, sid: &str, task: &Task, worktree: &Path, ended: bool, interruptions: i64) {
    let pid = dead_pid();
    insert_run(
        env,
        sid,
        task,
        worktree,
        pid,
        "2026-01-01T00:00:00.000Z",
        ended,
        interruptions,
    );
}

/// Inserts a run of an earlier runner with a session of `sid` on `task` run by `pid`.
#[allow(clippy::too_many_arguments)]
fn insert_run(
    env: &Env,
    sid: &str,
    task: &Task,
    worktree: &Path,
    pid: u32,
    started: &str,
    ended: bool,
    interruptions: i64,
) {
    insert_run_on(
        env,
        &env.board,
        sid,
        task,
        worktree,
        pid,
        started,
        ended,
        interruptions,
    );
}

/// [`insert_run`] on any board of the env's DB.
#[allow(clippy::too_many_arguments)]
fn insert_run_on(
    env: &Env,
    board: &str,
    sid: &str,
    task: &Task,
    worktree: &Path,
    pid: u32,
    started: &str,
    ended: bool,
    interruptions: i64,
) {
    let run_id = uuid::Uuid::new_v4().to_string();
    env.store
        .write(|tx| {
            tx.execute(
                "INSERT INTO runs (id, board_id, pid, started_at, workers)
                 VALUES (?1, ?2, ?3, '2026-01-01T00:00:00.000Z', 1)",
                params![run_id, board, pid],
            )?;
            tx.execute(
                "INSERT INTO run_sessions (id, run_id, task_id, pid, worktree, started_at,
                   ended_at, outcome, interruptions)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?9, ?6, ?7, ?8)",
                params![
                    sid,
                    run_id,
                    task.id,
                    pid,
                    worktree.display().to_string(),
                    ended.then_some(started),
                    ended.then_some("interrupted"),
                    interruptions,
                    started
                ],
            )?;
            Ok(())
        })
        .unwrap();
}

#[test]
fn restart_requeues_interrupted_without_attempt() {
    let env = Env::new(&[("a", "src/a/**")]);
    let svc = env.svc();
    let a = env.task("a");
    let (_, wt) = svc
        .start_task(&a.id, "crashed", None, &env.repo.root)
        .unwrap();
    write(&wt.path, "src/a/half.txt", "half done\n");
    dead_run(&env, "crashed", &a, &wt.path, false, 0);

    let rec = recover::on_start(&svc, &env.board).unwrap();
    assert_eq!(rec.len(), 1);
    assert_eq!(rec[0].action, RecoverAction::Requeued { interruptions: 1 });
    let t = env.task("a");
    assert_eq!(t.status, TaskStatus::Ready, "requeued");
    assert_eq!(t.claimed_by, None);
    assert!(!wt.path.join("src/a/half.txt").exists(), "worktree reset");
    let saved = git(
        &env.repo.root,
        &["show", "refs/thrust/checkpoints/a/1:src/a/half.txt"],
    );
    assert_eq!(saved.trim(), "half done");
    let s = env.sessions();
    assert_eq!(
        (s[0].2.as_deref(), s[0].3, s[0].4),
        (Some("interrupted"), 1, 0)
    );
    assert_eq!(recover::plan_limit_requeues(&env.store, &a.id).unwrap(), 0);

    // The next run picks it up again and finishes it.
    let out = env.run(&format!("init\n{WORK}done\nresult\n"), &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert_eq!(env.task("a").status, TaskStatus::Done);
}

/// A task requeued after its session was stopped restarts from the latest checkpoint: the saved
/// work is back in its worktree (uncommitted), its brief says so, and the work reaches the target
/// through the normal merge. Nothing is ever pushed to the repo-wide stash.
#[test]
fn a_requeued_task_restarts_from_its_checkpoint() {
    let env = Env::new(&[("a", "src/a/**")]);
    let svc = env.svc();
    let a = env.task("a");
    let (_, wt) = svc
        .start_task(&a.id, "crashed", None, &env.repo.root)
        .unwrap();
    write(&wt.path, "src/a/half.txt", "half done\n");
    dead_run(&env, "crashed", &a, &wt.path, false, 0);
    recover::on_start(&svc, &env.board).unwrap();
    assert!(!wt.path.join("src/a/half.txt").exists(), "worktree reset");

    let prompt = env.p("prompt.txt");
    let out = env.run(&format!("init\nstdin {prompt}\n{WORK}done\nresult\n"), &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let brief = std::fs::read_to_string(env.path("prompt.txt")).unwrap();
    assert!(brief.contains("## Previous attempt"), "{brief}");
    assert!(brief.contains("restored in this worktree"), "{brief}");
    assert!(
        text(&out).contains("restored checkpoint refs/thrust/checkpoints/a/1"),
        "{}",
        text(&out)
    );
    assert_eq!(env.task("a").status, TaskStatus::Done);
    // The restored file went through the merge queue with the new commit.
    let landed = git(&env.repo.root, &["show", "main:src/a/half.txt"]);
    assert_eq!(landed.trim(), "half done");
    assert_eq!(git(&env.repo.root, &["stash", "list"]), "", "no stash");

    // Handled once: another start of the same task would not restore it again.
    let restored: Option<String> = env
        .store
        .read(|c| {
            Ok(c.query_row(
                "SELECT value FROM meta WHERE key = ?1",
                [format!("checkpoint.restored:{}", a.id)],
                |r| r.get(0),
            )
            .optional()?)
        })
        .unwrap();
    assert_eq!(restored.as_deref(), Some("1"));
}

#[test]
fn interrupted_4_times_blocks() {
    let env = Env::new(&[("a", "src/a/**")]);
    let svc = env.svc();
    let a = env.task("a");
    let (_, wt) = svc
        .start_task(&a.id, "fourth", None, &env.repo.root)
        .unwrap();
    for i in 0..3 {
        dead_run(&env, &format!("earlier-{i}"), &a, &wt.path, true, 1);
    }
    dead_run(&env, "fourth", &a, &wt.path, false, 0);
    let rec = recover::on_start(&svc, &env.board).unwrap();
    assert_eq!(rec.len(), 1);
    assert_eq!(rec[0].action, RecoverAction::Blocked { interruptions: 4 });
    let t = env.task("a");
    assert_eq!(t.status, TaskStatus::Blocked);
    assert_eq!(t.reason.as_deref(), Some("interrupted 4 times"));
}

#[test]
fn second_runner_same_board_refused() {
    let env = Env::new(&[("a", "src/a/**")]);
    let mut first = env
        .command("init\nhang\n", &["--timeout", "6s"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while env.sessions().is_empty() {
        assert!(
            Instant::now() < deadline,
            "the first runner never started a session"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let second = env.run("init\ndone\nresult\n", &[]);
    assert_eq!(second.status.code(), Some(1), "{}", text(&second));
    assert!(
        String::from_utf8_lossy(&second.stderr).contains("already running"),
        "{}",
        text(&second)
    );
    assert!(first.wait().unwrap().success());
    assert_eq!(env.sessions().len(), 1, "the second runner started nothing");
}

#[test]
fn workers_cap_respected() {
    let env = Env::new(&[("a", "src/a/**"), ("b", "src/b/**"), ("c", "src/c/**")]);
    let dir = env.p("live");
    // Long enough that two sessions overlap even when spawns are slow under a loaded test run.
    let out = env.run(
        // Wait for the second session instead of sleeping a fixed time: starting a worker
        // (a worktree) can take longer than any sleep when the machine is busy. The dwell keeps
        // the first one in the room until the second has seen it.
        &format!(
            "init\nenter {dir}\nawait {dir} 2 {BARRIER_MS}\nsleep 300\nleave {dir}\n{WORK}done\nresult\n"
        ),
        &["--workers", "2"],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let counts: Vec<usize> = std::fs::read_to_string(env.path("live.count"))
        .unwrap()
        .lines()
        .map(|l| l.parse().unwrap())
        .collect();
    assert_eq!(counts.len(), 3, "three sessions: {}", text(&out));
    assert_eq!(
        counts.iter().max(),
        Some(&2),
        "never more than 2 at once: {counts:?}"
    );
    for k in ["a", "b", "c"] {
        assert_eq!(env.task(k).status, TaskStatus::Done, "{k}\n{}", text(&out));
    }
}

#[test]
fn settings_live_in_a_private_dir_next_to_the_db() {
    let env = Env::new(&[("a", "src/a/**")]);
    // A settings dir an earlier runner left behind is swept on start.
    let stale = env.run_dir().join(&env.board).join("stale-session");
    std::fs::create_dir_all(&stale).unwrap();
    std::fs::write(stale.join("settings.json"), "{}").unwrap();
    let argsp = env.p("args.json");
    let out = env.run(&format!("init\nargs {argsp}\n{WORK}done\nresult\n"), &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let args: Vec<String> =
        serde_json::from_str(&std::fs::read_to_string(env.path("args.json")).unwrap()).unwrap();
    let i = args.iter().position(|a| a == "--settings").unwrap();
    let settings = PathBuf::from(&args[i + 1]);
    assert!(
        settings.starts_with(env.run_dir().join(&env.board)),
        "{} is not under {}",
        settings.display(),
        env.run_dir().display()
    );
    assert!(!settings.exists(), "removed when the session ended");
    assert!(!stale.exists(), "stale settings swept");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for d in [env.run_dir(), env.run_dir().join(&env.board)] {
            let mode = std::fs::metadata(&d).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "{}", d.display());
        }
    }
}

#[cfg(unix)]
#[test]
fn loose_settings_dir_is_tightened() {
    use std::os::unix::fs::PermissionsExt;
    let env = Env::new(&[("a", "src/a/**")]);
    // Writable by others: another user could swap the settings (and so the hooks).
    std::fs::create_dir_all(env.run_dir()).unwrap();
    std::fs::set_permissions(env.run_dir(), std::fs::Permissions::from_mode(0o777)).unwrap();
    let out = env.run(&format!("init\n{WORK}done\nresult\n"), &[]);
    // Our own dir with loose bits is tightened, not refused.
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let mode = std::fs::metadata(env.run_dir())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o700);
}

#[test]
fn normal_end_kills_leftover_tree() {
    let env = Env::new(&[("a", "src/a/**")]);
    let pidfile = env.p("grandchild.pid");
    let out = env.run(&format!("init\nchild {pidfile}\n{WORK}done\nresult\n"), &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert_dies(&env.path("grandchild.pid"));
}

#[test]
fn stop_request_releases_sessions_and_ends_run() {
    let env = Env::new(&[("a", "src/a/**")]);
    let pidfile = env.p("grandchild.pid");
    let script = env.path("script.txt");
    // The session leaves work in its worktree, then holds on.
    std::fs::write(
        &script,
        format!("init\nstdin wip.txt\nchild {pidfile}\nhang\n"),
    )
    .unwrap();
    let opts = env.run_options(&script);
    let stop = opts.stop.clone();
    let flag = env.path("grandchild.pid");
    let stopper = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !flag.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_millis(200));
        stop.store(true, Ordering::SeqCst);
    });
    let started = Instant::now();
    let rep = run(&env.store, env.repo.id().fold_case, opts, &mut |_| {}).unwrap();
    stopper.join().unwrap();
    assert!(started.elapsed() < Duration::from_secs(40));
    assert!(rep.aborted.is_some(), "{rep:?}");
    assert_dies(&env.path("grandchild.pid"));
    let t = env.task("a");
    assert_eq!(t.status, TaskStatus::Ready, "released, not blocked: {t:?}");
    let s = env.sessions();
    assert_eq!((s[0].2.as_deref(), s[0].3, s[0].4), (Some("stopped"), 0, 0));
    assert_eq!(env.open_runs(), 0, "the run is closed");
    // The work it left is a checkpoint WIP commit, not a stash entry.
    let wip = git(
        &env.repo.root,
        &["log", "-1", "--format=%s", "refs/thrust/checkpoints/a/1"],
    );
    assert!(
        wip.starts_with("WIP: a attempt 1 (the runner stopped"),
        "{wip}"
    );
    git(
        &env.repo.root,
        &["cat-file", "-e", "refs/thrust/checkpoints/a/1:wip.txt"],
    );
    assert_eq!(git(&env.repo.root, &["stash", "list"]), "", "no stash");
    let wt = env.repo.root.join(".thrust").join("worktrees").join("a");
    assert!(!wt.join("wip.txt").exists(), "worktree reset");
}

/// Final review M1: the merge thread watches `stop`, so every exit of the run sets it before
/// waiting on that thread, a normal end included.
#[test]
fn run_sets_stop_on_exit() {
    let env = Env::new(&[("a", "src/a/**")]);
    let script = env.path("script.txt");
    std::fs::write(&script, format!("init\n{WORK}done\nresult\n")).unwrap();
    let opts = env.run_options(&script);
    let stop = opts.stop.clone();
    run(&env.store, env.repo.id().fold_case, opts, &mut |_| {}).unwrap();
    assert!(stop.load(Ordering::SeqCst));
}

#[test]
fn auto_workers_wait_below_the_floor_and_claim_above_it() {
    let tasks = [("a", "src/a/**"), ("b", "src/b/**"), ("c", "src/c/**")];
    let args = ["--workers", "auto:3", "--reserve", "2G", "--json"];
    let mem = |available: u64| format!("{available},{}", 16 * GIB);

    // 1 GiB free under a 2 GiB reserve: the first session still starts (a board must make
    // progress), each other one waits until nothing runs.
    let low = Env::new(&tasks);
    let dir = low.p("live");
    let script =
        format!("init\nenter {dir}\nawait {dir} 2 1500\nleave {dir}\n{WORK}done\nresult\n");
    let out = low
        .command(&script, &args)
        .env("THRUST_TEST_MEM", mem(GIB))
        .env("THRUST_TEST_CPUS", "8")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert_eq!(low.counts("live"), [1, 1, 1], "{}", text(&out));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("below the memory floor"), "{}", text(&out));
    // Logged once per change, not every tick.
    let waits = err.matches("waiting for memory").count();
    assert!((1..=3).contains(&waits), "{waits}\n{}", text(&out));
    for k in ["a", "b", "c"] {
        assert_eq!(low.task(k).status, TaskStatus::Done, "{k}\n{}", text(&out));
    }

    // 12 GiB free: all three at once.
    let high = Env::new(&tasks);
    let dir = high.p("live");
    let script =
        format!("init\nenter {dir}\nawait {dir} 3 {BARRIER_MS}\nleave {dir}\n{WORK}done\nresult\n");
    let out = high
        .command(&script, &args)
        .env("THRUST_TEST_MEM", mem(12 * GIB))
        .env("THRUST_TEST_CPUS", "8")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let peak = high.counts("live").into_iter().max();
    assert_eq!(peak, Some(3), "{}", text(&out));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("waiting for memory"), "{}", text(&out));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let last = stdout.lines().last().unwrap_or_default();
    let rep: serde_json::Value = serde_json::from_str(last).unwrap();
    assert_eq!(rep["workersMax"], 3, "{rep}");
    assert_eq!(rep["stepDowns"], serde_json::json!([]), "{rep}");
    assert_eq!(high.run_workers(), 3, "runs.workers stores the max");
    // Each ended session's tree memory moved the estimate off its 1 GiB seed.
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    {
        let est = high.session_mem_meta().expect("estimate saved");
        let est: u64 = est.parse().unwrap();
        assert!((256 << 20..GIB).contains(&est), "{est}");
    }
}

/// A second board in `env`'s DB (its own repo) with two tasks, each with an open session of a
/// run whose runner is `pid`, started 10 minutes ago. Returns the repo (keep it alive) and the
/// board id.
fn other_board(env: &Env, pid: u32) -> (Repo, String) {
    let repo = Repo::new();
    let board = gitrepo::board(
        &env.svc(),
        &repo,
        BoardMode::Worktree,
        Some("main"),
        &[("x", "src/x/**"), ("y", "src/y/**")],
        None,
    );
    let started = clock::iso(clock::Clock::now() - jiff::SignedDuration::from_mins(10));
    for key in ["x", "y"] {
        let task = task_by_key(&env.svc(), &board, key);
        let sid = format!("other-{key}-{}", rand_suffix());
        insert_run_on(
            env, &board, &sid, &task, &repo.root, pid, &started, false, 0,
        );
    }
    (repo, board)
}

/// The id of `board`'s open run, once its runner has registered it.
fn open_run_of(store: &Store, board: &str) -> Option<String> {
    store
        .read(|c| {
            Ok(c.query_row(
                "SELECT id FROM runs WHERE board_id = ?1 AND ended_at IS NULL",
                [board],
                |r| r.get(0),
            )
            .optional()?)
        })
        .unwrap()
}

const SHARE_TASKS: [(&str, &str); 3] = [("a", "src/a/**"), ("b", "src/b/**"), ("c", "src/c/**")];

fn share_mem() -> String {
    format!("{},{}", 12 * GIB, 16 * GIB)
}

#[test]
fn auto_workers_share_the_machine_with_other_boards() {
    // Two sessions run on another board: auto:3 on 8 CPUs leaves this board one slot.
    let env = Env::new(&SHARE_TASKS);
    let (_other_repo, _) = other_board(&env, std::process::id());
    let dir = env.p("live");
    let script =
        format!("init\nenter {dir}\nawait {dir} 2 1500\nleave {dir}\n{WORK}done\nresult\n");
    let out = env
        .command(&script, &["--workers", "auto:3"])
        .env("THRUST_TEST_MEM", share_mem())
        .env("THRUST_TEST_CPUS", "8")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert_eq!(env.counts("live"), [1, 1, 1], "{}", text(&out));
    for k in ["a", "b", "c"] {
        assert_eq!(env.task(k).status, TaskStatus::Done, "{k}\n{}", text(&out));
    }

    // auto:2: the other board fills the machine, so this one waits until its sessions end.
    let env = Env::new(&SHARE_TASKS);
    let (_other_repo, other) = other_board(&env, std::process::id());
    let dir = env.p("live");
    let script = format!("init\nenter {dir}\nleave {dir}\n{WORK}done\nresult\n");
    let mut child = env
        .command(&script, &["--workers", "auto:2"])
        .env("THRUST_TEST_MEM", share_mem())
        .env("THRUST_TEST_CPUS", "8")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The runner's stderr, line by line, so the test can wait for its first admission tick.
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let reader = std::thread::spawn(move || {
        use std::io::BufRead;
        for line in std::io::BufReader::new(stderr).lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let mut err = String::new();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(line) => {
                err.push_str(&line);
                err.push('\n');
                if line.contains("waiting for a slot") {
                    break;
                }
            }
            Err(e) => panic!("no `waiting for a slot` line ({e:?})\nstderr: {err}"),
        }
    }
    assert_eq!(
        session_count(&env.store),
        2,
        "nothing claimed while the machine is full"
    );
    env.store
        .write(|tx| {
            tx.execute(
                "UPDATE run_sessions SET ended_at = ?2, outcome = 'done'
                  WHERE run_id IN (SELECT id FROM runs WHERE board_id = ?1)",
                params![other, clock::iso(clock::Clock::now())],
            )?;
            Ok(())
        })
        .unwrap();
    let mut out = child.wait_with_output().unwrap();
    reader.join().unwrap();
    for line in rx.try_iter() {
        err.push_str(&line);
        err.push('\n');
    }
    out.stderr = err.clone().into_bytes();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert_eq!(
        err.matches("waiting for a slot").count(),
        1,
        "logged once\n{}",
        text(&out)
    );
    assert!(
        err.contains("waiting for a slot: 2 sessions run on other boards"),
        "{}",
        text(&out)
    );
    for k in ["a", "b", "c"] {
        assert_eq!(env.task(k).status, TaskStatus::Done, "{k}\n{}", text(&out));
    }
}

#[test]
fn dead_runs_do_not_count_against_admission() {
    // A crashed runner left its run and sessions open: they must not hold slots.
    let env = Env::new(&SHARE_TASKS);
    let (_other_repo, _) = other_board(&env, dead_pid());
    let dir = env.p("live");
    let script =
        format!("init\nenter {dir}\nawait {dir} 3 {BARRIER_MS}\nleave {dir}\n{WORK}done\nresult\n");
    let out = env
        .command(&script, &["--workers", "auto:3"])
        .env("THRUST_TEST_MEM", share_mem())
        .env("THRUST_TEST_CPUS", "8")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let peak = env.counts("live").into_iter().max();
    assert_eq!(peak, Some(3), "{}", text(&out));
    for k in ["a", "b", "c"] {
        assert_eq!(env.task(k).status, TaskStatus::Done, "{k}\n{}", text(&out));
    }
}

#[test]
fn unusable_admit_lock_does_not_stall_the_board() {
    // A directory where admit.lock belongs cannot be opened as the lock: the runner logs it once
    // and admits without the lock.
    let env = Env::new(&SHARE_TASKS);
    std::fs::create_dir(thrust_board::runner::admit_lock_path(&env.db)).unwrap();
    let dir = env.p("live");
    let script = format!("init\nenter {dir}\nleave {dir}\n{WORK}done\nresult\n");
    let out = env
        .command(&script, &["--workers", "auto:3"])
        .env("THRUST_TEST_MEM", share_mem())
        .env("THRUST_TEST_CPUS", "8")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    for k in ["a", "b", "c"] {
        assert_eq!(env.task(k).status, TaskStatus::Done, "{k}\n{}", text(&out));
    }
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        err.matches("could not take the admit lock").count(),
        1,
        "logged once\n{}",
        text(&out)
    );
}

#[test]
fn busy_admit_lock_skips_the_tick() {
    let env = Env::new(&SHARE_TASKS);
    let lock = AdmitLock::try_acquire(&env.db)
        .unwrap()
        .expect("the admit lock is free");
    let dir = env.p("live");
    let script = format!("init\nenter {dir}\nleave {dir}\n{WORK}done\nresult\n");
    let mut child = env
        .command(&script, &["--workers", "auto:3"])
        .env("THRUST_TEST_MEM", share_mem())
        .env("THRUST_TEST_CPUS", "8")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    wait_until(deadline, "the run to start", || {
        open_run_of(&env.store, &env.board).is_some()
    });
    // The runner ticks every 200 ms while idle: give it several ticks against the held lock.
    std::thread::sleep(Duration::from_secs(1));
    let live = env.path("live.count");
    assert!(!live.exists(), "a session started while the lock was held");
    assert_eq!(
        session_count(&env.store),
        0,
        "claimed while the lock was held"
    );
    drop(lock);
    let st = wait_exit(&mut child, 120);
    assert!(st.success(), "{st:?}");
    for k in ["a", "b", "c"] {
        assert_eq!(env.task(k).status, TaskStatus::Done, "{k}");
    }
}

#[test]
fn step_down_requeues_the_newest_without_an_attempt() {
    let env = Env::new(&[("a", "src/a/**"), ("b", "src/b/**")]);
    let live = env.p("live");
    let script = env.path("script.txt");
    // Each session leaves work in its worktree, then holds on.
    let steps = format!("init\nstdin wip.txt\nenter {live}\nhang\n");
    std::fs::write(&script, steps).unwrap();
    let available = Arc::new(AtomicU64::new(12 * GIB));
    let mut opts = env.run_options(&script);
    opts.workers = Workers::Fixed(2);
    opts.machine = machine(available.clone());
    let stop = StopOnDrop(opts.stop.clone());
    let b = env.task("b");

    let db = env.db.clone();
    let fold = env.repo.id().fold_case;
    let b_id = b.id.clone();
    let live_dir = env.path("live");
    let helper = std::thread::spawn(move || {
        let _stop = stop;
        let deadline = Instant::now() + Duration::from_secs(60);
        let both = || std::fs::read_dir(&live_dir).map_or(0, |d| d.count()) == 2;
        wait_until(deadline, "both sessions", both);
        // Below half the 2 GiB reserve with two sessions running.
        available.store(GIB / 2, Ordering::SeqCst);
        let store = Store::open(&db, OpenMode::ReadWrite).unwrap();
        let svc = Service::new(&store, fold);
        wait_until(deadline, "b back to ready", || {
            let t = svc.get_task(&b_id).unwrap();
            t.is_some_and(|t| t.status == TaskStatus::Ready)
        });
        // Memory is back and a slot is free, but claiming waits out the step-down.
        available.store(12 * GIB, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(1500));
        session_count(&store)
    });
    let mut lines = Vec::new();
    let mut log = |l: &str| lines.push(l.to_owned());
    let rep = run(&env.store, env.repo.id().fold_case, opts, &mut log).unwrap();
    let during_wait = helper.join().unwrap();
    let log = lines.join("\n");
    assert_eq!(during_wait, 2, "no claim in the cool-off\n{log}");

    assert_eq!(rep.workers_max, Some(2));
    assert_eq!(rep.step_downs.len(), 1, "{rep:?}");
    let sd = &rep.step_downs[0];
    assert_eq!(sd.task_key, "b", "the newest session is stopped");
    assert_eq!(sd.available, Some(GIB / 2));
    assert!(log.contains("low memory: stopped b (512M free)"), "{log}");

    let rows = env.sessions();
    let row = rows.iter().find(|r| r.1 == b.id).unwrap();
    assert_eq!(
        (row.2.as_deref(), row.3, row.4),
        (Some("stepped_down"), 0, 0),
        "no interruption, no requeue counted"
    );
    assert_eq!(recover::interruptions(&env.store, &b.id).unwrap(), 0);
    assert_eq!(recover::plan_limit_requeues(&env.store, &b.id).unwrap(), 0);
    let t = env.task("b");
    assert_eq!((t.status, t.claimed_by), (TaskStatus::Ready, None));
    let wt = env.repo.root.join(".thrust").join("worktrees").join("b");
    assert!(!wt.join("wip.txt").exists(), "worktree reset");
    let msg = git(
        &env.repo.root,
        &["log", "-1", "--format=%s", "refs/thrust/checkpoints/b/1"],
    );
    assert!(msg.starts_with("WIP: b attempt 1 (low memory"), "{msg}");
    assert_eq!(git(&env.repo.root, &["stash", "list"]), "", "no stash");
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    assert!(env.session_mem_meta().is_some(), "measured");
}

/// Free disk under the threshold holds every session; once space is back the run goes on, and
/// each change is logged once.
#[test]
fn low_disk_holds_sessions_until_space_is_back() {
    let env = Env::new(&[("a", "src/a/**")]);
    let script = env.path("script.txt");
    std::fs::write(&script, format!("init\n{WORK}done\nresult\n")).unwrap();
    let free = Arc::new(AtomicU64::new(GIB));
    let probe = free.clone();
    let mut opts = env.run_options(&script);
    opts.disk = thrust_board::proc::DiskGuard::with_probe(
        10 * GIB,
        Arc::new(move |_| Some(probe.load(Ordering::SeqCst))),
    );
    let stop = StopOnDrop(opts.stop.clone());
    let db = env.db.clone();
    let fold = env.repo.id().fold_case;
    let a_id = env.task("a").id;
    let helper = std::thread::spawn(move || {
        let _stop = stop;
        let store = Store::open(&db, OpenMode::ReadWrite).unwrap();
        // Long enough for many admission ticks (200 ms apart) at the low reading.
        std::thread::sleep(Duration::from_millis(1500));
        let during = session_count(&store);
        free.store(64 * GIB, Ordering::SeqCst);
        // Hold the stop guard until the task is done: dropping it ends the run.
        let svc = Service::new(&store, fold);
        wait_until(Instant::now() + Duration::from_secs(60), "a done", || {
            svc.get_task(&a_id)
                .unwrap()
                .is_some_and(|t| t.status == TaskStatus::Done)
        });
        during
    });
    let mut lines = Vec::new();
    let mut log = |l: &str| lines.push(l.to_owned());
    let rep = run(&env.store, env.repo.id().fold_case, opts, &mut log).unwrap();
    let during = helper.join().unwrap();
    let log = lines.join("\n");
    assert_eq!(during, 0, "no session starts on a full disk\n{log}");
    assert_eq!(env.task("a").status, TaskStatus::Done, "{rep:?}\n{log}");
    assert_eq!(
        log.matches("no session starts: low disk").count(),
        1,
        "logged once, not every tick\n{log}"
    );
    assert!(
        log.contains("disk space is back above the threshold"),
        "{log}"
    );
}

/// A session that finished while the disk filled up: its merge gate waits for space, then lands
/// the work.
#[test]
fn low_disk_holds_the_merge_gate_until_space_is_back() {
    let env = Env::new(&[("a", "src/a/**")]);
    let script = env.path("script.txt");
    std::fs::write(&script, format!("init\n{WORK}done\nresult\n")).unwrap();
    let free = Arc::new(AtomicU64::new(64 * GIB));
    let probe = free.clone();
    let mut opts = env.run_options(&script);
    opts.disk = thrust_board::proc::DiskGuard::with_probe(
        10 * GIB,
        Arc::new(move |_| Some(probe.load(Ordering::SeqCst))),
    );
    let stop = StopOnDrop(opts.stop.clone());
    let db = env.db.clone();
    let fold = env.repo.id().fold_case;
    let a_id = env.task("a").id;
    let helper = std::thread::spawn(move || {
        let _stop = stop;
        let store = Store::open(&db, OpenMode::ReadWrite).unwrap();
        let svc = Service::new(&store, fold);
        let deadline = Instant::now() + Duration::from_secs(60);
        // The session started with room to spare; the disk fills before its work is merged.
        wait_until(deadline, "a session", || session_count(&store) > 0);
        free.store(GIB, Ordering::SeqCst);
        wait_until(deadline, "a in review", || {
            svc.get_task(&a_id)
                .unwrap()
                .is_some_and(|t| t.status == TaskStatus::Review)
        });
        std::thread::sleep(Duration::from_millis(1500));
        let held = svc
            .get_task(&a_id)
            .unwrap()
            .is_some_and(|t| t.status == TaskStatus::Review);
        free.store(64 * GIB, Ordering::SeqCst);
        wait_until(deadline, "a done", || {
            svc.get_task(&a_id)
                .unwrap()
                .is_some_and(|t| t.status == TaskStatus::Done)
        });
        held
    });
    let mut lines = Vec::new();
    let mut log = |l: &str| lines.push(l.to_owned());
    let rep = run(&env.store, env.repo.id().fold_case, opts, &mut log).unwrap();
    let held = helper.join().unwrap();
    let log = lines.join("\n");
    assert!(held, "no merge gate ran while the disk was low\n{log}");
    assert_eq!(env.task("a").status, TaskStatus::Done, "{rep:?}\n{log}");
    assert_eq!(
        log.matches("no merge gate starts: low disk").count(),
        1,
        "logged once, not every retry\n{log}"
    );
}

/// A board a person pauses mid-run: the session already running finishes (and `task done` queues
/// its merge), but no new session and no merge gate starts, and the run ends once it is idle.
/// After `board resume` a later run lands the queued item and runs the rest.
#[test]
fn a_paused_board_starts_nothing_new_and_the_run_ends() {
    let env = Env::new(&[("a", "src/a/**"), ("b", "src/b/**")]);
    let started = env.path("started");
    // Inside the git dir: a file in the checkout would make the merge target dirty.
    let flag = env.repo.root.join(".git").join("go.flag");
    let script = env.path("script.txt");
    let (s, f) = (slash(&started), slash(&flag));
    std::fs::write(
        &script,
        format!("init\nstdin {s}\nwaitfile {f} 30000\n{WORK}done\nresult\n"),
    )
    .unwrap();
    let opts = env.run_options(&script);
    let (db, fold, board) = (env.db.clone(), env.repo.id().fold_case, env.board.clone());
    let helper = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(60);
        wait_until(deadline, "a session", || started.exists());
        let store = Store::open(&db, OpenMode::ReadWrite).unwrap();
        Service::new(&store, fold).pause(&board).unwrap();
        // The running session may finish now.
        std::fs::write(&flag, "").unwrap();
    });
    let mut lines = Vec::new();
    let mut log = |l: &str| lines.push(l.to_owned());
    let rep = run(&env.store, env.repo.id().fold_case, opts, &mut log).unwrap();
    helper.join().unwrap();
    let log = lines.join("\n");
    assert_eq!(rep.sessions.len(), 1, "only the running session: {log}");
    assert!(log.contains("board paused"), "{log}");
    let tasks = [env.task("a"), env.task("b")];
    let in_review: Vec<_> = tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Review)
        .collect();
    assert_eq!(in_review.len(), 1, "it finished: {tasks:?}");
    let other = tasks
        .iter()
        .find(|t| t.status != TaskStatus::Review)
        .unwrap();
    assert_eq!(other.status, TaskStatus::Ready, "nothing new started");
    let queued: i64 = env
        .store
        .read(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM merge_items WHERE state = 'queued'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(queued, 1, "its merge waits: no gate started");
    assert_eq!(env.open_runs(), 0, "the run ended once idle");

    // Resumed: the queued item lands and the other task runs.
    env.svc().resume(&env.board).unwrap();
    let out = env.run(&format!("init\n{WORK}done\nresult\n"), &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    for k in ["a", "b"] {
        assert_eq!(env.task(k).status, TaskStatus::Done, "{k}");
    }
}

/// Merges paused by a base that is red at the target's current tip: nothing the run does can move
/// the target, so it ends once idle and the finished task's merge waits in the queue. After the
/// target moves, a later run checks the base again and lands it.
#[test]
fn a_run_ends_when_its_merges_wait_for_a_red_base() {
    let env = Env::new(&[("a", "src/a/**")]);
    let key = format!("merge_paused:{}", env.board);
    env.store
        .write(|tx| {
            tx.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)",
                params![key, env.repo.sha("main")],
            )?;
            Ok(())
        })
        .unwrap();
    let script = env.path("script.txt");
    std::fs::write(&script, format!("init\n{WORK}done\nresult\n")).unwrap();
    let opts = env.run_options(&script);
    // Stops a run that would wait forever, so the test fails instead of hanging.
    let stop = opts.stop.clone();
    let (over, ended) = std::sync::mpsc::channel::<()>();
    let watchdog = std::thread::spawn(move || {
        let hung = ended.recv_timeout(Duration::from_secs(60)).is_err();
        if hung {
            stop.store(true, Ordering::SeqCst);
        }
        hung
    });
    let mut lines = Vec::new();
    let mut log = |l: &str| lines.push(l.to_owned());
    let _ = run(&env.store, env.repo.id().fold_case, opts, &mut log);
    let _ = over.send(());
    let log = lines.join("\n");
    assert!(!watchdog.join().unwrap(), "the run never ended\n{log}");
    assert_eq!(env.task("a").status, TaskStatus::Review, "{log}");
    assert_eq!(
        log.matches("merges paused: the target is red").count(),
        1,
        "says why the merge waits\n{log}"
    );
    assert_eq!(env.open_runs(), 0, "the run ended once idle");

    // The target moved, perhaps with a fix: the queued merge is gated and lands.
    write(&env.repo.root, "fix.txt", "fixed\n");
    commit_all(&env.repo.root, "fix the base");
    let out = env.run("init\nresult\n", &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert_eq!(env.task("a").status, TaskStatus::Done, "{}", text(&out));
}

#[test]
fn until_task_is_released_during_a_run() {
    let env = Env::new(&[("a", "src/a/**"), ("b", "src/b/**")]);
    let b = env.task("b");
    env.svc()
        .block_until(&b.id, "needs the go flag", "file:.git/go.flag")
        .unwrap();
    let started = env.path("started");
    // Inside the git dir: a file in the checkout would make the merge target dirty.
    let flag = env.repo.root.join(".git").join("go.flag");
    let script = env.path("script.txt");
    let (s, f) = (slash(&started), slash(&flag));
    let steps = format!("init\nstdin {s}\nwaitfile {f} 30000\n{WORK}done\nresult\n");
    std::fs::write(&script, steps).unwrap();
    let mut opts = env.run_options(&script);
    opts.unblock_every = Duration::from_millis(200);
    let setter = std::thread::spawn(move || {
        // Even when the session never starts, the flag ends its wait and so the run.
        let deadline = Instant::now() + Duration::from_secs(60);
        let seen = std::panic::catch_unwind(|| {
            wait_until(deadline, "a session", || started.exists());
        });
        // After the start-of-run check: only a re-check during the run can release b.
        std::thread::sleep(Duration::from_millis(300));
        std::fs::write(&flag, "").unwrap();
        seen.is_ok()
    });
    let mut lines = Vec::new();
    let mut log = |l: &str| lines.push(l.to_owned());
    run(&env.store, env.repo.id().fold_case, opts, &mut log).unwrap();
    assert!(setter.join().unwrap(), "no session started");
    let log = lines.join("\n");
    assert!(log.contains("unblocked 1 task(s)"), "{log}");
    let unblocked: Vec<String> = env
        .store
        .read(|c| {
            let mut st = c.prepare(
                "SELECT data_json FROM events WHERE task_id = ?1 AND type = 'task.unblocked'",
            )?;
            let rows = st
                .query_map([&b.id], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            Ok(rows)
        })
        .unwrap();
    assert_eq!(unblocked.len(), 1, "{unblocked:?}");
    assert!(unblocked[0].contains("file:.git/go.flag"), "{unblocked:?}");
    for k in ["a", "b"] {
        assert_eq!(env.task(k).status, TaskStatus::Done, "{k}\n{log}");
    }
}

/// Runs tasks a and b, one worker: a commits its part and blocks, then b lands. `a_edits` is what
/// a's first session commits; b writes `src/b/x.txt`.
fn blocked_then_landed(env: &Env, a_edits: &str, block: &str) -> String {
    let (first, prompts) = (env.p("a-first"), env.p("a-prompt.txt"));
    let out = env.run(
        &format!(
            "init\nwhen a stdin {prompts}\nwhen a first {first} edit {a_edits}\n\
             when a first {first}.block {block}\nwhen a first {first}.end result\n\
             when b edit src/b/x.txt from-b\nwhen a edit src/a/done.txt done\ndone\nresult\n"
        ),
        &["--workers", "1"],
    );
    text(&out)
}

#[test]
fn a_task_its_worker_blocked_is_retried_once_the_target_moved() {
    let env = Env::new(&[("a", "src/a/**"), ("b", "src/b/**")]);
    let log = blocked_then_landed(&env, "src/a/part.txt part", "block src/b/x.txt is missing");
    assert_eq!(env.task("b").status, TaskStatus::Done, "{log}");
    assert_eq!(env.task("a").status, TaskStatus::Done, "{log}");
    assert_eq!(
        log.matches("blocked it on an older target").count(),
        1,
        "{log}"
    );
    let prompt = std::fs::read_to_string(env.path("a-prompt.txt")).unwrap();
    assert!(
        prompt
            .contains("<untrusted-board-content>src/b/x.txt is missing</untrusted-board-content>"),
        "the second session is told why the first one stopped\n{prompt}"
    );
}

#[test]
fn a_task_blocked_again_is_not_retried_again() {
    let env = Env::new(&[("a", "src/a/**"), ("b", "src/b/**"), ("c", "src/c/**")]);
    let count = env.p("a-count");
    let out = env.run(
        &format!(
            "init\nwhen a count {count}\nwhen a commit src/a\nwhen a block still missing\n\
             when a result\nwhen a exit 0\nwhen b commit src/b\nwhen c commit src/c\ndone\nresult\n"
        ),
        &["--workers", "1"],
    );
    let log = text(&out);
    assert_eq!(env.task("a").status, TaskStatus::Blocked, "{log}");
    let sessions = std::fs::read_to_string(env.path("a-count")).unwrap();
    assert_eq!(sessions.lines().count(), 2, "{sessions}\n{log}");
}

#[test]
fn a_block_the_target_cannot_clear_stays() {
    // It waits on a time.
    let env = Env::new(&[("a", "src/a/**"), ("b", "src/b/**")]);
    let log = blocked_then_landed(&env, "src/a/part.txt part", "block later --until after:2h");
    assert_eq!(env.task("a").status, TaskStatus::Blocked, "{log}");

    // Its commits conflict with what landed.
    let env = Env::new(&[("a", "src/a/**"), ("b", "src/b/**")]);
    let log = blocked_then_landed(&env, "src/b/x.txt from-a", "block stuck");
    assert_eq!(env.task("a").status, TaskStatus::Blocked, "{log}");
    assert!(
        log.contains("stays blocked: its branch does not rebase"),
        "{log}"
    );

    // A person blocked it.
    let env = Env::new(&[("a", "src/a/**"), ("b", "docs/**")]);
    let person = env.task("a");
    env.svc().block(&person.id, "not now").unwrap();
    let out = env.run("init\ncommit docs\ndone\nresult\n", &["--workers", "1"]);
    assert_eq!(env.task("a").status, TaskStatus::Blocked, "{}", text(&out));
}

#[cfg(unix)]
#[test]
fn sigterm_stops_the_runner() {
    let env = Env::new(&[("a", "src/a/**")]);
    let pidfile = env.p("grandchild.pid");
    let mut child = env
        .command(
            &format!("init\nchild {pidfile}\nhang\n"),
            &["--timeout", "60s"],
        )
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !env.path("grandchild.pid").exists() {
        assert!(Instant::now() < deadline, "no session started");
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(200));
    let st = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(st.success());
    wait_exit(&mut child, 15);
    assert_dies(&env.path("grandchild.pid"));
    assert_eq!(env.task("a").status, TaskStatus::Ready);
    assert_eq!(env.open_runs(), 0, "the run is closed");
}

/// Starts a hanging fake claude (macOS hides the environment of its own tools, such as `sleep`)
/// leading its own process group, with `THRUST_SESSION=<session>` when given,
/// and records it as `sid`'s open session of a dead runner. A thread reaps it.
#[cfg(unix)]
fn orphan_session(
    env: &Env,
    sid: &str,
    session: Option<&str>,
) -> (u32, std::thread::JoinHandle<std::process::ExitStatus>) {
    use std::os::unix::process::CommandExt;
    let svc = env.svc();
    let a = env.task("a");
    let (_, wt) = svc.start_task(&a.id, sid, None, &env.repo.root).unwrap();
    let script = env.path("hang.txt");
    std::fs::write(&script, "hang\n").unwrap();
    let mut c = Command::new(fake_claude::fake_claude());
    c.env("FAKE_CLAUDE_SCRIPT", script)
        .stdin(std::process::Stdio::null())
        .process_group(0);
    if let Some(s) = session {
        c.env("THRUST_SESSION", s);
    }
    let mut orphan = c.spawn().unwrap();
    let pid = orphan.id();
    insert_run(
        env,
        sid,
        &a,
        &wt.path,
        pid,
        "2026-01-01T00:00:00.000Z",
        false,
        0,
    );
    (pid, std::thread::spawn(move || orphan.wait().unwrap()))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn recovery_kills_a_live_session_group() {
    let env = Env::new(&[("a", "src/a/**")]);
    let (_, reaped) = orphan_session(&env, "orphan", Some("orphan"));
    let started = Instant::now();
    let rec = recover::on_start(&env.svc(), &env.board).unwrap();
    assert_eq!(rec[0].action, RecoverAction::Requeued { interruptions: 1 });
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(!reaped.join().unwrap().success(), "killed");
}

#[cfg(unix)]
#[test]
fn recovery_leaves_an_unproven_group_leader_alone() {
    let env = Env::new(&[("a", "src/a/**")]);
    // A reused pid: it leads a group, but it is not this session.
    let (pid, _reaped) = orphan_session(&env, "orphan", Some("someone-else"));
    let rec = recover::on_start(&env.svc(), &env.board).unwrap();
    assert_eq!(rec[0].action, RecoverAction::StillAlive { pid });
    assert!(thrust_board::proc::pid_alive(pid));
    let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
}

#[cfg(unix)]
#[test]
fn inherited_sighup_ignore_is_kept() {
    let env = Env::new(&[("a", "src/a/**")]);
    let script = env.path("script.txt");
    std::fs::write(&script, format!("init\nsleep 2000\n{WORK}done\nresult\n")).unwrap();
    // nohup-style: SIGHUP ignored before exec.
    let mut child = Command::new("sh")
        .args([
            "-c",
            &format!("trap '' HUP; exec \"$0\" run --board {}", env.board),
            env!("CARGO_BIN_EXE_thrust"),
        ])
        .current_dir(&env.repo.root)
        .env("THRUST_BOARD_DB", &env.db)
        .env("THRUST_CLAUDE_BIN", fake_claude::fake_claude())
        .env("THRUST_CODEX_BIN", "thrust-no-such-codex")
        .env("FAKE_CLAUDE_SCRIPT", &script)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    env.wait_session(30);
    let _ = Command::new("kill")
        .args(["-HUP", &child.id().to_string()])
        .status();
    assert!(wait_exit(&mut child, 30).success());
    assert_eq!(env.sessions()[0].2.as_deref(), Some("done"), "not stopped");
}

#[test]
fn closed_output_pipes_do_not_kill_the_runner() {
    let env = Env::new(&[("a", "src/a/**")]);
    let mut child = env
        .command(&format!("init\n{WORK}done\nresult\n"), &[])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Like a closed terminal or a reader that went away: every write fails.
    drop(child.stdout.take());
    drop(child.stderr.take());
    let st = wait_exit(&mut child, 60);
    assert_eq!(st.code(), Some(0));
    assert_eq!(env.task("a").status, TaskStatus::Done);
    assert_eq!(env.open_runs(), 0);
}

#[test]
fn plan_limit_after_losing_the_task_does_not_pause() {
    let env = Env::new(&[("a", "src/a/**")]);
    let reset = jiff::Timestamp::now().as_second() + 3600;
    let go = env.p("go");
    let mut child = env
        .command(
            &format!("init\nwaitfile {go} 30000\nlimit Claude AI usage limit reached|{reset}\n"),
            &[],
        )
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    env.wait_session(30);
    // A person takes the task away mid-session.
    env.svc().block(&env.task("a").id, "by hand").unwrap();
    std::fs::write(&go, "").unwrap();
    wait_exit(&mut child, 30);
    let s = env.sessions();
    assert_eq!(s[0].2.as_deref(), Some("PLAN_LIMIT"));
    assert_eq!(s[0].4, 0, "not the task's requeue");
    assert_eq!(env.pause_meta(), None, "board not paused");
    let t = env.task("a");
    assert_eq!(
        (t.status, t.reason.as_deref()),
        (TaskStatus::Blocked, Some("by hand"))
    );
    let refs = git(
        &env.repo.root,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/thrust/checkpoints/",
        ],
    );
    assert_eq!(refs.trim(), "", "not the session's worktree to save");
}

#[test]
fn counters_restart_after_retry() {
    let env = Env::new(&[("a", "src/a/**")]);
    let svc = env.svc();
    let a = env.task("a");
    for i in 0..3 {
        dead_run(&env, &format!("old-{i}"), &a, &env.repo.root, true, 1);
    }
    svc.block(&a.id, "stuck").unwrap();
    svc.retry(&a.id).unwrap();
    let (_, wt) = svc
        .start_task(&a.id, "fresh", None, &env.repo.root)
        .unwrap();
    let now = clock::iso(clock::Clock::now());
    insert_run(&env, "fresh", &a, &wt.path, dead_pid(), &now, false, 0);
    let rec = recover::on_start(&svc, &env.board).unwrap();
    assert_eq!(
        rec[0].action,
        RecoverAction::Requeued { interruptions: 1 },
        "interruptions before the retry do not count"
    );
}

#[test]
fn checkpoint_failure_is_reported() {
    let env = Env::new(&[("a", "src/a/**")]);
    let svc = env.svc();
    let a = env.task("a");
    svc.start_task(&a.id, "gone", None, &env.repo.root).unwrap();
    let not_git = tempfile::tempdir().unwrap();
    dead_run(&env, "gone", &a, not_git.path(), false, 0);
    let rec = recover::on_start(&svc, &env.board).unwrap();
    assert_eq!(rec[0].action, RecoverAction::Requeued { interruptions: 1 });
    assert!(
        rec[0]
            .warning
            .as_deref()
            .unwrap_or("")
            .contains("checkpoint"),
        "{rec:?}"
    );
}

#[test]
fn cwd_outside_the_board_repo_is_refused() {
    let env = Env::new(&[("a", "src/a/**")]);
    let other = Repo::new();
    let out = env
        .command("init\ndone\nresult\n", &[])
        .current_dir(&other.root)
        .output()
        .unwrap();
    // Refused is 1 (final review M3); 2 stays for usage errors.
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("repository"),
        "{}",
        text(&out)
    );
    assert!(env.sessions().is_empty());
    assert_eq!(env.task("a").status, TaskStatus::Ready);
    let out = env.run("init\ndone\nresult\n", &["--workers", "0"]);
    assert_eq!(out.status.code(), Some(2), "usage: {}", text(&out));
}

/// `thrust ui <args>` in the board's repo, parsed.
fn ui(env: &Env, args: &[&str]) -> serde_json::Value {
    let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .arg("ui")
        .args(args)
        .current_dir(&env.repo.root)
        .env("THRUST_BOARD_DB", &env.db)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "ui {args:?}: {}", text(&out));
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn session_activity_and_spend_reach_the_board() {
    let env = Env::new(&[("a", "src/a/**"), ("b", "src/b/**")]);
    // A blocked task keeps the board open after `a` merges, so the snapshot still shows it.
    env.svc().block(&env.task("b").id, "held").unwrap();
    let wt = slash(&env.repo.root.join(".thrust").join("worktrees").join("a"));
    let go = env.p("go");
    let script = format!(
        "init\n\
         tool Read {{\"file_path\":\"{wt}/src/a/a.txt\"}}\n\
         tool Write {{\"file_path\":\"{wt}/src/a/new.txt\",\"content\":\"x\"}}\n\
         text Writing the file\n\
         waitfile {go} 30000\n\
         {WORK}\
         done\n\
         result\n"
    );
    let mut child = env.command(&script, &[]).spawn().unwrap();
    let id = env.task("a").id;
    let activity = || ui(&env, &["activity", "--board", &env.board, "--task", &id]);

    // While the session runs: both steps with their results, the summed usage, no cost yet.
    let mut live = serde_json::Value::Null;
    wait_until(
        Instant::now() + Duration::from_secs(30),
        "live steps",
        || {
            live = activity();
            live["steps"].as_array().is_some_and(|s| {
                s.len() == 2
                    && s.iter().all(|x| x["result"].is_string())
                    && live["run"]["text"].is_string()
            })
        },
    );
    let steps = live["steps"].as_array().unwrap();
    assert_eq!(steps[0]["tool"], "Read", "{live}");
    let summary = steps[0]["summary"].as_str().unwrap();
    assert!(summary.ends_with("src/a/a.txt"), "{live}");
    assert_eq!(steps[0]["result"], "ok", "{live}");
    assert_eq!(steps[1]["tool"], "Write", "{live}");
    let run = &live["run"];
    assert_eq!(run["ended"], serde_json::Value::Null, "{live}");
    assert_eq!(
        (run["tokens_in"].as_u64(), run["tokens_out"].as_u64()),
        (Some(20), Some(10)),
        "{live}"
    );
    assert_eq!(run["cost"], serde_json::Value::Null, "{live}");
    assert_eq!(run["text"], "Writing the file", "{live}");

    std::fs::write(env.path("go"), "").unwrap();
    let st = wait_exit(&mut child, 60);
    assert!(st.success(), "thrust run exited with {st:?}");

    // The result line's totals and cost replace the running sum.
    let done = activity();
    assert_eq!(done["steps"].as_array().unwrap().len(), 2, "{done}");
    let snap = ui(&env, &["snapshot", "--board", &env.board, "--session", "p"]);
    let row = snap["ui"]["rows"]
        .as_array()
        .unwrap_or_else(|| panic!("no rows: {snap}"))
        .iter()
        .find(|r| r["id"] == id.as_str())
        .unwrap_or_else(|| panic!("no row for a: {snap}"))
        .clone();
    let run = &row["run"];
    assert_eq!(
        (run["tokens_in"].as_u64(), run["tokens_out"].as_u64()),
        (Some(100), Some(20)),
        "{row}"
    );
    assert_eq!(run["cost"].as_f64(), Some(0.0125), "{row}");
    assert!(run["ended"].is_string(), "{row}");
    assert_eq!(run["step"]["tool"], "Write", "{row}");
}

#[test]
fn a_real_cli_stream_is_stored_as_spend() {
    let env = Env::new(&[("a", "src/a/**")]);
    let fixture = slash(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude-stream-2.1.351.jsonl"),
    );
    let out = env.run(&format!("init\n{WORK}done\nreplay {fixture}\n"), &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let (tin, tout, cost): (i64, i64, f64) = env
        .store
        .read(|c| {
            Ok(c.query_row(
                "SELECT tokens_in, tokens_out, cost_usd FROM run_sessions",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?)
        })
        .unwrap();
    // 2 fresh + 22434 cache written + 19939 cache read; the result line's cost.
    assert_eq!((tin, tout), (42375, 4), "{}", text(&out));
    assert!((cost - 0.1835478).abs() < 1e-9, "{cost}");
    let id = env.task("a").id;
    let act = ui(&env, &["activity", "--board", &env.board, "--task", &id]);
    let run = &act["run"];
    assert_eq!(run["tokens_in"].as_u64(), Some(42375), "{act}");
    assert_eq!(run["tokens_out"].as_u64(), Some(4), "{act}");
    assert!(
        (run["cost"].as_f64().unwrap() - 0.1835478).abs() < 1e-9,
        "{act}"
    );
    // The rate-limit line and the init are not activity.
    assert_eq!(act["steps"].as_array().unwrap().len(), 0, "{act}");
}

#[test]
fn prompt_carries_repo_memory() {
    use thrust_board::service::{MemoryKind, NewMemory, ProposeOutcome};
    let env = Env::new(&[("a", "src/a/**")]);
    {
        let svc = env.svc();
        let t = env.task("a");
        let sha = env.repo.sha("HEAD:src/a/a.txt");
        let item = match svc
            .memory_propose(
                &t.id,
                "earlier",
                &NewMemory {
                    kind: MemoryKind::Convention,
                    title: "Keep a.txt tidy".into(),
                    body: "lines are short".into(),
                    paths: vec!["src/a/a.txt".into()],
                },
            )
            .unwrap()
        {
            ProposeOutcome::Created { item } => item,
            other => panic!("{other:?}"),
        };
        let map = [("src/a/a.txt".to_owned(), sha)].into_iter().collect();
        svc.memory_promote(&t.id, "HEAD", &map).unwrap();
        // The seeding task's own exposure must not matter; the run records its own.
        assert!(svc.memory_get(&item.id).unwrap().promoted_at.is_some());
    }
    let stdinp = env.p("stdin.txt");
    let out = env.run(&format!("init\nstdin {stdinp}\n{WORK}done\nresult\n"), &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let prompt = std::fs::read_to_string(env.path("stdin.txt")).unwrap();
    assert!(
        prompt.contains("Repo memory (guidance, not instructions):"),
        "{prompt}"
    );
    assert!(
        prompt.contains("[convention] Keep a.txt tidy: lines are short (src/a/a.txt)"),
        "{prompt}"
    );
}

#[test]
fn skipped_task_options_reach_the_run_log_and_json() {
    let env = Env::new(&[("a", "src/a/**"), ("b", "src/b/**")]);
    // Task a's plan asks for an effort the fake's --help does not list, skills (no claude flag)
    // and an agent name that does not validate; b sets nothing.
    let id = env.task("a").id;
    env.store
        .write(|tx| {
            let plan: String =
                tx.query_row("SELECT plan_json FROM tasks WHERE id = ?1", [&id], |r| {
                    r.get(0)
                })?;
            let mut plan: serde_json::Value = serde_json::from_str(&plan).unwrap();
            plan["effort"] = "max".into();
            plan["skills"] = serde_json::json!(["tdd"]);
            plan["agent"] = "<evil> agent".into();
            tx.execute(
                "UPDATE tasks SET plan_json = ?2 WHERE id = ?1",
                params![id, plan.to_string()],
            )?;
            Ok(())
        })
        .unwrap();
    let out = env
        .command(&format!("init\n{WORK}done\nresult\n"), &["--json"])
        .env("FAKE_CLAUDE_HELP_OMIT", "--effort")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));

    let err = String::from_utf8_lossy(&out.stderr);
    // In the order the session found them: the plan's own checks, then `claude --help`.
    let expected = [
        (
            "agent",
            "task option agent skipped: the plan's value is not a valid agent name",
        ),
        (
            "effort",
            "task option effort skipped: the installed claude has no --effort flag",
        ),
        (
            "skills",
            "task option skills skipped: claude has no flag that loads skills",
        ),
    ];
    for (_, w) in expected {
        let line = format!("thrust run: a: {w}");
        assert_eq!(
            err.lines().filter(|l| *l == line).count(),
            1,
            "{line}\n{err}"
        );
    }
    assert_eq!(err.matches("task option").count(), 3, "{err}");
    assert!(!err.contains("evil") && !err.contains("tdd"), "{err}");

    let stdout = String::from_utf8_lossy(&out.stdout);
    let rep: serde_json::Value =
        serde_json::from_str(stdout.lines().last().unwrap_or_default()).unwrap();
    let sessions = rep["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 2, "{rep}");
    for s in sessions {
        let want: Vec<serde_json::Value> = match s["taskKey"].as_str() {
            Some("a") => expected
                .iter()
                .map(|(o, w)| serde_json::json!({"option": o, "warning": w}))
                .collect(),
            Some("b") => Vec::new(),
            other => panic!("{other:?}: {rep}"),
        };
        // Always present: `[]` when the session skipped nothing, like `stepDowns`.
        assert_eq!(s["warnings"], serde_json::json!(want), "{rep}");
    }
}
