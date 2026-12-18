//! What the board learned from past runs (gate rules, judge shadow results). Pure.
//!
//! Contract: the module exists so later tasks add to it without touching `lib.rs`.
//!
//! **Needed pairs** (`.thrust/learned.json`, committed): "task scopes that touch X also needed
//! Y". Two sources: scope misses (a gate refusal, a `task update --scope` widening, a follow-up
//! task proposed from a task), each giving the missing paths Y against the scope X the task
//! had, and git co-change pairs (`crate::coupling`) at or above a degree. `plan lint` suggests Y
//! (`LEARNED_PAIR`, a warning) for a scope that has X and not Y. The file is deterministic
//! (pairs sorted) and bounded ([`MAX_PAIRS`]).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::coupling::Coupling;
use crate::scope::{Scope, to_repo_path};

/// The committed file, relative to the repo root.
pub const LEARNED_FILE: &str = ".thrust/learned.json";
/// The file's format version.
pub const LEARNED_VERSION: u32 = 1;
/// Pairs the file keeps at most: the strongest first.
pub const MAX_PAIRS: usize = 200;
/// Co-change pairs below this degree are not learned.
pub const MIN_COCHANGE_DEGREE: u32 = 40;
/// Pairs one scope miss contributes at most (its scope entries times the missing paths).
const MAX_PER_MISS: usize = 50;

/// Where a pair was learned.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PairSource {
    /// A task that touched `when` needed `needed` and lacked it.
    ScopeMiss,
    /// The two files change together in git history.
    CoChange,
}

/// "A scope that touches `when` also needs `needed`."
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NeededPair {
    /// A scope entry (glob or path) the task had.
    pub when: String,
    /// A path or glob it needed.
    pub needed: String,
    pub source: PairSource,
    /// Scope misses seen, or the co-change degree (0 to 100).
    pub weight: u32,
}

/// `.thrust/learned.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Learned {
    pub version: u32,
    pub pairs: Vec<NeededPair>,
}

impl Default for Learned {
    fn default() -> Self {
        Learned {
            version: LEARNED_VERSION,
            pairs: Vec::new(),
        }
    }
}

/// One scope miss: the scope the task had and the paths it needed outside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopeMiss {
    pub scope: Vec<String>,
    pub needed: Vec<String>,
}

/// `text` as a learned file; `Err` names what is wrong.
pub fn parse(text: &str) -> Result<Learned, String> {
    serde_json::from_str(text).map_err(|e| e.to_string())
}

/// The file's text: pretty JSON with a final newline, pairs as given.
pub fn render(l: &Learned) -> String {
    serde_json::to_string_pretty(l).expect("learned pairs serialize") + "\n"
}

/// Whether `path` (a literal repo path) is matched by one of `scope`'s entries, or equals one.
fn covered(scope: &[String], path: &str, fold_case: bool) -> bool {
    if scope.iter().any(|s| s == path) {
        return true;
    }
    let (Ok(s), Ok(p)) = (Scope::parse(scope, fold_case), to_repo_path(path)) else {
        return false;
    };
    s.matches(&p)
}

/// The learned pairs from `misses` and `cochange`, merged with `prior` (the file as it was):
/// a scope-miss pair keeps the larger count of the two (the misses are recounted from the whole
/// history each time), co-change pairs come from `cochange` when it has any, else from `prior`.
/// Pairs with `when == needed` are dropped. The strongest [`MAX_PAIRS`] are kept (scope misses
/// by count, then co-change by degree, then by paths), and the result is sorted by `when`,
/// `needed` and source, so the same inputs always write the same file.
pub fn build(misses: &[ScopeMiss], cochange: &[Coupling], prior: &Learned) -> Learned {
    let mut miss: BTreeMap<(String, String), u32> = BTreeMap::new();
    for m in misses {
        let mut n = 0;
        'miss: for w in &m.scope {
            for y in &m.needed {
                if w == y || covered(std::slice::from_ref(w), y, false) {
                    continue;
                }
                if n == MAX_PER_MISS {
                    break 'miss;
                }
                n += 1;
                *miss.entry((w.clone(), y.clone())).or_insert(0) += 1;
            }
        }
    }
    for p in prior
        .pairs
        .iter()
        .filter(|p| p.source == PairSource::ScopeMiss)
    {
        let e = miss.entry((p.when.clone(), p.needed.clone())).or_insert(0);
        *e = (*e).max(p.weight);
    }
    let mut co: BTreeMap<(String, String), u32> = BTreeMap::new();
    if cochange.is_empty() {
        for p in prior
            .pairs
            .iter()
            .filter(|p| p.source == PairSource::CoChange)
        {
            co.insert((p.when.clone(), p.needed.clone()), p.weight);
        }
    } else {
        for c in cochange.iter().filter(|c| c.degree >= MIN_COCHANGE_DEGREE) {
            // Co-change is symmetric: one pair per file, the other as `needed`.
            for (w, y) in [(&c.a, &c.b), (&c.b, &c.a)] {
                let e = co.entry((w.clone(), y.clone())).or_insert(0);
                *e = (*e).max(c.degree);
            }
        }
    }
    let mut pairs: Vec<NeededPair> = miss
        .into_iter()
        .map(|((when, needed), weight)| NeededPair {
            when,
            needed,
            source: PairSource::ScopeMiss,
            weight,
        })
        .chain(co.into_iter().map(|((when, needed), weight)| NeededPair {
            when,
            needed,
            source: PairSource::CoChange,
            weight,
        }))
        .filter(|p| p.when != p.needed)
        .collect();
    pairs.sort_by(|x, y| {
        x.source
            .cmp(&y.source)
            .then(y.weight.cmp(&x.weight))
            .then_with(|| x.when.cmp(&y.when))
            .then_with(|| x.needed.cmp(&y.needed))
    });
    pairs.truncate(MAX_PAIRS);
    pairs.sort_by(|x, y| {
        x.when
            .cmp(&y.when)
            .then_with(|| x.needed.cmp(&y.needed))
            .then(x.source.cmp(&y.source))
    });
    Learned {
        version: LEARNED_VERSION,
        pairs,
    }
}

/// Whether `scope` has `path`: an equal entry, or an entry matching it (as [`suggestions`]
/// judges it).
pub fn scope_has(scope: &[String], path: &str, fold_case: bool) -> bool {
    covered(scope, path, fold_case)
}

/// The pairs `scope` triggers: it has `when` (an equal entry, or a literal `when` it matches)
/// and lacks `needed` (no equal entry, and a literal `needed` it does not match). One pair per
/// `needed`, the strongest.
pub fn suggestions<'l>(l: &'l Learned, scope: &[String], fold_case: bool) -> Vec<&'l NeededPair> {
    let mut best: BTreeMap<&str, &NeededPair> = BTreeMap::new();
    for p in &l.pairs {
        if !covered(scope, &p.when, fold_case) || covered(scope, &p.needed, fold_case) {
            continue;
        }
        let e = best.entry(p.needed.as_str()).or_insert(p);
        if (p.source, std::cmp::Reverse(p.weight)) < (e.source, std::cmp::Reverse(e.weight)) {
            *e = p;
        }
    }
    best.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn misses_and_cochange_build_a_sorted_bounded_file() {
        let misses = vec![
            ScopeMiss {
                scope: s(&["src/a.rs"]),
                needed: s(&["src/lib.rs"]),
            },
            ScopeMiss {
                scope: s(&["src/a.rs", "src/**"]),
                needed: s(&["src/lib.rs", "docs/a.md"]),
            },
        ];
        let co = vec![Coupling {
            a: "src/a.rs".into(),
            b: "tests/a.rs".into(),
            shared: 4,
            degree: 80,
        }];
        let l = build(&misses, &co, &Learned::default());
        let got: Vec<(&str, &str, PairSource, u32)> = l
            .pairs
            .iter()
            .map(|p| (p.when.as_str(), p.needed.as_str(), p.source, p.weight))
            .collect();
        assert_eq!(
            got,
            [
                ("src/**", "docs/a.md", PairSource::ScopeMiss, 1),
                ("src/a.rs", "docs/a.md", PairSource::ScopeMiss, 1),
                ("src/a.rs", "src/lib.rs", PairSource::ScopeMiss, 2),
                ("src/a.rs", "tests/a.rs", PairSource::CoChange, 80),
                ("tests/a.rs", "src/a.rs", PairSource::CoChange, 80),
            ]
        );
        // Same inputs, same file; parse round-trips.
        assert_eq!(render(&build(&misses, &co, &l)), render(&l));
        assert_eq!(parse(&render(&l)).unwrap(), l);
    }

    #[test]
    fn the_file_keeps_the_strongest_pairs() {
        let misses: Vec<ScopeMiss> = (0..300)
            .map(|i| ScopeMiss {
                scope: s(&["src/x.rs"]),
                needed: vec![format!("src/n{i:03}.rs")],
            })
            .chain(std::iter::repeat_n(
                ScopeMiss {
                    scope: s(&["src/x.rs"]),
                    needed: s(&["src/hot.rs"]),
                },
                3,
            ))
            .collect();
        let l = build(&misses, &[], &Learned::default());
        assert_eq!(l.pairs.len(), MAX_PAIRS);
        assert!(
            l.pairs
                .iter()
                .any(|p| p.needed == "src/hot.rs" && p.weight == 3)
        );
    }

    #[test]
    fn a_scope_with_x_and_without_y_gets_y() {
        let l = build(
            &[ScopeMiss {
                scope: s(&["src/a.rs"]),
                needed: s(&["src/lib.rs"]),
            }],
            &[],
            &Learned::default(),
        );
        let hit = suggestions(&l, &s(&["src/a.rs"]), false);
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].needed, "src/lib.rs");
        // A glob covering X also triggers; one covering Y too settles it.
        assert_eq!(suggestions(&l, &s(&["src/a.*"]), false).len(), 1);
        assert_eq!(suggestions(&l, &s(&["src/*.rs"]), false).len(), 0);
        assert_eq!(
            suggestions(&l, &s(&["src/a.rs", "src/lib.rs"]), false).len(),
            0
        );
        assert_eq!(suggestions(&l, &s(&["src/b.rs"]), false).len(), 0);
    }
}
