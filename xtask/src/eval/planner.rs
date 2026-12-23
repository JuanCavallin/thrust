//! The `planner` arm kind (docs/eval.md, "Planner replay"): a history task replayed as a
//! planning exercise instead of an implementation one.
//!
//! At the task's base commit one `claude -p` session gets `thrust plan prompt`'s brief for
//! `request.md` and answers with a plan file; the plan is repaired and linted with thrust, then
//! scored with `thrust plan score` against the files the merge commit really changed. No task of
//! the plan runs, so a cell costs one planning session. The brief is built, and the plan scored,
//! in a clone of the repo at the base with its history up to there (the architecture map's hot
//! files and couplings need it); the model runs in the usual fresh repo with no history past
//! the base and only Read, Glob and Grep, so it cannot see the merge commit.
//!
//! A cell is `landed` when the replay is clean: a valid plan with no spillover, no concurrent
//! collision and no missing barrier. The measures themselves (recall, precision, rates) go in
//! the cell's `planner` object and in the report.
//!
//! The model is the only part that needs a login. [`PlanSource::Reference`] feeds the task's own
//! `plan.json` through everything else, which is what `--dry-run` does with a planner arm.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, bail};
use serde_json::{Value, json};

use super::{
    Arm, ArmRun, History, Opts, Ran, Source, Status, Task, apply_result, claude_bin, clone_at,
    exec, git, infra_fault, leak_markers, mean, read_stream, safe, tail, thrust_exe,
};

/// One thrust command or git step.
const STEP_LIMIT: Duration = Duration::from_secs(300);

/// Where a cell's plan comes from.
pub(super) enum PlanSource<'a> {
    /// One planning session by the arm's model and effort, run in `repo`: a fresh checkout of
    /// the base with no history.
    Model { arm: &'a Arm, repo: &'a Path },
    /// The task's own `plan.json`, standing in for a model.
    Reference,
}

/// What a replay measured and what the model cost.
pub(super) struct Replay {
    pub run: ArmRun,
    /// The `planner` object of the cell record; `null` when no plan was produced.
    pub metrics: Value,
}

/// A whole planner cell for the arm: its record, as `run_cell` writes it.
pub(super) fn cell(
    root: &Path,
    o: &Opts,
    task: &Task,
    arm: &Arm,
    repo: &Path,
    dir: &Path,
) -> anyhow::Result<Value> {
    let Source::History(h) = &task.source else {
        bail!(
            "{}: planner arms replay history tasks (--corpus history)",
            task.id
        );
    };
    let exe = thrust_exe(root, o, arm);
    let r = replay(&o.repo, &exe, task, h, PlanSource::Model { arm, repo }, dir)?;
    let (status, why) = if let Some(i) = &r.run.infra {
        (Status::Infra, i.clone())
    } else if r.run.timed_out {
        (Status::Timeout, String::new())
    } else if r.run.cost > task.max_cost {
        (Status::OverCost, String::new())
    } else if is_clean(&r.metrics) {
        (Status::Landed, String::new())
    } else {
        let why = r.metrics["why"]
            .as_str()
            .unwrap_or("the replay is not clean");
        (Status::Failed, why.to_owned())
    };
    let run = &r.run;
    Ok(json!({
        "status": status.as_str(),
        "infra": run.infra,
        "wallSec": run.wall.as_secs_f64(),
        "costUsd": run.cost,
        "tokensIn": run.tokens_in,
        "cacheWrite": run.tokens_in.min(run.cache_write),
        "tokensOut": run.tokens_out,
        "turns": run.turns,
        "hiddenPassed": 0,
        "hiddenTotal": 0,
        "route": Value::Null,
        "leak": run.leak,
        "tail": why,
        "planner": r.metrics,
    }))
}

/// A valid plan whose replay is clean.
fn is_clean(m: &Value) -> bool {
    m["valid"] == true && m["clean"] == true
}

/// Plans `task` from `src`, repairs and lints the plan, and scores it against the merge
/// commit's diff, both from the git repo `root`. A thrust step that fails is a harness error; a plan that is no plan, or does
/// not pass `plan check` after repair, is a measurement (`valid: false`).
pub(super) fn replay(
    root: &Path,
    exe: &Path,
    task: &Task,
    h: &History,
    src: PlanSource<'_>,
    dir: &Path,
) -> anyhow::Result<Replay> {
    std::fs::create_dir_all(dir)?;
    let hist = dir.join("hist");
    let _ = std::fs::remove_dir_all(&hist);
    clone_at(root, &h.base, &hist)?;
    let result = replay_in(root, exe, task, h, src, dir, &hist);
    let _ = std::fs::remove_dir_all(&hist);
    result
}

fn replay_in(
    root: &Path,
    exe: &Path,
    task: &Task,
    h: &History,
    src: PlanSource<'_>,
    dir: &Path,
    hist: &Path,
) -> anyhow::Result<Replay> {
    let env = vec![
        (
            "THRUST_BOARD_DB".to_owned(),
            dir.join("planner.sqlite").to_string_lossy().into_owned(),
        ),
        ("THRUST_PLANNER_SIDECAR".to_owned(), String::new()),
        ("THRUST_PLANNER_PROMPT_FILE".to_owned(), String::new()),
    ];
    let thrust = |args: &[&str]| -> anyhow::Result<Ran> {
        let mut a = vec![exe.to_string_lossy().into_owned()];
        a.extend(args.iter().map(|s| (*s).to_owned()));
        exec(&a, hist, &env, None, STEP_LIMIT)
    };
    let diff = git(
        root,
        &[
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            &h.base,
            &h.merge,
        ],
    )?;
    let mut request = std::fs::read_to_string(task.dir.join("request.md"))
        .with_context(|| format!("{}: request.md", task.id))?;
    if matches!(&src, PlanSource::Model { arm, .. } if arm.config.get("stripRequestPaths") == Some(&Value::Bool(true)))
    {
        let tracked = git(hist, &["ls-files", "-z"])?;
        request = super::corpus::strip_names(
            &request,
            super::corpus::split_paths(&diff)
                .into_iter()
                .chain(super::corpus::split_paths(&tracked)),
        );
    }
    let brief = thrust(&["plan", "prompt", "--request", &request, "--no-intake"])?;
    if brief.code != Some(0) || brief.out.trim().is_empty() {
        bail!("plan prompt: {}", tail(&brief.out, 3));
    }
    std::fs::write(dir.join("brief.md"), &brief.out)?;
    let facts = thrust(&["plan", "score", "--export-facts", "--json"])?;
    if facts.code != Some(0) {
        bail!("export reward facts: {}", tail(&facts.out, 3));
    }
    std::fs::write(dir.join("facts.json"), &facts.out)?;
    let diff_path = dir.join("diff.txt");
    std::fs::write(&diff_path, &diff)?;
    let raw_path = dir.join("completion.txt");
    // A retry in the same cell must never pick up an earlier attempt's plan.
    std::fs::write(&raw_path, "")?;

    let mut run = ArmRun::default();
    let text = match src {
        PlanSource::Reference => Some(std::fs::read_to_string(task.dir.join("plan.json"))?),
        PlanSource::Model { arm, repo } => {
            let (r, reply) = model(task, arm, repo, dir, &brief.out)?;
            run = r;
            if run.infra.is_some() || run.timed_out {
                return Ok(Replay {
                    run,
                    metrics: Value::Null,
                });
            }
            reply.as_deref().and_then(extract_plan)
        }
    };
    let Some(text) = text else {
        return Ok(Replay {
            run,
            metrics: invalid("the reply held no plan JSON"),
        });
    };
    let plan = dir.join("plan.json");
    std::fs::write(raw_path, &text)?;
    std::fs::write(&plan, &text)?;
    let plan_s = plan.to_string_lossy().into_owned();

    // Mechanical repair first, as the brief tells a planner to; its check decides validity.
    let repaired = thrust(&["plan", "repair", &plan_s, "--write", "--json"])?;
    let check = json_in(&repaired.out);
    if !check.as_ref().is_some_and(|v| v["check"]["ok"] == true) {
        let why = match &check {
            Some(v) => {
                let codes: Vec<&str> = v["check"]["problems"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|p| p["code"].as_str())
                    .collect();
                format!("the plan fails plan check: {}", codes.join(", "))
            }
            None => format!("the reply is not a plan file: {}", tail(&repaired.out, 2)),
        };
        return Ok(Replay {
            run,
            metrics: invalid(&why),
        });
    }
    // Informational: the planner's own lints on what it wrote (exit 1 on an error lint).
    let lint = json_in(&thrust(&["plan", "lint", &plan_s, "--json"])?.out);

    let scored = thrust(&[
        "plan",
        "score",
        "--plan",
        &plan_s,
        "--diff-files",
        &diff_path.to_string_lossy(),
        "--json",
    ])?;
    let score = match json_in(&scored.out) {
        Some(v) if scored.code == Some(0) => v,
        _ => bail!("plan score: {}", tail(&scored.out, 3)),
    };
    std::fs::write(
        dir.join("score.json"),
        serde_json::to_string_pretty(&score)?,
    )?;
    let count = |k: &str| score[k].as_array().map_or(0, Vec::len);
    let metrics = json!({
        "valid": true,
        "tasks": score["tasks"],
        "changed": score["changed"],
        "recall": score["recall"],
        "precision": score["precision"],
        "precisionBasis": score["precisionBasis"],
        "spillover": count("spillover"),
        "spilloverRate": score["spilloverRate"],
        "collisions": count("collisions"),
        "collisionRate": score["collisionRate"],
        "barriers": count("barriers"),
        "lintErrors": lint.as_ref().map(|l| l["errors"].clone()),
        "lintWarnings": lint.as_ref().map(|l| l["warnings"].clone()),
        "clean": score["clean"],
    });
    Ok(Replay { run, metrics })
}

/// The `planner` object of a plan that is no plan.
fn invalid(why: &str) -> Value {
    json!({ "valid": false, "why": why, "clean": false })
}

/// The JSON object a thrust command printed, after any text before it.
fn json_in(out: &str) -> Option<Value> {
    serde_json::from_str(&out[out.find('{')?..]).ok()
}

/// One `claude -p` planning session on `brief`, in the fresh repo; its run and reply text.
fn model(
    task: &Task,
    arm: &Arm,
    repo: &Path,
    dir: &Path,
    brief: &str,
) -> anyhow::Result<(ArmRun, Option<String>)> {
    let tools = "Read,Glob,Grep";
    let mut a = vec![
        claude_bin(),
        "-p".into(),
        "--output-format".into(),
        "stream-json".into(),
        "--verbose".into(),
        "--strict-mcp-config".into(),
        "--setting-sources".into(),
        "project,local".into(),
        "--tools".into(),
        tools.into(),
        "--allowedTools".into(),
    ];
    a.extend(tools.split(',').map(str::to_owned));
    for (flag, key) in [("--effort", "effort"), ("--model", "model")] {
        if let Some(v) = arm.config.get(key).and_then(Value::as_str) {
            a.push(flag.into());
            a.push(v.into());
        }
    }
    let env: Vec<(String, String)> = arm.env.clone().into_iter().collect();
    let prompt = format!(
        "{brief}\n\n## Reply\n\nYou have no shell, so do not run the commands above; read the \
         repository with your tools if you need to. Reply with the complete plan file as one \
         JSON object and nothing else: no prose and no code fence."
    );
    let r = match exec(&a, repo, &env, Some(&prompt), task.max_wall) {
        Ok(r) => r,
        Err(e) => {
            return Ok((
                ArmRun {
                    infra: Some(format!("spawn: {e}")),
                    ..ArmRun::default()
                },
                None,
            ));
        }
    };
    std::fs::write(dir.join("planner.stream.jsonl"), &r.out)?;
    let mut run = ArmRun {
        wall: r.wall,
        timed_out: r.timed_out,
        ..ArmRun::default()
    };
    let (result, leak) = read_stream(&r.out, &leak_markers(task));
    run.leak = leak;
    apply_result(&mut run, &result);
    if result["is_error"] == true || r.code != Some(0) {
        run.infra = infra_fault(&r.out).map(str::to_owned);
    }
    Ok((run, result["result"].as_str().map(str::to_owned)))
}

/// The plan file in a model's reply: the whole text, else a fenced block, else the span from
/// the first `{` to the last `}`; the first of those that parses as a JSON object.
pub(super) fn extract_plan(reply: &str) -> Option<String> {
    let object = |s: &str| {
        serde_json::from_str::<Value>(s.trim())
            .ok()
            .filter(Value::is_object)
            .map(|_| s.trim().to_owned())
    };
    if let Some(p) = object(reply) {
        return Some(p);
    }
    let mut fenced = reply.split("```").skip(1).step_by(2);
    if let Some(p) = fenced.find_map(|block| {
        // The language tag is the block's first line.
        object(block.split_once('\n').map_or(block, |(_, body)| body))
    }) {
        return Some(p);
    }
    let (a, b) = (reply.find('{')?, reply.rfind('}')?);
    (a < b).then(|| object(&reply[a..=b])).flatten()
}

/// A line for the dry run and the log: the measures of one replay.
pub(super) fn summary(m: &Value) -> String {
    if m["valid"] != true {
        return format!("no valid plan: {}", m["why"].as_str().unwrap_or("?"));
    }
    let n = |k: &str| m[k].as_f64().map_or("-".to_owned(), |v| format!("{v:.2}"));
    format!(
        "recall {}, precision {} over {}, spillover {}, collisions {}, barriers {}",
        n("recall"),
        n("precision"),
        m["precisionBasis"].as_str().unwrap_or("?"),
        m["spillover"],
        m["collisions"],
        m["barriers"]
    )
}

/// A planner arm's measures over its counted cells, for the report: plans made, valid plans,
/// and the means over the valid ones.
pub(super) fn stats(cells: &[&&Value]) -> Value {
    let made: Vec<&Value> = cells
        .iter()
        .map(|c| &c["planner"])
        .filter(|m| m.is_object())
        .collect();
    let valid: Vec<&&Value> = made.iter().filter(|m| m["valid"] == true).collect();
    let avg = |k: &str| {
        let v: Vec<f64> = valid.iter().filter_map(|m| m[k].as_f64()).collect();
        (!v.is_empty()).then(|| mean(&v))
    };
    json!({
        "plans": made.len(),
        "valid": valid.len(),
        "meanRecall": avg("recall"),
        "meanPrecision": avg("precision"),
        "meanSpilloverRate": avg("spilloverRate"),
        "meanCollisions": avg("collisions"),
        "meanBarriers": avg("barriers"),
    })
}

/// [`stats`] as one report line.
pub(super) fn stats_line(s: &Value) -> String {
    let n = |k: &str| s[k].as_f64().map_or("-".to_owned(), |v| format!("{v:.2}"));
    format!(
        "  planner: {} of {} plans valid; means over those: recall {}, precision {}, spillover rate {}, collisions {}, barriers {}",
        s["valid"],
        s["plans"],
        n("meanRecall"),
        n("meanPrecision"),
        n("meanSpilloverRate"),
        n("meanCollisions"),
        n("meanBarriers")
    )
}

/// `--dry-run` for planner arms: every history task's own plan through the whole replay except
/// the model. Informational like the route check, except that a reference plan that is not a
/// valid plan, or a thrust step that fails, is a problem with the set.
pub(super) fn dry_run(root: &Path, o: &Opts, tasks: &[&Task]) -> anyhow::Result<Vec<String>> {
    let exe = o.thrust.clone().unwrap_or_else(|| {
        root.join("target/release")
            .join(format!("thrust{}", std::env::consts::EXE_SUFFIX))
    });
    if !exe.is_file() {
        println!(
            "planner: skipped, no thrust binary at {} (--thrust <exe>)",
            exe.display()
        );
        return Ok(Vec::new());
    }
    let mut problems = Vec::new();
    for t in tasks {
        let Source::History(h) = &t.source else {
            continue;
        };
        let dir = o.out.join("planner-dry").join(safe(&t.id));
        match replay(&o.repo, &exe, t, h, PlanSource::Reference, &dir) {
            Ok(r) if r.metrics["valid"] == true => {
                println!(
                    "planner ok   {}: {} (reference plan)",
                    t.id,
                    summary(&r.metrics)
                );
            }
            Ok(r) => {
                println!("planner FAIL {}: {}", t.id, summary(&r.metrics));
                problems.push(format!("{}: planner: {}", t.id, summary(&r.metrics)));
            }
            Err(e) => {
                println!("planner FAIL {}: {e:#}", t.id);
                problems.push(format!("{}: planner: {e:#}", t.id));
            }
        }
    }
    Ok(problems)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eval::{init_repo, parse_opts, sv};

    #[test]
    fn a_plan_is_found_in_a_bare_fenced_or_chatty_reply() {
        let plan = r#"{"tasks":[{"key":"a"}]}"#;
        assert_eq!(extract_plan(plan).as_deref(), Some(plan));
        assert_eq!(
            extract_plan(&format!("\n  {plan}\n")).as_deref(),
            Some(plan)
        );
        let fenced = format!("Here is the plan:\n```json\n{plan}\n```\nDone.");
        assert_eq!(extract_plan(&fenced).as_deref(), Some(plan));
        let two = format!("```text\nnot json\n```\n```\n{plan}\n```");
        assert_eq!(extract_plan(&two).as_deref(), Some(plan));
        let chatty = format!("Sure! {plan} Hope that helps.");
        assert_eq!(extract_plan(&chatty).as_deref(), Some(plan));
        // No object, a broken one and an array are no plan file reply.
        assert_eq!(extract_plan("I cannot plan this."), None);
        assert_eq!(extract_plan("{\"tasks\": [}"), None);
        assert_eq!(extract_plan("[1, 2]"), None);
    }

    #[test]
    fn a_cell_lands_only_on_a_clean_valid_replay() {
        assert!(is_clean(&json!({"valid": true, "clean": true})));
        assert!(!is_clean(&json!({"valid": true, "clean": false})));
        assert!(!is_clean(&invalid("x")));
        assert!(!is_clean(&Value::Null));
        assert_eq!(summary(&invalid("no plan")), "no valid plan: no plan");
        let m = json!({"valid": true, "recall": 0.5, "precision": null, "precisionBasis": "files",
                       "spillover": 2, "collisions": 0, "barriers": 1});
        assert_eq!(
            summary(&m),
            "recall 0.50, precision - over files, spillover 2, collisions 0, barriers 1"
        );
    }

    #[test]
    fn the_report_averages_the_valid_plans_of_a_planner_arm() {
        let cell = |m: Value| json!({"planner": m});
        let (a, b, c, d) = (
            cell(
                json!({"valid": true, "recall": 1.0, "precision": 0.5, "spilloverRate": 0.0,
                        "collisions": 0, "barriers": 0}),
            ),
            cell(
                json!({"valid": true, "recall": 0.5, "precision": null, "spilloverRate": 0.5,
                        "collisions": 2, "barriers": 1}),
            ),
            cell(invalid("no plan")),
            json!({"status": "landed"}),
        );
        let cells = [&a, &b, &c, &d];
        let refs: Vec<&&Value> = cells.iter().collect();
        let s = stats(&refs);
        assert_eq!(
            (s["plans"].clone(), s["valid"].clone()),
            (json!(3), json!(2))
        );
        assert_eq!(s["meanRecall"], 0.75);
        assert_eq!(s["meanPrecision"], 0.5);
        assert_eq!(s["meanCollisions"], 1.0);
        assert!(
            stats_line(&s).contains("2 of 3 plans valid"),
            "{}",
            stats_line(&s)
        );
        // No valid plan: no means.
        let none = [&c];
        let refs: Vec<&&Value> = none.iter().collect();
        assert_eq!(stats(&refs)["meanRecall"], Value::Null);
    }

    /// The thrust binary this test run built, if it did.
    fn thrust_bin() -> Option<std::path::PathBuf> {
        let name = format!("thrust{}", std::env::consts::EXE_SUFFIX);
        std::env::current_exe().ok()?.ancestors().find_map(|d| {
            let p = d.join(&name);
            p.is_file().then_some(p)
        })
    }

    /// The whole replay without a model: a history task's own plan through the brief, repair,
    /// lint and score against a real two-commit landing, then the dry run over it.
    #[test]
    fn the_reference_plan_replays_without_a_model() {
        let Some(exe) = thrust_bin() else {
            eprintln!("skipped: no thrust binary built beside the tests");
            return;
        };
        let tmp = std::env::temp_dir().join(format!("xtask-planner-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let root = tmp.join("root");
        let put = |rel: &str, text: &str| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        std::fs::create_dir_all(&root).unwrap();
        put("src/lib.rs", "pub mod api;\n");
        put("src/api/mod.rs", "pub mod user;\n");
        put("src/api/user.rs", "pub fn user() {}\n");
        init_repo(&root).unwrap();
        let base = git(&root, &["rev-parse", "HEAD"]).unwrap();
        put("src/api/user.rs", "pub fn user() -> u8 { 1 }\n");
        put("src/api/mod.rs", "pub mod user;\npub mod team;\n");
        put("src/api/team.rs", "pub fn team() {}\n");
        put("docs/api.md", "# api\n");
        git(&root, &["add", "-A"]).unwrap();
        git(&root, &["commit", "-qm", "landing", "--no-verify"]).unwrap();
        let merge = git(&root, &["rev-parse", "HEAD"]).unwrap();

        let dir = tmp.join("task");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("request.md"),
            "# Add teams\n\nAdd an api team module.\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("plan.json"),
            json!({"request": "teams", "tasks": [{
                "key": "teams", "title": "Teams", "acceptance": "teams exist",
                "writeScope": ["src/api/**"], "dependsOnKeys": [], "workflowId": "default"
            }]})
            .to_string(),
        )
        .unwrap();
        let h = History {
            base,
            merge,
            hidden: vec!["src/api/team.rs".into()],
            tests: vec![sv(&["true"])],
        };
        let task = Task {
            id: "history/teams".into(),
            dir: dir.clone(),
            hash: String::new(),
            max_wall: Duration::from_secs(60),
            max_cost: 1.0,
            expected_route: None,
            tolerance: 0.1,
            source: Source::History(h.clone()),
        };
        let cell = tmp.join("cell");
        let r = replay(&root, &exe, &task, &h, PlanSource::Reference, &cell).unwrap();
        let m = &r.metrics;
        assert_eq!(m["valid"], true, "{m}");
        // The landing changed four files; the scope `src/api/**` covers three, not docs/api.md.
        assert_eq!(
            (m["changed"].clone(), m["spillover"].clone()),
            (json!(4), json!(1))
        );
        assert_eq!(m["recall"], 0.75, "{m}");
        assert_eq!(
            (m["collisions"].clone(), m["barriers"].clone()),
            (json!(0), json!(0))
        );
        assert_eq!(m["clean"], false);
        assert!(!is_clean(m));
        assert!(cell.join("plan.json").is_file() && cell.join("diff.txt").is_file());
        assert!(cell.join("brief.md").is_file() && !cell.join("hist").exists());
        let brief = std::fs::read_to_string(cell.join("brief.md")).unwrap();
        assert!(brief.contains("Add an api team module"), "{brief}");
        assert_eq!(r.run.cost, 0.0);

        // A plan that is not a plan is a measurement, not a harness error.
        std::fs::write(dir.join("plan.json"), "not json").unwrap();
        let bad = replay(
            &root,
            &exe,
            &task,
            &h,
            PlanSource::Reference,
            &tmp.join("bad"),
        )
        .unwrap();
        assert_eq!(bad.metrics["valid"], false, "{}", bad.metrics);

        // The dry run reports the reference plan, and flags it when it is no plan. The commits
        // come from `--repo`, not from the root the harness runs in.
        let o = parse_opts(
            &tmp,
            &sv(&[
                "--dry-run",
                "--out",
                &tmp.join("out").to_string_lossy(),
                "--repo",
                &root.to_string_lossy(),
            ]),
        )
        .unwrap();
        let o = Opts {
            thrust: Some(exe),
            ..o
        };
        let problems = dry_run(&tmp, &o, &[&task]).unwrap();
        assert_eq!(problems.len(), 1, "{problems:?}");
        std::fs::write(
            dir.join("plan.json"),
            json!({"tasks": [{"key": "t", "title": "T", "acceptance": "a",
                "writeScope": ["src/**"], "dependsOnKeys": [], "workflowId": "default"}]})
            .to_string(),
        )
        .unwrap();
        assert!(dry_run(&tmp, &o, &[&task]).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
