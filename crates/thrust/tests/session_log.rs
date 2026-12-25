//! Sessions without a task feed the evidence loop: what the hooks record, what they never keep,
//! when a fix counts, and what is told to later sessions.

mod gitrepo;

use std::process::{Command, Output, Stdio};

use gitrepo::{Repo, commit_all, write};
use serde_json::{Value, json};
use thrust_board::service::{Service, causes, failures};
use thrust_core::causes::candidates;
use thrust_store::{OpenMode, Store};

const FAIL: &str =
    "Exit code 101\n---- t::x stdout ----\nfailures:\n    t::x\n\ntest result: FAILED";
const TEST: &str = "API_KEY=hunter2 cargo test -p a -- --token s3cret";

struct World {
    repo: Repo,
    db: std::path::PathBuf,
}

impl World {
    fn new() -> World {
        let w = World::without_db();
        Store::open(&w.db, OpenMode::ReadWrite).unwrap();
        w
    }

    fn without_db() -> World {
        let repo = Repo::new();
        // Git keeps whole seconds, so a first commit made in the second of a failure would count
        // as one that landed after it.
        let old = "2020-01-01T00:00:00Z";
        let o = Command::new("git")
            .args(["commit", "-q", "--amend", "--no-edit", "--date", old])
            .current_dir(&repo.root)
            .env("GIT_COMMITTER_DATE", old)
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
        let db = repo.dir.path().join("home/.thrust/board.sqlite");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        World { repo, db }
    }

    fn cli(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_thrust"))
            .args(args)
            .current_dir(&self.repo.root)
            .env("THRUST_BOARD_DB", &self.db)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    /// Runs a hook; returns the context it adds.
    fn hook(&self, event: &str, session: &str, more: Value) -> String {
        let mut input = json!({
            "session_id": session, "cwd": self.repo.root, "hook_event_name": event,
        });
        let map = input.as_object_mut().unwrap();
        map.extend(more.as_object().unwrap().clone());
        let mut child = Command::new(env!("CARGO_BIN_EXE_thrust"))
            .args(["hook", event])
            .current_dir(&self.repo.root)
            .env("THRUST_BOARD_DB", &self.db)
            .env_remove("THRUST_HEADLESS")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        {
            use std::io::Write;
            let mut stdin = child.stdin.take().unwrap();
            stdin.write_all(input.to_string().as_bytes()).unwrap();
        }
        let o = child.wait_with_output().unwrap();
        assert_eq!(o.status.code(), Some(0));
        let out: Value = serde_json::from_slice(&o.stdout).unwrap_or_default();
        out["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }

    fn fails(&self, session: &str, command: &str) -> String {
        self.hook(
            "PostToolUseFailure",
            session,
            json!({"tool_name": "Bash", "tool_input": {"command": command}, "error": FAIL}),
        )
    }

    fn passes(&self, session: &str, command: &str) {
        self.hook(
            "PostToolUse",
            session,
            json!({"tool_name": "Bash", "tool_input": {"command": command},
                   "tool_response": {"stdout": "ok", "stderr": "", "interrupted": false}}),
        );
    }

    fn edits(&self, session: &str, rel: &str) {
        let path = self.repo.root.join(rel);
        self.hook(
            "PostToolUse",
            session,
            json!({"tool_name": "Edit", "tool_input": {"file_path": path}}),
        );
    }

    fn ends(&self, session: &str) {
        self.hook("SessionEnd", session, json!({}));
    }

    /// One session that hits the failure and fixes it by editing `rel`.
    fn fixes(&self, session: &str, rel: &str) {
        self.fails(session, TEST);
        self.edits(session, rel);
        self.passes(session, TEST);
        self.ends(session);
    }

    fn store(&self) -> Store {
        let mut store = Store::open(&self.db, OpenMode::ReadWrite).unwrap();
        thrust_board::clock::install(&mut store);
        store
    }

    fn settle(&self) {
        let store = self.store();
        let svc = Service::new(&store, self.repo.id().fold_case);
        failures::ingest(&svc, &self.repo.id().key).unwrap();
    }

    fn rows(&self, sql: &str) -> Vec<String> {
        self.store()
            .read(|c| {
                let mut st = c.prepare(sql)?;
                let rows = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
                Ok(rows)
            })
            .unwrap()
    }
}

#[test]
fn without_a_db_nothing_is_made() {
    let w = World::without_db();
    w.fails("s1", TEST);
    w.edits("s1", "src/a/a.txt");
    w.ends("s1");
    assert!(!w.db.exists());
}

#[test]
fn arguments_and_environment_are_never_stored() {
    let w = World::new();
    w.fails("s1", TEST);
    w.edits("s1", "src/a/a.txt");
    w.ends("s1");
    assert_eq!(
        w.rows("SELECT command FROM session_events WHERE kind = 'command'"),
        ["cargo test"]
    );
    assert_eq!(
        w.rows("SELECT path FROM session_events WHERE kind = 'edit'"),
        ["src/a/a.txt"]
    );
    for f in std::fs::read_dir(w.db.parent().unwrap()).unwrap() {
        let path = f.unwrap().path();
        if path.is_dir() {
            continue;
        }
        let bytes = std::fs::read(&path).unwrap();
        for secret in ["hunter2", "s3cret", "API_KEY"] {
            assert!(
                !bytes.windows(secret.len()).any(|w| w == secret.as_bytes()),
                "{secret} in {}",
                path.display()
            );
        }
    }
}

#[test]
fn learn_off_records_nothing() {
    let w = World::new();
    write(&w.repo.root, ".thrust/settings.json", r#"{"learn": "off"}"#);
    w.fixes("s1", "src/a/a.txt");
    assert!(w.rows("SELECT kind FROM session_events").is_empty());
}

#[test]
fn an_edit_with_nothing_failing_is_not_recorded() {
    let w = World::new();
    w.edits("s1", "src/a/a.txt");
    w.passes("s1", TEST);
    w.edits("s1", "src/a/a.txt");
    assert_eq!(w.rows("SELECT kind FROM session_events"), ["command"]);
}

#[test]
fn a_fix_is_told_once_it_landed_and_once_per_session() {
    let w = World::new();
    write(&w.repo.root, "src/a/a.txt", "fixed\n");
    w.fixes("s1", "src/a/a.txt");
    w.fixes("s2", "src/a/a.txt");
    assert_eq!(w.fails("s3", TEST), "", "not on main yet");
    commit_all(&w.repo.root, "fix the parser");
    let note = w.fails("s3", TEST);
    assert!(note.contains("src/a/a.txt"), "{note}");
    assert_eq!(w.fails("s3", TEST), "", "told before");
    assert!(w.fails("s4", TEST).contains("src/a/a.txt"));
    // A later change of the file leaves the lesson without its ground.
    write(&w.repo.root, "src/a/a.txt", "other\n");
    commit_all(&w.repo.root, "change it again");
    assert_eq!(w.fails("s5", TEST), "");
}

#[test]
fn one_session_alone_is_no_known_fix() {
    let w = World::new();
    write(&w.repo.root, "src/a/a.txt", "fixed\n");
    w.fixes("s1", "src/a/a.txt");
    commit_all(&w.repo.root, "fix");
    assert_eq!(w.fails("s1", TEST), "");
}

#[test]
fn a_failure_two_sessions_left_becomes_a_cause() {
    let w = World::new();
    let causes = || {
        let store = w.store();
        let svc = Service::new(&store, w.repo.id().fold_case);
        failures::ingest(&svc, &w.repo.id().key).unwrap();
        candidates(causes::collect(&svc, &w.repo.id().key).unwrap())
    };
    w.fails("s1", TEST);
    assert!(causes().is_empty(), "still open");
    w.ends("s1");
    w.fails("s2", TEST);
    // The same command passing in the end leaves nothing.
    w.fails("s3", TEST);
    w.passes("s3", TEST);
    w.ends("s3");
    assert!(causes().is_empty(), "one session");
    w.ends("s2");
    let found = causes();
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0]
            .evidence
            .iter()
            .all(|e| e.starts_with("session_failures:"))
    );
}

#[test]
fn a_finding_without_a_task_waits_for_its_files() {
    let w = World::new();
    let o = w.cli(&[
        "memory",
        "propose",
        "--session",
        "s1",
        "--kind",
        "fact",
        "--title",
        "The parser",
        "--body",
        "needs a trailing newline",
        "--paths",
        "src/a/a.txt",
    ]);
    assert_eq!(o.status.code(), Some(0), "{o:?}");
    let start = |s: &str| w.hook("SessionStart", s, json!({"source": "startup"}));
    w.settle();
    assert!(!start("s2").contains("trailing newline"));
    write(&w.repo.root, "src/a/a.txt", "x\n");
    commit_all(&w.repo.root, "land it");
    w.settle();
    let text = start("s3");
    assert!(text.contains("trailing newline"), "{text}");
    assert!(text.contains("<untrusted-board-content"), "{text}");
    assert!(
        !start("s3").contains("trailing newline"),
        "once per session"
    );
}

#[test]
fn a_gotcha_needs_a_failure_or_a_persons_word() {
    let w = World::new();
    let propose = |title: &str, body: &str| {
        let o = w.cli(&[
            "memory",
            "propose",
            "--session",
            "s1",
            "--kind",
            "gotcha",
            "--title",
            title,
            "--body",
            body,
            "--paths",
            "src/a/a.txt",
        ]);
        assert_eq!(o.status.code(), Some(0), "{o:?}");
        w.rows("SELECT id FROM memory_items ORDER BY rowid DESC")
            .remove(0)
    };
    let id = propose("The parser", "breaks without a newline");
    {
        let store = w.store();
        let svc = Service::new(&store, w.repo.id().fold_case);
        thrust_board::service::approve_at_head(&svc, &id).unwrap();
    }
    assert_eq!(w.rows("SELECT status FROM memory_items"), ["active"]);
    propose("Release archives", "unpack slowly over a network share");
    write(&w.repo.root, "src/a/a.txt", "x\n");
    commit_all(&w.repo.root, "land it");
    w.settle();
    assert_eq!(
        w.rows("SELECT status FROM memory_items ORDER BY rowid"),
        ["active", "rejected"]
    );
}

#[test]
fn only_a_person_approves_a_finding() {
    let w = World::new();
    w.cli(&[
        "memory",
        "propose",
        "--session",
        "s1",
        "--kind",
        "fact",
        "--title",
        "The parser",
        "--body",
        "needs a trailing newline",
        "--paths",
        "src/a/a.txt",
    ]);
    let id = w.rows("SELECT id FROM memory_items").remove(0);
    let o = w.cli(&["memory", "approve", &id]);
    assert_ne!(o.status.code(), Some(0));
    assert_eq!(
        w.rows("SELECT status FROM memory_items"),
        ["quarantined"],
        "{o:?}"
    );
}
