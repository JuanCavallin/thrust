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
    /// It began with a quote: in PowerShell, a string expression rather than a command name.
    quoted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Word(Word),
    /// `;`, `&&`, `||`, `|`, `&`, newline.
    Sep,
    /// An output redirection (`>`, `>>`, `>|`, `&>`, `2>`); the next word is its file.
    RedirOut,
    /// `2>&1`-style fd duplication or an input redirection: its operand is not written.
    RedirOther,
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
                out.push(Tok::Sep);
                i += if c.get(i + 1) == Some(&ch) { 2 } else { 1 };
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
                    out.push(Tok::RedirOther);
                    i += 1;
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
                    // `>&2`, `2>&1`: duplication, no file.
                    out.push(Tok::RedirOther);
                    i += 1;
                    continue;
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
                w.text.push(x);
                i += 1;
            }
        }
    }
    flush(&mut cur, &mut out);
    Ok(out)
}

fn empty_word() -> Word {
    Word {
        text: String::new(),
        expands: false,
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
                out.push(Tok::Sep);
                i += if ch == '|' && c.get(i + 1) == Some(&'|') {
                    2
                } else {
                    1
                };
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
                    out.push(Tok::RedirOther);
                    i += 1;
                    // The fd after `>&`.
                    while i < c.len() && c[i].is_ascii_digit() {
                        i += 1;
                    }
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
                    expands: false,
                    quoted: false,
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
struct Cmd {
    words: Vec<Word>,
    redirects: Vec<Word>,
}

fn split(toks: Vec<Tok>) -> Result<Vec<Cmd>, Unresolvable> {
    let mut cmds = Vec::new();
    let mut cur = Cmd {
        words: Vec::new(),
        redirects: Vec::new(),
    };
    let mut it = toks.into_iter().peekable();
    while let Some(t) = it.next() {
        match t {
            Tok::Word(w) => cur.words.push(w),
            Tok::Sep => {
                if !cur.words.is_empty() || !cur.redirects.is_empty() {
                    cmds.push(std::mem::replace(
                        &mut cur,
                        Cmd {
                            words: Vec::new(),
                            redirects: Vec::new(),
                        },
                    ));
                }
            }
            Tok::RedirOut => match it.next() {
                Some(Tok::Word(w)) => cur.redirects.push(w),
                _ => return Err(Unresolvable),
            },
            Tok::RedirOther => {
                // An input file or nothing; skip its operand if it has one.
                if let Some(Tok::Word(_)) = it.peek() {
                    it.next();
                }
            }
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

/// Commands that never write a worktree file (build tools write ignored output only).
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
    "less",
    "more",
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

/// Build and test runners: read-only for the gate (their output goes to ignored dirs).
fn runner_read_only(words: &[&str]) -> bool {
    let sub = words.get(1).copied().unwrap_or("");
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
        "go" => matches!(sub, "test" | "build" | "vet" | "version" | "list"),
        "pytest" | "vitest" | "jest" | "tsc" | "mypy" | "ruff" if !words.contains(&"--fix") => true,
        "npx" | "pnpx" => {
            matches!(sub, "vitest" | "jest" | "tsc" | "eslint") && !words.contains(&"--fix")
        }
        "python" | "python3" | "py" => {
            sub == "-m" && matches!(words.get(2), Some(&("pytest" | "unittest" | "mypy")))
        }
        "dotnet" | "mvn" | "gradle" | "./gradlew" | "gradlew" => sub == "test",
        "node" | "deno" => matches!(sub, "--version" | "-v"),
        _ => false,
    }
}

/// `git <sub>`: read-only, the paths it writes, or unknown.
fn git(words: &[&str]) -> One {
    // Global options before the subcommand (`git -C dir`, `-c k=v`) change what paths mean.
    let Some(&sub) = words.get(1) else {
        return One::ReadOnly;
    };
    let rest = &words[2..];
    match sub {
        "status" | "log" | "diff" | "show" | "blame" | "grep" | "ls-files" | "rev-parse"
        | "shortlog" | "describe" | "fetch" | "remote" | "config" | "add" | "commit" | "tag"
        | "branch" | "worktree" | "cat-file" | "ls-tree" | "merge-base" | "reflog"
        | "--version" => One::ReadOnly,
        // Only the path forms: `git checkout -- <paths>`, `git restore <paths>`.
        "checkout" => match rest.iter().position(|w| *w == "--") {
            Some(i) if i == 0 || rest[..i].iter().all(|w| w.starts_with('-')) => {
                paths_or_readonly(&rest[i + 1..])
            }
            _ => One::Unknown,
        },
        "restore" | "rm" | "mv" => {
            let paths: Vec<&str> = rest
                .iter()
                .copied()
                .filter(|w| !w.starts_with('-'))
                .collect();
            if rest.iter().any(|w| w.starts_with("--source") || *w == "-s") && sub == "restore" {
                return One::Unknown;
            }
            paths_or_readonly(&paths)
        }
        _ => One::Unknown,
    }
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

fn posix_one(words: &[&str]) -> One {
    let w0 = words[0];
    let args = &words[1..];
    if POSIX_READ_ONLY.contains(&w0) {
        return One::ReadOnly;
    }
    if runner_read_only(words) {
        return One::ReadOnly;
    }
    match w0 {
        "git" => git(words),
        "rm" | "rmdir" | "touch" | "mkdir" | "unlink" | "truncate" => {
            if w0 == "truncate" {
                return One::Unknown;
            }
            paths_or_readonly(&operands(args))
        }
        "tee" => {
            let ops = operands(args);
            if ops.is_empty() {
                One::ReadOnly
            } else {
                One::Writes(ops.iter().map(|s| s.to_string()).collect())
            }
        }
        "mv" => {
            if args
                .iter()
                .any(|a| *a == "-t" || a.starts_with("--target-directory"))
            {
                return One::Unknown;
            }
            paths_or_readonly(&operands(args))
        }
        "cp" => {
            if args
                .iter()
                .any(|a| *a == "-t" || a.starts_with("--target-directory"))
            {
                return One::Unknown;
            }
            let ops = operands(args);
            match ops.last() {
                Some(d) if ops.len() >= 2 => One::Writes(vec![d.to_string()]),
                _ => One::Unknown,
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
        "sed" => {
            let in_place = args.iter().any(|a| {
                *a == "--in-place"
                    || a.starts_with("--in-place=")
                    || (a.starts_with("-i") && !a.starts_with("--"))
                    || (a.starts_with('-') && !a.starts_with("--") && a[1..].contains('i'))
            });
            if !in_place {
                return One::ReadOnly;
            }
            // The script is the first operand unless -e/-f gave it.
            let scripted = args
                .iter()
                .any(|a| matches!(*a, "-e" | "-f" | "--expression" | "--file"));
            if scripted {
                // -e takes the next word: drop it before collecting files.
                let mut files = Vec::new();
                let mut skip = false;
                for a in args {
                    if skip {
                        skip = false;
                    } else if matches!(*a, "-e" | "-f" | "--expression" | "--file") {
                        skip = true;
                    } else if !a.starts_with('-') {
                        files.push(*a);
                    }
                }
                paths_or_readonly(&files)
            } else {
                let ops = operands(args);
                if ops.len() >= 2 {
                    paths_or_readonly(&ops[1..])
                } else {
                    One::Unknown
                }
            }
        }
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

fn ps_one(words: &[&str]) -> One {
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
            let (targets, values, switches) = ps_params(cmd);
            let mut named: Vec<String> = Vec::new();
            let mut positional: Vec<String> = Vec::new();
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
                    } else if !is(switches) {
                        return One::Unknown;
                    }
                } else {
                    positional.push(w.to_owned());
                }
                i += 1;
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
            if r.expands {
                return ShellVerdict::Unknown;
            }
            if !is_sink(&r.text, dialect) {
                writes.push(r.text.clone());
            }
        }
        // `VAR=value cmd`: the assignments only set the command's environment.
        let words: Vec<&Word> = c
            .words
            .iter()
            .skip_while(|w| {
                dialect == Dialect::Bash
                    && w.text.split_once('=').is_some_and(|(k, _)| {
                        !k.is_empty() && k.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
                    })
            })
            .collect();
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
            Dialect::PowerShell => ps_one(&texts),
        };
        match one {
            One::ReadOnly => {}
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
            ("FOO=1 cargo test", B, ReadOnly),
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
                "sed -i.bak -e 's/a/b/' src/a.ts src/b.ts",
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
        ];
        assert!(rows.len() >= 60, "{} rows", rows.len());
        for (cmd, d, want) in &rows {
            assert_eq!(write_targets(cmd, *d), *want, "{d:?}: {cmd}");
        }
    }
}
