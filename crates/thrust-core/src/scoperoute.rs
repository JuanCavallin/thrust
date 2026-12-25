//! Scope requests: where a worker's request to write a path outside its scope goes, from who
//! owns the path, what kind of change it is and what kind of file. Pure.
//!
//! Cheapest first: L1 a mechanical change; L2 an additive edit to an unowned or landed file that
//! is neither contract nor hot, or a linked test file, or an edit to such a file whose owners all
//! wait on the asker; L3 an additive overlap with a pending task; L4 an overlap with a running
//! task, a modifying change to another task's file (or a duplicate, which the caller knows
//! about); L5 a breaking or one-way change.

use serde::{Deserialize, Serialize};

/// Who holds the path now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind", content = "taskId")]
pub enum Owner {
    /// No task's scope names it.
    Nobody,
    /// Only tasks that already landed.
    Landed,
    /// A task not started yet (its id).
    Pending(String),
    /// Only tasks not started yet that wait on the asker, directly or not (the id of one). None of
    /// them can write it before the asker lands.
    Waiting(String),
    /// A task being worked now (its id).
    Running(String),
}

/// What the requested change does to the path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangeKind {
    /// Formatting, an import, a rename the compiler forces.
    Mechanical,
    /// New items only; nothing existing changes.
    Additive,
    /// Existing behavior changes.
    Modifying,
    /// Existing callers break.
    Breaking,
}

/// What kind of file the path is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileClass {
    /// A module list or registration (`mod x;`, an index file).
    Wiring,
    Test,
    /// A contract file other tasks build on.
    Contract,
    /// A shared manifest or lockfile.
    Hot,
    Normal,
}

/// How far a request goes, lowest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Level {
    /// Granted on the spot: a mechanical change.
    L1Mechanical,
    /// Granted, recorded for the planner.
    L2Granted,
    /// Deferred to the owner, applied after it lands.
    L3Deferred,
    /// The planner decides.
    L4Planner,
    /// A decision for a person.
    L5Decision,
}

/// Where a request about a path held by `owner`, of `kind`, on a file of `class` goes.
///
/// `class` is [`FileClass::Test`] only for a file linked to the requesting task's in-scope
/// sources (see [`test_linked`]); an unlinked test file is [`FileClass::Normal`]. A pending,
/// waiting or running owner with no task id is an error.
pub fn route(owner: &Owner, kind: ChangeKind, class: FileClass) -> Result<Level, String> {
    if let Owner::Pending(id) | Owner::Waiting(id) | Owner::Running(id) = owner
        && id.trim().is_empty()
    {
        return Err("a pending, waiting or running owner needs a task id".to_owned());
    }
    let open = matches!(owner, Owner::Nobody | Owner::Landed);
    let shared = matches!(class, FileClass::Contract | FileClass::Hot);
    Ok(match (kind, owner) {
        (ChangeKind::Mechanical, _) => Level::L1Mechanical,
        (ChangeKind::Breaking, _) => Level::L5Decision,
        (_, Owner::Running(_)) => Level::L4Planner,
        (_, Owner::Waiting(_)) if !shared => Level::L2Granted,
        (ChangeKind::Additive, Owner::Pending(_) | Owner::Waiting(_)) => Level::L3Deferred,
        (ChangeKind::Additive, _) if open && !shared => Level::L2Granted,
        (ChangeKind::Modifying, _) if open && class == FileClass::Test => Level::L2Granted,
        _ => Level::L4Planner,
    })
}

/// The test segments of a path (`tests/`, `__tests__/`, ...), as `planlint::is_test_path` knows
/// them.
const TEST_DIRS: [&str; 7] = [
    "tests",
    "test",
    "__tests__",
    "__mocks__",
    "testdata",
    "fixtures",
    "e2e",
];

/// A file name without its extension and test affixes: `test_foo.py`, `foo_test.go`,
/// `foo.test.ts` and `foo.spec.ts` are all `foo`.
fn stem(name: &str) -> &str {
    let base = name.split('.').next().unwrap_or(name);
    base.strip_prefix("test_")
        .or_else(|| base.strip_suffix("_test"))
        .unwrap_or(base)
}

/// Whether the test file `test` is linked to a source the task's `scope` writes: it sits under
/// the same package root as a scope entry (`crates/x/tests/a.rs` for `crates/x/src/**`), or its
/// stem names a scope file (`tests/parser_test.go` for `src/parser.go`).
pub fn test_linked(test: &str, scope: &[String]) -> bool {
    let segs: Vec<&str> = test.split('/').collect();
    let Some(at) = segs.iter().position(|s| TEST_DIRS.contains(s)) else {
        let name = segs.last().copied().unwrap_or_default();
        return stem_linked(name, scope);
    };
    let root = segs[..at].join("/");
    let under_root = |g: &str| {
        if root.is_empty() {
            return !g.contains('/') || g.starts_with("src/");
        }
        g.strip_prefix(root.as_str())
            .is_some_and(|rest| rest.starts_with('/'))
    };
    scope.iter().any(|g| under_root(g)) || stem_linked(segs.last().copied().unwrap_or(""), scope)
}

fn stem_linked(name: &str, scope: &[String]) -> bool {
    let want = stem(name);
    !want.is_empty()
        && scope.iter().any(|g| {
            let segs: Vec<&str> = g.split('/').collect();
            let last = segs.last().copied().unwrap_or(g);
            // A source file, not another test that happens to share the name.
            let source = !segs.iter().any(|s| TEST_DIRS.contains(s))
                && stem(last) == last.split('.').next().unwrap_or(last);
            source && !last.contains(['*', '?', '[', '{']) && stem(last) == want
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn route_is_cheapest_first() {
        use ChangeKind::*;
        use FileClass::*;
        use Level::*;
        let p = Owner::Pending("t_p".into());
        let w = Owner::Waiting("t_w".into());
        let r = Owner::Running("t_r".into());
        let cases = [
            (Owner::Nobody, Mechanical, Contract, L1Mechanical),
            (r.clone(), Mechanical, Normal, L1Mechanical),
            (Owner::Nobody, Additive, Normal, L2Granted),
            (Owner::Landed, Additive, Wiring, L2Granted),
            (Owner::Landed, Modifying, Test, L2Granted),
            (Owner::Nobody, Additive, Contract, L4Planner),
            (Owner::Nobody, Additive, Hot, L4Planner),
            (Owner::Landed, Modifying, Normal, L4Planner),
            (p.clone(), Additive, Normal, L3Deferred),
            (p.clone(), Modifying, Test, L4Planner),
            (w.clone(), Additive, Normal, L2Granted),
            (w.clone(), Modifying, Normal, L2Granted),
            (w.clone(), Additive, Contract, L3Deferred),
            (w.clone(), Modifying, Contract, L4Planner),
            (w.clone(), Modifying, Hot, L4Planner),
            (w, Breaking, Normal, L5Decision),
            (r.clone(), Additive, Test, L4Planner),
            (Owner::Nobody, Breaking, Test, L5Decision),
            (r, Breaking, Normal, L5Decision),
        ];
        for (owner, kind, class, want) in cases {
            assert_eq!(
                route(&owner, kind, class),
                Ok(want),
                "{owner:?} {kind:?} {class:?}"
            );
        }
        assert!(route(&Owner::Pending(" ".into()), Additive, Normal).is_err());
        assert!(route(&Owner::Waiting(" ".into()), Additive, Normal).is_err());
    }

    #[test]
    fn tests_link_by_package_root_or_stem() {
        let scope = s(&["crates/thrust/src/gate/**", "pkg/parser.go"]);
        assert!(test_linked("crates/thrust/tests/gate.rs", &scope));
        assert!(test_linked("pkg/parser_test.go", &scope));
        assert!(test_linked("tests/test_parser.py", &scope));
        assert!(!test_linked("crates/other/tests/x.rs", &scope));
        assert!(!test_linked("crates/thrust-core/tests/x.rs", &scope));
        assert!(test_linked("tests/x.rs", &s(&["src/**"])));
        // Another test file with the same name is not a source.
        assert!(!test_linked(
            "crates/w/tests/it.rs",
            &s(&["crates/x/tests/it.rs"])
        ));
        assert!(!test_linked("pkg/a_test.go", &s(&["other/a_test.go"])));
    }
}
