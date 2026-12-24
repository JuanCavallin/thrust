//! Repair keeps a dependency whether or not the scaffold stubs its items: a stubbed one comes
//! off the board only once the scaffold has landed.

use thrust_core::plan::{PlanFile, parse_plan_file};
use thrust_core::repair::repair;

/// `use-item` consumes `consume` from `add-item`, which produces `new_item` and stubs `other`.
fn plan(consume: &str) -> PlanFile {
    parse_plan_file(
        &serde_json::json!({
            "title": "t",
            "goal": "g",
            "tasks": [
                {"key": "add-item", "title": "Add", "acceptance": "a", "workflowId": "default",
                 "writeScope": ["crates/a/src/x.rs"], "dependsOnKeys": [],
                 "interfaces": {
                     "produces": ["fn new_item()"],
                     "spec": [{"kind": "fn", "name": "other", "at": "crates/a/src/x.rs",
                               "sig": "fn other()"}]}},
                {"key": "use-item", "title": "Use", "acceptance": "b", "workflowId": "default",
                 "writeScope": ["crates/a/src/y.rs"], "dependsOnKeys": ["add-item"],
                 "interfaces": {"consumes": [consume]}},
                {"key": "apart", "title": "Apart", "acceptance": "c", "workflowId": "default",
                 "writeScope": ["crates/a/src/z.rs"], "dependsOnKeys": []}
            ]
        })
        .to_string(),
    )
    .unwrap()
}

#[test]
fn keeps_a_dependency_on_an_item_without_a_stub() {
    let mut p = plan("fn new_item()");
    repair(&mut p, false);
    assert_eq!(p.tasks[1].depends_on_keys, ["add-item"]);
    assert!(p.tasks[2].depends_on_keys.is_empty());
}

#[test]
fn keeps_a_dependency_on_a_stubbed_item() {
    let mut p = plan("fn other()");
    repair(&mut p, false);
    assert_eq!(p.tasks[1].depends_on_keys, ["add-item"]);
}
