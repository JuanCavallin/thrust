//! The related-work matcher against the TS eval set (`related-cases.json`) and the hits the TS
//! matcher recorded for it (`related-scores.json`, from `tools/record-golden/related-scores.mjs`).

use std::path::PathBuf;

use serde::Deserialize;
use serde_json::Value;
use thrust_core::related::{
    MAX_RELATED, RelatedCommit, RelatedQuery, RelatedTask, Strength, THRESHOLDS, WEIGHTS,
    find_related, related_tokens,
};

fn fixture(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap()
}

#[derive(Deserialize)]
struct Board {
    tasks: Vec<RelatedTask>,
    commits: Vec<RelatedCommit>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Expect {
    action: String,
    task_id: Option<String>,
}

#[derive(Deserialize)]
struct Case {
    id: String,
    board: Board,
    request: RelatedQuery,
    expect: Expect,
}

fn cases() -> Vec<Case> {
    serde_json::from_value(fixture("related-cases.json")["cases"].clone()).unwrap()
}

#[test]
fn fixture_actions_match() {
    let cases = cases();
    assert!(cases.len() >= 36, "eval set shrank: {}", cases.len());
    for c in &cases {
        let hits = find_related(&c.request, &c.board.tasks, &c.board.commits);
        match (c.expect.action.as_str(), &c.expect.task_id) {
            // attach / amend: the labeled task is offered as a candidate.
            ("attach" | "amend", Some(want)) => assert!(
                hits.iter().any(|h| &h.task_id == want),
                "{}: {want} not among {:?}",
                c.id,
                hits.iter().map(|h| &h.task_id).collect::<Vec<_>>()
            ),
            // new: nothing is strong enough for the add guard to steer the request away.
            ("new", None) => assert!(
                hits.iter().all(|h| h.strength != Strength::Strong),
                "{}: false strong {:?}",
                c.id,
                hits.iter()
                    .filter(|h| h.strength == Strength::Strong)
                    .map(|h| &h.task_id)
                    .collect::<Vec<_>>()
            ),
            (a, t) => panic!("{}: malformed expectation {a} {t:?}", c.id),
        }
    }
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-9
}

fn opt_close(got: Option<f64>, want: &Value) -> bool {
    match (got, want.as_f64()) {
        (None, None) => want.is_null(),
        (Some(g), Some(w)) => close(g, w),
        _ => false,
    }
}

#[test]
fn scores_match_ts_within_1e9() {
    let scores = fixture("related-scores.json");
    assert_eq!(scores["thresholds"]["weak"].as_f64(), Some(THRESHOLDS.weak));
    assert_eq!(
        scores["thresholds"]["strong"].as_f64(),
        Some(THRESHOLDS.strong)
    );
    assert_eq!(scores["weights"]["text"].as_f64(), Some(WEIGHTS.text));
    assert_eq!(scores["weights"]["paths"].as_f64(), Some(WEIGHTS.paths));
    assert_eq!(scores["weights"]["symbols"].as_f64(), Some(WEIGHTS.symbols));
    assert_eq!(scores["maxRelated"].as_u64(), Some(MAX_RELATED as u64));

    let cases = cases();
    let recorded = scores["cases"].as_array().unwrap();
    assert_eq!(recorded.len(), cases.len());
    let mut compared = 0;
    for (c, rec) in cases.iter().zip(recorded) {
        assert_eq!(rec["id"], c.id.as_str());
        let hits = find_related(&c.request, &c.board.tasks, &c.board.commits);
        let want = rec["hits"].as_array().unwrap();
        assert_eq!(hits.len(), want.len(), "{}: hit count", c.id);
        for (h, w) in hits.iter().zip(want) {
            let ctx = format!("{} {}", c.id, h.task_id);
            assert_eq!(h.task_id, w["taskId"].as_str().unwrap(), "{ctx}");
            assert_eq!(h.status.to_string(), w["status"].as_str().unwrap(), "{ctx}");
            assert!(
                close(h.score, w["score"].as_f64().unwrap()),
                "{ctx}: score {}",
                h.score
            );
            let strength = match h.strength {
                Strength::Weak => "weak",
                Strength::Strong => "strong",
            };
            assert_eq!(strength, w["strength"].as_str().unwrap(), "{ctx}");
            let s = &w["signals"];
            assert!(
                opt_close(h.signals.text, &s["text"]),
                "{ctx}: text {:?}",
                h.signals
            );
            assert!(
                opt_close(h.signals.paths, &s["paths"]),
                "{ctx}: paths {:?}",
                h.signals
            );
            assert!(
                opt_close(h.signals.symbols, &s["symbols"]),
                "{ctx}: symbols {:?}",
                h.signals
            );
            let shas: Vec<&str> = w["shas"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect();
            assert_eq!(h.shas, shas, "{ctx}");
            compared += 1;
        }
    }
    assert!(compared >= 40, "only {compared} hits compared");
}

#[test]
fn tokenizer_table() {
    // (input, sorted tokens). The first two rows are relatedWork.test.ts verbatim.
    let cases: &[(&str, &[&str])] = &[
        (
            "Add retryWithBackoff to the http_client",
            &["backoff", "client", "http", "retry"],
        ),
        (
            "retries deliveries failed limiting classes boxes tests",
            &["box", "class", "delivery", "fail", "limit", "retry", "test"],
        ),
        // Acronym runs split before the last capital of the run.
        ("parseHTTPResponse", &["http", "parse", "response"]),
        (
            "HTMLParser XMLHttpRequest",
            &["html", "http", "parser", "request", "xml"],
        ),
        ("getID2Value", &["get", "id2", "value"]),
        // Stopwords and filler verbs go; tokens under 3 chars go.
        (
            "please fix the bug in it and make it fast",
            &["bug", "fast"],
        ),
        ("a b cd efg", &["efg"]),
        // Stems keep at least 3 characters.
        (
            "ties bed sing uses buses wishes boxes",
            &["bed", "bus", "sing", "tie", "use", "wish", "box"],
        ),
        ("class glass address", &["address", "class", "glass"]),
        ("cities studies lied", &["city", "lied", "study"]),
        ("watches buzzes", &["buzz", "watch"]),
        // Non-ASCII letters split tokens; digits stay.
        ("caf\u{e9} v2 http2 3000", &["3000", "caf", "http2"]),
        ("", &[]),
    ];
    for &(input, want) in cases {
        let mut want: Vec<&str> = want.to_vec();
        want.sort_unstable();
        let got: Vec<String> = related_tokens(input).into_iter().collect();
        assert_eq!(got, want, "related_tokens({input:?})");
    }
}
