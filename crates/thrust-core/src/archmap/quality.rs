//! Advisory Rust source checks. Reuse the architecture map's comment and literal handling.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;

use super::{extract::is_ident_char, rust};

const WIDTH: usize = 40;
const FACTOR: u64 = 0x100000001b3;
/// Tokens in a repeat worth a task of its own: some 15 to 20 lines, well over the error handling
/// and table rows that Go repeats by habit.
const LONG: usize = 150;

#[derive(Clone, Copy)]
pub struct Location<'a> {
    pub path: &'a str,
    pub lines: RangeLines,
}

#[derive(Clone, Copy)]
pub struct RangeLines {
    pub start: usize,
    pub end: usize,
}

impl RangeLines {
    fn touches(self, edited: &[Range<usize>]) -> bool {
        edited
            .iter()
            .any(|r| r.start <= self.end && self.start < r.end)
    }
}

fn tokens(line: &str) -> impl Iterator<Item = &str> {
    let mut rest = line;
    std::iter::from_fn(move || {
        rest = rest.trim_start();
        let first = rest.chars().next()?;
        let len = if is_ident_char(first) {
            rest.find(|c| !is_ident_char(c)).unwrap_or(rest.len())
        } else if rest.starts_with("::") {
            2
        } else {
            first.len_utf8()
        };
        let (token, tail) = rest.split_at(len);
        rest = tail;
        Some(token)
    })
}

fn windows<const W: usize>(text: &str, mut visit: impl FnMut(u64, usize, RangeLines)) {
    let lines = rust::code_lines(text);
    let leading = FACTOR.wrapping_pow((W - 1) as u32);
    let mut buffer = [(0u64, 0); W];
    let mut hash = 0u64;
    for (i, (line, token)) in lines
        .iter()
        .enumerate()
        .flat_map(|(i, line)| tokens(line).map(move |token| (i + 1, token)))
        .enumerate()
    {
        let mut hasher = DefaultHasher::new();
        token.hash(&mut hasher);
        let next = i % W;
        let token_hash = hasher.finish();
        hash = hash
            .wrapping_sub(buffer[next].0.wrapping_mul(leading))
            .wrapping_mul(FACTOR)
            .wrapping_add(token_hash);
        buffer[next] = (token_hash, line);
        if i + 1 >= W {
            let start = buffer[(next + 1) % W].1;
            if line >= start + 3 {
                visit(hash, i, RangeLines { start, end: line });
            }
        }
    }
}

#[derive(Default)]
struct Occurrences<'a> {
    count: usize,
    last: Option<(&'a str, usize)>,
    first: Option<Location<'a>>,
    edited: Option<Location<'a>>,
    pair: Option<(Location<'a>, Location<'a>)>,
}

impl<'a> Occurrences<'a> {
    fn add<const W: usize>(&mut self, path: &'a str, at: usize, lines: RangeLines, edited: bool) {
        if self
            .last
            .is_some_and(|(p, prev)| p == path && at - prev < W)
        {
            return;
        }
        self.last = Some((path, at));
        self.count += 1;
        let here = Location { path, lines };
        if self.pair.is_none() {
            self.pair = if edited {
                self.first.map(|first| (here, first))
            } else {
                self.edited.map(|changed| (changed, here))
            };
        }
        self.first.get_or_insert(here);
        if edited {
            self.edited.get_or_insert(here);
        }
    }
}

/// New occurrences of identical normalized token runs. Count across each entire tree to
/// suppress moves, row shifts, and old clones while catching additional copies.
pub fn clones<'a>(
    base: &BTreeMap<String, String>,
    head: &'a BTreeMap<String, String>,
    edits: &BTreeMap<String, Vec<Range<usize>>>,
    limit: usize,
) -> Vec<(Location<'a>, Location<'a>)> {
    repeats::<WIDTH>(base, head, edits, limit)
}

/// [`clones`] of [`LONG`] tokens or more.
pub fn long_clones<'a>(
    base: &BTreeMap<String, String>,
    head: &'a BTreeMap<String, String>,
    edits: &BTreeMap<String, Vec<Range<usize>>>,
    limit: usize,
) -> Vec<(Location<'a>, Location<'a>)> {
    repeats::<LONG>(base, head, edits, limit)
}

fn repeats<'a, const W: usize>(
    base: &BTreeMap<String, String>,
    head: &'a BTreeMap<String, String>,
    edits: &BTreeMap<String, Vec<Range<usize>>>,
    limit: usize,
) -> Vec<(Location<'a>, Location<'a>)> {
    let mut relevant = HashMap::<_, (Occurrences<'_>, Occurrences<'_>)>::new();
    let mut order = Vec::new();
    for (path, edited) in edits {
        if let Some(text) = head.get(path) {
            windows::<W>(text, |hash, _, lines| {
                if lines.touches(edited) {
                    relevant.entry(hash).or_insert_with(|| {
                        order.push(hash);
                        Default::default()
                    });
                }
            });
        }
    }
    if relevant.is_empty() {
        return Vec::new();
    }
    for (path, text) in base {
        windows::<W>(text, |hash, at, lines| {
            if let Some((before, _)) = relevant.get_mut(&hash) {
                before.add::<W>(path, at, lines, false);
            }
        });
    }
    for (path, text) in head {
        windows::<W>(text, |hash, at, lines| {
            if let Some((_, after)) = relevant.get_mut(&hash) {
                let edited = edits.get(path).is_some_and(|r| lines.touches(r));
                after.add::<W>(path, at, lines, edited);
            }
        });
    }
    let mut seen = BTreeSet::new();
    order
        .into_iter()
        .filter_map(|hash| {
            let (before, after) = &relevant[&hash];
            (after.count > before.count).then_some(after.pair).flatten()
        })
        .filter(|(a, b)| {
            let mut paths = [a.path, b.path];
            paths.sort_unstable();
            seen.insert(paths)
        })
        .take(limit)
        .collect()
}

/// Explicit imports or qualified references to the raw process command in the first three
/// Thrust check modules. An imported alias is flagged at the import, independent of its name.
pub fn raw_process_commands(path: &str, text: &str, edits: &[Range<usize>]) -> Vec<usize> {
    if !matches!(
        path,
        "crates/thrust/src/service/check.rs"
            | "crates/thrust/src/service/verify.rs"
            | "crates/thrust/src/service/verifier.rs"
    ) {
        return Vec::new();
    }
    let lines = rust::code_lines(text);
    let code: Vec<_> = lines
        .iter()
        .enumerate()
        .flat_map(|(i, line)| tokens(line).map(move |t| (t, i + 1)))
        .collect();
    let mut hits = BTreeSet::new();
    for (i, &(token, line)) in code.iter().enumerate() {
        if token == "use"
            && let Some(end) = code[i..].iter().position(|&(t, _)| t == ";")
        {
            let statement = &code[i + 1..i + end];
            let import = statement
                .iter()
                .map(|&(t, _)| t)
                .collect::<Vec<_>>()
                .join(" ");
            let imports = rust::expand_use(&import);
            if imports.iter().any(|p| p == &["std", "process", "Command"])
                && (RangeLines {
                    start: line,
                    end: code[i + end].1,
                })
                .touches(edits)
            {
                hits.insert(line);
            }
        }
        if token == "std"
            && (i < 2
                || code[i - 1].0 != "::"
                || !is_ident_char(code[i - 2].0.chars().next().unwrap_or(' ')))
            && let Some(path) = code.get(i..i + 5)
            && path
                .iter()
                .map(|&(t, _)| t)
                .eq(["std", "::", "process", "::", "Command"])
            && (RangeLines {
                start: line,
                end: path[4].1,
            })
            .touches(edits)
        {
            hits.insert(line);
        }
    }
    hits.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODE: &str = "fn helper(input: &[u16]) -> u32 {\n\
        let mut total = 0u32;\n\
        for n in input.iter().rev() {\n\
            let value = u32::from(*n);\n\
            total = total.wrapping_add(value.saturating_mul(7));\n\
        }\n\
        total ^ 123u32\n\
        }\n";

    #[test]
    fn a_third_copy_is_new_but_a_move_of_a_known_copy_is_quiet() {
        let mut base = BTreeMap::from([("a.rs".into(), CODE.into()), ("b.rs".into(), CODE.into())]);
        let mut head = base.clone();
        head.insert("c.rs".into(), format!("// different formatting\n{CODE}"));
        let edits = BTreeMap::from([("c.rs".into(), std::iter::once(1..10).collect())]);
        let found = clones(&base, &head, &edits, 8);
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].0.path, found[0].1.path), ("c.rs", "a.rs"));
        head.remove("b.rs");
        assert!(clones(&base, &head, &edits, 8).is_empty());
        base.remove("b.rs");
        assert_eq!(clones(&base, &head, &edits, 8).len(), 1);
        let edits = BTreeMap::from([("c.rs".into(), std::iter::once(1..2).collect())]);
        assert!(clones(&base, &head, &edits, 8).is_empty());
    }

    #[test]
    fn a_long_clone_needs_a_long_passage() {
        let long: String = (0..12)
            .map(|n| format!("\tif in[{n}] > limit {{\n\t\ttotal += in[{n}] * weight\n\t}}\n"))
            .collect();
        let long = format!(
            "func sum(in []int, limit, weight int) int {{\n\ttotal := 0\n{long}\treturn total\n}}\n"
        );
        let found = |code: &str| {
            let base = BTreeMap::from([("a.go".to_owned(), code.to_owned())]);
            let mut head = base.clone();
            head.insert("b.go".into(), code.into());
            let edits = BTreeMap::from([("b.go".into(), std::iter::once(1..80).collect())]);
            long_clones(&base, &head, &edits, 8).len()
        };
        assert_eq!(found(&long), 1);
        assert_eq!(found(CODE), 0);
    }

    #[test]
    fn the_process_boundary_matches_qualified_paths_and_aliased_imports() {
        let code = "use std::{process::{Command as Raw}};\n\
            fn check() { std::process::Command::new(\"tool\"); }\n\
            // use std::process::Command;\n\
            use something::Command;\n\
            const DOC: &str = \"std::process::Command\";\n\
            fn other() { something::std::process::Command::new(); }\n";
        let edits: Vec<_> = std::iter::once(1..8).collect();
        let path = "crates/thrust/src/service/check.rs";
        assert_eq!(raw_process_commands(path, code, &edits), [1, 2]);
        assert!(raw_process_commands(path, code, &edits[1..]).is_empty());
        assert!(raw_process_commands("crates/thrust/src/proc/mod.rs", code, &edits).is_empty());
    }
}
