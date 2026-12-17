//! Cases ported from `board-core/src/planFile.test.ts`, `apps/api/.../planCheck.test.ts` and the
//! recorded `contract-plan-check-invalid` golden.

use serde_json::{Value, json};
use thrust_core::plan::{
    PlanError, PlanReport, PlannedTask, ProblemCode, check_plan, parse_plan_check, parse_plan_file,
};

fn task_json() -> Value {
    json!({
        "key": "a", "title": "A", "acceptance": "done",
        "writeScope": ["src/a.ts"], "dependsOnKeys": [], "workflowId": "implement"
    })
}

fn task(key: &str, scope: &[&str], deps: &[&str]) -> PlannedTask {
    PlannedTask {
        key: key.into(),
        title: format!("Task {key}"),
        acceptance: "it works".into(),
        write_scope: scope.iter().map(|s| s.to_string()).collect(),
        depends_on_keys: deps.iter().map(|s| s.to_string()).collect(),
        workflow_id: "w1".into(),
        criteria: None,
        extra: Default::default(),
    }
}

fn codes(r: &PlanReport) -> Vec<ProblemCode> {
    r.problems.iter().map(|p| p.code).collect()
}

// planFile.test.ts

#[test]
fn accepts_tasks_object() {
    let f = parse_plan_file(&json!({"tasks": [task_json()]}).to_string()).unwrap();
    assert_eq!(
        serde_json::to_value(&f).unwrap(),
        json!({"tasks": [task_json()]})
    );
}

#[test]
fn accepts_the_full_shape() {
    let plan = json!({
        "request": " do it ",
        "verify": ["pnpm test"],
        "workspace": {"name": "ws", "repos": {"web": "../web"}},
        "tasks": [task_json()],
    });
    let f = parse_plan_file(&plan.to_string()).unwrap();
    let mut want = plan.clone();
    want["request"] = json!("do it");
    assert_eq!(serde_json::to_value(&f).unwrap(), want);
}

/// `check` is read beside the plan (it is not a `PlanFile` field) and refused when malformed.
#[test]
fn check_argv_is_optional_and_validated() {
    let mut plan = json!({"check": ["cargo", "check"], "tasks": [task_json()]});
    plan["verify"] = json!(["cargo", "test"]);
    let with = plan.to_string();
    let f = parse_plan_file(&with).unwrap();
    assert_eq!(f.tasks.len(), 1);
    assert_eq!(
        parse_plan_check(&with).unwrap(),
        Some(vec!["cargo".to_owned(), "check".to_owned()])
    );
    for none in [
        json!({"tasks": [task_json()]}),
        json!({"check": null, "tasks": [task_json()]}),
        json!([task_json()]),
    ] {
        let text = none.to_string();
        parse_plan_file(&text).unwrap();
        assert_eq!(parse_plan_check(&text).unwrap(), None, "{text}");
    }
    for bad in [
        json!("cargo check"),
        json!([]),
        json!(["cargo", 1]),
        json!(["cargo", ""]),
    ] {
        let text = json!({"check": bad, "tasks": [task_json()]}).to_string();
        assert_eq!(parse_plan_file(&text), Err(PlanError::Check), "{text}");
        assert_eq!(parse_plan_check(&text), Err(PlanError::Check), "{text}");
    }
    assert_eq!(
        PlanError::Check.message_for("<repo>/p.json"),
        "<repo>/p.json: \"check\" must be a non-empty argv array of strings."
    );
    assert!(matches!(parse_plan_check("{"), Err(PlanError::Json(_))));
}

#[test]
fn accepts_a_bare_array() {
    let f = parse_plan_file(&json!([task_json()]).to_string()).unwrap();
    assert_eq!(f.tasks.len(), 1);
    assert_eq!(f.request, None);
}

#[test]
fn blank_request_is_dropped() {
    let f = parse_plan_file(&json!({"request": "  ", "tasks": [task_json()]}).to_string()).unwrap();
    assert_eq!(f.request, None);
}

#[test]
fn refuses_bad_json_no_tasks_and_an_invalid_task_naming_the_label() {
    for text in ["{", r#"{"tasks":[]}"#, r#"[{"key":"a"}]"#, "null", "3"] {
        let e = parse_plan_file(text).unwrap_err();
        assert!(
            e.message_for("plan.json").contains("plan.json"),
            "{text}: {e}"
        );
    }
    assert!(matches!(parse_plan_file("{"), Err(PlanError::Json(_))));
    assert!(
        parse_plan_file("{")
            .unwrap_err()
            .message_for("p.json")
            .starts_with("Cannot read p.json: ")
    );
}

#[test]
fn golden_messages() {
    assert_eq!(
        parse_plan_file("[]")
            .unwrap_err()
            .message_for("<repo>/empty.json"),
        "<repo>/empty.json: must hold 1 to 32 tasks (an array, or {\"request\", \"tasks\"})."
    );
    let bad_verify = json!({"verify": "pnpm test", "tasks": [task_json()]}).to_string();
    assert_eq!(
        parse_plan_file(&bad_verify)
            .unwrap_err()
            .message_for("<repo>/badverify.json"),
        "<repo>/badverify.json: \"verify\" must be an array of commands."
    );
    let mut t = task_json();
    t.as_object_mut().unwrap().remove("acceptance");
    assert_eq!(
        parse_plan_file(&json!([t]).to_string())
            .unwrap_err()
            .message_for("<repo>/badtask.json"),
        "<repo>/badtask.json: task 1 is invalid: acceptance Invalid input: expected string, received undefined"
    );
    let bad_ws = json!({"workspace": {"name": "ws", "repos": {"web": 1}}, "tasks": [task_json()]});
    assert_eq!(
        parse_plan_file(&bad_ws.to_string()),
        Err(PlanError::Workspace)
    );
    let r = check_plan(
        &[
            task("a", &["src/a/**"], &["b"]),
            task("b", &["src/b/**"], &["a"]),
        ],
        false,
    );
    assert_eq!(
        serde_json::to_string(&r).unwrap(),
        r#"{"ok":false,"problems":[{"code":"CYCLE","message":"dependency cycle: a -> b -> a","keys":["a","b"]}],"waves":[]}"#
    );
}

#[test]
fn reports_the_first_issue_of_a_later_task() {
    let mut second = task_json();
    second["key"] = json!("b");
    second["title"] = json!("");
    second["workflowId"] = json!("");
    let e = parse_plan_file(&json!([task_json(), second]).to_string()).unwrap_err();
    assert_eq!(
        e.to_string(),
        "task 2 is invalid: title Too small: expected string to have >=1 characters"
    );
}

// planCheck.test.ts

#[test]
fn flags_a_duplicate_key() {
    let r = check_plan(
        &[task("a", &["src/a/**"], &[]), task("a", &["src/b/**"], &[])],
        false,
    );
    assert_eq!(codes(&r), [ProblemCode::DuplicateKey]);
    assert!(!r.ok);
}

#[test]
fn flags_an_unknown_dependency() {
    let r = check_plan(&[task("a", &["src/a/**"], &["ghost"])], false);
    assert_eq!(r.problems[0].code, ProblemCode::UnknownDep);
    assert_eq!(r.problems[0].keys, ["a"]);
    assert!(!r.ok);
}

#[test]
fn flags_a_blank_title_and_a_bad_scope() {
    let mut a = task("a", &["src/a/**"], &[]);
    a.title = "  ".into();
    let r = check_plan(&[a, task("b", &["../escape"], &[])], false);
    assert_eq!(
        codes(&r),
        [ProblemCode::MissingTitle, ProblemCode::BadScope]
    );
}

#[test]
fn flags_a_cycle_and_returns_no_waves() {
    let r = check_plan(
        &[
            task("a", &["src/a/**"], &["b"]),
            task("b", &["src/b/**"], &["a"]),
        ],
        false,
    );
    assert_eq!(codes(&r), [ProblemCode::Cycle]);
    assert_eq!(r.waves, None);
    assert!(!r.ok);
}

#[test]
fn checks_conflicts_on_normalized_scopes() {
    let r = check_plan(
        &[
            task("a", &["src\\a\\**"], &[]),
            task("b", &["src/a/b.ts"], &[]),
        ],
        false,
    );
    assert_eq!(codes(&r), [ProblemCode::ScopeConflict]);
    assert_eq!(r.waves.unwrap().len(), 2);
}

#[test]
fn warns_on_unordered_overlap_but_stays_ok() {
    let r = check_plan(
        &[task("a", &["src/a/**"], &[]), task("b", &["src/a/**"], &[])],
        false,
    );
    assert_eq!(codes(&r), [ProblemCode::ScopeConflict]);
    assert_eq!(r.problems[0].keys, ["a", "b"]);
    assert!(r.ok);
    let ordered = check_plan(
        &[
            task("a", &["src/a/**"], &[]),
            task("b", &["src/a/**"], &["a"]),
        ],
        false,
    );
    assert!(ordered.problems.is_empty());
    assert_eq!(ordered.waves.unwrap(), [vec!["a"], vec!["b"]]);
}

#[test]
fn groups_a_disjoint_plan_into_waves() {
    let r = check_plan(
        &[
            task("a", &["src/a/**"], &[]),
            task("b", &["src/b/**"], &[]),
            task("c", &["src/c/**"], &["a"]),
        ],
        false,
    );
    assert!(r.problems.is_empty());
    assert!(r.ok);
    assert_eq!(r.waves.unwrap(), [vec!["a", "b"], vec!["c"]]);
}

#[test]
fn interfaces_spec_is_accepted_and_returned() {
    let mut t = task_json();
    t["interfaces"] = json!({
        "consumes": ["fn b() -> u8"],
        "needs": {"fn b() -> u8": "behavior"},
        "spec": [
            {"kind": "fn", "name": "a", "at": "src/a.rs", "sig": "pub fn a() -> u8",
             "implementer": "a"},
            {"kind": "type", "name": "T", "fields": [{"name": "x", "ty": "u8"}]}
        ]
    });
    let f = parse_plan_file(&json!({"tasks": [t]}).to_string()).unwrap();
    let spec = f.tasks[0].interface_spec();
    assert_eq!(spec.len(), 2);
    assert_eq!(spec[0].kind, thrust_core::plan::SpecKind::Fn);
    assert_eq!(spec[0].at.as_deref(), Some("src/a.rs"));
    assert_eq!(spec[0].sig.as_deref(), Some("pub fn a() -> u8"));
    assert_eq!(spec[0].implementer.as_deref(), Some("a"));
    assert_eq!(spec[1].fields[0].ty, "u8");
    assert_eq!(
        f.tasks[0].consume_needs(),
        vec![(
            "fn b() -> u8".to_owned(),
            thrust_core::plan::Needs::Behavior
        )]
    );
}

#[test]
fn interfaces_spec_refuses_a_bad_kind() {
    let mut t = task_json();
    t["interfaces"] = json!({"spec": [{"kind": "nope", "name": "a"}]});
    assert!(parse_plan_file(&json!({"tasks": [t]}).to_string()).is_err());
}
