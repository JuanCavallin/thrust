//! Explorations: several variants of one answer, each a few steps long, compared by a goal's
//! score. This is the pure part: when a variant goes on, what the variants are told about each
//! other, which step wins, and what a confirmation or a new measurement on main means.

use serde::{Deserialize, Serialize};

use crate::goals::Better;
use crate::tuning::{MIN_PAIRS, paired_stats_try};

/// Steps every variant gets whatever it scores, and before it hears of the others.
pub const FREE_STEPS: u32 = 2;
/// Missed expectations in a row that end a variant.
pub const MAX_MISSES: usize = 2;
/// Steps in a row whose checks could not run that end a variant.
pub const MAX_BROKEN: usize = 2;
/// Runs of a noisy score at one commit before two commits are compared.
pub const NOISY_RUNS: usize = 5;
const MAX_TEXT: usize = 400;

/// What a step said its next step would show, checked by code afterwards.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum Expect {
    /// The score reaches this value or a better one.
    Score(f64),
    /// This test fails now and passes afterwards.
    Test(String),
}

/// A test name goes to the goal's verify command as one argument: nothing an option or a
/// Windows batch file could read as something else.
pub fn test_name_ok(name: &str) -> bool {
    (1..=200).contains(&name.len())
        && !name.starts_with(['-', '/'])
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b':' | b'.' | b'/' | b'-'))
}

/// The next step a variant asks for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Next {
    pub plan: String,
    pub expect: Expect,
    /// Set when the next step leaves the route the variant holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
}

/// What a worker reports at the end of its step.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Report {
    pub note: String,
    pub next: Option<Next>,
}

impl Report {
    /// The last JSON object with a `note` or a `next` in a session's final message. Anything
    /// else reads as a step that has nothing new to try.
    pub fn parse(text: &str) -> Report {
        let mut found = None;
        for (at, _) in text.match_indices('{') {
            let mut de =
                serde_json::Deserializer::from_str(&text[at..]).into_iter::<serde_json::Value>();
            if let Some(Ok(v)) = de.next()
                && (v.get("note").is_some() || v.get("next").is_some())
            {
                found = Some(v);
            }
        }
        let Some(v) = found else {
            return Report::default();
        };
        let note = v.get("note").and_then(|n| n.as_str()).unwrap_or_default();
        let next = v
            .get("next")
            .and_then(|n| serde_json::from_value::<Next>(n.clone()).ok())
            .map(|n| Next {
                plan: clip(&n.plan),
                route: n.route.map(|r| clip(&r)).filter(|r| !r.is_empty()),
                expect: n.expect,
            })
            .filter(|n| {
                !n.plan.is_empty()
                    && match &n.expect {
                        Expect::Score(v) => v.is_finite(),
                        Expect::Test(t) => test_name_ok(t),
                    }
            });
        Report {
            note: clip(note),
            next,
        }
    }
}

fn clip(s: &str) -> String {
    let one: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    one.chars().take(MAX_TEXT).collect()
}

/// One finished step, as the rules see it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Step {
    pub step: u32,
    /// `None` when the score command could not run or printed no number.
    pub score: Option<f64>,
    /// Whether the expectation this step was allowed on came true; `None` for a free step.
    pub met: Option<bool>,
}

/// Why a variant takes no further step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Budget,
    Steps,
    Broken,
    Missed,
    NothingNew,
}

impl End {
    pub fn text(self) -> &'static str {
        match self {
            End::Budget => "the token budget is used up",
            End::Steps => "it took every step the goal allows",
            End::Broken => "its checks could not run twice in a row",
            End::Missed => "two expectations in a row did not come true",
            End::NothingNew => "it named nothing new to try",
        }
    }
}

/// Whether a variant with these finished steps takes another. `next` is what its last step
/// asked for. A worse score alone never ends a variant.
pub fn goes_on(done: &[Step], next: Option<&Next>, max: u32, budget_left: bool) -> Result<(), End> {
    let taken = done.len();
    if !budget_left {
        return Err(End::Budget);
    }
    if taken >= max as usize {
        return Err(End::Steps);
    }
    let last = |n: usize, bad: fn(&Step) -> bool| taken >= n && done[taken - n..].iter().all(bad);
    if last(MAX_BROKEN, |s| s.score.is_none()) {
        return Err(End::Broken);
    }
    if taken < FREE_STEPS as usize {
        return Ok(());
    }
    if last(MAX_MISSES, |s| s.met == Some(false)) {
        return Err(End::Missed);
    }
    next.map(|_| ()).ok_or(End::NothingNew)
}

/// Whether a score expectation came true.
pub fn score_met(better: Better, wanted: f64, got: Option<f64>) -> bool {
    got.is_some_and(|g| g == wanted || better.beats(g, wanted))
}

/// Whether a variant about to take step `step` is told about the others.
pub fn hears_of_others(step: u32) -> bool {
    step > FREE_STEPS
}

/// A step that could win.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub variant: String,
    pub step: u32,
    pub score: f64,
    pub added: u64,
    pub deleted: u64,
}

/// The steps that may win against a start that scored `base`, best first: a better score, then
/// the smaller diff, then the earlier step. On a repeatable score a step that only deletes code
/// and scores the same counts too.
pub fn ranked(better: Better, base: &[f64], all: &[Candidate]) -> Vec<Candidate> {
    let Some(start) = mean(base) else {
        return Vec::new();
    };
    let mut out: Vec<Candidate> = all
        .iter()
        .filter(|c| c.score.is_finite() && c.added + c.deleted > 0)
        .filter(|c| {
            better.beats(c.score, start)
                || (repeatable(base) && c.score == start && c.added == 0 && c.deleted > 0)
        })
        .cloned()
        .collect();
    out.sort_by(|a, b| {
        let by_score = if better.beats(a.score, b.score) {
            std::cmp::Ordering::Less
        } else if better.beats(b.score, a.score) {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal
        };
        by_score
            .then((a.added + a.deleted).cmp(&(b.added + b.deleted)))
            .then(a.step.cmp(&b.step))
            .then(a.variant.cmp(&b.variant))
    });
    out
}

fn mean(v: &[f64]) -> Option<f64> {
    (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64)
}

/// Whether repeated runs at one commit gave the same number every time.
pub fn repeatable(runs: &[f64]) -> bool {
    runs.len() >= 2 && runs.iter().all(|v| *v == runs[0])
}

/// Pairs a confirmation needs.
pub fn pairs_needed(repeatable: bool) -> usize {
    if repeatable { 1 } else { MIN_PAIRS }
}

/// Whether the winner beats the start on `pairs` of (start, winner). `nth` counts the times this
/// question was confirmed, from 1: each repeat needs a stricter interval. `deletes_only` lets a
/// tie pass on a repeatable score.
pub fn confirmed(
    better: Better,
    pairs: &[(f64, f64)],
    repeatable: bool,
    deletes_only: bool,
    nth: u32,
) -> Result<(), String> {
    if pairs.len() < pairs_needed(repeatable) {
        return Err(format!(
            "{} of {} pairs measured",
            pairs.len(),
            pairs_needed(repeatable)
        ));
    }
    if repeatable {
        let (start, won) = pairs[0];
        return if better.beats(won, start) || (deletes_only && won == start) {
            Ok(())
        } else {
            Err(format!("scored {won} against {start} at the start"))
        };
    }
    let signed: Vec<(f64, f64)> = pairs
        .iter()
        .map(|&(s, w)| match better {
            Better::Higher => (s, w),
            Better::Lower => (w, s),
        })
        .collect();
    let s = paired_stats_try(&signed, nth);
    // NaN (nothing to judge) is no confirmation either.
    if s.interval.0 > 0.0 {
        Ok(())
    } else {
        Err(format!(
            "the gain over {} pairs is not beyond noise ({:.4} to {:.4})",
            s.n, s.interval.0, s.interval.1
        ))
    }
}

/// What two sets of runs of one score say about the later commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// More runs are needed to tell.
    Unknown,
    Flat,
    Better,
    Worse,
}

/// Compares the runs at an earlier and a later commit. A repeatable score is believed at once; a
/// noisy one only when every later run is on the same side of every earlier one.
pub fn change(better: Better, before: &[f64], after: &[f64]) -> Change {
    if before.is_empty() || after.is_empty() {
        return Change::Unknown;
    }
    let steady = repeatable(before) && repeatable(after);
    if !steady && (before.len() < NOISY_RUNS || after.len() < NOISY_RUNS) {
        return Change::Unknown;
    }
    let all = |f: &dyn Fn(f64, f64) -> bool| after.iter().all(|a| before.iter().all(|b| f(*a, *b)));
    if all(&|a, b| better.beats(a, b)) {
        Change::Better
    } else if all(&|a, b| better.beats(b, a)) {
        Change::Worse
    } else {
        Change::Flat
    }
}

/// What a goal's measurements on main say, oldest first.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Trend {
    /// The newest measurement against the reference; `None` while there is nothing to compare.
    pub last: Option<Change>,
    /// The measurement the newest one is compared with.
    pub reference: usize,
    /// The first measurement of the worse stretch the newest one is in.
    pub worse_from: Option<usize>,
}

/// Follows a score over its measurements. The reference moves only to a better one, so many small
/// steps down are noticed too. Empty measurements say nothing.
pub fn trend(better: Better, runs: &[Vec<f64>]) -> Trend {
    let mut t = Trend::default();
    let mut seen = runs.iter().enumerate().filter(|(_, r)| !r.is_empty());
    let Some((first, _)) = seen.next() else {
        return t;
    };
    t.reference = first;
    for (i, r) in seen {
        let c = change(better, &runs[t.reference], r);
        t.last = Some(c);
        match c {
            Change::Better => {
                t.reference = i;
                t.worse_from = None;
            }
            Change::Flat => t.worse_from = None,
            Change::Worse => {
                t.worse_from.get_or_insert(i);
            }
            Change::Unknown => {}
        }
    }
    t
}

/// The number a score command printed: its last line that is not blank.
pub fn read_score(output: &str) -> Option<f64> {
    output
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())?
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn next() -> Next {
        Next {
            plan: "cache it".into(),
            expect: Expect::Score(1.0),
            route: None,
        }
    }

    fn step(score: Option<f64>, met: Option<bool>) -> Step {
        Step {
            step: 0,
            score,
            met,
        }
    }

    #[test]
    fn when_a_variant_goes_on() {
        let ok = step(Some(9.0), None);
        let hit = step(Some(9.0), Some(true));
        let miss = step(Some(9.0), Some(false));
        let broken = step(None, None);
        let n = next();
        type Case<'a> = (
            &'a str,
            Vec<&'a Step>,
            Option<&'a Next>,
            bool,
            Result<(), End>,
        );
        let cases: Vec<Case<'_>> = vec![
            ("first step", vec![], None, true, Ok(())),
            ("second is free", vec![&ok], None, true, Ok(())),
            (
                "third needs a plan",
                vec![&ok, &ok],
                None,
                true,
                Err(End::NothingNew),
            ),
            ("third with a plan", vec![&ok, &ok], Some(&n), true, Ok(())),
            ("one miss", vec![&ok, &ok, &miss], Some(&n), true, Ok(())),
            (
                "two misses",
                vec![&ok, &ok, &miss, &miss],
                Some(&n),
                true,
                Err(End::Missed),
            ),
            (
                "a hit between",
                vec![&ok, &ok, &miss, &hit, &miss],
                Some(&n),
                true,
                Ok(()),
            ),
            ("broken once", vec![&broken], None, true, Ok(())),
            (
                "broken twice",
                vec![&broken, &broken],
                Some(&n),
                true,
                Err(End::Broken),
            ),
            ("budget", vec![&ok], Some(&n), false, Err(End::Budget)),
            (
                "six",
                vec![&ok, &ok, &hit, &hit, &hit, &hit],
                Some(&n),
                true,
                Err(End::Steps),
            ),
        ];
        for (name, done, next, budget, want) in cases {
            let done: Vec<Step> = done.into_iter().cloned().collect();
            assert_eq!(goes_on(&done, next, 6, budget), want, "{name}");
        }
        // Worse and worse scores do not end it.
        let worse: Vec<Step> = (0..4)
            .map(|i| step(Some(f64::from(i)), Some(true)))
            .collect();
        assert_eq!(goes_on(&worse, Some(&n), 6, true), Ok(()));
    }

    #[test]
    fn the_others_are_heard_after_the_free_steps() {
        assert_eq!([1, 2, 3].map(hears_of_others), [false, false, true]);
    }

    fn cand(variant: &str, score: f64, added: u64, deleted: u64) -> Candidate {
        Candidate {
            variant: variant.into(),
            step: 1,
            score,
            added,
            deleted,
        }
    }

    #[test]
    fn who_wins() {
        let names = |better, base: &[f64], all: &[Candidate]| {
            ranked(better, base, all)
                .into_iter()
                .map(|c| c.variant)
                .collect::<Vec<_>>()
        };
        let all = [
            cand("worse", 12.0, 1, 0),
            cand("same", 10.0, 3, 9),
            cand("deletes", 10.0, 0, 9),
            cand("big", 8.0, 90, 0),
            cand("small", 8.0, 5, 0),
            cand("nothing", 7.0, 0, 0),
        ];
        assert_eq!(
            names(Better::Lower, &[10.0, 10.0], &all),
            ["small", "big", "deletes"]
        );
        // On a noisy score a tie proves nothing.
        assert_eq!(names(Better::Lower, &[9.0, 11.0], &all), ["small", "big"]);
        assert_eq!(
            names(Better::Higher, &[10.0, 10.0], &all),
            ["worse", "deletes"]
        );
        assert!(names(Better::Lower, &[], &all).is_empty());
    }

    #[test]
    fn a_confirmation_needs_pairs_and_a_gain_beyond_noise() {
        let clear: Vec<_> = (0..6).map(|i| (10.0 + f64::from(i) * 0.1, 8.0)).collect();
        assert!(confirmed(Better::Lower, &clear, false, false, 1).is_ok());
        assert!(confirmed(Better::Higher, &clear, false, false, 1).is_err());
        assert!(confirmed(Better::Lower, &clear[..5], false, false, 1).is_err());
        let noise = [
            (10.0, 9.0),
            (9.0, 10.0),
            (10.0, 9.5),
            (9.0, 9.4),
            (9.5, 9.9),
            (10.0, 9.8),
        ];
        assert!(confirmed(Better::Lower, &noise, false, false, 1).is_err());
        // A repeatable score needs one pair, and only a deletion may tie.
        assert!(confirmed(Better::Lower, &[(10.0, 9.0)], true, false, 1).is_ok());
        assert!(confirmed(Better::Lower, &[(10.0, 10.0)], true, false, 1).is_err());
        assert!(confirmed(Better::Lower, &[(10.0, 10.0)], true, true, 1).is_ok());
        assert!(confirmed(Better::Lower, &[], true, true, 1).is_err());
    }

    #[test]
    fn repeating_a_question_makes_it_stricter() {
        let pairs: Vec<_> = [1.9, 0.3, 1.2, 0.2, 1.6, 0.9]
            .iter()
            .map(|d| (10.0, 10.0 + d))
            .collect();
        let passes = |nth| confirmed(Better::Higher, &pairs, false, false, nth).is_ok();
        assert!(passes(1));
        assert!(!passes(50));
    }

    #[test]
    fn a_later_commit_is_worse_only_beyond_noise() {
        let b = Better::Lower;
        assert_eq!(change(b, &[5.0, 5.0], &[6.0, 6.0]), Change::Worse);
        assert_eq!(change(b, &[5.0, 5.0], &[4.0, 4.0]), Change::Better);
        assert_eq!(change(b, &[5.0, 5.0], &[5.0, 5.0]), Change::Flat);
        assert_eq!(change(b, &[5.0, 5.1], &[6.0, 6.1]), Change::Unknown);
        let before = [5.0, 5.1, 5.2, 5.0, 5.1];
        assert_eq!(
            change(b, &before, &[6.0, 6.1, 6.2, 6.0, 6.3]),
            Change::Worse
        );
        assert_eq!(change(b, &before, &[5.1, 6.1, 6.2, 6.0, 6.3]), Change::Flat);
        assert_eq!(change(b, &[], &before), Change::Unknown);
    }

    #[test]
    fn a_report_is_the_last_object_and_a_bad_next_is_none() {
        let r = Report::parse(
            r#"Done. {"note":"old"} then {"note":"faster  now","next":{"plan":"inline it","expect":{"score":3}}} bye"#,
        );
        assert_eq!(r.note, "faster now");
        assert_eq!(r.next.unwrap().expect, Expect::Score(3.0));
        for bad in [
            r#"{"note":"x","next":{"plan":"","expect":{"score":3}}}"#,
            r#"{"note":"x","next":{"plan":"p","expect":{"test":"--help"}}}"#,
            r#"{"note":"x","next":{"plan":"p","expect":{"test":"a & b"}}}"#,
            r#"{"note":"x","next":{"plan":"p"}}"#,
            "no json",
        ] {
            assert_eq!(Report::parse(bad).next, None, "{bad}");
        }
    }

    #[test]
    fn a_score_is_the_last_line() {
        assert_eq!(read_score("warming up\n 12.5 \n\n"), Some(12.5));
        for bad in ["", "12.5 ms", "NaN", "12\ndone"] {
            assert_eq!(read_score(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_score_expectation_counts_when_reached() {
        assert!(score_met(Better::Lower, 5.0, Some(5.0)));
        assert!(!score_met(Better::Lower, 5.0, Some(5.1)));
        assert!(!score_met(Better::Lower, 5.0, None));
    }

    #[test]
    fn a_trend_keeps_the_best_score_as_its_reference() {
        let two = |v: f64| vec![v, v];
        let t = |v: &[Vec<f64>]| trend(Better::Higher, v);
        assert_eq!(t(&[]), Trend::default());
        assert_eq!(t(&[two(1.0)]).last, None);
        let up = t(&[two(1.0), two(2.0)]);
        assert_eq!((up.last, up.reference), (Some(Change::Better), 1));
        // Worse twice: the first landing that made it worse stays the one to look at.
        let down = t(&[two(3.0), vec![], two(2.0), two(1.0)]);
        assert_eq!(down.last, Some(Change::Worse));
        assert_eq!((down.reference, down.worse_from), (0, Some(2)));
        let back = t(&[two(3.0), two(2.0), two(3.0)]);
        assert_eq!((back.last, back.worse_from), (Some(Change::Flat), None));
        // One run of a noisy score proves nothing.
        assert_eq!(t(&[two(3.0), vec![1.0]]).last, Some(Change::Unknown));
    }
}
