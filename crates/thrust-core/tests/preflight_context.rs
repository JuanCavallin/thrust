//! Context findings: long sessions, fusable chains, a big wave 0 and high-fanout hubs.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use thrust_core::plan::{PlanFile, parse_plan_file};
use thrust_core::planlint::Lint;
use thrust_core::preflight::{
    ContextInputs, FindingCode, LintPolicy, Verdict, context_findings, preflight,
};

fn task(key: &str, deps: &[&str], scope: &[&str], criteria: usize) -> Value {
    let crit: Vec<Value> = (0..criteria)
        .map(|i| json!({"id": format!("c{i}"), "text": "t", "test": "cargo test"}))
        .collect();
    let mut t = json!({
        "key": key, "title": key, "acceptance": "done", "writeScope": scope,
        "dependsOnKeys": deps, "workflowId": "implement"
    });
    if criteria > 0 {
        t["criteria"] = json!(crit);
    }
    t
}

fn plan(tasks: Vec<Value>) -> PlanFile {
    let p = json!({"request": "r", "verify": ["cargo test"], "tasks": tasks});
    parse_plan_file(&p.to_string()).unwrap()
}

fn ctx(pairs: &[(&str, u64)]) -> BTreeMap<String, u64> {
    pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
}

fn codes(f: &[thrust_core::preflight::Finding]) -> Vec<FindingCode> {
    f.iter().map(|f| f.code.clone()).collect()
}

fn inputs<'a>(
    predicted: &'a BTreeMap<String, u64>,
    fuse: &'a [(String, String)],
    cap: Option<u64>,
    policy: &'a LintPolicy,
) -> ContextInputs<'a> {
    ContextInputs {
        predicted_ctx: predicted,
        fuse_candidates: fuse,
        context_cap_tokens: cap,
        policy,
    }
}

#[test]
fn long_session_needs_a_cap_and_a_prediction() {
    let p = plan(vec![
        task("a", &[], &["src/a.rs"], 3),
        task("b", &[], &["src/b.rs"], 1),
    ]);
    let pol = LintPolicy::default();
    let pred = ctx(&[("a", 180_000), ("b", 50_000)]);
    let f = context_findings(&p, &inputs(&pred, &[], Some(150_000), &pol));
    assert_eq!(codes(&f), vec![FindingCode::LongSession]);
    assert_eq!(f[0].keys, vec!["a".to_string()]);
    assert!(
        f[0].message.contains("criterion boundaries"),
        "{}",
        f[0].message
    );
    assert!(!f[0].blocking);
    // No cap: nothing about context at all.
    assert!(context_findings(&p, &inputs(&pred, &[], None, &pol)).is_empty());
    // No prediction for the task: no finding.
    let none = BTreeMap::new();
    assert!(context_findings(&p, &inputs(&none, &[], Some(1), &pol)).is_empty());
}

#[test]
fn fusable_chain_needs_overlap_a_chain_and_room_under_the_cap() {
    let p = plan(vec![
        task("a", &[], &["src/core/**"], 1),
        task("b", &["a"], &["src/core/x.rs"], 1),
        // Same chain, disjoint scope: not fusable.
        task("c", &["a"], &["docs/c.md"], 1),
        // Overlapping scope, not a chain and not suggested: not fusable.
        task("d", &[], &["src/core/y.rs"], 1),
    ]);
    let pol = LintPolicy::default();
    let pred = ctx(&[("a", 40_000), ("b", 30_000), ("c", 10_000), ("d", 10_000)]);
    let f = context_findings(&p, &inputs(&pred, &[], Some(100_000), &pol));
    assert_eq!(codes(&f), vec![FindingCode::FusableChain]);
    assert_eq!(f[0].keys, vec!["a".to_string(), "b".to_string()]);

    // The fused context would reach the cap: never suggest a long session.
    let f = context_findings(&p, &inputs(&pred, &[], Some(70_000), &pol));
    assert!(
        codes(&f).iter().all(|c| *c != FindingCode::FusableChain),
        "{f:?}"
    );

    // An optimizer merge suggestion counts as a candidate pair.
    let fuse = vec![("a".to_string(), "d".to_string())];
    let f = context_findings(&p, &inputs(&pred, &fuse, Some(100_000), &pol));
    let keys: Vec<Vec<String>> = f.iter().map(|f| f.keys.clone()).collect();
    assert_eq!(
        keys,
        vec![
            vec!["a".to_string(), "b".to_string()],
            vec!["a".to_string(), "d".to_string()]
        ]
    );
}

#[test]
fn big_wave_zero_and_hubs() {
    let wide: Vec<String> = (0..9).map(|i| format!("src/w{i}.rs")).collect();
    let wide: Vec<&str> = wide.iter().map(String::as_str).collect();
    let mut tasks = vec![
        task("wide", &[], &wide, 1),
        task("deep", &[], &["src/d.rs"], 7),
        task("ok", &[], &["src/ok.rs"], 6),
        // Big but not wave 0.
        task("late", &["ok"], &wide, 9),
    ];
    for i in 0..5 {
        tasks.push(task(&format!("dep{i}"), &["ok"], &["src/x.rs"], 1));
    }
    let p = plan(tasks);
    let pol = LintPolicy::default();
    let none = BTreeMap::new();
    let f = context_findings(&p, &inputs(&none, &[], None, &pol));
    assert_eq!(
        codes(&f),
        vec![
            FindingCode::WaveZeroTooBig,
            FindingCode::WaveZeroTooBig,
            FindingCode::HighFanoutHub
        ]
    );
    let keys: Vec<&str> = f.iter().map(|f| f.keys[0].as_str()).collect();
    assert_eq!(keys, vec!["wide", "deep", "ok"]);
    assert!(f[2].message.contains("6 dependents"), "{}", f[2].message);
    assert!(f.iter().all(|f| !f.blocking));
}

#[test]
fn a_policy_entry_blocks_and_preflight_is_unchanged() {
    let p = plan(vec![task("a", &[], &["src/a.rs"], 1)]);
    let pol = LintPolicy {
        block: BTreeSet::from(["LONG_SESSION".to_string()]),
    };
    let pred = ctx(&[("a", 10)]);
    let f = context_findings(&p, &inputs(&pred, &[], Some(5), &pol));
    assert_eq!(codes(&f), vec![FindingCode::LongSession]);
    assert!(f[0].blocking);
    // preflight() itself reports none of them.
    let pf = preflight(&p, &Vec::<Lint>::new(), &pol, None);
    assert_eq!(pf.verdict, Verdict::Pass);
    assert!(pf.findings.is_empty());
    assert_eq!(FindingCode::FusableChain.name(), "FUSABLE_CHAIN");
}
