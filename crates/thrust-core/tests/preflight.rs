use std::collections::BTreeSet;

use serde_json::{Value, json};
use thrust_core::plan::{PlanFile, parse_plan_file};
use thrust_core::planlint::{Lint, LintCode, Severity};
use thrust_core::preflight::{FindingCode, LintPolicy, Verdict, preflight};

fn task(key: &str, mode: Option<f64>) -> Value {
    let mut t = json!({
        "key": key, "title": key, "acceptance": "done",
        "writeScope": [format!("src/{key}.rs")], "dependsOnKeys": [], "workflowId": "implement"
    });
    if let Some(m) = mode {
        t["estimate"] = json!({"low": m / 2.0, "mode": m, "high": m * 2.0});
    }
    t
}

fn plan(tasks: Vec<Value>, verify: bool) -> PlanFile {
    let mut p = json!({"request": "r", "tasks": tasks});
    if verify {
        p["verify"] = json!(["cargo test"]);
    }
    parse_plan_file(&p.to_string()).unwrap()
}

fn lint(code: LintCode, severity: Severity) -> Lint {
    Lint {
        code,
        severity,
        keys: vec!["a".into()],
        message: "m".into(),
    }
}

fn policy(codes: &[&str]) -> LintPolicy {
    LintPolicy {
        block: codes.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>(),
    }
}

#[test]
fn empty_policy_never_blocks() {
    let p = plan(vec![task("a", None)], true);
    let lints = vec![
        lint(LintCode::OverBudget, Severity::Error),
        lint(LintCode::NoCriteria, Severity::Error),
        lint(LintCode::HotFile, Severity::Warn),
    ];
    let r = preflight(&p, &lints, &LintPolicy::default(), None);
    assert_eq!(r.verdict, Verdict::Warn);
    assert_eq!(r.findings.len(), 3);
    assert!(r.findings.iter().all(|f| !f.blocking));
    let clean = preflight(&p, &[], &LintPolicy::default(), None);
    assert_eq!(clean.verdict, Verdict::Pass);
    assert!(clean.findings.is_empty());
}

#[test]
fn policy_blocks_listed_codes() {
    let p = plan(vec![task("a", None)], true);
    let pol = policy(&["OVER_BUDGET"]);
    let err = preflight(
        &p,
        &[lint(LintCode::OverBudget, Severity::Error)],
        &pol,
        None,
    );
    assert_eq!(err.verdict, Verdict::Block);
    assert_eq!(
        err.findings[0].code,
        FindingCode::Lint("OVER_BUDGET".into())
    );
    assert!(err.findings[0].blocking);
    let warn = preflight(
        &p,
        &[lint(LintCode::OverBudget, Severity::Warn)],
        &pol,
        None,
    );
    assert_eq!(warn.verdict, Verdict::Warn);
    let other = preflight(
        &p,
        &[lint(LintCode::NoCriteria, Severity::Error)],
        &pol,
        None,
    );
    assert_eq!(other.verdict, Verdict::Warn);
    assert!(!other.findings[0].blocking);
}

#[test]
fn new_findings_ordered() {
    let p = plan(
        vec![
            task("a", Some(10.0)),
            task("b", Some(90.0)),
            task("c", None),
        ],
        false,
    );
    let lints = [lint(LintCode::HotFile, Severity::Warn)];
    let r = preflight(&p, &lints, &LintPolicy::default(), Some(60.0));
    let codes: Vec<_> = r.findings.iter().map(|f| f.code.clone()).collect();
    assert_eq!(
        codes,
        vec![
            FindingCode::Lint("HOT_FILE".into()),
            FindingCode::EstimateOverSession,
            FindingCode::NoFastCheck,
        ]
    );
    assert_eq!(r.findings[1].keys, vec!["b".to_owned()]);
    assert!(r.findings.iter().all(|f| !f.blocking));
    assert_eq!(r.verdict, Verdict::Warn);
    assert_eq!(r, preflight(&p, &lints, &LintPolicy::default(), Some(60.0)));
    let none = preflight(&p, &[], &LintPolicy::default(), None);
    assert_eq!(none.findings.len(), 1);
    assert_eq!(none.findings[0].code, FindingCode::NoFastCheck);
}
