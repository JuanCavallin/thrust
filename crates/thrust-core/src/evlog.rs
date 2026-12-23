//! The evidence log's rules: what a prediction is, how it settles, and what an entry about
//! thrust itself may say when it was made in another repository. Pure; the rows live in
//! `log_entries`.

/// Longest lesson, in characters.
pub const MAX_LESSON_CHARS: usize = 300;

macro_rules! names {
    ($(#[$m:meta])* $t:ident { $($v:ident => $s:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
        pub enum $t { $(#[serde(rename = $s)] $v),+ }
        impl $t {
            pub fn as_str(self) -> &'static str { match self { $($t::$v => $s),+ } }
            pub fn parse(s: &str) -> Option<$t> { match s { $($s => Some($t::$v),)+ _ => None } }
        }
    };
}
pub(crate) use names;

names!(
    /// What an entry is about: the repository's code, or thrust's own process.
    Subject { Repo => "repo", Thrust => "thrust" });
names!(EntryKind { Change => "change", Decision => "decision", Study => "study", Tune => "tune" });
names!(
    /// The side of the threshold the prediction expects.
    Direction { AtMost => "at_most", AtLeast => "at_least" });
names!(Verdict { Hit => "hit", Miss => "miss", Inconclusive => "inconclusive" });

/// When a prediction is checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    /// At an RFC 3339 time.
    Date(String),
    /// After this many landings since the entry (or since its board finished).
    Landings(u32),
    /// When the study run with this key is collected.
    Study(String),
    /// After this many boards since the entry.
    Boards(u32),
}

impl Check {
    pub fn parse(s: &str) -> Option<Check> {
        let (kind, v) = s.split_once(':')?;
        let n = || v.parse::<u32>().ok().filter(|n| *n > 0);
        match kind {
            "date" if !v.is_empty() => Some(Check::Date(v.to_owned())),
            "study" if !v.is_empty() => Some(Check::Study(v.to_owned())),
            "landings" => n().map(Check::Landings),
            "boards" => n().map(Check::Boards),
            _ => None,
        }
    }
}

impl std::fmt::Display for Check {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Check::Date(v) => write!(f, "date:{v}"),
            Check::Study(v) => write!(f, "study:{v}"),
            Check::Landings(n) => write!(f, "landings:{n}"),
            Check::Boards(n) => write!(f, "boards:{n}"),
        }
    }
}

/// What an entry expects, stated before the work starts.
#[derive(Debug, Clone, PartialEq)]
pub struct Prediction {
    pub metric: String,
    pub direction: Direction,
    pub threshold: f64,
    pub check: Check,
}

/// The verdict on what was observed; nothing (or not a number) observed decides nothing.
pub fn settle(p: &Prediction, observed: Option<f64>) -> Verdict {
    match observed {
        Some(v) if !v.is_nan() => {
            let hit = match p.direction {
                Direction::AtMost => v <= p.threshold,
                Direction::AtLeast => v >= p.threshold,
            };
            if hit { Verdict::Hit } else { Verdict::Miss }
        }
        _ => Verdict::Inconclusive,
    }
}

/// Whether `s` is a class name: the only text an entry about thrust may carry out of another
/// repository. A path, a title or code never fits (no `/`, `\`, space or `.`).
pub fn is_class(s: &str) -> bool {
    (1..=80).contains(&s.len())
        && s.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b':')
        })
}

/// Whether `s` is `<class>=<number>`: a count or a timing.
pub fn is_count(s: &str) -> bool {
    s.split_once('=')
        .is_some_and(|(k, v)| is_class(k) && v.parse::<f64>().is_ok_and(f64::is_finite))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(direction: Direction, threshold: f64) -> Prediction {
        Prediction {
            metric: "m".into(),
            direction,
            threshold,
            check: Check::Landings(10),
        }
    }

    #[test]
    fn a_prediction_settles_on_its_side_of_the_threshold() {
        for (d, t, seen, want) in [
            (Direction::AtMost, 0.0, Some(0.0), Verdict::Hit),
            (Direction::AtMost, 0.0, Some(1.0), Verdict::Miss),
            (Direction::AtLeast, 0.5, Some(0.5), Verdict::Hit),
            (Direction::AtLeast, 0.5, Some(0.4), Verdict::Miss),
            (Direction::AtLeast, 0.5, None, Verdict::Inconclusive),
            (
                Direction::AtMost,
                0.5,
                Some(f64::NAN),
                Verdict::Inconclusive,
            ),
        ] {
            assert_eq!(settle(&p(d, t), seen), want, "{d:?} {t} {seen:?}");
        }
    }

    #[test]
    fn a_check_round_trips_and_rejects_the_rest() {
        for s in [
            "date:2026-12-22T00:00:00Z",
            "landings:10",
            "study:ab",
            "boards:1",
        ] {
            assert_eq!(Check::parse(s).unwrap().to_string(), s);
        }
        for s in ["", "landings:0", "landings:x", "date:", "soon", "week:1"] {
            assert_eq!(Check::parse(s), None, "{s}");
        }
    }

    #[test]
    fn only_classes_counts_and_timings_leave_a_repo() {
        assert!(is_class("infra:disk-full"));
        for s in ["", "src/a.rs", "Fix the login", "a.rs", "c:\\x", "Title"] {
            assert!(!is_class(s), "{s}");
        }
        assert!(is_count("tasks=3") && is_count("minutes=1.5"));
        for s in ["tasks", "tasks=many", "a b=1", "n=inf"] {
            assert!(!is_count(s), "{s}");
        }
    }
}
