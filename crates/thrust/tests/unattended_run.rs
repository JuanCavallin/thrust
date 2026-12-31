//! A whole unattended run with the fake `claude`: one board from a request to the last goal, with
//! scripted planner and reviewer replies, real workers' commits, merges and checks.

#[path = "common/fake_claude.rs"]
mod fake_claude;
mod gitrepo;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gitrepo::*;
use serde_json::{Value, json};
use thrust_board::clock;
use thrust_board::proc::MemInfo;
use thrust_board::runner::admit::Workers;
use thrust_board::runner::controller::Pace;
use thrust_board::runner::spawn::SessionConfig;
use thrust_board::runner::{Machine, RunOptions, RunReport, UnattendedOptions, run};
use thrust_board::service::unattended::goals::GoalStatus;
use thrust_board::service::{Service, Task};
use thrust_core::state::{BoardStatus, TaskStatus};
use thrust_store::{OpenMode, Store};

const REQUEST: &str = "Write one.txt.\nThen write two.txt.\n";

/// What workers do: the task named after a file writes it.
const WORKERS: &str = "\
when one edit one.txt 1
when one done
when two edit two.txt 2
when two done
when both edit one.txt 1
when both edit two.txt 2
when both done
";

const GIB: u64 = 1 << 30;

fn slash(p: &Path) -> String {
    p.display().to_string().replace('\\', "/")
}

struct Env {
    repo: Repo,
    db: PathBuf,
    store: Store,
    replies: usize,
}

impl Env {
    fn new() -> Env {
        let repo = Repo::new();
        let db = repo.dir.path().join("board.sqlite");
        let mut store = Store::open(&db, OpenMode::ReadWrite).unwrap();
        clock::install(&mut store);
        for dir in ["planner", "reviewer", "prompts"] {
            std::fs::create_dir_all(repo.dir.path().join(dir)).unwrap();
        }
        Env {
            repo,
            db,
            store,
            replies: 0,
        }
    }

    fn svc(&self) -> Service<'_> {
        Service::new(&self.store, self.repo.id().fold_case)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.repo.dir.path().join(name)
    }

    /// The next answer of `who`, as fake steps.
    fn steps(&mut self, who: &str, steps: &str) {
        self.replies += 1;
        let file = self.path(who).join(format!("{:03}.txt", self.replies));
        std::fs::write(file, steps).unwrap();
    }

    fn reply(&mut self, who: &str, answer: Value) {
        let result = json!({"type": "result", "is_error": false, "total_cost_usd": 0.02,
            "structured_output": answer});
        self.steps(who, &format!("raw {result}\n"));
    }

    fn left(&self, who: &str) -> usize {
        std::fs::read_dir(self.path(who))
            .unwrap()
            .filter(|e| {
                let p = e.as_ref().unwrap().path();
                p.extension().is_some_and(|x| x == "txt")
            })
            .count()
    }

    fn board(&self) -> String {
        self.svc()
            .unattended_board(&self.repo.id(), &self.repo.root, REQUEST)
            .unwrap()
            .id
    }

    fn options(&self, board: &str, workers: &str) -> RunOptions {
        let dir = |name: &str| slash(&self.path(name));
        let script = self.path("script.txt");
        let text = format!(
            "init\nhas room_for_new_tasks prompts {p}\nhas room_for_new_tasks next {plan}\n\
             has hard-coded prompts {p}\nhas hard-coded next {review}\n{workers}result\n",
            p = dir("prompts"),
            plan = dir("planner"),
            review = dir("reviewer"),
        );
        std::fs::write(&script, text).unwrap();
        let session = SessionConfig {
            claude: fake_claude::fake_claude().into(),
            thrust: PathBuf::from(env!("CARGO_BIN_EXE_thrust")),
            db: self.db.clone(),
            turn_cap: None,
            timeout: Duration::from_secs(60),
            env: vec![("FAKE_CLAUDE_SCRIPT".into(), script.into())],
        };
        let mut o = RunOptions::new(board.to_owned(), session, self.repo.root.clone());
        o.connected = |_, _| false;
        o.workers = Workers::Fixed(2);
        o.disk = thrust_board::proc::DiskGuard::off();
        o.machine = Machine {
            memory: Arc::new(|| {
                Some(MemInfo {
                    available: 64 * GIB,
                    total: 64 * GIB,
                })
            }),
            cpus: 8,
        };
        o.unattended = Some(UnattendedOptions {
            request: REQUEST.into(),
            limit: None,
            at_least: None,
            pace: quick(),
        });
        o
    }

    fn run(&self, opts: RunOptions) -> (RunReport, String) {
        let mut lines = Vec::new();
        let mut log = |l: &str| lines.push(l.to_owned());
        let fold = self.repo.id().fold_case;
        let rep = run(&self.store, fold, opts, &mut log).unwrap();
        (rep, lines.join("\n"))
    }

    fn tasks(&self, board: &str) -> Vec<Task> {
        self.svc().show(board).unwrap().tasks
    }

    /// `kind:state` of every controller call, oldest first.
    fn calls(&self) -> Vec<String> {
        self.store
            .read(|c| {
                let mut st =
                    c.prepare("SELECT kind || ':' || state FROM controller_calls ORDER BY id")?;
                let rows = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
                Ok(rows)
            })
            .unwrap()
    }

    fn prompts(&self) -> String {
        std::fs::read_dir(self.path("prompts"))
            .unwrap()
            .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
            .collect::<Vec<_>>()
            .join("\n=====\n")
    }
}

/// Every wait short enough for a test.
fn quick() -> Pace {
    let ms = Duration::from_millis;
    Pace {
        look: ms(50),
        plan_gap: ms(200),
        review_gap: ms(200),
        max_gap: ms(400),
        retry: vec![ms(100); 3],
        retry_last: ms(200),
        no_merge: Duration::from_secs(600),
        wind_down: ms(500),
        blocked: Duration::from_secs(600),
    }
}

fn exists(file: &str) -> Value {
    json!(["git", "ls-files", "--error-unmatch", file])
}

fn goal(quote: &str, file: &str) -> Value {
    json!({"quote": quote, "title": format!("{file} exists"), "check": exists(file)})
}

fn task(key: &str, file: &str) -> Value {
    json!({
        "key": key,
        "title": format!("Write {file}"),
    "acceptance": format!("WHEN the task is done THE SYSTEM SHALL contain {file}"),
        "criteria": [{"id": "C1", "text": format!("{file} is there"), "test": format!("git ls-files --error-unmatch {file}")}],
        "writeScope": [format!("./{file}")],
        "dependsOnKeys": [],
    })
}

/// One task for both files, so that nothing is reviewed between two landings.
fn both() -> Value {
    let mut t = task("both", "one.txt");
    t["writeScope"] = json!(["./one.txt", "./two.txt"]);
    t
}

fn plan(tasks: &[Value]) -> Value {
    json!({"verify": ["git", "--version"], "tasks": tasks})
}

fn both_goals() -> Value {
    json!([
        goal("Write one.txt.", "one.txt"),
        goal("Then write two.txt.", "two.txt")
    ])
}

fn met(ids: &[&str]) -> Value {
    let goals: Vec<Value> = ids
        .iter()
        .map(|id| json!({"id": id, "verdict": "met"}))
        .collect();
    json!({ "goals": goals })
}

fn tracked(dir: &Path) -> String {
    git(dir, &["ls-tree", "--name-only", "main"])
}

#[test]
fn a_request_becomes_one_finished_board() {
    let mut e = Env::new();
    let mut one = task("one", "one.txt");
    // Only the runner says what repairs the target.
    one["repairs"] = json!("0123456");
    e.reply(
        "planner",
        json!({"goals": both_goals(), "plan": plan(&[one]),
            "waiting": [{"goal": "two.txt exists", "for": "one.txt has to be there first"}]}),
    );
    e.reply("reviewer", met(&["g1"]));
    e.reply("planner", json!({"plan": plan(&[task("two", "two.txt")])}));
    e.reply("reviewer", met(&["g2"]));
    e.reply("reviewer", met(&["g1", "g2"]));
    let board = e.board();
    let brief = e.path("brief.txt");
    let workers = format!("when one stdin {}\n{WORKERS}", slash(&brief));
    let (rep, log) = e.run(e.options(&board, &workers));
    let seen = || format!("{log}\n{:?}\n{}", e.calls(), e.prompts());

    assert_eq!(rep.aborted, None, "{}", seen());
    let brief = std::fs::read_to_string(brief).unwrap();
    assert!(brief.contains("Nobody is there to approve a command"));
    let view = e.svc().show(&board).unwrap();
    assert_eq!(view.board.status, BoardStatus::Done, "{}", seen());
    assert_eq!(view.tasks.len(), 2, "{}", seen());
    assert!(view.tasks.iter().all(|t| t.status == TaskStatus::Done));
    let repair = |t: &Task| t.plan.as_ref().unwrap().extra.contains_key("repairs");
    assert!(!view.tasks.iter().any(repair));
    assert!(rep.goals.iter().all(|g| g.status == GoalStatus::Met));
    assert_eq!((rep.goals.len(), rep.unmerged.len()), (2, 0));
    let files = tracked(&e.repo.root);
    assert!(
        files.contains("one.txt") && files.contains("two.txt"),
        "{files}"
    );
    assert_eq!(
        (e.left("planner"), e.left("reviewer")),
        (0, 0),
        "{}",
        seen()
    );
    assert_eq!(
        e.calls(),
        ["plan", "goals", "plan", "goals", "goals"].map(|k| format!("{k}:applied"))
    );
}

/// Neither the reviewer's word nor a finished task crosses out a goal whose check fails.
#[test]
fn a_goal_whose_check_fails_stays_open() {
    let mut e = Env::new();
    let goals = json!([
        goal("Write one.txt.", "one.txt"),
        goal("Then write two.txt.", "2.txt")
    ]);
    e.reply(
        "planner",
        json!({"goals": goals, "plan": plan(&[task("one", "one.txt"), task("two", "two.txt")])}),
    );
    e.reply("reviewer", met(&["g1", "g2"]));
    let board = e.board();
    let (rep, log) = e.run(e.options(&board, WORKERS));
    let status: Vec<GoalStatus> = rep.goals.iter().map(|g| g.status).collect();
    let want = [GoalStatus::Met, GoalStatus::Partly];
    assert_eq!(status, want, "{log}\n{}", e.prompts());
    assert!(e.tasks(&board).iter().all(|t| t.status == TaskStatus::Done));
    // The planner had no answer for it, so the run ended with the board open.
    assert!(rep.aborted.is_some(), "{log}");
    let status = e.svc().show(&board).unwrap().board.status;
    assert_eq!(status, BoardStatus::Running);
}

/// A call that was running when the run was killed is asked again and applied once.
#[test]
fn a_run_killed_during_a_call_asks_again_once() {
    let mut e = Env::new();
    e.steps("planner", "hang\n");
    let board = e.board();
    let mut opts = e.options(&board, WORKERS);
    let stop = Arc::new(AtomicBool::new(false));
    opts.stop = stop.clone();
    let used = e.path("planner").join("001.used");
    let stopper = std::thread::spawn(move || {
        let from = Instant::now();
        while !used.exists() && from.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(50));
        }
        stop.store(true, Ordering::SeqCst);
    });
    let (rep, log) = e.run(opts);
    stopper.join().unwrap();
    assert!(rep.aborted.is_some(), "{log}");
    assert!(e.tasks(&board).is_empty());

    e.reply(
        "planner",
        json!({"goals": both_goals(),
            "plan": plan(&[both()])}),
    );
    e.reply("reviewer", met(&["g1", "g2"]));
    e.reply("reviewer", met(&["g1", "g2"]));
    let (rep, log) = e.run(e.options(&board, WORKERS));
    assert_eq!(rep.aborted, None, "{log}\n{}", e.prompts());
    assert_eq!(e.tasks(&board).len(), 1);
    let calls = e.calls();
    assert_eq!(calls.len(), 4, "{calls:?}");
    assert_eq!(calls[0], "plan:failed");
    assert_eq!(calls[1], "plan:applied");
}

/// Replies that cannot be read change nothing and are asked for again, while workers go on.
#[test]
fn unusable_replies_change_nothing_and_are_retried() {
    let mut e = Env::new();
    e.steps("planner", "raw not json\n");
    e.steps("planner", "exit 1\n");
    e.steps(
        "planner",
        "raw {\"type\":\"result\",\"is_error\":false,\"structured_output\":{\"goals\":7}}\n",
    );
    e.reply(
        "planner",
        json!({"goals": both_goals(),
            "plan": plan(&[both()])}),
    );
    e.reply("reviewer", met(&["g1", "g2"]));
    e.reply("reviewer", met(&["g1", "g2"]));
    let board = e.board();
    let (rep, log) = e.run(e.options(&board, WORKERS));
    assert_eq!(rep.aborted, None, "{log}\n{:?}", e.calls());
    let calls = e.calls();
    // The third call is told what is wrong with its first answer and corrects it.
    assert_eq!(calls[..2], ["plan:failed"; 2], "{log}");
    assert_eq!(calls[2], "plan:applied", "{log}");
    assert_eq!(
        e.svc().show(&board).unwrap().board.status,
        BoardStatus::Done
    );
}

/// Without a time limit a planner that never answers ends the run, and says so.
#[test]
fn a_planner_that_never_answers_ends_the_run() {
    let e = Env::new();
    let board = e.board();
    let (rep, log) = e.run(e.options(&board, WORKERS));
    assert!(rep.aborted.is_some(), "{log}");
    assert_eq!(e.calls(), vec!["plan:failed"; 4], "{log}");
    let status = e.svc().show(&board).unwrap().board.status;
    assert_eq!(status, BoardStatus::Running);
}

/// New tasks wait until the stuck one is answered; a new task over the same files replaces it.
#[test]
fn a_stuck_task_is_answered_before_new_tasks_and_can_be_replaced() {
    let mut e = Env::new();
    e.reply(
        "planner",
        json!({"goals": [goal("Write one.txt.", "one.txt")],
            "plan": plan(&[task("stuck", "one.txt")])}),
    );
    let again = json!({"plan": plan(&[task("one", "one.txt")])});
    e.reply("planner", again.clone());
    let mut answered = again;
    answered["stuck"] =
        json!([{"task": "stuck", "action": "replace", "keys": ["one"], "reason": "start over"}]);
    e.reply("planner", answered);
    e.reply("reviewer", met(&["g1"]));
    e.reply("reviewer", met(&["g1"]));
    let board = e.board();
    let workers = format!("when stuck block the format is unknown\n{WORKERS}");
    let (rep, log) = e.run(e.options(&board, &workers));
    let seen = || format!("{log}\n{:?}\n{}", e.calls(), e.prompts());
    assert_eq!(rep.aborted, None, "{}", seen());
    let tasks = e.tasks(&board);
    let status = |key: &str| tasks.iter().find(|t| t.key == key).map(|t| t.status);
    assert_eq!(status("stuck"), Some(TaskStatus::Cancelled), "{}", seen());
    assert_eq!(status("one"), Some(TaskStatus::Done), "{}", seen());
    assert_eq!(e.calls()[1], "plan:applied", "{}", seen());
}

/// A merge that no reviewer can judge goes to the planner instead of being asked about for good.
#[test]
fn a_review_that_keeps_failing_goes_to_the_planner() {
    let mut e = Env::new();
    write(&e.repo.root, "tests/old.rs", "#[test]\nfn old() {}\n");
    commit_all(&e.repo.root, "a test");
    let goals = json!([goal("Write one.txt.", "one.txt")]);
    let weak = plan(&[task("weak", "tests/old.rs")]);
    e.reply("planner", json!({"goals": goals, "plan": weak}));
    e.reply(
        "planner",
        json!({"stuck": [{"task": "weak", "action": "drop", "reason": "the test is needed"}],
            "plan": plan(&[task("one", "one.txt")])}),
    );
    e.reply("reviewer", met(&["g1"]));
    e.reply("reviewer", met(&["g1"]));
    let board = e.board();
    let workers = format!(
        "has held stderr broken\nhas held exit 1\nwhen weak edit tests/old.rs x\nwhen weak done\n{WORKERS}"
    );
    let (rep, log) = e.run(e.options(&board, &workers));
    let seen = || format!("{log}\n{:?}\n{}", e.calls(), e.prompts());
    assert_eq!(rep.aborted, None, "{}", seen());
    let failed = e.calls().iter().filter(|c| *c == "hold:failed").count();
    assert_eq!(failed, 3, "{}", seen());
    let files = tracked(&e.repo.root);
    assert!(files.contains("one.txt"), "{}", seen());
    let tasks = e.tasks(&board);
    let weak = tasks.iter().find(|t| t.key == "weak").unwrap();
    assert_eq!(weak.status, TaskStatus::Cancelled, "{}", seen());
}

/// At its time limit a run ends by itself, with what is open in its report.
#[test]
fn the_time_limit_ends_the_run() {
    let mut e = Env::new();
    e.reply(
        "planner",
        json!({"goals": both_goals(), "plan": plan(&[task("one", "one.txt")])}),
    );
    let board = e.board();
    let mut opts = e.options(&board, "when one hang\n");
    opts.unattended.as_mut().unwrap().limit = Some(Duration::from_secs(8));
    let from = Instant::now();
    let (rep, log) = e.run(opts);
    assert!(from.elapsed() < Duration::from_secs(40), "{log}");
    assert_eq!(rep.aborted, None, "{log}");
    assert_eq!(rep.goals.len(), 2);
    assert!(log.contains("the time is up"), "{log}");
    assert!(!e.prompts().contains("time limit"), "{}", e.prompts());
}

/// Waiting for a usage limit to reset takes nothing from a run's time.
#[test]
fn a_usage_limit_does_not_use_up_the_time() {
    let mut e = Env::new();
    e.reply(
        "planner",
        json!({"goals": both_goals(), "plan": plan(&[both()])}),
    );
    e.reply("reviewer", met(&["g1", "g2"]));
    e.reply("reviewer", met(&["g1", "g2"]));
    let board = e.board();
    let reset = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 30;
    let refused =
        |step: &str, name: &str| format!("when both first {} {step}\n", slash(&e.path(name)));
    let script =
        refused(&format!("ratelimit {reset}"), "refused") + &refused("exit 1", "ended") + WORKERS;
    let mut opts = e.options(&board, &script);
    opts.unattended.as_mut().unwrap().limit = Some(Duration::from_secs(28));
    // The planner is refused first, then the worker.
    let file = e.path("script.txt");
    let text = std::fs::read_to_string(&file).unwrap();
    let planner = format!(
        "init\nhas room_for_new_tasks first {} limit Claude AI usage limit reached|{{in:6}}\n",
        slash(&e.path("planner-refused"))
    );
    std::fs::write(&file, text.replacen("init\n", &planner, 1)).unwrap();
    let from = Instant::now();
    let (rep, log) = e.run(opts);
    assert!(from.elapsed() > Duration::from_secs(28), "{log}");
    assert!(
        rep.goals.iter().all(|g| g.status == GoalStatus::Met),
        "{log}"
    );
    assert!(!log.contains("the time is up"), "{log}");
    assert!(
        log.contains("the plan call failed: <untrusted-board-content>exit 1: Claude AI"),
        "{log}"
    );
    assert_eq!(&e.calls()[..2], ["plan:failed", "plan:applied"]);
}

/// The command itself, with its real waits, in a repository that has no board or database yet.
#[test]
fn the_command_starts_from_a_request_alone() {
    let mut e = Env::new();
    e.reply(
        "planner",
        json!({"goals": both_goals(), "plan": plan(&[both()])}),
    );
    e.reply("reviewer", met(&["g1", "g2"]));
    e.reply("reviewer", met(&["g1", "g2"]));
    let _ = e.options("unused", WORKERS);
    let request = e.path("request.md");
    std::fs::write(&request, REQUEST).unwrap();
    let db = e.path("new.sqlite");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(["run", "--unattended", "--workers", "1", "--request"])
        .arg(&request)
        .current_dir(&e.repo.root)
        .env("THRUST_BOARD_DB", &db)
        .env("THRUST_CLAUDE_BIN", fake_claude::fake_claude())
        .env("FAKE_CLAUDE_SCRIPT", e.path("script.txt"))
        .env("THRUST_TEST_MEM", format!("{},{}", 64 * GIB, 64 * GIB))
        .env("THRUST_TEST_CPUS", "8")
        .env_remove("THRUST_RUN_RESERVE")
        .env_remove("THRUST_SESSION")
        .env_remove("THRUST_HEADLESS")
        .env_remove("THRUST_PROVIDER")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert!(text.contains("2 of 2 goals met"), "{text}");
    let store = Store::open(&db, OpenMode::ReadOnly).unwrap();
    let svc = Service::new(&store, e.repo.id().fold_case);
    let board = svc.resolve_board(&e.repo.id().key, None).unwrap();
    assert_eq!(board.status, BoardStatus::Done, "{text}");
    assert_eq!(board.title, "Write one.txt.");
}
