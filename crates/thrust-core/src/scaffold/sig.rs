//! Parsing of Rust signatures from a plan's `interfaces`. Pure.
//!
//! A small lexer, not a Rust parser: it accepts one `pub` item head (fn, struct, enum, trait or
//! type) with balanced brackets and no body, and says why it refuses anything else.

/// What kind of item a signature declares.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SigKind {
    #[default]
    Fn,
    Struct,
    Enum,
    Trait,
    Type,
}

/// A parsed Rust item signature.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RustSig {
    pub kind: SigKind,
    pub name: String,
    pub params: Vec<(String, String)>,
    pub ret: Option<String>,
    pub is_pub: bool,
}

/// Why a signature did not parse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SigError(pub String);

impl std::fmt::Display for SigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SigError {}

const MAX_LEN: usize = 2000;

const KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
    "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "type",
    "unsafe", "use", "where", "while", "abstract", "become", "box", "do", "final", "macro",
    "override", "priv", "try", "typeof", "unsized", "virtual", "yield",
];

/// Whether `s` is a Rust keyword (strict or reserved).
pub fn is_keyword(s: &str) -> bool {
    KEYWORDS.contains(&s)
}

/// Whether `s` is a plain identifier: `[A-Za-z_][A-Za-z0-9_]*`, not just `_`.
pub fn is_ident(s: &str) -> bool {
    let mut c = s.chars();
    matches!(c.next(), Some(f) if f.is_ascii_alphabetic() || f == '_')
        && c.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && s != "_"
}

fn err<T>(why: &str) -> Result<T, SigError> {
    Err(SigError(why.to_owned()))
}

/// `(byte index, char, depth)` of every char outside string and char literals. A `>` that ends
/// `->` or `=>` is reported as `'→'`. Opening and closing brackets carry their outer depth.
type Lexed = Vec<(usize, char, usize)>;

fn lex(src: &str) -> Result<Lexed, SigError> {
    let mut out = Lexed::new();
    let mut stack: Vec<char> = Vec::new();
    let cs: Vec<(usize, char)> = src.char_indices().collect();
    let mut i = 0;
    while i < cs.len() {
        let (at, c) = cs[i];
        match c {
            '"' => {
                i += 1;
                loop {
                    match cs.get(i) {
                        None => return err("unterminated string"),
                        Some((_, '\\')) => i += 2,
                        Some((_, '"')) => break,
                        Some(_) => i += 1,
                    }
                }
            }
            '\'' if matches!(cs.get(i + 2), Some((_, '\''))) && i + 1 < cs.len() => i += 2,
            '(' | '[' | '{' | '<' => {
                out.push((at, c, stack.len()));
                stack.push(c);
            }
            ')' | ']' | '}' => {
                let want = match c {
                    ')' => '(',
                    ']' => '[',
                    _ => '{',
                };
                if stack.pop() != Some(want) {
                    return err("unbalanced brackets");
                }
                out.push((at, c, stack.len()));
            }
            '>' => {
                let prev = i.checked_sub(1).map(|p| cs[p].1);
                if matches!(prev, Some('-' | '=')) {
                    out.push((at, '→', stack.len()));
                } else {
                    if stack.pop() != Some('<') {
                        return err("unbalanced brackets");
                    }
                    out.push((at, '>', stack.len()));
                }
            }
            _ => out.push((at, c, stack.len())),
        }
        i += 1;
    }
    if !stack.is_empty() {
        return err("unbalanced brackets");
    }
    Ok(out)
}

/// The top-level (depth 0) words at or after byte `from`, with their start index.
fn top_words(lx: &Lexed, src: &str, from: usize) -> Vec<(usize, String)> {
    let mut words: Vec<(usize, String)> = Vec::new();
    let mut last_end = usize::MAX;
    for &(at, c, d) in lx {
        if at < from || d != 0 {
            last_end = usize::MAX;
            continue;
        }
        if c.is_ascii_alphanumeric() || c == '_' {
            if last_end == at {
                if let Some(w) = words.last_mut() {
                    w.1.push(c);
                }
            } else {
                words.push((at, c.to_string()));
            }
            last_end = at + 1;
        } else {
            last_end = usize::MAX;
        }
    }
    let _ = src;
    words
}

fn skip_ws(src: &str, mut pos: usize) -> usize {
    while let Some(c) = src[pos..].chars().next() {
        if !c.is_whitespace() {
            break;
        }
        pos += c.len_utf8();
    }
    pos
}

fn read_word(src: &str, pos: usize) -> (&str, usize) {
    let end = src[pos..]
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .map_or(src.len(), |n| pos + n);
    (&src[pos..end], end)
}

/// Parses one `pub` fn, struct, enum, trait or type signature: no body, balanced brackets, at
/// most 2000 characters.
pub fn parse_sig(src: &str) -> Result<RustSig, SigError> {
    if src.chars().count() > MAX_LEN {
        return err("signature is longer than 2000 characters");
    }
    let mut src = src.trim();
    if let Some(s) = src.strip_suffix(';') {
        src = s.trim_end();
    }
    if src.is_empty() {
        return err("signature is empty");
    }
    let lx = lex(src)?;
    if lx.iter().any(|&(_, c, _)| c == '{' || c == '}') {
        return err("signature has a body");
    }

    let (w, mut pos) = read_word(src, 0);
    if w != "pub" {
        return err("signature must start with `pub`");
    }
    pos = skip_ws(src, pos);
    let (mut w, mut end) = read_word(src, pos);
    while matches!(w, "async" | "const" | "unsafe") {
        pos = skip_ws(src, end);
        (w, end) = read_word(src, pos);
    }
    let kind = match w {
        "fn" => SigKind::Fn,
        "struct" => SigKind::Struct,
        "enum" => SigKind::Enum,
        "trait" => SigKind::Trait,
        "type" => SigKind::Type,
        _ => return err("expected one `pub` fn, struct, enum, trait or type"),
    };
    pos = skip_ws(src, end);
    let (name, end) = read_word(src, pos);
    if !is_ident(name) {
        return err("the item name is not an identifier");
    }
    if is_keyword(name) {
        return err("the item name is a keyword");
    }
    let name = name.to_owned();
    pos = skip_ws(src, end);

    if src[pos..].starts_with('<') {
        let close = lx
            .iter()
            .find(|&&(at, c, d)| at > pos && c == '>' && d == 0)
            .map(|e| e.0);
        let Some(close) = close else {
            return err("unbalanced brackets");
        };
        pos = skip_ws(src, close + 1);
    }

    let mut sig = RustSig {
        kind,
        name,
        params: Vec::new(),
        ret: None,
        is_pub: true,
    };
    let mut rest_from = pos;
    if kind == SigKind::Fn {
        if !src[pos..].starts_with('(') {
            return err("expected `(` after the fn name");
        }
        let close = lx
            .iter()
            .find(|&&(at, c, d)| at > pos && c == ')' && d == 0)
            .map(|e| e.0)
            .ok_or_else(|| SigError("unbalanced brackets".to_owned()))?;
        let mut start = pos + 1;
        let mut cuts: Vec<usize> = lx
            .iter()
            .filter(|&&(at, c, d)| at > pos && at < close && c == ',' && d == 1)
            .map(|e| e.0)
            .collect();
        cuts.push(close);
        for cut in cuts {
            let seg = &src[start..cut];
            let colon = lx
                .iter()
                .find(|&&(at, c, d)| at >= start && at < cut && c == ':' && d == 1)
                .map(|e| e.0);
            let (lo, hi) = (start, cut);
            start = cut + 1;
            if seg.trim().is_empty() {
                continue;
            }
            match colon {
                Some(i) => sig.params.push((
                    src[lo..i].trim().to_owned(),
                    src[i + 1..hi].trim().to_owned(),
                )),
                None => sig.params.push((seg.trim().to_owned(), String::new())),
            }
        }
        rest_from = close + 1;
        let rest = src[rest_from..].trim_start();
        if !(rest.is_empty()
            || rest.starts_with("->")
            || rest
                .strip_prefix("where")
                .is_some_and(|r| !r.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')))
        {
            return err("unexpected text after the parameters");
        }
        if let Some(r) = rest.strip_prefix("->") {
            let r_start = src.len() - r.len();
            let r_end = top_words(&lx, src, r_start)
                .into_iter()
                .find(|(_, w)| w == "where")
                .map_or(src.len(), |(at, _)| at);
            let ret = src[r_start..r_end].trim();
            if ret.is_empty() {
                return err("empty return type");
            }
            sig.ret = Some(ret.to_owned());
        }
    }

    // A second item hides in what is left: a top-level `;` or an item keyword.
    if lx
        .iter()
        .any(|&(at, c, d)| at >= rest_from && c == ';' && d == 0)
    {
        return err("more than one item");
    }
    for (at, w) in top_words(&lx, src, rest_from) {
        let is_item = match w.as_str() {
            "pub" | "struct" | "enum" | "trait" | "type" | "mod" | "use" | "static" => true,
            "fn" => !src[skip_ws(src, at + 2)..].starts_with('('),
            _ => false,
        };
        if is_item {
            return err("more than one item");
        }
    }
    Ok(sig)
}
