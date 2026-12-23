//! The failure ledger's rules: when a failure is known and when a resolution stops counting.

use std::collections::BTreeMap;

use thrust_core::failures::{
    FailureKind, KnownFailure, Resolution, UNCLASSIFIED, failure_key, is_known, lesson_state,
    render_known, resolution_holds,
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

/// C4: three failed reuses stop the failure being shown.
#[test]
fn three_failed_reuses_end_a_known_failure() {
    assert!(is_known(2, 1, 0));
    assert!(is_known(2, 1, 2));
    assert!(!is_known(2, 1, 3));
    assert!(!is_known(5, 3, 7));
}

#[test]
fn rendering_lists_each_resolution_and_folds_long_lists() {
    let k = KnownFailure {
        signature: "error[E0308]: mismatched types".into(),
        kind: FailureKind::GateRed,
        seen_tasks: 3,
        resolutions: vec![Resolution {
            task_id: Some("t9".into()),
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

fn key(signature: &str, tests: &[&str]) -> String {
    let tests: Vec<String> = tests.iter().map(|t| (*t).to_owned()).collect();
    failure_key(signature, &tests)
}

/// A build error is the failure itself, wherever the worktree was.
#[test]
fn a_build_error_is_the_key_without_its_path() {
    let one = key(
        r"LINK : fatal error LNKN: cannot write file 'C:\w\one\target\debug\t.exe'",
        &["t::x"],
    );
    let two = key(
        "LINK : fatal error LNKN: cannot write file '/home/two/target/debug/t.exe'",
        &[],
    );
    assert_eq!(one, two);
    assert!(one.contains("cannot write file"), "{one}");
    assert!(!one.contains("one") && !one.contains("target"), "{one}");
}

/// Two type errors are not one failure: the code and the crate tell them apart.
#[test]
fn a_compile_error_keeps_its_crate() {
    let out = |krate: &str| {
        format!(
            "error[E0308]: mismatched types\nerror: could not compile `{krate}` (lib) due to N previous error"
        )
    };
    let (a, b) = (key(&out("core"), &["t::x"]), key(&out("cli"), &["t::x"]));
    assert_eq!(
        a,
        "error[E0308]: mismatched types\nerror: could not compile `core`"
    );
    assert_ne!(a, b);
    assert_eq!(key(&a, &["t::x"]), a);
}

/// A CLI test prints its program's `error:` line; the test is still what failed.
#[test]
fn a_programs_own_error_line_does_not_beat_the_test() {
    let out = "error: no such board\nerror: test failed, to rerun pass `--test cli`";
    assert_eq!(key(out, &["t::x"]), "failing tests: t::x");
    assert_eq!(key(out, &[]), "error: no such board");
}

#[test]
fn failing_tests_are_the_key_when_nothing_failed_to_build() {
    let out = "thread 'x' panicked at crates/a.rs:N:N:\nassertion failed";
    assert_eq!(
        key(out, &["b::two", "a::one"]),
        "failing tests: a::one, b::two"
    );
    let many: Vec<String> = (0..7).map(|i| format!("t{i}")).collect();
    let k = failure_key(out, &many);
    assert!(k.ends_with("t4 (+2 more)"), "{k}");
}

/// Two unrelated reds must not meet under a runner's own summary.
#[test]
fn output_that_says_nothing_specific_is_unclassified() {
    for s in [
        "",
        "xtask ci: step test failed",
        "Error: cargo test --workspace failed (exit code: N)",
        "xtask ci: step test failed\nError: cargo test --workspace failed (exit code: N)",
        "error: test failed, to rerun pass `-p thrust-board --test run`",
        "FAILED",
    ] {
        assert_eq!(key(s, &[]), UNCLASSIFIED, "{s}");
    }
    assert_ne!(key("the lexer lost its place", &[]), UNCLASSIFIED);
}

#[test]
fn a_key_is_its_own_key() {
    for (s, tests) in [
        ("error[E0308]: mismatched types", &["t::x"][..]),
        ("boom", &["t::x"][..]),
        ("the lexer lost its place", &[][..]),
        ("xtask ci: step test failed", &[][..]),
    ] {
        let k = key(s, tests);
        assert_eq!(key(&k, tests), k, "{s}");
    }
}

#[test]
fn infra_failures_are_thrusts_own() {
    assert_eq!(FailureKind::Infra.subject(), "thrust");
    assert_eq!(FailureKind::GateRed.subject(), "repo");
}

/// A retired lesson returns only on a resolution by someone who had not just failed with it.
#[test]
fn a_retired_lesson_needs_new_evidence() {
    let ev = |v: &[(&str, &str)]| -> Vec<(String, String)> {
        v.iter().map(|(t, a)| ((*t).into(), (*a).into())).collect()
    };
    let res = |v: &[(Option<&str>, &str)]| -> Vec<(Option<String>, String)> {
        v.iter()
            .map(|(t, a)| (t.map(Into::into), (*a).into()))
            .collect()
    };
    let reuses = ev(&[("b", "2"), ("c", "3"), ("d", "4")]);
    let two = lesson_state(&reuses[..2], &res(&[(Some("a"), "1")]));
    assert_eq!((two.failed_reuse, two.retired), (2, false));
    let gone = lesson_state(&reuses, &res(&[(Some("a"), "1"), (Some("d"), "5")]));
    assert!(gone.retired, "d only recovered from the bad lesson");
    let back = lesson_state(&reuses, &res(&[(Some("a"), "1"), (None, "6")]));
    assert_eq!((back.failed_reuse, back.retired), (0, false));
    assert_eq!(back.live, [false, true]);
}
