//! Who may start an unattended run, on which board, and that it stays local.

mod gitrepo;

use std::process::{Command, Output, Stdio};

use gitrepo::*;
use thrust_board::clock;
use thrust_board::service::settings::RepoSettings;
use thrust_board::service::unattended::MAX_REQUEST;
use thrust_board::service::{BoardMode, Service, publish};
use thrust_core::plan::PlanFile;
use thrust_git::Git;
use thrust_store::{OpenMode, Store};

struct Env {
    repo: Repo,
    store: Store,
    board: String,
}

impl Env {
    fn new() -> Env {
        let repo = Repo::new();
        let mut store =
            Store::open(&repo.dir.path().join("board.sqlite"), OpenMode::ReadWrite).unwrap();
        clock::install(&mut store);
        let board = board(
            &Service::new(&store, repo.id().fold_case),
            &repo,
            BoardMode::Worktree,
            Some("main"),
            &[("a", "src")],
            None,
        );
        std::fs::write(repo.dir.path().join("request.md"), "Build a clock.\n").unwrap();
        Env { repo, store, board }
    }

    fn svc(&self) -> Service<'_> {
        Service::new(&self.store, self.repo.id().fold_case)
    }

    fn settings(&self, text: &str) {
        write(&self.repo.root, ".thrust/settings.json", text);
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut c = Command::new(env!("CARGO_BIN_EXE_thrust"));
        c.args(["run", "--board", &self.board])
            .args(args)
            .current_dir(&self.repo.root)
            .env("THRUST_BOARD_DB", self.repo.dir.path().join("board.sqlite"))
            // Nothing here gets as far as a session; one that did must not find a real CLI.
            .env("THRUST_CLAUDE_BIN", "no-such-claude")
            .env("THRUST_CODEX_BIN", "no-such-codex")
            .env_remove("THRUST_SESSION")
            .env_remove("THRUST_HEADLESS")
            .envs(env.iter().copied())
            .stdin(Stdio::null());
        c.output().unwrap()
    }

    fn refused(&self, args: &[&str], env: &[(&str, &str)], exit: i32, why: &str) {
        let out = self.run(args, env);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(exit), "{args:?}: {err}");
        assert!(err.contains(why), "{args:?}: {err}");
        assert_eq!(self.svc().unattended(&self.board).unwrap(), None);
    }
}

fn request(e: &Env) -> String {
    e.repo.dir.path().join("request.md").display().to_string()
}

#[test]
fn only_a_person_can_start_one_and_never_a_settings_file() {
    let e = Env::new();
    let file = request(&e);
    let ok = ["--unattended", "--request", &file];
    for k in ["THRUST_HEADLESS", "THRUST_SESSION"] {
        e.refused(&ok, &[(k, "1")], 2, "only a user can set --unattended");
    }
    e.settings(r#"{"autonomy":"unattended"}"#);
    let err = RepoSettings::of_repo(&e.repo.root)
        .unwrap()
        .autonomy()
        .unwrap_err();
    assert!(
        err.contains("autonomy: unattended is an option of thrust run, not a setting"),
        "{err}"
    );
}

#[test]
fn the_flags_are_checked_together() {
    let e = Env::new();
    let file = request(&e);
    let with = |more: &[&'static str]| -> Vec<String> {
        ["--unattended", "--request", &file]
            .iter()
            .chain(more)
            .map(|s| (*s).to_owned())
            .collect()
    };
    let refused = |args: Vec<String>, why: &str| {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        e.refused(&args, &[], 2, why);
    };
    refused(vec!["--unattended".into()], "needs --request");
    refused(vec!["--request".into(), file.clone()], "need --unattended");
    refused(vec!["--minutes".into(), "5".into()], "need --unattended");
    refused(with(&["--minutes", "0"]), "--minutes needs a positive");
    refused(
        with(&["--minutes", "5", "--at-least", "6"]),
        "--at-least cannot be over --minutes",
    );
    refused(with(&["--on-usage-limit", "ask"]), "nobody to ask");
    e.refused(
        &["--unattended", "--request", "missing.md"],
        &[],
        1,
        "missing.md",
    );
}

#[test]
fn a_board_that_publishes_or_waits_for_a_person_cannot_have_one() {
    let e = Env::new();
    let file = request(&e);
    e.settings(r#"{"publish":{"remote":"origin"}}"#);
    e.refused(
        &["--unattended", "--request", &file],
        &[],
        1,
        "cannot publish",
    );
    std::fs::remove_dir_all(e.repo.root.join(".thrust")).unwrap();
    let svc = e.svc();
    for (text, why) in [("  \n", "empty"), (&*"x".repeat(MAX_REQUEST + 1), "KiB")] {
        let err = svc.start_unattended(&e.board, text).unwrap_err().message;
        assert!(err.contains(why), "{err}");
    }
    let shared = board(&svc, &e.repo, BoardMode::Shared, None, &[("s", "s")], None);
    let err = svc.start_unattended(&shared, "r").unwrap_err().message;
    assert!(err.contains("worktree board"), "{err}");
    e.store
        .write(|tx| {
            tx.execute("UPDATE boards SET merge_approval = 'manual'", [])?;
            Ok(())
        })
        .unwrap();
    let err = svc.start_unattended(&e.board, "r").unwrap_err().message;
    assert!(err.contains("merge approval"), "{err}");
    e.store
        .write(|tx| {
            tx.execute("UPDATE boards SET merge_approval = 'auto'", [])?;
            Ok(())
        })
        .unwrap();

    write(&e.repo.root, "left.txt", "not committed\n");
    let err = svc.start_unattended(&e.board, "r").unwrap_err().message;
    assert!(err.contains("uncommitted changes"), "{err}");
    std::fs::remove_file(e.repo.root.join("left.txt")).unwrap();

    e.store
        .write(|tx| {
            tx.execute(
                "INSERT INTO loop_boards
                   (board_id, repo_root, cause_key, log_id, verify, tokens_reserved, created_at)
                 VALUES (?1, 'r', 'k', 'l', 'v', 1, 'n')",
                [&e.board],
            )?;
            Ok(())
        })
        .unwrap();
    let err = svc.start_unattended(&e.board, "r").unwrap_err().message;
    assert!(err.contains("improvement loop"), "{err}");
}

#[test]
fn the_same_request_continues_and_another_or_none_is_refused() {
    let e = Env::new();
    let svc = e.svc();
    let first = svc.start_unattended(&e.board, "Build a clock.\n").unwrap();
    assert_eq!(
        svc.start_unattended(&e.board, "Build a clock.\n").unwrap(),
        first
    );
    let err = svc
        .start_unattended(&e.board, "Build a car.\n")
        .unwrap_err();
    assert!(err.message.contains("another request"), "{}", err.message);
    assert_eq!(svc.unattended(&e.board).unwrap(), Some(first));

    let out = e.run(&[], &[]);
    let text = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(text.contains("again with --unattended"), "{text}");
}

#[test]
fn a_child_board_cannot_be_unattended() {
    let e = Env::new();
    let svc = e.svc();
    let parent = svc.show(&e.board).unwrap().tasks[0].id.clone();
    let plan = PlanFile {
        request: None,
        verify: None,
        workspace: None,
        requirements: None,
        constraints: None,
        decisions: None,
        tasks: vec![task_planned("c", "src/c")],
    };
    let child = svc
        .create_child_board(&e.repo.id(), &plan, None, "c.json", &parent, "planner")
        .unwrap()
        .board
        .id;
    assert_eq!(svc.unattended(&child).unwrap(), None);
    let err = svc.start_unattended(&child, "r").unwrap_err().message;
    assert!(err.contains("child board"), "{err}");

    // An unattended board gets its parts as tasks instead.
    svc.start_unattended(&e.board, "Build a clock.").unwrap();
    let err = svc
        .create_child_board(&e.repo.id(), &plan, None, "c.json", &parent, "planner")
        .unwrap_err()
        .message;
    assert!(err.contains("has no child boards"), "{err}");
}

#[test]
fn nothing_is_pushed_even_when_the_setting_is_turned_on_during_the_run() {
    let e = Env::new();
    let svc = e.svc();
    let bare = e.repo.dir.path().join("bare.git");
    let bare_arg = bare.display().to_string().replace('\\', "/");
    git(e.repo.dir.path(), &["init", "-q", "--bare", &bare_arg]);
    let task = svc.show(&e.board).unwrap().tasks[0].clone();
    let here = Git::new(&e.repo.root);
    let sha = git(&e.repo.root, &["rev-parse", "HEAD"]);
    let refs = || git(&bare, &["for-each-ref", "--format=%(refname)"]);

    svc.start_unattended(&e.board, "Build a clock.").unwrap();
    e.settings(&format!(r#"{{"publish":{{"remote":"{bare_arg}"}}}}"#));
    publish::checkpoint(&svc, &task, &here, &sha, "s");
    assert_eq!(refs(), "");

    // The same call on an ordinary board does push, so the guard is what stopped it.
    let other = board(
        &svc,
        &e.repo,
        BoardMode::Worktree,
        Some("main"),
        &[("b", "docs")],
        None,
    );
    let task = svc.show(&other).unwrap().tasks[0].clone();
    publish::checkpoint(&svc, &task, &here, &sha, "s");
    assert!(refs().starts_with("refs/heads/thrust-wip/"), "{}", refs());
}
