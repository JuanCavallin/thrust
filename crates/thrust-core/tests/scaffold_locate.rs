use thrust_core::archmap::{FileFacts, Lang};
use thrust_core::scaffold::locate::{declaring_parent, unreachable_files};

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

fn facts(path: &str, imports: &[&str]) -> FileFacts {
    FileFacts {
        path: path.into(),
        lang: Lang::Rust,
        imports: s(imports),
        exports: vec![],
        is_test: false,
        loc: 1,
        complexity: 0,
    }
}

#[test]
fn parent_prefers_mod_rs_then_dir_rs_then_lib() {
    let f = s(&["crates/x/src/lib.rs", "crates/x/src/a/mod.rs"]);
    assert_eq!(
        declaring_parent(&f, "crates/x/src/a/b.rs").as_deref(),
        Some("crates/x/src/a/mod.rs")
    );
    let f = s(&["crates/x/src/lib.rs", "crates/x/src/a.rs"]);
    assert_eq!(
        declaring_parent(&f, "crates/x/src/a/b.rs").as_deref(),
        Some("crates/x/src/a.rs")
    );
    let f = s(&["crates/x/src/lib.rs"]);
    assert_eq!(
        declaring_parent(&f, "crates/x/src/a/b.rs").as_deref(),
        Some("crates/x/src/lib.rs")
    );
    let f = s(&["crates/x/src/main.rs"]);
    assert_eq!(
        declaring_parent(&f, "crates/x/src/c.rs").as_deref(),
        Some("crates/x/src/main.rs")
    );
}

#[test]
fn unreachable_lists_undeclared_files() {
    let files = vec![
        facts("crates/x/src/lib.rs", &["crates/x/src/a.rs"]),
        facts("crates/x/src/a.rs", &[]),
        facts("crates/x/src/orphan.rs", &[]),
    ];
    let created = s(&["crates/x/src/a.rs", "crates/x/src/orphan.rs"]);
    assert_eq!(
        unreachable_files(&files, &created),
        s(&["crates/x/src/orphan.rs"])
    );
}
