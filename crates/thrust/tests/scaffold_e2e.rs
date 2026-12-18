//! The plan scaffold end to end (ADR 0002) on the fake `claude` (no model): a 3-task Rust fixture
//! with `interfaces.spec` entries (`fixtures/scaffold`) is planned onto a worktree board, its
//! scaffold lands before start, the producer and then its two consumers run (the consumers in
//! parallel), and every task lands with no wiring conflict: each worker wrote only its own file,
//! because the scaffold had already wired the modules. The outcome fingerprints say the scaffold
//! was on, and a replay of the board reports the critical path with and without its compile-only
//! edges.

#[path = "common/fake_claude.rs"]
mod fake_claude;
mod gitrepo;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use gitrepo::{Repo, commit_all, git, read, write};
use serde_json::Value;
use thrust_board::clock;
use thrust_board::proc::MemInfo;
use thrust_board::runner::admit::Workers;
use thrust_board::runner::spawn::SessionConfig;
use thrust_board::runner::{Machine, RunOptions, run};
use thrust_board::service::Service;
use thrust_store::{OpenMode, Store};

const GIB: u64 = 1 << 30;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/scaffold")
        .join(name)
}

fn fixture_text(name: &str) -> String {
    std::fs::read_to_string(fixture(name))
        .unwrap()
        .replace("\r\n", "\n")
}

fn db_of(repo: &Repo) -> PathBuf {
    repo.dir.path().join("board.sqlite")
}

/// The fixture's crate builds in a target dir of its own, never the test's (cargo holds that
/// one's lock while tests run).
fn cargo_target(repo: &Repo) -> PathBuf {
    repo.dir.path().join("target")
}

fn thrust(repo: &Repo, args: &[&str]) -> Value {
    let mut a = args.to_vec();
    a.push("--json");
    let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(&a)
        .current_dir(&repo.root)
        .env("THRUST_BOARD_DB", db_of(repo))
        .env("CARGO_TARGET_DIR", cargo_target(repo))
        .env_remove("THRUST_ASCII")
        .env_remove("THRUST_SESSION")
        .env_remove("THRUST_HEADLESS")
        .output()
        .unwrap();
    let (o, e) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(out.status.success(), "thrust {a:?}: {o}{e}");
    serde_json::from_str(&o).unwrap_or_else(|err| panic!("{err}: {o}{e}"))
}

fn slash(p: &Path) -> String {
    p.display().to_string().replace('\\', "/")
}

#[test]
fn a_scaffolded_board_lands_parallel_consumers_without_a_wiring_conflict() {
    let repo = Repo::new();
    write(&repo.root, "Cargo.toml", &fixture_text("Cargo.toml.in"));
    write(&repo.root, "src/lib.rs", &fixture_text("lib.rs.in"));
    write(&repo.root, ".gitignore", "/target\nCargo.lock\n");
    commit_all(&repo.root, "crate");
    let plan = fixture("plan.json");
    let plan = plan.to_string_lossy();

    // Plan, then scaffold onto the target before the board starts.
    let b = thrust(
        &repo,
        &[
            "board", "create", &plan, "--mode", "worktree", "--target", "main",
        ],
    );
    let board = b["board"]["id"].as_str().unwrap().to_owned();
    let s = thrust(
        &repo,
        &["plan", "scaffold", &plan, "--write", "--board", &board],
    );
    assert_eq!(s["status"], "landed", "{s}");
    let lib = read(&repo.root, "src/lib.rs");
    for m in ["core", "alpha", "beta"] {
        assert_eq!(lib.matches(&format!("pub mod {m};")).count(), 1, "{lib}");
        assert!(
            read(&repo.root, &format!("src/{m}.rs")).contains("thrust-scaffold:"),
            "{m}"
        );
    }
    let scaffold = repo.sha("main");
    thrust(&repo, &["board", "start", &board]);

    // Run: the fake worker replaces its own stub and calls the task done.
    let peak = repo.dir.path().join("peak");
    let script = fixture_text("worker.script").replace("{peak}", &slash(&peak));
    let script_path = repo.dir.path().join("worker.script");
    std::fs::write(&script_path, script).unwrap();
    let mut store = Store::open(&db_of(&repo), OpenMode::ReadWrite).unwrap();
    clock::install(&mut store);
    let session = SessionConfig {
        claude: fake_claude::fake_claude().into(),
        thrust: PathBuf::from(env!("CARGO_BIN_EXE_thrust")),
        db: db_of(&repo),
        turn_cap: None,
        timeout: Duration::from_secs(120),
        env: vec![("FAKE_CLAUDE_SCRIPT".into(), script_path.into())],
    };
    let mut o = RunOptions::new(board.clone(), session, repo.root.clone());
    o.connected = |_, _| false;
    o.workers = Workers::Fixed(2);
    // The host's free disk is nobody's business here.
    o.disk = thrust_board::proc::DiskGuard::off();
    let free = Arc::new(AtomicU64::new(48 * GIB));
    o.machine = Machine {
        memory: Arc::new(move || {
            Some(MemInfo {
                available: free.load(std::sync::atomic::Ordering::SeqCst),
                total: 64 * GIB,
            })
        }),
        cpus: 8,
    };
    o.unblock_every = Duration::from_millis(200);
    let mut lines = Vec::new();
    run(&store, repo.id().fold_case, o, &mut |l: &str| {
        lines.push(l.to_owned())
    })
    .unwrap();
    let log = lines.join("\n");

    // Every task landed on the first try: no fix task, no conflict.
    let shown = thrust(&repo, &["board", "show", &board]);
    let tasks = shown["tasks"].as_array().unwrap();
    let status: Vec<(String, String)> = tasks
        .iter()
        .map(|t| {
            (
                t["key"].as_str().unwrap().to_owned(),
                t["status"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        status,
        [
            ("core".to_owned(), "done".to_owned()),
            ("alpha".to_owned(), "done".to_owned()),
            ("beta".to_owned(), "done".to_owned()),
        ],
        "{log}"
    );
    // The two consumers ran at the same time.
    let peak_count = std::fs::read_to_string(repo.dir.path().join("peak.count")).unwrap();
    assert!(
        peak_count.lines().any(|l| l.trim() == "2"),
        "peak {peak_count:?}\n{log}"
    );
    // The target holds the scaffold, then each task's own commit; lib.rs is the scaffold's.
    let landed = git(
        &repo.root,
        &["log", "--format=%s", &format!("{scaffold}..main")],
    );
    assert!(!landed.to_lowercase().contains("conflict"), "{landed}");
    assert_eq!(read(&repo.root, "src/lib.rs"), lib);
    for (m, body) in [
        ("core", "s.len() as u32"),
        ("alpha", "crate::core::parse(s) + 1"),
        ("beta", "crate::core::parse(s) * 2"),
    ] {
        let text = read(&repo.root, &format!("src/{m}.rs"));
        assert!(text.contains(body), "{m}: {text}");
        assert!(!text.contains("thrust-scaffold"), "{m}: {text}");
    }
    let check = Command::new("cargo")
        .args(["check", "--quiet"])
        .current_dir(&repo.root)
        .env("CARGO_TARGET_DIR", cargo_target(&repo))
        .output()
        .unwrap();
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stderr)
    );

    // The outcome records carry the scaffold switch.
    let svc = Service::new(&store, repo.id().fold_case);
    let ledger = svc.outcome_ledger(&board).unwrap();
    assert_eq!(ledger.len(), 3, "{ledger:?}");
    for e in &ledger {
        assert!(e.ledger.config.plan_scaffold, "{e:?}");
    }

    // The replay reports the critical path with and without the compile-only edges.
    let r = thrust(
        &repo,
        &["board", "replay", &board, "--policy", "drop=compile"],
    );
    let rec = &r["recorded"]["report"];
    let var = &r["variant"]["report"];
    assert_eq!(rec["edges"], 2, "{r}");
    assert_eq!(var["droppedEdges"], 2, "{r}");
    let path = |v: &Value| -> Vec<String> {
        v["criticalPath"]
            .as_array()
            .unwrap()
            .iter()
            .map(|k| k.as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(path(rec).first().map(String::as_str), Some("core"), "{r}");
    assert_eq!(path(rec).len(), 2, "{r}");
    assert_eq!(path(var).len(), 1, "{r}");
    assert!(
        var["criticalPathMin"].as_f64().unwrap() <= rec["criticalPathMin"].as_f64().unwrap(),
        "{r}"
    );
}
