use std::collections::BTreeMap;

use insta::assert_snapshot;
use proptest::prelude::*;
use serde_json::{Value, json};
use thrust_core::plan::{PlanFile, parse_plan_file};
use thrust_core::scaffold::ops::apply;
use thrust_core::scaffold::rust::generate;
use thrust_core::scaffold::{FileOp, OpKind, RepoView, ScaffoldPlan};

fn plan(tasks: Vec<Value>) -> PlanFile {
    parse_plan_file(&json!({ "tasks": tasks }).to_string()).expect("plan parses")
}

fn task(key: &str, spec: Value, criteria: Value) -> Value {
    json!({
        "key": key, "title": key, "acceptance": "done",
        "writeScope": [format!("crates/demo/src/{key}.rs")], "dependsOnKeys": [], "workflowId": "w",
        "interfaces": {"spec": spec},
        "criteria": criteria
    })
}

fn tree(files: &[(&str, &str)]) -> BTreeMap<String, String> {
    files
        .iter()
        .map(|(p, t)| (p.to_string(), t.to_string()))
        .collect()
}

fn run(plan: &PlanFile, tree: &BTreeMap<String, String>) -> ScaffoldPlan {
    let repo = RepoView {
        files: tree.keys().cloned().collect(),
    };
    generate(plan, &repo, &|p: &str| tree.get(p).cloned()).expect("generates")
}

fn show(ops: &[FileOp]) -> String {
    let mut s = String::new();
    for op in ops {
        s.push_str(&format!(
            "== {:?} {} ({:?}, owner {})\n{}\n",
            op.kind,
            op.path,
            op.role,
            op.owner.as_deref().unwrap_or("-"),
            op.content
        ));
    }
    s
}

fn demo_tree() -> BTreeMap<String, String> {
    tree(&[
        (
            "crates/demo/Cargo.toml",
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
        ),
        (
            "crates/demo/src/lib.rs",
            "//! Demo.\n\npub mod a;\npub mod b;\n\npub use a::A;\n",
        ),
        ("crates/demo/src/a.rs", "pub struct A;\n"),
        ("crates/demo/src/b.rs", "\n"),
    ])
}

#[test]
fn fn_spec_at_a_new_file_is_a_stub_and_a_mod_line() {
    let p = plan(vec![task(
        "router",
        json!([{
            "kind": "fn", "name": "route", "at": "crates/demo/src/route.rs",
            "sig": "pub fn route(input: &Input<'_>, mut n: u32) -> Result<Report, Error>",
            "implementer": "router"
        }]),
        json!([]),
    )]);
    let t = demo_tree();
    let out = run(&p, &t);
    assert_eq!(out.ops.len(), 2);
    assert!(out.frozen.is_empty());
    assert_snapshot!(show(&out.ops));
    let after = apply(&t, &out.ops);
    assert_snapshot!("fn_spec_lib_after", after["crates/demo/src/lib.rs"].clone());
}

#[test]
fn binary_crate_stubs_allow_dead_code_and_private_mods() {
    let mut t = tree(&[
        ("crates/tool/Cargo.toml", "[package]\nname = \"tool\"\n"),
        ("crates/tool/src/main.rs", "mod cli;\n\nfn main() {}\n"),
        ("crates/tool/src/cli.rs", "\n"),
    ]);
    let p = plan(vec![task(
        "t",
        json!([
            {"kind": "fn", "name": "go", "at": "crates/tool/src/run/go.rs",
             "sig": "pub fn go(x: u8)", "implementer": "t"},
            {"kind": "type", "name": "Cfg", "at": "crates/tool/src/cfg.rs",
             "sig": "pub struct Cfg", "fields": [{"name": "n", "ty": "u8"}]}
        ]),
        json!([]),
    )]);
    let out = run(&p, &t);
    assert_snapshot!(show(&out.ops));
    assert_eq!(out.frozen, vec!["crates/tool/src/cfg.rs".to_string()]);
    t = apply(&t, &out.ops);
    assert_eq!(apply(&t, &out.ops), t);
}

#[test]
fn a_type_given_with_its_body_is_written_once_as_given() {
    let p = plan(vec![task(
        "t",
        json!([
            {"kind": "type", "name": "P", "at": "crates/demo/src/types.rs",
             "sig": "pub struct P { pub x: f32 }"},
            {"kind": "type", "name": "E", "at": "crates/demo/src/types.rs",
             "sig": "pub enum E { A, B { n: u8 } }"},
            {"kind": "type", "name": "T", "at": "crates/demo/src/types.rs",
             "sig": "pub struct T(pub u8);"}
        ]),
        json!([]),
    )]);
    let t = demo_tree();
    let after = apply(&t, &run(&p, &t).ops);
    let text = &after["crates/demo/src/types.rs"];
    for item in [
        "pub struct P { pub x: f32 }\n",
        "pub enum E { A, B { n: u8 } }\n",
        "pub struct T(pub u8);\n",
    ] {
        assert_eq!(text.matches(item).count(), 1, "{item} in {text}");
    }
    assert!(!text.contains("} {"), "{text}");
}

#[test]
fn criterion_test_is_one_ignored_placeholder() {
    let p = plan(vec![task(
        "router",
        json!([]),
        json!([
            {"id": "c1", "text": "routes", "test": "cargo test -p demo --test route_cases routes_once"},
            {"id": "c2", "text": "again", "test": "cargo test -p demo --test route_cases routes_once"},
            {"id": "c3", "text": "whole file", "test": "cargo test -p demo --test route_cases"},
            {"id": "c4", "text": "manual", "test": null}
        ]),
    )]);
    let out = run(&p, &demo_tree());
    assert_eq!(out.ops.len(), 1);
    let op = &out.ops[0];
    assert_eq!(op.kind, OpKind::Create);
    assert_eq!(op.path, "crates/demo/tests/route_cases.rs");
    assert_eq!(
        op.content,
        "#[test]\n#[ignore = \"thrust-scaffold:router:c1\"]\nfn routes_once() {}\n"
    );
}

#[test]
fn placeholder_in_an_existing_test_file_is_appended() {
    let mut t = demo_tree();
    t.insert(
        "crates/demo/tests/route_cases.rs".into(),
        "#[test]\nfn old() {}\n".into(),
    );
    let p = plan(vec![task(
        "router",
        json!([]),
        json!([
            {"id": "c1", "text": "x", "test": "cargo test -p demo --test route_cases old"},
            {"id": "c2", "text": "y", "test": "cargo test -p demo --test route_cases fresh"}
        ]),
    )]);
    let out = run(&p, &t);
    assert_eq!(out.ops.len(), 1);
    assert_eq!(out.ops[0].kind, OpKind::Append);
    let after = apply(&t, &out.ops);
    assert_eq!(
        after["crates/demo/tests/route_cases.rs"],
        "#[test]\nfn old() {}\n\n#[test]\n#[ignore = \"thrust-scaffold:router:c2\"]\nfn fresh() {}\n"
    );
}

const PATHS: [&str; 8] = [
    "crates/demo/src/a.rs",
    "crates/demo/src/b.rs",
    "crates/demo/src/c.rs",
    "crates/demo/src/nest/d.rs",
    "crates/demo/src/nest/mod.rs",
    "crates/demo/src/x/y/z.rs",
    "crates/tool/src/q.rs",
    "crates/tool/src/bin/r.rs",
];

fn arb_case() -> impl Strategy<Value = (BTreeMap<String, String>, PlanFile)> {
    let files = proptest::collection::vec(any::<bool>(), PATHS.len());
    let has_lib = any::<bool>();
    let specs = proptest::collection::vec((0..PATHS.len(), 0..4usize, 0..3usize), 0..6);
    let tests = proptest::collection::vec((0..3usize, 0..3usize, any::<bool>()), 0..5);
    (files, has_lib, specs, tests).prop_map(|(files, has_lib, specs, tests)| {
        let mut t = tree(&[
            ("crates/demo/Cargo.toml", "[package]\nname = \"demo\"\n"),
            ("crates/tool/Cargo.toml", "[package]\nname = \"tool\"\n"),
            ("crates/tool/src/main.rs", "fn main() {}\n"),
            ("crates/demo/tests/t0.rs", "#[test]\nfn n0() {}\n"),
        ]);
        if has_lib {
            t.insert(
                "crates/demo/src/lib.rs".into(),
                "pub(crate) mod a;\n\n#[cfg(test)]\nmod tests;\n".into(),
            );
        }
        for (i, on) in files.iter().enumerate() {
            if *on {
                t.insert(PATHS[i].into(), "pub fn f0() {}\n".into());
            }
        }
        let names = ["f0", "f1", "Thing", "Shape"];
        let keys = ["k0", "k1", "k2"];
        let mut tasks: Vec<Value> = keys.iter().map(|k| task(k, json!([]), json!([]))).collect();
        for (n, (p, kind, who)) in specs.into_iter().enumerate() {
            let name = names[kind];
            let spec = match kind {
                0 | 1 => json!({"kind": "fn", "name": name, "at": PATHS[p],
                    "sig": format!("pub fn {name}(a: u8, b: &str) -> u8"), "implementer": keys[who]}),
                2 => json!({"kind": "type", "name": name, "at": PATHS[p],
                    "fields": [{"name": "v", "ty": "u8"}]}),
                _ => json!({"kind": "trait", "name": name, "at": PATHS[p],
                    "sig": format!("pub trait {name}: Send")}),
            };
            tasks[n % 3]["interfaces"]["spec"]
                .as_array_mut()
                .unwrap()
                .push(spec);
        }
        for (i, (file, name, krate)) in tests.into_iter().enumerate() {
            let krate = if krate { "demo" } else { "tool" };
            tasks[i % 3]["criteria"].as_array_mut().unwrap().push(json!({
                "id": format!("c{i}"), "text": "x",
                "test": format!("cargo test -p {krate} --test t{file} n{name}")
            }));
        }
        (t, plan(tasks))
    })
}

proptest! {
    #[test]
    fn applying_twice_equals_applying_once((t, p) in arb_case()) {
        let out = run(&p, &t);
        for op in &out.ops {
            prop_assert!(!op.path.ends_with("Cargo.toml"));
            if t.contains_key(&op.path) {
                prop_assert_eq!(op.kind, OpKind::Append, "whole-file write to {}", op.path);
            }
        }
        let once = apply(&t, &out.ops);
        let twice = apply(&once, &out.ops);
        prop_assert_eq!(&once, &twice);
        // Generating again over the result adds nothing.
        let again = run(&p, &once);
        prop_assert_eq!(apply(&once, &again.ops), once);
    }
}
