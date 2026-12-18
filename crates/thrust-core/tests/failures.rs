//! The failure ledger's rules: when a failure is known and when a resolution stops counting.

use std::collections::BTreeMap;

use thrust_core::failures::{
    FailureKind, KnownFailure, Resolution, is_known, render_known, resolution_holds,
};

fn blobs(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(p, b)| ((*p).to_owned(), (*b).to_owned()))
        .collect()
}

/// C4: a path whose blob changed at HEAD, or that is gone, ends the resolution.
#[test]
fn a_resolution_holds_only_while_its_paths_are_unchanged() {
    let then = blobs(&[("src/a.rs", "aaa"), ("tests/t.rs", "ttt")]);
    assert!(resolution_holds(&then, &then));
    let mut head = then.clone();
    head.insert("src/other.rs".into(), "zzz".into());
    assert!(resolution_holds(&then, &head), "other paths do not matter");
    head.insert("src/a.rs".into(), "bbb".into());
    assert!(!resolution_holds(&then, &head), "a changed blob");
    let gone = blobs(&[("tests/t.rs", "ttt")]);
    assert!(!resolution_holds(&then, &gone), "a deleted path");
    assert!(!resolution_holds(&BTreeMap::new(), &head), "no evidence");
}

/// C4: two failed reuses stop the failure being shown.
#[test]
fn two_failed_reuses_end_a_known_failure() {
    assert!(is_known(2, 1, 0));
    assert!(is_known(2, 1, 1));
    assert!(!is_known(2, 1, 2));
    assert!(!is_known(5, 3, 7));
}

#[test]
fn rendering_lists_each_resolution_and_folds_long_lists() {
    let k = KnownFailure {
        signature: "error[E0308]: mismatched types".into(),
        kind: FailureKind::GateRed,
        seen_tasks: 3,
        resolutions: vec![Resolution {
            task_id: "t9".into(),
            commit: "abc".into(),
            paths: (0..9).map(|i| format!("src/f{i}.rs")).collect(),
            tests_flipped: vec![],
        }],
        failed_reuse: 0,
    };
    let s = render_known(&k, 2000);
    assert!(
        s.contains("gate_red") && s.contains("seen in 3 tasks"),
        "{s}"
    );
    assert!(s.contains("resolved by task t9 at abc"), "{s}");
    assert!(s.contains("(+3 more)"), "{s}");
    assert!(!s.contains("tests now passing"), "{s}");
}
