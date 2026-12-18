//! `thrust tune`: the registry lists the v1 parameters at their defaults, `promote` takes a
//! value only on evidence with six pairs, an interval above zero, no landed loss and a manifest
//! that still matches the store, records `tune.changed` and changes the config fingerprint (so
//! an older manifest goes stale), a parameter below its threshold stays inactive, and `revert`
//! puts it back.

mod gitrepo;
#[path = "common/machine.rs"]
mod machine;

use std::path::Path;
use std::process::{Command, Output};

use gitrepo::*;
use serde_json::{Value, json};
use thrust_board::clock;
use thrust_board::service::{BoardMode, Service};
use thrust_store::{OpenMode, Store};

fn thrust(cwd: &Path, db: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_thrust"));
    cmd.args(args).current_dir(cwd).env("THRUST_BOARD_DB", db);
    machine::pin_machine(&mut cmd).output().unwrap()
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
    let line = |name: &str| {
        text.lines()
            .find(|l| l.starts_with(&format!("{name}: ")))
            .unwrap_or_else(|| panic!("{name} in {text}"))
            .to_owned()
    };
    assert!(
        line("route.min_gain").starts_with("route.min_gain: 0.15"),
        "{text}"
    );
    for n in [
        "route.cp_share_single",
        "route.min_gain",
        "route.coupling_single",
        "cost.spinup_tokens",
        "cost.merge_gate_min",
    ] {
        assert!(
            !line(n).contains("read-only"),
            "{n} takes input now: {text}"
        );
    }
    assert!(line("lint.block").contains("read-only"), "{text}");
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
        "lint.block",
        "--evidence",
        &env.evidence(json!(["SCOPE_OVERLAP"]), 10, (3, 3)),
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
fn a_per_model_knee_is_a_parameter_by_name_once_promoted() {
    let env = Env::new();
    let name = "restart.knee_tokens.claude-x[1m]";
    let count = || {
        json_of(&env.run(&["tune", "ls", "--json"]))["params"]
            .as_array()
            .unwrap()
            .len()
    };
    // Not listed, but it can be shown at its default (the global knee's: none).
    assert_eq!(count(), 9);
    let p = env.param(name);
    assert_eq!(
        (
            p["default"].clone(),
            p["active"].clone(),
            p["minSamples"].clone()
        ),
        (Value::Null, json!(false), json!(30))
    );

    // Names that are no model id, and values that are no token count, are refused.
    let e = err_of(&env.run(&[
        "tune",
        "promote",
        "restart.knee_tokens.has space",
        "--evidence",
        &env.evidence(json!(60_000), 30, (3, 3)),
    ]));
    assert!(e.contains("no tuning parameter"), "{e}");
    let e = err_of(&env.run(&[
        "tune",
        "promote",
        name,
        "--evidence",
        &env.evidence(json!(0), 30, (3, 3)),
    ]));
    assert!(e.contains("not one this parameter takes"), "{e}");
    assert_eq!(count(), 9);

    let global = env.param("restart.knee_tokens");
    let p = json_of(&env.run(&[
        "tune",
        "promote",
        name,
        "--evidence",
        &env.evidence(json!(60_000), 30, (3, 3)),
        "--json",
    ]));
    assert_eq!(p["param"]["active"], true);
    assert_ne!(p["fingerprintBefore"], p["fingerprintAfter"]);
    assert_eq!(count(), 10);
    let shown = env.param(name);
    assert_eq!(
        (shown["value"].clone(), shown["source"].clone()),
        (json!(60_000), json!("measured"))
    );
    assert_eq!(
        env.param("restart.knee_tokens"),
        global,
        "the global knee is untouched"
    );
    let ev = env.tune_events();
    assert_eq!((ev.len(), ev[0]["param"].as_str()), (1, Some(name)));

    // Reverting removes it from the registry file altogether.
    let r = json_of(&env.run(&["tune", "revert", name, "--board", &env.board, "--json"]));
    assert_eq!(r["active"], false);
    assert_eq!(count(), 9);
    let file: Value = serde_json::from_str(
        &std::fs::read_to_string(env.repo.root.join(".thrust/tuning.json")).unwrap(),
    )
    .unwrap();
    assert!(file["params"].get(name).is_none(), "{file}");
    assert_eq!(env.tune_events().len(), 2);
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

#[test]
fn a_promoted_route_threshold_decides_plan_route() {
    let env = Env::new();
    let plan = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/plans/route/independent-6x40.json");
    let plan = plan.to_str().unwrap();
    let route = || {
        json_of(&env.run(&[
            "plan",
            "route",
            plan,
            "--workers-max",
            "4",
            "--runs",
            "200",
            "--seed",
            "7",
            "--json",
        ]))
    };
    let before = route();
    assert_eq!(before["route"]["kind"], "board", "{before}");
    assert!(before.get("tuned").is_none(), "{before}");

    // A value the route cannot take is refused up front, not ignored later.
    let e = err_of(&env.run(&[
        "tune",
        "promote",
        "route.min_gain",
        "--evidence",
        &env.evidence(json!(7), 10, (3, 3)),
    ]));
    assert!(e.contains("not one this parameter takes"), "{e}");

    // Below its 10 pairs the promoted value stays inactive: the route is as before.
    let few = env.evidence(json!(0.99), 8, (3, 3));
    let p = json_of(&env.run(&[
        "tune",
        "promote",
        "route.min_gain",
        "--evidence",
        &few,
        "--json",
    ]));
    assert_eq!(p["param"]["active"], false);
    assert_eq!(route(), before);

    let ten = env.evidence(json!(0.99), 10, (3, 3));
    let p = json_of(&env.run(&[
        "tune",
        "promote",
        "route.min_gain",
        "--evidence",
        &ten,
        "--json",
    ]));
    assert_eq!(p["param"]["active"], true);
    let after = route();
    assert_eq!(after["route"], json!({"kind": "single"}), "{after}");
    assert_eq!(after["tuned"], json!({"route.min_gain": 0.99}));
    let reasons = after["reasons"].to_string();
    assert!(reasons.contains("needs 99%"), "{reasons}");
    let text = env.run(&["plan", "route", plan, "--workers-max", "4", "--seed", "7"]);
    let text = String::from_utf8_lossy(&text.stdout).into_owned();
    assert!(text.contains("\ntuning: route.min_gain = 0.99\n"), "{text}");

    // Reverting puts today's route back, with no trace of the parameter.
    let r = json_of(&env.run(&["tune", "revert", "route.min_gain", "--json"]));
    assert_eq!(r["active"], false);
    assert_eq!(route(), before);
}
