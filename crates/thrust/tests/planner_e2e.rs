//! Planner end to end (spec 2026-12-15 planner, section 9), through the binary: mechanical repair
//! over the broken-plan corpus in `tests/fixtures/plans/broken/` (at least 95% of the repairable
//! plans come out clean, the unrepairable ones stay invalid), the route fixtures, and a scripted
//! re-evaluation run (a deferred node expands into a child board, a task red twice gets one
//! resplit proposal, the generation cap degrades) plus a sub-plan at the depth cap.
//!
//! Scenario command lines are one string split on whitespace; no argument there has a space.

mod gitrepo;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use gitrepo::{Repo, git};
use serde_json::{Value, json};
use thrust_store::rusqlite;

/// Pins the machine the runner's admission reads: `plan route` caps workers at it, so a roomy
/// fixed one (64 GiB free, 16 CPUs, default reserve) keeps results off the host's free memory
/// and off any `thrust run` going on there.
fn pin_machine(cmd: &mut Command) -> &mut Command {
    cmd.env(
        "THRUST_TEST_MEM",
        format!("{},{}", 64u64 << 30, 64u64 << 30),
    )
    .env("THRUST_TEST_CPUS", "16")
    .env_remove("THRUST_RUN_RESERVE")
}

/// Exit code, stdout and stderr of `thrust <args>` in `cwd` with the board DB `db`.
fn thrust(cwd: &Path, db: &Path, args: &[&str]) -> (i32, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_thrust"));
    cmd.args(args)
        .current_dir(cwd)
        .env("THRUST_BOARD_DB", db)
        .env_remove("THRUST_ASCII")
        .env_remove("THRUST_SESSION")
        .env_remove("THRUST_HEADLESS");
    let out = pin_machine(&mut cmd).output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/plans")
}

fn arg(p: &Path) -> &str {
    p.to_str().unwrap()
}

// ---- the broken-plan corpus

/// The codes `plan check` reports for `file`, or `["INVALID"]` when the plan schema refuses it.
fn check_codes(cwd: &Path, db: &Path, file: &Path) -> (i32, Vec<String>) {
    let (code, out, err) = thrust(cwd, db, &["plan", "check", arg(file), "--json"]);
    match serde_json::from_str::<Value>(&out) {
        Ok(v) => (code, codes(&v["problems"])),
        Err(_) => {
            assert!(
                format!("{out}{err}").contains("INVALID"),
                "{}: {out}{err}",
                file.display()
            );
            (code, vec!["INVALID".to_owned()])
        }
    }
}

fn codes(problems: &Value) -> Vec<String> {
    problems
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["code"].as_str().unwrap().to_owned())
        .collect()
}

/// A repair outcome: `None` when the plan schema refuses the file, else the `--json` report.
fn repair(cwd: &Path, db: &Path, file: &Path, write: bool) -> (i32, Option<Value>) {
    let mut args = vec!["plan", "repair", arg(file), "--json"];
    if write {
        args.push("--write");
    }
    let (code, out, _) = thrust(cwd, db, &args);
    (code, serde_json::from_str(&out).ok())
}

/// Clean: `check_plan` passes with no problem left, unordered scope conflicts included.
fn clean(report: &Value) -> bool {
    report["check"]["ok"] == true && report["check"]["problems"] == json!([])
}

#[test]
fn repair_brings_at_least_95_percent_of_the_broken_corpus_to_a_clean_check() {
    let dir = fixtures();
    let manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("corpus.json")).unwrap()).unwrap();
    let cases = manifest["broken"].as_array().unwrap();
    let listed: BTreeSet<String> = cases
        .iter()
        .map(|c| c["file"].as_str().unwrap().to_owned())
        .collect();
    let on_disk: BTreeSet<String> = std::fs::read_dir(dir.join("broken"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.ends_with(".json"))
        .collect();
    assert_eq!(listed, on_disk, "corpus.json and broken/ disagree");
    assert_eq!(listed.len(), cases.len(), "a file is listed twice");
    assert!(cases.len() >= 20, "the corpus has {} plans", cases.len());

    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("board.sqlite");
    let (mut repairable, mut repaired) = (0u32, 0u32);
    let mut misses = Vec::new();
    for case in cases {
        let name = case["file"].as_str().unwrap();
        let src = dir.join("broken").join(name);
        let want_fixed = case["repairable"].as_bool().unwrap();
        let gap = case.get("gap").and_then(Value::as_str);

        // Every plan is broken as recorded: plan check reports the listed problems.
        let (code, before) = check_codes(tmp.path(), &db, &src);
        let want: Vec<String> = case["before"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c.as_str().unwrap().to_owned())
            .collect();
        assert_eq!(before, want, "{name}: plan check before repair");
        assert!(!before.is_empty(), "{name} is not broken");
        let only_conflicts = before.iter().all(|c| c == "SCOPE_CONFLICT");
        assert_eq!(code, if only_conflicts { 0 } else { 1 }, "{name}");

        // Repair a copy with --write, so the repaired file can be checked again.
        let copy = tmp.path().join(name);
        std::fs::copy(&src, &copy).unwrap();
        let (code, report) = repair(tmp.path(), &db, &copy, true);
        let fixed = report.as_ref().is_some_and(clean);
        assert_eq!(code, if fixed { 0 } else { 1 }, "{name}: {report:?}");
        if let Some(r) = &report {
            let fixes = r["fixes"].as_array().unwrap();
            assert!(
                !fixes.is_empty() || !fixed,
                "{name}: clean without a fix, so it was never broken"
            );
            assert_eq!(r["written"], !fixes.is_empty(), "{name}");
        }
        if fixed {
            // Idempotent, and the written file passes plan check on its own.
            let (code, again) = repair(tmp.path(), &db, &copy, false);
            let again = again.unwrap();
            assert_eq!(code, 0, "{name}");
            assert_eq!(again["fixes"], json!([]), "{name}: repair is idempotent");
            assert!(clean(&again), "{name}: {again}");
            assert_eq!(check_codes(tmp.path(), &db, &copy), (0, vec![]), "{name}");
        }

        if want_fixed {
            repairable += 1;
            if fixed {
                repaired += 1;
            } else {
                misses.push(name);
            }
            if let Some(g) = gap {
                assert!(
                    !fixed,
                    "{name} repairs now; drop its gap note in corpus.json ({g})"
                );
            }
        } else {
            assert!(!fixed, "{name} must stay invalid after repair: {report:?}");
            assert_ne!(
                check_codes(tmp.path(), &db, &copy).0,
                0,
                "{name} passes plan check after repair"
            );
        }
    }

    let rate = f64::from(repaired) / f64::from(repairable);
    eprintln!("repair rate: {repaired}/{repairable} = {rate:.3}; misses: {misses:?}");
    assert!(repairable >= 20, "only {repairable} repairable plans");
    assert!(
        rate >= 0.95,
        "repair rate {repaired}/{repairable} = {rate:.3} is under 0.95; misses: {misses:?}"
    );
    assert!(!db.exists(), "plan check and repair never create the DB");
}

// ---- route fixtures

#[test]
fn route_output_does_not_depend_on_the_hosts_admission_state() {
    let dir = fixtures().join("route").join("independent-6x40.json");
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("board.sqlite");
    let route = |ambient: Option<(&str, &str)>| -> Value {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_thrust"));
        cmd.args([
            "plan",
            "route",
            arg(&dir),
            "--runs",
            "100",
            "--seed",
            "7",
            "--json",
        ])
        .current_dir(tmp.path())
        .env("THRUST_BOARD_DB", &db)
        .env_remove("THRUST_SESSION");
        // The host as a busy box: 1 byte free, 2 CPUs, a huge reserve.
        if let Some((mem, cpus)) = ambient {
            cmd.env("THRUST_TEST_MEM", mem)
                .env("THRUST_TEST_CPUS", cpus)
                .env("THRUST_RUN_RESERVE", "1T");
        }
        let out = pin_machine(&mut cmd).output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let quiet = route(None);
    let busy = route(Some(("1,1", "2")));
    assert_eq!(quiet, busy);
    assert_eq!(quiet["workers_cap"], 4, "{quiet}");
    assert_eq!(quiet["workers_cap_source"], "admission", "{quiet}");
}

#[test]
fn route_fixtures_send_a_short_chain_to_one_session_and_independent_work_to_a_board() {
    let dir = fixtures().join("route");
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("board.sqlite");
    let route = |file: &str| -> Value {
        let path = dir.join(file);
        let (code, out, err) = thrust(tmp.path(), &db, &["plan", "check", arg(&path)]);
        assert_eq!(code, 0, "{file} passes plan check: {out}{err}");
        let args = [
            "plan",
            "route",
            arg(&path),
            "--runs",
            "300",
            "--seed",
            "7",
            "--json",
        ];
        let (code, out, err) = thrust(tmp.path(), &db, &args);
        assert_eq!(code, 0, "{file}: {out}{err}");
        serde_json::from_str(&out).unwrap()
    };

    let chain = route("chain-2.json");
    assert_eq!(chain["route"], json!({"kind": "single"}), "{chain}");
    assert_eq!(
        chain["critical_path"],
        json!(["version-flag", "version-docs"])
    );
    assert_eq!(chain["estimates"]["version-flag"]["source"], "plan");

    let wide = route("independent-6x40.json");
    assert_eq!(wide["route"]["kind"], "board", "{wide}");
    assert!(wide["route"]["workers"].as_u64().unwrap() >= 2, "{wide}");
    assert!(wide["speedup"].as_f64().unwrap() > 1.0, "{wide}");
    assert_eq!(wide["critical_path"].as_array().unwrap().len(), 1);
    // More workers never make the P50 worse for independent work.
    let p50: Vec<f64> = wide["boards"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["p50"].as_f64().unwrap())
        .collect();
    assert!(p50.windows(2).all(|w| w[1] <= w[0]), "{p50:?}");
    assert!(!db.exists());
}

// ---- the scripted re-evaluation scenario

/// A temp repository and its board DB, driven through the binary.
struct Cli {
    repo: Repo,
    db: PathBuf,
}

impl Cli {
    fn new() -> Cli {
        let repo = Repo::new();
        let db = repo.dir.path().join("board.sqlite");
        Cli { repo, db }
    }

    fn run(&self, line: &str) -> (i32, String, String) {
        let args: Vec<&str> = line.split_whitespace().collect();
        thrust(&self.repo.root, &self.db, &args)
    }

    fn ok(&self, line: &str) -> String {
        let (code, out, err) = self.run(line);
        assert_eq!(code, 0, "thrust {line}: {out}{err}");
        out
    }

    fn json(&self, line: &str) -> Value {
        let out = self.ok(&format!("{line} --json"));
        serde_json::from_str(&out).unwrap_or_else(|_| panic!("not JSON: {out}"))
    }

    /// The stderr of a command that must fail.
    fn fails(&self, line: &str) -> String {
        let (code, out, err) = self.run(line);
        assert_ne!(code, 0, "thrust {line} succeeded: {out}");
        err
    }

    /// Writes `plan` into the repository as `name`.
    fn plan(&self, name: &str, plan: Value) -> String {
        std::fs::write(self.repo.root.join(name), plan.to_string()).unwrap();
        name.to_owned()
    }

    fn sql(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(&self.db).unwrap()
    }

    /// The data of every `kind` event of `board`, in order.
    fn events(&self, board: &str, kind: &str) -> Vec<Value> {
        let c = self.sql();
        let mut st = c
            .prepare("SELECT data_json FROM events WHERE board_id = ?1 AND type = ?2 ORDER BY seq")
            .unwrap();
        st.query_map([board, kind], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|d| serde_json::from_str(&d.unwrap()).unwrap())
            .collect()
    }

    fn task_events(&self, task: &str, kind: &str) -> i64 {
        self.sql()
            .query_row(
                "SELECT COUNT(*) FROM events WHERE task_id = ?1 AND type = ?2",
                [task, kind],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn generation(&self, board: &str) -> i64 {
        self.sql()
            .query_row(
                "SELECT reeval_generation FROM boards WHERE id = ?1",
                [board],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// One task of `board`, as `board show --json` has it.
    fn task(&self, board: &str, id: &str) -> Value {
        let v = self.json(&format!("board show --board {board}"));
        v["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == id)
            .unwrap_or_else(|| panic!("no task {id} on {board}"))
            .clone()
    }

    /// `task done` then `task verify` by the holder `session`; the status verify leaves.
    fn done_and_verify(&self, board: &str, task: &str, session: &str) -> String {
        self.ok(&format!(
            "task done {task} --board {board} --session {session}"
        ));
        let (_, out, err) = self.run(&format!(
            "task verify {task} --board {board} --session {session}"
        ));
        let t = self.task(board, task);
        let status = t["status"].as_str().unwrap().to_owned();
        assert!(
            status == "done" || status == "running",
            "verify left {status}: {out}{err}"
        );
        status
    }

    /// Makes the board's verify pass (`green`) or fail.
    fn set_green(&self, green: bool) {
        if green {
            git(&self.repo.root, &["branch", "green"]);
        } else {
            git(&self.repo.root, &["branch", "-D", "green"]);
        }
    }
}

/// The board's verify: passes while the branch `green` exists. An argv, no shell.
const VERIFY: [&str; 5] = ["git", "rev-parse", "--verify", "-q", "refs/heads/green"];

fn task(key: &str, deps: &[&str]) -> Value {
    json!({"key": key, "title": format!("Do {key}"), "acceptance": format!("{key} works"),
           "writeScope": [format!("src/{key}/**")], "dependsOnKeys": deps,
           "workflowId": "default"})
}

/// A deferred node with criteria c1, c2 and a 60-minute estimate.
fn deferred(mut t: Value) -> Value {
    t["expand"] = json!({"mode": "deferred", "reason": "too big to plan now"});
    t["criteria"] = json!([
        {"id": "c1", "text": "one", "test": "cargo test one"},
        {"id": "c2", "text": "two", "test": "cargo test two"}
    ]);
    t["estimate"] = json!({"low": 30, "mode": 60, "high": 90});
    t
}

fn child(key: &str, scope: &str, covers: &[&str]) -> Value {
    json!({"key": key, "title": format!("Do {key}"), "acceptance": "w",
           "writeScope": [scope], "dependsOnKeys": [], "workflowId": "default",
           "covers": covers})
}

fn board_id(v: &Value) -> String {
    v["board"]["id"].as_str().unwrap().to_owned()
}

fn task_id(v: &Value, key: &str) -> String {
    v["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["key"] == key)
        .unwrap_or_else(|| panic!("no task {key}"))["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn scripted_reeval_expands_a_deferred_node_resplits_once_and_degrades_at_the_cap() {
    let r = Cli::new();
    let file = r.plan(
        "plan.json",
        json!({"request": "scenario", "verify": VERIFY, "tasks": [
            task("a", &[]),
            deferred(task("big", &["a"])),
            task("flaky", &[]),
            task("prep", &[]),
            deferred(task("later", &["prep"])),
        ]}),
    );
    let v = r.json(&format!("board create {file} --session p"));
    let b = board_id(&v);
    r.ok(&format!("board start --board {b} --session p"));
    let [a, big, flaky, prep, later] =
        ["a", "big", "flaky", "prep", "later"].map(|k| task_id(&v, k));

    // Nothing to do before any dependency is done.
    let dry = r.json(&format!("plan reeval --board {b}"));
    assert_eq!(dry["actions"], json!([]), "{dry}");

    // 1. `a` verifies green: its deferred dependent expands, once.
    r.set_green(true);
    r.ok(&format!("task claim {a} --board {b} --session w1"));
    assert_eq!(r.done_and_verify(&b, &a, "w1"), "done");
    let applied = r.events(&b, "reeval.applied");
    assert_eq!(applied.len(), 1, "{applied:?}");
    assert_eq!(applied[0]["action"], json!({"kind": "expand", "task": big}));
    assert_eq!(applied[0]["trigger"], json!({"kind": "landed", "task": a}));
    assert_eq!(r.generation(&b), 1);
    let note = r.task(&b, &big)["note"].as_str().unwrap_or("").to_owned();
    assert!(note.contains("sub-plan first"), "{note}");

    // Its claimant submits the sub-plan: a child board, and the node waits for it.
    r.ok(&format!("task claim {big} --board {b} --session w2"));
    let sub = r.plan(
        "sub.json",
        json!({"request": "big, split", "tasks": [
            child("one", "src/big/one/**", &["c1"]),
            child("two", "src/big/two/**", &["c2"]),
        ]}),
    );
    let out = r.json(&format!("plan subplan {big} {sub} --session w2"));
    assert_eq!(out["outcome"], "accepted", "{out}");
    let cb = &out["board"]["board"];
    let child_board = cb["id"].as_str().unwrap().to_owned();
    assert_eq!(cb["parentTaskId"], json!(big));
    assert_eq!(cb["depth"], json!(1));
    assert_eq!(out["board"]["tasks"].as_array().unwrap().len(), 2);
    let node = r.task(&b, &big);
    assert_eq!(node["status"], "blocked", "{node}");
    assert_eq!(node["claimedBy"], Value::Null);

    // 2. `flaky` is red twice: exactly one resplit proposal, and a third red adds none.
    r.set_green(false);
    r.ok(&format!("task claim {flaky} --board {b} --session w3"));
    let resplits = || -> Vec<Value> {
        let all = r.json(&format!("task proposals --board {b} --session p"));
        all.as_array()
            .unwrap()
            .iter()
            .filter(|p| p["taskId"] == flaky)
            .cloned()
            .collect()
    };
    assert_eq!(r.done_and_verify(&b, &flaky, "w3"), "running");
    assert!(resplits().is_empty(), "one red is not enough");
    assert_eq!(r.done_and_verify(&b, &flaky, "w3"), "running");
    let open = resplits();
    assert_eq!(open.len(), 1, "{open:?}");
    let reason = open[0]["reason"].as_str().unwrap();
    assert!(
        reason.starts_with("resplit: red after 2 attempts"),
        "{reason}"
    );
    assert_eq!(r.generation(&b), 2);
    assert_eq!(r.done_and_verify(&b, &flaky, "w3"), "running");
    assert_eq!(resplits().len(), 1, "an open resplit is not repeated");
    assert_eq!(r.events(&b, "reeval.applied").len(), 2);
    assert_eq!(r.generation(&b), 2, "an empty run uses no generation");

    // 3. The generation cap (5 by default). Reaching it takes five applied runs; the counting
    // is asserted above, so the scenario sets the counter rather than scripting three more.
    r.sql()
        .execute(
            "UPDATE boards SET reeval_generation = 5 WHERE id = ?1",
            [&b],
        )
        .unwrap();
    // A red at the cap escalates to the planner instead of filing another resplit.
    assert_eq!(r.done_and_verify(&b, &flaky, "w3"), "running");
    assert_eq!(resplits().len(), 1);
    let inbox = r.ok(&format!("msg inbox --board {b} --session p --json"));
    assert_eq!(
        inbox.matches("re-evaluation escalates").count(),
        1,
        "{inbox}"
    );
    // A landing at the cap degrades the deferred dependent: it runs as one task.
    r.set_green(true);
    r.ok(&format!("task claim {prep} --board {b} --session w4"));
    assert_eq!(r.done_and_verify(&b, &prep, "w4"), "done");
    let last = r.events(&b, "reeval.applied").pop().unwrap();
    assert_eq!(last["action"]["kind"], "degrade", "{last}");
    assert_eq!(last["action"]["task"], json!(later));
    assert_eq!(r.task_events(&later, "expansion.degraded"), 1);
    assert!(r.task(&b, &later)["plan"].get("expand").is_none());
    // The node that already expanded keeps its child board and is not degraded.
    assert_eq!(r.task_events(&big, "expansion.degraded"), 0);
    assert!(r.task(&b, &big)["plan"]["expand"].is_object());
    assert_eq!(
        r.task(&child_board, &task_id(&out["board"], "one"))["status"],
        "ready"
    );
    assert!(r.events(&b, "reeval.error").is_empty());

    // Degraded means no longer deferred: its claimant cannot submit a sub-plan.
    r.ok(&format!("task claim {later} --board {b} --session w5"));
    let err = r.fails(&format!("plan subplan {later} {sub} --session w5"));
    assert!(err.contains("not deferred"), "{err}");
}

#[test]
fn a_subplan_at_the_depth_cap_degrades_at_once_with_too_deep() {
    let r = Cli::new();
    let root = r.plan(
        "root.json",
        json!({"request": "root", "tasks": [task("r", &[])]}),
    );
    let v = r.json(&format!("board create {root} --session p"));
    let b0 = board_id(&v);
    r.ok(&format!("board start --board {b0} --session p"));
    let rt = task_id(&v, "r");

    // Depth 1 under `r`, then depth 2 under `m`; each parent parks until its child settles.
    r.ok(&format!("task claim {rt} --board {b0} --session w1"));
    let mut m = task("m", &[]);
    m["writeScope"] = json!(["src/r/m/**"]);
    let l1 = r.plan("l1.json", json!({"request": "l1", "tasks": [m]}));
    let c1 = r.json(&format!("board create {l1} --parent {rt} --session w1"));
    let b1 = board_id(&c1);
    r.ok(&format!(
        "task block {rt} parked --until board:{b1} --session w1"
    ));
    let mt = task_id(&c1, "m");
    r.ok(&format!("task claim {mt} --board {b1} --session w2"));
    let mut deep = deferred(task("deep", &[]));
    deep["writeScope"] = json!(["src/r/m/deep/**"]);
    let l2 = r.plan("l2.json", json!({"request": "l2", "tasks": [deep]}));
    let c2 = r.json(&format!("board create {l2} --parent {mt} --session w2"));
    let b2 = board_id(&c2);
    assert_eq!(c2["board"]["depth"], json!(2));
    r.ok(&format!(
        "task block {mt} parked --until board:{b2} --session w2"
    ));

    // A well-formed sub-plan of the depth-2 node: no child can fit, so it degrades on the
    // first submission, with no rejection and no retry.
    let dt = task_id(&c2, "deep");
    r.ok(&format!("task claim {dt} --board {b2} --session w3"));
    let sub = r.plan(
        "sub.json",
        json!({"request": "deep, split", "tasks": [
            child("x", "src/r/m/deep/x/**", &["c1"]),
            child("y", "src/r/m/deep/y/**", &["c2"]),
        ]}),
    );
    let out = r.json(&format!("plan subplan {dt} {sub} --session w3"));
    assert_eq!(out["outcome"], "degraded", "{out}");
    let codes: Vec<&str> = out["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, ["TOO_DEEP"], "{out}");
    assert!(out.get("board").is_none(), "{out}");
    assert_eq!(r.task_events(&dt, "subplan.rejected"), 0);
    assert_eq!(r.task_events(&dt, "expansion.degraded"), 1);
    let t = r.task(&b2, &dt);
    assert_eq!(t["status"], "running");
    assert_eq!(t["claimedBy"], "w3");
    assert!(t["plan"].get("expand").is_none(), "{t}");
    let boards: i64 = r
        .sql()
        .query_row("SELECT COUNT(*) FROM boards", [], |row| row.get(0))
        .unwrap();
    assert_eq!(boards, 3, "no board past the depth cap");

    // It runs as one task now.
    let err = r.fails(&format!("plan subplan {dt} {sub} --session w3"));
    assert!(err.contains("not deferred"), "{err}");
}
