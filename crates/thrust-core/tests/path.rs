//! `decide_path`: accuracy signals outrank tokens, a missing knee never restarts early, and a
//! task restarted twice with half its criteria unmet escalates (a recommendation only).

use thrust_core::continuation::{COLD_CACHE_MINUTES, StopCause, StopFacts, reason};
use thrust_core::reeval::path::{ESCALATE_UNMET, Path, PathFacts, decide_path};

fn warm(ctx: u64, knee: Option<u64>) -> PathFacts {
    PathFacts {
        stop: StopFacts {
            cause: StopCause::WoundDown,
            minutes_since_last_turn: Some(1),
            context_tokens: Some(ctx),
            knee_tokens: knee,
            ..StopFacts::default()
        },
        criteria: 4,
        ..PathFacts::default()
    }
}

#[test]
fn no_knee_never_restarts_early() {
    for ctx in [0, 50_000, 10_000_000] {
        let d = decide_path(&warm(ctx, None));
        assert_eq!(d.path, Path::Resume { fork: false }, "{ctx}");
        assert_eq!(d.reason, reason::RESUME_WARM);
    }
    let under = decide_path(&warm(79_999, Some(80_000)));
    assert_eq!(under.path, Path::Resume { fork: false });
}

#[test]
fn the_knee_restarts_in_place() {
    let d = decide_path(&warm(80_000, Some(80_000)));
    assert_eq!((d.path, d.reason), (Path::Restart, reason::CONTEXT_KNEE));
}

#[test]
fn accuracy_signals_outrank_tokens() {
    // A warm cache and a short context would make a resume cheapest; a loop still restarts.
    let mut f = warm(1_000, None);
    f.stop.stuck = true;
    assert_eq!(decide_path(&f).reason, reason::STUCK);
    let mut f = warm(1_000, None);
    f.stop.same_red_twice = true;
    assert_eq!(decide_path(&f).path, Path::Restart);
    // Over the knee and cold: the accuracy reason is the one recorded.
    let mut f = warm(90_000, Some(80_000));
    f.stop.minutes_since_last_turn = Some(COLD_CACHE_MINUTES * 3);
    assert_eq!(decide_path(&f).reason, reason::CONTEXT_KNEE);
}

#[test]
fn a_cold_cache_or_new_model_restarts_with_a_handoff() {
    let mut f = warm(1_000, None);
    f.stop.minutes_since_last_turn = Some(COLD_CACHE_MINUTES + 1);
    assert_eq!(
        (decide_path(&f).path, decide_path(&f).reason),
        (Path::Restart, reason::COLD_CONTEXT_OVER)
    );
    let mut f = warm(1_000, None);
    f.stop.model_changed = true;
    assert_eq!(decide_path(&f).reason, reason::MODEL_CHANGED);
}

#[test]
fn twice_restarted_with_half_unmet_escalates() {
    let mut f = warm(90_000, Some(80_000));
    f.restarts = 2;
    f.unmet = vec!["c1".into(), "c3".into()];
    let d = decide_path(&f);
    assert_eq!(d.reason, ESCALATE_UNMET);
    assert_eq!(
        d.path,
        Path::Escalate {
            unmet: vec!["c1".into(), "c3".into()]
        }
    );
    // One unmet of four: restart again.
    f.unmet = vec!["c1".into()];
    assert_eq!(decide_path(&f).path, Path::Restart);
    // Once restarted: not yet.
    f.unmet = vec!["c1".into(), "c3".into()];
    f.restarts = 1;
    assert_eq!(decide_path(&f).path, Path::Restart);
    // A resume never escalates.
    let mut w = warm(1_000, None);
    w.restarts = 5;
    w.unmet = vec!["a".into(), "b".into(), "c".into(), "d".into()];
    assert_eq!(decide_path(&w).path, Path::Resume { fork: false });
}

#[test]
fn reasons_come_from_choose_continuation() {
    let d = decide_path(&warm(90_000, Some(80_000)));
    assert!(reason::ALL.contains(&d.reason));
}
