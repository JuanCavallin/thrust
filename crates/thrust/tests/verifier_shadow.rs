//! The fresh read-only verifier in shadow mode, on the fake `claude`: the merge runner starts one
//! session per gated item beside the gate, the verdict (or why there is none) is recorded in
//! `judge_shadow` and shown by `board report`, and nothing about the task or the merge changes.
//! With the verifier off (the default) nothing runs. Never a real model.

mod common;
#[path = "common/fake_claude.rs"]
mod fake_claude;
mod gitrepo;

use std::cell::Cell;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use common::*;
use gitrepo::*;
use serde_json::Value;
use thrust_board::proc::RunResult;
use thrust_board::service::judge::Judge;
use thrust_board::service::merge::lock::{Acquire, MergeLock};
use thrust_board::service::merge::runner::{AfterGate, DrainOptions, VerifyFn, drain_with};
use thrust_board::service::merge::{self, ItemState, MergeItem};
use thrust_board::service::verifier::Verifier;
use thrust_board::service::{BoardMode, Service};

fn green() -> VerifyFn<'static> {
    Box::new(|_, _| RunResult {
        exit: 0,
        output_tail: "ok".into(),
        timed_out: false,
    })
}

/// The fake answering with `script`; `<name>.calls` gets one line per run, `<name>.argv` and
/// `<name>.stdin` the last run's argv and prompt.
fn verifier(dir: &Path, name: &str, script: &str, timeout: Duration) -> Verifier {
    let script_path = dir.join(format!("{name}.script"));
    std::fs::write(
        &script_path,
        format!(
            "count {}\nargs {}\nstdin {}\n{script}\n",
            dir.join(format!("{name}.calls")).display(),
            dir.join(format!("{name}.argv")).display(),
            dir.join(format!("{name}.stdin")).display(),
        ),
    )
    .unwrap();
    Verifier {
        cli: Judge {
            program: fake_claude::fake_claude().to_path_buf(),
            pre_args: Vec::new(),
            env: vec![(
                OsString::from("FAKE_CLAUDE_SCRIPT"),
                script_path.into_os_string(),
            )],
            timeout,
        },
        model: "sonnet".into(),
    }
}

fn calls(dir: &Path, name: &str) -> usize {
    std::fs::read_to_string(dir.join(format!("{name}.calls")))
        .map(|s| s.lines().count())
        .unwrap_or(0)
}

fn drain<'a>(
    svc: &Service<'_>,
    f: &Fixture,
    verifier: Option<Verifier>,
    after_gate: Option<AfterGate<'a>>,
) {
    let l = match MergeLock::acquire(&f.path()).unwrap() {
        Acquire::Got(l) => l,
        Acquire::Held(h) => panic!("lock held: {h:?}"),
    };
    let o = DrainOptions {
        verify: green(),
        verifier,
        after_gate,
        ..DrainOptions::new(true)
    };
    drain_with(svc, &l, o).unwrap();
}

fn wboard(svc: &Service<'_>, repo: &Repo, tasks: &[(&str, &str)]) -> String {
    board(
        svc,
        repo,
        BoardMode::Worktree,
        Some("main"),
        tasks,
        Some(&["check"]),
    )
}

/// Starts `key`, lets `work` change its worktree, then `task done` there.
fn done(
    svc: &Service<'_>,
    repo: &Repo,
    b: &str,
    key: &str,
    work: impl FnOnce(&Path),
) -> (String, PathBuf) {
    let t = task_by_key(svc, b, key);
    let session = format!("s-{key}");
    let (_, wt) = svc.start_task(&t.id, &session, None, &repo.root).unwrap();
    work(&wt.path);
    svc.mark_review(&t.id, &session, Some(&info(&wt.path)))
        .unwrap();
    (t.id, wt.path)
}

fn item(svc: &Service<'_>, task: &str) -> MergeItem {
    merge::queue::list(svc, None)
        .unwrap()
        .into_iter()
        .rev()
        .find(|i| i.task_id == task)
        .unwrap_or_else(|| panic!("no item for {task}"))
}

/// `(judged, actual, detail)` of every verifier row, in order.
fn rows(f: &Fixture) -> Vec<(String, String, Value)> {
    f.store
        .read(|c| {
            let mut st = c.prepare(
                "SELECT judged, actual, detail_json FROM judge_shadow
                 WHERE subject = 'verifier.task' ORDER BY id",
            )?;
            let r = st.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    serde_json::from_str(&r.get::<_, String>(2)?).unwrap(),
                ))
            })?;
            Ok(r.collect::<Result<Vec<_>, _>>()?)
        })
        .unwrap()
}

fn work_a(wt: &Path) {
    write(wt, "src/a/new.rs", "fn parse() -> Vec<u8> { Vec::new() }\n");
    commit_all(wt, "edit");
}

#[test]
fn a_verdict_is_recorded_beside_the_gate_and_changes_nothing() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, _) = done(&svc, &repo, &b, "a", work_a);
    let head = item(&svc, &a).head_sha;
    let v = verifier(
        f.dir.path(),
        "v",
        r#"result success {"verdict":"fail","reason":"nothing checks it","unmet":["c1"]}"#,
        Duration::from_secs(60),
    );
    drain(&svc, &f, Some(v), None);

    // The task landed exactly as it would without a verifier, whatever the verdict.
    assert_eq!(item(&svc, &a).state, ItemState::Landed);
    assert_eq!(svc.show(&b).unwrap().tasks[0].status.as_str(), "done");
    assert!(repo.root.join("src/a/new.rs").exists());

    let r = rows(&f);
    assert_eq!(r.len(), 1, "{r:?}");
    let (judged, actual, d) = &r[0];
    assert_eq!((judged.as_str(), actual.as_str()), ("fail", "pass"));
    assert_eq!(d["head"], head.as_str());
    assert_eq!(d["reason"], "nothing checks it");
    assert_eq!(d["unmet"], serde_json::json!(["c1"]));
    assert_eq!(d["model"], "sonnet");
    assert_eq!(d["cut"], false);
    // The fake's result line reports its cost, which the row keeps.
    assert!(
        (d["costUsd"].as_f64().unwrap() - 0.0125).abs() < 1e-9,
        "{d}"
    );
    assert!(d["diffBytes"].as_u64().unwrap() > 0, "{d}");

    // The session is read-only, fresh and stateless.
    let argv: Vec<String> =
        serde_json::from_str(&std::fs::read_to_string(f.dir.path().join("v.argv")).unwrap())
            .unwrap();
    let after = |flag: &str| {
        let i = argv
            .iter()
            .position(|a| a == flag)
            .unwrap_or_else(|| panic!("{flag}: {argv:?}"));
        argv[i + 1].clone()
    };
    assert_eq!(after("--tools"), "Read,Glob,Grep");
    assert_eq!(after("--allowedTools"), "Read,Glob,Grep");
    assert_eq!(after("--model"), "sonnet");
    assert_eq!(after("--setting-sources"), "project,local");
    for flag in [
        "-p",
        "--no-session-persistence",
        "--strict-mcp-config",
        "--json-schema",
    ] {
        assert!(argv.contains(&flag.to_owned()), "{flag}: {argv:?}");
    }
    for forbidden in [
        "--resume",
        "--continue",
        "-c",
        "--session-id",
        "--dangerously-skip-permissions",
    ] {
        assert!(
            !argv.contains(&forbidden.to_owned()),
            "{forbidden}: {argv:?}"
        );
    }

    // The prompt: the task and the diff, each inside the untrusted wrapper with `<` escaped.
    let prompt = std::fs::read_to_string(f.dir.path().join("v.stdin")).unwrap();
    assert!(prompt.contains("acceptance: do a"), "{prompt}");
    assert!(prompt.contains("+++ b/src/a/new.rs"), "{prompt}");
    assert!(prompt.contains("Vec&lt;u8>"), "{prompt}");
    assert!(!prompt.contains("Vec<u8>"), "{prompt}");
    assert_eq!(
        prompt.matches("</untrusted-board-content>").count(),
        2,
        "{prompt}"
    );
}

#[test]
fn the_gate_does_not_wait_for_the_verifier() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, _) = done(&svc, &repo, &b, "a", work_a);
    // The session takes three seconds and marks its end in `slow.finished`; the green gate must
    // come while it is still running.
    let dir = f.dir.path().to_path_buf();
    let v = verifier(
        &dir,
        "slow",
        &format!(
            "sleep 3000\ncount {}\nresult success {{\"verdict\":\"pass\",\"reason\":\"fine\",\"unmet\":[]}}",
            dir.join("slow.finished").display()
        ),
        Duration::from_secs(60),
    );
    let at_gate: Rc<Cell<Option<(usize, usize)>>> = Rc::default();
    let seen = at_gate.clone();
    let probe = dir.clone();
    let after_gate: AfterGate<'_> = Box::new(move |_, _| {
        let lines =
            |name: &str| std::fs::read_to_string(probe.join(name)).map_or(0, |s| s.lines().count());
        seen.set(Some((lines("slow.calls"), lines("slow.finished"))));
    });
    drain(&svc, &f, Some(v), Some(after_gate));
    assert_eq!(
        at_gate.get(),
        Some((1, 0)),
        "at the green gate the session had started and had not finished"
    );
    assert_eq!(item(&svc, &a).state, ItemState::Landed);
    // The runner stayed to record it.
    let r = rows(&f);
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(r[0].0, "pass");
}

#[test]
fn failures_timeouts_and_off_schema_answers_are_recorded_and_ignored() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(
        &svc,
        &repo,
        &[
            ("a", "src/a/**"),
            ("b", "src/b/**"),
            ("c", "src/c/**"),
            ("d", "src/d/**"),
        ],
    );
    let cases = [
        ("a", "exit 3", Duration::from_secs(60), "exit 3"),
        (
            "b",
            "result success looks fine to me",
            Duration::from_secs(60),
            "not JSON",
        ),
        (
            "c",
            r#"result success {"verdict":"maybe","reason":"r","unmet":[]}"#,
            Duration::from_secs(60),
            "verdict",
        ),
        ("d", "hang", Duration::from_millis(1500), "timeout"),
    ];
    for (key, script, timeout, why) in cases {
        let (id, _) = done(&svc, &repo, &b, key, |wt| {
            write(wt, &format!("src/{key}/new.txt"), "new\n");
            commit_all(wt, "edit");
        });
        let v = verifier(f.dir.path(), key, script, timeout);
        drain(&svc, &f, Some(v), None);
        assert_eq!(item(&svc, &id).state, ItemState::Landed, "{key}");
        let r = rows(&f);
        let last = r.last().unwrap();
        assert_eq!(last.0, "error", "{key}: {r:?}");
        assert!(
            last.2["error"].as_str().unwrap().contains(why),
            "{key}: {last:?}"
        );
    }
    assert_eq!(rows(&f).len(), 4);
}

#[test]
fn a_head_already_asked_about_is_not_asked_again() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    svc.set_merge_approval(&b, "manual").unwrap();
    let (a, _) = done(&svc, &repo, &b, "a", work_a);
    let v = verifier(
        f.dir.path(),
        "once",
        r#"result success {"verdict":"pass","reason":"fine","unmet":[]}"#,
        Duration::from_secs(60),
    );
    drain(&svc, &f, Some(v.clone()), None);
    assert_eq!(item(&svc, &a).state, ItemState::AwaitingApproval);
    // Approved and gated again: the same branch head, so no second session.
    merge::approve(&svc, &a).unwrap();
    drain(&svc, &f, Some(v), None);
    assert_eq!(item(&svc, &a).state, ItemState::Landed);
    assert_eq!(calls(f.dir.path(), "once"), 1);
    assert_eq!(rows(&f).len(), 1);
}

#[test]
fn with_the_verifier_off_nothing_runs_and_nothing_is_recorded() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, _) = done(&svc, &repo, &b, "a", work_a);
    // No verifier given, `THRUST_VERIFIER` unset and no `verifier` in `.thrust/settings.json`.
    assert!(std::env::var_os("THRUST_VERIFIER").is_none());
    drain(&svc, &f, None, None);
    assert_eq!(item(&svc, &a).state, ItemState::Landed);
    assert!(rows(&f).is_empty());
    let r = svc.report(&b).unwrap();
    assert!(r.verifier.is_none());
    assert!(r.tasks.iter().all(|t| t.verifier.is_none()));
    let json = serde_json::to_value(&r).unwrap();
    assert!(json.get("verifier").is_none(), "{json}");
    assert!(json["tasks"][0].get("verifier").is_none(), "{json}");
}

#[test]
fn the_report_shows_the_verdict_against_the_gate() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, _) = done(&svc, &repo, &b, "a", work_a);
    let v = verifier(
        f.dir.path(),
        "r",
        r#"result success {"verdict":"fail","reason":"nothing checks it","unmet":["c1"]}"#,
        Duration::from_secs(60),
    );
    drain(&svc, &f, Some(v), None);
    let r = svc.report(&b).unwrap();
    let view = r.verifier.as_ref().expect("a verifier section");
    assert_eq!((view.runs, view.pass, view.fail, view.errors), (1, 0, 1, 0));
    assert_eq!(r.tasks[0].verifier.as_deref(), Some("fail"));
    assert_eq!(view.list[0].task_id, a);
    assert_eq!(view.list[0].unmet, ["c1"]);
    // It landed on the first gate: the verifier flagged a task the gate let through.
    let s = &view.score;
    assert_eq!((s.decided, s.flagged_green, s.flagged_red), (1, 1, 0));
}
