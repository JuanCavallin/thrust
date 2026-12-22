//! Files likely to change for a request, ranked before any plan exists: the request's words
//! matched against each file's path and exported names, plus the files past landings with a
//! similar subject changed. Pure and deterministic; the caller supplies the history.

use std::collections::{BTreeMap, BTreeSet};

use super::ArchMap;

/// One past landing: its subject line and the files it changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Landing {
    pub subject: String,
    pub files: Vec<String>,
}

/// Which evidence ranked a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    Name,
    History,
    Both,
}

impl Why {
    pub fn label(self) -> &'static str {
        match self {
            Why::Name => "name",
            Why::History => "history",
            Why::Both => "name+history",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Likely {
    pub path: String,
    pub score: f64,
    pub why: Why,
}

const STOP: &[&str] = &[
    "the", "and", "for", "with", "from", "into", "via", "when", "not", "its", "this", "that",
    "are", "use", "make", "new", "add", "fix", "support", "set", "get", "all", "per", "one",
    "each", "only", "now", "can", "has", "have", "out", "own", "any", "but", "src", "lib", "mod",
    "index", "main", "test", "tests",
];

/// Lowercase word stems of `text`, splitting camelCase, snake_case, kebab-case and paths.
pub fn words(text: &str) -> BTreeSet<String> {
    let mut spaced = String::with_capacity(text.len() + 8);
    let mut prev: Option<char> = None;
    for ch in text.chars() {
        if ch.is_uppercase() && prev.is_some_and(|p| p.is_lowercase() || p.is_ascii_digit()) {
            spaced.push(' ');
        }
        spaced.push(ch);
        prev = Some(ch);
    }
    spaced
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|w| w.chars().count() > 2 && !STOP.contains(&w.as_str()))
        .map(|w| stem(&w))
        .collect()
}

fn stem(word: &str) -> String {
    for suffix in ["ing", "ers", "er", "es", "ed", "s"] {
        if let Some(root) = word.strip_suffix(suffix)
            && root.chars().count() >= 3
        {
            return root.to_owned();
        }
    }
    word.to_owned()
}

fn idf(n: usize, df: usize) -> f64 {
    ((n as f64 + 1.0) / (df as f64 + 1.0)).ln()
}

/// At most `limit` non-test files of `map`, best first (ties by path), each with a positive
/// score. Name and history evidence are each scaled to a best of 1 and then summed.
pub fn likely_files(
    map: &ArchMap,
    request: &str,
    history: &[Landing],
    limit: usize,
) -> Vec<Likely> {
    let query = words(request);
    if query.is_empty() || limit == 0 {
        return Vec::new();
    }
    let sources: Vec<_> = map.files.iter().filter(|f| !f.is_test).collect();
    let known: BTreeSet<&str> = sources.iter().map(|f| f.path.as_str()).collect();

    // Name evidence: path segments, the file name (double weight) and exported names.
    let terms: Vec<(BTreeSet<String>, BTreeSet<String>)> = sources
        .iter()
        .map(|f| {
            let name = f.path.rsplit('/').next().unwrap_or(&f.path);
            let mut all = words(&f.path);
            for export in &f.exports {
                all.extend(words(export));
            }
            (all, words(name))
        })
        .collect();
    let mut df: BTreeMap<&str, usize> = BTreeMap::new();
    for (all, _) in &terms {
        for w in all {
            if query.contains(w) {
                *df.entry(w.as_str()).or_default() += 1;
            }
        }
    }
    let mut name = vec![0.0; sources.len()];
    for (i, (all, base)) in terms.iter().enumerate() {
        for w in all.intersection(&query) {
            let weight = if base.contains(w) { 2.0 } else { 1.0 };
            name[i] += weight * idf(sources.len(), df[w.as_str()]);
        }
    }

    // History evidence: landings whose subject shares rare words with the request.
    let subjects: Vec<BTreeSet<String>> = history.iter().map(|l| words(&l.subject)).collect();
    let mut sdf: BTreeMap<&str, usize> = BTreeMap::new();
    for s in &subjects {
        for w in s.intersection(&query) {
            *sdf.entry(w.as_str()).or_default() += 1;
        }
    }
    let mut past: BTreeMap<&str, f64> = BTreeMap::new();
    for (landing, s) in history.iter().zip(&subjects) {
        let score: f64 = s
            .intersection(&query)
            .map(|w| idf(history.len(), sdf[w.as_str()]))
            .sum();
        let files: Vec<_> = landing
            .files
            .iter()
            .filter(|p| known.contains(p.as_str()))
            .collect();
        if score <= 0.0 || files.is_empty() {
            continue;
        }
        let share = score / (files.len() as f64).sqrt();
        for path in files {
            *past.entry(path.as_str()).or_default() += share;
        }
    }

    let top = |xs: &mut dyn Iterator<Item = f64>| xs.fold(0.0_f64, f64::max);
    let name_max = top(&mut name.iter().copied());
    let past_max = top(&mut past.values().copied());
    let mut out: Vec<Likely> = sources
        .iter()
        .zip(&name)
        .filter_map(|(f, &n)| {
            let n = if name_max > 0.0 { n / name_max } else { 0.0 };
            let h = past.get(f.path.as_str()).map_or(0.0, |&h| h / past_max);
            let why = match (n > 0.0, h > 0.0) {
                (true, true) => Why::Both,
                (true, false) => Why::Name,
                (false, true) => Why::History,
                (false, false) => return None,
            };
            Some(Likely {
                path: f.path.clone(),
                score: n + h,
                why,
            })
        })
        .collect();
    out.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.path.cmp(&b.path))
    });
    out.truncate(limit);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archmap::{FileFacts, Lang, build};
    use crate::coupling::ChurnStats;

    fn file(path: &str, exports: &[&str], is_test: bool) -> FileFacts {
        FileFacts {
            path: path.into(),
            lang: Lang::Other,
            imports: Vec::new(),
            exports: exports.iter().map(|e| (*e).into()).collect(),
            is_test,
            loc: 10,
            complexity: 1,
        }
    }

    fn map() -> ArchMap {
        build(
            vec![
                file(
                    "apps/api/src/core/siblings/relatedEval.ts",
                    &["scoreArms"],
                    false,
                ),
                file("apps/api/src/core/siblings/relatedEval.test.ts", &[], true),
                file("apps/api/src/core/infra/db.ts", &["openDb"], false),
                file("tools/replay/grade.mjs", &["grade"], false),
                file("docs/BENCHMARKS.md", &[], false),
            ],
            Vec::new(),
            &ChurnStats::default(),
        )
    }

    #[test]
    fn words_split_case_and_separators_and_stem() {
        let got = words("Score related-eval arms in relatedEval.ts and the DB_Pool");
        for want in ["score", "relat", "eval", "arm", "pool"] {
            assert!(got.contains(want), "{want} missing from {got:?}");
        }
        assert!(!got.contains("the") && !got.contains("and"));
    }

    #[test]
    fn names_and_exports_rank_the_matching_source_and_skip_tests() {
        let got = likely_files(&map(), "Score related-eval arms on answered cases", &[], 3);
        assert_eq!(got[0].path, "apps/api/src/core/siblings/relatedEval.ts");
        assert_eq!(got[0].why, Why::Name);
        assert!(got.iter().all(|l| !l.path.ends_with(".test.ts")));
        assert!(likely_files(&map(), "the and for", &[], 3).is_empty());
    }

    #[test]
    fn history_adds_files_that_similar_landings_changed() {
        let history = [
            Landing {
                subject: "Benchmark numbers for answered cases".into(),
                files: vec!["docs/BENCHMARKS.md".into(), "gone.rs".into()],
            },
            Landing {
                subject: "Pool the database".into(),
                files: vec!["apps/api/src/core/infra/db.ts".into()],
            },
        ];
        let got = likely_files(
            &map(),
            "Score related-eval arms on answered cases",
            &history,
            5,
        );
        let docs = got
            .iter()
            .find(|l| l.path == "docs/BENCHMARKS.md")
            .expect("history file");
        assert_eq!(docs.why, Why::History);
        assert!(
            got.iter()
                .all(|l| l.path != "gone.rs" && l.path != "apps/api/src/core/infra/db.ts")
        );
        assert_eq!(
            likely_files(&map(), "Score arms", &history, 5),
            likely_files(&map(), "Score arms", &history, 5)
        );
    }
}
