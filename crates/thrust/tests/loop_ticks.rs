//! `thrust loop` ticks against a study whose commands are a local script: one launch whatever
//! happens in between, and nothing without the person's grant.

mod common;
mod gitrepo;

use std::collections::BTreeMap;
use std::path::PathBuf;

use common::*;
use gitrepo::{Repo, commit_all, write};
use serde_json::json;
use thrust_board::service::calibrate::tuning;
use thrust_board::service::grant::{self, Grant};
use thrust_board::service::looprun::{self, Loop, Ticked};
use thrust_board::service::{BoardMode, log, studies};
use thrust_core::limits::Limits;
use thrust_core::study::{RunState, StudyFile};
use thrust_store::rusqlite::{ToSql, params_from_iter};

/// What the script does is in files next to it: `launch` holds the exit code of a launch,
/// `state` what `status` prints. `launches` gets a line for each submitted job.
const SCRIPT: &str = r#"case "$1" in
facts) echo '{"metrics":{"ready":1},"manifest":"m1","series":1,"heldout":"h1"}' ;;
launch) read -r code < fake/launch
  if [ "$code" = 0 ]; then echo "$THRUST_RUN_KEY $THRUST_STUDY_TRY" >> fake/launches; echo '{"job_id":"7"}'; fi
  exit "$code" ;;
status) read -r state < fake/state; [ "$state" = offline ] && exit 1; echo "{\"state\":\"$state\"}" ;;
collect) echo '{"metrics":{"gain":0.5},"artifacts":{},"gpu_hours":1.0,"evals":[]}' ;;
esac
"#;

struct World {
    f: Fixture,
    repo: Repo,
    key: String,
    home: tempfile::TempDir,
}

impl World {
    fn new() -> World {
        let repo = Repo::new();
        // git carries a shell on every platform, so the script needs nothing else.
        let cmd = |what: &str| {
            json!([
                "git",
                "-c",
                format!("alias.s=!sh fake/study.sh {what}"),
                "s"
            ])
        };
        let file = json!({"schema_version": 1, "studies": [{
            "name": "fake", "metric": "gain",
            "hypotheses": [{"id": "h", "text": "it gains", "direction": "at_least", "threshold": 0.1}],
            "budget": {"gpus": 1, "hours": 2},
            "commands": {"facts": cmd("facts"), "launch": cmd("launch"),
                         "status": cmd("status"), "collect": cmd("collect")},
            "scripts": ["fake/study.sh"],
            "launch_when": [{"metric": "ready", "op": "==", "value": 1}]
        }]});
        write(&repo.root, ".thrust/studies.json", &file.to_string());
        write(&repo.root, "fake/study.sh", SCRIPT);
        write(&repo.root, "fake/launch", "0\n");
        write(&repo.root, "fake/state", "running\n");
        commit_all(&repo.root, "a study");
        let w = World {
            f: setup(),
            key: repo.id().key,
            repo,
            home: tempfile::tempdir().unwrap(),
        };
        w.allow(true);
        w.judged();
        w
    }

    /// Past the proposals-only start: the person judged ten and took them.
    fn judged(&self) {
        let svc = self.f.svc();
        let tasks = [("a", "src/a/**")];
        let b = gitrepo::board(&svc, &self.repo, BoardMode::Shared, None, &tasks, None);
        self.sql("UPDATE boards SET status = 'archived' WHERE id = ?1", &[&b]);
        for i in 0..10 {
            let id = format!("p{i}");
            self.sql(
                "INSERT INTO task_proposals (id, board_id, op, reason, proposed_by, status, created_at)
                 VALUES (?1, ?2, 'add', 'r', 'thrust-loop', 'accepted', 'now')",
                &[&id, &b],
            );
            self.sql(
                "INSERT INTO loop_filed (repo_root, cause_key, count, proposal_id, at)
                 VALUES (?1, ?2, 1, ?2, 'now')",
                &[&self.key, &id],
            );
        }
    }

    fn allow(&self, full: bool) {
        let file = grant::studies(&self.repo.root).unwrap().unwrap();
        let s = &file.studies[0];
        let hash = grant::study_hash(&self.repo.root, s).unwrap();
        let g = Grant {
            full,
            limits: Limits {
                tokens_per_day: Some(10_000_000),
                gpu_hours_per_week: Some(10.0),
                study_jobs: Some(1),
                boards_per_day: Some(1),
                max_failures: Some(3),
            },
            verify: vec!["git".into(), "--version".into()],
            studies: BTreeMap::from([(s.name.clone(), hash)]),
            ssh_host: None,
            at: String::new(),
        };
        grant::save(self.home.path(), &self.key, &g).unwrap();
    }

    fn set(&self, name: &str, value: &str) {
        write(
            &self.repo.root,
            &format!("fake/{name}"),
            &format!("{value}\n"),
        );
    }

    /// A tick of a loop process that just started.
    fn tick(&self) -> Ticked {
        let svc = self.f.svc();
        let l = Loop::new(
            &svc,
            self.f.path(),
            &self.key,
            self.repo.root.clone(),
            PathBuf::from("no-such-thrust"),
            self.home.path().to_owned(),
        );
        l.recover().unwrap();
        l.tick().unwrap()
    }

    fn launches(&self) -> Vec<String> {
        std::fs::read_to_string(self.repo.root.join("fake/launches"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn state(&self) -> Option<RunState> {
        let runs = studies::runs(&self.f.svc(), &self.key).unwrap();
        assert!(runs.len() < 2);
        runs.first().map(|r| r.state)
    }

    fn failures(&self) -> u32 {
        looprun::spend(&self.f.svc(), &self.key).unwrap().failures
    }

    fn sql(&self, sql: &str, args: &[&str]) {
        self.f
            .store
            .write(|tx| {
                tx.execute(sql, params_from_iter(args.iter().map(|a| a as &dyn ToSql)))?;
                Ok(())
            })
            .unwrap();
    }
}

#[test]
fn a_study_is_launched_once_checked_collected_and_its_prediction_settled() {
    let w = World::new();
    let t = w.tick();
    assert_eq!(t.mode, "full", "{t:?}");
    assert_eq!(w.launches().len(), 1, "{t:?}");
    assert!(w.launches()[0].ends_with(" 1"), "the first try");
    w.tick();
    assert_eq!(w.state(), Some(RunState::Running));
    assert_eq!(log::unsettled(&w.f.svc(), &w.key).unwrap().len(), 1);

    w.set("state", "done");
    for _ in 0..3 {
        w.tick();
    }
    assert_eq!(w.state(), Some(RunState::Collected));
    assert_eq!(log::unsettled(&w.f.svc(), &w.key).unwrap().len(), 0);
    let entries = log::list(&w.f.svc(), &w.key, None, 10).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        w.launches().len(),
        1,
        "a confirmed hypothesis is not run again"
    );
}

#[test]
fn a_crash_after_the_job_was_submitted_does_not_submit_it_again() {
    let w = World::new();
    w.tick();
    // As the process left it: the job runs, but no result was written.
    w.sql(
        "UPDATE study_runs SET state = 'launching', job_id = NULL",
        &[],
    );
    w.sql(
        "UPDATE loop_actions SET ok = NULL, result = NULL, done_at = NULL",
        &[],
    );
    w.tick();
    assert_eq!(w.state(), Some(RunState::Running));
    assert_eq!(w.launches().len(), 1);
}

#[test]
fn a_crash_before_the_job_was_submitted_is_tried_once_more() {
    let w = World::new();
    w.tick();
    w.sql(
        "UPDATE study_runs SET state = 'launching', job_id = NULL",
        &[],
    );
    w.set("state", "absent");
    w.tick();
    w.tick();
    assert_eq!(w.launches().len(), 2);
    // The second attempt is the last.
    for _ in 0..4 {
        w.tick();
    }
    assert_eq!(w.launches().len(), 2);
}

#[test]
fn a_status_nobody_understands_never_launches_again() {
    let w = World::new();
    w.tick();
    w.set("state", "bogus");
    for _ in 0..6 {
        w.tick();
    }
    assert_eq!(w.state(), Some(RunState::Unknown));
    assert_eq!(w.launches().len(), 1);
    let t = w.tick();
    assert!(t.waiting.iter().any(|l| l.contains("fake")), "{t:?}");
}

#[test]
fn no_capacity_and_no_login_wait_without_counting_as_failures() {
    let w = World::new();
    for (code, says) in [("75", "no capacity"), ("77", "login")] {
        w.set("launch", code);
        let t = w.tick();
        assert!(t.waiting.iter().any(|l| l.contains(says)), "{t:?}");
        assert_eq!(w.state(), None);
        assert_eq!(w.failures(), 0);
    }
    w.set("launch", "0");
    w.tick();
    assert_eq!(w.launches().len(), 1);
    assert_eq!(log::list(&w.f.svc(), &w.key, None, 10).unwrap().len(), 1);
}

#[test]
fn a_cluster_that_cannot_be_asked_says_nothing_about_the_run() {
    let w = World::new();
    w.tick();
    w.set("state", "offline");
    for _ in 0..6 {
        w.tick();
    }
    assert_eq!((w.failures(), w.launches().len()), (0, 1));
    w.set("state", "done");
    w.tick();
    w.tick();
    assert_eq!(w.state(), Some(RunState::Collected));
}

#[test]
fn a_stopped_loop_still_collects_what_ran_and_launches_nothing() {
    let w = World::new();
    w.tick();
    looprun::stop(&w.f.svc(), &w.key, "enough").unwrap();
    w.set("state", "done");
    for _ in 0..3 {
        w.tick();
    }
    assert_eq!(w.state(), Some(RunState::Collected));
    assert_eq!(w.launches().len(), 1);
}

#[test]
fn a_failed_job_counts_once_as_a_failure() {
    let w = World::new();
    w.tick();
    w.set("state", "failed");
    w.tick();
    assert_eq!((w.state(), w.failures()), (Some(RunState::Failed), 1));
}

#[test]
fn a_retry_keeps_the_hours_of_the_attempt_before_it() {
    let w = World::new();
    w.tick();
    w.set("state", "infra_failed");
    w.tick();
    assert_eq!((w.state(), w.failures()), (Some(RunState::Infra), 0));
    // No free GPU: the retry is taken back and nothing is charged twice.
    let spent = || {
        let s = looprun::spend(&w.f.svc(), &w.key).unwrap();
        s.gpu_hours + s.gpu_hours_reserved
    };
    w.set("launch", "75");
    w.tick();
    assert_eq!(spent(), 2.0);
    w.set("launch", "0");
    w.tick();
    assert_eq!((w.launches().len(), spent()), (2, 4.0));
    w.tick();
    assert_eq!((w.state(), w.failures()), (Some(RunState::Infra), 1));
}

#[test]
fn a_run_whose_study_is_gone_is_named_until_the_person_closes_it() {
    let w = World::new();
    w.tick();
    let empty = r#"{"schema_version": 1, "studies": []}"#;
    write(&w.repo.root, ".thrust/studies.json", empty);
    let t = w.tick();
    let named = |t: &Ticked| {
        t.waiting
            .iter()
            .filter(|x| x.contains("not followed"))
            .count()
    };
    assert_eq!(named(&t), 1, "{t:?}");
    let key = studies::runs(&w.f.svc(), &w.key).unwrap()[0].key.clone();
    studies::close(&w.f.svc(), &w.key, &key).unwrap();
    assert!(studies::close(&w.f.svc(), &w.key, &key).is_err());
    assert_eq!(w.state(), Some(RunState::Failed));
    assert_eq!(log::unsettled(&w.f.svc(), &w.key).unwrap().len(), 0);
    assert_eq!(named(&w.tick()), 0);
}

#[test]
fn an_edited_script_needs_approval_again() {
    let w = World::new();
    write(&w.repo.root, "fake/study.sh", &format!("{SCRIPT}# more\n"));
    let t = w.tick();
    assert!(w.launches().is_empty());
    assert!(
        t.waiting
            .iter()
            .any(|l| l.contains("approv") || l.contains("allow")),
        "{t:?}"
    );
}

#[test]
fn nothing_is_launched_without_a_full_grant_or_after_a_stop() {
    let w = World::new();
    w.allow(false);
    w.tick();
    assert!(w.launches().is_empty());
    w.allow(true);
    looprun::stop(&w.f.svc(), &w.key, "the person said so").unwrap();
    w.tick();
    assert!(w.launches().is_empty());
}

#[test]
fn the_studies_of_this_repository_parse() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let text = std::fs::read_to_string(root.join(".thrust/studies.json")).unwrap();
    let file = StudyFile::parse(&text).unwrap();
    for s in &file.studies {
        for f in &s.scripts {
            assert!(root.join(f).is_file(), "{f}");
        }
    }
}

const PARAM: &str = "route.min_gain";

/// Twelve fixtures of one eval run, the candidate ahead by about `gain` on each.
fn eval_run(w: &World, run: &str, value: &str, gain: f64) {
    let config = tuning::load(&w.repo.root).unwrap().fingerprint();
    w.sql(
        "INSERT INTO study_runs (repo_root, run_key, study, hypothesis, params_json, manifest,
           config, series, heldout, state, gpu_hours, log_id, launched_at, updated_at)
         VALUES (?1, ?2, 'other', 'h', '{}', 'm', ?3, 1, 'h', 'collected', 1.0, '', ?4, ?4)",
        &[&w.key, run, &config, &w.f.store.now()],
    );
    for i in 0..12 {
        for arm in ["baseline", "candidate"] {
            let up = if arm == "candidate" {
                gain + 0.01 * f64::from(i % 3)
            } else {
                0.0
            };
            w.sql(
                "INSERT INTO eval_runs (repo_root, run_key, param, candidate_json, screen, fixture,
                   arm, score, landed, tokens, at)
                 VALUES (?1, ?2, ?3, ?4, 0, ?5, ?6, CAST(?7 AS REAL), 1, 10, ?8)",
                &[
                    &w.key,
                    run,
                    PARAM,
                    value,
                    &format!("f{i}"),
                    arm,
                    &format!("{}", 0.5 + up),
                    &w.f.store.now(),
                ],
            );
        }
    }
}

#[test]
fn a_recorded_run_is_promoted_once_and_undone_to_the_value_before_it() {
    let w = World::new();
    let svc = w.f.svc();
    gitrepo::board(
        &svc,
        &w.repo,
        BoardMode::Shared,
        None,
        &[("a", "src/a/**")],
        None,
    );
    let root = &w.repo.root;
    let value = |v: &str| serde_json::from_str::<serde_json::Value>(v).unwrap();
    let now = || {
        tuning::load(root)
            .unwrap()
            .param(PARAM)
            .unwrap()
            .effective()
            .clone()
    };
    let default = now();
    let promote =
        || svc.tune_promote_recorded(root, &w.key, PARAM, "me", looprun::promotion_prediction());
    assert!(promote().is_err(), "nothing is recorded");

    eval_run(&w, "r1", "0.2", 0.2);
    assert_eq!(svc.tune_ready(root, &w.key).unwrap(), [PARAM]);
    promote().unwrap();
    assert_eq!(now(), value("0.2"));
    let entry = &log::list(&svc, &w.key, None, 1).unwrap()[0];
    assert!(
        entry.evidence.contains(&format!("{}r1", tuning::EVAL_REF)),
        "{entry:?}"
    );
    assert!(
        svc.tune_ready(root, &w.key).unwrap().is_empty(),
        "a run is used once"
    );
    assert!(promote().is_err());

    w.f.advance(1000);
    eval_run(&w, "r2", "0.25", 0.2);
    promote().unwrap();
    assert_eq!(now(), value("0.25"));
    w.f.advance(1000);
    svc.tune_undo(root, &w.key, PARAM).unwrap();
    assert_eq!(now(), value("0.2"), "the value before, not the default");
    svc.tune_undo(root, &w.key, PARAM).unwrap();
    assert_eq!(now(), default);
}

#[test]
fn a_run_under_other_values_or_without_a_gain_is_not_promoted() {
    let w = World::new();
    let svc = w.f.svc();
    gitrepo::board(
        &svc,
        &w.repo,
        BoardMode::Shared,
        None,
        &[("a", "src/a/**")],
        None,
    );
    eval_run(&w, "r1", "0.2", -0.01);
    assert!(svc.tune_ready(&w.repo.root, &w.key).unwrap().is_empty());
    eval_run(&w, "r2", "0.2", 0.2);
    w.sql(
        "UPDATE study_runs SET config = 'old' WHERE run_key = 'r2'",
        &[],
    );
    assert!(svc.tune_ready(&w.repo.root, &w.key).unwrap().is_empty());
}
