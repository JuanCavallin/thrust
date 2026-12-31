use serde_json::json;
use thrust_core::plan::{PlanFile, parse_plan_file};
use thrust_core::scaffold::sig::{SigKind, parse_sig};
use thrust_core::scaffold::spec::check_spec;

fn plan(tasks: serde_json::Value) -> PlanFile {
    parse_plan_file(&tasks.to_string()).expect("plan parses")
}

fn task(key: &str, spec: serde_json::Value) -> serde_json::Value {
    json!({
        "key": key, "title": key, "acceptance": "done",
        "writeScope": [format!("src/{key}.rs")], "dependsOnKeys": [], "workflowId": "w",
        "interfaces": {"spec": spec}
    })
}

#[test]
fn parses_a_fn() {
    let s =
        parse_sig("pub fn route(input: &RouteInput<'_>) -> Result<RouteReport, SimError>").unwrap();
    assert_eq!(s.kind, SigKind::Fn);
    assert_eq!(s.name, "route");
    assert_eq!(s.params.len(), 1);
    assert_eq!(s.params[0], ("input".into(), "&RouteInput<'_>".into()));
    assert_eq!(s.ret.as_deref(), Some("Result<RouteReport, SimError>"));
}

#[test]
fn parses_other_items() {
    assert_eq!(
        parse_sig("pub struct Foo<T>").unwrap().kind,
        SigKind::Struct
    );
    assert_eq!(parse_sig("pub enum E;").unwrap().kind, SigKind::Enum);
    assert_eq!(parse_sig("pub trait T: Send").unwrap().kind, SigKind::Trait);
    assert_eq!(
        parse_sig("pub type A = Vec<u8>").unwrap().kind,
        SigKind::Type
    );
    let f = parse_sig("pub fn f(&self, a: [u8; 4], b: (i32, i32),) -> u8").unwrap();
    assert_eq!(f.params.len(), 3);
}

#[test]
fn parses_struct_and_enum_bodies() {
    for good in [
        "pub struct P { pub x: f32, pub cb: fn(u8) -> u8 }",
        "pub struct Q<T> where T: Copy { pub x: [T; 4], pub m: Vec<(u8, T)> }",
        "pub struct Unit {}",
        "pub enum E { A, B { n: u8 }, C(u8, Vec<u8>) }",
        "pub struct T(pub u8, pub [u8; 2]);",
    ] {
        let s = parse_sig(good).unwrap_or_else(|e| panic!("{good}: {e}"));
        assert!(s.has_body, "{good}");
    }
    assert!(!parse_sig("pub struct S").unwrap().has_body);
    assert!(!parse_sig("pub fn f(a: u8)").unwrap().has_body);
    for bad in [
        "pub fn f() { 1 }",
        "pub trait T { fn a(); }",
        "pub struct S { x: u8 } fn g() {}",
        "pub struct S { x: u8 } pub struct R { y: u8 }",
        "pub struct S { x: u8; }",
        "pub struct S { x: { u8 } }",
        "pub enum E { A { n: { u8 } } }",
        "pub struct S { x: u8",
    ] {
        assert!(parse_sig(bad).is_err(), "{bad}");
    }
}

#[test]
fn reports_fields_given_twice() {
    let p = plan(json!([task(
        "a",
        json!([{"kind": "type", "name": "S", "at": "src/a.rs", "sig": "pub struct S { pub x: u8 }",
                "fields": [{"name": "x", "ty": "u8"}]}])
    )]));
    let ps = check_spec(&p);
    assert_eq!(ps.len(), 1, "{ps:?}");
    assert_eq!(ps[0].path, "tasks[a].interfaces.spec[0].sig");
    assert!(ps[0].message.contains("not both"), "{ps:?}");
}

#[test]
fn rejects_bad_sigs() {
    for bad in [
        "pub fn f() { }",
        "pub fn f(a: (u8)",
        "pub fn f(); pub fn g()",
        "pub fn f() pub fn g()",
        "pub fn fn()",
        "pub struct match",
        "fn f()",
        "pub const X: u8",
        "",
    ] {
        assert!(parse_sig(bad).is_err(), "{bad}");
    }
    assert!(parse_sig(&format!("pub fn f({})", "a: u8,".repeat(400))).is_err());
}

#[test]
fn reports_double_implementer() {
    let p = plan(json!([
        task(
            "a",
            json!([{"kind": "fn", "name": "go", "at": "src/a.rs", "implementer": "a"}])
        ),
        task(
            "b",
            json!([{"kind": "fn", "name": "go", "at": "src/a.rs", "implementer": "b"}])
        ),
    ]));
    let ps = check_spec(&p);
    assert_eq!(ps.len(), 1, "{ps:?}");
    assert_eq!(ps[0].tasks, ["a", "b"]);
}

#[test]
fn reports_names_at_and_missing_implementer() {
    let p = plan(json!([task(
        "a",
        json!([
            {"kind": "fn", "name": "match", "implementer": "a"},
            {"kind": "fn", "name": "9x", "implementer": "a"},
            {"kind": "type", "name": "FooBar"},
            {"kind": "type", "name": "foo_bar"},
            {"kind": "fn", "name": "ok", "at": "../x.rs", "implementer": "a"},
            {"kind": "fn", "name": "ok2", "at": "src/x.py", "implementer": "a"},
            {"kind": "httpRoute", "name": "GET /x"},
        ])
    )]));
    let ps = check_spec(&p);
    let has = |s: &str| {
        ps.iter()
            .any(|p| p.path.contains(s) || p.message.contains(s))
    };
    assert!(has("spec[0].name"));
    assert!(has("spec[1].name"));
    assert!(has("snake_case"));
    assert!(has("spec[4].at"));
    assert!(has("spec[5].at"));
    assert!(has("spec[6].implementer"));
    assert_eq!(ps.len(), 6, "{ps:?}");
}
