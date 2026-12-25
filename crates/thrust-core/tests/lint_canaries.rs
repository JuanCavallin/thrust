//! Canary plans: one minimal bad plan per lint code (`fixtures/canary/lint/<CODE>.json`), per
//! preflight context finding (`context/`), per autonomy guard (`autonomy/`) and per restart
//! rule (`path/`). Each must be caught: a bad plan that passes fails the test. A lint code with
//! no canary yet is listed and skipped, so adding a code never breaks an unrelated task.
//!
//! Every invariant ships the bad input that must trip it (nanocode's mutation canaries,
//! docs/CONCURRENCY.md).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::Value;
use thrust_core::continuation::{StopCause, StopFacts};
use thrust_core::learned::Learned;
use thrust_core::plan::{PlanFile, parse_plan_file};
use thrust_core::planlint::{LintContext, Severity, lint_plan};
use thrust_core::preflight::{ContextInputs, LintPolicy, Verdict, context_findings, preflight};
use thrust_core::reeval::autonomy::{AutoLimits, AutoTask, Autonomy, plan_auto};
use thrust_core::reeval::path::{Path as Way, PathFacts, decide_path};
use thrust_core::state::TaskStatus;
use thrust_core::structure::Guide;

fn dir(sub: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/canary")
        .join(sub)
}

/// `(name, json)` of every fixture in `sub`, by name.
fn fixtures(sub: &str) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    for e in std::fs::read_dir(dir(sub)).unwrap() {
        let p = e.unwrap().path();
        if p.extension().is_some_and(|x| x == "json") {
            let name = p.file_stem().unwrap().to_string_lossy().into_owned();
            let v: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap())
                .unwrap_or_else(|e| panic!("{}: {e}", p.display()));
            out.insert(name, v);
        }
    }
    out
}

fn plan_of(name: &str, v: &Value) -> PlanFile {
    parse_plan_file(&v["plan"].to_string()).unwrap_or_else(|e| panic!("{name}: {e:?}"))
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// `CamelCase` to `SCREAMING_SNAKE_CASE`, as the lint codes serialize.
fn screaming(name: &str) -> String {
    let mut out = String::new();
    for (i, c) in name.chars().enumerate() {
        if c.is_ascii_uppercase() && i > 0 {
            out.push('_');
        }
        out.push(c.to_ascii_uppercase());
    }
    out
}

/// Every current lint code, read from the `LintCode` enum's source so a new code shows up here
/// without anyone listing it.
fn lint_codes() -> Vec<String> {
    let src = include_str!("../src/planlint.rs");
    let start = src.find("pub enum LintCode {").expect("LintCode enum");
    let body = &src[start..];
    let body = &body[body.find('{').unwrap() + 1..body.find("\n}").unwrap()];
    body.lines()
        .map(str::trim)
        .filter(|l| !l.starts_with("//") && !l.starts_with('#') && !l.is_empty())
        .filter_map(|l| l.strip_suffix(','))
        .map(screaming)
        .collect()
}

#[test]
fn every_lint_code_with_a_canary_catches_it() {
    let codes = lint_codes();
    assert!(codes.len() > 20, "{codes:?}");
    let canaries = fixtures("lint");
    for name in canaries.keys() {
        assert!(
            codes.contains(name),
            "canary {name} names no current lint code"
        );
    }
    let mut missing = Vec::new();
    for code in &codes {
        let Some(v) = canaries.get(code) else {
            missing.push(code.as_str());
            continue;
        };
        let plan = plan_of(code, v);
        let ctx = &v["ctx"];
        let hot = strings(&ctx["hotFiles"]);
        let contracts = strings(&ctx["contracts"]);
        let learned: Option<Learned> = ctx
            .get("learned")
            .map(|l| serde_json::from_value(l.clone()).unwrap_or_else(|e| panic!("{code}: {e}")));
        let structure = ctx
            .get("structure")
            .map(|g| Guide::parse(&g.to_string()).unwrap_or_else(|e| panic!("{code}: {e}")));
        let files = strings(&ctx["files"]);
        let locs: BTreeMap<String, u32> = ctx
            .get("locs")
            .map(|l| serde_json::from_value(l.clone()).unwrap_or_else(|e| panic!("{code}: {e}")))
            .unwrap_or_default();
        let lc = LintContext {
            structure: structure.as_ref(),
            files: ctx.get("files").map(|_| &files[..]),
            locs: Some(&locs),
            learned: learned.as_ref(),
            hot_files: &hot,
            contracts: &contracts,
            max_tasks: ctx["maxTasks"].as_u64().unwrap_or(0) as usize,
            ..LintContext::default()
        };
        let lints = lint_plan(&plan, &lc);
        let hit: Vec<_> = lints
            .iter()
            .filter(|l| serde_json::to_value(l.code).unwrap() == code.as_str())
            .collect();
        assert!(
            !hit.is_empty(),
            "canary {code} ({}) passed lint: {lints:?}",
            v["why"]
        );
        // An error the policy blocks must block the plan.
        if hit.iter().any(|l| l.severity == Severity::Error) {
            let policy = LintPolicy {
                block: BTreeSet::from([code.clone()]),
            };
            let pf = preflight(&plan, &lints, &policy, None);
            assert_eq!(
                pf.verdict,
                Verdict::Block,
                "canary {code} passed the policy"
            );
        }
    }
    if !missing.is_empty() {
        eprintln!(
            "lint canaries: skipped {} code(s) with no canary yet (add tests/fixtures/canary/lint/<CODE>.json): {}",
            missing.len(),
            missing.join(", ")
        );
    }
}

#[test]
fn every_context_finding_is_caught() {
    let canaries = fixtures("context");
    for code in [
        "LONG_SESSION",
        "FUSABLE_CHAIN",
        "WAVE_ZERO_TOO_BIG",
        "HIGH_FANOUT_HUB",
    ] {
        let v = canaries
            .get(code)
            .unwrap_or_else(|| panic!("no canary for {code}"));
        let plan = plan_of(code, v);
        let i = &v["inputs"];
        let predicted: BTreeMap<String, u64> =
            serde_json::from_value(i["predictedCtx"].clone()).unwrap();
        let fuse: Vec<(String, String)> =
            serde_json::from_value(i["fuseCandidates"].clone()).unwrap();
        let policy = LintPolicy::default();
        let found = context_findings(
            &plan,
            &ContextInputs {
                predicted_ctx: &predicted,
                fuse_candidates: &fuse,
                context_cap_tokens: i["contextCapTokens"].as_u64(),
                policy: &policy,
            },
        );
        assert!(
            found.iter().any(|f| f.code.name() == code),
            "canary {code} ({}) passed: {found:?}",
            v["why"]
        );
    }
}

#[test]
fn every_autonomy_guard_holds() {
    let canaries = fixtures("autonomy");
    assert!(canaries.len() >= 4, "{:?}", canaries.keys());
    for (name, v) in &canaries {
        let mode = match v["mode"].as_str() {
            Some("bounded") => Autonomy::Bounded,
            _ => Autonomy::Manual,
        };
        let nums: Vec<u32> = v["limits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n.as_u64().unwrap() as u32)
            .collect();
        assert_eq!(
            nums.len(),
            2,
            "{name}: limits are [per generation, per board]"
        );
        let tasks: Vec<AutoTask> = v["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| AutoTask {
                id: t["id"].as_str().unwrap().to_owned(),
                status: TaskStatus::parse(t["status"].as_str().unwrap()).unwrap(),
                deps: strings(&t["deps"]),
                scope: strings(&t["scope"]),
            })
            .collect();
        let conflicts: Vec<(String, String)> =
            serde_json::from_value(v["conflicts"].clone()).unwrap();
        let edits = plan_auto(
            mode,
            &AutoLimits {
                max_per_generation: nums[0],
                max_per_board: nums[1],
            },
            v["applied"].as_u64().unwrap() as u32,
            &tasks,
            &conflicts,
        );
        let max = v["maxEdits"].as_u64().unwrap() as usize;
        assert!(
            edits.len() <= max,
            "guard {name} ({}) broken: {edits:?}",
            v["why"]
        );
    }
}

#[test]
fn restart_rules_hold() {
    let canaries = fixtures("path");
    assert!(canaries.len() >= 3, "{:?}", canaries.keys());
    for (name, v) in &canaries {
        let f = &v["facts"];
        let facts = PathFacts {
            stop: StopFacts {
                cause: StopCause::WoundDown,
                context_tokens: f["contextTokens"].as_u64(),
                knee_tokens: f["kneeTokens"].as_u64(),
                minutes_since_last_turn: f["minutesSinceLastTurn"].as_u64(),
                stuck: f["stuck"].as_bool().unwrap_or(false),
                same_red_twice: f["sameRedTwice"].as_bool().unwrap_or(false),
                ..StopFacts::default()
            },
            ..PathFacts::default()
        };
        let d = decide_path(&facts);
        let restart = d.path == Way::Restart;
        if v["forbid"] == "restart" {
            assert!(!restart, "rule {name} ({}) broken: {d:?}", v["why"]);
        }
        if v["require"] == "restart" {
            assert!(restart, "rule {name} ({}) broken: {d:?}", v["why"]);
        }
    }
}
