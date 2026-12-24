//! Learned gate rules (gate T4): every contained run is recorded under its command shape; a
//! shape with enough clean runs across tasks and no strike is promoted to an `allow` rule, one
//! with two strikes pinned to `deny`, both logged in the refusal record; T1 then allows or
//! denies the shape, or skips the prompt for an allowed one that is still audited (headless, or
//! interactive when a person pinned it); `thrust gate review` and `gate rules [rm]` show and
//! revoke them. Nothing waits on a person.

mod gitrepo;

use std::path::PathBuf;
use std::process::{Command, Stdio};

use gitrepo::{Repo, board, write};
use serde_json::{Value, json};
use thrust_board::gate::{Decision, GateCtx, HeldTask, PreToolUse, decide, discover, rules};
use thrust_board::service::{BoardMode, Service};
use thrust_store::{OpenMode, Store};

/// A `gate_rules` row: (id, shape, verdict, clean, tasks, strikes, provenance, revoked).
type RuleRow = (i64, String, String, i64, i64, i64, Value, Option<String>);

struct Fx {
    _repo: Repo,
    db: PathBuf,
    wt: PathBuf,
    task: String,
    key: String,
}

impl Fx {
    /// A worktree board with task `a` (scope `src/**`) held by session `s1` in its worktree,
    /// `gate.contained` on.
    fn new() -> Fx {
        let repo = Repo::new();
        let db = repo.dir.path().join("board.sqlite");
        let mut store = Store::open(&db, OpenMode::ReadWrite).unwrap();
        thrust_board::clock::install(&mut store);
        let svc = Service::new(&store, repo.id().fold_case);
        let b = board(
            &svc,
            &repo,
            BoardMode::Worktree,
            Some("main"),
            &[("a", "src/**")],
            None,
        );
        let t = svc.claim(&b, "s1", None, None).unwrap().expect("claimed");
        let wt = svc
            .start_task(&t.id, "s1", None, &repo.root)
            .unwrap()
            .1
            .path;
        let wt = gitrepo::dunce(&wt);
        write(
            &wt,
            ".thrust/settings.json",
            &json!({"gate": {"interactive": "tiered", "contained": true}}).to_string(),
        );
        let key = svc.get_board(&b).unwrap().unwrap().repo_root;
        Fx {
            _repo: repo,
            db,
            wt,
            task: t.id,
            key,
        }
    }

    fn conn(&self) -> thrust_store::rusqlite::Connection {
        thrust_store::rusqlite::Connection::open(&self.db).unwrap()
    }

    fn run(&self, args: &[&str], headless: bool, stdin: &str) -> (String, i32) {
        let mut c = Command::new(env!("CARGO_BIN_EXE_thrust"));
        c.args(args)
            .current_dir(&self.wt)
            .env("THRUST_BOARD_DB", &self.db)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if headless {
            c.env("THRUST_HEADLESS", "1");
        } else {
            c.env_remove("THRUST_HEADLESS");
        }
        let mut child = c.spawn().unwrap();
        {
            use std::io::Write;
            let mut i = child.stdin.take().unwrap();
            i.write_all(stdin.as_bytes()).unwrap();
        }
        let out = child.wait_with_output().unwrap();
        (
            String::from_utf8_lossy(&out.stdout).trim().to_owned(),
            out.status.code().unwrap_or(-1),
        )
    }

    fn hook(&self, event: &str, payload: Value) -> Value {
        self.hook_as(true, event, payload)
    }

    fn hook_as(&self, headless: bool, event: &str, mut payload: Value) -> Value {
        payload["session_id"] = json!("s1");
        payload["cwd"] = json!(self.wt.display().to_string());
        payload["hook_event_name"] = json!(event);
        let (text, _) = self.run(&["hook", event], headless, &payload.to_string());
        serde_json::from_str(&text).unwrap_or(Value::Null)
    }

    /// PreToolUse for a Bash `command`, headless: the decision and its reason.
    fn pre(&self, command: &str, id: &str) -> (String, String) {
        self.pre_as(true, command, id)
    }

    fn pre_as(&self, headless: bool, command: &str, id: &str) -> (String, String) {
        let v = self.hook_as(
            headless,
            "PreToolUse",
            json!({"tool_name": "Bash", "tool_input": {"command": command}, "tool_use_id": id}),
        );
        let o = &v["hookSpecificOutput"];
        (
            o["permissionDecision"]
                .as_str()
                .unwrap_or("none")
                .to_owned(),
            o["permissionDecisionReason"]
                .as_str()
                .unwrap_or("")
                .to_owned(),
        )
    }

    fn post(&self, command: &str, id: &str) -> String {
        let v = self.hook(
            "PostToolUse",
            json!({"tool_name": "Bash", "tool_input": {"command": command}, "tool_use_id": id,
                "tool_response": {"stdout": "", "stderr": "", "interrupted": false}}),
        );
        v["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or("")
            .to_owned()
    }

    /// Earlier T2 runs of `shape` by other tasks and sessions.
    fn history(&self, shape: &str, outcome: &str, n: usize, task: &str) {
        let c = self.conn();
        for i in 0..n {
            c.execute(
                "INSERT INTO gate_runs (repo_key, shape, tier, outcome, task_id, session_id,
                                        detail_json, at)
                 VALUES (?1, ?2, 'T2', ?3, ?4, ?5, '{}',
                         strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))",
                thrust_store::rusqlite::params![self.key, shape, outcome, task, format!("old-{i}")],
            )
            .unwrap();
        }
    }

    /// The `gate_rules` rows: (id, shape, verdict, clean, tasks, strikes, provenance, revoked).
    fn rules(&self) -> Vec<RuleRow> {
        let c = self.conn();
        let mut st = c
            .prepare(
                "SELECT id, shape, verdict, clean_runs, tasks, strikes, provenance_json, revoked_at
                   FROM gate_rules ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                serde_json::from_str(&r.get::<_, String>(6)?).unwrap(),
                r.get(7)?,
            ))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
    }

    fn refusal_lines(&self) -> Vec<Value> {
        let path = self.db.parent().unwrap().join("gate-refusals.jsonl");
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }
}

/// A shape with 5 clean runs across 2 tasks and no strike is promoted with its provenance and
/// logged; T1 then allows the same shape on other files in scope without the audit; `gate rules
/// rm` revokes it and the shape runs contained again.
#[test]
fn clean_runs_promote_a_shape_that_t1_then_allows() {
    let fx = Fx::new();
    let shape = "mytool build <in-scope>";
    fx.history(shape, "clean", 4, "t-other");

    let (d, why) = fx.pre("mytool build src/a", "tu1");
    assert_eq!(d, "allow", "{why}");
    assert!(why.contains("run contained"), "{why}");
    write(&fx.wt, "src/a/out.txt", "x\n");
    fx.post("mytool build src/a", "tu1");

    let rules = fx.rules();
    assert_eq!(rules.len(), 1, "{rules:?}");
    let (id, s, verdict, clean, tasks, strikes, prov, revoked) = &rules[0];
    assert_eq!((s.as_str(), verdict.as_str()), (shape, "allow"));
    assert_eq!((*clean, *tasks, *strikes), (5, 2, 0));
    assert!(revoked.is_none());
    assert_eq!(prov["by"], "auto");
    assert_eq!(prov["runs"].as_array().unwrap().len(), 5);
    let ptasks: Vec<&str> = prov["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(ptasks.contains(&fx.task.as_str()) && ptasks.contains(&"t-other"));

    let logged = fx.refusal_lines();
    let promoted: Vec<&Value> = logged.iter().filter(|r| r["kind"] == "promoted").collect();
    assert_eq!(promoted.len(), 1, "{logged:?}");
    assert_eq!(promoted[0]["input"], shape);

    // T1: the same shape on another path in scope, allowed by the rule (no prompt, no T2
    // check), but the run is still audited: it leaves a `gate_runs` row.
    let (d, why) = fx.pre("mytool build src/b/c.rs", "tu2");
    assert_eq!(d, "allow", "{why}");
    assert!(why.contains(&format!("learned rule {id}")), "{why}");
    assert!(why.contains("still audited"), "{why}");
    write(&fx.wt, "src/b/c.rs", "x\n");
    fx.post("mytool build src/b/c.rs", "tu2");
    let runs = |fx: &Fx| -> i64 {
        fx.conn()
            .query_row("SELECT COUNT(*) FROM gate_runs", [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(runs(&fx), 6, "the rule's run was audited too");
    // And it is audited for real: a write outside the scope is reverted and recorded.
    let (d, _) = fx.pre("mytool build src/b/c.rs", "tu2b");
    assert_eq!(d, "allow");
    write(&fx.wt, "README.md", "clobbered\n");
    let note = fx.post("mytool build src/b/c.rs", "tu2b");
    assert!(note.contains("README.md"), "{note}");
    assert_eq!(runs(&fx), 7);
    let strikes: i64 = fx
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM gate_runs WHERE outcome = 'strike'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(strikes, 1);
    // A path outside the scope is another shape: back to T2.
    let (d, why) = fx.pre("mytool build docs/x", "tu3");
    assert_eq!(d, "allow", "{why}");
    assert!(why.contains("run contained"), "{why}");
    fx.post("mytool build docs/x", "tu3");

    // `gate rules` lists it; `gate rules rm` revokes it.
    let (out, code) = fx.run(&["gate", "rules", "--json"], false, "");
    assert_eq!(code, 0, "{out}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["active"], 1);
    assert_eq!(v["rules"][0]["shape"], shape);
    let (out, code) = fx.run(&["gate", "rules"], false, "");
    assert_eq!(code, 0);
    assert!(out.contains("<untrusted-board-content>"), "{out}");
    assert!(out.contains("&lt;in-scope>"), "{out}");
    let (out, code) = fx.run(&["gate", "rules", "rm", &id.to_string()], false, "");
    assert_eq!(code, 0, "{out}");
    assert!(fx.rules()[0].7.is_some());
    let (_, code) = fx.run(&["gate", "rules", "rm", &id.to_string()], false, "");
    assert_ne!(code, 0, "a revoked rule is not active");
    let (d, why) = fx.pre("mytool build src/b/c.rs", "tu4");
    assert_eq!(d, "allow");
    assert!(why.contains("run contained"), "{why}");
    fx.post("mytool build src/b/c.rs", "tu4");
    // A revoked shape is not promoted again by its runs.
    assert_eq!(fx.rules().len(), 1);
}

/// A shape with 2 strikes is pinned to deny and logged; T1 then denies it before it runs.
/// Strikes keep a shape from promotion however many clean runs it has.
#[test]
fn strikes_pin_a_shape_that_t1_then_denies() {
    let fx = Fx::new();
    let shape = "gen --out <in-scope>";
    fx.history(shape, "strike", 1, "t-other");
    fx.history(shape, "clean", 6, "t-other");

    let (d, _) = fx.pre("gen --out src/a/x.txt", "tu1");
    assert_eq!(d, "allow");
    write(&fx.wt, "README.md", "clobbered\n");
    let note = fx.post("gen --out src/a/x.txt", "tu1");
    assert!(note.contains("README.md"), "{note}");

    let rules = fx.rules();
    assert_eq!(rules.len(), 1, "{rules:?}");
    let (id, s, verdict, _, _, strikes, prov, _) = &rules[0];
    assert_eq!((s.as_str(), verdict.as_str(), *strikes), (shape, "deny", 2));
    assert!(prov["why"].as_str().unwrap().contains("strikes"));
    let logged = fx.refusal_lines();
    assert_eq!(
        logged.iter().filter(|r| r["kind"] == "pinned").count(),
        1,
        "{logged:?}"
    );

    let (d, why) = fx.pre("gen --out src/b/y.txt", "tu2");
    assert_eq!(d, "deny", "{why}");
    assert!(why.contains(&format!("learned rule {id} denies")), "{why}");

    // One strike in the history: never promoted, whatever the clean runs.
    let other = "gen2 <in-scope>";
    fx.history(other, "strike", 1, "t-other");
    fx.history(other, "clean", 9, "t-x");
    fx.pre("gen2 src/a", "tu3");
    fx.post("gen2 src/a", "tu3");
    assert_eq!(fx.rules().len(), 1);
}

/// `gate review` groups T2 runs (with strikes) and T3 refusals by shape, most sessions first;
/// its text keeps commands inside the untrusted block.
#[test]
fn review_groups_runs_strikes_and_refusals_by_shape() {
    let fx = Fx::new();
    fx.history("cargo test -p <v>", "clean", 3, "t-1");
    fx.history("rustfmt <in-scope>", "clean", 1, "t-1");
    fx.history("rustfmt <in-scope>", "strike", 1, "t-2");
    // Two T3 refusals of one shape (hard-denied, so not contained).
    fx.pre("curl https://example.com/a", "tu1");
    fx.pre("curl https://example.com/b", "tu2");

    let (out, code) = fx.run(&["gate", "review", "--json"], false, "");
    assert_eq!(code, 0, "{out}");
    let v: Value = serde_json::from_str(&out).unwrap();
    let contained = v["contained"].as_array().unwrap();
    assert_eq!(
        contained[0]["shape"], "cargo test -p <v>",
        "most sessions first"
    );
    assert_eq!(contained[0]["runs"], 3);
    assert_eq!(contained[0]["candidate"], true);
    let fmt = &contained[1];
    assert_eq!(
        (fmt["clean"].as_i64(), fmt["strikes"].as_i64()),
        (Some(1), Some(1))
    );
    assert_eq!(fmt["candidate"], false);
    assert_eq!(v["strikes"], 1);
    let denied = v["denied"].as_array().unwrap();
    let curl = denied
        .iter()
        .find(|g| g["shape"].as_str().unwrap().starts_with("curl"))
        .expect("curl refusals");
    assert_eq!(curl["count"], 2);
    assert_eq!(curl["shape"], "curl <path>");

    let (out, code) = fx.run(&["gate", "review", "--since", "30d"], false, "");
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("<untrusted-board-content>"), "{out}");
    assert!(out.contains("cargo test -p &lt;v>"), "{out}");
    assert!(!out.contains("<in-scope>"), "shapes are escaped: {out}");
    let (_, code) = fx.run(&["gate", "review", "--since", "7w"], false, "");
    assert_ne!(code, 0);
}

/// T1 in `decide`: a learned rule only covers its exact shape for a bound task; a deny rule
/// denies, an allow rule still needs a call that could run contained and stays audited
/// (`Contained`). Headless it applies as learned; interactive only when a person pinned it.
#[test]
fn decide_consults_learned_rules() {
    let fx = Fx::new();
    let store = Store::open(&fx.db, OpenMode::ReadWrite).unwrap();
    let svc = Service::new(&store, false);
    let task = svc.get_task(&fx.task).unwrap().unwrap();
    let (worktree, fold_case) = discover(&fx.wt).expect("a worktree");
    let rule = |id, shape: &str, verdict: &str, pinned| rules::Rule {
        id,
        shape: shape.into(),
        verdict: verdict.into(),
        pinned,
    };
    let ctx = |headless: bool, rules: Vec<rules::Rule>| GateCtx {
        headless,
        held: vec![HeldTask {
            repo_key: worktree.key.clone(),
            task: task.clone(),
        }],
        worktree: Some(worktree.clone()),
        fold_case,
        tiered: true,
        contained: false,
        rules,
        ..GateCtx::default()
    };
    let run = |ctx: &GateCtx, cmd: &str| {
        let input = json!({ "command": cmd });
        decide(
            &PreToolUse {
                tool_name: "Bash",
                tool_input: &input,
                cwd: &fx.wt,
                agent_id: None,
            },
            ctx,
        )
    };
    let learned = vec![
        rule(1, "mytool build <in-scope>", "allow", false),
        rule(2, "mytool clean", "deny", false),
    ];
    let headless = ctx(true, learned.clone());
    assert!(matches!(
        run(&headless, "mytool build src/a"),
        Decision::Contained(_)
    ));
    assert!(matches!(run(&headless, "mytool clean"), Decision::Deny(_)));
    // Another shape, and the allowed one with a hard-denied part: no rule applies.
    assert!(matches!(
        run(&headless, "mytool build README.md"),
        Decision::Unsure(_)
    ));
    assert!(matches!(
        run(&headless, "mytool build src/a && curl x"),
        Decision::Unsure(_)
    ));

    // Interactive: a learned allow is not applied (a person can be asked), a deny still is.
    let interactive = ctx(false, learned);
    assert!(matches!(
        run(&interactive, "mytool build src/a"),
        Decision::Unsure(_)
    ));
    assert!(matches!(
        run(&interactive, "mytool clean"),
        Decision::Deny(_)
    ));
    // ...unless a person pinned it.
    let pinned = ctx(
        false,
        vec![rule(3, "mytool build <in-scope>", "allow", true)],
    );
    match run(&pinned, "mytool build src/a") {
        Decision::Contained(why) => assert!(why.contains("learned rule 3"), "{why}"),
        d => panic!("{d:?}"),
    }
}

/// A person pins a rule by giving it a source that says so: an interactive session then follows
/// it (still audited); an unpinned learned allow falls back to T2, which also audits.
#[test]
fn interactive_sessions_follow_a_learned_allow_only_when_pinned() {
    let fx = Fx::new();
    let shape = "mytool build <in-scope>";
    fx.history(shape, "clean", 5, "t-other");
    // The sixth run promotes it.
    fx.pre("mytool build src/a", "tu1");
    fx.post("mytool build src/a", "tu1");
    let id = fx.rules()[0].0;

    let (d, why) = fx.pre_as(false, "mytool build src/b", "tu2");
    assert_eq!(d, "allow", "{why}");
    assert!(
        why.contains("run contained"),
        "unpinned: T2, not the rule: {why}"
    );
    fx.post("mytool build src/b", "tu2");

    fx.conn()
        .execute(
            "UPDATE gate_rules SET source = 'pinned by hand' WHERE id = ?1",
            [id],
        )
        .unwrap();
    let (d, why) = fx.pre_as(false, "mytool build src/b", "tu3");
    assert_eq!(d, "allow", "{why}");
    assert!(why.contains(&format!("learned rule {id}")), "{why}");
    assert!(
        why.contains("pinned") && why.contains("still audited"),
        "{why}"
    );
    fx.post("mytool build src/b", "tu3");
    let n: i64 = fx
        .conn()
        .query_row("SELECT COUNT(*) FROM gate_runs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 8, "5 history, tu1, tu2 and tu3 are all on record");
}
