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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellVerdict {
    /// Writes no file in the worktree.
    ReadOnly,
    /// Writes exactly these paths, as written in the command (relative to its cwd).
    Writes(Vec<String>),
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
    Writes(Vec<String>),
    Unknown,
}

/// Commands that never write a file, given the option checks in [`posix_read_only`].
const POSIX_READ_ONLY: &[&str] = &[
    "ls",
    "cat",
    "head",
    "tail",
    "grep",
    "egrep",
    "fgrep",
    "rg",
    "ag",
    "wc",
    "echo",
    "printf",
    "pwd",
    "which",
    "type",
    "file",
    "stat",
    "diff",
    "cmp",
    "sort",
    "uniq",
    "cut",
    "tr",
    "true",
    "false",
    "test",
    "[",
    "date",
    "whoami",
    "basename",
    "dirname",
    "realpath",
    "readlink",
    "jq",
    "du",
    "df",
    "tree",
    "nl",
    "od",
    "hexdump",
    "sha256sum",
    "md5sum",
    "column",
    "fd",
    "exit",
    "sleep",
    "uname",
    "id",
    "hostname",
];

/// A short-option cluster (`-ro`) holding one of `letters`.
fn short_has(a: &str, letters: &[char]) -> bool {
    a.starts_with('-') && !a.starts_with("--") && a[1..].chars().any(|c| letters.contains(&c))
}

/// `Some` for a command on [`POSIX_READ_ONLY`]: read-only, unless an option makes it write a
/// file or run a program.
fn posix_read_only(w0: &str, args: &[&str]) -> Option<One> {
    if !POSIX_READ_ONLY.contains(&w0) {
        return None;
    }
    let any = |f: &dyn Fn(&str) -> bool| args.iter().any(|a| f(a));
    let writes = match w0 {
        // `sort -o out`.
        "sort" => any(&|a| a.starts_with("--output") || short_has(a, &['o'])),
        // `uniq in out`.
        "uniq" => operands(args).len() > 1,
        // `tree -o out`, `tree -R` (writes 00Tree.html files).
        "tree" => any(&|a| a.starts_with("--output") || short_has(a, &['o', 'R'])),
        // `fd -x cmd`.
        "fd" => any(&|a| a.starts_with("--exec") || short_has(a, &['x', 'X'])),
        // `rg --pre cmd`, `ag --pager cmd`.
        "rg" => any(&|a| a == "--pre" || a.starts_with("--pre=")),
        "ag" => any(&|a| a.starts_with("--pager")),
        // `file -C` compiles a magic file.
        "file" => any(&|a| a == "--compile" || short_has(a, &['C'])),
        _ => false,
    };
    Some(if writes { One::Unknown } else { One::ReadOnly })
}

/// Options that make a build or test runner write somewhere of the caller's choosing, update
/// files in place, or build another project.
fn runner_writes(args: &[&str]) -> bool {
    const PREFIXES: &[&str] = &[
        "--out",
        "--junit",
        "--report",
        "--basetemp",
        "--target-dir",
        "--artifact-dir",
        "--manifest-path",
        "--fix",
        "--update",
        "--cache",
        "--result-log",
        "--resultlog",
        "--log-file",
        "--coverage",
        "--cov",
        "--html",
        "--xml",
        "--write",
    ];
    args.iter().any(|a| {
        let name = a.split('=').next().unwrap_or(a);
        PREFIXES.iter().any(|p| name.starts_with(p))
            || (name.starts_with("--") && name.contains("report"))
            || matches!(name, "-o" | "-u")
    })
}

/// Build and test runners: read-only for the gate (their output goes to ignored dirs).
fn runner_read_only(words: &[&str]) -> bool {
    let sub = words.get(1).copied().unwrap_or("");
    if runner_writes(&words[1..]) {
        return false;
    }
    match words[0] {
        "cargo" => matches!(
            sub,
            "test"
                | "build"
                | "check"
                | "clippy"
                | "nextest"
                | "bench"
                | "doc"
                | "tree"
                | "metadata"
                | "--version"
        ),
        "npm" | "pnpm" | "yarn" | "bun" => {
            matches!(sub, "test" | "t")
                || (sub == "run"
                    && matches!(
                        words.get(2),
                        Some(&("test" | "lint" | "build" | "typecheck"))
                    ))
        }
        // `go build` drops a binary in the cwd; `go test -c` too.
        "go" => matches!(sub, "test" | "vet" | "version" | "list") && !words.contains(&"-c"),
        "pytest" | "vitest" | "jest" | "mypy" => true,
        // tsc emits next to the sources unless told not to.
        "tsc" => words[1..]
            .iter()
            .any(|a| matches!(*a, "--noEmit" | "--version" | "-v")),
        // `ruff format` and `ruff check --fix` rewrite sources.
        "ruff" => matches!(sub, "check" | "--version"),
        "npx" | "pnpx" => matches!(sub, "vitest" | "jest" | "eslint"),
        "python" | "python3" | "py" => {
            sub == "-m" && matches!(words.get(2), Some(&("pytest" | "unittest" | "mypy")))
        }
        // `-f other/pom.xml`, `-p other`: another project's build dir.
        "dotnet" | "mvn" | "gradle" | "./gradlew" | "gradlew" => {
            sub == "test"
                && !words[1..].iter().any(|a| {
                    matches!(*a, "-f" | "--file" | "-p" | "--project-dir")
                        || a.starts_with("--file=")
                        || a.starts_with("--project-dir=")
                })
        }
        "node" | "deno" => matches!(sub, "--version" | "-v"),
        _ => false,
    }
}

/// A git pathspec the gate cannot read as a literal path: globs, `:(magic)`, `:/`.
fn pathspec_magic(p: &str) -> bool {
    p.starts_with(':') || p.contains(['*', '?', '['])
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
    // Options that write a file or run a program: `--output=f`, `-O<pager>`, `--ext-diff`.
    if rest.iter().any(|a| {
        a.starts_with("--output")
            || a.starts_with("-O")
            || a.starts_with("--open-files-in-pager")
            || a.starts_with("--ext-diff")
            || a.starts_with("--pathspec-from-file")
            || a.starts_with("--exec")
    }) {
        return One::Unknown;
    }
    match sub {
        "status" | "log" | "diff" | "show" | "blame" | "grep" | "ls-files" | "rev-parse"
        | "cat-file" | "ls-tree" | "merge-base" | "describe" | "shortlog" | "--version"
        | "version" | "add" | "commit" => One::ReadOnly,
        // Only the path forms: `git checkout -- <paths>`, `git restore <paths>`.
        "checkout" => match rest.iter().position(|w| *w == "--") {
            Some(i) if i == 0 || rest[..i].iter().all(|w| w.starts_with('-')) => {
                git_paths(&rest[i + 1..])
            }
            _ => One::Unknown,
        },
        "restore" | "rm" | "mv" => {
            if sub == "restore"
                && rest
                    .iter()
                    .any(|w| w.starts_with("--source") || w.starts_with("-s"))
            {
                return One::Unknown;
            }
            let paths: Vec<&str> = operands(rest);
            git_paths(&paths)
        }
        _ => One::Unknown,
    }
}

fn git_paths(paths: &[&str]) -> One {
    if paths.iter().any(|p| pathspec_magic(p)) {
        return One::Unknown;
    }
    paths_or_readonly(paths)
}

fn paths_or_readonly(paths: &[&str]) -> One {
    let p: Vec<String> = paths
        .iter()
        .filter(|w| **w != "--")
        .map(|w| w.to_string())
        .collect();
    if p.is_empty() {
        One::Unknown
    } else {
        One::Writes(p)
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

/// `sed`: parses its options, then its script, which must not hold a command that writes a
/// file or runs one (`w`, `W`, `e`, `s///w`, `s///e`). Returns the files `-i` rewrites.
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
            match name {
                "in-place" => in_place = true,
                "expression" => match value.or_else(|| args.get(i).copied()) {
                    Some(v) => {
                        if value.is_none() {
                            i += 1;
                        }
                        scripts.push(v);
                    }
                    None => return One::Unknown,
                },
                "quiet" | "silent" | "regexp-extended" | "posix" | "separate" | "unbuffered"
                | "null-data" | "zero-terminated" | "debug" | "sandbox" => {}
                // `--file` hides the script; anything else is unknown.
                _ => return One::Unknown,
            }
            continue;
        }
        // A short cluster: flags, then `i[SUFFIX]`, or `e`/`f` taking the rest or the next word.
        let cl: Vec<char> = a[1..].chars().collect();
        let mut k = 0;
        while k < cl.len() {
            match cl[k] {
                'n' | 's' | 'u' | 'z' | 'E' | 'r' => k += 1,
                'i' => {
                    in_place = true;
                    // The rest is a backup suffix: a file name of its own.
                    if k + 1 < cl.len() {
                        return One::Unknown;
                    }
                    k += 1;
                }
                'e' => {
                    let attached: String = cl[k + 1..].iter().collect();
                    if attached.is_empty() {
                        match args.get(i) {
                            Some(v) => {
                                scripts.push(v);
                                i += 1;
                            }
                            None => return One::Unknown,
                        }
                    } else {
                        // Borrowed from `a`: the attached script is a suffix of it.
                        scripts.push(&a[a.len() - attached.len()..]);
                    }
                    k = cl.len();
                }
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

/// True when a sed script has no command that writes a file or runs one. Unsure is false.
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
        // Separators and blanks.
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
                        // `I`/`M` address flags.
                        while matches!(c.get(i), Some('I' | 'M')) {
                            i += 1;
                        }
                    }
                    None => return false,
                },
                Some('\\') => {
                    let Some(&d) = c.get(i + 1) else { return false };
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
            // No argument.
            '=' | 'd' | 'D' | 'g' | 'G' | 'h' | 'H' | 'l' | 'n' | 'N' | 'p' | 'P' | 'x' | 'z'
            | 'F' => {}
            // To the end of the line: text, labels, quit codes, files read.
            'a' | 'i' | 'c' | 'b' | 't' | 'T' | ':' | 'q' | 'Q' | 'r' | 'R' | 'L' => {
                while i < c.len()
                    && c[i] != '\n'
                    && !(matches!(cmd, 'b' | 't' | 'T' | 'q' | 'Q') && c[i] == ';')
                {
                    i += 1;
                }
            }
            's' | 'y' => {
                let Some(&d) = c.get(i) else { return false };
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
                // Flags: `w file` and `e` write or run.
                while let Some(&f) = c.get(i) {
                    match f {
                        'g' | 'p' | 'i' | 'I' | 'm' | 'M' => i += 1,
                        x if x.is_ascii_digit() => i += 1,
                        ';' | '\n' | '}' | ' ' | '\t' => break,
                        _ => return false,
                    }
                }
            }
            // `w`, `W`, `e` and anything unknown.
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
    if runner_read_only(words) {
        return One::ReadOnly;
    }
    match w0 {
        "git" => git(words),
        "rm" | "rmdir" | "touch" | "mkdir" | "unlink" => paths_or_readonly(&operands(args)),
        "tee" => {
            let ops = operands(args);
            if ops.is_empty() {
                One::ReadOnly
            } else {
                One::Writes(ops.iter().map(|s| s.to_string()).collect())
            }
        }
        "mv" | "cp" => {
            // `-t dir`; `-l`/`-s` make links, which later writes would go through.
            if args.iter().any(|a| {
                *a == "-t"
                    || a.starts_with("--target-directory")
                    || a.starts_with("--link")
                    || a.starts_with("--symbolic-link")
                    || (w0 == "cp" && short_has(a, &['l', 's', 't']))
                    || (w0 == "mv" && short_has(a, &['t']))
            }) {
                return One::Unknown;
            }
            let ops = operands(args);
            if ops.len() < 2 {
                return One::Unknown;
            }
            if w0 == "mv" {
                paths_or_readonly(&ops)
            } else {
                One::Writes(vec![ops[ops.len() - 1].to_string()])
            }
        }
        "chmod" => {
            let ops = operands(args);
            if ops.len() >= 2 {
                paths_or_readonly(&ops[1..])
            } else {
                One::Unknown
            }
        }
        "sed" => sed(args),
        "find" => {
            if args.iter().any(|a| {
                matches!(
                    *a,
                    "-exec"
                        | "-execdir"
                        | "-ok"
                        | "-okdir"
                        | "-delete"
                        | "-fprint"
                        | "-fprint0"
                        | "-fprintf"
                        | "-fls"
                )
            }) {
                One::Unknown
            } else {
                One::ReadOnly
            }
        }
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
            &["destination"],
            &["path", "literalpath", "include", "exclude", "filter"],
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

fn ps_one(words: &[&str], piped: bool) -> One {
    let w0 = words[0];
    let lw = w0.to_ascii_lowercase();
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
    if runner_read_only(words) {
        return One::ReadOnly;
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
            // Move-Item with no source of its own moves whatever the pipeline names.
            if cmd == "move-item" && !source && positional.is_empty() {
                return One::Unknown;
            }
            // Positional binding: Path first; Copy/Move also take Destination second;
            // Set-Content's second positional is its Value.
            let pos_targets: Vec<String> = match cmd {
                "copy-item" => positional.into_iter().skip(1).take(1).collect(),
                "move-item" => positional.into_iter().take(2).collect(),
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
                One::Writes(all)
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

/// Classifies `cmd`. See the module docs.
pub fn write_targets(cmd: &str, dialect: Dialect) -> ShellVerdict {
    let toks = match dialect {
        Dialect::Bash => posix_tokens(cmd),
        Dialect::PowerShell => powershell_tokens(cmd),
    };
    let Ok(cmds) = toks.and_then(split) else {
        return ShellVerdict::Unknown;
    };
    let mut writes: Vec<String> = Vec::new();
    // A target is relative to the cwd the command runs in; after a `cd` that is not ours.
    let mut moved = false;
    for c in cmds {
        for r in &c.redirects {
            if r.expands || r.glob {
                return ShellVerdict::Unknown;
            }
            if !is_sink(&r.text, dialect) {
                writes.push(r.text.clone());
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
        if words.iter().any(|w| w.expands) {
            return ShellVerdict::Unknown;
        }
        let texts: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
        // `'text' | Out-File f`: a lone string is a value, not a command.
        if dialect == Dialect::PowerShell && words.len() == 1 && words[0].quoted {
            continue;
        }
        if is_cd(texts[0], dialect) {
            moved = true;
            continue;
        }
        let one = match dialect {
            Dialect::Bash => posix_one(&texts),
            Dialect::PowerShell => ps_one(&texts, c.piped),
        };
        match one {
            One::ReadOnly => {}
            // A glob names files the gate cannot list.
            One::Writes(_) if words.iter().any(|w| w.glob) => return ShellVerdict::Unknown,
            One::Writes(w) => writes.extend(w.into_iter().filter(|t| !is_sink(t, dialect))),
            One::Unknown => return ShellVerdict::Unknown,
        }
    }
    if writes.is_empty() {
        ShellVerdict::ReadOnly
    } else if moved {
        ShellVerdict::Unknown
    } else {
        ShellVerdict::Writes(writes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ShellVerdict::{ReadOnly, Unknown};

    fn w(paths: &[&str]) -> ShellVerdict {
        ShellVerdict::Writes(paths.iter().map(|s| s.to_string()).collect())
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
            ("pnpm run test -- --watch=false", B, ReadOnly),
            ("pytest -q tests", B, ReadOnly),
            ("go test ./...", B, ReadOnly),
            ("python -m pytest", B, ReadOnly),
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
            ("mv src/a.ts src/b.ts", B, w(&["src/a.ts", "src/b.ts"])),
            ("cp src/a.ts lib/a.ts", B, w(&["lib/a.ts"])),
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
                w(&["lib/a.ts"]),
            ),
            ("Copy-Item src/a.ts lib/a.ts", P, w(&["lib/a.ts"])),
            ("Move-Item a.ts b.ts", P, w(&["a.ts", "b.ts"])),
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
            ("ruff check src", B, ReadOnly),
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
        ];
        assert!(rows.len() >= 60, "{} rows", rows.len());
        for (cmd, d, want) in &rows {
            assert_eq!(write_targets(cmd, *d), *want, "{d:?}: {cmd}");
        }
    }
}
