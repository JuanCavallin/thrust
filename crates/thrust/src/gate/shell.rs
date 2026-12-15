//! Which files a shell command writes, without running it (spec §6).
//!
//! A deliberately small classifier. It tokenizes POSIX shell words (quotes, backslashes) or
//! PowerShell words, splits command lists and pipelines, and knows a fixed set of commands:
//!
//! - read-only ones (`ls`, `cat`, `grep`, `git status`, `cargo test`, ...),
//! - writers whose targets it can name (`>`/`>>`, `tee`, `rm`, `mv`, `cp`, `sed -i`, `touch`,
//!   `mkdir`, `git checkout -- <path>`, `Remove-Item`, `Set-Content`, `Out-File`, `New-Item`, ...).
//!
//! Anything it cannot resolve is [`ShellVerdict::Unknown`]: command substitution, variables,
//! `eval`, `bash -c`, `python -c`, `node -e`, `find -exec`, `xargs`, encoded PowerShell, heredocs,
//! brace and tilde expansion, and every command not on its lists. Unknown is never a pass: an
//! interactive session falls back to the normal permission flow, a headless worker is denied.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    Bash,
    PowerShell,
}

/// One thing a command writes, as written in the command (relative to its cwd).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Path(String),
    /// A runner's file or directory operand: read, not written, but it must resolve inside
    /// the worktree, so the runner cannot be pointed at another project.
    Within(String),
    /// `cp`/`mv` into `dest`: when `dest` is a directory (or ends with a separator), each
    /// `dest/<name>`; else `dest` itself.
    Into {
        dest: String,
        names: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellVerdict {
    /// Writes no file in the worktree.
    ReadOnly,
    /// Writes exactly these.
    Writes(Vec<Target>),
    /// Cannot tell.
    Unknown,
}

/// A word: its text after quote removal, and whether any of it was unquoted (where globs,
/// braces and `~` would expand).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Word {
    text: String,
    /// An unquoted part held one of `{`, `~` (at the start) or `$`.
    expands: bool,
    /// An unquoted part held a glob character (`*`, `?`, `[`): the shell may expand it.
    glob: bool,
    /// It began with a quote: in PowerShell, a string expression rather than a command name.
    quoted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Word(Word),
    /// `;`, `&&`, `||`, `&`, newline.
    Sep,
    /// `|`: the next command reads this one's output.
    Pipe,
    /// An output redirection (`>`, `>>`, `>|`, `&>`, `2>`, `>&file`, `<>`); the next word is its
    /// file.
    RedirOut,
    /// An input redirection (`<`, `<&word`): its operand is read, not written.
    RedirIn,
    /// `2>&1`, `>&-`: fd duplication or closing, with no file operand.
    Dup,
}

struct Unresolvable;

type Toks = Result<Vec<Tok>, Unresolvable>;

fn posix_tokens(s: &str) -> Toks {
    let c: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    let mut cur: Option<Word> = None;
    let flush = |cur: &mut Option<Word>, out: &mut Vec<Tok>| {
        if let Some(w) = cur.take() {
            out.push(Tok::Word(w));
        }
    };
    while i < c.len() {
        let ch = c[i];
        match ch {
            ' ' | '\t' => {
                flush(&mut cur, &mut out);
                i += 1;
            }
            '\n' | ';' => {
                flush(&mut cur, &mut out);
                out.push(Tok::Sep);
                i += 1;
            }
            '&' | '|' => {
                // `&>file` writes; `&&`, `||`, `|`, `&` separate.
                if ch == '&' && c.get(i + 1) == Some(&'>') {
                    flush(&mut cur, &mut out);
                    out.push(Tok::RedirOut);
                    i += 2;
                    if c.get(i) == Some(&'>') {
                        i += 1;
                    }
                    continue;
                }
                flush(&mut cur, &mut out);
                let double = c.get(i + 1) == Some(&ch);
                // `|&` pipes stderr too.
                let pipe_amp = ch == '|' && c.get(i + 1) == Some(&'&');
                out.push(if ch == '|' && !double {
                    Tok::Pipe
                } else {
                    Tok::Sep
                });
                i += if double || pipe_amp { 2 } else { 1 };
            }
            '>' | '<' => {
                // A word of digits right before is the fd (`2>`); anything else ends the word.
                let fd_prefix = cur.as_ref().is_some_and(|w| {
                    !w.text.is_empty() && w.text.chars().all(|d| d.is_ascii_digit())
                });
                if fd_prefix {
                    cur = None;
                } else {
                    flush(&mut cur, &mut out);
                }
                if ch == '<' {
                    // `<<` heredocs and `<(...)` process substitution are out of reach.
                    if matches!(c.get(i + 1), Some('<' | '(')) {
                        return Err(Unresolvable);
                    }
                    // `<>file` opens the file read-write, creating it.
                    if c.get(i + 1) == Some(&'>') {
                        out.push(Tok::RedirOut);
                        i += 2;
                        continue;
                    }
                    i += 1;
                    if c.get(i) == Some(&'&') {
                        if let Some(end) = dup_end(&c, i + 1) {
                            out.push(Tok::Dup);
                            i = end;
                            continue;
                        }
                        i += 1;
                    }
                    out.push(Tok::RedirIn);
                    continue;
                }
                if c.get(i + 1) == Some(&'(') {
                    return Err(Unresolvable);
                }
                i += 1;
                if matches!(c.get(i), Some('>' | '|')) {
                    i += 1;
                }
                if c.get(i) == Some(&'&') {
                    // `>&2`, `2>&1`, `>&-`: duplication, no file. `>&word` writes `word`.
                    if let Some(end) = dup_end(&c, i + 1) {
                        out.push(Tok::Dup);
                        i = end;
                        continue;
                    }
                    i += 1;
                }
                out.push(Tok::RedirOut);
            }
            '\'' => {
                let w = cur.get_or_insert_with(empty_word);
                i += 1;
                while i < c.len() && c[i] != '\'' {
                    w.text.push(c[i]);
                    i += 1;
                }
                if i >= c.len() {
                    return Err(Unresolvable);
                }
                i += 1;
            }
            '"' => {
                let w = cur.get_or_insert_with(empty_word);
                i += 1;
                while i < c.len() && c[i] != '"' {
                    match c[i] {
                        '$' | '`' => return Err(Unresolvable),
                        '\\' if matches!(c.get(i + 1), Some('"' | '\\' | '$' | '`')) => {
                            w.text.push(c[i + 1]);
                            i += 2;
                        }
                        '\\' if c.get(i + 1) == Some(&'\n') => i += 2,
                        x => {
                            w.text.push(x);
                            i += 1;
                        }
                    }
                }
                if i >= c.len() {
                    return Err(Unresolvable);
                }
                i += 1;
            }
            '\\' => {
                i += 1;
                match c.get(i) {
                    Some('\n') => i += 1,
                    Some(&x) => {
                        cur.get_or_insert_with(empty_word).text.push(x);
                        i += 1;
                    }
                    None => return Err(Unresolvable),
                }
            }
            '`' | '(' | ')' => return Err(Unresolvable),
            '#' if cur.is_none() => {
                // A comment runs to the end of the line.
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
            }
            x => {
                let w = cur.get_or_insert_with(empty_word);
                if x == '$' || x == '{' || (x == '~' && w.text.is_empty()) {
                    w.expands = true;
                }
                if matches!(x, '*' | '?' | '[') {
                    w.glob = true;
                }
                w.text.push(x);
                i += 1;
            }
        }
    }
    flush(&mut cur, &mut out);
    Ok(out)
}

/// After `>&` / `<&` at `start`: the end of an fd number or `-` when that is the whole
/// operand (a duplication), `None` when the operand is a file name.
fn dup_end(c: &[char], start: usize) -> Option<usize> {
    let mut j = start;
    while j < c.len() && c[j].is_ascii_digit() {
        j += 1;
    }
    if j == start && c.get(j) == Some(&'-') {
        j += 1;
    }
    let boundary = c
        .get(j)
        .is_none_or(|x| matches!(x, ' ' | '\t' | '\n' | ';' | '|' | '&' | '<' | '>' | ')'));
    (j > start && boundary).then_some(j)
}

fn empty_word() -> Word {
    Word {
        text: String::new(),
        expands: false,
        glob: false,
        quoted: false,
    }
}

fn quoted_word() -> Word {
    Word {
        quoted: true,
        ..empty_word()
    }
}

fn powershell_tokens(s: &str) -> Toks {
    let c: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    let mut cur: Option<Word> = None;
    let flush = |cur: &mut Option<Word>, out: &mut Vec<Tok>| {
        if let Some(w) = cur.take() {
            out.push(Tok::Word(w));
        }
    };
    while i < c.len() {
        let ch = c[i];
        match ch {
            ' ' | '\t' | '\r' => {
                flush(&mut cur, &mut out);
                i += 1;
            }
            '\n' | ';' | '|' => {
                flush(&mut cur, &mut out);
                if ch == '|' && c.get(i + 1) == Some(&'|') {
                    out.push(Tok::Sep);
                    i += 2;
                } else {
                    out.push(if ch == '|' { Tok::Pipe } else { Tok::Sep });
                    i += 1;
                }
            }
            '&' => {
                // `&&` separates; a lone `&` is the call operator or a background job.
                if c.get(i + 1) == Some(&'&') {
                    flush(&mut cur, &mut out);
                    out.push(Tok::Sep);
                    i += 2;
                } else {
                    return Err(Unresolvable);
                }
            }
            '>' => {
                let fd_prefix = cur.as_ref().is_some_and(|w| {
                    !w.text.is_empty() && w.text.chars().all(|d| d.is_ascii_digit() || d == '*')
                });
                if fd_prefix {
                    cur = None;
                } else {
                    flush(&mut cur, &mut out);
                }
                i += 1;
                if c.get(i) == Some(&'>') {
                    i += 1;
                }
                if c.get(i) == Some(&'&') {
                    // PowerShell only merges streams (`2>&1`); anything else is out of reach.
                    let Some(end) = dup_end(&c, i + 1) else {
                        return Err(Unresolvable);
                    };
                    out.push(Tok::Dup);
                    i = end;
                    continue;
                }
                out.push(Tok::RedirOut);
            }
            '<' => return Err(Unresolvable),
            '\'' => {
                let w = cur.get_or_insert_with(quoted_word);
                i += 1;
                loop {
                    match c.get(i) {
                        None => return Err(Unresolvable),
                        Some('\'') if c.get(i + 1) == Some(&'\'') => {
                            w.text.push('\'');
                            i += 2;
                        }
                        Some('\'') => {
                            i += 1;
                            break;
                        }
                        Some(&x) => {
                            w.text.push(x);
                            i += 1;
                        }
                    }
                }
            }
            '"' => {
                let w = cur.get_or_insert_with(quoted_word);
                i += 1;
                loop {
                    match c.get(i) {
                        None => return Err(Unresolvable),
                        Some('$') => return Err(Unresolvable),
                        Some('`') => {
                            let Some(&x) = c.get(i + 1) else {
                                return Err(Unresolvable);
                            };
                            w.text.push(x);
                            i += 2;
                        }
                        Some('"') => {
                            i += 1;
                            break;
                        }
                        Some(&x) => {
                            w.text.push(x);
                            i += 1;
                        }
                    }
                }
            }
            // `$null` is the one variable we know: the discard sink.
            '$' if cur.is_none()
                && c.len() >= i + 5
                && c[i + 1..i + 5]
                    .iter()
                    .collect::<String>()
                    .eq_ignore_ascii_case("null")
                && c.get(i + 5)
                    .is_none_or(|x| !x.is_alphanumeric() && *x != '_' && *x != ':') =>
            {
                out.push(Tok::Word(Word {
                    text: "$null".into(),
                    ..empty_word()
                }));
                i += 5;
            }
            // Subexpressions, script blocks, arrays, splatting and escapes are out of reach.
            '$' | '`' | '(' | ')' | '{' | '}' | '@' => return Err(Unresolvable),
            '#' if cur.is_none() => {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
            }
            x => {
                let w = cur.get_or_insert_with(empty_word);
                if x == '~' && w.text.is_empty() {
                    w.expands = true;
                }
                w.text.push(x);
                i += 1;
            }
        }
    }
    flush(&mut cur, &mut out);
    Ok(out)
}

/// Files that are not files: writing them changes nothing in the worktree.
fn is_sink(target: &str, d: Dialect) -> bool {
    match d {
        Dialect::Bash => matches!(target, "/dev/null" | "/dev/stdout" | "/dev/stderr"),
        Dialect::PowerShell => {
            target.eq_ignore_ascii_case("$null") || target.eq_ignore_ascii_case("NUL")
        }
    }
}

/// One simple command: its words and the redirect targets it writes.
#[derive(Default)]
struct Cmd {
    words: Vec<Word>,
    redirects: Vec<Word>,
    /// It reads the previous command's output (`a | b`): PowerShell binds paths from it.
    piped: bool,
}

fn split(toks: Vec<Tok>) -> Result<Vec<Cmd>, Unresolvable> {
    let mut cmds = Vec::new();
    let mut cur = Cmd::default();
    let mut it = toks.into_iter();
    while let Some(t) = it.next() {
        match t {
            Tok::Word(w) => cur.words.push(w),
            Tok::Sep | Tok::Pipe => {
                if !cur.words.is_empty() || !cur.redirects.is_empty() {
                    cmds.push(std::mem::take(&mut cur));
                }
                cur.piped = t == Tok::Pipe;
            }
            Tok::RedirOut => match it.next() {
                Some(Tok::Word(w)) => cur.redirects.push(w),
                _ => return Err(Unresolvable),
            },
            Tok::RedirIn => {
                if !matches!(it.next(), Some(Tok::Word(_))) {
                    return Err(Unresolvable);
                }
            }
            Tok::Dup => {}
        }
    }
    if !cur.words.is_empty() || !cur.redirects.is_empty() {
        cmds.push(cur);
    }
    Ok(cmds)
}

enum One {
    ReadOnly,
    Writes(Vec<Target>),
    Unknown,
}

fn paths(p: &[&str]) -> Vec<Target> {
    p.iter().map(|s| Target::Path((*s).to_owned())).collect()
}

/// The options a read-only command (or a writer whose targets the gate names) may take;
/// anything else makes it unknown. An allowlist, because denylists of writing options kept
/// missing abbreviations, clusters and attached values.
#[derive(Default)]
struct Opts {
    /// Short flags (`-n`), combinable in clusters (`-rn`).
    short: &'static str,
    /// Short options taking a value, attached (`-C3`) or next (`-C 3`); they end a cluster.
    short_val: &'static str,
    /// Short options whose value is optional: attached only (`-U3`), never the next word.
    short_eq: &'static str,
    /// Long flags, exact (no abbreviations), no `=value`.
    long: &'static [&'static str],
    /// Long options taking a value: `--name=v` or `--name v`.
    long_val: &'static [&'static str],
    /// Long options whose value is optional: `--name` or `--name=v`, never the next word
    /// (`--pretty --output=x` must not hide `--output`).
    long_eq: &'static [&'static str],
    /// `-5` (a count) is allowed.
    digits: bool,
    /// Go-style flags: one or two dashes, `-name=value` or `-name value`, names in
    /// `long`/`long_val`.
    go: bool,
}

/// The operands of `args` (everything after `--` included) when every option in it is on `o`;
/// `None` when one is not. An argument starting with `@` is a response file (tsc, mypy,
/// pytest, dotnet, rustc read more arguments from it): always `None`.
fn parse_opts<'a>(args: &[&'a str], o: &Opts) -> Option<Vec<&'a str>> {
    let mut ops = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        i += 1;
        if a.starts_with('@') {
            return None;
        }
        if a == "--" {
            for rest in &args[i..] {
                if rest.starts_with('@') {
                    return None;
                }
                ops.push(*rest);
            }
            return Some(ops);
        }
        if !a.starts_with('-') || a == "-" {
            ops.push(a);
            continue;
        }
        let long_body = if o.go {
            Some(a.trim_start_matches('-'))
        } else {
            a.strip_prefix("--")
        };
        if let Some(long) = long_body {
            let (name, val) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (long, None),
            };
            if o.long.contains(&name) && val.is_none() {
                continue;
            }
            if o.long_eq.contains(&name) {
                continue;
            }
            if o.long_val.contains(&name) {
                if val.is_none() {
                    match args.get(i) {
                        Some(v) if !v.starts_with('@') => i += 1,
                        _ => return None,
                    }
                }
                continue;
            }
            return None;
        }
        let cl = &a[1..];
        if o.digits && cl.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        for (k, c) in cl.char_indices() {
            if o.short.contains(c) {
                continue;
            }
            if o.short_eq.contains(c) {
                break;
            }
            if o.short_val.contains(c) {
                if k + c.len_utf8() == cl.len() {
                    match args.get(i) {
                        Some(v) if !v.starts_with('@') => i += 1,
                        _ => return None,
                    }
                }
                break;
            }
            return None;
        }
    }
    Some(ops)
}

/// True when every option in `args` is on `o` (see [`parse_opts`]).
fn opts_ok(args: &[&str], o: &Opts) -> bool {
    parse_opts(args, o).is_some()
}

/// Commands that never write a file whatever their arguments.
const HARMLESS: &[&str] = &[
    "echo", "printf", "pwd", "true", "false", "test", "[", "exit", "sleep", "which", "type",
    "basename", "dirname", "whoami", "id",
];

/// Commands that never write a file, with the only options they may take.
fn read_only_opts(w0: &str) -> Option<Opts> {
    let o = match w0 {
        "ls" => Opts {
            short: "laAhRtrSd1FGinp",
            long: &[
                "all",
                "almost-all",
                "human-readable",
                "recursive",
                "reverse",
                "directory",
            ],
            ..Opts::default()
        },
        "cat" => Opts {
            short: "nAbEsTvet",
            long: &["number", "show-all", "squeeze-blank"],
            ..Opts::default()
        },
        "head" | "tail" => Opts {
            short: "qvzF",
            short_val: "nc",
            long: &["quiet", "verbose"],
            long_val: &["lines", "bytes"],
            digits: true,
            ..Opts::default()
        },
        "grep" | "egrep" | "fgrep" => Opts {
            short: "rRnilvcwxhHoqsEFPzLZIaT",
            short_val: "eABCfm",
            long: &[
                "recursive",
                "line-number",
                "ignore-case",
                "files-with-matches",
                "files-without-match",
                "count",
                "word-regexp",
                "line-regexp",
                "invert-match",
                "fixed-strings",
                "extended-regexp",
                "perl-regexp",
                "basic-regexp",
                "quiet",
                "silent",
                "no-filename",
                "with-filename",
                "only-matching",
                "no-messages",
                "text",
                "null",
            ],
            long_val: &[
                "include",
                "exclude",
                "exclude-dir",
                "regexp",
                "file",
                "context",
                "after-context",
                "before-context",
                "max-count",
            ],
            ..Opts::default()
        },
        // Not `--pre` (runs a program per file).
        "rg" => Opts {
            short: "inlwvcuSFULoNHpqx.",
            short_val: "gtTABCemMd",
            long: &[
                "hidden",
                "no-ignore",
                "fixed-strings",
                "ignore-case",
                "smart-case",
                "case-sensitive",
                "line-number",
                "no-line-number",
                "files-with-matches",
                "files-without-match",
                "count",
                "count-matches",
                "word-regexp",
                "line-regexp",
                "invert-match",
                "multiline",
                "follow",
                "files",
                "no-heading",
                "heading",
                "json",
                "only-matching",
                "vimgrep",
                "no-messages",
                "unrestricted",
                "with-filename",
                "no-filename",
                "trim",
                "quiet",
            ],
            long_val: &[
                "glob",
                "iglob",
                "type",
                "type-not",
                "max-count",
                "context",
                "after-context",
                "before-context",
                "regexp",
                "max-depth",
                "sort",
                "sortr",
                "max-columns",
                "max-filesize",
            ],
            ..Opts::default()
        },
        "wc" => Opts {
            short: "lwcmL",
            long: &["lines", "words", "bytes", "chars"],
            ..Opts::default()
        },
        // Not `-C` (compiles a magic file).
        "file" => Opts {
            short: "bLizhkN",
            long: &["brief", "mime", "mime-type", "dereference"],
            ..Opts::default()
        },
        "stat" => Opts {
            short: "Lt",
            short_val: "c",
            long: &["dereference", "terse"],
            long_val: &["format", "printf"],
            ..Opts::default()
        },
        "diff" => Opts {
            short: "uNrqwbBiaEsty",
            short_val: "UCxX",
            long: &[
                "unified",
                "recursive",
                "brief",
                "ignore-all-space",
                "ignore-space-change",
                "ignore-blank-lines",
                "ignore-case",
                "text",
                "new-file",
                "report-identical-files",
                "side-by-side",
                "strip-trailing-cr",
            ],
            long_val: &["exclude"],
            ..Opts::default()
        },
        "cmp" => Opts {
            short: "sl",
            long: &["silent", "quiet", "verbose"],
            ..Opts::default()
        },
        // Not `-o` (output file) or `-T` (temp dir).
        "sort" => Opts {
            short: "rnufbdghiMRVsc",
            short_val: "kt",
            long: &[
                "reverse",
                "numeric-sort",
                "unique",
                "ignore-case",
                "human-numeric-sort",
                "version-sort",
                "stable",
                "check",
            ],
            long_val: &["key", "field-separator"],
            ..Opts::default()
        },
        "cut" => Opts {
            short: "sz",
            short_val: "dfcb",
            long: &["complement", "only-delimited"],
            long_val: &["delimiter", "fields", "characters", "bytes"],
            ..Opts::default()
        },
        "tr" => Opts {
            short: "dscCt",
            ..Opts::default()
        },
        "date" => Opts {
            short: "uRI",
            short_val: "d",
            long: &["utc", "iso-8601"],
            long_val: &["date"],
            ..Opts::default()
        },
        "uname" => Opts {
            short: "asnrvmpio",
            ..Opts::default()
        },
        "hostname" => Opts {
            short: "sf",
            ..Opts::default()
        },
        "realpath" | "readlink" => Opts {
            short: "efmnqsz",
            long: &[
                "canonicalize",
                "canonicalize-existing",
                "canonicalize-missing",
                "no-newline",
                "quiet",
            ],
            ..Opts::default()
        },
        "jq" => Opts {
            short: "rcnsSjeaCM",
            long: &[
                "raw-output",
                "compact-output",
                "null-input",
                "slurp",
                "sort-keys",
                "exit-status",
                "tab",
                "join-output",
                "monochrome-output",
            ],
            ..Opts::default()
        },
        "du" => Opts {
            short: "shcaxk",
            short_val: "d",
            long: &["summarize", "human-readable", "total"],
            long_val: &["max-depth"],
            ..Opts::default()
        },
        "df" => Opts {
            short: "hTk",
            ..Opts::default()
        },
        // Not `-o` (output file) or `-R` (00Tree.html files).
        "tree" => Opts {
            short: "adfilJCsDhpugQNF",
            short_val: "LIP",
            long: &["dirsfirst", "noreport", "gitignore"],
            ..Opts::default()
        },
        "nl" => Opts::default(),
        "od" => Opts {
            short: "cxbdovs",
            short_val: "AtjN",
            ..Opts::default()
        },
        // Not `xxd` (`xxd in out` writes `out`).
        "hexdump" => Opts {
            short: "Cbcdxp",
            short_val: "ns",
            ..Opts::default()
        },
        "sha256sum" | "sha1sum" | "md5sum" => Opts {
            short: "cbtz",
            long: &["check", "binary", "text", "quiet", "status"],
            ..Opts::default()
        },
        "column" => Opts {
            short: "tnx",
            short_val: "s",
            ..Opts::default()
        },
        // Not `-x`/`-X` (run a program) or `-l` (runs ls).
        "fd" => Opts {
            short: "HIiLsagpF0u",
            short_val: "etdE",
            long: &[
                "hidden",
                "no-ignore",
                "ignore-case",
                "case-sensitive",
                "follow",
                "absolute-path",
                "glob",
                "full-path",
                "fixed-strings",
            ],
            long_val: &[
                "extension",
                "type",
                "max-depth",
                "min-depth",
                "exclude",
                "max-results",
            ],
            ..Opts::default()
        },
        _ => return None,
    };
    Some(o)
}

/// `find`: only tests and printing to stdout pass, no actions (`-exec`, `-delete`, `-fprint`).
fn find_ok(args: &[&str]) -> bool {
    const FLAGS: &[&str] = &[
        "-print",
        "-print0",
        "-prune",
        "-empty",
        "-not",
        "!",
        "-o",
        "-a",
        "-and",
        "-or",
        "-follow",
        "-readable",
        "-writable",
        "-executable",
        "-true",
        "-false",
        "-depth",
        "-xdev",
        "-mount",
        "(",
        ")",
        "-ls",
    ];
    const VALUED: &[&str] = &[
        "-name",
        "-iname",
        "-path",
        "-ipath",
        "-wholename",
        "-iwholename",
        "-type",
        "-xtype",
        "-maxdepth",
        "-mindepth",
        "-newer",
        "-mtime",
        "-mmin",
        "-atime",
        "-amin",
        "-ctime",
        "-cmin",
        "-size",
        "-regex",
        "-iregex",
        "-perm",
        "-user",
        "-group",
        "-samefile",
        "-links",
        "-inum",
        "-regextype",
    ];
    let mut i = 0;
    // `-L`/`-P`/`-H`, then the starting points.
    while i < args.len() && matches!(args[i], "-L" | "-P" | "-H") {
        i += 1;
    }
    while i < args.len() && !args[i].starts_with('-') && !matches!(args[i], "(" | "!") {
        i += 1;
    }
    while i < args.len() {
        let a = args[i];
        i += 1;
        if FLAGS.contains(&a) {
            continue;
        }
        if VALUED.contains(&a) {
            i += 1;
            continue;
        }
        return false;
    }
    true
}

/// `Some` for a command on the read-only lists: read-only when its options are allowed.
fn posix_read_only(w0: &str, args: &[&str]) -> Option<One> {
    let ok = match w0 {
        _ if HARMLESS.contains(&w0) => true,
        "find" => find_ok(args),
        // `uniq in out` writes `out`.
        "uniq" => {
            opts_ok(
                args,
                &Opts {
                    short: "cdiuDz",
                    short_val: "fsw",
                    long: &["count", "repeated", "ignore-case", "unique"],
                    ..Opts::default()
                },
            ) && operands(args).len() <= 1
        }
        _ => opts_ok(args, &read_only_opts(w0)?),
    };
    Some(if ok { One::ReadOnly } else { One::Unknown })
}

/// After `--`, what a Rust test binary (libtest) may take. Not `--logfile`.
const LIBTEST: Opts = Opts {
    short: "q",
    short_val: "",
    short_eq: "",
    long: &[
        "nocapture",
        "ignored",
        "include-ignored",
        "exact",
        "show-output",
        "quiet",
    ],
    long_val: &["test-threads", "skip"],
    long_eq: &[],
    digits: false,
    go: false,
};

/// Not `-o` (ini override, e.g. cache_dir), `-p` (plugins), `--basetemp`, `--junitxml`,
/// `-c`/`--rootdir`.
const PYTEST: Opts = Opts {
    short: "qvxsl",
    short_val: "km",
    short_eq: "r",
    long: &[
        "lf",
        "ff",
        "no-header",
        "verbose",
        "quiet",
        "exitfirst",
        "showlocals",
        "strict-markers",
    ],
    long_val: &["maxfail", "tb", "durations"],
    long_eq: &[],
    digits: false,
    go: false,
};

const JEST: Opts = Opts {
    short: "",
    short_val: "t",
    short_eq: "",
    long: &[
        "ci",
        "silent",
        "passWithNoTests",
        "bail",
        "runInBand",
        "verbose",
    ],
    long_val: &["testNamePattern"],
    long_eq: &[],
    digits: false,
    go: false,
};

/// A test-name filter (`cargo test parser::round_trip`): letters, digits, `_` and `:`.
fn is_filter(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':')
}

/// A Python module name (`tests.test_parser`).
fn is_module(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
}

/// Runner operands that name files or directories: they must resolve inside the worktree
/// (checked by the gate), so a runner cannot be pointed at another project.
fn within(ops: &[&str]) -> One {
    // `Key=value` settings (`RunConfiguration.DotnetHostPath=...`) and option-like words
    // (`-p plugin` after `--`) are not paths.
    if ops.iter().any(|o| o.contains('=') || o.starts_with('-')) {
        return One::Unknown;
    }
    if ops.is_empty() {
        One::ReadOnly
    } else {
        One::Writes(
            ops.iter()
                .map(|s| Target::Within((*s).to_owned()))
                .collect(),
        )
    }
}

/// `Some(verdict)` when `opts` allow `args`, with their operands mapped by `f`; else `None`.
fn runner_args(args: &[&str], o: &Opts, f: impl Fn(&[&str]) -> Option<One>) -> Option<One> {
    f(&parse_opts(args, o)?)
}

/// Build and test runners, with only options known not to redirect output, switch project,
/// load config or rewrite sources, and only operands of a known shape: test filters, or
/// paths the gate keeps inside the worktree. Read-only for the gate: their output goes to
/// ignored dirs. The gate is not a sandbox: a runner runs project code a worker may have
/// written (spec §6). `None`: not an allowed runner call.
fn runner(words: &[&str]) -> Option<One> {
    // After `--` a runner passes words on to the tool it runs (dotnet's test host settings,
    // pytest's plugins): only cargo's libtest passthrough is read, below.
    if words[0] != "cargo" && words.contains(&"--") {
        return None;
    }
    let sub = words.get(1).copied().unwrap_or("");
    let rest = words.get(2..).unwrap_or(&[]);
    let no_operands = |ops: &[&str]| ops.is_empty().then_some(One::ReadOnly);
    let paths = |ops: &[&str]| Some(within(ops));
    match words[0] {
        // `uv run` of an allowed runner. Only `--frozen`/`--locked`: plain `uv run` may rewrite
        // uv.lock, outside the task's scope. Every other uv option (project, directory, extra
        // packages, env files) changes what runs or where, so none is accepted.
        "uv" if sub == "run" => {
            let n = rest
                .iter()
                .take_while(|w| matches!(**w, "--frozen" | "--locked"))
                .count();
            let inner = &rest[n..];
            if n == 0 || inner.is_empty() || inner[0].starts_with('-') || inner[0] == "uv" {
                return None;
            }
            runner(inner)
        }
        "cargo" => {
            if !matches!(
                sub,
                "test"
                    | "build"
                    | "check"
                    | "clippy"
                    | "bench"
                    | "doc"
                    | "tree"
                    | "metadata"
                    | "--version"
                    | "-V"
            ) {
                return None;
            }
            let (before, after) = at_dashdash(rest);
            // Not `--config`, `--target-dir`, `--manifest-path`, `--artifact-dir`, `-Z`.
            let cargo = Opts {
                short: "qv",
                short_val: "pjFe",
                long: &[
                    "workspace",
                    "all",
                    "all-targets",
                    "lib",
                    "bins",
                    "tests",
                    "benches",
                    "examples",
                    "release",
                    "locked",
                    "frozen",
                    "offline",
                    "all-features",
                    "no-default-features",
                    "no-run",
                    "no-fail-fast",
                    "quiet",
                    "verbose",
                    "doc",
                    "no-deps",
                    "keep-going",
                    "no-dedupe",
                    "duplicates",
                ],
                long_val: &[
                    "package",
                    "features",
                    "bin",
                    "test",
                    "bench",
                    "example",
                    "exclude",
                    "jobs",
                    "profile",
                    "target",
                    "message-format",
                    "depth",
                    "edges",
                    "format-version",
                    "invert",
                    "prefix",
                    "color",
                ],
                ..Opts::default()
            };
            let ops = parse_opts(before, &cargo)?;
            // A test filter for test/bench; nothing else takes an operand.
            let filters_ok = match sub {
                "test" | "bench" => ops.len() <= 1 && ops.iter().all(|o| is_filter(o)),
                _ => ops.is_empty(),
            };
            if !filters_ok {
                return None;
            }
            let after_ok = match sub {
                "clippy" => parse_opts(
                    after,
                    &Opts {
                        short_val: "DWA",
                        long_val: &["deny", "warn", "allow"],
                        ..Opts::default()
                    },
                )
                .is_some_and(|ops| ops.is_empty()),
                "test" | "bench" => {
                    parse_opts(after, &LIBTEST).is_some_and(|ops| ops.iter().all(|o| is_filter(o)))
                }
                _ => after.is_empty(),
            };
            after_ok.then_some(One::ReadOnly)
        }
        // Arguments after the script name go to the script: none allowed.
        "npm" | "pnpm" | "yarn" | "bun" => ((matches!(sub, "test" | "t") && rest.is_empty())
            || (sub == "run"
                && rest.len() == 1
                && matches!(rest[0], "test" | "lint" | "build" | "typecheck")))
        .then_some(One::ReadOnly),
        // Not `-o`, `-c`, `-coverprofile`, `-cpuprofile`, `-memprofile`, `-trace`,
        // `-outputdir`, `-vettool`, `-exec`, `-toolexec`. Packages are `./dir/...` paths.
        "go" => {
            let pkgs = |ops: &[&str]| {
                let dirs: Vec<&str> = ops
                    .iter()
                    .map(|o| {
                        o.strip_suffix("/...")
                            .or(o.strip_suffix("..."))
                            .unwrap_or(o)
                    })
                    .map(|o| if o.is_empty() { "." } else { o })
                    .collect();
                // Import paths (`github.com/x/y`) name code outside the worktree.
                ops.iter()
                    .all(|o| o.starts_with("./") || o.starts_with("../") || *o == ".")
                    .then(|| within(&dirs))
            };
            match sub {
                "test" => runner_args(
                    rest,
                    &Opts {
                        go: true,
                        long: &[
                            "v", "race", "short", "cover", "failfast", "json", "benchmem",
                        ],
                        long_val: &[
                            "count",
                            "run",
                            "timeout",
                            "p",
                            "tags",
                            "bench",
                            "skip",
                            "parallel",
                            "cpu",
                            "benchtime",
                            "covermode",
                        ],
                        ..Opts::default()
                    },
                    pkgs,
                ),
                "vet" => runner_args(
                    rest,
                    &Opts {
                        go: true,
                        ..Opts::default()
                    },
                    pkgs,
                ),
                "version" => rest.is_empty().then_some(One::ReadOnly),
                "list" => runner_args(
                    rest,
                    &Opts {
                        go: true,
                        long: &["m", "json", "e"],
                        long_val: &["f"],
                        ..Opts::default()
                    },
                    pkgs,
                ),
                _ => None,
            }
        }
        // Test paths, maybe with a node id (`tests/test_x.py::test_y`).
        "pytest" => runner_args(&words[1..], &PYTEST, |ops| {
            let p: Vec<&str> = ops
                .iter()
                .map(|o| o.split("::").next().unwrap_or(o))
                .collect();
            Some(within(&p))
        }),
        "python" | "python3" | "py" => {
            if sub != "-m" {
                return None;
            }
            match words.get(2) {
                Some(&"pytest") => runner_args(&words[3..], &PYTEST, |ops| {
                    let p: Vec<&str> = ops
                        .iter()
                        .map(|o| o.split("::").next().unwrap_or(o))
                        .collect();
                    Some(within(&p))
                }),
                Some(&"unittest") => runner_args(
                    &words[3..],
                    &Opts {
                        short: "vqfb",
                        short_val: "k",
                        ..Opts::default()
                    },
                    |ops| ops.iter().all(|o| is_module(o)).then_some(One::ReadOnly),
                ),
                _ => None,
            }
        }
        "mypy" => runner_args(
            &words[1..],
            &Opts {
                long: &[
                    "strict",
                    "ignore-missing-imports",
                    "no-error-summary",
                    "pretty",
                    "show-error-codes",
                    "no-incremental",
                ],
                ..Opts::default()
            },
            paths,
        ),
        "vitest" => vitest(&words[1..]),
        "jest" => runner_args(&words[1..], &JEST, paths),
        // tsc emits next to the sources unless `--noEmit`, and `--noEmit false` (an operand
        // after it) turns that off: no operands at all. Not `--generateTrace`,
        // `--tsBuildInfoFile`, `--outDir`. `-p`'s project must be inside the worktree.
        "tsc" => {
            let args = &words[1..];
            let ops = parse_opts(
                args,
                &Opts {
                    short: "v",
                    short_val: "p",
                    long: &["noEmit", "pretty", "strict", "skipLibCheck", "version"],
                    long_val: &["project"],
                    ..Opts::default()
                },
            )?;
            if !ops.is_empty()
                || !args
                    .iter()
                    .any(|a| matches!(*a, "--noEmit" | "--version" | "-v"))
            {
                return None;
            }
            let projects: Vec<&str> = args
                .iter()
                .enumerate()
                .filter(|(_, a)| matches!(**a, "-p" | "--project"))
                .filter_map(|(i, _)| args.get(i + 1).copied())
                .chain(args.iter().filter_map(|a| a.strip_prefix("--project=")))
                .collect();
            Some(within(&projects))
        }
        "ruff" => {
            if sub == "--version" {
                return rest.is_empty().then_some(One::ReadOnly);
            }
            if sub != "check" {
                return None;
            }
            runner_args(
                rest,
                &Opts {
                    short: "q",
                    long: &["quiet", "statistics", "no-cache"],
                    long_val: &["select", "ignore", "extend-select", "output-format"],
                    ..Opts::default()
                },
                paths,
            )
        }
        "npx" | "pnpx" => match sub {
            "vitest" => vitest(rest),
            "jest" => runner_args(rest, &JEST, paths),
            "eslint" => eslint(rest),
            _ => None,
        },
        "dotnet" => {
            if sub != "test" {
                return None;
            }
            runner_args(
                rest,
                &Opts {
                    short_val: "cv",
                    long: &["no-build", "no-restore", "nologo"],
                    long_val: &["configuration", "filter", "verbosity", "framework"],
                    ..Opts::default()
                },
                paths,
            )
        }
        // Only `test`: another word is another lifecycle phase (`deploy`, `publish`).
        "mvn" => (sub == "test")
            .then(|| {
                runner_args(
                    rest,
                    &Opts {
                        short: "qBo",
                        long: &["batch-mode", "offline", "quiet"],
                        ..Opts::default()
                    },
                    no_operands,
                )
            })
            .flatten(),
        "gradle" | "./gradlew" | "gradlew" => (sub == "test")
            .then(|| {
                runner_args(
                    rest,
                    &Opts {
                        short: "q",
                        long: &["offline", "quiet", "info", "no-daemon"],
                        long_val: &["tests"],
                        ..Opts::default()
                    },
                    no_operands,
                )
            })
            .flatten(),
        "node" | "deno" => {
            (matches!(sub, "--version" | "-v") && rest.is_empty()).then_some(One::ReadOnly)
        }
        _ => None,
    }
}

fn vitest(args: &[&str]) -> Option<One> {
    let args = match args.first() {
        Some(&"run") => &args[1..],
        _ => args,
    };
    runner_args(
        args,
        &Opts {
            short_val: "t",
            long: &["run", "silent", "passWithNoTests", "bail"],
            long_val: &["testNamePattern"],
            ..Opts::default()
        },
        |ops| Some(within(ops)),
    )
}

/// eslint: only built-in formatters (`--format ./x.js` loads code).
fn eslint(args: &[&str]) -> Option<One> {
    const FORMATTERS: &[&str] = &[
        "stylish",
        "json",
        "json-with-metadata",
        "compact",
        "unix",
        "visualstudio",
        "checkstyle",
        "junit",
        "tap",
        "html",
    ];
    let formats_ok = args.iter().enumerate().all(|(i, a)| {
        let v = if *a == "--format" {
            args.get(i + 1).copied()
        } else if let Some(v) = a.strip_prefix("--format=") {
            Some(v)
        } else {
            return true;
        };
        v.is_some_and(|v| FORMATTERS.contains(&v))
    });
    if !formats_ok {
        return None;
    }
    runner_args(
        args,
        &Opts {
            long: &["quiet", "no-color"],
            long_val: &["max-warnings", "ext", "format"],
            ..Opts::default()
        },
        |ops| Some(within(ops)),
    )
}

/// Splits `args` at the first `--`: (before, after).
fn at_dashdash<'a>(args: &'a [&'a str]) -> (&'a [&'a str], &'a [&'a str]) {
    match args.iter().position(|a| *a == "--") {
        Some(i) => (&args[..i], &args[i + 1..]),
        None => (args, &[]),
    }
}

/// A git pathspec the gate cannot read as a literal path: globs, `:(magic)`, `:/`.
fn pathspec_magic(p: &str) -> bool {
    p.starts_with(':') || p.contains(['*', '?', '['])
}

const GIT_DIFF_LONG: &[&str] = &[
    "stat",
    "name-only",
    "name-status",
    "cached",
    "staged",
    "no-color",
    "word-diff",
    "numstat",
    "shortstat",
    "patch",
    "check",
    "no-patch",
    "summary",
    "minimal",
    "find-renames",
    "quiet",
    "exit-code",
    "no-ext-diff",
    "no-textconv",
    "oneline",
    "merge-base",
    "ignore-all-space",
    "ignore-space-change",
    "no-index",
    "raw",
    "full-index",
    "abbrev-commit",
    "no-renames",
    "histogram",
    "patience",
    "color-words",
];

/// The options each read-only git subcommand may take. Not `--output`, `-O`/`--open-files-in-
/// pager`, `--ext-diff`, `--textconv`, `--pathspec-from-file`, or any abbreviation of them.
fn git_read_opts(sub: &str) -> Option<Opts> {
    let o = match sub {
        "status" => Opts {
            short: "sbz",
            short_eq: "u",
            long: &[
                "short",
                "branch",
                "porcelain",
                "ignored",
                "long",
                "show-stash",
                "ahead-behind",
                "no-ahead-behind",
            ],
            long_val: &["untracked-files"],
            ..Opts::default()
        },
        "diff" | "show" => Opts {
            short: "pswR",
            short_eq: "UMB",
            long: GIT_DIFF_LONG,
            long_val: &[
                "unified",
                "format",
                "pretty",
                "diff-filter",
                "relative",
                "abbrev",
                "stat-width",
            ],
            ..Opts::default()
        },
        "log" => Opts {
            short: "pPsw",
            short_val: "nSGL",
            long: &[
                "oneline",
                "graph",
                "decorate",
                "all",
                "stat",
                "patch",
                "name-only",
                "name-status",
                "follow",
                "reverse",
                "no-merges",
                "merges",
                "first-parent",
                "abbrev-commit",
                "shortstat",
                "numstat",
                "no-patch",
                "simplify-by-decoration",
                "date-order",
                "topo-order",
                "left-right",
                "cherry-pick",
                "boundary",
                "full-history",
            ],
            long_val: &[
                "format",
                "pretty",
                "since",
                "until",
                "after",
                "before",
                "author",
                "committer",
                "grep",
                "max-count",
                "date",
                "skip",
                "diff-filter",
            ],
            digits: true,
            ..Opts::default()
        },
        "blame" => Opts {
            short: "wesltf",
            short_eq: "MC",
            short_val: "L",
            long: &["porcelain", "line-porcelain", "show-email", "root"],
            ..Opts::default()
        },
        "grep" => Opts {
            short: "nilvwcqhHEFPIzoW",
            short_val: "eABCf",
            long: &[
                "line-number",
                "ignore-case",
                "count",
                "word-regexp",
                "files-with-matches",
                "files-without-match",
                "name-only",
                "cached",
                "untracked",
                "no-index",
                "extended-regexp",
                "fixed-strings",
                "perl-regexp",
                "basic-regexp",
                "heading",
                "break",
                "all-match",
                "invert-match",
                "quiet",
                "full-name",
                "only-matching",
                "show-function",
                "function-context",
            ],
            long_val: &[
                "max-depth",
                "context",
                "after-context",
                "before-context",
                "threads",
            ],
            ..Opts::default()
        },
        "ls-files" => Opts {
            short: "omdcsziktv",
            short_val: "xX",
            long: &[
                "others",
                "modified",
                "deleted",
                "cached",
                "stage",
                "exclude-standard",
                "ignored",
                "full-name",
                "error-unmatch",
                "directory",
                "unmerged",
                "killed",
            ],
            long_val: &["exclude"],
            ..Opts::default()
        },
        "rev-parse" => Opts {
            short: "q",
            long: &[
                "show-toplevel",
                "abbrev-ref",
                "short",
                "verify",
                "git-dir",
                "git-common-dir",
                "is-inside-work-tree",
                "is-inside-git-dir",
                "is-bare-repository",
                "show-prefix",
                "show-cdup",
                "symbolic-full-name",
                "quiet",
                "absolute-git-dir",
                "symbolic",
            ],
            long_val: &["short"],
            ..Opts::default()
        },
        "cat-file" => Opts {
            short: "tspe",
            ..Opts::default()
        },
        "ls-tree" => Opts {
            short: "rtdlz",
            long: &["name-only", "name-status", "full-tree", "full-name", "long"],
            ..Opts::default()
        },
        "merge-base" => Opts {
            short: "a",
            long: &["is-ancestor", "all", "independent"],
            ..Opts::default()
        },
        "describe" => Opts {
            long: &[
                "tags",
                "always",
                "long",
                "all",
                "exact-match",
                "first-parent",
            ],
            long_val: &["abbrev", "match", "exclude"],
            ..Opts::default()
        },
        "shortlog" => Opts {
            short: "sne",
            long: &["summary", "numbered", "email"],
            digits: true,
            ..Opts::default()
        },
        "--version" | "version" => Opts::default(),
        // Index and history, never worktree files.
        "add" => Opts {
            short: "AuNvn",
            long: &["all", "update", "intent-to-add", "verbose", "dry-run"],
            ..Opts::default()
        },
        "commit" => Opts {
            short: "aqsvn",
            short_val: "mF",
            long: &[
                "all",
                "amend",
                "no-edit",
                "quiet",
                "allow-empty",
                "signoff",
                "no-verify",
                "verbose",
            ],
            long_val: &["message", "file", "author", "date"],
            ..Opts::default()
        },
        _ => return None,
    };
    Some(o)
}

/// `git <sub>`: read-only, the paths it writes, or unknown.
fn git(words: &[&str]) -> One {
    // `--no-pager` changes nothing; any other global option (`-C dir`, `-c k=v`,
    // `--git-dir`) changes what paths and config mean.
    let words: Vec<&str> = words
        .iter()
        .copied()
        .enumerate()
        .filter(|(i, w)| !(*i == 1 && matches!(*w, "--no-pager" | "-P")))
        .map(|(_, w)| w)
        .collect();
    let Some(&sub) = words.get(1) else {
        return One::ReadOnly;
    };
    let rest = &words[2..];
    if let Some(mut o) = git_read_opts(sub) {
        // git's optional-value options (`--pretty`, `--relative`, `--abbrev`) never take
        // the next word; for the rest the gate asks for `=` too, so that no next word is
        // ever skipped unread.
        o.long_eq = o.long_val;
        o.long_val = &[];
        return if opts_ok(rest, &o) {
            One::ReadOnly
        } else {
            One::Unknown
        };
    }
    let path_cmd = |allowed: Opts, paths: &[&str]| {
        if !opts_ok(rest, &allowed) || paths.iter().any(|p| pathspec_magic(p)) {
            One::Unknown
        } else {
            paths_or_readonly(paths)
        }
    };
    match sub {
        // Only the path form: `git checkout [opts] -- <paths>`.
        "checkout" => match rest.iter().position(|w| *w == "--") {
            Some(i) if rest[..i].iter().all(|w| w.starts_with('-')) => path_cmd(
                Opts {
                    short: "qf",
                    long: &["quiet", "force", "ours", "theirs"],
                    ..Opts::default()
                },
                &rest[i + 1..],
            ),
            _ => One::Unknown,
        },
        "restore" => path_cmd(
            Opts {
                short: "SWq",
                long: &["staged", "worktree", "quiet", "ours", "theirs"],
                ..Opts::default()
            },
            &operands(rest),
        ),
        "rm" => path_cmd(
            Opts {
                short: "rfqn",
                long: &["cached", "quiet", "dry-run", "force"],
                ..Opts::default()
            },
            &operands(rest),
        ),
        "mv" => path_cmd(
            Opts {
                short: "fknv",
                ..Opts::default()
            },
            &operands(rest),
        ),
        _ => One::Unknown,
    }
}

fn paths_or_readonly(p: &[&str]) -> One {
    let p: Vec<&str> = p.iter().copied().filter(|w| *w != "--").collect();
    if p.is_empty() {
        One::Unknown
    } else {
        One::Writes(paths(&p))
    }
}

/// Non-option operands, after a `--` everything.
fn operands<'a>(args: &[&'a str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut ended = false;
    for a in args {
        if !ended && *a == "--" {
            ended = true;
        } else if ended || !a.starts_with('-') || *a == "-" {
            out.push(*a);
        }
    }
    out
}

/// The last path segment of `p`, either separator.
fn base_name(p: &str) -> Option<&str> {
    let t = p.trim_end_matches(['/', '\\']);
    let b = t.rsplit(['/', '\\']).next()?;
    (!b.is_empty() && b != "." && b != "..").then_some(b)
}

/// `cp`/`mv`/`Copy-Item`/`Move-Item` of `sources` to `dest`. Whether `dest` is a directory
/// (then each `dest/<name>` is written) is decided when the gate resolves it.
fn copy_to(sources: &[&str], dest: &str, moves: bool) -> One {
    let mut names = Vec::new();
    for s in sources {
        match base_name(s) {
            Some(n) => names.push(n.to_owned()),
            None => return One::Unknown,
        }
    }
    if names.is_empty() {
        return One::Unknown;
    }
    let mut out = if moves { paths(sources) } else { Vec::new() };
    out.push(Target::Into {
        dest: dest.to_owned(),
        names,
    });
    One::Writes(out)
}

/// `sed`: parses its options, then its script, which must not hold a command that writes,
/// reads or runs a file. Returns the files `-i` rewrites.
fn sed(args: &[&str]) -> One {
    let mut scripts: Vec<&str> = Vec::new();
    let mut files: Vec<&str> = Vec::new();
    let mut in_place = false;
    let mut ended = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        i += 1;
        if ended || !a.starts_with('-') || a == "-" {
            files.push(a);
            continue;
        }
        if a == "--" {
            ended = true;
            continue;
        }
        if let Some(long) = a.strip_prefix("--") {
            let (name, value) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (long, None),
            };
            match (name, value) {
                // A backup suffix is a file of its own, maybe elsewhere (`--in-place=../x/*`).
                ("in-place", None) => in_place = true,
                ("expression", Some(v)) => scripts.push(v),
                ("expression", None) => match args.get(i) {
                    Some(v) => {
                        scripts.push(v);
                        i += 1;
                    }
                    None => return One::Unknown,
                },
                (
                    "quiet" | "silent" | "regexp-extended" | "posix" | "separate" | "unbuffered"
                    | "null-data" | "zero-terminated" | "debug" | "sandbox",
                    None,
                ) => {}
                // `--file` hides the script; anything else is unknown.
                _ => return One::Unknown,
            }
            continue;
        }
        // A short cluster: flags, then `i` (no suffix), or `e` taking the rest or the next word.
        let cl = &a[1..];
        for (k, c) in cl.char_indices() {
            match c {
                'n' | 's' | 'u' | 'z' | 'E' | 'r' => {}
                'i' if k + 1 == cl.len() => in_place = true,
                'e' => {
                    let attached = &cl[k + 1..];
                    if attached.is_empty() {
                        match args.get(i) {
                            Some(v) => {
                                scripts.push(v);
                                i += 1;
                            }
                            None => return One::Unknown,
                        }
                    } else {
                        scripts.push(attached);
                    }
                    break;
                }
                // `-i.bak`, `-f file` and anything unknown.
                _ => return One::Unknown,
            }
        }
    }
    if scripts.is_empty() {
        if files.is_empty() {
            return One::Unknown;
        }
        scripts.push(files.remove(0));
    }
    if !scripts.iter().all(|s| sed_script_safe(s)) {
        return One::Unknown;
    }
    if !in_place {
        return One::ReadOnly;
    }
    if files.contains(&"-") {
        return One::Unknown;
    }
    paths_or_readonly(&files)
}

/// True when a sed script has no command that writes, reads or runs a file. Unsure is false.
fn sed_script_safe(script: &str) -> bool {
    let c: Vec<char> = script.chars().collect();
    let mut i = 0;
    // Skips a delimited part starting after the delimiter; returns the index after its end.
    let skip_part = |mut j: usize, d: char| -> Option<usize> {
        while j < c.len() {
            if c[j] == '\\' {
                j += 2;
            } else if c[j] == d {
                return Some(j + 1);
            } else if c[j] == '\n' {
                return None;
            } else {
                j += 1;
            }
        }
        None
    };
    while i < c.len() {
        if matches!(c[i], ' ' | '\t' | '\n' | ';' | '}') {
            i += 1;
            continue;
        }
        // Addresses: numbers, `$`, `/re/`, `\cREc`, `,`, `~`, `+`, `!`.
        loop {
            match c.get(i) {
                Some(x) if x.is_ascii_digit() || matches!(x, '$' | ',' | '~' | '+' | '!' | ' ') => {
                    i += 1
                }
                Some('/') => match skip_part(i + 1, '/') {
                    Some(j) => {
                        i = j;
                        while matches!(c.get(i), Some('I' | 'M')) {
                            i += 1;
                        }
                    }
                    None => return false,
                },
                Some('\\') => {
                    let Some(&d) = c.get(i + 1) else {
                        return false;
                    };
                    match skip_part(i + 2, d) {
                        Some(j) => i = j,
                        None => return false,
                    }
                }
                _ => break,
            }
        }
        let Some(&cmd) = c.get(i) else {
            return true;
        };
        i += 1;
        match cmd {
            '{' => {}
            '=' | 'd' | 'D' | 'g' | 'G' | 'h' | 'H' | 'l' | 'n' | 'N' | 'p' | 'P' | 'x' | 'z'
            | 'F' => {}
            // Labels and exit codes end at `;` or a blank (GNU).
            ':' | 'b' | 't' | 'T' | 'q' | 'Q' => {
                while i < c.len() && c[i] == ' ' {
                    i += 1;
                }
                while i < c.len() && !matches!(c[i], ';' | ' ' | '\t' | '\n' | '}') {
                    i += 1;
                }
            }
            // Text to the end of the line.
            'a' | 'i' | 'c' => {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
            }
            's' | 'y' => {
                let Some(&d) = c.get(i) else {
                    return false;
                };
                if d == '\\' || d == '\n' {
                    return false;
                }
                let Some(j) = skip_part(i + 1, d) else {
                    return false;
                };
                let Some(j) = skip_part(j, d) else {
                    return false;
                };
                i = j;
                while let Some(&f) = c.get(i) {
                    match f {
                        'g' | 'p' | 'i' | 'I' | 'm' | 'M' => i += 1,
                        x if x.is_ascii_digit() => i += 1,
                        ';' | '\n' | '}' | ' ' | '\t' => break,
                        // `w file`, `e` and anything unknown.
                        _ => return false,
                    }
                }
            }
            // `w`, `W`, `e`, `r`, `R`, `v`, `L` and anything unknown.
            _ => return false,
        }
    }
    true
}

fn posix_one(words: &[&str]) -> One {
    let w0 = words[0];
    let args = &words[1..];
    if let Some(one) = posix_read_only(w0, args) {
        return one;
    }
    if let Some(one) = runner(words) {
        return one;
    }
    // Writers name their targets, but an option the gate does not know may change where they
    // write (`--suffix`, `-t`, `--reference`, `-r`): only known options pass.
    let writer = |o: Opts| -> Option<Vec<&str>> { opts_ok(args, &o).then(|| operands(args)) };
    let named = |o: Opts| match writer(o) {
        Some(ops) => paths_or_readonly(&ops),
        None => One::Unknown,
    };
    match w0 {
        "git" => git(words),
        "rm" => named(Opts {
            short: "rRfivd",
            long: &["force", "recursive", "verbose", "dir"],
            ..Opts::default()
        }),
        "rmdir" => named(Opts {
            short: "pv",
            long: &["parents", "ignore-fail-on-non-empty", "verbose"],
            ..Opts::default()
        }),
        "mkdir" => named(Opts {
            short: "pv",
            long: &["parents", "verbose"],
            ..Opts::default()
        }),
        "touch" => named(Opts {
            short: "ac",
            long: &["no-create"],
            ..Opts::default()
        }),
        "unlink" => named(Opts::default()),
        "tee" => match writer(Opts {
            short: "ai",
            long: &["append", "ignore-interrupts"],
            ..Opts::default()
        }) {
            Some(ops) if ops.is_empty() => One::ReadOnly,
            Some(ops) => One::Writes(paths(&ops)),
            None => One::Unknown,
        },
        // No `-r` (a tree is not mapped file by file), `-t`, `-l`, `-s`, `-b`/`-S` (backup
        // suffixes) or `--parents`.
        "cp" | "mv" => {
            let short = if w0 == "cp" { "pfivn" } else { "fivn" };
            match writer(Opts {
                short,
                long: &["force", "interactive", "verbose", "no-clobber"],
                ..Opts::default()
            }) {
                Some(ops) if ops.len() >= 2 => {
                    let (dest, sources) = ops.split_last().expect("two operands");
                    copy_to(sources, dest, w0 == "mv")
                }
                _ => One::Unknown,
            }
        }
        "chmod" => {
            // The mode comes first and may look like an option (`-x`): take it as it is.
            let mut ops = args
                .iter()
                .copied()
                .skip_while(|a| matches!(*a, "-R" | "-v" | "-f"));
            if ops.next().is_none() {
                return One::Unknown;
            }
            let rest: Vec<&str> = ops.collect();
            if rest.iter().any(|a| a.starts_with('-')) {
                return One::Unknown;
            }
            paths_or_readonly(&rest)
        }
        "sed" => sed(args),
        _ => One::Unknown,
    }
}

/// Lowercased PowerShell command names and aliases, by what they are.
fn ps_canonical(name: &str) -> &'static str {
    match name.to_ascii_lowercase().as_str() {
        "get-childitem" | "gci" | "ls" | "dir" => "ro",
        "get-content" | "gc" | "cat" | "type" => "ro",
        "select-string" | "sls" | "get-location" | "pwd" | "gl" | "test-path" | "get-item"
        | "gi" | "write-output" | "echo" | "write" | "write-host" | "measure-object"
        | "measure" | "resolve-path" | "rvpa" | "select-object" | "select" | "sort-object"
        | "sort" | "get-filehash" | "get-command" | "gcm" | "format-list" | "fl"
        | "format-table" | "ft" | "out-string" | "compare-object" | "get-date" | "split-path"
        | "join-path" | "where" | "exit" => "ro",
        "remove-item" | "rm" | "del" | "erase" | "ri" | "rmdir" | "rd" => "remove-item",
        "set-content" | "sc" => "set-content",
        "add-content" | "ac" => "set-content",
        "clear-content" | "clc" => "set-content",
        "out-file" => "out-file",
        "new-item" | "ni" | "mkdir" | "md" => "new-item",
        "copy-item" | "copy" | "cp" | "cpi" => "copy-item",
        "move-item" | "move" | "mv" | "mi" => "move-item",
        _ => "",
    }
}

/// Parameters that take a value (lowercased, without `-`), per canonical command; anything
/// else starting with `-` is a switch. An unrecognised parameter makes the command unknown.
fn ps_params(
    cmd: &str,
) -> (
    &'static [&'static str],
    &'static [&'static str],
    &'static [&'static str],
) {
    // (target params, other value params, switches)
    match cmd {
        "remove-item" => (
            &["path", "literalpath"],
            &["include", "exclude", "filter"],
            &["recurse", "force", "whatif", "confirm", "r"],
        ),
        "set-content" => (
            &["path", "literalpath"],
            &[
                "value", "encoding", "include", "exclude", "filter", "stream",
            ],
            &[
                "force",
                "nonewline",
                "passthru",
                "whatif",
                "confirm",
                "asbytestream",
            ],
        ),
        "out-file" => (
            &["filepath", "literalpath", "path"],
            &["encoding", "width", "inputobject"],
            &[
                "append",
                "force",
                "noclobber",
                "nonewline",
                "whatif",
                "confirm",
            ],
        ),
        "new-item" => (
            &["path"],
            &["itemtype", "type", "value"],
            &["force", "whatif", "confirm"],
        ),
        // Copy writes only its destination; Move also removes its source.
        "copy-item" => (
            &["path", "literalpath", "destination"],
            &["include", "exclude", "filter"],
            &[
                "recurse",
                "force",
                "passthru",
                "whatif",
                "confirm",
                "container",
            ],
        ),
        "move-item" => (
            &["path", "literalpath", "destination"],
            &["include", "exclude", "filter"],
            &[
                "recurse",
                "force",
                "passthru",
                "whatif",
                "confirm",
                "container",
            ],
        ),
        _ => (&[], &[], &[]),
    }
}

fn ps_one(words: &[&str], piped: bool, windows: bool) -> One {
    let w0 = words[0];
    let lw = w0.to_ascii_lowercase();
    // Off Windows, PowerShell drops these aliases and the native programs run, with POSIX
    // arguments (`sort -o out`).
    if !windows {
        // Case-insensitive file systems (macOS) find `/usr/bin/sort` for `Sort` too.
        match lw.as_str() {
            "cat" | "cp" | "diff" | "ls" | "mv" | "rm" | "rmdir" | "sleep" | "sort" | "tee" => {
                return posix_one(words);
            }
            "ac" | "clear" | "compare" | "cpp" | "kill" | "man" | "mount" | "ps" | "start"
            | "write" => return One::Unknown,
            _ => {}
        }
    }
    // Another PowerShell or a shell with a command string: encoded or not, out of reach.
    if matches!(
        lw.as_str(),
        "powershell"
            | "powershell.exe"
            | "pwsh"
            | "pwsh.exe"
            | "cmd"
            | "cmd.exe"
            | "invoke-expression"
            | "iex"
            | "start-process"
            | "saps"
            | "start"
            | "invoke-command"
            | "icm"
            | "bash"
            | "sh"
    ) {
        return One::Unknown;
    }
    if lw == "git" {
        return git(words);
    }
    if let Some(one) = runner(words) {
        return one;
    }
    let cmd = ps_canonical(w0);
    match cmd {
        "" => One::Unknown,
        "ro" => One::ReadOnly,
        _ => {
            // Remove/Move/Copy/New-Item bind paths from pipeline input (`Get-Item x | Move-Item
            // -Destination y` moves x): which ones is out of reach.
            if piped && matches!(cmd, "remove-item" | "move-item" | "copy-item" | "new-item") {
                return One::Unknown;
            }
            let (targets, values, switches) = ps_params(cmd);
            let mut named: Vec<String> = Vec::new();
            let mut positional: Vec<String> = Vec::new();
            // `-Path` and positional paths are wildcard patterns; only `-LiteralPath` is not.
            let mut patterns: Vec<String> = Vec::new();
            let mut source = false;
            let mut sources: Vec<String> = Vec::new();
            let mut destination: Option<String> = None;
            let mut recurse = false;
            let mut i = 1;
            while i < words.len() {
                let w = words[i];
                if let Some(p) = w.strip_prefix('-').filter(|p| !p.is_empty()) {
                    // `-Path:value` binds inline.
                    let (name, inline) = match p.split_once(':') {
                        Some((n, v)) => (n.to_ascii_lowercase(), Some(v)),
                        None => (p.to_ascii_lowercase(), None),
                    };
                    let is = |list: &[&str]| list.iter().any(|x| *x == name);
                    if is(targets) || is(values) {
                        let v = match inline {
                            Some(v) => v,
                            None => {
                                i += 1;
                                match words.get(i) {
                                    Some(v) => v,
                                    None => return One::Unknown,
                                }
                            }
                        };
                        if is(targets) {
                            named.extend(v.split(',').map(str::to_owned));
                        }
                        if name != "literalpath" && name != "destination" && is(targets) {
                            patterns.push(v.to_owned());
                        }
                        if matches!(name.as_str(), "path" | "literalpath") {
                            source = true;
                            sources.push(v.to_owned());
                        }
                        if name == "destination" {
                            destination = Some(v.to_owned());
                        }
                        // `New-Item -ItemType HardLink|SymbolicLink|Junction`: later writes go
                        // through the link.
                        if matches!(name.as_str(), "itemtype" | "type")
                            && !matches!(v.to_ascii_lowercase().as_str(), "file" | "directory")
                        {
                            return One::Unknown;
                        }
                    } else if !is(switches) {
                        return One::Unknown;
                    } else if matches!(name.as_str(), "recurse" | "r") {
                        recurse = true;
                    }
                } else {
                    positional.push(w.to_owned());
                    patterns.push(w.to_owned());
                }
                i += 1;
            }
            if patterns.iter().any(|p| p.contains(['*', '?', '['])) {
                return One::Unknown;
            }
            // Copy/Move: sources (`-Path`, `-LiteralPath` or the first positional) into the
            // destination (`-Destination` or the second positional). `-Recurse` copies a tree
            // the gate does not map file by file.
            if matches!(cmd, "copy-item" | "move-item") {
                if recurse {
                    return One::Unknown;
                }
                let mut pos = positional.iter();
                let mut sources: Vec<String> = sources;
                if sources.is_empty() {
                    sources.extend(pos.next().cloned());
                }
                let dest = match destination {
                    Some(d) => Some(d),
                    None => pos.next().cloned(),
                };
                if pos.next().is_some() {
                    return One::Unknown;
                }
                let sources: Vec<String> = sources
                    .iter()
                    .flat_map(|s| s.split(','))
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
                let (Some(dest), false) = (dest, sources.is_empty()) else {
                    return One::Unknown;
                };
                let refs: Vec<&str> = sources.iter().map(String::as_str).collect();
                return copy_to(&refs, &dest, cmd == "move-item");
            }
            // Move-Item with no source of its own moves whatever the pipeline names.
            if cmd == "move-item" && !source && positional.is_empty() {
                return One::Unknown;
            }
            // Positional binding: Path first; Set-Content's second positional is its Value.
            let pos_targets: Vec<String> = match cmd {
                "set-content" | "out-file" | "new-item" => positional.into_iter().take(1).collect(),
                _ => positional,
            };
            let all: Vec<String> = named
                .into_iter()
                .chain(pos_targets)
                .flat_map(|s| s.split(',').map(str::to_owned).collect::<Vec<_>>())
                .filter(|s| !s.is_empty())
                .collect();
            if all.is_empty() {
                One::Unknown
            } else {
                One::Writes(all.into_iter().map(Target::Path).collect())
            }
        }
    }
}

fn is_cd(w: &str, d: Dialect) -> bool {
    match d {
        Dialect::Bash => matches!(w, "cd" | "pushd" | "popd"),
        Dialect::PowerShell => matches!(
            w.to_ascii_lowercase().as_str(),
            "cd" | "sl"
                | "chdir"
                | "set-location"
                | "push-location"
                | "pushd"
                | "pop-location"
                | "popd"
        ),
    }
}

/// Environment assignments that change only output or logging, never which program runs or
/// which repository and config it uses.
const SAFE_ENV: &[&str] = &[
    "RUST_LOG",
    "RUST_BACKTRACE",
    "CARGO_TERM_COLOR",
    "CI",
    "NODE_ENV",
    "FORCE_COLOR",
    "NO_COLOR",
    "TERM",
    "LANG",
    "LC_ALL",
    "TZ",
    "DEBUG",
    "PYTHONUNBUFFERED",
    "PYTHONDONTWRITEBYTECODE",
];

/// Whether `cmd` is exactly one call of this very binary finishing a task:
/// `<exe> task done <id> [--session <sid>]`. The runner's prompt tells a worker to run it, and it
/// writes only the board DB, never a file in the worktree. The program must be the same file as
/// `exe` (a script a worker wrote and named `thrust` is not), with no redirect, pipe, glob or
/// expansion, and only plain ids.
pub fn is_own_task_done(cmd: &str, dialect: Dialect, exe: &std::path::Path) -> bool {
    // PowerShell's call operator (`& "path" ...`): the tokenizer refuses a lone `&`, so one
    // leading operator is dropped here and any other `&` still fails to tokenize.
    let cmd = match dialect {
        Dialect::PowerShell => cmd
            .trim_start()
            .strip_prefix('&')
            .map_or(cmd, str::trim_start),
        Dialect::Bash => cmd,
    };
    let toks = match dialect {
        Dialect::Bash => posix_tokens(cmd),
        Dialect::PowerShell => powershell_tokens(cmd),
    };
    let Ok(cmds) = toks.and_then(split) else {
        return false;
    };
    let [c] = cmds.as_slice() else {
        return false;
    };
    if c.piped || !c.redirects.is_empty() || c.words.iter().any(|w| w.expands || w.glob) {
        return false;
    }
    let t: Vec<&str> = c.words.iter().map(|w| w.text.as_str()).collect();
    let id = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
    };
    let same_file = |prog: &str| match (std::fs::canonicalize(prog), std::fs::canonicalize(exe)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    match t.as_slice() {
        [prog, "task", "done", rest @ ..] if same_file(prog) => match rest {
            [task] => id(task),
            [task, "--session", sid] => id(task) && id(sid),
            _ => false,
        },
        _ => false,
    }
}

/// Classifies `cmd`. See the module docs.
pub fn write_targets(cmd: &str, dialect: Dialect) -> ShellVerdict {
    write_targets_on(cmd, dialect, cfg!(windows))
}

/// [`write_targets`] as PowerShell on Windows (`windows`) or elsewhere would run it.
fn write_targets_on(cmd: &str, dialect: Dialect, windows: bool) -> ShellVerdict {
    let toks = match dialect {
        Dialect::Bash => posix_tokens(cmd),
        Dialect::PowerShell => powershell_tokens(cmd),
    };
    let Ok(cmds) = toks.and_then(split) else {
        return ShellVerdict::Unknown;
    };
    let mut writes: Vec<Target> = Vec::new();
    for c in cmds {
        for r in &c.redirects {
            if r.expands || r.glob {
                return ShellVerdict::Unknown;
            }
            if !is_sink(&r.text, dialect) {
                writes.push(Target::Path(r.text.clone()));
            }
        }
        // `VAR=value cmd`: only variables that cannot redirect a program (`GIT_DIR`,
        // `LD_PRELOAD`, `PATH`, `GIT_CONFIG_*` all can) are skipped.
        let mut words: Vec<&Word> = Vec::new();
        for w in &c.words {
            let assign = dialect == Dialect::Bash
                && words.is_empty()
                && w.text.split_once('=').is_some_and(|(k, _)| {
                    !k.is_empty() && k.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
                });
            if !assign {
                words.push(w);
                continue;
            }
            let key = w.text.split_once('=').map_or("", |(k, _)| k);
            if !SAFE_ENV.contains(&key) {
                return ShellVerdict::Unknown;
            }
        }
        if words.is_empty() {
            continue;
        }
        // `@file`: a response file of more arguments, out of reach.
        if words.iter().any(|w| w.expands || w.text.starts_with('@')) {
            return ShellVerdict::Unknown;
        }
        let texts: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
        // `'text' | Out-File f`: a lone string is a value, not a command.
        if dialect == Dialect::PowerShell && words.len() == 1 && words[0].quoted {
            continue;
        }
        // A directory change anywhere makes the whole command unknown: every relative
        // path after it, and the project a runner builds, are no longer the ones checked.
        if is_cd(texts[0], dialect) {
            return ShellVerdict::Unknown;
        }
        let one = match dialect {
            Dialect::Bash => posix_one(&texts),
            Dialect::PowerShell => ps_one(&texts, c.piped, windows),
        };
        match one {
            One::ReadOnly => {}
            // A glob names files the gate cannot list.
            One::Writes(_) if words.iter().any(|w| w.glob) => return ShellVerdict::Unknown,
            One::Writes(w) => writes.extend(
                w.into_iter()
                    .filter(|t| !matches!(t, Target::Path(p) if is_sink(p, dialect))),
            ),
            One::Unknown => return ShellVerdict::Unknown,
        }
    }
    if writes.is_empty() {
        ShellVerdict::ReadOnly
    } else {
        ShellVerdict::Writes(writes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ShellVerdict::{ReadOnly, Unknown};

    /// A runner's operands, which the gate keeps inside the worktree.
    fn inside(paths: &[&str]) -> ShellVerdict {
        ShellVerdict::Writes(
            paths
                .iter()
                .map(|s| Target::Within(s.to_string()))
                .collect(),
        )
    }

    /// Finding N8: off Windows, PowerShell runs native `sort`, `ls`, `cp`, ... with POSIX
    /// arguments.
    #[test]
    fn powershell_off_windows_runs_native_tools() {
        use Dialect::PowerShell as P;
        let off = |c: &str| write_targets_on(c, P, false);
        assert_eq!(off("sort -o ../../x a"), Unknown);
        assert_eq!(off("ls -la"), ReadOnly);
        assert_eq!(off("cp -r ../x src/"), Unknown);
        assert_eq!(off("rm -rf src/old"), w(&["src/old"]));
        assert_eq!(off("kill 1"), Unknown);
        // Round 4, finding 3: names in any case.
        assert_eq!(off("Sort -o ../../CLAUDE.md src/a.ts"), Unknown);
        assert_eq!(off("SORT -o x a"), Unknown);
        assert_eq!(off("Rm -rf src/old"), Unknown);
        assert_eq!(off("Get-ChildItem -Recurse"), ReadOnly);
        // On Windows the same words are PowerShell's aliases.
        assert_eq!(write_targets_on("sort a", P, true), ReadOnly);
    }

    /// The runner tells a worker to run `<thrust> task done`; only that exact call passes.
    #[test]
    fn own_task_done_is_recognized_and_nothing_else() {
        let exe = std::env::current_exe().unwrap();
        let p = exe.to_string_lossy().replace('\\', "/");
        let ok = |c: &str, d| is_own_task_done(c, d, &exe);
        use Dialect::{Bash as B, PowerShell as P};
        assert!(ok(&format!("\"{p}\" task done t_1 --session s-1"), B));
        assert!(ok(&format!("& \"{p}\" task done t_1 --session s-1"), P));
        assert!(ok(&format!("\"{p}\" task done t_1"), B));
        // Anything extra, chained, redirected or substituted is not it.
        for bad in [
            format!("\"{p}\" task done t_1; rm -rf src"),
            format!("\"{p}\" task done t_1 && rm -rf src"),
            format!("\"{p}\" task done t_1 > out.txt"),
            format!("\"{p}\" task done t_1 | tee x"),
            format!("\"{p}\" task done $(id)"),
            format!("\"{p}\" task done t_*"),
            format!("\"{p}\" task done t_1 --session s --board b"),
            format!("\"{p}\" task claim t_1"),
            format!("\"{p}\" board cancel"),
            "thrust task done t_1 --session s".to_owned(),
            "./thrust task done t_1 --session s".to_owned(),
            "\"C:/nowhere/thrust.exe\" task done t_1".to_owned(),
        ] {
            assert!(!ok(&bad, B), "{bad}");
        }
        assert!(!ok(&format!("& \"{p}\" task done t_1; Remove-Item x"), P));
    }

    fn w(paths: &[&str]) -> ShellVerdict {
        ShellVerdict::Writes(paths.iter().map(|s| Target::Path(s.to_string())).collect())
    }

    /// `cp`/`mv` sources (moved: also removed) into `dest`.
    fn into(removed: &[&str], dest: &str, names: &[&str]) -> ShellVerdict {
        let mut t: Vec<Target> = removed
            .iter()
            .map(|s| Target::Path(s.to_string()))
            .collect();
        t.push(Target::Into {
            dest: dest.to_owned(),
            names: names.iter().map(|s| s.to_string()).collect(),
        });
        ShellVerdict::Writes(t)
    }

    #[test]
    fn shell_table() {
        use Dialect::{Bash as B, PowerShell as P};
        let rows: Vec<(&str, Dialect, ShellVerdict)> = vec![
            // read-only
            ("ls -la", B, ReadOnly),
            ("cat src/a.ts", B, ReadOnly),
            ("head -n 5 a | tail -1", B, ReadOnly),
            ("grep -rn foo src", B, ReadOnly),
            ("rg 'a|b' src", B, ReadOnly),
            ("git status", B, ReadOnly),
            ("git log --oneline -5", B, ReadOnly),
            ("git diff HEAD~1", B, ReadOnly),
            ("git show HEAD:src/a.ts", B, ReadOnly),
            ("git add -A && git commit -m 'fix > tests'", B, ReadOnly),
            ("cargo test -p x", B, ReadOnly),
            ("cargo build --release", B, ReadOnly),
            ("npm test", B, ReadOnly),
            ("pnpm test", B, ReadOnly),
            ("pnpm run test -- --watch=false", B, Unknown),
            ("pytest -q tests", B, inside(&["tests"])),
            ("go test ./...", B, inside(&["."])),
            ("python -m pytest", B, ReadOnly),
            ("uv run --frozen pytest -q tests", B, inside(&["tests"])),
            ("uv run --locked python -m pytest", B, ReadOnly),
            ("uv run --frozen --locked pytest", B, ReadOnly),
            ("uv run pytest", B, Unknown),
            ("uv run --frozen", B, Unknown),
            ("uv run --frozen --with evil pytest", B, Unknown),
            ("uv run --frozen --directory ../x pytest", B, Unknown),
            ("uv run --frozen python script.py", B, Unknown),
            ("uv run --frozen uv run --frozen pytest", B, Unknown),
            ("uv run --frozen pytest -p evil", B, Unknown),
            ("uv sync --frozen", B, Unknown),
            ("echo hi 2>&1", B, ReadOnly),
            ("cargo test 2>/dev/null", B, ReadOnly),
            ("ls > /dev/null", B, ReadOnly),
            ("find . -name '*.rs'", B, ReadOnly),
            ("sed -n 1,5p src/a.ts", B, ReadOnly),
            ("wc -l < src/a.ts", B, ReadOnly),
            ("FOO=1 cargo test", B, Unknown),
            ("CI=1 cargo test", B, ReadOnly),
            ("sed -i.bak -e 's/a/b/' src/a.ts", B, Unknown),
            ("# just a comment", B, ReadOnly),
            // writes
            ("echo x > ../y", B, w(&["../y"])),
            ("echo x >> src/log.txt", B, w(&["src/log.txt"])),
            ("echo x >src/a.ts", B, w(&["src/a.ts"])),
            ("cmd 2> err.txt", B, Unknown),
            ("ls 2> err.txt", B, w(&["err.txt"])),
            ("cat a | tee b c", B, w(&["b", "c"])),
            ("rm -rf src/old", B, w(&["src/old"])),
            ("rm -- -weird", B, w(&["-weird"])),
            (
                "mv src/a.ts src/b.ts",
                B,
                into(&["src/a.ts"], "src/b.ts", &["a.ts"]),
            ),
            ("cp src/a.ts lib/a.ts", B, into(&[], "lib/a.ts", &["a.ts"])),
            ("touch src/new.ts", B, w(&["src/new.ts"])),
            ("mkdir -p src/x/y", B, w(&["src/x/y"])),
            ("sed -i 's/a/b/' src/a.ts", B, w(&["src/a.ts"])),
            (
                "sed -i -e 's/a/b/' src/a.ts src/b.ts",
                B,
                w(&["src/a.ts", "src/b.ts"]),
            ),
            ("git checkout -- src/a.ts", B, w(&["src/a.ts"])),
            ("git restore src/a.ts", B, w(&["src/a.ts"])),
            ("git rm src/a.ts", B, w(&["src/a.ts"])),
            ("echo 'a' \"b\" > 'my file.txt'", B, w(&["my file.txt"])),
            ("chmod +x scripts/run.sh", B, w(&["scripts/run.sh"])),
            ("cargo test && echo ok > done.txt", B, w(&["done.txt"])),
            // unknown
            ("bash -c \"rm -rf src\"", B, Unknown),
            ("sh -c 'echo x > y'", B, Unknown),
            ("eval rm x", B, Unknown),
            ("python -c 'open(\"x\",\"w\")'", B, Unknown),
            ("python3 script.py", B, Unknown),
            (
                "node -e \"require('fs').writeFileSync('x','')\"",
                B,
                Unknown,
            ),
            ("echo $(rm x)", B, Unknown),
            ("echo `rm x`", B, Unknown),
            ("rm $FILE", B, Unknown),
            ("echo x > \"$OUT\"", B, Unknown),
            ("find . -name x -delete", B, Unknown),
            ("find . -exec rm {} +", B, Unknown),
            ("ls | xargs rm", B, Unknown),
            ("cat <<EOF > f\nx\nEOF", B, Unknown),
            ("rm ~/x", B, Unknown),
            ("touch src/{a,b}.ts", B, Unknown),
            ("cd .. && rm x", B, Unknown),
            ("git checkout main", B, Unknown),
            ("git reset --hard", B, Unknown),
            ("git stash", B, Unknown),
            ("npm install left-pad", B, Unknown),
            ("cargo fmt", B, Unknown),
            ("sudo rm x", B, Unknown),
            ("(rm x)", B, Unknown),
            ("echo 'unterminated", B, Unknown),
            // PowerShell
            ("Get-ChildItem -Recurse", P, ReadOnly),
            ("Get-Content src/a.ts | Select-String foo", P, ReadOnly),
            ("git status; cargo test", P, ReadOnly),
            ("Get-Content a > $null", P, ReadOnly),
            ("Remove-Item -Recurse -Force src/old", P, w(&["src/old"])),
            (
                "Remove-Item -LiteralPath 'src/a b.ts'",
                P,
                w(&["src/a b.ts"]),
            ),
            ("rm src\\a.ts", P, w(&["src\\a.ts"])),
            ("Set-Content -Path src/a.ts -Value 'x'", P, w(&["src/a.ts"])),
            ("Set-Content src/a.ts 'x'", P, w(&["src/a.ts"])),
            ("Add-Content -Path log.txt -Value x", P, w(&["log.txt"])),
            ("'x' | Out-File -FilePath ..\\y.txt", P, w(&["..\\y.txt"])),
            (
                "New-Item -ItemType Directory -Path src/x -Force",
                P,
                w(&["src/x"]),
            ),
            (
                "Copy-Item src/a.ts -Destination lib/a.ts",
                P,
                into(&[], "lib/a.ts", &["a.ts"]),
            ),
            (
                "Copy-Item src/a.ts lib/a.ts",
                P,
                into(&[], "lib/a.ts", &["a.ts"]),
            ),
            ("Move-Item a.ts b.ts", P, into(&["a.ts"], "b.ts", &["a.ts"])),
            ("echo x > out.txt", P, w(&["out.txt"])),
            ("Remove-Item -Path:src/a.ts", P, w(&["src/a.ts"])),
            ("powershell -EncodedCommand ZQBjAGgAbwA=", P, Unknown),
            ("pwsh -c 'Remove-Item x'", P, Unknown),
            ("Invoke-Expression 'rm x'", P, Unknown),
            ("iex $cmd", P, Unknown),
            ("Remove-Item $env:TEMP\\x", P, Unknown),
            (
                "Get-ChildItem | Where-Object { $_.Length -gt 0 }",
                P,
                Unknown,
            ),
            ("& ./build.ps1", P, Unknown),
            ("Set-Location ..; Remove-Item x", P, Unknown),
            ("New-Item -Name x.ts", P, Unknown),
            ("Remove-Item -Bogus x", P, Unknown),
            ("cmd /c del x", P, Unknown),
            // Review round 1 (u10-findings-r1.md): each bypass, as reported.
            // 1. `>&word` writes `word`.
            (
                "echo pwned >& ../../outside.txt",
                B,
                w(&["../../outside.txt"]),
            ),
            ("cat x >&CLAUDE.md", B, w(&["CLAUDE.md"])),
            ("echo x >&2", B, ReadOnly),
            ("echo x 1>&2 2>&-", B, ReadOnly),
            ("cat <> f", B, w(&["f"])),
            ("Get-Content a >&x", P, Unknown),
            // 2. git subcommands and options that write or run.
            ("git diff --output=../../x", B, Unknown),
            ("git log --output=CLAUDE.md", B, Unknown),
            ("git config core.hooksPath ../h", B, Unknown),
            ("git config core.fsmonitor ./x.sh", B, Unknown),
            ("git branch -f main HEAD", B, Unknown),
            ("git tag -d v1", B, Unknown),
            ("git worktree remove --force ../other", B, Unknown),
            ("git remote set-url origin x", B, Unknown),
            ("git reflog expire --all", B, Unknown),
            ("git grep -O\"sh -c 'rm x'\" foo", B, Unknown),
            ("git grep --open-files-in-pager=vi foo", B, Unknown),
            ("git fetch", B, Unknown),
            ("git --no-pager diff", B, ReadOnly),
            ("git -C ../other status", B, Unknown),
            // 3. sed's attached script forms.
            (
                "sed -i -es/x/y/ CLAUDE.md src/a.ts",
                B,
                w(&["CLAUDE.md", "src/a.ts"]),
            ),
            (
                "sed -i --expression=s/x/y/ ../../etc/f src/a.ts",
                B,
                w(&["../../etc/f", "src/a.ts"]),
            ),
            ("sed -i -f script.sed src/a.ts", B, Unknown),
            ("sed -ie s/x/y/ src/a.ts", B, Unknown),
            // 4. read-only commands with options that write or run.
            ("sort -o ../x a", B, Unknown),
            ("sort -ro ../x a", B, Unknown),
            ("sort a", B, ReadOnly),
            ("uniq a ../x", B, Unknown),
            ("uniq a", B, ReadOnly),
            ("tree -o ../x", B, Unknown),
            ("find . -fprint0 ../x", B, Unknown),
            ("fd . -x rm", B, Unknown),
            ("rg --pre ./evil.sh x", B, Unknown),
            ("sed 's/a/b/w ../../x' f", B, Unknown),
            ("sed 's/.*/rm x/e' f", B, Unknown),
            ("sed -n '1w out' f", B, Unknown),
            ("sed -n '/x/p;s/a/b/g' f", B, ReadOnly),
            ("ruff format", B, Unknown),
            ("ruff check --fix-only", B, Unknown),
            ("ruff check src", B, inside(&["src"])),
            ("vitest -u", B, Unknown),
            ("jest -u", B, Unknown),
            ("npx eslint -o ../x", B, Unknown),
            ("go build -o ../x", B, Unknown),
            ("go build ./...", B, Unknown),
            ("tsc --outDir ../x", B, Unknown),
            ("tsc --noEmit", B, ReadOnly),
            ("cargo build --target-dir ../t", B, Unknown),
            ("pytest --junitxml=../r.xml", B, Unknown),
            // 5. environment prefixes that redirect git or the loader.
            (
                "GIT_WORK_TREE=../other git checkout -- src/a.ts",
                B,
                Unknown,
            ),
            ("GIT_EXTERNAL_DIFF=./x.sh git diff", B, Unknown),
            (
                "GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=core.fsmonitor GIT_CONFIG_VALUE_0=./x.sh git status",
                B,
                Unknown,
            ),
            ("LD_PRELOAD=./x.so ls", B, Unknown),
            ("PATH=.:/usr/bin ls", B, Unknown),
            ("RUST_LOG=debug cargo test", B, ReadOnly),
            // 6. globs and pathspec magic.
            ("echo x > docs/CLAUD?.md", B, Unknown),
            ("rm web/package.jso?", B, Unknown),
            ("git checkout -- 'web/*.json'", B, Unknown),
            ("git checkout -- ':(top)CLAUDE.md'", B, Unknown),
            ("git rm --pathspec-from-file=list x", B, Unknown),
            ("ls *.rs", B, ReadOnly),
            ("rm 'a*b'", B, w(&["a*b"])),
            ("Remove-Item * -Recurse -Force", P, Unknown),
            ("Remove-Item -Path 'src/*.ts'", P, Unknown),
            (
                "Remove-Item -LiteralPath 'src/[x].ts'",
                P,
                w(&["src/[x].ts"]),
            ),
            // 8. links.
            ("cp -l CLAUDE.md src/c.md", B, Unknown),
            ("cp --link CLAUDE.md src/c.md", B, Unknown),
            ("cp -s CLAUDE.md src/c.md", B, Unknown),
            ("ln CLAUDE.md src/c.md", B, Unknown),
            (
                "New-Item -ItemType HardLink -Path src/c.md -Value CLAUDE.md",
                P,
                Unknown,
            ),
            (
                "New-Item -ItemType SymbolicLink -Path src/l -Value ..",
                P,
                Unknown,
            ),
            (
                "New-Item -ItemType Junction -Path src/j -Value ..",
                P,
                Unknown,
            ),
            (
                "New-Item -ItemType File -Path src/n.ts",
                P,
                w(&["src/n.ts"]),
            ),
            // 10. PowerShell pipeline input.
            (
                "Get-Item CLAUDE.md | Move-Item -Destination src/x.md",
                P,
                Unknown,
            ),
            ("Get-ChildItem src | Remove-Item", P, Unknown),
            ("Move-Item -Destination src/x.md", P, Unknown),
            ("Get-Content a | Set-Content src/b.ts", P, w(&["src/b.ts"])),
            // Review round 2 (u10-findings-r2.md): each bypass, as reported.
            // C1. git grep: clusters and abbreviations of -O / --open-files-in-pager.
            (
                "git grep -nO\"sh -c 'echo pwned > ../../x'\" foo",
                B,
                Unknown,
            ),
            ("git grep --op=\"sh -c 'x'\" foo", B, Unknown),
            ("git grep --open=vi foo", B, Unknown),
            ("git diff --out=../../x", B, Unknown),
            ("git log --outp=CLAUDE.md", B, Unknown),
            ("git grep -n foo", B, ReadOnly),
            ("git log --oneline -5", B, ReadOnly),
            // C2. sed: a label ends at `;`, and w/W/e/r/R anywhere are unknown.
            ("sed -n ':a;w ../../x' src/a.ts", B, Unknown),
            ("sed -n ':a w ../../x' src/a.ts", B, Unknown),
            ("sed -n 'ba;w x' src/a.ts", B, Unknown),
            ("sed -n '1r /etc/passwd' src/a.ts", B, Unknown),
            ("sed -n ':a;N;ba' src/a.ts", B, ReadOnly),
            // I1. sed backup suffixes.
            (
                "sed --in-place='../../../outside/*' -e 's/a/a/' src/a.ts",
                B,
                Unknown,
            ),
            ("sed --in-place=.bak -e 's/a/a/' src/a.ts", B, Unknown),
            ("sed --in-place -e 's/a/b/' src/a.ts", B, w(&["src/a.ts"])),
            // I2. copies into a directory: each source's name under it, decided by the gate.
            (
                "cp ../../evil/CLAUDE.md src/",
                B,
                into(&[], "src/", &["CLAUDE.md"]),
            ),
            (
                "Copy-Item ..\\x\\CLAUDE.md src",
                P,
                into(&[], "src", &["CLAUDE.md"]),
            ),
            ("cp -r ../x/.claude src/", B, Unknown),
            ("cp -R ../x src/", B, Unknown),
            ("Copy-Item -Recurse ..\\x src", P, Unknown),
            (
                "mv a.ts b.ts src/",
                B,
                into(&["a.ts", "b.ts"], "src/", &["a.ts", "b.ts"]),
            ),
            ("cp -b -S /../x a b", B, Unknown),
            ("cp --parents a/b c", B, Unknown),
            // I3. runner options: allowlisted.
            ("go test -coverprofile=../../CLAUDE.md ./...", B, Unknown),
            ("go test -cpuprofile ../x ./...", B, Unknown),
            ("go test -memprofile=x ./...", B, Unknown),
            ("go test -trace=x ./...", B, Unknown),
            ("go test -outputdir=../x ./...", B, Unknown),
            ("go test -o ../x ./...", B, Unknown),
            ("go test -vettool=./x ./...", B, Unknown),
            ("go test -run TestX -count=1 ./...", B, inside(&["."])),
            (
                "cargo test --config 'build.target-dir=\"../x\"'",
                B,
                Unknown,
            ),
            ("cargo test -Zunstable-options", B, Unknown),
            ("cargo test -- --logfile ../x", B, Unknown),
            ("cargo test -p thrust-board -- --nocapture", B, ReadOnly),
            (
                "cargo clippy --workspace --all-targets -- -D warnings",
                B,
                ReadOnly,
            ),
            ("pytest -ocache_dir=../x", B, Unknown),
            ("pytest -p evil", B, Unknown),
            ("pytest -q -k parser tests", B, inside(&["tests"])),
            ("tsc --noEmit --generateTrace ../x", B, Unknown),
            ("tsc --noEmit --tsBuildInfoFile ../x", B, Unknown),
            (
                "tsc --noEmit -p tsconfig.json",
                B,
                inside(&["tsconfig.json"]),
            ),
            ("npm test -- -u", B, Unknown),
            ("npx vitest run --outputFile=../x", B, Unknown),
            // The allowlist itself: an unknown option on a read-only command.
            ("ls --hyperlink", B, Unknown),
            ("grep -r --exclude-dir=node_modules foo .", B, ReadOnly),
            ("grep --devices=read foo f", B, Unknown),
            ("cat -X f", B, Unknown),
            ("head -n 5 f", B, ReadOnly),
            ("rg --pre-glob '*.gz' x", B, Unknown),
            ("find . -name '*.rs' -type f", B, ReadOnly),
            ("find . -newer x -fprint ../y", B, Unknown),
            ("touch -r CLAUDE.md src/a.ts", B, Unknown),
            ("rm -rf src/old", B, w(&["src/old"])),
            // Review round 3 (u10-findings-r3.md): each bypass, as reported.
            // N1. Optional-value options never take the next word.
            (
                "git log -1 --pretty --output=CLAUDE.md --format='%H'",
                B,
                Unknown,
            ),
            ("git diff --relative --output=../../x", B, Unknown),
            ("git diff --abbrev --output=../../x", B, Unknown),
            ("git status -u --output=x", B, Unknown),
            ("git rev-parse --short --output=x", B, Unknown),
            ("git describe --abbrev --output=x", B, Unknown),
            ("git diff -U --output=x", B, Unknown),
            ("git log --pretty=oneline -3", B, ReadOnly),
            ("git diff --relative", B, ReadOnly),
            ("git diff -U5 HEAD", B, ReadOnly),
            ("git log --format '%H'", B, ReadOnly),
            // N2. Output operands.
            ("xxd src/a.ts ../../CLAUDE.md", B, Unknown),
            // N3. tsc operands.
            ("tsc --noEmit false", B, Unknown),
            ("tsc --noEmit src/a.ts", B, Unknown),
            // N5. Response files.
            ("tsc @args.txt", B, Unknown),
            ("mypy @flags", B, Unknown),
            ("pytest @args", B, Unknown),
            ("dotnet test @x.rsp", B, Unknown),
            ("cargo clippy -- @args", B, Unknown),
            ("cargo test -p @x", B, Unknown),
            ("echo @x", B, Unknown),
            // N6. Runner operands: fixed words, or paths the gate keeps inside.
            ("gradle test wrapper", B, Unknown),
            ("gradle test publish", B, Unknown),
            ("mvn test deploy", B, Unknown),
            ("mvn test install", B, Unknown),
            (
                "dotnet test ../../other/x.csproj",
                B,
                inside(&["../../other/x.csproj"]),
            ),
            ("pytest ../../other", B, inside(&["../../other"])),
            (
                "pytest tests/test_a.py::test_b",
                B,
                inside(&["tests/test_a.py"]),
            ),
            ("tsc --noEmit -p ../../other", B, inside(&["../../other"])),
            ("mypy ../../other", B, inside(&["../../other"])),
            ("go test github.com/x/y", B, Unknown),
            ("cargo test parser::round_trip", B, ReadOnly),
            ("cargo test ../x", B, Unknown),
            ("cargo test a b", B, Unknown),
            ("python -m unittest tests.test_a", B, ReadOnly),
            ("python -m unittest ../x.py", B, Unknown),
            // N7. eslint formatters.
            ("npx eslint --format ./evil.js src", B, Unknown),
            ("npx eslint --format=../x.js src", B, Unknown),
            ("npx eslint --format json src", B, inside(&["src"])),
            // Review round 4 (u10-findings-r4.md): each bypass, as reported.
            // 1. A directory change anywhere makes the whole command unknown.
            ("cd ../../other && pytest", B, Unknown),
            ("cd ../../other && cargo test", B, Unknown),
            ("cd ../../other && npm test", B, Unknown),
            ("cd ../../other && mvn test", B, Unknown),
            ("cd ../../other && go test ./...", B, Unknown),
            ("cd ../../other && tsc --noEmit", B, Unknown),
            ("cd ../../other && git commit -am x", B, Unknown),
            ("pushd ../../other; pytest; popd", B, Unknown),
            ("cd src", B, Unknown),
            ("Set-Location ..\\..\\other; cargo test", P, Unknown),
            ("sl ..; npm test", P, Unknown),
            ("chdir ..; git status", P, Unknown),
            // 2 and 5. No `--` passthrough for runners but cargo's libtest; no `=` or `-`
            // operands.
            (
                "dotnet test -- RunConfiguration.DotnetHostPath=/abs/other/tool",
                B,
                Unknown,
            ),
            (
                "dotnet test -- RunConfiguration.TestAdaptersPaths=/x",
                B,
                Unknown,
            ),
            ("dotnet test RunConfiguration.DotnetHostPath=/x", B, Unknown),
            ("pytest -- -p some_module", B, Unknown),
            ("pytest -- tests", B, Unknown),
            ("go test -- ./...", B, Unknown),
            ("cargo test -- --nocapture", B, ReadOnly),
            // 3. Off-Windows native names, any case: see powershell_off_windows_runs_native_tools.
        ];
        assert!(rows.len() >= 60, "{} rows", rows.len());
        let bad: Vec<String> = rows
            .iter()
            .filter_map(|(cmd, d, want)| {
                let got = write_targets(cmd, *d);
                (got != *want).then(|| format!("{d:?}: {cmd}\n  got {got:?}\n  want {want:?}"))
            })
            .collect();
        assert!(
            bad.is_empty(),
            "{} rows differ:\n{}",
            bad.len(),
            bad.join("\n")
        );
    }
}
