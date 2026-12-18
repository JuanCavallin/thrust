//! Tests that route or admit work must pin the machine (dogfood finding 15): `plan route` and
//! `plan apply` cap workers at the runner's memory admission, `thrust run` admits sessions by it,
//! and an unpinned test passes or fails with whatever the host has free. A test file that
//! routes or admits has to say how it pins the machine (`THRUST_TEST_MEM`, an in-process
//! `Machine`, or `common/machine.rs`), or be listed here with the reason it needs none.

use std::path::Path;

/// Files that name a routing or admitting command without running one.
const EXEMPT: &[(&str, &str)] = &[
    ("test_hygiene.rs", "this file"),
    ("mcp.rs", "lists the tool names, calls none"),
    ("db_safety.rs", "`plan apply` appears only with --help"),
];

/// What a file does that reads the host's memory.
const ROUTES: &[&str] = &[
    "\"plan\",\"apply\"",
    "\"plan\",\"route\"",
    "\"plan_route\"",
    "\"plan_apply\"",
    ".arg(\"run\")",
    "RunOptions::new(",
];

/// What pins it.
const PINS: &[&str] = &[
    "THRUST_TEST_MEM",
    "pin_machine(",
    "Machine{",
    ".machine=",
    "o.machine",
];

fn squeezed(s: &str) -> String {
    s.split_whitespace().collect()
}

#[test]
fn tests_that_route_or_admit_pin_the_machine() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut unpinned = Vec::new();
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "rs") {
            continue;
        }
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if EXEMPT.iter().any(|(f, _)| *f == name) {
            continue;
        }
        let text = squeezed(&std::fs::read_to_string(&path).unwrap());
        let routes: Vec<&&str> = ROUTES.iter().filter(|r| text.contains(**r)).collect();
        if !routes.is_empty() && !PINS.iter().any(|p| text.contains(p)) {
            unpinned.push(format!("{name} (uses {routes:?})"));
        }
    }
    assert!(
        unpinned.is_empty(),
        "these tests route or admit work without pinning THRUST_TEST_MEM (use \
         common/machine.rs `pin_machine`):\n{}",
        unpinned.join("\n")
    );
}

#[test]
fn the_check_sees_a_routing_test_without_a_pin() {
    // The scan itself: an unpinned routing command is found, a pinned one is not.
    let bad = squeezed("run(&[\"plan\", \"apply\", &file]);");
    assert!(ROUTES.iter().any(|r| bad.contains(r)));
    assert!(!PINS.iter().any(|p| bad.contains(p)));
    let good = squeezed("pin_machine(&mut c); run(&[\"plan\", \"route\", &f]);");
    assert!(PINS.iter().any(|p| good.contains(p)));
}
