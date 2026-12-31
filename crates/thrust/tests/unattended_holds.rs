//! Held merges and a red target on an unattended board: who clears them, what gets a fix task and
//! what waits for the planner, in temp repos with real git and a scripted Claude.

mod common;
#[path = "common/fake_claude.rs"]
mod fake_claude;
mod gitrepo;
#[path = "common/merges.rs"]
mod merges;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use common::{Fixture, setup, task_by_key};
use gitrepo::*;
use merges::*;
use thrust_board::service::Service;
use thrust_board::service::judge::Judge;
use thrust_board::service::merge::{self, ItemState, MergeItem};
use thrust_board::service::unattended::calls::Spent;
use thrust_board::service::unattended::review::{HoldVerdict, review_hold};
use thrust_board::service::unattended::upkeep::Need;
use thrust_core::state::TaskStatus;

const PART: usize = 60 * 1024;

fn answer(verdict: &str, reason: &str) -> String {
    format!(
        r#"raw {{"type":"result","is_error":false,"total_cost_usd":0.02,"structured_output":{{"verdict":"{verdict}","reason":"{reason}"}}}}"#
    )
}

/// A scripted Claude that keeps every prompt it was given.
struct Reviewer {
    judge: Judge,
    prompts: PathBuf,
}

fn reviewer(f: &Fixture, name: &str, steps: &[String]) -> Reviewer {
    let prompts = f.dir.path().join(format!("{name}-prompts"));
    std::fs::create_dir(&prompts).unwrap();
    let script = f.dir.path().join(format!("{name}.script"));
    let text = format!("prompts {}\n{}\n", prompts.display(), steps.join("\n"));
    std::fs::write(&script, text).unwrap();
    Reviewer {
        judge: Judge {
            program: fake_claude::fake_claude().to_path_buf(),
            pre_args: Vec::new(),
            env: vec![(
                OsString::from("FAKE_CLAUDE_SCRIPT"),
                script.into_os_string(),
            )],
            timeout: Duration::from_secs(60),
        },
        prompts,
    }
}

impl Reviewer {
    fn asked(&self) -> Vec<String> {
        std::fs::read_dir(&self.prompts)
            .unwrap()
            .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
            .collect()
    }

    fn review(&self, svc: &Service<'_>, it: &MergeItem) -> HoldVerdict {
        review_hold(
            svc,
            &self.judge,
            it,
            &AtomicBool::new(false),
            &mut Spent::default(),
        )
        .unwrap()
    }
}

/// `files` files of 1,000 lines each.
fn large(wt: &Path, files: usize) {
    for i in 0..files {
        let text: String = (0..1000)
            .map(|n| format!("file-{i}-has-line-number-{n}\n"))
            .collect();
        write(wt, &format!("src/a/f{i}.txt"), &text);
    }
    commit_all(wt, "large");
}

#[test]
fn a_large_change_lands_once_every_part_of_it_was_read() {
    let (repo, f) = (Repo::new(), setup());
    let svc = f.svc();
    let b = vboard(&svc, &repo, &[("a", "src/a")], true);
    let (a, _) = done(&svc, &repo, &b, "a", |wt| large(wt, 6));
    drain(&svc, &f);
    let it = item(&svc, &a);
    assert_eq!(it.hold_kind.as_deref(), Some("size"), "{:?}", it.reason);
    assert_eq!(need(&svc, &b, &a), Some(Need::Review));

    let r = reviewer(&f, "pass", &[answer("merge", "all of it belongs")]);
    assert_eq!(r.review(&svc, &it), HoldVerdict::Merge);
    let asked = r.asked();
    assert!(asked.len() > 1, "{} part", asked.len());
    for i in 0..6 {
        for n in [0, 999] {
            let line = format!("+file-{i}-has-line-number-{n}\n");
            assert_eq!(asked.iter().filter(|p| p.contains(&line)).count(), 1);
        }
    }
    for p in &asked {
        let part = p.rsplit("<untrusted-board-content>\n").next().unwrap();
        assert!(part.len() <= PART + 100, "a part of {} bytes", part.len());
        assert!(p.contains("src/a/f5.txt"), "every part lists every file");
    }

    drain(&svc, &f);
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Landed, "{:?}", it.reason);
}

#[test]
fn one_part_that_must_change_makes_a_fix_and_the_second_time_the_planner_decides() {
    let (repo, f) = (Repo::new(), setup());
    let svc = f.svc();
    let b = vboard(&svc, &repo, &[("a", "src/a")], true);
    let (a, wt) = done(&svc, &repo, &b, "a", |wt| large(wt, 6));
    drain(&svc, &f);
    let branch = item(&svc, &a).branch;
    let r = reviewer(
        &f,
        "fix",
        &[
            answer("merge", "fine"),
            // Only the part with this file asks for a change.
            format!(
                "has +file-5-has-line-number-0 {}",
                answer("fix", "f5.txt is generated")
            ),
        ],
    );
    let v = r.review(&svc, &item(&svc, &a));
    let HoldVerdict::Fix(why) = v else {
        panic!("{v:?}")
    };
    assert!(why.contains("f5.txt is generated"), "{why}");
    let fix = task_by_key(&svc, &b, "a-fix-1");
    assert_eq!(fix.status, TaskStatus::Ready);
    assert_eq!(fix.review_branch.as_deref(), Some(branch.as_str()));
    assert!(fix.note.as_deref().unwrap().contains("f5.txt is generated"));
    assert_eq!(svc.show(&b).unwrap().tasks.len(), 2);

    // The fix changes something else and is held for its size too.
    svc.start_task(&fix.id, "s2", None, &repo.root).unwrap();
    write(&wt, "src/a/f0.txt", "small now\n");
    commit_all(&wt, "smaller");
    svc.mark_review(&fix.id, "s2", Some(&info(&wt))).unwrap();
    drain(&svc, &f);
    let it = item(&svc, &fix.id);
    assert_eq!(it.hold_kind.as_deref(), Some("size"), "{:?}", it.reason);
    assert!(it.fix_of.is_some());
    let v = r.review(&svc, &it);
    assert!(matches!(v, HoldVerdict::Planner(_)), "{v:?}");
    assert_eq!(item(&svc, &fix.id).state, ItemState::Held);
    assert_eq!(need(&svc, &b, &fix.id), Some(Need::Planner));
    assert_eq!(svc.show(&b).unwrap().tasks.len(), 2, "no second fix");
}

#[test]
fn a_session_that_fails_decides_nothing() {
    let (repo, f) = (Repo::new(), setup());
    let svc = f.svc();
    let b = vboard(&svc, &repo, &[("a", "src/a")], true);
    let (a, _) = done(&svc, &repo, &b, "a", |wt| large(wt, 6));
    drain(&svc, &f);
    let it = item(&svc, &a);
    for (name, step) in [
        ("exit", "exit 1".to_owned()),
        ("shape", answer("maybe", "who knows")),
    ] {
        let r = reviewer(&f, name, &[step]);
        let mut spent = Spent::default();
        review_hold(&svc, &r.judge, &it, &AtomicBool::new(false), &mut spent).unwrap_err();
        assert_eq!(need(&svc, &b, &a), Some(Need::Review), "{name}");
    }
}

fn lockfile(source: &str) -> String {
    format!(
        "version = 4\n\n[[package]]\nname = \"x\"\nversion = \"1.0.0\"\nsource = \"{source}\"\n"
    )
}

#[test]
fn a_dependency_source_is_judged_without_a_model() {
    for (source, lands) in [
        (
            "registry+https://github.com/rust-lang/crates.io-index",
            true,
        ),
        ("git+https://example.com/x#0123456", false),
    ] {
        let (repo, f) = (Repo::new(), setup());
        let svc = f.svc();
        let b = vboard(&svc, &repo, &[("a", "**")], true);
        let (a, _) = done(&svc, &repo, &b, "a", |wt| {
            write(wt, "Cargo.lock", &lockfile(source));
            commit_all(wt, "lock");
        });
        drain(&svc, &f);
        let it = item(&svc, &a);
        assert_eq!(it.hold_kind.as_deref(), Some("lock_source"), "{source}");
        let r = reviewer(&f, "unused", &[answer("merge", "sure")]);
        let v = r.review(&svc, &it);
        assert!(r.asked().is_empty(), "no model is asked");
        if lands {
            assert_eq!(v, HoldVerdict::Merge);
            drain(&svc, &f);
            assert_eq!(item(&svc, &a).state, ItemState::Landed);
        } else {
            assert!(
                matches!(&v, HoldVerdict::Fix(w) if w.contains(source)),
                "{v:?}"
            );
            task_by_key(&svc, &b, "a-fix-1");
        }
    }
}

#[test]
fn a_merge_whose_steps_fail_is_tried_twice_more_and_then_the_planner_decides() {
    let (repo, f) = (Repo::new(), setup());
    let svc = f.svc();
    let b = vboard(&svc, &repo, &[("a", "src/a")], true);
    let (a, _) = done(&svc, &repo, &b, "a", |wt| {
        write(wt, "src/a/x.txt", "x\n");
        commit_all(wt, "a");
    });
    let hold = || {
        let id = item(&svc, &a).id;
        let why = Some("the rebase failed");
        merge::queue::set_state(&svc, &id, ItemState::Held, why).unwrap();
    };
    for _ in 0..2 {
        hold();
        assert_eq!(need(&svc, &b, &a), Some(Need::Retry));
        assert_eq!(svc.upkeep(&b).unwrap().len(), 1);
        let it = item(&svc, &a);
        assert_eq!(it.state, ItemState::Queued);
        assert_eq!(
            it.reason.as_deref(),
            Some("automatic retry after: the rebase failed")
        );
    }
    hold();
    assert_eq!(need(&svc, &b, &a), Some(Need::Planner));
    assert!(svc.upkeep(&b).unwrap().is_empty());
    assert_eq!(item(&svc, &a).state, ItemState::Held);
}

#[test]
fn a_red_target_gets_one_repair_that_lands_while_the_rest_waits() {
    let (repo, f) = (Repo::new(), setup());
    let svc = f.svc();
    let (b, a) = red_target(&svc, &f, &repo, true);
    let repair = task_by_key(&svc, &b, "repair-main");
    assert_eq!(repair.status, TaskStatus::Ready);
    assert!(repair.note.as_deref().unwrap().contains("RED is here"));
    assert_eq!(need(&svc, &b, &a), Some(Need::Wait));

    // Another finished task waits behind the red target and makes no second repair.
    let (c, _) = done(&svc, &repo, &b, "c", |wt| {
        write(wt, "src/c/x.txt", "x\n");
        commit_all(wt, "c");
    });
    assert!(!drain(&svc, &f).paused.is_empty());
    assert_eq!(item(&svc, &c).state, ItemState::Queued);
    assert!(svc.upkeep(&b).unwrap().is_empty());
    assert_eq!(svc.show(&b).unwrap().tasks.len(), 3);

    done(&svc, &repo, &b, "repair-main", |wt| {
        std::fs::remove_file(wt.join("RED")).unwrap();
        commit_all(wt, "repair");
    });
    drain(&svc, &f);
    let it = item(&svc, &repair.id);
    assert_eq!(it.state, ItemState::Landed, "{:?}", it.reason);
    assert_eq!(svc.upkeep(&b).unwrap().len(), 1, "a goes on");
    drain(&svc, &f);
    for t in [&a, &c] {
        let it = item(&svc, t);
        assert_eq!(it.state, ItemState::Landed, "{:?}", it.reason);
    }
}

#[test]
fn a_repair_that_leaves_the_target_red_is_fixed_like_any_other_task() {
    let (repo, f) = (Repo::new(), setup());
    let svc = f.svc();
    let (b, _) = red_target(&svc, &f, &repo, true);
    let (id, _) = done(&svc, &repo, &b, "repair-main", |wt| {
        write(wt, "other.txt", "not the cause\n");
        commit_all(wt, "wrong repair");
    });
    drain(&svc, &f);
    assert_eq!(item(&svc, &id).state, ItemState::Red);
    let fix = task_by_key(&svc, &b, "repair-main-fix-1");
    assert_eq!(fix.status, TaskStatus::Ready);
    assert!(fix.note.as_deref().unwrap().contains("RED is here"));
    let keys: Vec<String> = svc
        .show(&b)
        .unwrap()
        .tasks
        .into_iter()
        .map(|t| t.key)
        .collect();
    assert!(!keys.contains(&"repair-main-2".to_owned()), "{keys:?}");
}

#[test]
fn an_ordinary_board_waits_for_a_person() {
    let (repo, f) = (Repo::new(), setup());
    let svc = f.svc();
    let (b, a) = red_target(&svc, &f, &repo, false);
    assert_eq!(svc.show(&b).unwrap().tasks.len(), 2, "no repair task");
    assert!(svc.upkeep(&b).unwrap().is_empty());
    assert_eq!(item(&svc, &a).state, ItemState::Held);
}
