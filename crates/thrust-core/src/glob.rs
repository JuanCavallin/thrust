//! Repo-path globs: `**` as a whole segment is zero or more directories, `*` and `?` stay
//! within one segment, `{a,b}` alternates (nested braces allowed). A glob without a slash
//! means `**/<glob>`, a basename anywhere, in both matching and overlap (spec §9.2).
//!
//! Braces are expanded once at parse time, so matching and overlap work on plain segment
//! lists. `**` inside a segment (`a**`) is the same as `*`: it never crosses a slash.

use crate::scope::{ScopeError, normalize_rel, split_repo};

/// Most alternatives one glob may expand to. A brace product past this is refused rather
/// than built, so a hostile scope cannot blow up memory.
pub const MAX_ALTERNATIVES: usize = 256;

/// Longest glob accepted, in bytes. Bounds parse time on a hostile scope.
pub const MAX_GLOB_LEN: usize = 4096;

/// Deepest brace nesting accepted. Parsing recurses per `{`, so this bounds the stack:
/// a gate that overflowed its stack would abort instead of deciding.
pub const MAX_BRACE_DEPTH: usize = 32;

/// One parsed glob, optionally qualified with its repo (`api:src/**`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Glob {
    source: String,
    repo: Option<String>,
    /// Brace alternatives, each a list of segments; a slash-less alternative already
    /// starts with `**`. Lowercased when parsed with `fold_case`.
    alts: Vec<Vec<String>>,
}

impl Glob {
    /// Parse and validate `raw`. Each brace alternative must be a valid repo-relative
    /// path, so `{..,src}/x` and `{/etc,src}` are refused like `../x` and `/etc`.
    pub fn parse(raw: &str, fold_case: bool) -> Result<Glob, ScopeError> {
        if raw.is_empty() {
            return Err(ScopeError::Empty);
        }
        if raw.contains('\0') {
            return Err(ScopeError::Nul);
        }
        if raw.contains('\\') {
            return Err(ScopeError::Backslash);
        }
        let (repo, rest) = split_repo(raw);
        // Slash-less is decided on the glob as written, before `./` stripping and brace
        // expansion, as TS does: `./foo.ts`, `foo/` and `{a,b/c}` stay anchored, so a
        // scope never widens to a basename anywhere by accident.
        let basename = !rest.contains('/');
        let mut alts = Vec::new();
        for alt in expand_braces(rest)? {
            let norm = normalize_rel(&alt)?;
            let norm = if fold_case { norm.to_lowercase() } else { norm };
            let mut segs: Vec<String> = norm.split('/').map(str::to_owned).collect();
            if basename {
                segs.insert(0, "**".to_owned());
            }
            alts.push(segs);
        }
        Ok(Glob {
            source: raw.to_owned(),
            repo: repo.map(str::to_owned),
            alts,
        })
    }

    /// The glob as written.
    pub fn as_str(&self) -> &str {
        &self.source
    }

    /// The repo qualifier, if any.
    pub fn repo(&self) -> Option<&str> {
        self.repo.as_deref()
    }

    /// A single unqualified literal, already anchored and normalized.
    pub(crate) fn exact_path(&self) -> Option<String> {
        let [segments] = self.alts.as_slice() else {
            return None;
        };
        (self.repo.is_none() && !segments.iter().any(|seg| is_wild(seg)))
            .then(|| segments.join("/"))
    }

    pub(crate) fn folded(&self) -> Glob {
        Glob {
            source: self.source.clone(),
            repo: self.repo.clone(),
            alts: self
                .alts
                .iter()
                .map(|a| a.iter().map(|s| s.to_lowercase()).collect())
                .collect(),
        }
    }

    /// Does this glob match a path given as its repo and segments (already folded when
    /// the glob is)? A qualified glob matches only its repo; an unqualified one matches
    /// the path part of any path.
    pub(crate) fn matches_parts(&self, repo: Option<&str>, segs: &[&str]) -> bool {
        if self.repo.is_some() && self.repo.as_deref() != repo {
            return false;
        }
        self.alts.iter().any(|alt| path_matches(alt, segs))
    }

    /// Could some path match both globs? Conservative: true when unsure.
    pub(crate) fn overlaps(&self, other: &Glob) -> bool {
        if let (Some(a), Some(b)) = (&self.repo, &other.repo)
            && a != b
        {
            return false;
        }
        self.alts
            .iter()
            .any(|a| other.alts.iter().any(|b| seg_lists_overlap(a, b)))
    }
}

/// `{a,b}x` -> `["ax", "bx"]`, nested braces recursively. A `}` or `,` outside braces is
/// literal. Refuses an unclosed `{`, more than [`MAX_ALTERNATIVES`] results, more than
/// [`MAX_GLOB_LEN`] bytes and nesting deeper than [`MAX_BRACE_DEPTH`].
pub fn expand_braces(glob: &str) -> Result<Vec<String>, ScopeError> {
    if glob.len() > MAX_GLOB_LEN {
        return Err(ScopeError::TooLong);
    }
    let chars: Vec<char> = glob.chars().collect();
    let mut i = 0;
    let seq = parse_seq(&chars, &mut i, 0)?;
    expand_seq(&seq)
}

enum Token {
    Lit(String),
    Alt(Vec<Vec<Token>>),
}

/// Read tokens until the end, or (inside braces, `depth > 0`) until an unconsumed `,` or `}`.
fn parse_seq(chars: &[char], i: &mut usize, depth: usize) -> Result<Vec<Token>, ScopeError> {
    let nested = depth > 0;
    let mut seq = Vec::new();
    let mut lit = String::new();
    while *i < chars.len() {
        let c = chars[*i];
        if nested && (c == ',' || c == '}') {
            break;
        }
        *i += 1;
        if c != '{' {
            lit.push(c);
            continue;
        }
        if depth >= MAX_BRACE_DEPTH {
            return Err(ScopeError::TooDeep);
        }
        if !lit.is_empty() {
            seq.push(Token::Lit(std::mem::take(&mut lit)));
        }
        let mut options = Vec::new();
        loop {
            options.push(parse_seq(chars, i, depth + 1)?);
            match chars.get(*i) {
                Some(',') => *i += 1,
                Some('}') => {
                    *i += 1;
                    break;
                }
                _ => return Err(ScopeError::UnbalancedBrace),
            }
        }
        seq.push(Token::Alt(options));
    }
    if !lit.is_empty() {
        seq.push(Token::Lit(lit));
    }
    Ok(seq)
}

fn expand_seq(seq: &[Token]) -> Result<Vec<String>, ScopeError> {
    let mut out = vec![String::new()];
    for token in seq {
        match token {
            Token::Lit(s) => out.iter_mut().for_each(|o| o.push_str(s)),
            Token::Alt(options) => {
                let mut choices = Vec::new();
                for opt in options {
                    choices.extend(expand_seq(opt)?);
                    if choices.len() > MAX_ALTERNATIVES {
                        return Err(ScopeError::TooManyAlternatives);
                    }
                }
                // Check the product before building it.
                if out.len().saturating_mul(choices.len()) > MAX_ALTERNATIVES {
                    return Err(ScopeError::TooManyAlternatives);
                }
                out = out
                    .iter()
                    .flat_map(|o| choices.iter().map(move |c| format!("{o}{c}")))
                    .collect();
            }
        }
    }
    Ok(out)
}

fn is_wild(seg: &str) -> bool {
    seg.contains(['*', '?'])
}

/// One segment against one name: `*` is any run of characters, `?` exactly one.
fn seg_matches(pat: &str, name: &str) -> bool {
    if !pat.contains(['*', '?']) {
        return pat == name;
    }
    let pat: Vec<char> = pat.chars().collect();
    let name: Vec<char> = name.chars().collect();
    let (mut p, mut n) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        if p < pat.len() && pat[p] == '*' {
            star = Some((p, n));
            p += 1;
        } else if p < pat.len() && (pat[p] == '?' || pat[p] == name[n]) {
            p += 1;
            n += 1;
        } else if let Some((sp, sn)) = star {
            p = sp + 1;
            n = sn + 1;
            star = Some((sp, sn + 1));
        } else {
            return false;
        }
    }
    pat[p..].iter().all(|&c| c == '*')
}

/// Segments of a glob against segments of a path. A `**` segment is zero or more
/// segments, except a trailing one, which needs at least one (`src/**` is not `src`).
fn path_matches(glob: &[String], path: &[&str]) -> bool {
    if !glob.iter().any(|seg| seg == "**") {
        return glob.len() == path.len()
            && glob
                .iter()
                .zip(path)
                .all(|(seg, name)| seg_matches(seg, name));
    }
    let cols = path.len() + 1;
    let mut memo: Vec<Option<bool>> = vec![None; (glob.len() + 1) * cols];
    fn go(
        g: &[String],
        p: &[&str],
        i: usize,
        j: usize,
        cols: usize,
        memo: &mut [Option<bool>],
    ) -> bool {
        if let Some(hit) = memo[i * cols + j] {
            return hit;
        }
        let out = if i == g.len() {
            j == p.len()
        } else if g[i] == "**" {
            if i + 1 == g.len() {
                j < p.len()
            } else {
                (j..=p.len()).any(|k| go(g, p, i + 1, k, cols, memo))
            }
        } else {
            j < p.len() && seg_matches(&g[i], p[j]) && go(g, p, i + 1, j + 1, cols, memo)
        };
        memo[i * cols + j] = Some(out);
        out
    }
    go(glob, path, 0, 0, cols, &mut memo)
}

fn literal_prefix(seg: &str) -> &str {
    seg.find(['*', '?']).map_or(seg, |i| &seg[..i])
}

fn literal_suffix(seg: &str) -> &str {
    seg.rfind(['*', '?']).map_or(seg, |i| &seg[i + 1..])
}

/// Could one name match both segment patterns? Two wildcard segments overlap when their
/// literal prefixes are prefix-compatible and their literal suffixes suffix-compatible:
/// any shared name has both, so this never says no wrongly.
fn segs_overlap(a: &str, b: &str) -> bool {
    match (is_wild(a), is_wild(b)) {
        (false, false) => a == b,
        (false, true) => seg_matches(b, a),
        (true, false) => seg_matches(a, b),
        (true, true) => {
            let (pa, pb) = (literal_prefix(a), literal_prefix(b));
            let (sa, sb) = (literal_suffix(a), literal_suffix(b));
            (pa.starts_with(pb) || pb.starts_with(pa)) && (sa.ends_with(sb) || sb.ends_with(sa))
        }
    }
}

/// Match two segment lists against each other, backtracking over `**` on either side
/// (treated as zero or more segments everywhere, a superset of the match rule).
fn seg_lists_overlap(a: &[String], b: &[String]) -> bool {
    let cols = b.len() + 1;
    let mut memo: Vec<Option<bool>> = vec![None; (a.len() + 1) * cols];
    fn go(
        a: &[String],
        b: &[String],
        i: usize,
        j: usize,
        cols: usize,
        memo: &mut [Option<bool>],
    ) -> bool {
        if let Some(hit) = memo[i * cols + j] {
            return hit;
        }
        let out = if i == a.len() && j == b.len() {
            true
        } else if i < a.len() && a[i] == "**" {
            go(a, b, i + 1, j, cols, memo) || (j < b.len() && go(a, b, i, j + 1, cols, memo))
        } else if j < b.len() && b[j] == "**" {
            go(a, b, i, j + 1, cols, memo) || (i < a.len() && go(a, b, i + 1, j, cols, memo))
        } else if i == a.len() || j == b.len() {
            false
        } else {
            segs_overlap(&a[i], &b[j]) && go(a, b, i + 1, j + 1, cols, memo)
        };
        memo[i * cols + j] = Some(out);
        out
    }
    go(a, b, 0, 0, cols, &mut memo)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_segment_matcher() {
        assert!(seg_matches("*.ts", "a.ts"));
        assert!(seg_matches("a*b*c", "aXbYc"));
        assert!(!seg_matches("a*b*c", "aXbY"));
        assert!(seg_matches("a**", "abc"));
        assert!(seg_matches("?", "a"));
        assert!(!seg_matches("?", ""));
        assert!(seg_matches("*", ""));
    }

    #[test]
    fn glob_literal_affixes() {
        assert_eq!(literal_prefix("ab*c?d"), "ab");
        assert_eq!(literal_suffix("ab*c?d"), "d");
        assert_eq!(literal_prefix("abc"), "abc");
    }
}
