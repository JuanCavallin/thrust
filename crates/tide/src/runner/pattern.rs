//! A small backtracking matcher for the plan-limit patterns ported verbatim from the TS
//! `planLimit.ts`. The dependency list (spec §3) has no regex crate, and these patterns are the
//! only ones the binary needs, so this covers exactly the JavaScript syntax they use:
//! literals, `\s \d \b` and escaped punctuation, `[...]` classes with ranges, `(?:...)` and
//! capturing groups, `|`, `.`, and the quantifiers `? * + {m,n}` with a lazy `?` suffix.
//!
//! Semantics follow a JS regex with the `i` flag and without `u`: matching is byte-wise and
//! ASCII case-insensitive, `\b` and `\d` are ASCII, `.` stops at `\r` and `\n`. `\s` is ASCII
//! whitespace only (JS also counts Unicode spaces; the CLIs' messages use plain spaces).

/// A compiled pattern. Always case-insensitive (every ported pattern carries `/i`).
pub(crate) struct Pattern {
    root: Node,
    groups: usize,
}

/// Byte spans of a match: index 0 is the whole match, then each capturing group in order.
pub(crate) type Captures = Vec<Option<(usize, usize)>>;

enum Node {
    Byte(u8),
    Class {
        ranges: Vec<(u8, u8)>,
        negated: bool,
    },
    Any,
    Space,
    Digit,
    WordBoundary,
    Group(Box<Node>, Option<usize>),
    Alt(Vec<Node>),
    Seq(Vec<Node>),
    Repeat {
        node: Box<Node>,
        min: usize,
        max: usize,
        greedy: bool,
    },
}

impl Pattern {
    /// Compiles `src`. Panics on syntax outside the supported subset: patterns are constants,
    /// and the unit tests compile every one of them.
    pub(crate) fn new(src: &str) -> Pattern {
        let mut p = Parser {
            s: src.as_bytes(),
            i: 0,
            groups: 0,
        };
        let root = p.alt();
        assert!(
            p.i == p.s.len(),
            "unsupported pattern syntax at byte {} of {src:?}",
            p.i
        );
        Pattern {
            root,
            groups: p.groups,
        }
    }

    pub(crate) fn is_match(&self, hay: &str) -> bool {
        self.captures(hay).is_some()
    }

    /// The leftmost match, as JS `exec` finds it.
    pub(crate) fn captures(&self, hay: &str) -> Option<Captures> {
        self.captures_from(hay, 0)
    }

    /// The leftmost match starting at or after byte `from`.
    pub(crate) fn captures_from(&self, hay: &str, from: usize) -> Option<Captures> {
        let h = hay.as_bytes();
        let mut caps: Captures = vec![None; self.groups + 1];
        for start in from..=h.len() {
            caps.fill(None);
            let mut end = None;
            if m(&self.root, h, start, &mut caps, &mut |j, _| {
                end = Some(j);
                true
            }) {
                caps[0] = Some((start, end.unwrap_or(start)));
                return Some(caps);
            }
        }
        None
    }
}

/// The text of group `g` in `hay`, if it took part in the match.
pub(crate) fn group<'h>(hay: &'h str, caps: &Captures, g: usize) -> Option<&'h str> {
    caps.get(g)
        .copied()
        .flatten()
        .and_then(|(a, b)| hay.get(a..b))
}

type Cont<'k> = dyn FnMut(usize, &mut Captures) -> bool + 'k;

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// Whether `node` matches exactly one byte; such repeats run as a loop, not a recursion, so a
/// `.*` over a 2000-char line cannot blow the stack.
fn single(node: &Node, b: u8) -> Option<bool> {
    Some(match node {
        Node::Byte(c) => b.eq_ignore_ascii_case(c),
        Node::Class { ranges, negated } => {
            let hit = |c: u8| ranges.iter().any(|&(lo, hi)| (lo..=hi).contains(&c));
            (hit(b) || hit(b.to_ascii_lowercase()) || hit(b.to_ascii_uppercase())) != *negated
        }
        Node::Any => b != b'\n' && b != b'\r',
        Node::Space => is_space(b),
        Node::Digit => b.is_ascii_digit(),
        _ => return None,
    })
}

fn m(node: &Node, h: &[u8], i: usize, caps: &mut Captures, k: &mut Cont<'_>) -> bool {
    match node {
        Node::WordBoundary => {
            let before = i > 0 && is_word(h[i - 1]);
            let after = i < h.len() && is_word(h[i]);
            before != after && k(i, caps)
        }
        Node::Group(inner, idx) => match *idx {
            None => m(inner, h, i, caps, k),
            Some(g) => m(inner, h, i, caps, &mut |j, caps| {
                let old = caps[g];
                caps[g] = Some((i, j));
                if k(j, caps) {
                    return true;
                }
                caps[g] = old;
                false
            }),
        },
        Node::Alt(alts) => alts.iter().any(|a| m(a, h, i, caps, k)),
        Node::Seq(nodes) => seq(nodes, h, i, caps, k),
        Node::Repeat {
            node,
            min,
            max,
            greedy,
        } => {
            if is_single(node) {
                let mut n = 0;
                while n < *max && i + n < h.len() && single(node, h[i + n]) == Some(true) {
                    n += 1;
                }
                if n < *min {
                    return false;
                }
                if *greedy {
                    (*min..=n).rev().any(|c| k(i + c, caps))
                } else {
                    (*min..=n).any(|c| k(i + c, caps))
                }
            } else {
                repeat(node, *min, *max, *greedy, 0, h, i, caps, k)
            }
        }
        leaf => i < h.len() && single(leaf, h[i]) == Some(true) && k(i + 1, caps),
    }
}

fn is_single(node: &Node) -> bool {
    matches!(
        node,
        Node::Byte(_) | Node::Class { .. } | Node::Any | Node::Space | Node::Digit
    )
}

fn seq(nodes: &[Node], h: &[u8], i: usize, caps: &mut Captures, k: &mut Cont<'_>) -> bool {
    match nodes.split_first() {
        None => k(i, caps),
        Some((first, rest)) => m(first, h, i, caps, &mut |j, caps| seq(rest, h, j, caps, k)),
    }
}

#[allow(clippy::too_many_arguments)]
fn repeat(
    node: &Node,
    min: usize,
    max: usize,
    greedy: bool,
    count: usize,
    h: &[u8],
    i: usize,
    caps: &mut Captures,
    k: &mut Cont<'_>,
) -> bool {
    let more = |caps: &mut Captures, k: &mut Cont<'_>| {
        count < max
            && m(node, h, i, caps, &mut |j, caps| {
                // An empty iteration past the minimum cannot make progress.
                (j != i || count < min) && repeat(node, min, max, greedy, count + 1, h, j, caps, k)
            })
    };
    if count < min {
        return more(caps, k);
    }
    // Greedy tries one more iteration before stopping here; lazy the other way round.
    if !greedy && k(i, caps) {
        return true;
    }
    more(caps, k) || (greedy && k(i, caps))
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    groups: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn eat(&mut self, b: u8) -> bool {
        let hit = self.peek() == Some(b);
        if hit {
            self.i += 1;
        }
        hit
    }

    fn alt(&mut self) -> Node {
        let mut alts = vec![self.seq()];
        while self.eat(b'|') {
            alts.push(self.seq());
        }
        if alts.len() == 1 {
            alts.pop().unwrap()
        } else {
            Node::Alt(alts)
        }
    }

    fn seq(&mut self) -> Node {
        let mut nodes = Vec::new();
        while let Some(b) = self.peek() {
            if b == b'|' || b == b')' {
                break;
            }
            let atom = self.atom();
            nodes.push(self.quantified(atom));
        }
        Node::Seq(nodes)
    }

    fn atom(&mut self) -> Node {
        let b = self.s[self.i];
        self.i += 1;
        match b {
            b'.' => Node::Any,
            b'\\' => self.escape(),
            b'[' => self.class(),
            b'(' => {
                let idx = if self.s[self.i..].starts_with(b"?:") {
                    self.i += 2;
                    None
                } else {
                    self.groups += 1;
                    Some(self.groups)
                };
                let inner = self.alt();
                assert!(self.eat(b')'), "unclosed group");
                Node::Group(Box::new(inner), idx)
            }
            _ => Node::Byte(b),
        }
    }

    fn escape(&mut self) -> Node {
        let b = self.s[self.i];
        self.i += 1;
        match b {
            b's' => Node::Space,
            b'd' => Node::Digit,
            b'b' => Node::WordBoundary,
            _ => Node::Byte(b),
        }
    }

    fn class(&mut self) -> Node {
        let negated = self.eat(b'^');
        let mut ranges = Vec::new();
        while !self.eat(b']') {
            let mut lo = self.s[self.i];
            self.i += 1;
            if lo == b'\\' {
                lo = self.s[self.i];
                self.i += 1;
            }
            if self.peek() == Some(b'-') && self.s.get(self.i + 1).is_some_and(|&c| c != b']') {
                let hi = self.s[self.i + 1];
                self.i += 2;
                ranges.push((lo, hi));
            } else {
                ranges.push((lo, lo));
            }
        }
        Node::Class { ranges, negated }
    }

    fn quantified(&mut self, atom: Node) -> Node {
        let (min, max) = match self.peek() {
            Some(b'?') => (0, 1),
            Some(b'*') => (0, usize::MAX),
            Some(b'+') => (1, usize::MAX),
            Some(b'{') => {
                let close = self.s[self.i..]
                    .iter()
                    .position(|&c| c == b'}')
                    .expect("{m,n}");
                let body = std::str::from_utf8(&self.s[self.i + 1..self.i + close]).unwrap();
                let (lo, hi) = body.split_once(',').unwrap_or((body, body));
                let lo: usize = lo.parse().expect("{m,n}");
                let hi = if hi.is_empty() {
                    usize::MAX
                } else {
                    hi.parse().expect("{m,n}")
                };
                self.i += close;
                (lo, hi)
            }
            _ => return atom,
        };
        self.i += 1;
        let greedy = !self.eat(b'?');
        Node::Repeat {
            node: Box::new(atom),
            min,
            max,
            greedy,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps(p: &str, hay: &str) -> Option<Vec<Option<String>>> {
        let re = Pattern::new(p);
        re.captures(hay).map(|c| {
            (0..c.len())
                .map(|g| group(hay, &c, g).map(str::to_owned))
                .collect()
        })
    }

    #[test]
    fn literals_classes_and_case() {
        assert!(Pattern::new("usage limit reached").is_match("Claude USAGE Limit Reached."));
        assert!(Pattern::new("[A-Z][a-z]{2,8}").is_match("nov"));
        assert!(!Pattern::new("[A-Z][a-z]{2,8}").is_match("no"));
        assert!(Pattern::new("you(?:'|’)ve").is_match("You’ve"));
    }

    #[test]
    fn word_boundaries_and_digits() {
        let p = Pattern::new(r"\b429\b.*\b(?:rate|limit)");
        assert!(p.is_match("API Error: 429 rate_limit_error"));
        assert!(!p.is_match("API Error: 4290 rate"));
        assert!(!p.is_match("429 overrated"));
        assert_eq!(
            caps(r"\|\s*(\d{10,13})\b", "x | 1793000000 y").unwrap()[1].as_deref(),
            Some("1793000000")
        );
        assert!(caps(r"\|\s*(\d{10,13})\b", "x |17930000001234").is_none());
    }

    #[test]
    fn backtracking_greedy_lazy_and_optional_groups() {
        let c = caps(r"(\d+)(?::(\d{2}))?\s*([ap])m", "at 3:05 pm").unwrap();
        assert_eq!(c[1].as_deref(), Some("3"));
        assert_eq!(c[2].as_deref(), Some("05"));
        assert_eq!(c[3].as_deref(), Some("p"));
        let c = caps(r"(\d+)(?::(\d{2}))?\s*([ap])m", "at 3pm").unwrap();
        assert_eq!(c[2], None, "an unmatched optional group captures nothing");
        assert!(Pattern::new(r"for .+?\.\s+switch").is_match("limit for a.b. Switch"));
        assert_eq!(
            caps("(a|ab)(c|bcd)(d*)", "abcd").unwrap()[0].as_deref(),
            Some("abcd")
        );
    }

    #[test]
    fn long_lines_do_not_recurse_per_byte() {
        let hay = format!("429 {} rate", "x".repeat(200_000));
        assert!(Pattern::new(r"\b429\b.*\b(?:rate|limit)").is_match(&hay));
    }
}
