//! `thrust tune`: the registry lists the v1 parameters at their defaults, `promote` takes a
//! value only on evidence with six pairs, an interval above zero, no landed loss and a manifest
//! that still matches the store, records `tune.changed` and changes the config fingerprint (so
//! an older manifest goes stale), a parameter below its threshold stays inactive, and `revert`
//! puts it back.

mod gitrepo;

use std::path::Path;
use std::process::{Command, Output};

use gitrepo::*;
use serde_json::{Value, json};
use thrust_board::clock;
use thrust_board::service::{BoardMode, Service};
use thrust_store::{OpenMode, Store};

fn thrust(cwd: &Path, db: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(args)
        .current_dir(cwd)
        .env("THRUST_BOARD_DB", db)
        .output()
        .unwrap()
}

fn json_of(o: &Output) -> Value {
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(
        o.status.success(),
        "{out}\n{}",
        String::from_utf8_lossy(&o.stderr)
    );
    serde_json::from_str(out.trim()).unwrap_or_else(|e| panic!("{e}: {out}"))
}

fn err_of(o: &Output) -> String {
    assert!(
        !o.status.success(),
        "{}",
        String::from_utf8_lossy(&o.stdout)
    );
    String::from_utf8_lossy(&o.stderr).into_owned()
}

struct Env {
    repo: Repo,
    db: std::path::PathBuf,
    store: Store,
    board: String,
}

impl Env {
    fn new() -> Env {
        let repo = Repo::new();
        let db = repo.dir.path().join("board.sqlite");
        let mut store = Store::open(&db, OpenMode::ReadWrite).unwrap();
        clock::install(&mut store);
        let board = {
            let svc = Service::new(&store, repo.id().fold_case);
            gitrepo::board(
                &svc,
                &repo,
                BoardMode::Worktree,
                Some("main"),
                &[("a", "src/a/**")],
                None,
            )
        };
        Env {
            repo,
            db,
            store,
            board,
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        thrust(&self.repo.root, &self.db, args)
    }

    fn param(&self, name: &str) -> Value {
        json_of(&self.run(&["tune", "show", name, "--json"]))
    }

    /// An evidence file for `value` over `n` pairs that all improve, under the manifest as it
    /// is now.
    fn evidence(&self, value: Value, n: usize, landed: (u32, u32)) -> String {
        let m = json_of(&self.run(&["tune", "manifest", "--board", &self.board, "--json"]));
        let pairs: Vec<(f64, f64)> = (0..n).map(|i| (1.0, 1.5 + 0.1 * (i % 3) as f64)).collect();
        let ev = json!({
            "value": value,
            "pairs": pairs,
            "landedBaseline": landed.0,
            "landedCandidate": landed.1,
            "manifest": m["manifest"],
            "manifestHash": m["manifestHash"],
        });
        let path = self
            .repo
            .dir
            .path()
            .join(format!("ev-{}.json", uuid::Uuid::new_v4()));
        std::fs::write(&path, ev.to_string()).unwrap();
        path.display().to_string()
    }

    fn tune_events(&self) -> Vec<Value> {
        self.store
            .read(|c| {
                let mut st = c.prepare(
                    "SELECT data_json FROM events WHERE type = 'tune.changed' ORDER BY seq",
                )?;
                let rows = st
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .unwrap()
            .into_iter()
            .map(|s| serde_json::from_str(&s).unwrap())
            .collect()
    }
}

#[test]
fn ls_lists_the_v1_parameters_at_their_defaults() {
    let env = Env::new();
    let v = json_of(&env.run(&["tune", "ls", "--json"]));
    let params = v["params"].as_array().unwrap();
    assert_eq!(params.len(), 9, "{v}");
    assert!(params.iter().all(|p| p["active"] == false), "{v}");
    let knee = env.param("restart.knee_tokens");
    assert_eq!(
        (knee["default"].clone(), knee["source"].clone()),
        (Value::Null, json!("research"))
    );
    let text = String::from_utf8_lossy(&env.run(&["tune", "ls"]).stdout).into_owned();
    assert!(
        text.contains("route.min_gain: 0.15") && text.contains("read-only"),
        "{text}"
    );
    assert!(
        !env.repo.root.join(".thrust/tuning.json").exists(),
        "ls writes nothing"
    );
}

#[test]
fn promote_takes_good_evidence_and_refuses_the_rest() {
    let env = Env::new();
    // Too few pairs, a landed loss, a read-only parameter, an unknown one.
    let e = err_of(&env.run(&[
        "tune",
        "promote",
        "preflight.session_cap_min",
        "--evidence",
        &env.evidence(json!(90.0), 5, (3, 3)),
    ]));
    assert!(e.contains("5 pairs"), "{e}");
    let e = err_of(&env.run(&[
        "tune",
        "promote",
        "preflight.session_cap_min",
        "--evidence",
        &env.evidence(json!(90.0), 10, (3, 2)),
    ]));
    assert!(e.contains("landed tasks fell"), "{e}");
    let e = err_of(&env.run(&[
        "tune",
        "promote",
        "route.min_gain",
        "--evidence",
        &env.evidence(json!(0.2), 10, (3, 3)),
    ]));
    assert!(e.contains("read-only"), "{e}");
    let e = err_of(&env.run(&[
        "tune",
        "promote",
        "nope",
        "--evidence",
        &env.evidence(json!(1), 10, (3, 3)),
    ]));
    assert!(e.contains("no tuning parameter"), "{e}");
    assert!(env.tune_events().is_empty());

    // Two files measured under the same config; the first promotion makes the second stale.
    let good = env.evidence(json!(90.0), 10, (3, 3));
    let later = env.evidence(json!(80_000), 30, (3, 3));
    let p = json_of(&env.run(&[
        "tune",
        "promote",
        "preflight.session_cap_min",
        "--evidence",
        &good,
        "--json",
    ]));
    assert_eq!(p["param"]["active"], true, "10 pairs reach its threshold");
    assert_ne!(p["fingerprintBefore"], p["fingerprintAfter"]);
    let show = env.param("preflight.session_cap_min");
    assert_eq!(
        (show["value"].clone(), show["source"].clone()),
        (json!(90.0), json!("measured"))
    );
    assert_eq!(show["evidence"]["n"], 10);
    let ev = env.tune_events();
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0]["param"], "preflight.session_cap_min");
    assert_eq!(ev[0]["to"], json!(90.0));
    let e = err_of(&env.run(&[
        "tune",
        "promote",
        "restart.knee_tokens",
        "--evidence",
        &later,
    ]));
    assert!(e.contains("manifest"), "{e}");

    // Below its threshold (30 sessions) a promoted knee stays inactive: consumers get null.
    let few = env.evidence(json!(80_000), 8, (3, 3));
    let k = json_of(&env.run(&[
        "tune",
        "promote",
        "restart.knee_tokens",
        "--evidence",
        &few,
        "--json",
    ]));
    assert_eq!(k["param"]["active"], false);
    assert_eq!(
        k["fingerprintBefore"], k["fingerprintAfter"],
        "nothing active changed"
    );
    let file: Value = serde_json::from_str(
        &std::fs::read_to_string(env.repo.root.join(".thrust/tuning.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(file["params"]["restart.knee_tokens"]["value"], 80_000);

    // Revert: back to the default, recorded.
    let r = json_of(&env.run(&[
        "tune",
        "revert",
        "preflight.session_cap_min",
        "--board",
        &env.board,
        "--json",
    ]));
    assert_eq!(
        (r["active"].clone(), r["source"].clone()),
        (json!(false), json!("research"))
    );
    assert_eq!(env.tune_events().len(), 3);
    let e = err_of(&env.run(&["tune", "revert", "lint.block"]));
    assert!(e.contains("lint-policy.json"), "{e}");
}

#[test]
fn lint_block_reads_the_lint_policy() {
    let env = Env::new();
    write(
        &env.repo.root,
        ".thrust/lint-policy.json",
        "{\"block\": [\"SCOPE_OVERLAP\"]}\n",
    );
    let p = env.param("lint.block");
    assert_eq!(p["value"], json!(["SCOPE_OVERLAP"]));
    assert_eq!(p["active"], true);
}
