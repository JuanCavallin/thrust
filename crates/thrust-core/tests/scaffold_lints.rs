//! Scaffold-mode plan lints and the repairs that go with them.

use serde_json::{Value, json};
use thrust_core::plan::{PlanFile, parse_plan_file};
use thrust_core::planlint::{
    LintCode, LintContext, Severity, compile_only_edges, lint_plan, lint_plan_frozen, scaffold_mode,
};
use thrust_core::repair::repair;

fn task(key: &str, scope: &[&str], deps: &[&str]) -> Value {
    json!({
        "key": key, "title": format!("Task {key}"), "acceptance": "done",
        "writeScope": scope, "dependsOnKeys": deps, "workflowId": "default", "tier": "standard",
        "criteria": [{"id": "c1", "text": "works", "test": format!("cargo test -p x --test {key}_cases")}]
    })
}

fn with(mut t: Value, field: &str, v: Value) -> Value {
    t[field] = v;
    t
}

fn plan(tasks: Vec<Value>) -> PlanFile {
    parse_plan_file(&json!({ "tasks": tasks }).to_string()).expect("plan parses")
}

fn codes(p: &PlanFile, code: LintCode) -> Vec<thrust_core::planlint::Lint> {
    lint_plan(p, &LintContext::default())
        .into_iter()
        .filter(|l| l.code == code)
        .collect()
}

fn deps(p: &PlanFile, key: &str) -> Vec<String> {
    p.tasks
        .iter()
        .find(|t| t.key == key)
        .unwrap()
        .depends_on_keys
        .clone()
}

fn repaired(p: &PlanFile) -> PlanFile {
    let mut p = p.clone();
    repair(&mut p, false);
    let once = p.clone();
    assert!(
        repair(&mut p, false).is_empty(),
        "second repair of {once:?}"
    );
    p
}

const PARSE: &str = "pub fn parse(s: &str) -> u8";

fn spec_fn(name: &str, at: Option<&str>, implementer: &str) -> Value {
    let mut e = json!({"kind": "fn", "name": name, "sig": format!("pub fn {name}(s: &str) -> u8"),
        "implementer": implementer});
    if let Some(at) = at {
        e["at"] = json!(at);
    }
    e
}

#[test]
fn stub_outside_its_implementers_scope_is_unowned() {
    let p = plan(vec![
        with(
            task("a", &["src/a.rs"], &[]),
            "interfaces",
            json!({"spec": [spec_fn("alpha", Some("src/b.rs"), "a")]}),
        ),
        task("b", &["src/b.rs"], &[]),
    ]);
    assert!(scaffold_mode(&p));
    let hit = codes(&p, LintCode::StubUnowned);
    assert_eq!(hit.len(), 1, "{hit:?}");
    assert_eq!(hit[0].severity, Severity::Error);
    assert_eq!(hit[0].keys, vec!["a"]);
    assert!(hit[0].message.contains("src/b.rs"), "{}", hit[0].message);
    assert!(codes(&p, LintCode::StubMultiOwner).is_empty());

    // Inside the implementer's scope only: nothing.
    let p = plan(vec![
        with(
            task("a", &["src/a.rs"], &[]),
            "interfaces",
            json!({"spec": [spec_fn("alpha", Some("src/a.rs"), "a")]}),
        ),
        task("b", &["src/b.rs"], &[]),
    ]);
    assert!(codes(&p, LintCode::StubUnowned).is_empty());
    assert!(codes(&p, LintCode::StubMultiOwner).is_empty());
}

#[test]
fn stub_in_two_scopes_has_many_owners() {
    let p = plan(vec![
        with(
            task("a", &["src/a.rs"], &[]),
            "interfaces",
            json!({"spec": [spec_fn("alpha", Some("src/a.rs"), "a"), spec_fn("beta", Some("src/a.rs"), "a")]}),
        ),
        task("b", &["src/**"], &["a"]),
    ]);
    let hit = codes(&p, LintCode::StubMultiOwner);
    assert_eq!(hit.len(), 1, "one lint per file: {hit:?}");
    assert_eq!(hit[0].severity, Severity::Error);
    assert_eq!(hit[0].keys, vec!["a", "b"]);
    assert!(codes(&p, LintCode::StubUnowned).is_empty());
}

#[test]
fn spec_problems_and_unknown_implementers_are_errors() {
    let p = plan(vec![with(
        task("a", &["src/a.rs"], &[]),
        "interfaces",
        json!({"spec": [
            {"kind": "fn", "name": "match", "at": "src/a.rs", "implementer": "a"},
            spec_fn("gamma", Some("src/a.rs"), "ghost"),
        ]}),
    )]);
    let bad = codes(&p, LintCode::SpecInvalid);
    assert!(bad.iter().any(|l| l.message.contains("keyword")), "{bad:?}");
    assert!(bad.iter().all(|l| l.severity == Severity::Error));
    let ghost = codes(&p, LintCode::ContractUnimplemented);
    assert_eq!(ghost.len(), 1, "{ghost:?}");
    assert!(ghost[0].message.contains("ghost"));
}

#[test]
fn frozen_files_may_not_be_in_a_scope() {
    let p = plan(vec![
        task("a", &["src/**"], &[]),
        task("b", &["docs/x.md"], &[]),
    ]);
    let frozen = vec!["src/api.rs".to_string()];
    let l = lint_plan_frozen(&p, &LintContext::default(), &frozen);
    let hit: Vec<_> = l
        .iter()
        .filter(|l| l.code == LintCode::FrozenFileInScope)
        .collect();
    assert_eq!(hit.len(), 1);
    assert_eq!(hit[0].keys, vec!["a"]);
    assert_eq!(hit[0].severity, Severity::Error);
    assert!(codes(&p, LintCode::FrozenFileInScope).is_empty());
}

#[test]
fn wave_zero_wiring_task_has_caps() {
    let scope: Vec<String> = (0..8).map(|i| format!("src/w{i}.rs")).collect();
    let mut big: Vec<&str> = scope.iter().map(String::as_str).collect();
    big.push("src/lib.rs");
    let spec = json!({"spec": [spec_fn("alpha", Some("src/w0.rs"), "wire")]});
    let p = plan(vec![
        with(task("wire", &big, &[]), "interfaces", spec.clone()),
        task("x", &["src/x.rs"], &[]),
    ]);
    let hit = codes(&p, LintCode::ScaffoldTooBig);
    assert_eq!(hit.len(), 1, "9 scope entries: {hit:?}");
    assert_eq!(hit[0].keys, vec!["wire"]);

    let criteria: Vec<Value> = (0..7)
        .map(|i| json!({"id": format!("c{i}"), "text": "ok", "test": "cargo test"}))
        .collect();
    let p = plan(vec![
        with(
            with(
                task("wire", &["src/lib.rs", "src/w0.rs"], &[]),
                "interfaces",
                spec.clone(),
            ),
            "criteria",
            json!(criteria),
        ),
        task("x", &["src/x.rs"], &[]),
    ]);
    assert_eq!(codes(&p, LintCode::ScaffoldTooBig).len(), 1, "7 criteria");

    let p = plan(vec![
        with(task("wire", &big[1..], &[]), "interfaces", spec),
        task("x", &["src/x.rs"], &[]),
    ]);
    assert!(
        codes(&p, LintCode::ScaffoldTooBig).is_empty(),
        "8 entries is fine"
    );
}

#[test]
fn foundation_chain_is_an_error_and_repair_folds_it() {
    let spec = json!({"spec": [spec_fn("alpha", Some("src/a.rs"), "a")]});
    let p = plan(vec![
        with(task("a", &["src/a.rs"], &[]), "interfaces", spec.clone()),
        task("b", &["src/b.rs"], &["a"]),
        task("c", &["src/c.rs"], &["b"]),
    ]);
    let hit = codes(&p, LintCode::FoundationChain);
    assert_eq!(hit.len(), 1, "{hit:?}");
    assert_eq!(hit[0].keys, vec!["a", "b", "c"]);
    assert_eq!(hit[0].severity, Severity::Error);

    let r = repaired(&p);
    assert_eq!(r.tasks.len(), 1);
    assert_eq!(
        r.tasks[0].write_scope,
        vec!["src/a.rs", "src/b.rs", "src/c.rs"]
    );
    assert!(codes(&r, LintCode::FoundationChain).is_empty());

    // Over the caps the chain is kept (and still reported).
    let wide: Vec<String> = (0..7).map(|i| format!("src/a{i}.rs")).collect();
    let wide: Vec<&str> = wide.iter().map(String::as_str).collect();
    let p = plan(vec![
        with(
            task("a", &wide, &[]),
            "interfaces",
            json!({"spec": [spec_fn("alpha", Some("src/a0.rs"), "a")]}),
        ),
        task("b", &["src/b.rs"], &["a"]),
        task("c", &["src/c.rs"], &["b"]),
    ]);
    let r = repaired(&p);
    assert_eq!(r.tasks.len(), 3);
    assert_eq!(codes(&r, LintCode::FoundationChain).len(), 1);

    // Outside scaffold mode a chain is just a plan.
    let p = plan(vec![
        task("a", &["src/a.rs"], &[]),
        task("b", &["src/b.rs"], &["a"]),
    ]);
    assert!(codes(&p, LintCode::FoundationChain).is_empty());
    assert_eq!(repaired(&p).tasks.len(), 2);
}

#[test]
fn high_fanout_helper_warns() {
    let spec = json!({"spec": [spec_fn("alpha", Some("src/h.rs"), "h")]});
    let p = plan(vec![
        with(task("h", &["src/h.rs"], &[]), "interfaces", spec),
        task("x", &["src/x.rs"], &["h"]),
        task("y", &["src/y.rs"], &["h"]),
        task("z", &["src/z.rs"], &["h"]),
        task("q", &["src/q.rs"], &[]),
    ]);
    let hit = codes(&p, LintCode::HighFanoutHelper);
    assert_eq!(hit.len(), 1, "3 of 5 is 60%: {hit:?}");
    assert_eq!(hit[0].keys, vec!["h"]);
    assert_eq!(hit[0].severity, Severity::Warn);

    let mut tasks = vec![
        with(
            task("h", &["src/h.rs"], &[]),
            "interfaces",
            json!({"spec": [spec_fn("alpha", Some("src/h.rs"), "h")]}),
        ),
        task("x", &["src/x.rs"], &["h"]),
        task("y", &["src/y.rs"], &["h"]),
        task("z", &["src/z.rs"], &["h"]),
    ];
    tasks.push(task("q", &["src/q.rs"], &[]));
    tasks.push(task("r", &["src/r.rs"], &[]));
    assert!(
        codes(&plan(tasks), LintCode::HighFanoutHelper).is_empty(),
        "3 of 6 is under 60%"
    );
}

/// A producer `p` with a `parse` stub, an unrelated `q` (so `c` is no foundation chain) and a
/// consumer `c` depending on `p`.
fn consumer_plan(needs: Option<&str>, test: &str) -> PlanFile {
    let mut ifaces = json!({"consumes": [PARSE]});
    if let Some(n) = needs {
        ifaces["needs"] = json!({ PARSE: n });
    }
    plan(vec![
        with(
            task("p", &["src/p.rs"], &[]),
            "interfaces",
            json!({"produces": [PARSE], "spec": [spec_fn("parse", Some("src/p.rs"), "p")]}),
        ),
        task("q", &["src/q.rs"], &[]),
        with(
            with(task("c", &["src/c.rs"], &["p"]), "interfaces", ifaces),
            "criteria",
            json!([{"id": "c1", "text": "reads input", "test": test}]),
        ),
    ])
}

#[test]
fn a_compile_consume_is_unblocked_by_the_scaffold_and_repair_keeps_the_edge() {
    for needs in [None, Some("compile")] {
        let p = consumer_plan(needs, "cargo test -p x --test c_cases");
        let mut r = p.clone();
        repair(&mut r, false);
        assert_eq!(deps(&r, "c"), vec!["p"], "{needs:?}");
        assert_eq!(compile_only_edges(&p, false), vec![(2, 0)], "{needs:?}");
        assert!(codes(&p, LintCode::BehaviorDepMissing).is_empty());
        assert!(codes(&p, LintCode::FakeEdge).is_empty());
    }
    let p = consumer_plan(Some("behavior"), "cargo test -p x --test c_cases");
    assert!(compile_only_edges(&p, false).is_empty());
}

#[test]
fn a_consume_the_scaffold_writes_no_item_for_keeps_the_edge() {
    let p = consumer_plan(None, "cargo test -p x --test c_cases");
    for (field, value) in [
        ("sig", Value::Null),
        ("implementer", Value::Null),
        ("at", json!("src/p.py")),
        ("name", json!("other")),
        ("kind", json!("cliCommand")),
    ] {
        let mut q = p.clone();
        let spec = &mut q.tasks[0].extra.get_mut("interfaces").unwrap()["spec"][0];
        spec[field] = value;
        if field == "name" {
            spec["sig"] = json!("fn other()");
        }
        assert!(compile_only_edges(&q, false).is_empty(), "{field}");
    }
}

#[test]
fn criterion_calling_a_producer_stub_warns_and_keeps_the_edge() {
    for needs in [None, Some("compile")] {
        let p = consumer_plan(needs, "cargo test -p x parse");
        let hit = codes(&p, LintCode::BehaviorDepMissing);
        assert_eq!(hit.len(), 1, "{needs:?}: {hit:?}");
        assert_eq!(hit[0].severity, Severity::Warn);
        assert_eq!(hit[0].keys, vec!["c", "p"]);
        let r = repaired(&p);
        assert_eq!(deps(&r, "c"), vec!["p"]);
    }
    // Marked `needs: behavior`: no warning, edge kept.
    let p = consumer_plan(Some("behavior"), "cargo test -p x parse");
    assert!(codes(&p, LintCode::BehaviorDepMissing).is_empty());
    assert_eq!(deps(&repaired(&p), "c"), vec!["p"]);
}

#[test]
fn repair_fills_a_missing_at_from_the_first_rust_scope_entry() {
    let p = plan(vec![with(
        task(
            "a",
            &["docs/a.md", "src/x/**", "src/x/a.rs", "src/x/b.rs"],
            &[],
        ),
        "interfaces",
        json!({"spec": [spec_fn("alpha", None, "a"), {"kind": "type", "name": "Beta"}]}),
    )]);
    let r = repaired(&p);
    let spec = r.tasks[0].interface_spec();
    assert_eq!(spec[0].at.as_deref(), Some("src/x/a.rs"));
    assert_eq!(spec[1].at.as_deref(), Some("src/x/a.rs"));
}

#[test]
fn repair_folds_a_tests_only_task_into_its_dependency() {
    let p = plan(vec![
        with(
            task("core", &["src/core.rs"], &[]),
            "interfaces",
            json!({"spec": [spec_fn("alpha", Some("src/core.rs"), "core")]}),
        ),
        task("core-tests", &["tests/core.rs"], &["core"]),
        task("other", &["src/other.rs"], &[]),
    ]);
    let r = repaired(&p);
    let keys: Vec<&str> = r.tasks.iter().map(|t| t.key.as_str()).collect();
    assert_eq!(keys, vec!["core", "other"]);
    assert_eq!(r.tasks[0].write_scope, vec!["src/core.rs", "tests/core.rs"]);
    // The spec survives the fold.
    assert_eq!(r.tasks[0].interface_spec().len(), 1);
}

#[test]
fn scopes_a_background_worker_may_not_edit_are_warned() {
    let hit = |scope: &[&str], files: &[&str]| {
        let files: Vec<String> = files.iter().map(|f| (*f).to_owned()).collect();
        let ctx = LintContext {
            files: Some(&files),
            ..LintContext::default()
        };
        let lints: Vec<_> = lint_plan(&plan(vec![task("a", scope, &[])]), &ctx)
            .into_iter()
            .filter(|l| l.code == LintCode::WorkerProtected)
            .collect();
        assert!(lints.iter().all(|l| l.severity == Severity::Warn));
        lints.len()
    };
    let skill = "plugins/x/skills/plan/SKILL.md";
    for scope in [
        skill,
        "plugins/*/skills/plan/SKILL.md",
        ".claude/settings.json",
        ".cargo/**",
        "web/.npmrc",
        ".config/git/ignore",
    ] {
        assert_eq!(hit(&["src/a.rs", scope], &[]), 1, "{scope}");
    }
    assert_eq!(hit(&[skill, ".mcp.json"], &[]), 1, "one warning per task");
    for scope in [
        "src/a.rs",
        ".github/workflows/ci.yml",
        "plugins/x/agents/searcher.md",
        ".claude/agent-memory/a.md",
        ".config/app.toml",
    ] {
        assert_eq!(hit(&[scope], &[]), 0, "{scope}");
    }
    // A glob counts only when every file it has is protected.
    assert_eq!(hit(&["plugins/x/skills/**"], &[skill]), 1);
    assert_eq!(hit(&["plugins/**"], &[skill, "plugins/x/a.md"]), 0);
}

/// `check` consumes what `rules` produces; `spec_at` puts a stub of it in that file.
fn producer_plan(deps: &[&str], needs: &str, spec_at: Option<&str>) -> PlanFile {
    let mut rules = json!({"consumes": [], "produces": ["def ok(s: str) -> bool"]});
    if let Some(at) = spec_at {
        rules["spec"] = json!([{"kind": "fn", "name": "ok", "at": at,
            "sig": "def ok(s: str) -> bool", "implementer": "rules"}]);
    }
    plan(vec![
        with(
            task("check", &["src/check.py"], deps),
            "interfaces",
            json!({"consumes": ["def ok(s: str)  -> bool"], "produces": [],
                "needs": {"def ok(s: str)  -> bool": needs}}),
        ),
        with(task("rules", &["src/rules.py"], &[]), "interfaces", rules),
        // Shares the first wave, so the two above are no foundation chain to fold.
        task("docs", &["docs/**"], &[]),
    ])
}

#[test]
fn repair_adds_the_dependency_on_a_consumed_signatures_only_producer() {
    for (needs, at) in [
        ("compile", None),
        ("behavior", None),
        ("compile", Some("src/rules.py")),
        ("behavior", Some("src/rules.rs")),
    ] {
        let p = producer_plan(&[], needs, at);
        assert_eq!(codes(&p, LintCode::InterfaceMismatch).len(), 1);
        let r = repaired(&p);
        assert_eq!(deps(&r, "check"), vec!["rules"], "{needs} {at:?}");
        assert!(codes(&r, LintCode::InterfaceMismatch).is_empty());
    }
}

#[test]
fn repair_adds_no_producer_edge_that_is_ambiguous_or_cyclic() {
    // Two producers: the plan does not say which one is meant.
    let mut two = producer_plan(&[], "behavior", None);
    let mut other = two.tasks[1].clone();
    other.key = "other".into();
    other.write_scope = vec!["src/other.py".into()];
    two.tasks.push(other);
    assert!(deps(&repaired(&two), "check").is_empty());
    // The producer already waits for the consumer.
    let mut cyclic = producer_plan(&[], "behavior", None);
    cyclic.tasks[1].depends_on_keys = vec!["check".into()];
    assert!(deps(&repaired(&cyclic), "check").is_empty());
}

#[test]
fn only_a_rust_or_go_stub_replaces_a_compile_edge() {
    let py = producer_plan(&["rules"], "compile", Some("src/rules.py"));
    assert!(compile_only_edges(&py, false).is_empty());
    let rs = producer_plan(&["rules"], "compile", Some("src/rules.rs"));
    assert_eq!(compile_only_edges(&rs, false).len(), 1);
    assert_eq!(deps(&repaired(&rs), "check"), vec!["rules"]);
}
