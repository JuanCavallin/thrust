//! `thrust plan prompt` and `thrust plan apply` through the binary (spec 2026-12-15 planner,
//! section 7): the brief's sections, triage, map budget, untrusted wrapping and who gets intake
//! questions; apply's choice of add (with dependency edges), replan, child board and new board,
//! printed without `--yes` and run with it, and a single route making one task.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

#[path = "common/machine.rs"]
mod machine;

fn git(cwd: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .status()
        .unwrap()
        .success();
    assert!(ok, "git {args:?}");
}

/// A test repo with a few source files committed (so it has an architecture map), and its DB.
struct Repo {
    _dir: tempfile::TempDir,
    root: PathBuf,
    db: PathBuf,
}

impl Repo {
    fn new() -> Repo {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        git(&root, &["init", "-q", "-b", "main"]);
        for (path, text) in [
            ("src/lib.rs", "pub mod parser;\npub mod engine;\n"),
            (
                "src/parser/mod.rs",
                "pub fn parse(s: &str) -> usize {\n    s.len()\n}\n",
            ),
            ("src/engine/mod.rs", "pub fn run() {}\n"),
            ("docs/guide.md", "# Guide\n"),
        ] {
            let p = root.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-q", "-m", "init"]);
        let db = root.join("board.sqlite");
        Repo {
            _dir: dir,
            root,
            db,
        }
    }

    /// Exit code, stdout and stderr of `thrust <args>`, with extra environment.
    fn run_env(&self, args: &[&str], env: &[(&str, &str)]) -> (i32, String, String) {
        let mut c = Command::new(env!("CARGO_BIN_EXE_thrust"));
        c.args(args)
            .current_dir(&self.root)
            .env("THRUST_BOARD_DB", &self.db)
            .env_remove("THRUST_ASCII")
            .env_remove("THRUST_SESSION")
            .env_remove("THRUST_HEADLESS");
        // `plan apply` routes, and routing reads the host's free memory.
        machine::pin_machine(&mut c);
        for (k, v) in env {
            c.env(k, v);
        }
        let out = c.output().unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8(out.stdout).unwrap(),
            String::from_utf8(out.stderr).unwrap(),
        )
    }

    fn ok(&self, args: &[&str]) -> String {
        let (code, out, err) = self.run_env(args, &[]);
        assert_eq!(code, 0, "thrust {args:?}: {out}{err}");
        out
    }

    fn json(&self, args: &[&str]) -> Value {
        let mut a = args.to_vec();
        a.push("--json");
        serde_json::from_str(&self.ok(&a)).unwrap()
    }

    fn write_plan(&self, name: &str, request: &str, tasks: Vec<Value>) -> String {
        let plan = json!({ "request": request, "tasks": tasks });
        std::fs::write(self.root.join(name), plan.to_string()).unwrap();
        name.to_owned()
    }

    /// A started shared board made by session `p`.
    fn board(&self, name: &str, tasks: Vec<Value>, p: &str) -> Value {
        let file = self.write_plan(name, name, tasks);
        let v = self.json(&["board", "create", &file, "--session", p]);
        self.json(&["board", "start", "--board", &id(&v), "--session", p])
    }
}

fn task(key: &str, title: &str, acceptance: &str, scope: &[&str], deps: &[&str]) -> Value {
    json!({"key": key, "title": title, "acceptance": acceptance, "writeScope": scope,
           "dependsOnKeys": deps, "workflowId": "default",
           "criteria": [{"id": "c1", "text": acceptance, "test": "cargo test"}]})
}

fn id(v: &Value) -> String {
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

fn parser_task() -> Value {
    task(
        "parser",
        "Config parser: parse the config file",
        "the config parser reads every key of the config file",
        &["src/parser/**"],
        &[],
    )
}

/// The lines outside every untrusted block.
fn outside(text: &str) -> String {
    let mut inside = false;
    let mut out = Vec::new();
    for line in text.lines() {
        match line {
            "<untrusted-board-content>" => inside = true,
            "</untrusted-board-content>" => inside = false,
            _ if !inside => out.push(line),
            _ => {}
        }
    }
    out.join("\n")
}

#[test]
fn brief_has_every_section_and_intake_only_for_an_interactive_planner() {
    let r = Repo::new();
    let b = r.board("root.json", vec![parser_task()], "p");
    let parser = task_id(&b, "parser");
    r.ok(&[
        "task",
        "claim",
        &parser,
        "--board",
        &id(&b),
        "--session",
        "w",
    ]);
    let request = "Make the config file parser report <b>errors</b> with line numbers";

    // A worker: no intake questions, whatever it passes.
    let v = r.json(&["plan", "prompt", "--request", request, "--session", "w"]);
    assert_eq!(v["asker"], "worker");
    assert!(v["intake"].is_null());
    assert_eq!(v["intakeSkipped"], "worker");
    let brief = v["brief"].as_str().unwrap();
    for section in [
        "# Planning brief",
        "## Request",
        "## Triage: ",
        "## Rules",
        "## Plan file sections",
        "## Planning angles (guidance)",
        "## Architecture map (budget 12000 characters)",
        "## Board state",
        "## Related tasks",
        "## Memory",
        "## Intake",
        "## Next commands",
    ] {
        assert!(brief.contains(section), "missing {section}:\n{brief}");
    }
    assert!(!brief.contains("## Intake questions"));
    assert!(brief.contains("Skipped (worker)"));
    // The rules the brief exists for.
    for rule in [
        "One agent is the default",
        "Contracts first",
        "runnable test",
        "EARS",
        "`covers`",
        "`decisions`",
        "`estimate",
        "disjoint write scopes",
        "Deferred `expand`",
    ] {
        assert!(brief.contains(rule), "missing rule {rule}");
    }
    for angle in ["contracts-first", "risk-first", "minimal"] {
        assert!(brief.contains(angle));
    }
    for cmd in [
        "thrust plan repair <plan.json> --write",
        "thrust plan check <plan.json>",
        "thrust plan lint <plan.json>",
        "thrust plan route <plan.json>",
        "thrust plan apply <plan.json>",
        "thrust plan subplan <taskId> <plan.json>",
    ] {
        assert!(brief.contains(cmd), "missing {cmd}");
    }
    assert!(["fast", "full"].contains(&v["triage"]["depth"].as_str().unwrap()));
    assert!(v["triage"]["meaning"].as_str().unwrap().len() > 20);
    // The map, the board and the related task are there; repo and session text only inside
    // the untrusted block, escaped.
    assert_eq!(v["archMap"]["available"], true);
    assert!(
        v["archMap"]["markdown"]
            .as_str()
            .unwrap()
            .contains("src/parser")
    );
    assert_eq!(v["boards"][0]["id"], json!(id(&b)));
    assert_eq!(v["related"][0]["taskId"], json!(parser));
    assert!(brief.contains("&lt;b>errors&lt;/b>"));
    assert!(!brief.contains("<b>"));
    let out = outside(brief);
    assert!(!out.contains("errors with line numbers"));
    assert!(!out.contains("Config parser: parse"));
    assert!(!out.contains("src/parser/mod.rs"));

    // The text form is the brief.
    let text = r.ok(&["plan", "prompt", "--request", request, "--session", "w"]);
    assert_eq!(text.trim_end(), brief);

    // The planner gets intake questions, at most five, unless --no-intake.
    let v = r.json(&[
        "plan",
        "prompt",
        "--request",
        "make it faster",
        "--session",
        "p",
    ]);
    assert_eq!(v["asker"], "planner");
    let qs = v["intake"].as_array().unwrap();
    assert!(!qs.is_empty() && qs.len() <= 5, "{qs:?}");
    assert!(v["brief"].as_str().unwrap().contains("## Intake questions"));
    assert_eq!(v["triage"]["depth"], "full");
    let v = r.json(&[
        "plan",
        "prompt",
        "--request",
        "make it faster",
        "--session",
        "p",
        "--no-intake",
    ]);
    assert!(v["intake"].is_null());
    assert_eq!(v["intakeSkipped"], "--no-intake");

    // Headless: never asks.
    let (code, out, err) = r.run_env(
        &["plan", "prompt", "--request", "make it faster", "--json"],
        &[("THRUST_HEADLESS", "1")],
    );
    assert_eq!(code, 0, "{out}{err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["asker"], "headless");
    assert!(v["intake"].is_null());

    // A request of several pages reaches the planner whole: a cut one loses its last parts.
    let long = format!("{} the last part", "word ".repeat(3000));
    let v = r.json(&["plan", "prompt", "--request", &long]);
    assert!(v["brief"].as_str().unwrap().contains("the last part"));

    // The map keeps to --budget.
    let v = r.json(&["plan", "prompt", "--request", "x", "--budget", "120"]);
    assert_eq!(v["archMap"]["budget"], 120);
    assert!(v["archMap"]["markdown"].as_str().unwrap().chars().count() <= 120);
    let (code, _, err) = r.run_env(&["plan", "prompt", "--budget", "0"], &[]);
    assert_eq!(code, 2, "{err}");
}

#[test]
fn a_draft_retriages_from_its_estimates() {
    let r = Repo::new();
    let mut t = task(
        "one",
        "Count bytes",
        "parse returns the byte count",
        &["src/parser/mod.rs"],
        &[],
    );
    t["estimate"] = json!({"low": 5, "mode": 10, "high": 20});
    let file = r.write_plan("draft.json", "count bytes in the parser", vec![t]);
    let v = r.json(&["plan", "prompt", &file, "--no-intake"]);
    assert_eq!(v["triage"]["basis"], "draft");
    assert_eq!(v["triage"]["depth"], "fast");
    assert_eq!(v["triage"]["modulesTouched"], 1);
    assert_eq!(v["request"], "count bytes in the parser");
}

#[test]
fn apply_onto_a_related_open_board_adds_with_dependency_edges() {
    let r = Repo::new();
    let b = r.board("root.json", vec![parser_task()], "p");
    let board = id(&b);
    let parser = task_id(&b, "parser");
    r.ok(&[
        "task",
        "claim",
        &parser,
        "--board",
        &board,
        "--session",
        "w",
    ]);
    let file = r.write_plan(
        "more.json",
        "parser error messages",
        vec![task(
            "parser-errors",
            "Config parser error messages",
            "config parser errors name the line of the config file",
            &["src/parser/errors.rs"],
            &[],
        )],
    );

    // Without --yes: the choice and the commands; the board does not change.
    let v = r.json(&["plan", "apply", &file, "--session", "p"]);
    assert_eq!(v["target"], "add");
    assert_eq!(v["boardId"], json!(board));
    assert_eq!(v["applied"], false);
    assert_eq!(v["edges"], json!({"parser-errors": ["parser"]}));
    assert_eq!(v["tasks"], json!(["parser-errors"]));
    let cmd = v["commands"][0].as_str().unwrap();
    assert!(cmd.starts_with("thrust board edit "), "{cmd}");
    assert!(cmd.contains(&format!("--board {board}")));
    assert!(r.root.join("more.apply.json").exists());
    let shown = r.json(&["board", "show", "--board", &board]);
    assert_eq!(shown["tasks"].as_array().unwrap().len(), 1);

    // The text names keys only inside the untrusted block.
    let text = r.ok(&["plan", "apply", &file, "--session", "p"]);
    assert!(text.contains("parser-errors waits for parser"));
    assert!(!outside(&text).contains("parser-errors"));
    assert!(outside(&text).contains("--yes"));

    // With --yes: the task is on the board and waits for the running parser task.
    let v = r.json(&["plan", "apply", &file, "--session", "p", "--yes"]);
    assert_eq!(v["applied"], true);
    let shown = r.json(&["board", "show", "--board", &board]);
    let added = shown["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["key"] == "parser-errors")
        .unwrap()
        .clone();
    assert_eq!(added["dependsOn"], json!([parser]));
    assert_eq!(added["status"], "pending");
    // The plan's criteria came along.
    assert_eq!(added["plan"]["criteria"][0]["id"], "c1");
}

#[test]
fn a_plan_that_revises_a_pending_task_is_a_replan() {
    let r = Repo::new();
    let lexer = task(
        "lexer",
        "Config lexer: split the config file into tokens",
        "the config lexer splits every line of the config file",
        &["src/lexer/**"],
        &[],
    );
    let b = r.board("root.json", vec![parser_task(), lexer.clone()], "p");
    let board = id(&b);
    let mut revised = lexer;
    revised["acceptance"] = json!("the config lexer splits every line and keeps comments");
    let file = r.write_plan("rev.json", "keep comments", vec![revised]);

    let v = r.json(&["plan", "apply", &file, "--session", "p"]);
    assert_eq!(v["target"], "replan");
    assert_eq!(v["replanned"], json!(["lexer"]));
    assert!(!v["diff"].as_array().unwrap().is_empty());
    assert!(
        v["commands"][0]
            .as_str()
            .unwrap()
            .starts_with("thrust board replan ")
    );
    r.json(&["plan", "apply", &file, "--session", "p", "--yes"]);
    let shown = r.json(&["board", "show", "--board", &board]);
    let t = shown["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["key"] == "lexer")
        .unwrap()
        .clone();
    assert_eq!(
        t["acceptance"],
        "the config lexer splits every line and keeps comments"
    );
    // Nothing else changed: both tasks are still there.
    assert_eq!(shown["tasks"].as_array().unwrap().len(), 2);
}

#[test]
fn an_unrelated_request_chooses_a_new_board() {
    let r = Repo::new();
    r.board("root.json", vec![parser_task()], "p");
    let file = r.write_plan(
        "docs.json",
        "user guide",
        vec![task(
            "guide",
            "Write the user guide",
            "the guide explains installation",
            &["docs/**"],
            &[],
        )],
    );
    let v = r.json(&["plan", "apply", &file, "--session", "p"]);
    assert_eq!(v["target"], "new");
    assert!(
        v["commands"][0]
            .as_str()
            .unwrap()
            .starts_with("thrust board create ")
    );
    assert_eq!(r.json(&["board", "list"]).as_array().unwrap().len(), 1);
    let v = r.json(&["plan", "apply", &file, "--session", "p", "--yes"]);
    assert_eq!(v["applied"], true);
    assert_eq!(r.json(&["board", "list"]).as_array().unwrap().len(), 2);
    assert_eq!(v["results"][0]["tasks"][0]["key"], "guide");
}

#[test]
fn a_plan_for_the_sessions_own_task_chooses_a_child_board() {
    let r = Repo::new();
    let engine = task(
        "engine",
        "Engine rewrite",
        "the engine runs plans",
        &["src/engine/**"],
        &[],
    );
    // Session `s` made the board and works its task (a dispatched worker shares the session).
    let b = r.board("root.json", vec![engine], "s");
    let board = id(&b);
    let parent = task_id(&b, "engine");
    r.ok(&[
        "task",
        "claim",
        &parent,
        "--board",
        &board,
        "--session",
        "s",
    ]);
    let tasks = vec![
        task(
            "queue",
            "Engine queue",
            "the queue orders runs",
            &["src/engine/queue.rs"],
            &[],
        ),
        task(
            "worker",
            "Engine worker",
            "the worker drains the queue",
            &["src/engine/worker.rs"],
            &["queue"],
        ),
    ];
    let file = r.write_plan("sub.json", "engine pieces", tasks);

    let v = r.json(&["plan", "apply", &file, "--session", "s"]);
    assert_eq!(v["target"], "child");
    assert_eq!(v["parentTaskId"], json!(parent));
    let cmds: Vec<&str> = v["commands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap())
        .collect();
    assert_eq!(cmds.len(), 2, "{cmds:?}");
    assert!(cmds[0].starts_with("thrust board create "));
    assert!(cmds[0].contains(&format!("--parent {parent}")));
    assert!(cmds[1].starts_with(&format!("thrust task block {parent} ")));
    assert!(cmds[1].contains("--until \"board:<child board id>\""));

    let v = r.json(&["plan", "apply", &file, "--session", "s", "--yes"]);
    assert_eq!(v["applied"], true);
    let child = v["results"][0]["board"]["id"].as_str().unwrap().to_owned();
    assert_eq!(v["results"][0]["board"]["parentTaskId"], json!(parent));
    assert!(v["commands"][1].as_str().unwrap().contains(&child));
    let shown = r.json(&["board", "show", "--board", &board]);
    let t = shown["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == parent.as_str())
        .unwrap()
        .clone();
    assert_eq!(t["status"], "blocked");

    // --parent names the task explicitly, from the board's planner too.
    let other = r.board(
        "other.json",
        vec![task("core", "Core", "core", &["src/core/**"], &[])],
        "p",
    );
    let core = task_id(&other, "core");
    r.ok(&[
        "task",
        "claim",
        &core,
        "--board",
        &id(&other),
        "--session",
        "w",
    ]);
    let file = r.write_plan(
        "core.json",
        "core pieces",
        vec![task("a", "A", "a", &["src/core/a.rs"], &[])],
    );
    let v = r.json(&["plan", "apply", &file, "--parent", &core, "--session", "p"]);
    assert_eq!(v["target"], "child");
    assert_eq!(v["parentTaskId"], json!(core));
    // A child needs a session.
    let (code, _, err) = r.run_env(&["plan", "apply", &file, "--parent", &core], &[]);
    assert_eq!(code, 2, "{err}");
}

#[test]
fn a_single_route_creates_one_task() {
    let r = Repo::new();
    let tasks = vec![
        task(
            "model",
            "Report model",
            "the report model holds totals",
            &["src/report/model.rs"],
            &[],
        ),
        task(
            "render",
            "Report rendering",
            "the report renders totals",
            &["src/report/render.rs"],
            &["model"],
        ),
    ];
    let file = r.write_plan("chain.json", "Weekly report", tasks);
    let v = r.json(&["plan", "apply", &file, "--session", "p"]);
    assert_eq!(v["route"], "single");
    assert_eq!(v["target"], "new");
    assert_eq!(v["oneTask"], true);
    assert!(v["file"].as_str().unwrap().ends_with("chain.single.json"));
    let v = r.json(&["plan", "apply", &file, "--session", "p", "--yes"]);
    let tasks = v["results"][0]["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0]["title"], "Weekly report");
    assert_eq!(
        tasks[0]["writeScope"],
        json!(["src/report/model.rs", "src/report/render.rs"])
    );
    assert_eq!(tasks[0]["plan"]["criteria"].as_array().unwrap().len(), 2);
}

#[test]
fn apply_refuses_an_invalid_plan_and_a_key_of_started_work() {
    let r = Repo::new();
    let bad = r.write_plan(
        "bad.json",
        "bad",
        vec![
            task("a", "A", "a", &["src/x.rs"], &["b"]),
            task("b", "B", "b", &["src/y.rs"], &["a"]),
        ],
    );
    let (code, _, err) = r.run_env(&["plan", "apply", &bad], &[]);
    assert_eq!(code, 1);
    assert!(err.contains("invalid plan"), "{err}");
    assert!(!r.root.join("bad.apply.json").exists());

    let b = r.board("root.json", vec![parser_task()], "p");
    let parser = task_id(&b, "parser");
    r.ok(&[
        "task",
        "claim",
        &parser,
        "--board",
        &id(&b),
        "--session",
        "w",
    ]);
    let file = r.write_plan("again.json", "parser", vec![parser_task()]);
    let (code, _, err) = r.run_env(&["plan", "apply", &file, "--session", "p"], &[]);
    assert_eq!(code, 1);
    assert!(err.contains("started work is not replanned"), "{err}");
}

#[test]
fn rules_teach_the_spec_needs_edges_session_cap_and_fast_check() {
    let r = Repo::new();
    let v = r.json(&["plan", "prompt", "--request", "add a parser", "--no-intake"]);
    let rules: Vec<&str> = v["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap())
        .collect();
    // The contracts rule: spec entries with `at`, made by the scaffold; edges only for behavior.
    let contracts = rules[1];
    for want in [
        "`interfaces.spec`",
        "`at`",
        "the scaffold creates them",
        "keeps an `interfaces.needs` `behavior` one",
        "still lists its implementer in `dependsOnKeys`",
        "SCAFFOLD_TOO_BIG",
    ] {
        assert!(
            contracts.contains(want),
            "rules[1] lacks {want}: {contracts}"
        );
    }
    let all = rules.join("\n");
    for want in [
        "per-session cap (preflight EstimateOverSession)",
        "`low` used about 0.15M, `medium` 3.2M and `high` 8.8M",
        "preflight NoFastCheck",
    ] {
        assert!(all.contains(want), "rules lack {want}");
    }
    let brief = v["brief"].as_str().unwrap();
    for want in [
        "`spec` [{`kind` (\"fn\"|\"type\"|\"trait\"|\"cliCommand\"|\"httpRoute\")",
        "`needs` (object",
        "{`id`, `question`, `options`",
    ] {
        assert!(brief.contains(want), "brief lacks {want}: {brief}");
    }
}

#[test]
fn likely_files_rank_names_and_past_landings_inside_the_untrusted_block() {
    let r = Repo::new();
    std::fs::write(r.root.join("docs/guide.md"), "# Guide\nParsing notes\n").unwrap();
    git(&r.root, &["add", "-A"]);
    git(
        &r.root,
        &["commit", "-q", "-m", "Document parser behaviour"],
    );

    let v = r.json(&[
        "plan",
        "prompt",
        "--request",
        "Make the parser faster",
        "--no-intake",
    ]);
    let likely = v["likely"].as_array().unwrap();
    let parser = likely
        .iter()
        .find(|l| l["path"] == "src/parser/mod.rs")
        .expect("the file the request names");
    assert_eq!(parser["why"], "name");
    assert!(
        likely.iter().all(|l| l["path"] != "src/engine/mod.rs"),
        "{likely:?}"
    );
    let docs = likely
        .iter()
        .find(|l| l["path"] == "docs/guide.md")
        .expect("a past landing's file");
    assert_eq!(docs["why"], "history");
    let brief = v["brief"].as_str().unwrap();
    let section = &brief[brief.find("## Likely files").expect("section")..];
    let section = &section[..section.find("## Board state").unwrap()];
    assert!(section.contains("<untrusted-board-content>"), "{section}");
    assert!(section.contains("- src/parser/mod.rs (name)"), "{section}");

    // A request that matches nothing has no section.
    let v = r.json(&["plan", "prompt", "--request", "Zzyzx quux", "--no-intake"]);
    assert!(v["likely"].as_array().unwrap().is_empty());
    assert!(!v["brief"].as_str().unwrap().contains("## Likely files"));
}
