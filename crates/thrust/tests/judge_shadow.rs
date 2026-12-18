//! The memory-dedupe judge in shadow mode, on the fake `claude`: it is asked only about a
//! weak-band match, the rule's answer stands, both answers are stored, failures and timeouts
//! are recorded and ignored, and `judge_memory_score` scores rule and judge against what the
//! planner later decided.

mod common;
#[path = "common/fake_claude.rs"]
mod fake_claude;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use common::*;
use thrust_board::service::judge::{Judge, JudgeScore};
use thrust_board::service::{MemoryKind, MemoryStatus, NewMemory, ProposeOutcome, Service};

fn board_task(f: &Fixture) -> String {
    let svc = f.svc();
    let b = create(&svc, "/r", "B", vec![planned("a", &[])], None)
        .board
        .id;
    task_by_key(&svc, &b, "a").id
}

fn mem(title: &str, body: &str, path: &str) -> NewMemory {
    NewMemory {
        kind: MemoryKind::Fact,
        title: title.into(),
        body: body.into(),
        paths: vec![path.into()],
    }
}

/// The fake answering with `script`; `calls` gets one line per run.
fn judge(dir: &Path, name: &str, script: &str, timeout: Duration) -> Judge {
    let script_path = dir.join(format!("{name}.txt"));
    std::fs::write(
        &script_path,
        format!(
            "count {}\n{script}\n",
            dir.join(format!("{name}.calls")).display()
        ),
    )
    .unwrap();
    Judge {
        program: fake_claude::fake_claude().to_path_buf(),
        pre_args: Vec::new(),
        env: vec![(
            OsString::from("FAKE_CLAUDE_SCRIPT"),
            script_path.into_os_string(),
        )],
        timeout,
    }
}

fn calls(dir: &Path, name: &str) -> usize {
    std::fs::read_to_string(dir.join(format!("{name}.calls")))
        .map(|s| s.lines().count())
        .unwrap_or(0)
}

/// `(judged, actual, detail)` of every shadow row, in order.
fn rows(f: &Fixture) -> Vec<(String, String, serde_json::Value)> {
    f.store
        .read(|c| {
            let mut st = c.prepare(
                "SELECT judged, actual, detail_json FROM judge_shadow WHERE subject = 'memory.dedupe' ORDER BY id",
            )?;
            let r = st.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    serde_json::from_str(&r.get::<_, String>(2)?).unwrap(),
                ))
            })?;
            Ok(r.collect::<Result<Vec<_>, _>>()?)
        })
        .unwrap()
}

/// Words unique to `i` and `side` (token rules drop words with digits, so real words), so
/// notes of different cases never match each other and the two sides share no text.
fn words(i: usize, side: &str) -> (String, String) {
    const FIRST: [&str; 10] = [
        "apple", "brick", "cloud", "delta", "ember", "frost", "grove", "harbor", "island", "jungle",
    ];
    const SECOND: [&str; 10] = [
        "kettle", "lantern", "meadow", "nectar", "orchid", "pebble", "quartz", "raven", "saddle",
        "timber",
    ];
    const BODY: [&str; 10] = [
        "violet", "walnut", "yonder", "zephyr", "anchor", "bishop", "candle", "dagger", "falcon",
        "goblet",
    ];
    let w = if side == "first" { FIRST } else { SECOND };
    let body = if side == "first" {
        BODY[i % 10]
    } else {
        BODY[(i + 5) % 10]
    };
    (
        format!("{} {}", w[i % 10], w[(i + 3) % 10]),
        format!("{body} {}", w[(i + 7) % 10]),
    )
}

fn created(o: ProposeOutcome) -> thrust_board::service::MemoryItem {
    match o {
        ProposeOutcome::Created { item } => item,
        other => panic!("expected Created, got {other:?}"),
    }
}

/// An item, then one citing the same file with other words: a weak-band match.
fn weak_pair(svc: &Service<'_>, t: &str, j: Option<&Judge>) -> (String, String) {
    let a = created(
        svc.memory_propose_with(
            t,
            "s1",
            &mem(
                "Config loader reads TOML",
                "settings come from thrust.toml at startup",
                "src/config.rs",
            ),
            j,
        )
        .unwrap(),
    );
    let b = created(
        svc.memory_propose_with(
            t,
            "s1",
            &mem(
                "Retry backoff doubles",
                "network calls wait twice as long each attempt",
                "src/config.rs",
            ),
            j,
        )
        .unwrap(),
    );
    (a.id, b.id)
}

#[test]
fn a_weak_match_is_judged_in_shadow_and_the_rule_stands() {
    let f = setup();
    let t = board_task(&f);
    let svc = f.svc();
    let j = judge(
        f.dir.path(),
        "dup",
        r#"result success {"label":"duplicate","reason":"both describe config"}"#,
        Duration::from_secs(60),
    );
    let (a, b) = weak_pair(&svc, &t, Some(&j));
    assert_eq!(
        calls(f.dir.path(), "dup"),
        1,
        "only the second proposal had a match"
    );
    // The rule's answer stands: the second item exists, quarantined, beside the first.
    assert_eq!(
        svc.memory_get(&b).unwrap().status,
        MemoryStatus::Quarantined
    );
    let r = rows(&f);
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].0, "duplicate");
    assert_eq!(r[0].1, "distinct");
    assert_eq!(r[0].2["item"], b.as_str());
    assert_eq!(r[0].2["other"], a.as_str());
    assert_eq!(r[0].2["reason"], "both describe config");
    let score = r[0].2["score"].as_f64().unwrap();
    assert!((0.3..0.7).contains(&score), "{score}");
}

#[test]
fn no_match_and_strong_matches_skip_the_judge() {
    let f = setup();
    let t = board_task(&f);
    let svc = f.svc();
    let j = judge(
        f.dir.path(),
        "never",
        r#"result success {"label":"duplicate","reason":"x"}"#,
        Duration::from_secs(60),
    );
    let m = mem(
        "Config loader reads TOML",
        "settings come from thrust.toml at startup",
        "src/config.rs",
    );
    created(svc.memory_propose_with(&t, "s1", &m, Some(&j)).unwrap());
    created(
        svc.memory_propose_with(
            &t,
            "s1",
            &mem("Unrelated topic", "nothing alike here", "docs/other.md"),
            Some(&j),
        )
        .unwrap(),
    );
    // The same note again is a strong match: reinforced, not judged.
    let again = svc.memory_propose_with(&t, "s1", &m, Some(&j)).unwrap();
    assert!(
        matches!(again, ProposeOutcome::Reinforced { .. }),
        "{again:?}"
    );
    assert_eq!(calls(f.dir.path(), "never"), 0);
    assert!(rows(&f).is_empty());
    // Without a judge (THRUST_JUDGE unset) a weak match records nothing either.
    for side in ["first", "second"] {
        let (title, body) = words(9, side);
        created(
            svc.memory_propose_with(&t, "s1", &mem(&title, &body, "src/none.rs"), None)
                .unwrap(),
        );
    }
    assert!(rows(&f).is_empty());
}

#[test]
fn judge_failures_and_timeouts_are_recorded_and_ignored() {
    let f = setup();
    let t = board_task(&f);
    let svc = f.svc();
    let cases = [
        ("exit", "exit 3", Duration::from_secs(60), "exit 3"),
        (
            "garbage",
            "result success they look the same to me",
            Duration::from_secs(60),
            "not JSON",
        ),
        (
            "label",
            r#"result success {"label":"maybe","reason":"r"}"#,
            Duration::from_secs(60),
            "label",
        ),
        ("slow", "hang", Duration::from_millis(1500), "timeout"),
    ];
    for (i, (name, script, timeout, why)) in cases.into_iter().enumerate() {
        let j = judge(f.dir.path(), name, script, timeout);
        let path = format!("src/mod{i}.rs");
        created(
            svc.memory_propose_with(
                &t,
                &format!("s{i}"),
                &{
                    let (title, body) = words(i, "first");
                    mem(&title, &body, &path)
                },
                Some(&j),
            )
            .unwrap(),
        );
        let b = created(
            svc.memory_propose_with(
                &t,
                &format!("s{i}"),
                &{
                    let (title, body) = words(i, "second");
                    mem(&title, &body, &path)
                },
                Some(&j),
            )
            .unwrap(),
        );
        assert_eq!(
            svc.memory_get(&b.id).unwrap().status,
            MemoryStatus::Quarantined
        );
        let r = rows(&f);
        let last = r.last().unwrap();
        assert_eq!(last.0, "error", "{name}: {last:?}");
        assert_eq!(last.1, "distinct");
        assert!(
            last.2["error"].as_str().unwrap().contains(why),
            "{name}: {last:?}"
        );
    }
}

#[test]
fn scores_follow_the_planners_later_decision() {
    let f = setup();
    let t = board_task(&f);
    let svc = f.svc();
    let dup = judge(
        f.dir.path(),
        "dup",
        r#"result success {"label":"duplicate","reason":"r"}"#,
        Duration::from_secs(60),
    );
    let dis = judge(
        f.dir.path(),
        "dis",
        r#"result success {"label":"distinct","reason":"r"}"#,
        Duration::from_secs(60),
    );
    let bad = judge(f.dir.path(), "bad", "exit 1", Duration::from_secs(60));
    let pair = |i: usize, j: &Judge| {
        let path = format!("src/p{i}.rs");
        created(
            svc.memory_propose_with(
                &t,
                &format!("s{i}"),
                &{
                    let (title, body) = words(i, "first");
                    mem(&title, &body, &path)
                },
                None,
            )
            .unwrap(),
        );
        created(
            svc.memory_propose_with(
                &t,
                &format!("s{i}"),
                &{
                    let (title, body) = words(i, "second");
                    mem(&title, &body, &path)
                },
                Some(j),
            )
            .unwrap(),
        )
        .id
    };
    // 1: judge says duplicate, planner rejects: judge right, rule wrong.
    let p1 = pair(1, &dup);
    // 2: judge says distinct, item lands active: both right.
    let p2 = pair(2, &dis);
    // 3: judge says duplicate, item lands active: rule right, judge wrong.
    let p3 = pair(3, &dup);
    // 4: judge failed, planner rejects: rule wrong, judge not counted.
    let p4 = pair(4, &bad);
    // 5: still quarantined: pending.
    let _p5 = pair(5, &dis);
    svc.memory_reject(&p1, Some("duplicate of an older note"))
        .unwrap();
    svc.memory_reject(&p4, Some("not useful")).unwrap();
    let blobs: BTreeMap<String, String> =
        [("src/p2.rs", "a".repeat(40)), ("src/p3.rs", "b".repeat(40))]
            .into_iter()
            .map(|(p, s)| (p.to_owned(), s))
            .collect();
    // Promotion is per task and checks every quarantined item: give the others' paths no blob
    // so they would be rejected by the promote check, then look only at p2 and p3.
    let rep = svc.memory_promote(&t, "HEAD", &blobs).unwrap();
    assert!(
        rep.promoted.contains(&p2) && rep.promoted.contains(&p3),
        "{rep:?}"
    );
    let s = svc.judge_memory_score("/r").unwrap();
    assert_eq!(
        s,
        JudgeScore {
            subject: "memory.dedupe".into(),
            cases: 5,
            // p1, p4 (planner rejects), p2, p3 (active); p5 was rejected by the promote check.
            decided: 4,
            pending: 1,
            rule_right: 2,
            judged: 3,
            judge_right: 2,
            judge_failed: 1,
            agree: 1,
        }
    );
}
