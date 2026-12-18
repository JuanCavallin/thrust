//! The tuning registry's rules: v1 parameters, inactive below the sample threshold, and
//! promotion refused without six pairs, an interval above zero, no landed loss and a matching
//! manifest.

use serde_json::{Value, json};
use thrust_core::tuning::{
    EvidenceFile, FrozenRef, MIN_PAIRS, Manifest, Refusal, Registry, Source, check_promotion,
    paired_stats, promoted, registry_v1, reverted,
};

fn manifest() -> Manifest {
    Manifest {
        boards: vec![FrozenRef {
            board_id: "b1".into(),
            through_seq: 42,
        }],
        config_fingerprint: "cfg".into(),
        outcome_source_hash: "out".into(),
    }
}

fn evidence(pairs: Vec<(f64, f64)>) -> EvidenceFile {
    let m = manifest();
    EvidenceFile {
        value: json!(80_000),
        kind: "paired".into(),
        pairs,
        landed_baseline: 10,
        landed_candidate: 10,
        manifest_hash: m.hash(),
        manifest: m,
    }
}

fn better(n: usize) -> Vec<(f64, f64)> {
    (0..n).map(|i| (1.0, 1.5 + 0.1 * (i % 3) as f64)).collect()
}

#[test]
fn v1_lists_every_parameter_with_its_default() {
    let r = registry_v1();
    let names: Vec<&str> = r.params.keys().map(String::as_str).collect();
    for n in [
        "restart.knee_tokens",
        "preflight.session_cap_min",
        "preflight.context_cap_tokens",
        "route.cp_share_single",
        "route.min_gain",
        "route.coupling_single",
        "cost.spinup_tokens",
        "cost.merge_gate_min",
        "lint.block",
    ] {
        assert!(names.contains(&n), "{n}");
    }
    assert_eq!(r.params["restart.knee_tokens"].effective(), &Value::Null);
    assert!(r.params["lint.block"].read_only);
    for n in [
        "route.cp_share_single",
        "route.min_gain",
        "route.coupling_single",
        "cost.spinup_tokens",
        "cost.merge_gate_min",
    ] {
        assert!(!r.params[n].read_only, "{n} is an input of sim now");
    }
    assert!(!r.any_active());
}

#[test]
fn promotion_needs_six_pairs_an_interval_above_zero_no_loss_and_the_manifest() {
    let p = registry_v1().params["restart.knee_tokens"].clone();
    let m = manifest();
    assert_eq!(
        check_promotion(&p, &evidence(better(MIN_PAIRS - 1)), &m),
        Err(Refusal::TooFewPairs { n: 5 })
    );
    let flat: Vec<(f64, f64)> = (0..8)
        .map(|i| (1.0, if i % 2 == 0 { 1.2 } else { 0.8 }))
        .collect();
    assert_eq!(
        check_promotion(&p, &evidence(flat), &m),
        Err(Refusal::IntervalIncludesZero)
    );
    let worse: Vec<(f64, f64)> = better(8).into_iter().map(|(b, c)| (c, b)).collect();
    assert_eq!(
        check_promotion(&p, &evidence(worse), &m),
        Err(Refusal::IntervalIncludesZero)
    );
    let mut loss = evidence(better(8));
    loss.landed_candidate = 9;
    assert!(matches!(
        check_promotion(&p, &loss, &m),
        Err(Refusal::LandedLoss { .. })
    ));
    let mut stale = m.clone();
    stale.outcome_source_hash = "changed".into();
    assert_eq!(
        check_promotion(&p, &evidence(better(8)), &stale),
        Err(Refusal::ManifestMismatch)
    );
    let mut forged = evidence(better(8));
    forged.manifest_hash = "0000".into();
    assert_eq!(
        check_promotion(&p, &forged, &m),
        Err(Refusal::ManifestMismatch)
    );
    let ro = registry_v1().params["lint.block"].clone();
    assert_eq!(
        check_promotion(&ro, &evidence(better(8)), &m),
        Err(Refusal::ReadOnly)
    );
    let s = check_promotion(&p, &evidence(better(8)), &m).unwrap();
    assert!(
        s.interval.0 > 0.0 && s.p_value.unwrap() <= 1.0 / 128.0,
        "{s:?}"
    );
}

#[test]
fn the_sim_thresholds_promote_only_values_sim_takes() {
    let m = manifest();
    let with = |name: &str, value: Value| {
        let mut ev = evidence(better(8));
        ev.value = value;
        check_promotion(&registry_v1().params[name], &ev, &m).map(|_| ())
    };
    for (name, ok, bad) in [
        (
            "route.cp_share_single",
            json!(0.8),
            vec![json!(0), json!(1.5), json!("a")],
        ),
        (
            "route.min_gain",
            json!(0.25),
            vec![json!(-0.1), json!(2), json!(null)],
        ),
        (
            "route.coupling_single",
            json!(40),
            vec![json!(0), json!(0.5), json!(-3)],
        ),
        (
            "cost.spinup_tokens",
            json!(12_000),
            vec![json!(-1), json!(1.5)],
        ),
        (
            "cost.merge_gate_min",
            json!(0.5),
            vec![json!(-1.0), json!("x")],
        ),
    ] {
        assert_eq!(with(name, ok), Ok(()), "{name}");
        for v in bad {
            assert_eq!(with(name, v.clone()), Err(Refusal::BadValue), "{name} {v}");
        }
    }
}

#[test]
fn below_its_threshold_a_promoted_value_stays_inactive() {
    let p = registry_v1().params["restart.knee_tokens"].clone();
    let ev = evidence(better(8));
    let s = paired_stats(&ev.pairs);
    let q = promoted(&p, &ev, &s);
    assert_eq!(q.source, Source::Measured);
    assert!(!q.active, "8 pairs, threshold {}", p.min_samples);
    assert_eq!(q.effective(), &Value::Null, "consumers get the default");
    let ev = evidence(better(30));
    let q = promoted(&p, &ev, &paired_stats(&ev.pairs));
    assert!(q.active);
    assert_eq!(q.effective(), &json!(80_000));
    // The fingerprint follows the active values.
    let mut r = registry_v1();
    let before = r.fingerprint();
    r.params.insert(q.name.clone(), q.clone());
    assert_ne!(r.fingerprint(), before);
    let back = reverted(&q);
    assert_eq!((back.active, back.effective()), (false, &Value::Null));
}

#[test]
fn overlay_keeps_code_defaults_and_rechecks_active() {
    let mut stored = Registry::default();
    let mut p = registry_v1().params["preflight.session_cap_min"].clone();
    p.default = json!(1.0);
    p.value = json!(90.0);
    p.active = true; // no evidence: cannot be active
    stored.params.insert(p.name.clone(), p);
    let r = Registry::overlay(&stored);
    let q = &r.params["preflight.session_cap_min"];
    assert_eq!(q.default, json!(400.0 / 3.0));
    assert!(!q.active);
    assert_eq!(q.effective(), &json!(400.0 / 3.0));
}

#[test]
fn per_model_knees_register_when_stored_and_take_only_a_positive_count() {
    // Not in v1; a model id makes a parameter that can be shown and promoted before it exists.
    assert!(!registry_v1().params.contains_key("restart.knee_tokens.m-a"));
    let r = Registry::default();
    let p = r.param("restart.knee_tokens.claude-x[1m]").unwrap();
    assert_eq!(
        (p.min_samples, p.read_only, p.effective()),
        (30, false, &Value::Null)
    );
    assert_eq!(r.param("restart.knee_tokens.has space"), None);
    assert_eq!(r.param("restart.knee_tokens."), None);
    assert_eq!(r.param("restart.nope"), None);
    assert!(registry_v1().param("route.min_gain").is_some());

    let m = manifest();
    let with = |value: Value| {
        let mut ev = evidence(better(30));
        ev.value = value;
        check_promotion(&p, &ev, &m).map(|_| ())
    };
    assert_eq!(with(json!(60_000)), Ok(()));
    for bad in [json!(0), json!(-5), json!(1.5), json!("big"), json!(null)] {
        assert_eq!(with(bad.clone()), Err(Refusal::BadValue), "{bad}");
    }

    // Stored, it shows up in the overlay and is in force only while active; the global knee and
    // an invalid name are untouched or dropped.
    let ev = evidence(better(30));
    let on = promoted(&p, &ev, &paired_stats(&ev.pairs));
    assert!(on.active);
    let few = evidence(better(8));
    let off = promoted(
        &r.param("restart.knee_tokens.m-b").unwrap(),
        &few,
        &paired_stats(&few.pairs),
    );
    assert!(!off.active);
    let mut stored = Registry::default();
    for q in [on.clone(), off] {
        stored.params.insert(q.name.clone(), q);
    }
    let mut bad = on.clone();
    bad.name = "restart.knee_tokens.no good".into();
    stored.params.insert(bad.name.clone(), bad);
    let r = Registry::overlay(&stored);
    assert!(r.params.contains_key("restart.knee_tokens.m-b"));
    assert!(!r.params.contains_key("restart.knee_tokens.no good"));
    assert_eq!(
        r.knees_by_model(),
        std::collections::BTreeMap::from([("claude-x[1m]".to_owned(), 80_000)]),
        "m-b is inactive: no knee of its own"
    );
    assert_eq!(r.params["restart.knee_tokens"].effective(), &Value::Null);
    assert_eq!(Registry::overlay(&Registry::default()), registry_v1());
    assert_ne!(r.fingerprint(), registry_v1().fingerprint());
}

#[test]
fn the_permutation_p_value_is_floored() {
    let s = paired_stats(&better(6));
    // Only no flip and every flip are as extreme: 2 of 64.
    assert_eq!(s.p_value, Some(2.0 / 64.0));
    assert_eq!(paired_stats(&better(25)).p_value, None);
}
