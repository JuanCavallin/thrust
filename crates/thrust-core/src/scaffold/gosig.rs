//! Go lexing for the scaffold: a plan's signature (one `func` or `type` head, no body) and the
//! top-level declarations of an existing file. Pure.
//!
//! Not a Go parser: it checks the shape of a signature and its types, so that what the scaffold
//! writes from it parses, and says why it refuses anything else.

use super::sig::SigError;

const KEYWORDS: [&str; 25] = [
    "break",
    "case",
    "chan",
    "const",
    "continue",
    "default",
    "defer",
    "else",
    "fallthrough",
    "for",
    "func",
    "go",
    "goto",
    "if",
    "import",
    "interface",
    "map",
    "package",
    "range",
    "return",
    "select",
    "struct",
    "switch",
    "type",
    "var",
];

pub fn is_keyword(s: &str) -> bool {
    KEYWORDS.contains(&s)
}

/// A name a Go declaration may take.
pub fn is_name(s: &str) -> bool {
    s != "_"
        && !is_keyword(s)
        && s.chars()
            .next()
            .is_some_and(|c| c.is_alphabetic() || c == '_')
        && s.chars().all(|c| c.is_alphanumeric() || c == '_')
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Word,
    Str,
    Punct,
}

#[derive(Clone, Copy, Debug)]
struct Tok<'a> {
    kind: Kind,
    text: &'a str,
    /// 0-based line the token starts on.
    line: usize,
}

/// The tokens of `src` without its comments, and whether it had any.
fn lex(src: &str) -> Result<(Vec<Tok<'_>>, bool), SigError> {
    let b = src.as_bytes();
    let (mut out, mut comments) = (Vec::new(), false);
    let (mut i, mut line) = (0, 0);
    while i < b.len() {
        let start = i;
        let c = src[i..].chars().next().unwrap_or(' ');
        let kind = if c.is_whitespace() {
            line += usize::from(c == '\n');
            i += c.len_utf8();
            continue;
        } else if src[i..].starts_with("//") {
            comments = true;
            i += src[i..].find('\n').unwrap_or(src.len() - i);
            continue;
        } else if src[i..].starts_with("/*") {
            comments = true;
            let end = src[i + 2..].find("*/").map_or(src.len(), |e| i + 2 + e + 2);
            line += src[i..end].matches('\n').count();
            i = end;
            continue;
        } else if matches!(c, '"' | '\'' | '`') {
            i += 1;
            while i < b.len() && b[i] != c as u8 {
                i += if b[i] == b'\\' && c != '`' { 2 } else { 1 };
            }
            if i >= b.len() {
                return Err(SigError("unterminated string".to_owned()));
            }
            i += 1;
            Kind::Str
        } else if c.is_alphanumeric() || c == '_' {
            i += src[i..]
                .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                .unwrap_or(src.len() - i);
            Kind::Word
        } else {
            i += if src[i..].starts_with("...") {
                3
            } else if src[i..].starts_with("<-") {
                2
            } else {
                c.len_utf8()
            };
            Kind::Punct
        };
        out.push(Tok {
            kind,
            text: &src[start..i],
            line,
        });
        line += src[start..i].matches('\n').count();
    }
    Ok((out, comments))
}

fn opens(t: &str) -> bool {
    matches!(t, "(" | "[" | "{")
}

fn closes(t: &str) -> bool {
    matches!(t, ")" | "]" | "}")
}

/// The index of the bracket that closes the one at `open`.
fn matching(t: &[Tok<'_>], open: usize) -> Option<usize> {
    let mut stack = Vec::new();
    for (i, tok) in t.iter().enumerate().skip(open) {
        match tok.text {
            "(" => stack.push(")"),
            "[" => stack.push("]"),
            "{" => stack.push("}"),
            s if closes(s) => {
                if stack.pop() != Some(s) {
                    return None;
                }
                if stack.is_empty() {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// What a signature declares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoKind {
    Func,
    /// `type X struct` with no body: the spec's `fields` make it.
    BareStruct,
    /// `type X interface` with no body.
    BareInterface,
    Type,
}

/// A parsed Go signature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoSig {
    pub kind: GoKind,
    /// The receiver's type name of a method.
    pub recv: Option<String>,
    pub name: String,
}

fn refuse<T>(why: impl Into<String>) -> Result<T, SigError> {
    Err(SigError(why.into()))
}

struct Parser<'a> {
    t: Vec<Tok<'a>>,
    at: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> &'a str {
        self.t.get(self.at).map_or("", |t| t.text)
    }

    fn eat(&mut self, s: &str) -> bool {
        let hit = self.peek() == s;
        self.at += usize::from(hit);
        hit
    }

    fn expect(&mut self, s: &str) -> Result<(), SigError> {
        if self.eat(s) {
            Ok(())
        } else {
            refuse(format!("expected `{s}`"))
        }
    }

    fn name(&mut self) -> Result<&'a str, SigError> {
        let n = self.peek();
        if !is_name(n) {
            return refuse(format!("expected a name, found `{n}`"));
        }
        self.at += 1;
        Ok(n)
    }

    /// Past the bracket group that starts here.
    fn group(&mut self) -> Result<(), SigError> {
        match matching(&self.t, self.at) {
            Some(close) => {
                self.at = close + 1;
                Ok(())
            }
            None => refuse("unbalanced brackets"),
        }
    }

    fn ty(&mut self, depth: u32) -> Result<(), SigError> {
        if depth > 32 {
            return refuse("type nested too deeply");
        }
        let d = depth + 1;
        match self.peek() {
            "*" => {
                self.at += 1;
                self.ty(d)
            }
            "[" => {
                self.group()?;
                self.ty(d)
            }
            "(" => {
                self.at += 1;
                self.ty(d)?;
                self.expect(")")
            }
            "<-" => {
                self.at += 1;
                self.expect("chan")?;
                self.ty(d)
            }
            "map" => {
                self.at += 1;
                self.expect("[")?;
                self.ty(d)?;
                self.expect("]")?;
                self.ty(d)
            }
            "chan" => {
                self.at += 1;
                self.eat("<-");
                self.ty(d)
            }
            "func" => {
                self.at += 1;
                self.params(d)?;
                self.result(d)
            }
            "struct" | "interface" => {
                self.at += 1;
                if self.peek() == "{" {
                    self.group()?;
                }
                Ok(())
            }
            _ => {
                self.name()?;
                if self.eat(".") {
                    self.name()?;
                }
                if self.eat("[") {
                    loop {
                        self.ty(d)?;
                        if !self.eat(",") {
                            break;
                        }
                    }
                    self.expect("]")?;
                }
                Ok(())
            }
        }
    }

    /// Whether the tokens from here to `end` are exactly a type; restores the position if not.
    fn whole_ty(&mut self, end: usize, depth: u32) -> bool {
        let from = self.at;
        let ok = self.ty(depth).is_ok() && self.at == end;
        if !ok {
            self.at = from;
        }
        ok
    }

    /// `( [name] [...]type, ... )`.
    fn params(&mut self, depth: u32) -> Result<(), SigError> {
        if self.peek() != "(" {
            return refuse("expected `(`");
        }
        let Some(close) = matching(&self.t, self.at) else {
            return refuse("unbalanced brackets");
        };
        self.at += 1;
        while self.at < close {
            let (mut end, mut level) = (self.at, 0i32);
            while end < close && (level > 0 || self.t[end].text != ",") {
                level += i32::from(opens(self.t[end].text)) - i32::from(closes(self.t[end].text));
                end += 1;
            }
            self.eat("...");
            if !self.whole_ty(end, depth) {
                self.name()?;
                self.eat("...");
                if !self.whole_ty(end, depth) {
                    return refuse("a parameter's type does not parse");
                }
            }
            self.eat(",");
        }
        self.at = close + 1;
        Ok(())
    }

    fn result(&mut self, depth: u32) -> Result<(), SigError> {
        match self.peek() {
            "(" => self.params(depth),
            "" | ")" | "]" | "}" | "," | "{" | ";" => Ok(()),
            _ if self.t.get(self.at).is_some_and(|t| t.kind != Kind::Str) => self.ty(depth),
            _ => Ok(()),
        }
    }

    /// Whether `[` here opens type parameters rather than an array type.
    fn type_params_follow(&self) -> bool {
        let next = |n: usize| self.t.get(self.at + n);
        self.peek() == "["
            && next(1).is_some_and(|t| is_name(t.text))
            && next(2).is_some_and(|t| t.text != "]")
    }

    fn func(&mut self) -> Result<GoSig, SigError> {
        let mut recv = None;
        if self.peek() == "(" {
            let Some(close) = matching(&self.t, self.at) else {
                return refuse("unbalanced brackets");
            };
            self.at += 1;
            let named =
                self.at + 1 < close && self.peek() != "*" && self.t[self.at + 1].text != "[";
            // `_` is a legal receiver name.
            if named && !self.eat("_") {
                self.name()?;
            }
            self.eat("*");
            recv = Some(self.name()?.to_owned());
            if self.peek() == "[" {
                self.group()?;
            }
            if self.at != close {
                return refuse("the receiver does not parse");
            }
            self.at += 1;
        }
        let name = self.name()?.to_owned();
        if self.peek() == "[" {
            self.group()?;
        }
        self.params(0)?;
        self.result(0)?;
        if recv.is_none() && name == "init" {
            return refuse("`init` cannot be stubbed: it would panic at start");
        }
        Ok(GoSig {
            kind: GoKind::Func,
            recv,
            name,
        })
    }

    fn type_decl(&mut self) -> Result<GoSig, SigError> {
        let name = self.name()?.to_owned();
        if self.type_params_follow() {
            self.group()?;
        }
        self.eat("=");
        let kind = match (self.peek(), self.t.len() - self.at) {
            ("struct", 1) => GoKind::BareStruct,
            ("interface", 1) => GoKind::BareInterface,
            ("", _) => return refuse("a type needs what it is: `struct`, `interface` or a type"),
            _ => GoKind::Type,
        };
        self.ty(0)?;
        Ok(GoSig {
            kind,
            recv: None,
            name,
        })
    }
}

/// `src` without surrounding space and a trailing `;`.
pub fn trim_sig(src: &str) -> &str {
    let s = src.trim();
    s.strip_suffix(';').map_or(s, str::trim_end)
}

/// Parses one `func` head (with or without a receiver) or one `type` declaration.
pub fn parse_go_sig(src: &str) -> Result<GoSig, SigError> {
    let bad = |e: SigError| SigError(format!("Go signature `{}`: {}", src.trim(), e.0));
    let (t, comments) = lex(trim_sig(src)).map_err(bad)?;
    if comments {
        return Err(bad(SigError("give it without comments".to_owned())));
    }
    let mut p = Parser { t, at: 0 };
    let sig = if p.eat("func") {
        p.func()
    } else if p.eat("type") {
        p.type_decl()
    } else {
        refuse("it must start with `func` or `type`")
    }
    .map_err(bad)?;
    match p.peek() {
        "" => Ok(sig),
        "{" => Err(bad(SigError("give it without a body".to_owned()))),
        rest => Err(bad(SigError(format!("unexpected `{rest}`")))),
    }
}

/// Whether `src` is one Go type.
pub fn is_type(src: &str) -> bool {
    let Ok((t, false)) = lex(src.trim()) else {
        return false;
    };
    let mut p = Parser { t, at: 0 };
    p.ty(0).is_ok() && p.at == p.t.len()
}

/// A package-level declaration: a method's receiver type (else `None`) and the name.
pub type Decl = (Option<String>, String);

/// What the top level of a Go file holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileFacts {
    pub package: Option<String>,
    /// `(name it binds, import path)`; blank and dot imports bind none and are left out.
    pub imports: Vec<(String, String)>,
    pub decls: Vec<Decl>,
    /// The names declared by `type`.
    pub types: Vec<String>,
    /// The 0-based line the last import ends on, else the package clause.
    pub import_line: Option<usize>,
}

/// The name an import of `path` binds without an alias.
pub fn default_name(path: &str) -> &str {
    let version = |s: &str| {
        s.strip_prefix('v')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    let mut parts = path.rsplit('/');
    let mut last = parts.next().unwrap_or(path);
    if version(last) {
        last = parts.next().unwrap_or(last);
    }
    match last.rsplit_once('.') {
        Some((base, v)) if version(v) => base,
        _ => last,
    }
}

/// The package clause, imports and declarations of a file. Lenient: what it cannot read it
/// leaves out, and the compiler has the last word.
pub fn file_facts(src: &str) -> FileFacts {
    let mut f = FileFacts::default();
    let Ok((t, _)) = lex(src) else {
        return f;
    };
    let text = |i: usize| t.get(i).map_or("", |t: &Tok<'_>| t.text);
    // Whether the token at `i` starts a line (or follows `;`).
    let starts = |i: usize| i == 0 || t[i - 1].line < t[i].line || t[i - 1].text == ";";
    let mut depth = 0i32;
    let mut i = 0;
    while i < t.len() {
        let kw = t[i].text;
        if depth == 0
            && starts(i)
            && matches!(kw, "package" | "import" | "func" | "type" | "const" | "var")
        {
            // The entries of a `( ... )` group, else the single one after the keyword.
            let grouped = text(i + 1) == "(" && kw != "func";
            let entries: Vec<usize> = if grouped {
                let close = matching(&t, i + 1).unwrap_or(t.len());
                let mut level = 0i32;
                let mut at = Vec::new();
                for j in i + 2..close {
                    if level == 0 && (starts(j) || j == i + 2) {
                        at.push(j);
                    }
                    level += i32::from(opens(text(j))) - i32::from(closes(text(j)));
                }
                at
            } else {
                vec![i + 1]
            };
            for &e in &entries {
                match kw {
                    "package" => {
                        f.package = Some(text(e).to_owned());
                        f.import_line = t.get(e).map(|t| t.line);
                    }
                    "import" => {
                        let (alias, p) = if t.get(e).is_some_and(|t| t.kind == Kind::Str) {
                            (None, e)
                        } else {
                            (Some(text(e)), e + 1)
                        };
                        let path = text(p).trim_matches(['"', '`']);
                        let name = alias.unwrap_or_else(|| default_name(path));
                        if !path.is_empty() && !matches!(name, "_" | ".") {
                            f.imports.push((name.to_owned(), path.to_owned()));
                        }
                    }
                    "func" if text(e) == "(" => {
                        let Some(close) = matching(&t, e) else {
                            continue;
                        };
                        // The receiver's type is its last word outside `[...]`.
                        let end = (e..close).find(|&j| text(j) == "[").unwrap_or(close);
                        if end > e + 1 {
                            f.decls
                                .push((Some(text(end - 1).to_owned()), text(close + 1).to_owned()));
                        }
                    }
                    _ => {
                        if is_name(text(e)) {
                            f.decls.push((None, text(e).to_owned()));
                            if kw == "type" {
                                f.types.push(text(e).to_owned());
                            }
                        }
                    }
                }
            }
            if kw == "import" {
                let end = if grouped {
                    matching(&t, i + 1)
                } else {
                    (i + 1..t.len()).find(|&j| t[j].kind == Kind::Str)
                };
                f.import_line = end.map(|j| t[j].line).or(f.import_line);
            }
        }
        depth += i32::from(opens(kw)) - i32::from(closes(kw));
        i += 1;
    }
    f
}

/// The qualifiers (`q` of `q.Name`) the code `src` uses.
pub fn qualifiers(src: &str) -> Vec<String> {
    let Ok((t, _)) = lex(src) else {
        return Vec::new();
    };
    let mut out: Vec<String> = t
        .windows(3)
        .enumerate()
        .filter(|(i, w)| {
            w[1].text == "."
                && is_name(w[0].text)
                && is_name(w[2].text)
                && (*i == 0 || t[i - 1].text != ".")
        })
        .map(|(_, w)| w[0].text.to_owned())
        .collect();
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(s: &str) -> (GoKind, Option<String>, String) {
        let p = parse_go_sig(s).unwrap_or_else(|e| panic!("{e}"));
        (p.kind, p.recv, p.name)
    }

    #[test]
    fn reads_funcs_methods_and_types() {
        assert_eq!(
            parsed("func Parse(r *bufio.Reader) (Value, error)"),
            (GoKind::Func, None, "Parse".to_owned())
        );
        assert_eq!(
            parsed("func (s *Store[K, V]) Get(k K) (V, bool);"),
            (GoKind::Func, Some("Store".to_owned()), "Get".to_owned())
        );
        assert_eq!(parsed("func (Store) Len() int").1, Some("Store".to_owned()));
        for s in [
            "func F()",
            "func Map[T, U any](in []T, f func(T) U) []U",
            "func F(a, b int, rest ...string) (n int, err error)",
            "func F(a []int, b [4]byte, c map[string]struct{}, d <-chan int) chan<- error",
            "func F(\n\tctx context.Context,\n\tx List[int],\n) interface{}",
            "func F() func(int) string",
            "type Getter interface { Get(k string) (string, error) }",
            "type Key string",
            "type Row [8]Value",
            "type Set[T comparable] map[T]struct{}",
            "type Id = string",
            "type H func(http.ResponseWriter, *http.Request)",
        ] {
            parsed(s);
        }
        assert_eq!(parsed("type Store struct").0, GoKind::BareStruct);
        assert_eq!(parsed("type Store struct { n int }").0, GoKind::Type);
        assert_eq!(parsed("type S interface").0, GoKind::BareInterface);
    }

    #[test]
    fn refuses_what_would_not_compile() {
        for s in [
            "pub fn route() -> u8",
            "func",
            "func F() {}",
            "func F() { return }",
            "func F() int string",
            "func F(x [) int",
            "func F() // why",
            "func type()",
            "func init()",
            "func (s *Store Get()",
            "func A()\nfunc B()",
            "type X",
            "type X struct {} type Y int",
            "var X int",
            "func F(s \"x\")",
        ] {
            assert!(parse_go_sig(s).is_err(), "{s}");
        }
    }

    #[test]
    fn reads_a_files_declarations_and_imports() {
        let src = "// Copyright\npackage resp // import \"x\"\n\nimport (\n\t\"bufio\"\n\tstr \"strings\"\n\t_ \"embed\"\n\t\"example.com/m/v2\"\n)\n\nconst (\n\tA = iota\n\tB\n)\n\nvar f func(a int) error\n\ntype (\n\tValue struct {\n\t\tKind int\n\t}\n\tKey string\n)\n\ntype List[T any] []T\n\nfunc (l *List[T]) Len() int { return 0 }\n\nfunc Parse(s string) Value {\n\tfunc() {}()\n\treturn Value{}\n}\n";
        let f = file_facts(src);
        assert_eq!(f.package.as_deref(), Some("resp"));
        let names: Vec<&str> = f.imports.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["bufio", "str", "m"]);
        assert_eq!(f.types, ["Value", "Key", "List"]);
        for d in ["A", "B", "f", "Value", "Key", "List", "Parse"] {
            assert!(f.decls.contains(&(None, d.to_owned())), "{d}: {f:?}");
        }
        assert!(
            f.decls
                .contains(&(Some("List".to_owned()), "Len".to_owned()))
        );
        assert!(!f.decls.iter().any(|d| d.1 == "Kind" || d.1 == "error"));
        assert_eq!(f.import_line, Some(8));
    }

    #[test]
    fn finds_qualifiers() {
        assert_eq!(
            qualifiers("func F(c context.Context, b [sha256.Size]byte) io.Reader"),
            ["context", "io", "sha256"]
        );
        assert_eq!(
            qualifiers("type T struct { A int `json:\"a.b\"` }"),
            [""; 0]
        );
    }
}
