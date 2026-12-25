//! Which files a shell command writes, without running it (spec §6).
//!
//! A deliberately small classifier. It tokenizes POSIX shell words (quotes, backslashes) or
//! PowerShell words, splits command lists and pipelines, and knows a fixed set of commands:
//!
//! - read-only ones (`ls`, `cat`, `grep`, `git status`, `cargo test`, ...),
//! - writers whose targets it can name (`>`/`>>`, `tee`, `rm`, `mv`, `cp`, `sed -i`, `touch`,
//!   `mkdir`, `git checkout -- <path>`, `Remove-Item`, `Set-Content`, `Out-File`, `New-Item`, ...).
//!
//! It follows `cd <dir>` (the directory must stay inside the worktree, and later relative
//! targets are judged from it), safe environment assignments (`K=v cmd`, `export K=v`,
//! `$env:K = 'v'`), and calls of this binary on the session's own task.
//! In bash, `d=$(mktemp -d)` names a temp folder while the `&&` chain lasts: `cp` may write into
//! it, and copy named files out of it into the worktree.
//!
//! Anything it cannot resolve is [`ShellVerdict::Unknown`]: command substitution, arithmetic,
//! variables (except as arguments of a command that only prints or reads), `eval`, `bash -c`,
//! `python -c`, `node -e`, `find -exec`, `xargs`, encoded PowerShell, heredocs with an unquoted
//! delimiter, brace and tilde expansion, and every command not on its lists. A `$(cmd)` whose
//! command is itself read-only, and a heredoc with a quoted delimiter (`<<'EOF'`, PowerShell's
//! `@'...'@`), only supply words and stdin text and are read; fed to `bash`/`sh` it is read as
//! the script it is, and fed to `python -` it is read when every file it writes is a literal
//! (see [`python_writes`]). `git add` names what it stages ([`Target::Staged`]).
//!
//! Unknown is not a pass by itself: the tiers of ADR 0001
//! (`docs/adr/0001-tiered-command-gate.md`) decide what happens next. T1
//! allows declared commands; T2 runs the command contained (check-and-revert inside the task's
//! disposable worktree, see `gate::tiers` and `hooks::audit`); otherwise an interactive session
//! falls back to the normal permission flow and a headless worker is denied.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    Bash,
    PowerShell,
}

/// One thing a command writes, as written in the command (relative to its cwd).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Path(String),
    /// A runner's file or directory operand, a formatter's file or project, or a `cd`'s
    /// directory: it must resolve inside the worktree, so the command cannot be pointed at
    /// another project. Not judged against the task's scope.
    Within(String),
    /// `cp`/`mv` into `dest`: when `dest` is a directory (or ends with a separator), each
    /// `dest/<name>`; else `dest` itself.
    Into {
        dest: String,
        names: Vec<String>,
    },
    /// A directory `mkdir` makes: it must stay inside the worktree and out of protected
    /// directories, but is not judged against the scope (an empty directory never lands).
    MkDir(String),
    /// A path `git add` stages: a file is judged like a write; a directory by the changed
    /// files under it (what `git add` would stage), not every file it holds.
    Staged(String),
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

/// What joins a command to the one before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Join {
    /// The first command.
    #[default]
    Start,
    /// `;` or a newline: it runs whatever the one before did.
    Seq,
    /// `&&`: it runs only when the one before succeeded.
    And,
    /// `||`: it runs only when the one before failed.
    Or,
    /// `&`: the one before runs in the background.
    Bg,
    /// `|`: it reads the one before's output.
    Pipe,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Word(Word),
    /// A separator or a pipe.
    Op(Join),
    /// PowerShell's call operator `&` before a command name.
    Call,
    /// An output redirection (`>`, `>>`, `>|`, `&>`, `2>`, `>&file`, `<>`); the next word is its
    /// file.
    RedirOut,
    /// An input redirection (`<`, `<&word`): its operand is read, not written.
    RedirIn,
    /// `2>&1`, `>&-`: fd duplication or closing, with no file operand.
    Dup,
    /// A quoted heredoc (`<<'EOF'`): the command's stdin, with this literal body.
    Here(String),
}

struct Unresolvable;

type Toks = Result<Vec<Tok>, Unresolvable>;

fn posix_tokens(s: &str) -> Toks {
    let c: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    let mut cur: Option<Word> = None;
    // Heredoc delimiters read on this line, with their token's index: their bodies start
    // after its newline.
    let mut heredocs: Vec<(String, bool, usize)> = Vec::new();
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
                out.push(Tok::Op(Join::Seq));
                i += 1;
                if ch == '\n' {
                    for (delim, strip, at) in heredocs.drain(..) {
                        let (end, body) = heredoc_end(&c, i, &delim, strip)?;
                        out[at] = Tok::Here(body);
                        i = end;
                    }
                }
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
                out.push(Tok::Op(match (ch, double) {
                    ('|', false) => Join::Pipe,
                    ('|', true) => Join::Or,
                    ('&', true) => Join::And,
                    _ => Join::Bg,
                }));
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
                    // `<<'EOF'` heredocs with a quoted delimiter are read as stdin; the
                    // rest (`<<<`, `<(...)`) is out of reach.
                    if c.get(i + 1) == Some(&'<') && c.get(i + 2) != Some(&'<') {
                        let (delim, strip, end) = heredoc_open(&c, i + 2)?;
                        heredocs.push((delim, strip, out.len()));
                        out.push(Tok::Here(String::new()));
                        i = end;
                        continue;
                    }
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
                    if c[i] == '\n' && !heredocs.is_empty() {
                        return Err(Unresolvable);
                    }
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
                        '`' => return Err(Unresolvable),
                        '\n' if !heredocs.is_empty() => return Err(Unresolvable),
                        '$' => {
                            let end = dollar(&c, i)?;
                            w.text.extend(&c[i..end]);
                            w.expands |= dollar_expands(&c, i, true);
                            i = end;
                        }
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
                    Some('\n') if !heredocs.is_empty() => return Err(Unresolvable),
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
            '$' => {
                let end = dollar(&c, i)?;
                let w = cur.get_or_insert_with(empty_word);
                w.text.extend(&c[i..end]);
                w.expands |= dollar_expands(&c, i, false);
                i = end;
            }
            x => {
                let w = cur.get_or_insert_with(empty_word);
                if x == '{' || (x == '~' && w.text.is_empty()) {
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
    if !heredocs.is_empty() {
        return Err(Unresolvable);
    }
    flush(&mut cur, &mut out);
    Ok(out)
}

/// A heredoc's operator at `i` (just after `<<`): its delimiter, whether `<<-` strips leading
/// tabs, and the index after the delimiter. Only a quoted delimiter (`<<'EOF'`): its body is
/// literal text, never expanded.
fn heredoc_open(c: &[char], mut i: usize) -> Result<(String, bool, usize), Unresolvable> {
    let strip = c.get(i) == Some(&'-');
    if strip {
        i += 1;
    }
    while matches!(c.get(i), Some(' ' | '\t')) {
        i += 1;
    }
    let Some(&q) = c.get(i).filter(|q| matches!(q, '\'' | '"')) else {
        return Err(Unresolvable);
    };
    let start = i + 1;
    let mut j = start;
    while c
        .get(j)
        .is_some_and(|x| x.is_ascii_alphanumeric() || *x == '_')
    {
        j += 1;
    }
    if j == start || c.get(j) != Some(&q) {
        return Err(Unresolvable);
    }
    // `<<'EOF'x` names the delimiter `EOFx`: the word must end at the closing quote.
    if !c
        .get(j + 1)
        .is_none_or(|x| matches!(x, ' ' | '\t' | '\n' | ';' | '|' | '&'))
    {
        return Err(Unresolvable);
    }
    Ok((c[start..j].iter().collect(), strip, j + 1))
}

/// The index after a heredoc body that starts at `i` and ends at a line holding only `delim`,
/// and the body.
fn heredoc_end(
    c: &[char],
    mut i: usize,
    delim: &str,
    strip: bool,
) -> Result<(usize, String), Unresolvable> {
    let mut body = String::new();
    while i < c.len() {
        let eol = c[i..]
            .iter()
            .position(|x| *x == '\n')
            .map_or(c.len(), |p| i + p);
        let line: String = c[i..eol].iter().collect();
        let line = if strip {
            line.trim_start_matches('\t')
        } else {
            &line
        };
        let line = line.strip_suffix('\r').unwrap_or(line);
        i = (eol + 1).min(c.len());
        if line == delim {
            return Ok((i, body));
        }
        body.push_str(line);
        body.push('\n');
    }
    Err(Unresolvable)
}

/// Whether the `$` at `i` starts an expansion whose value the gate cannot see (a variable, a
/// substitution); a `$` before a space, a closing quote, `|` or the end is a literal dollar
/// (`grep -v "ok$"`).
fn dollar_expands(c: &[char], i: usize, in_quotes: bool) -> bool {
    match c.get(i + 1) {
        None => false,
        Some('"' | '\'') => !in_quotes,
        Some(x) => {
            x.is_alphanumeric()
                || matches!(
                    x,
                    '_' | '{' | '(' | '[' | '?' | '$' | '!' | '#' | '*' | '@' | '-'
                )
        }
    }
}

/// A `$` at `i`, quoted or not: the end of what the tokenizer keeps of it. A plain parameter
/// (`$x`, `$?`: the `$` alone, its name follows as text) or a braced one (`${x}`, `${x:-d}`,
/// `${a[0]}`) only expands to text. Unresolvable: command substitution and arithmetic (`$(`,
/// `$[`), and every braced form that evaluates arithmetic or names another variable (bash
/// evaluates a variable's value as an expression there, and `a[$(cmd)]` in it runs `cmd`).
fn dollar(c: &[char], i: usize) -> Result<usize, Unresolvable> {
    match c.get(i + 1) {
        Some('(') if c.get(i + 2) != Some(&'(') => substitution(c, i + 2),
        Some('(' | '[') => Err(Unresolvable),
        Some('{') => braced(c, i + 2),
        _ => Ok(i + 1),
    }
}

/// The end of `$(cmd)` whose body starts at `start`, when `cmd` is a plain read-only command:
/// its output only becomes words, and the words of an expansion are never trusted. The first `)`
/// ends it; a nested substitution, or a `)` inside quotes, leaves the body unbalanced and is
/// refused.
fn substitution(c: &[char], start: usize) -> Result<usize, Unresolvable> {
    let end = c[start..]
        .iter()
        .position(|x| *x == ')')
        .map(|p| start + p)
        .ok_or(Unresolvable)?;
    let inner: String = c[start..end].iter().collect();
    if inner.trim().is_empty() {
        return Err(Unresolvable);
    }
    // Makes a new, empty file or directory under the system temp folder.
    if matches!(inner.as_str(), "mktemp" | "mktemp -d") {
        return Ok(end + 1);
    }
    match write_targets_on(&inner, Dialect::Bash, false, None) {
        ShellVerdict::ReadOnly => Ok(end + 1),
        _ => Err(Unresolvable),
    }
}

/// The end of `${...}` whose body starts at `start`. Its name, an optional digit subscript,
/// then any operator but substring (`:` not followed by `-=?+`), with no `$`, backtick,
/// parenthesis, brace, quote, backslash, `[` or `@` (`${x@P}` expands prompt escapes).
fn braced(c: &[char], start: usize) -> Result<usize, Unresolvable> {
    let mut j = start;
    if c.get(j) == Some(&'#') {
        j += 1;
    }
    let name = j;
    while c
        .get(j)
        .is_some_and(|x| x.is_ascii_alphanumeric() || *x == '_')
    {
        j += 1;
    }
    if j == name {
        if c.get(j) != Some(&'?') {
            return Err(Unresolvable);
        }
        j += 1;
    }
    if c.get(j) == Some(&'[') {
        let digits = j + 1;
        j = digits;
        while c.get(j).is_some_and(char::is_ascii_digit) {
            j += 1;
        }
        if j == digits || c.get(j) != Some(&']') {
            return Err(Unresolvable);
        }
        j += 1;
    }
    if c.get(j) == Some(&':') && !matches!(c.get(j + 1), Some('-' | '=' | '?' | '+')) {
        return Err(Unresolvable);
    }
    while let Some(&x) = c.get(j) {
        match x {
            '}' => return Ok(j + 1),
            '$' | '`' | '(' | ')' | '{' | '\'' | '"' | '\\' | '[' | '@' | '\n' => {
                return Err(Unresolvable);
            }
            _ => j += 1,
        }
    }
    Err(Unresolvable)
}

/// A PowerShell variable at `i` (`$name`, `$env:NAME`, `$?`): the index after it, and whether
/// it is an environment variable. Unresolvable: `${...}`, `$(...)`, scoped and provider names.
fn ps_var(c: &[char], i: usize) -> Result<(usize, bool), Unresolvable> {
    let mut j = i + 1;
    let env = c.len() >= j + 4
        && c[j..j + 4]
            .iter()
            .collect::<String>()
            .eq_ignore_ascii_case("env:");
    if env {
        j += 4;
    } else if c.get(j) == Some(&'?') {
        return Ok((j + 1, false));
    }
    let name = j;
    while c
        .get(j)
        .is_some_and(|x| x.is_ascii_alphanumeric() || *x == '_')
    {
        j += 1;
    }
    if j == name || c.get(j) == Some(&':') {
        return Err(Unresolvable);
    }
    Ok((j, env))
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
    // Open `if (...) {` blocks: each `}` closes one.
    let mut blocks = 0usize;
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
                    out.push(Tok::Op(Join::Or));
                    i += 2;
                } else {
                    out.push(Tok::Op(if ch == '|' { Join::Pipe } else { Join::Seq }));
                    i += 1;
                }
            }
            '&' => {
                // `&&` separates; a lone `&` starting a command is the call operator, anywhere
                // else a background job.
                flush(&mut cur, &mut out);
                if c.get(i + 1) == Some(&'&') {
                    out.push(Tok::Op(Join::And));
                    i += 2;
                } else if matches!(out.last(), None | Some(Tok::Op(_))) {
                    out.push(Tok::Call);
                    i += 1;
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
                        // A lone `$` is text; a variable expands to its value (`"$x.y"` is `$x`
                        // then `.y`); `$(...)` and `${...}` are out of reach.
                        Some('$')
                            if matches!(
                                c.get(i + 1),
                                Some(
                                    ' ' | '\t'
                                        | '"'
                                        | '|'
                                        | ')'
                                        | '.'
                                        | ','
                                        | ';'
                                        | '\\'
                                        | '/'
                                        | '\''
                                        | '*'
                                        | '+'
                                        | ']'
                                        | '>'
                                        | '<'
                                        | '&'
                                )
                            ) =>
                        {
                            w.text.push('$');
                            i += 1;
                        }
                        Some('$') => {
                            let (end, _) = ps_var(&c, i)?;
                            w.text.extend(&c[i..end]);
                            w.expands = true;
                            i = end;
                        }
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
            // `if ($?) {` / `if ($LASTEXITCODE -eq 0) {` after a command: what follows runs
            // only when the command before succeeded (`-ne 0`: failed), like `&&` / `||`.
            'i' | 'I'
                if cur.is_none()
                    && matches!(out.last(), None | Some(Tok::Op(Join::Seq | Join::And)))
                    && ps_if_open(&c, i).is_some() =>
            {
                let (end, join) = ps_if_open(&c, i).expect("checked");
                out.push(Tok::Op(join));
                blocks += 1;
                i = end;
            }
            '}' if blocks > 0 && cur.is_none() => {
                out.push(Tok::Op(Join::Seq));
                blocks -= 1;
                i += 1;
            }
            // A single-quoted here-string `@'` newline ... newline `'@`: literal text.
            '@' if cur.is_none() && c.get(i + 1) == Some(&'\'') => {
                let mut j = i + 2;
                while matches!(c.get(j), Some(' ' | '\t' | '\r')) {
                    j += 1;
                }
                if c.get(j) != Some(&'\n') {
                    return Err(Unresolvable);
                }
                let body_start = j + 1;
                let mut line = body_start;
                let (body_end, end) = loop {
                    if c.get(line..).is_some_and(|r| r.starts_with(&['\'', '@'])) {
                        break (line.saturating_sub(1).max(body_start), line + 2);
                    }
                    match c[line.min(c.len())..].iter().position(|x| *x == '\n') {
                        Some(p) => line += p + 1,
                        None => return Err(Unresolvable),
                    }
                };
                let w = cur.get_or_insert_with(quoted_word);
                w.text.extend(&c[body_start..body_end]);
                i = end;
                // Whatever follows must end the word.
                if !c
                    .get(i)
                    .is_none_or(|x| matches!(x, ' ' | '\t' | '\r' | '\n' | ';' | '|'))
                {
                    return Err(Unresolvable);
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
            // A variable as a whole word (`$LASTEXITCODE`, `$env:X`), or `$env:X=` assigning.
            // Member access, indexing and anything glued after it are out of reach.
            '$' if cur.is_none() => {
                let (end, env) = ps_var(&c, i)?;
                let w = Word {
                    text: c[i..end].iter().collect(),
                    expands: true,
                    ..empty_word()
                };
                match c.get(end) {
                    None | Some(' ' | '\t' | '\r' | '\n' | ';' | '|') => out.push(Tok::Word(w)),
                    Some('=') if env => cur = Some(w),
                    _ => return Err(Unresolvable),
                }
                i = end;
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
    if blocks > 0 {
        return Err(Unresolvable);
    }
    flush(&mut cur, &mut out);
    Ok(out)
}

/// `if ($?) {`, `if ($LASTEXITCODE -eq 0) {` (and `-ne 0`) at `i`: the index after the `{` and
/// how the block's commands follow the one before.
fn ps_if_open(c: &[char], i: usize) -> Option<(usize, Join)> {
    let head: String = c[i..c.len().min(i + 48)].iter().collect();
    let lower = head.to_ascii_lowercase();
    for (cond, join) in [
        ("if ($?)", Join::And),
        ("if ($lastexitcode -eq 0)", Join::And),
        ("if ($lastexitcode -ne 0)", Join::Or),
    ] {
        if let Some(rest) = lower.strip_prefix(cond) {
            let trimmed = rest.trim_start_matches([' ', '\t']);
            if trimmed.starts_with('{') {
                // Byte lengths equal char counts: the condition is ASCII.
                let skipped = cond.len() + (rest.len() - trimmed.len()) + 1;
                return Some((i + skipped, join));
            }
        }
    }
    None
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
    /// How it follows the previous command. `Pipe`: it reads that one's output, and
    /// PowerShell binds paths from it.
    joined: Join,
    /// PowerShell's `& <program> ...`.
    call: bool,
    /// The body of a quoted heredoc it reads as stdin.
    here: Option<String>,
}

fn split(toks: Vec<Tok>) -> Result<Vec<Cmd>, Unresolvable> {
    let mut cmds = Vec::new();
    let mut cur = Cmd::default();
    let mut it = toks.into_iter();
    while let Some(t) = it.next() {
        match t {
            Tok::Word(w) => cur.words.push(w),
            Tok::Op(j) => {
                if !cur.words.is_empty() || !cur.redirects.is_empty() {
                    cmds.push(std::mem::take(&mut cur));
                    cur.joined = j;
                } else if cur.call {
                    return Err(Unresolvable);
                } else if !(j == Join::Seq
                    && matches!(cur.joined, Join::And | Join::Or | Join::Pipe))
                {
                    // A newline after `&&`, `||` or `|` continues the list.
                    cur.joined = j;
                }
            }
            Tok::Call => {
                if cur.call || !cur.words.is_empty() {
                    return Err(Unresolvable);
                }
                cur.call = true;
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
            // Two heredocs on one command: which one is stdin is the shell's business.
            Tok::Here(_) if cur.here.is_some() => return Err(Unresolvable),
            Tok::Here(body) => cur.here = Some(body),
        }
    }
    if cur.call && cur.words.is_empty() {
        return Err(Unresolvable);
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

/// Commands that never write a file whatever their arguments, variables included.
const HARMLESS: &[&str] = &[
    "echo", "printf", "pwd", "true", "false", "test", "[", "exit", "sleep", "which", "type",
    "basename", "dirname", "whoami", "id", "printenv", "seq", "break", "continue",
];

/// Read-only commands with no option that writes a file or runs a program: a variable or `~`
/// among their arguments cannot make them write.
const NO_WRITE_OPTS: &[&str] = &[
    "ls",
    "cat",
    "head",
    "tail",
    "wc",
    "stat",
    "du",
    "df",
    "grep",
    "egrep",
    "fgrep",
    "cut",
    "diff",
    "cmp",
    "nl",
    "od",
    "hexdump",
    "sha256sum",
    "sha1sum",
    "md5sum",
    "realpath",
    "readlink",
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
            long_eq: &["color", "colour"],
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
                "color",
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
        // `set -euo pipefail`: shell options only, nothing is written.
        "set" => args.iter().all(|a| {
            matches!(
                *a,
                "pipefail" | "errexit" | "nounset" | "xtrace" | "verbose"
            ) || (a.len() > 1
                && (a.starts_with('-') || a.starts_with('+'))
                && a[1..]
                    .chars()
                    .all(|c| matches!(c, 'e' | 'u' | 'x' | 'v' | 'o')))
        }),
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
/// The project's own xtask commands that only build and test: `ci` (the repo's check script,
/// `--brief` for its filtered output) and `brief`, whose cargo command must itself pass as a
/// `cargo test` here. Its raw log goes under the target dir, as a build's output does.
fn xtask(rest: &[&str]) -> Option<One> {
    match rest {
        ["ci"] | ["ci", "--brief"] | ["brief"] => Some(One::ReadOnly),
        ["brief", tail @ ..] => {
            let tail = match tail {
                ["--max-lines", n, t @ ..] if n.parse::<u16>().is_ok() => t,
                t => t,
            };
            match tail {
                [] => Some(One::ReadOnly),
                ["--", "test", args @ ..] => {
                    let words: Vec<&str> = ["cargo", "test"].iter().chain(args).copied().collect();
                    runner(&words)
                }
                _ => None,
            }
        }
        _ => None,
    }
}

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
        "cargo" if sub == "fmt" => cargo_fmt(rest),
        "rustfmt" => rustfmt(&words[1..]),
        "cargo" if sub == "xtask" => xtask(rest),
        "cargo" if sub == "run" => {
            let args: Vec<&str> = rest
                .iter()
                .copied()
                .filter(|a| !matches!(*a, "-q" | "--quiet"))
                .collect();
            match args.as_slice() {
                ["-p" | "--package", "xtask", "--", task @ ..] => xtask(task),
                _ => None,
            }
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
                    "manifest-path",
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
            if !after_ok {
                return None;
            }
            // Another project's manifest builds code elsewhere: it must be inside the worktree.
            let manifests = long_values(before, "manifest-path");
            Some(if manifests.is_empty() {
                One::ReadOnly
            } else {
                within(&manifests)
            })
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
            // `-C <dir>`, before or right after the command (go takes no other place), runs it in
            // `dir`: packages are under it.
            let (sub, base, rest) = match &words[1..] {
                ["-C", dir, sub, tail @ ..] | [sub, "-C", dir, tail @ ..] => {
                    (*sub, Some(*dir), tail)
                }
                _ => (sub, None, rest),
            };
            if base.is_some() && !matches!(sub, "test" | "vet") {
                return None;
            }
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
                let dirs: Vec<String> = match base {
                    Some(b) => std::iter::once(b.to_owned())
                        .chain(dirs.iter().map(|d| format!("{b}/{d}")))
                        .collect(),
                    None => dirs.iter().map(|d| (*d).to_owned()).collect(),
                };
                let dirs: Vec<&str> = dirs.iter().map(String::as_str).collect();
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
        // Lists or shows what is not formatted. Not `-w`, which rewrites files.
        "gofmt" => runner_args(
            &words[1..],
            &Opts {
                go: true,
                long: &["l", "d", "s", "e"],
                ..Opts::default()
            },
            |ops| (!ops.is_empty()).then(|| within(ops)),
        ),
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

/// rustfmt options that neither load config nor write elsewhere: not `--config`,
/// `--config-path`, `--print-config`, nor an `--emit` other than `stdout`.
const RUSTFMT: Opts = Opts {
    short: "lqv",
    short_val: "",
    short_eq: "",
    long: &["check", "files-with-diff", "quiet", "verbose"],
    long_val: &["edition", "emit"],
    long_eq: &[],
    digits: false,
    go: false,
};

/// Every value `args` give the long option `name` (`--name v` or `--name=v`).
fn long_values<'a>(args: &[&'a str], name: &str) -> Vec<&'a str> {
    let flag = format!("--{name}");
    let mut out = Vec::new();
    for (i, a) in args.iter().enumerate() {
        if *a == flag {
            out.extend(args.get(i + 1).copied());
        } else if let Some(v) = a
            .strip_prefix(flag.as_str())
            .and_then(|r| r.strip_prefix('='))
        {
            out.push(v);
        }
    }
    out
}

/// `cargo fmt`: with `--check` it only reads. Without, it rewrites the sources of the workspace
/// (or `-p`'s packages) its cwd is in, which must be inside the worktree. Not `--manifest-path`
/// (another project); after `--`, only `--check`, `--edition` and `-l`.
fn cargo_fmt(args: &[&str]) -> Option<One> {
    let (before, after) = at_dashdash(args);
    let ops = parse_opts(
        before,
        &Opts {
            short: "qv",
            short_val: "p",
            long: &["all", "check", "quiet", "verbose"],
            long_val: &["package", "message-format"],
            ..Opts::default()
        },
    )?;
    let passed = parse_opts(
        after,
        &Opts {
            short: "l",
            long: &["check", "files-with-diff"],
            long_val: &["edition"],
            ..Opts::default()
        },
    )?;
    if !ops.is_empty() || !passed.is_empty() {
        return None;
    }
    Some(if args.contains(&"--check") {
        One::ReadOnly
    } else {
        One::Writes(vec![Target::Within(".".into())])
    })
}

/// `rustfmt`: `--check`, `--emit stdout` and stdin only read. Formatting files rewrites them
/// and the module files they declare, so each must be inside the worktree.
fn rustfmt(args: &[&str]) -> Option<One> {
    let ops = parse_opts(args, &RUSTFMT)?;
    let emit = long_values(args, "emit");
    if emit.iter().any(|v| *v != "stdout") {
        return None;
    }
    if ops.is_empty() || !emit.is_empty() || args.contains(&"--check") {
        return Some(One::ReadOnly);
    }
    Some(within(&ops))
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
                "eol",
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
        // Stages the named paths (never `-A`/`-u`/`.`-style sweeps of what the gate cannot
        // list): judged like a write to each, so an out-of-scope file cannot be committed.
        "add" => match path_cmd(
            Opts {
                short: "Nvn",
                long: &["intent-to-add", "verbose", "dry-run"],
                ..Opts::default()
            },
            &operands(rest),
        ) {
            One::Writes(t) => One::Writes(
                t.into_iter()
                    .map(|t| match t {
                        Target::Path(p) => Target::Staged(p),
                        other => other,
                    })
                    .collect(),
            ),
            other => other,
        },
        // Not `-a`/`--all` (every tracked change, in scope or not) or `--amend` (rewrites
        // history); `<paths>` after the message commit only those paths.
        "commit" => {
            let Some(ops) = parse_opts(
                rest,
                &Opts {
                    short: "qsvn",
                    short_val: "mF",
                    long: &["quiet", "allow-empty", "signoff", "no-verify", "verbose"],
                    long_val: &["message", "file", "author", "date"],
                    ..Opts::default()
                },
            ) else {
                return One::Unknown;
            };
            if ops.iter().any(|p| pathspec_magic(p)) {
                One::Unknown
            } else if ops.is_empty() {
                One::ReadOnly
            } else {
                One::Writes(paths(&ops))
            }
        }
        "worktree" => {
            let list = matches!(
                rest,
                ["list"] | ["list", "-v" | "--verbose" | "--porcelain"]
            );
            if list { One::ReadOnly } else { One::Unknown }
        }
        // Listing only: a name creates, renames or deletes a branch.
        "branch" => {
            let mut o = Opts {
                short: "avrl",
                long: &["all", "remotes", "verbose", "list", "show-current"],
                long_val: &[
                    "merged",
                    "no-merged",
                    "contains",
                    "no-contains",
                    "format",
                    "sort",
                ],
                ..Opts::default()
            };
            o.long_eq = o.long_val;
            o.long_val = &[];
            match parse_opts(rest, &o) {
                Some(ops)
                    if ops.is_empty() || rest.iter().any(|w| matches!(*w, "--list" | "-l")) =>
                {
                    One::ReadOnly
                }
                _ => One::Unknown,
            }
        }
        // `git stash list` only: `apply`/`pop` rewrite the worktree.
        "stash" => match (rest.first(), git_read_opts("log")) {
            (Some(&"list"), Some(mut o)) => {
                o.long_eq = o.long_val;
                o.long_val = &[];
                if opts_ok(&rest[1..], &o) {
                    One::ReadOnly
                } else {
                    One::Unknown
                }
            }
            _ => One::Unknown,
        },
        // The path form `git checkout [opts] [<tree-ish>] -- <paths>`.
        "checkout" => match rest.iter().position(|w| *w == "--") {
            Some(i)
                if rest[..i]
                    .iter()
                    .all(|w| w.starts_with('-') || is_tree_ish(w))
                    && rest[..i].iter().filter(|w| !w.starts_with('-')).count() <= 1 =>
            {
                path_cmd(
                    Opts {
                        short: "qf",
                        long: &["quiet", "force", "ours", "theirs"],
                        ..Opts::default()
                    },
                    &rest[i + 1..],
                )
            }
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

/// A revision name: `HEAD~1`, `main`, a hash, `origin/main`, `v1.2^`. No `-`, no `:`, no `@{`.
fn is_tree_ish(w: &str) -> bool {
    !w.is_empty()
        && !w.starts_with('-')
        && w.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | '~' | '^' | '-'))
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
        "mkdir" => match named(Opts {
            short: "pv",
            long: &["parents", "verbose"],
            ..Opts::default()
        }) {
            One::Writes(w) => One::Writes(
                w.into_iter()
                    .map(|t| match t {
                        Target::Path(p) => Target::MkDir(p),
                        t => t,
                    })
                    .collect(),
            ),
            o => o,
        },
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
        "sqlite3" => sqlite3(args),
        _ => One::Unknown,
    }
}

/// `sqlite3 -readonly <db> "<one SELECT>"`: the database is opened read-only and the statement
/// is a single query. Not a dot-command (`.shell`, `.output`), not `ATTACH`, `PRAGMA`, the shell's
/// file functions (`writefile`, `readfile`, `edit`) or `load_extension`; output modes only.
fn sqlite3(args: &[&str]) -> One {
    let Some(ops) = parse_opts(
        args,
        &Opts {
            long: &[
                "readonly", "json", "csv", "header", "noheader", "column", "line", "list",
                "markdown", "table", "box", "batch",
            ],
            go: true,
            ..Opts::default()
        },
    ) else {
        return One::Unknown;
    };
    let [_db, sql] = ops.as_slice() else {
        return One::Unknown;
    };
    if !args.contains(&"-readonly") {
        return One::Unknown;
    }
    let q = sql.trim().trim_end_matches(';').trim_end();
    let lower = q.to_ascii_lowercase();
    let single_select = lower.starts_with("select") && !q.contains(';');
    let banned = [
        "attach",
        "pragma",
        "writefile",
        "readfile",
        "edit(",
        "load_extension",
        "fts3_tokenizer",
    ];
    if single_select && !banned.iter().any(|b| lower.contains(b)) {
        One::ReadOnly
    } else {
        One::Unknown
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
        | "join-path" | "where" | "where-object" | "exit" => "ro",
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

/// Aliases PowerShell drops off Windows, where the native programs of the same name run with
/// POSIX arguments (`sort -o out`). Case-insensitive file systems (macOS) find `/usr/bin/sort`
/// for `Sort` too.
const PS_NATIVE_OFF_WINDOWS: &[&str] = &[
    "cat", "cp", "diff", "ls", "mv", "rm", "rmdir", "sleep", "sort", "tee",
];
/// Dropped aliases whose native namesakes the gate does not know.
const PS_UNKNOWN_OFF_WINDOWS: &[&str] = &[
    "ac", "clear", "compare", "cpp", "kill", "man", "mount", "ps", "start", "write",
];

/// A PowerShell command that only reads or prints, whatever its arguments: a variable among
/// them cannot make it write (PowerShell never reads a variable's value as a parameter name).
fn ps_prints_only(name: &str, windows: bool) -> bool {
    let lw = name.to_ascii_lowercase();
    ps_canonical(&lw) == "ro"
        && (windows
            || !PS_NATIVE_OFF_WINDOWS.contains(&lw.as_str())
                && !PS_UNKNOWN_OFF_WINDOWS.contains(&lw.as_str()))
}

fn ps_one(words: &[&str], piped: bool, windows: bool) -> One {
    let w0 = words[0];
    let lw = w0.to_ascii_lowercase();
    if !windows {
        if PS_NATIVE_OFF_WINDOWS.contains(&lw.as_str()) {
            return posix_one(words);
        }
        if PS_UNKNOWN_OFF_WINDOWS.contains(&lw.as_str()) {
            return One::Unknown;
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
    "PYTHONIOENCODING",
    "RUST_LIB_BACKTRACE",
    "RUST_TEST_THREADS",
    "RUST_MIN_STACK",
    "CARGO_TERM_VERBOSE",
    "CARGO_TERM_QUIET",
    "CARGO_INCREMENTAL",
    "CARGO_BUILD_JOBS",
    // The board's own test knob: how much free memory a run reserves.
    "THRUST_RUN_RESERVE",
];

/// Whether `key` is on [`SAFE_ENV`]; `fold`: compared as Windows does (PowerShell's `$env:`).
fn safe_env(key: &str, fold: bool) -> bool {
    SAFE_ENV
        .iter()
        .any(|k| *k == key || (fold && k.eq_ignore_ascii_case(key)))
}

/// The variable a `KEY=value` word assigns.
fn assign_key(text: &str) -> Option<&str> {
    text.split_once('=')
        .map(|(k, _)| k)
        .filter(|k| !k.is_empty() && k.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_'))
}

/// An environment assignment on its own (`export K=v ...`, `$env:K = 'v'`): `Some(true)` when
/// every key is on [`SAFE_ENV`], `Some(false)` when one is not (or the form is not one the gate
/// reads), `None` when it is no assignment.
fn env_assignment(words: &[&Word], d: Dialect) -> Option<bool> {
    let t: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
    if d == Dialect::Bash {
        return (t[0] == "export").then(|| {
            t.len() > 1
                && t[1..]
                    .iter()
                    .all(|w| assign_key(w).is_some_and(|k| safe_env(k, false)))
        });
    }
    // Only the tokenizer's `$env:` word: a quoted `'$env:X=1'` is a string.
    let body = t[0]
        .get(..5)
        .filter(|p| p.eq_ignore_ascii_case("$env:") && words[0].expands && !words[0].quoted)
        .map(|_| &t[0][5..])?;
    let key = match (body.split_once('='), &t[1..]) {
        // `$env:X` alone: its value, printed.
        (None, []) => return None,
        (Some((k, v)), []) if !v.is_empty() => k,
        (Some((k, "")), [_]) => k,
        (None, [v]) if v.len() > 1 && v.starts_with('=') => body,
        (None, ["=", _]) => body,
        _ => return Some(false),
    };
    Some(safe_env(key, true))
}

/// The directory a `cd` moves to, when the gate can follow it: bash `cd [--] <dir>`, PowerShell
/// `cd|sl|chdir|Set-Location [-Path|-LiteralPath] <dir>`. Not `pushd`/`popd`, `cd -`, `cd` alone
/// (home) or other options; not PowerShell wildcards or provider paths (`env:`). Bash's
/// `CDPATH` comes from the runner: a worker cannot set it (it is not on [`SAFE_ENV`]).
fn cd_dir<'a>(texts: &[&'a str], d: Dialect) -> Option<&'a str> {
    let name = texts[0].to_ascii_lowercase();
    let dir = match d {
        Dialect::Bash => match texts {
            ["cd", dir] | ["cd", "--", dir] => *dir,
            _ => return None,
        },
        Dialect::PowerShell => {
            if !matches!(name.as_str(), "cd" | "sl" | "chdir" | "set-location") {
                return None;
            }
            let (dir, literal) = match texts {
                [_, dir] => (*dir, false),
                [_, p, dir] if p.eq_ignore_ascii_case("-path") => (*dir, false),
                [_, p, dir] if p.eq_ignore_ascii_case("-literalpath") => (*dir, true),
                _ => return None,
            };
            if (!literal && dir.contains(['*', '?', '[']))
                || dir.char_indices().any(|(i, c)| c == ':' && i != 1)
            {
                return None;
            }
            dir
        }
    };
    (!dir.is_empty() && !dir.starts_with('-')).then_some(dir)
}

/// `p` as the session's cwd sees it when it is written in `dir` (`None`: the cwd itself).
fn rebase(dir: Option<&str>, p: &str) -> String {
    let b = p.as_bytes();
    let absolute =
        p.starts_with(['/', '\\']) || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':');
    match dir {
        Some(d) if !absolute => format!("{}/{p}", d.trim_end_matches(['/', '\\'])),
        _ => p.to_owned(),
    }
}

/// `t` judged from `dir` (`None`: the cwd).
fn rebased(t: &Target, d: Option<&str>) -> Target {
    match t {
        Target::Path(p) => Target::Path(rebase(d, p)),
        Target::Within(p) => Target::Within(rebase(d, p)),
        Target::MkDir(p) => Target::MkDir(rebase(d, p)),
        Target::Staged(p) => Target::Staged(rebase(d, p)),
        Target::Into { dest, names } => Target::Into {
            dest: rebase(d, dest),
            names: names.clone(),
        },
    }
}

/// What a quoted heredoc fed to an interpreter as its program writes: `bash`/`sh` (`-s`, `-e`,
/// `-u`, `-x`) read the body as a script; `python`/`python3`/`py` (`-`, `-I`, `-B`, `-u`, `-E`,
/// `-s`, `-S`, `-3`) only when [`python_writes`] can name every file it writes. `None`: not
/// such a command, or a Python script the gate cannot read (the caller judges the command as
/// usual).
fn heredoc_script(
    texts: &[&str],
    body: &str,
    windows: bool,
    own: Option<&Own<'_>>,
    tier: Option<&Tier<'_>>,
) -> Option<ShellVerdict> {
    let (prog, args) = texts.split_first()?;
    match *prog {
        "bash" | "sh" => args
            .iter()
            .all(|a| matches!(*a, "-s" | "-e" | "-u" | "-x" | "-eu" | "-ex" | "-eux"))
            .then(|| classify(body, Dialect::Bash, windows, own, tier)),
        "python" | "python3" | "py" => {
            let ok = args.iter().enumerate().all(|(i, a)| {
                matches!(*a, "-I" | "-B" | "-u" | "-E" | "-s" | "-S" | "-3")
                    || (*a == "-" && i + 1 == args.len())
            });
            if !ok {
                return None;
            }
            let w = python_writes(body)?;
            Some(if w.is_empty() {
                ShellVerdict::ReadOnly
            } else {
                ShellVerdict::Writes(w.into_iter().map(Target::Path).collect())
            })
        }
        _ => None,
    }
}

/// A Python token, as far as [`python_writes`] needs one.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Py {
    Name(String),
    /// A string literal's value (no f-string with a replacement field).
    Str(String),
    /// One punctuation character.
    P(char),
    /// The end of a logical line (a newline outside brackets, or `;`).
    End,
    /// A number or anything else that is data.
    Other,
}

/// Python source as tokens: strings decoded (escapes in non-raw strings), comments dropped.
/// `None` for what the gate will not read: an f-string with a replacement field, bytes the
/// lexer does not know, an unterminated string.
fn py_tokens(src: &str) -> Option<Vec<Py>> {
    let c: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        if ch == '#' {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if ch == '\\' && c.get(i + 1) == Some(&'\n') {
            i += 2;
            continue;
        }
        if ch == '\n' || ch == ';' {
            if depth == 0 && out.last() != Some(&Py::End) {
                out.push(Py::End);
            }
            i += 1;
            continue;
        }
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        // A string, with its prefix (r, b, u, f and pairs, any case).
        let mut j = i;
        while j < c.len() && j - i < 2 && matches!(c[j].to_ascii_lowercase(), 'r' | 'b' | 'u' | 'f')
        {
            j += 1;
        }
        if matches!(c.get(j), Some('\'' | '"')) {
            let prefix: String = c[i..j].iter().collect::<String>().to_ascii_lowercase();
            let raw = prefix.contains('r');
            let fstr = prefix.contains('f');
            let q = c[j];
            let triple = c.get(j + 1) == Some(&q) && c.get(j + 2) == Some(&q);
            let mut k = if triple { j + 3 } else { j + 1 };
            let mut val = String::new();
            loop {
                let x = *c.get(k)?;
                if triple {
                    if x == q && c.get(k + 1) == Some(&q) && c.get(k + 2) == Some(&q) {
                        k += 3;
                        break;
                    }
                } else if x == q {
                    k += 1;
                    break;
                } else if x == '\n' {
                    return None;
                }
                if x == '\\' {
                    let y = *c.get(k + 1)?;
                    if raw {
                        val.push(x);
                        val.push(y);
                    } else {
                        match y {
                            'n' => val.push('\n'),
                            't' => val.push('\t'),
                            '\\' | '\'' | '"' => val.push(y),
                            '\n' => {}
                            // Other escapes (`\x41`, `\u..`) are not decoded: such a literal is
                            // never taken for a path.
                            _ => {
                                val.push('\0');
                            }
                        }
                    }
                    k += 2;
                    continue;
                }
                val.push(x);
                k += 1;
            }
            if fstr {
                // `{{`/`}}` are literal braces; a single `{` runs code.
                let lone = val.replace("{{", "").replace("}}", "");
                if lone.contains(['{', '}']) {
                    return None;
                }
            }
            out.push(Py::Str(val));
            i = k;
            continue;
        }
        if ch.is_alphabetic() || ch == '_' {
            let mut k = i;
            while k < c.len() && (c[k].is_alphanumeric() || c[k] == '_') {
                k += 1;
            }
            out.push(Py::Name(c[i..k].iter().collect()));
            i = k;
            continue;
        }
        if ch.is_ascii_digit() {
            while i < c.len() && (c[i].is_alphanumeric() || c[i] == '.' || c[i] == '_') {
                i += 1;
            }
            out.push(Py::Other);
            continue;
        }
        if !ch.is_ascii_punctuation() {
            return None;
        }
        match ch {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.checked_sub(1)?,
            _ => {}
        }
        out.push(Py::P(ch));
        i += 1;
    }
    if out.last() != Some(&Py::End) {
        out.push(Py::End);
    }
    Some(out)
}

/// Modules a script read by [`python_writes`] may import: none writes a file or runs a program
/// by itself (`os` and `sys` only through the attributes [`OS_READ`] and [`SYS_READ`]).
const PY_MODULES: &[&str] = &[
    "re",
    "json",
    "sys",
    "os",
    "pathlib",
    "textwrap",
    "collections",
    "itertools",
    "functools",
    "string",
    "math",
    "difflib",
    "datetime",
    "typing",
    "dataclasses",
    "hashlib",
    "base64",
    "unicodedata",
    "fnmatch",
    "glob",
    "tomllib",
    "enum",
    "copy",
    "pprint",
    "statistics",
    "csv",
    "random",
    "time",
    "operator",
    "bisect",
    "heapq",
    "decimal",
    "fractions",
    "uuid",
];
/// `os.<attr>` a script may use: paths, the environment and listings.
const OS_READ: &[&str] = &[
    "path",
    "environ",
    "getenv",
    "getcwd",
    "listdir",
    "walk",
    "scandir",
    "stat",
    "sep",
    "linesep",
    "name",
    "cpu_count",
];
/// `sys.<attr>` a script may use.
const SYS_READ: &[&str] = &[
    "argv",
    "stdout",
    "stderr",
    "stdin",
    "exit",
    "version",
    "version_info",
    "platform",
    "maxsize",
];
/// Names that run code, reach other modules or write behind the gate's back.
const PY_BANNED: &[&str] = &[
    "exec",
    "eval",
    "compile",
    "getattr",
    "setattr",
    "delattr",
    "globals",
    "locals",
    "vars",
    "builtins",
    "breakpoint",
    "input",
    "memoryview",
];
/// Path-like methods that write, move or delete. `write_text`/`write_bytes` are read on a
/// literal `Path('<file>')` only.
const PY_WRITE_METHODS: &[&str] = &[
    "write_text",
    "write_bytes",
    "touch",
    "mkdir",
    "unlink",
    "rmdir",
    "rename",
    "symlink_to",
    "hardlink_to",
    "link_to",
    "chmod",
    "lchmod",
    "open",
];

/// The files a Python script writes, when every one is a literal the gate can name: `open(<f>,
/// <mode>)` with a writing mode (`w`, `a`, `x`, `+`) and `Path(<f>).write_text|write_bytes(...)`,
/// where `<f>` is a string literal or a name only ever bound to string literals. `None` for
/// anything else that could write or run code: imports outside [`PY_MODULES`], `os`/`sys`
/// beyond reading, `exec`/`eval`/`getattr`/dunders, `open` used other than as a call, a mode or
/// path the gate cannot read, other Path writers (and `.replace` once `pathlib` is in use).
fn python_writes(src: &str) -> Option<Vec<String>> {
    let t = py_tokens(src)?;
    let name = |k: usize| match t.get(k) {
        Some(Py::Name(n)) => Some(n.as_str()),
        _ => None,
    };
    let p = |k: usize, ch: char| t.get(k) == Some(&Py::P(ch));
    let uses_pathlib = t
        .iter()
        .any(|x| matches!(x, Py::Name(n) if n == "pathlib" || n == "Path"));
    let mut writes: Vec<String> = Vec::new();
    // Statement starts, for imports.
    let mut start = true;
    let mut k = 0;
    while k < t.len() {
        let at_start = start;
        start = t[k] == Py::End;
        let Py::Name(n) = &t[k] else {
            k += 1;
            continue;
        };
        let n = n.as_str();
        if n.starts_with("__") && !matches!(n, "__name__" | "__main__" | "__file__") {
            return None;
        }
        let after_dot = k > 0 && p(k - 1, '.');
        if after_dot {
            if PY_WRITE_METHODS.contains(&n) || (uses_pathlib && n == "replace") {
                // `Path('<lit>').write_text(` is the one writer read here.
                let lit_path = matches!(n, "write_text" | "write_bytes")
                    && k >= 5
                    && p(k - 2, ')')
                    && matches!(&t[k - 3], Py::Str(_))
                    && p(k - 4, '(')
                    && name(k - 5) == Some("Path")
                    && !(k >= 6 && p(k - 6, '.'));
                if !lit_path {
                    return None;
                }
                let Py::Str(f) = &t[k - 3] else {
                    return None;
                };
                writes.push(py_path(f)?);
            }
            k += 1;
            continue;
        }
        if PY_BANNED.contains(&n) {
            return None;
        }
        match n {
            "import" | "from" if at_start => {
                let end = t[k..]
                    .iter()
                    .position(|x| *x == Py::End)
                    .map_or(t.len(), |e| k + e);
                py_import(&t[k..end])?;
                k = end;
                continue;
            }
            "import" | "from" => return None,
            "os" | "sys" => {
                let allowed = if n == "os" { OS_READ } else { SYS_READ };
                if !(p(k + 1, '.') && name(k + 2).is_some_and(|a| allowed.contains(&a))) {
                    return None;
                }
                k += 3;
                continue;
            }
            "open" => {
                if !p(k + 1, '(') {
                    return None;
                }
                let (args, end) = py_args(&t, k + 1)?;
                let pos: Vec<&[Py]> = args
                    .iter()
                    .filter(|a| {
                        !(a.len() >= 2 && matches!(a[0], Py::Name(_)) && a[1] == Py::P('='))
                    })
                    .copied()
                    .collect();
                let kw = |want: &str| {
                    args.iter()
                        .find(|a| {
                            a.len() >= 2 && a[0] == Py::Name(want.to_owned()) && a[1] == Py::P('=')
                        })
                        .map(|a| &a[2..])
                };
                let file = pos.first().copied().or_else(|| kw("file"))?;
                let mode = pos.get(1).copied().or_else(|| kw("mode"));
                let writing = match mode {
                    None => false,
                    Some([Py::Str(m)]) => m.contains(['w', 'a', 'x', '+']),
                    Some(_) => return None,
                };
                if writing {
                    match file {
                        [Py::Str(f)] => writes.push(py_path(f)?),
                        [Py::Name(v)] => writes.extend(py_literal_binding(&t, v)?),
                        _ => return None,
                    }
                }
                k = end;
                continue;
            }
            _ => {}
        }
        k += 1;
    }
    writes.dedup();
    Some(writes)
}

/// A literal Python path as the gate judges it: none with a NUL or an escape it did not decode.
fn py_path(f: &str) -> Option<String> {
    (!f.is_empty() && !f.contains('\0')).then(|| f.to_owned())
}

/// The comma-separated arguments of the call whose `(` is at `open`, and the index after its
/// `)`.
fn py_args(t: &[Py], open: usize) -> Option<(Vec<&[Py]>, usize)> {
    let mut depth = 0usize;
    let mut args = Vec::new();
    let mut from = open + 1;
    let mut k = open;
    loop {
        match t.get(k)? {
            Py::P('(' | '[' | '{') => depth += 1,
            Py::P(')' | ']' | '}') => {
                depth -= 1;
                if depth == 0 {
                    if k > from {
                        args.push(&t[from..k]);
                    }
                    return Some((args, k + 1));
                }
            }
            Py::P(',') if depth == 1 => {
                args.push(&t[from..k]);
                from = k + 1;
            }
            _ => {}
        }
        k += 1;
    }
}

/// An import statement a script may hold: modules from [`PY_MODULES`] (dotted ones by their
/// first part), never `*`, and `os`/`sys` neither renamed nor taken apart beyond what
/// [`OS_READ`]/[`SYS_READ`] allow.
fn py_import(stmt: &[Py]) -> Option<()> {
    let names: Vec<&str> = stmt
        .iter()
        .filter_map(|x| match x {
            Py::Name(n) => Some(n.as_str()),
            _ => None,
        })
        .collect();
    if stmt.contains(&Py::P('*')) {
        return None;
    }
    let module_ok = |m: &str| PY_MODULES.contains(&m);
    match names.first().copied()? {
        "import" => {
            // `import a.b, c as d`: each first part allowed; `os`/`sys` never renamed.
            let mut k = 1;
            while k < stmt.len() {
                let Py::Name(m) = &stmt[k] else {
                    return None;
                };
                if !module_ok(m) {
                    return None;
                }
                k += 1;
                while matches!(stmt.get(k), Some(Py::P('.'))) {
                    k += 2;
                }
                if matches!(stmt.get(k), Some(Py::Name(a)) if a == "as") {
                    if matches!(m.as_str(), "os" | "sys") {
                        return None;
                    }
                    k += 2;
                }
                match stmt.get(k) {
                    None => return Some(()),
                    Some(Py::P(',')) => k += 1,
                    _ => return None,
                }
            }
            Some(())
        }
        "from" => {
            let m = *names.get(1)?;
            if !module_ok(m) || matches!(stmt.get(1), Some(Py::P('.'))) {
                return None;
            }
            let at = names.iter().position(|n| *n == "import")?;
            let what = &names[at + 1..];
            let dotted = stmt.get(2) == Some(&Py::P('.'));
            match m {
                // `from os import path` and the like; `from os.path import join`.
                "os" if dotted => (names.get(2) == Some(&"path")).then_some(()),
                "os" => what
                    .iter()
                    .all(|w| OS_READ.contains(w) && *w != "as")
                    .then_some(()),
                "sys" => what
                    .iter()
                    .all(|w| SYS_READ.contains(w) && *w != "as")
                    .then_some(()),
                _ => Some(()),
            }
        }
        _ => None,
    }
}

/// The string literals `v` is bound to, when every binding of it is `v = '<lit>'` as a whole
/// statement: any other binding (an augmented or tuple assignment, a `for`/`with`/`except`
/// target, a parameter, `global`) is `None`.
fn py_literal_binding(t: &[Py], v: &str) -> Option<Vec<String>> {
    let mut found = Vec::new();
    let is_v = |k: usize| matches!(t.get(k), Some(Py::Name(n)) if n == v);
    for k in 0..t.len() {
        if !is_v(k) || (k > 0 && t[k - 1] == Py::P('.')) {
            continue;
        }
        let prev = if k == 0 { None } else { Some(&t[k - 1]) };
        let next = t.get(k + 1);
        let stmt_start = prev.is_none_or(|x| *x == Py::End);
        // `v = '<lit>'` and nothing else on the line.
        if stmt_start && next == Some(&Py::P('=')) && t.get(k + 2) != Some(&Py::P('=')) {
            match (t.get(k + 2), t.get(k + 3)) {
                (Some(Py::Str(s)), Some(Py::End)) => {
                    found.push(py_path(s)?);
                    continue;
                }
                _ => return None,
            }
        }
        let binder = matches!(
            prev,
            Some(Py::Name(n)) if matches!(
                n.as_str(),
                "for" | "as" | "def" | "class" | "lambda" | "global" | "nonlocal" | "del" | "import"
            )
        );
        // `v += x`, `v := x`, `v, w = ...`, `w, v = ...`, `v: T = x`, `def f(v)`.
        let assigns = match next {
            Some(Py::P('=')) => t.get(k + 2) != Some(&Py::P('=')),
            Some(Py::P(':')) => true,
            Some(Py::P(op)) if "+-*/%|&^@<>".contains(*op) => {
                // Augmented (`+=`, `>>=`, `**=`) but not a comparison (`<=`, `>=`).
                let mut j = k + 1;
                while matches!(t.get(j), Some(Py::P(o)) if "+-*/%|&^@<>".contains(*o)) {
                    j += 1;
                }
                t.get(j) == Some(&Py::P('='))
                    && !(j == k + 2 && matches!(op, '<' | '>'))
                    && t.get(j + 1) != Some(&Py::P('='))
            }
            _ => false,
        };
        let listed = prev == Some(&Py::P(',')) || next == Some(&Py::P(','));
        if binder || assigns || listed && py_in_target(t, k) {
            return None;
        }
    }
    (!found.is_empty()).then_some(found)
}

/// Whether the name at `k`, next to a comma, may be in a binding list: in a `def` or
/// `lambda`, between `for` and `in`, after an `as (`, or before a top-level `=` of its
/// statement (`a, v = ...`).
fn py_in_target(t: &[Py], k: usize) -> bool {
    let start = t[..k]
        .iter()
        .rposition(|x| *x == Py::End)
        .map_or(0, |s| s + 1);
    let end = t[k..]
        .iter()
        .position(|x| *x == Py::End)
        .map_or(t.len(), |e| k + e);
    let word = |j: usize, w: &str| matches!(&t[j], Py::Name(n) if n == w);
    if (start..end).any(|j| word(j, "def") || word(j, "lambda")) {
        return true;
    }
    let mut in_for = false;
    for j in start..k {
        if word(j, "for") {
            in_for = true;
        } else if word(j, "in") {
            in_for = false;
        } else if word(j, "as") && matches!(t.get(j + 1), Some(Py::P('(' | '['))) {
            return true;
        }
    }
    if in_for {
        return true;
    }
    let mut depth = 0i32;
    for j in start..end {
        match &t[j] {
            Py::P('(' | '[' | '{') => depth += 1,
            Py::P(')' | ']' | '}') => depth -= 1,
            Py::P('=') if depth == 0 && j > k => {
                let prev = &t[j - 1];
                return t.get(j + 1) != Some(&Py::P('='))
                    && !matches!(prev, Py::P('=' | '!' | '<' | '>'));
            }
            _ => {}
        }
    }
    false
}

/// This binary and the running tasks the session holds.
pub struct Own<'a> {
    pub exe: &'a std::path::Path,
    pub tasks: &'a [&'a str],
}

/// Whether `words` call this very binary (the same file: a script a worker wrote and named
/// `thrust` is not) on the session's own task: `task done|show|join <id>`, `task note|block <id>
/// <text>`, `task scope-request <id>`, `task propose ...` (`--update` only its own id) or `task related ...`, with only the
/// flags each takes and no expansion or glob. They write only the board DB: the runner tells a
/// worker to run `task done`; the others read its task, record a note, block it, or propose
/// follow-up work. Also the board's read-only views (`board show`, `task proposals`, `gate
/// refusals`), `memory propose <own id>`, and usage (`help`, `--help`).
fn own_task_call(words: &[&Word], own: &Own<'_>) -> bool {
    if words.iter().any(|w| w.expands || w.glob) {
        return false;
    }
    let t: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
    board_call(&t, own, false)
}

/// [`own_task_call`] on plain words. `tiered`: also `task verify <id> [--timeout <ms>]` and
/// `task claim <id> [--agent <label>]`, and the program may be spelled as Git Bash spells it
/// (`/c/Users/...`).
fn board_call(t: &[&str], own: &Own<'_>, tiered: bool) -> bool {
    let Some((&prog, args)) = t.split_first() else {
        return false;
    };
    let same = |prog: &str| {
        same_file(prog, own.exe)
            || (tiered && git_bash_path(prog).is_some_and(|p| same_file(&p, own.exe)))
    };
    // Usage text is printed before anything runs, and a bare `thrust` on PATH is the installed
    // one: nothing a worker wrote.
    if help_only(args) && (prog == "thrust" || same(prog)) {
        return true;
    }
    let [group, sub, args @ ..] = args else {
        return false;
    };
    // Value flags besides `--session`; how many own task ids lead the operands; whether free
    // text follows them.
    let (flags, ids, text): (&[&str], usize, bool) = match (*group, *sub) {
        ("task", "done" | "show" | "join") => (&[], 1, false),
        ("task", "note") => (&[], 1, true),
        ("task", "block") => (&["until"], 1, true),
        ("task", "verify") if tiered => (&["timeout"], 1, false),
        ("task", "claim") if tiered => (&["agent"], 1, false),
        ("task", "propose") => (
            &["title", "acceptance", "scope", "after", "reason", "update"],
            0,
            false,
        ),
        ("task", "scope-request") => (&["path", "kind", "why"], 1, false),
        ("task", "related") => (&["text", "paths", "symbols"], 0, false),
        ("task", "proposals") => (&["status"], 0, false),
        ("board", "show") => (&[], 0, false),
        ("gate", "refusals") => (&["since"], 0, false),
        ("memory", "propose") => (&["kind", "title", "body", "paths"], 1, false),
        _ => return false,
    };
    let mut pos: Vec<&str> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.strip_prefix("--") {
            Some("json") => {}
            // The CLI takes the next word as the value, whatever it looks like.
            Some(f) if f == "session" || flags.contains(&f) => {
                let Some(v) = it.next() else {
                    return false;
                };
                // A proposal may change only the session's own task.
                if f == "update" && !own.tasks.contains(v) {
                    return false;
                }
            }
            Some(_) => return false,
            None => pos.push(a),
        }
    }
    let count_ok = if text {
        pos.len() > ids
    } else {
        pos.len() == ids
    };
    count_ok && pos[..ids].iter().all(|id| own.tasks.contains(id)) && same(prog)
}

/// A Git Bash path (`/c/Users/x`) as Windows spells it (`C:/Users/x`); `None` elsewhere.
fn git_bash_path(p: &str) -> Option<String> {
    if !cfg!(windows) {
        return None;
    }
    let b = p.as_bytes();
    (b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b'/')
        .then(|| format!("{}:{}", (b[1] as char).to_ascii_uppercase(), &p[2..]))
}

/// Usage only: `help [topic]`, or plain subcommand words with `--help` (or `-h` among the first
/// three words) that is not the value of `--session`. The CLI prints usage before it parses
/// anything else, so what else is on the line is never run.
fn help_only(args: &[&str]) -> bool {
    let is_word = |w: &str| {
        w.starts_with(|c: char| c.is_ascii_lowercase())
            && w.chars().all(|c| c.is_ascii_lowercase() || c == '-')
    };
    if args.first() == Some(&"help") {
        return args.len() <= 2 && args[1..].iter().all(|w| is_word(w));
    }
    let mut pos = 0;
    let mut help = false;
    let mut it = args.iter();
    while let Some(&a) = it.next() {
        match a {
            "--help" => help = true,
            "-h" if pos < 3 => help = true,
            "--json" => {}
            "--session" => {
                // Its value is a word, never a flag.
                if it.next().is_none_or(|v| v.starts_with('-')) {
                    return false;
                }
            }
            w if is_word(w) => pos += 1,
            _ => return false,
        }
    }
    help
}

fn same_file(prog: &str, exe: &std::path::Path) -> bool {
    matches!(
        (std::fs::canonicalize(prog), std::fs::canonicalize(exe)),
        (Ok(a), Ok(b)) if a == b
    )
}

/// Classifies `cmd`. See the module docs.
pub fn write_targets(cmd: &str, dialect: Dialect) -> ShellVerdict {
    write_targets_on(cmd, dialect, cfg!(windows), None)
}

/// [`write_targets`], where calls of this binary on the session's own tasks write nothing.
pub fn write_targets_own(cmd: &str, dialect: Dialect, own: &Own<'_>) -> ShellVerdict {
    write_targets_on(cmd, dialect, cfg!(windows), Some(own))
}

/// What the tiered gate may also resolve (T1): the declared argv and the task the call is bound
/// to.
pub struct Tier<'a> {
    pub declared: &'a [Vec<String>],
    /// The task the call works on: the only one `task verify|claim|note|...` may name.
    pub task: &'a str,
}

/// [`write_targets_own`] for the tiered gate: a command it would leave unknown is resolved
/// when it is a declared command with filter arguments, a runner profile whose writes go only
/// to scratch dirs, or a board command on the bound task (see [`tier_one`]). Such a command
/// must run inside the worktree: it yields [`Target::Within`] of its directory.
pub fn write_targets_tiered(
    cmd: &str,
    dialect: Dialect,
    own: Option<&Own<'_>>,
    tier: &Tier<'_>,
) -> ShellVerdict {
    classify(cmd, dialect, cfg!(windows), own, Some(tier))
}

/// The plain words of `s` as a POSIX shell splits them (a criterion's `test`); `None` when it
/// is more than one simple command or holds an expansion, a glob or a redirection.
pub fn argv(s: &str) -> Option<Vec<String>> {
    let toks = posix_tokens(s).ok()?;
    let mut out = Vec::new();
    for t in toks {
        match t {
            Tok::Word(w) if !w.expands && !w.glob => out.push(w.text),
            _ => return None,
        }
    }
    (!out.is_empty()).then_some(out)
}

/// One simple command as the contained tier (T2) reads it: its words after quote removal and
/// the files its output redirections name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Simple {
    pub words: Vec<String>,
    pub redirects: Vec<String>,
}

/// The simple commands of `cmd` for T2 ([`super::tiers::contained`]): `None` when the gate
/// cannot split it (substitutions, subshells, an unquoted heredoc), a word may expand
/// (variables, braces, `~`) or a command runs in the background (`&`).
pub fn simple_commands(cmd: &str, dialect: Dialect) -> Option<Vec<Simple>> {
    let toks = match dialect {
        Dialect::Bash => posix_tokens(cmd),
        Dialect::PowerShell => powershell_tokens(cmd),
    }
    .ok()?;
    if toks.iter().any(|t| matches!(t, Tok::Op(Join::Bg))) {
        return None;
    }
    let cmds = split(toks).ok()?;
    let mut out = Vec::new();
    for c in cmds {
        if c.words
            .iter()
            .any(|w| w.expands || w.text.contains(['$', '`']))
        {
            return None;
        }
        if c.redirects
            .iter()
            .any(|w| w.expands || (w.text.contains('$') && !is_sink(&w.text, dialect)))
        {
            return None;
        }
        out.push(Simple {
            words: c.words.into_iter().map(|w| w.text).collect(),
            redirects: c
                .redirects
                .into_iter()
                .map(|w| w.text)
                .filter(|t| !is_sink(t, dialect))
                .collect(),
        });
    }
    Some(out)
}

/// The program word of each simple command in `cmd`, as far as the gate can split it.
pub fn programs(cmd: &str, dialect: Dialect) -> Vec<String> {
    let toks = match dialect {
        Dialect::Bash => posix_tokens(cmd),
        Dialect::PowerShell => powershell_tokens(cmd),
    };
    let Ok(cmds) = toks.and_then(split) else {
        return Vec::new();
    };
    cmds.iter()
        .filter_map(|c| {
            c.words
                .iter()
                .find(|w| dialect == Dialect::PowerShell || assign_key(&w.text).is_none())
                .map(|w| w.text.clone())
        })
        .collect()
}

/// Flags a declared command may take besides its declared argv: they only filter, repeat or
/// quiet what it runs. None names a file, a directory, a config or another project.
const FILTER_FLAGS: &[&str] = &[
    "-q",
    "-v",
    "-vv",
    "-x",
    "-s",
    "--quiet",
    "--verbose",
    "--nocapture",
    "--no-capture",
    "--no-fail-fast",
    "--exact",
    "--ignored",
    "--include-ignored",
    "--show-output",
    "--lib",
    "--bins",
    "--tests",
    "--all-targets",
    "--workspace",
    "--release",
    "--locked",
    "--frozen",
    "--offline",
    "-failfast",
    "-short",
    "-race",
    "--lf",
    "--ff",
    "--last-failed",
    "--failed-first",
    "--exitfirst",
    "--no-header",
    "--bail",
    "--passWithNoTests",
    "--silent",
    "--ci",
    "--runInBand",
    "--test-only",
];

/// Filter flags that take a value (`--test gate`, `-k "not slow"`, `--skip=x`): a test, package
/// or feature name, a pattern or a number.
const FILTER_VALUE_FLAGS: &[&str] = &[
    "--test",
    "--bin",
    "--example",
    "--bench",
    "-p",
    "--package",
    "--features",
    "-F",
    "-k",
    "-m",
    "-t",
    "--skip",
    "--test-threads",
    "-run",
    "--run",
    "-count",
    "--count",
    "--grep",
    "--testNamePattern",
    "--test-name-pattern",
    "--test-skip-pattern",
    "--tb",
    "--maxfail",
    "--timeout",
    "-timeout",
    "-j",
    "--jobs",
];

/// A positional filter: a test name, a module path or a file. Not an option, not `K=v` (make
/// and dotnet read those as settings).
fn filter_word(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && s.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '.' | '-' | '/' | '\\' | ',' | '+')
        })
}

/// The extra arguments after a declared argv, when each only filters what it runs: the paths
/// among them, which must stay inside the worktree. `None` when one is anything else.
fn filter_args(extra: &[&str]) -> Option<Vec<String>> {
    let mut paths = Vec::new();
    let mut it = extra.iter();
    while let Some(&a) = it.next() {
        if a == "--" || FILTER_FLAGS.contains(&a) {
            continue;
        }
        if FILTER_VALUE_FLAGS.contains(&a) {
            it.next()?;
            continue;
        }
        if let Some((flag, _)) = a.split_once('=')
            && flag.starts_with('-')
        {
            if !FILTER_VALUE_FLAGS.contains(&flag) {
                return None;
            }
            continue;
        }
        if !filter_word(a) {
            return None;
        }
        // A file or directory (`tests/test_x.py::test_y`, `./pkg/...`): kept inside.
        let path = a.split("::").next().unwrap_or(a);
        if path.contains(['/', '\\']) || path.starts_with('.') {
            paths.push(path.trim_end_matches("...").to_owned());
        }
    }
    Some(paths)
}

/// The words after `declared` when `t` starts with it. A declared `{name}` word (commands.json's
/// `testRelated`) stands for one filter word.
fn after_declared<'a, 'b>(t: &'b [&'a str], declared: &[String]) -> Option<&'b [&'a str]> {
    if declared.is_empty() || t.len() < declared.len() {
        return None;
    }
    let ok = declared.iter().zip(t).all(|(d, w)| {
        let hole = d.len() > 2 && d.starts_with('{') && d.ends_with('}');
        if hole { filter_word(w) } else { d == w }
    });
    ok.then(|| &t[declared.len()..])
}

/// Runner profiles the tiered gate adds to [`runner`]: `node --test` and `npm|pnpm|yarn test`
/// with filter arguments. Their writes go only to scratch dirs. The paths they must keep
/// inside the worktree.
fn tier_profile(t: &[&str]) -> Option<Vec<String>> {
    match t {
        ["node", "--test", rest @ ..] => {
            let mut paths = Vec::new();
            let mut it = rest.iter();
            while let Some(&a) = it.next() {
                match a {
                    "--test-only" | "--no-warnings" => {}
                    "--test-name-pattern"
                    | "--test-skip-pattern"
                    | "--test-concurrency"
                    | "--test-timeout" => {
                        it.next()?;
                    }
                    _ if a.starts_with("--test-reporter=") => {
                        let v = &a["--test-reporter=".len()..];
                        if !matches!(v, "spec" | "tap" | "dot") {
                            return None;
                        }
                    }
                    _ if [
                        "--test-name-pattern=",
                        "--test-skip-pattern=",
                        "--test-concurrency=",
                        "--test-timeout=",
                    ]
                    .iter()
                    .any(|p| a.starts_with(p)) => {}
                    _ if filter_word(a) => paths.push(a.to_owned()),
                    _ => return None,
                }
            }
            Some(paths)
        }
        ["npm" | "pnpm" | "yarn", "test" | "t", rest @ ..]
        | ["npm" | "pnpm" | "yarn", "run", "test", rest @ ..] => filter_args(rest),
        _ => None,
    }
}

/// T1, for a command the classifier leaves unknown: `Some(paths)` when the tiered gate resolves
/// it, with the paths that must stay inside the worktree (its own directory, `.`, first). A
/// board command on the bound task needs none.
fn tier_one(
    words: &[&Word],
    c: &Cmd,
    dialect: Dialect,
    tier: &Tier<'_>,
    own: Option<&Own<'_>>,
) -> Option<Vec<String>> {
    if words.iter().any(|w| w.expands || w.glob) {
        return None;
    }
    // No redirections: a declared command's output is read through a pipe, not kept in a file.
    if c.redirects.iter().any(|r| !is_sink(&r.text, dialect)) {
        return None;
    }
    // In PowerShell a quoted first word is a string unless `&` calls it.
    if dialect == Dialect::PowerShell && words[0].quoted && !c.call {
        return None;
    }
    let t: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
    if let Some(o) = own {
        let bound = [tier.task];
        let o = Own {
            exe: o.exe,
            tasks: &bound,
        };
        if board_call(&t, &o, true) {
            return Some(Vec::new());
        }
    }
    let extra = tier
        .declared
        .iter()
        .filter_map(|d| after_declared(&t, d))
        .find_map(filter_args);
    let paths = extra.or_else(|| tier_profile(&t))?;
    Some(std::iter::once(".".to_owned()).chain(paths).collect())
}

/// [`write_targets`] as PowerShell on Windows (`windows`) or elsewhere would run it.
fn write_targets_on(
    cmd: &str,
    dialect: Dialect,
    windows: bool,
    own: Option<&Own<'_>>,
) -> ShellVerdict {
    classify(cmd, dialect, windows, own, None)
}

/// Commands that cannot assign a shell variable: a temp-folder variable outlives only these.
const KEEPS_VARS: &[&str] = &[
    "cat", "cargo", "cd", "cp", "echo", "export", "git", "grep", "head", "ls", "mkdir", "rustfmt",
    "tail", "true", "wc",
];

/// Variables holding a fresh `mktemp` path, each with whether a tree was copied into it.
type Temps = std::collections::HashMap<String, bool>;

/// `name` of a lone `name=$(mktemp [-d])`. A lowercase name, so it is no variable a program
/// reads; not `export name=...`, which succeeds when `mktemp` fails and leaves `name` empty.
fn temp_assignment(c: &Cmd) -> Option<&str> {
    let [w] = c.words.as_slice() else {
        return None;
    };
    let (name, value) = w.text.split_once('=')?;
    let plain = name.starts_with(|ch: char| ch.is_ascii_lowercase())
        && name
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit());
    (w.expands
        && plain
        && c.redirects.is_empty()
        && matches!(c.joined, Join::Start | Join::Seq | Join::And)
        && matches!(value, "$(mktemp)" | "$(mktemp -d)"))
    .then_some(name)
}

/// The temp variable `w` is a path under (`$d`, `${d}/x`), and what follows it.
fn temp_path<'a>(w: &'a Word, temps: &Temps) -> Option<(&'a str, &'a str)> {
    if !w.expands || w.glob {
        return None;
    }
    let t = w.text.strip_prefix('$')?;
    let (name, rest) = match t.strip_prefix('{') {
        Some(t) => t.split_once('}')?,
        None => t.split_at(t.find('/').unwrap_or(t.len())),
    };
    let under = rest.is_empty()
        || rest.starts_with('/')
            && rest.split('/').all(|s| s != "..")
            && rest
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || "._-/".contains(ch));
    (temps.contains_key(name) && under).then_some((name, rest))
}

/// A `cp` into or out of a temp folder; `None` when it is neither (it is judged as usual).
fn temp_copy(words: &[&Word], temps: &mut Temps) -> Option<One> {
    let args: Vec<&str> = words[1..].iter().map(|w| w.text.as_str()).collect();
    let ops = parse_opts(
        &args,
        &Opts {
            short: "pfivnrR",
            long: &["force", "interactive", "verbose", "no-clobber", "recursive"],
            ..Opts::default()
        },
    )?;
    let (dest, sources) = ops.split_last()?;
    let recursive = args.iter().any(|a| {
        *a == "--recursive" || a.starts_with('-') && !a.starts_with("--") && a.contains(['r', 'R'])
    });
    let word = |t: &str| {
        words[1..]
            .iter()
            .find(|w| std::ptr::eq(w.text.as_str(), t))
            .copied()
    };
    let under = |t: &str| word(t).and_then(|w| temp_path(w, temps));
    let plain = |t: &str| word(t).is_some_and(|w| !w.expands && !w.glob);
    if sources.is_empty() {
        return None;
    }
    if let Some((name, _)) = under(dest) {
        let name = name.to_owned();
        // A copied tree keeps its links, and a later copy into it would write through them.
        if temps[&name] || !sources.iter().all(|s| plain(s) || under(s).is_some()) {
            return Some(One::Unknown);
        }
        temps.insert(name, recursive);
        return Some(One::ReadOnly);
    }
    // Out of the folder: files by name only, so the name written is the one judged.
    let named = |s: &str| plain(s) || under(s).is_some_and(|(_, rest)| rest.len() > 1);
    (!recursive
        && plain(dest)
        && sources.iter().any(|s| under(s).is_some())
        && sources.iter().all(|s| named(s)))
    .then(|| copy_to(sources, dest, false))
}

/// [`write_targets_on`], with the tiers when `tier` is set.
fn classify(
    cmd: &str,
    dialect: Dialect,
    windows: bool,
    own: Option<&Own<'_>>,
    tier: Option<&Tier<'_>>,
) -> ShellVerdict {
    let toks = match dialect {
        Dialect::Bash => posix_tokens(cmd),
        Dialect::PowerShell => powershell_tokens(cmd),
    };
    let Ok(cmds) = toks.and_then(split) else {
        return ShellVerdict::Unknown;
    };
    let mut writes: Vec<Target> = Vec::new();
    // Where a command may run, relative to the session's cwd (`None`: the cwd itself). A `cd`
    // adds or replaces entries; every relative target is judged from each.
    let mut dirs: Vec<Option<String>> = vec![None];
    // Open `for`/`while`/`until` loops (bash): a body repeats, so it may not `cd`.
    let mut loops = 0usize;
    let mut temps = Temps::new();
    for (n, c) in cmds.iter().enumerate() {
        for r in &c.redirects {
            if r.expands || r.glob {
                return ShellVerdict::Unknown;
            }
            if !is_sink(&r.text, dialect) {
                writes.extend(
                    dirs.iter()
                        .map(|d| Target::Path(rebase(d.as_deref(), &r.text))),
                );
            }
        }
        if dialect == Dialect::Bash {
            // After `;`, `||`, `|` or `&`, a `mktemp` may not have run, or not in this shell.
            if c.joined != Join::And {
                temps.clear();
            }
            if let Some(name) = temp_assignment(c) {
                temps.insert(name.to_owned(), false);
                continue;
            }
            if !c
                .words
                .first()
                .is_some_and(|w| KEEPS_VARS.contains(&w.text.as_str()))
            {
                temps.clear();
            }
        }
        // `VAR=value cmd`: only variables that cannot redirect a program (`GIT_DIR`,
        // `LD_PRELOAD`, `PATH`, `GIT_CONFIG_*` all can) are skipped.
        let mut words: Vec<&Word> = Vec::new();
        for w in &c.words {
            let key = if dialect == Dialect::Bash && words.is_empty() {
                assign_key(&w.text)
            } else {
                None
            };
            match key {
                None => words.push(w),
                Some(k) if safe_env(k, false) => {}
                Some(_) => return ShellVerdict::Unknown,
            }
        }
        if words.is_empty() {
            continue;
        }
        if dialect == Dialect::Bash && !words[0].quoted && !words[0].expands {
            // Shell keywords: a loop or `if` only runs the commands inside it (judged one by
            // one), over words that are data.
            match words[0].text.as_str() {
                "for" => {
                    let ok = words.len() >= 3
                        && words[2].text == "in"
                        && !words[1].text.is_empty()
                        && words[1]
                            .text
                            .chars()
                            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
                        && !words[1].text.starts_with(|ch: char| ch.is_ascii_digit());
                    if !ok {
                        return ShellVerdict::Unknown;
                    }
                    loops += 1;
                    continue;
                }
                "done" => {
                    if words.len() != 1 || loops == 0 {
                        return ShellVerdict::Unknown;
                    }
                    loops -= 1;
                    continue;
                }
                "fi" => {
                    if words.len() != 1 {
                        return ShellVerdict::Unknown;
                    }
                    continue;
                }
                kw @ ("while" | "until" | "do" | "then" | "elif" | "else" | "if") => {
                    if matches!(kw, "while" | "until") {
                        loops += 1;
                    }
                    words.remove(0);
                    if words.is_empty() {
                        continue;
                    }
                }
                // `env K=v cmd`: the same safe assignments as a prefix; bare `env` prints.
                "env" => {
                    let n = words[1..]
                        .iter()
                        .take_while(|w| assign_key(&w.text).is_some_and(|k| safe_env(k, false)))
                        .count();
                    if words.get(n + 1).is_some_and(|w| w.text.starts_with('-')) {
                        return ShellVerdict::Unknown;
                    }
                    words.drain(..=n);
                    if words.is_empty() {
                        continue;
                    }
                }
                _ => {}
            }
        }
        let texts: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
        // PowerShell's `& <program>`: only this binary, on the session's own task.
        // T1: where the classifier would give up, the tiers may resolve the command; it must
        // then run inside the worktree, from wherever it runs.
        let tiered = |writes: &mut Vec<Target>| {
            let paths = tier.and_then(|t| tier_one(&words, c, dialect, t, own))?;
            for d in &dirs {
                writes.extend(
                    paths
                        .iter()
                        .map(|p| Target::Within(rebase(d.as_deref(), p))),
                );
            }
            Some(())
        };
        if c.call {
            if own.is_some_and(|o| own_task_call(&words, o)) || tiered(&mut writes).is_some() {
                continue;
            }
            return ShellVerdict::Unknown;
        }
        match env_assignment(&words, dialect) {
            Some(true) => continue,
            Some(false) => return ShellVerdict::Unknown,
            None => {}
        }
        // A lone value (`'text' | Out-File f`, `"exit: $LASTEXITCODE"`, `$env:X`) is printed or
        // piped, not run.
        if dialect == Dialect::PowerShell
            && words.len() == 1
            && (words[0].quoted || words[0].text.starts_with('$'))
        {
            continue;
        }
        // `@file`: a response file of more arguments, out of reach.
        if words.iter().any(|w| w.text.starts_with('@')) {
            return ShellVerdict::Unknown;
        }
        // A variable may hold an option or a path the gate cannot see: only commands that
        // print or read whatever their arguments may take one.
        let prints_only = !words[0].expands
            && !words[0].quoted
            && match dialect {
                Dialect::Bash => HARMLESS.contains(&texts[0]) || NO_WRITE_OPTS.contains(&texts[0]),
                Dialect::PowerShell => ps_prints_only(texts[0], windows),
            };
        let temp = (dialect == Dialect::Bash && words[0].text == "cp" && !temps.is_empty())
            .then(|| temp_copy(&words, &mut temps))
            .flatten();
        if temp.is_none() && !prints_only && words.iter().any(|w| w.expands) {
            return ShellVerdict::Unknown;
        }
        if (dialect == Dialect::Bash || !words[0].quoted)
            && own.is_some_and(|o| own_task_call(&words, o))
        {
            continue;
        }
        if is_cd(texts[0], dialect) {
            let Some(dir) = cd_dir(&texts, dialect) else {
                return ShellVerdict::Unknown;
            };
            if loops > 0 {
                return ShellVerdict::Unknown;
            }
            // In a pipeline or in the background, `cd` runs in a subshell and moves nothing.
            let next = cmds.get(n + 1).map(|c| c.joined);
            if words.iter().any(|w| w.glob)
                || c.joined == Join::Pipe
                || matches!(next, Some(Join::Pipe | Join::Bg))
            {
                return ShellVerdict::Unknown;
            }
            let moved: Vec<Option<String>> = dirs
                .iter()
                .map(|d| Some(rebase(d.as_deref(), dir)))
                .collect();
            // The directory must be inside the worktree, from wherever the `cd` runs: so are
            // the project a runner builds there and the files a formatter rewrites.
            writes.extend(moved.iter().flatten().map(|d| Target::Within(d.clone())));
            // Later commands run in `dir` for certain when the `cd` runs whenever the commands
            // before it do (it comes first, or after `;` or `&&`) and each later one runs only
            // after the one before it succeeded (`&&`, `|`). Otherwise one may run where the
            // shell was, or where a failed `cd` left it (PowerShell goes on after a failed
            // `Set-Location; ...`): it is judged from both.
            let certain = matches!(c.joined, Join::Start | Join::Seq | Join::And)
                && cmds[n + 1..]
                    .iter()
                    .all(|c| matches!(c.joined, Join::And | Join::Pipe));
            if certain {
                dirs = moved;
            } else {
                for m in moved {
                    if !dirs.contains(&m) {
                        dirs.push(m);
                    }
                }
            }
            continue;
        }
        // `python - <<'EOF'` / `bash <<'EOF'`: the heredoc is the program. A shell script is
        // read like any command; a Python one only when every file it writes is a literal.
        if let Some(body) = c.here.as_deref()
            && let Some(found) = heredoc_script(&texts, body, windows, own, tier)
        {
            match found {
                ShellVerdict::ReadOnly => continue,
                ShellVerdict::Unknown => return ShellVerdict::Unknown,
                ShellVerdict::Writes(w) => {
                    for t in w {
                        for d in dirs.iter().map(Option::as_deref) {
                            writes.push(rebased(&t, d));
                        }
                    }
                    continue;
                }
            }
        }
        let one = temp.unwrap_or_else(|| match dialect {
            Dialect::Bash => posix_one(&texts),
            Dialect::PowerShell => ps_one(&texts, c.joined == Join::Pipe, windows),
        });
        match one {
            One::ReadOnly => {}
            // A glob names files the gate cannot list.
            One::Writes(_) if words.iter().any(|w| w.glob) => return ShellVerdict::Unknown,
            One::Writes(w) => {
                for t in w {
                    for d in dirs.iter().map(Option::as_deref) {
                        writes.push(match &t {
                            Target::Path(p) if is_sink(p, dialect) => continue,
                            Target::Path(p) => Target::Path(rebase(d, p)),
                            Target::Within(p) => Target::Within(rebase(d, p)),
                            Target::MkDir(p) => Target::MkDir(rebase(d, p)),
                            Target::Staged(p) => Target::Staged(rebase(d, p)),
                            Target::Into { dest, names } => Target::Into {
                                dest: rebase(d, dest),
                                names: names.clone(),
                            },
                        });
                    }
                }
            }
            One::Unknown => {
                if tiered(&mut writes).is_none() {
                    return ShellVerdict::Unknown;
                }
            }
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
        let off = |c: &str| write_targets_on(c, P, false, None);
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
        assert_eq!(write_targets_on("sort a", P, true, None), ReadOnly);
    }

    /// T1: declared commands with filter arguments, runner profiles and board commands on the
    /// bound task resolve only with the tiers, each run from where it stands (`.` kept inside).
    #[test]
    fn tiers_resolve_declared_commands_profiles_and_board_calls() {
        use Dialect::{Bash as B, PowerShell as P};
        let exe = std::env::current_exe().unwrap();
        let p = exe.to_string_lossy().replace('\\', "/");
        let own = Own {
            exe: &exe,
            tasks: &["t_1", "t_2"],
        };
        let declared = vec![
            vec!["cargo".to_owned(), "xtask".into(), "verify".into()],
            vec!["make".to_owned(), "test-gate".into()],
            "python -m unittest discover -s tools/rl -p test_freeze.py"
                .split(' ')
                .map(str::to_owned)
                .collect(),
            vec![
                "cargo".to_owned(),
                "test".into(),
                "-p".into(),
                "{crate}".into(),
            ],
        ];
        let tier = Tier {
            declared: &declared,
            task: "t_1",
        };
        let t = |c: &str, d| classify(c, d, cfg!(windows), Some(&own), Some(&tier));
        let plain = |c: &str, d| classify(c, d, cfg!(windows), Some(&own), None);
        for (c, d, want) in [
            ("cargo xtask verify", B, inside(&["."])),
            (
                "cargo xtask verify gate::tiers --nocapture 2>&1 | tail -40",
                B,
                inside(&["."]),
            ),
            ("cargo xtask verify -- --test-threads=1", B, inside(&["."])),
            (
                "make test-gate tests/a_test.py::test_x",
                B,
                inside(&[".", "tests/a_test.py"]),
            ),
            ("cd src && make test-gate", B, inside(&["src", "src/."])),
            (
                "cargo test -p thrust-board --lib service::activity service::outcome 2>&1 | tail",
                B,
                inside(&["."]),
            ),
            (
                "cargo xtask verify 2>&1 | Select-Object -First 40",
                P,
                inside(&["."]),
            ),
            ("& cargo xtask verify", P, inside(&["."])),
            (
                "python -m unittest discover -s tools/rl -p test_freeze.py",
                B,
                inside(&["."]),
            ),
            (
                "cd src && python -m unittest discover -s tools/rl -p test_freeze.py",
                B,
                inside(&["src", "src/."]),
            ),
            ("node --test tests/", B, inside(&[".", "tests/"])),
            (
                "node --test --test-reporter=dot --test-name-pattern=gate",
                B,
                inside(&["."]),
            ),
            (
                "pnpm test -- tests/a.test.ts",
                B,
                inside(&[".", "tests/a.test.ts"]),
            ),
            ("npm run test -- -t gate", B, inside(&["."])),
        ] {
            assert_eq!(t(c, d), want, "{c}");
            assert_eq!(plain(c, d), Unknown, "{c}: only tiered");
        }
        for c in [
            format!("\"{p}\" task verify t_1 --session s"),
            format!("\"{p}\" task claim t_1 --session s"),
            format!("\"{p}\" task note t_1 hi --session s"),
        ] {
            assert_eq!(t(&c, B), ReadOnly, "{c}");
        }
        assert_eq!(t(&format!("& \"{p}\" task verify t_1"), P), ReadOnly);
        if cfg!(windows) {
            let gb = format!("/{}{}", p[..1].to_ascii_lowercase(), &p[2..]);
            let c = format!("\"{gb}\" task claim t_1");
            assert_eq!(t(&c, B), ReadOnly, "{c}");
            assert_eq!(plain(&c, B), Unknown, "{c}");
        }
        for c in [
            // Redirections, options that write or switch project, settings, expansions.
            "cargo xtask verify > out.log",
            "cargo xtask verify --target-dir ../t",
            "cargo xtask verify --manifest-path ../x/Cargo.toml",
            "cargo xtask verify -- --logfile out.txt",
            "make test-gate CC=evil",
            "make test-gate $HOME",
            "make test-gate src/*",
            "make test-gat",
            "make",
            "cargo test -p thrust-board --lib extra=1",
            "node --test --test-reporter-destination=out.txt",
            "node --test --test-reporter=./r.js",
            "node --test --require ./x.js",
            "npm run build -- x",
            "pnpm test -- tests/a.test.ts > out.log",
            "\"cargo\" xtask verify",
            &format!("\"{p}\" task verify t_2"),
            &format!("\"{p}\" task claim t_2"),
            &format!("\"{p}\" task verify t_1 --cwd ../x"),
            &format!("\"{p}\" task cancel t_1"),
            "thrust task claim t_1",
        ] {
            let d = if c.starts_with("\"cargo\"") { P } else { B };
            assert_eq!(t(c, d), Unknown, "{c}");
        }
        // Path filters and `cd` are kept inside by the gate, not here.
        assert_eq!(t("make test-gate ../other", B), inside(&[".", "../other"]));
        assert_eq!(
            t("cd ../other && make test-gate", B),
            inside(&["../other", "../other/."])
        );
    }

    #[test]
    fn criterion_argv_and_programs() {
        assert_eq!(
            argv("cargo test -p x --test 'a b'"),
            Some(vec![
                "cargo".into(),
                "test".into(),
                "-p".into(),
                "x".into(),
                "--test".into(),
                "a b".into()
            ])
        );
        assert_eq!(argv("cargo test | tail"), None);
        assert_eq!(argv(""), None);
        assert_eq!(
            programs(
                "RUST_LOG=x cargo test 2>&1 | tail -3; make lint",
                Dialect::Bash
            ),
            vec!["cargo".to_owned(), "tail".into(), "make".into()]
        );
    }

    /// The session's own board commands, through this very binary, write nothing; they compose
    /// like any read-only command, and anything riding on them is judged on its own.
    #[test]
    fn own_task_commands_are_recognized_and_nothing_else() {
        let exe = std::env::current_exe().unwrap();
        let p = exe.to_string_lossy().replace('\\', "/");
        let own = Own {
            exe: &exe,
            tasks: &["t_1"],
        };
        let v = |c: &str, d| write_targets_on(c, d, cfg!(windows), Some(&own));
        use Dialect::{Bash as B, PowerShell as P};
        for ok in [
            format!("\"{p}\" task done t_1 --session s-1"),
            format!("\"{p}\" task done t_1"),
            format!("\"{p}\" task join t_1 --session s-1"),
            format!("\"{p}\" task show t_1 --session s-1 --json"),
            format!("\"{p}\" task show t_1 --session s-1 2>&1 | head -80"),
            format!("\"{p}\" task note t_1 \"red: 3 asserts > scope\" --session s"),
            format!(
                "\"{p}\" task block t_1 \"needs out-of-scope edits\" --until after:30m --session s"
            ),
            format!(
                "\"{p}\" task propose --title \"Gate: x\" --acceptance \"a; b\" --scope a.rs,b.rs --reason \"why\" --session s"
            ),
            format!(
                "\"{p}\" task scope-request t_1 --path src/a_test.go --kind modifying --why \"old test\" --session s"
            ),
            format!("\"{p}\" task related --text \"cargo fmt\" --paths src/a.rs --session s"),
            format!("cargo test && \"{p}\" task done t_1 --session s"),
        ] {
            assert_eq!(v(&ok, B), ReadOnly, "{ok}");
        }
        for ok in [
            format!("& \"{p}\" task done t_1 --session s-1"),
            format!("& \"{p}\" task show t_1 --session s 2>&1 | Select-Object -First 40"),
            format!("git status; & \"{p}\" task note t_1 'done: all green' --session s"),
        ] {
            assert_eq!(v(&ok, P), ReadOnly, "{ok}");
        }
        // What rides along is judged on its own.
        assert_eq!(
            v(&format!("\"{p}\" task done t_1 > out.txt"), B),
            w(&["out.txt"])
        );
        assert_eq!(
            v(&format!("\"{p}\" task done t_1; rm -rf src"), B),
            w(&["src"])
        );
        assert_eq!(v(&format!("\"{p}\" task done t_1 | tee x"), B), w(&["x"]));
        for bad in [
            // Another task, a substituted or globbed id, unknown flags or subcommands.
            format!("\"{p}\" task done t_2"),
            format!("\"{p}\" task join t_2"),
            format!("\"{p}\" task note t_2 hi"),
            format!("\"{p}\" task show t_1 t_2"),
            format!("\"{p}\" task done $(id)"),
            format!("\"{p}\" task done $ID"),
            format!("\"{p}\" task done t_*"),
            format!("\"{p}\" task done t_1 --session s --board b"),
            format!("\"{p}\" task note t_1"),
            format!("\"{p}\" task note t_1 --cwd ../x"),
            format!("\"{p}\" task propose t_1 --title x"),
            format!("\"{p}\" task scope-request t_2 --path a.rs --kind additive --why x"),
            format!("\"{p}\" task scope-request t_1 --path $F --kind additive --why x"),
            format!("\"{p}\" task claim t_1"),
            format!("\"{p}\" task cancel t_1"),
            format!("\"{p}\" board cancel"),
            // Another program.
            "thrust task done t_1 --session s".to_owned(),
            "./thrust task done t_1 --session s".to_owned(),
            "\"C:/nowhere/thrust.exe\" task done t_1".to_owned(),
        ] {
            assert_eq!(v(&bad, B), Unknown, "{bad}");
        }
        for bad in [
            format!("& \"{p}\" task done t_1; Remove-Item x"),
            format!("& \"{p}\" task claim t_1"),
            "& ./build.ps1".to_owned(),
            format!("\"{p}\" task done t_1"),
            format!("git status & \"{p}\" task done t_1"),
            "&".to_owned(),
        ] {
            assert_ne!(v(&bad, P), ReadOnly, "{bad}");
        }
        // Without the session's tasks, none of it passes.
        assert_eq!(write_targets(&format!("\"{p}\" task done t_1"), B), Unknown);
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

    fn mixed(t: &[Target]) -> ShellVerdict {
        ShellVerdict::Writes(t.to_vec())
    }

    fn within_t(p: &str) -> Target {
        Target::Within(p.to_owned())
    }

    fn path_t(p: &str) -> Target {
        Target::Path(p.to_owned())
    }

    /// The read-only groups of `thrust gate refusals` (headless workers, Dec 2026), as workers
    /// wrote them, and the bypasses each new form must still refuse.
    #[test]
    fn headless_refusal_groups() {
        use Dialect::{Bash as B, PowerShell as P};
        let wt = "C:/Users/x/Local Development/thrust/.thrust/worktrees/contracts";
        let cd_wt = format!(
            "cd \"{wt}\" && git show --stat HEAD | head -60 && echo \"TARGET=$CARGO_TARGET_DIR\" && git log --oneline -3"
        );
        let cd_wt_seq = format!("cd \"{wt}\"; ls docs crates/thrust-core/src; wc -l crates/a.rs");
        let rows: Vec<(&str, Dialect, ShellVerdict)> = vec![
            // Formatting: checks read, formatting writes inside the worktree.
            ("cargo fmt --check", B, ReadOnly),
            ("cargo fmt --all --check", B, ReadOnly),
            ("cargo fmt --all -- --check", B, ReadOnly),
            ("cargo fmt --check -p thrust-core", P, ReadOnly),
            (
                "cargo fmt -p thrust-core -- --check --edition 2024",
                B,
                ReadOnly,
            ),
            (
                "cargo fmt --all --check 2>&1 | Select-Object -First 40",
                P,
                ReadOnly,
            ),
            ("cargo fmt --check 2>&1 | head -30", B, ReadOnly),
            ("cargo fmt --all", P, inside(&["."])),
            ("cargo fmt -p thrust-core", P, inside(&["."])),
            (
                "cargo fmt; cargo test -p thrust-board --lib runner::admit 2>&1 | Select-Object -Last 25",
                P,
                inside(&["."]),
            ),
            ("cargo fmt --manifest-path ../x/Cargo.toml", B, Unknown),
            ("cargo fmt -- --config-path ../x", B, Unknown),
            ("cargo fmt -- --emit files", B, Unknown),
            ("cargo fmt -- src/a.rs", B, Unknown),
            ("cargo fmt x", B, Unknown),
            (
                "rustfmt --check --edition 2024 crates/thrust/src/cli/mod.rs",
                B,
                ReadOnly,
            ),
            (
                "rustfmt --edition 2024 --check crates/a.rs crates/b.rs 2>&1 | head -60",
                B,
                ReadOnly,
            ),
            (
                "rustfmt --edition 2024 --emit stdout crates/a.rs | diff crates/a.rs - | head -50",
                B,
                ReadOnly,
            ),
            (
                "rustfmt --edition 2024 --emit stdout < crates/a.rs",
                B,
                ReadOnly,
            ),
            (
                "rustfmt --edition 2024 crates/a.rs crates/b.rs",
                P,
                inside(&["crates/a.rs", "crates/b.rs"]),
            ),
            ("rustfmt --emit files a.rs", B, Unknown),
            ("rustfmt --config-path ../x a.rs", B, Unknown),
            ("rustfmt --config max_width=1 a.rs", B, Unknown),
            (
                "rustfmt --edition 2024 --emit stdout a.rs > ../x.rs",
                B,
                w(&["../x.rs"]),
            ),
            // Printing variables.
            ("echo \"$CARGO_TARGET_DIR\"", B, ReadOnly),
            ("echo \"TD=$CARGO_TARGET_DIR\" ${HOME} $?", B, ReadOnly),
            (
                "git status --short; echo \"TARGET=$CARGO_TARGET_DIR\"",
                B,
                ReadOnly,
            ),
            ("echo \"exit ${PIPESTATUS[0]}\"", B, ReadOnly),
            ("printenv CARGO_TARGET_DIR", B, ReadOnly),
            ("Write-Output $env:CARGO_TARGET_DIR", P, ReadOnly),
            (
                "$env:CARGO_TARGET_DIR; cargo fmt --check 2>&1 | Select-Object -First 30",
                P,
                ReadOnly,
            ),
            ("git show --stat HEAD; $env:CARGO_TARGET_DIR", P, ReadOnly),
            (
                "cargo fmt --check 2>&1 | Select-Object -First 40; \"FMT EXIT $LASTEXITCODE\"",
                P,
                ReadOnly,
            ),
            ("Write-Output \"exit: $LASTEXITCODE $?\"", P, ReadOnly),
            ("Get-Content $env:FILE", P, ReadOnly),
            // ... but never anything that runs code, evaluates arithmetic or hides an option.
            ("echo \"$(rm x)\"", B, Unknown),
            ("echo \"${x:-$(rm x)}\"", B, Unknown),
            ("echo $[RUST_LOG]", B, Unknown),
            ("echo $((RUST_LOG))", B, Unknown),
            ("echo \"${PIPESTATUS[RUST_LOG]}\"", B, Unknown),
            ("echo ${PATH:RUST_LOG}", B, Unknown),
            ("echo ${!x}", B, Unknown),
            ("echo \"${x@P}\"", B, Unknown),
            ("echo ${x:-`rm y`}", B, Unknown),
            ("sort $OPT a", B, Unknown),
            // A reader with no writing option takes variables and `~`: they only name what it reads.
            ("cat \"$F\"", B, ReadOnly),
            ("ls ~/.thrust/", B, ReadOnly),
            ("sort -o \"$F\" a", B, Unknown),
            ("cargo test $ARGS", B, Unknown),
            ("$CMD x", B, Unknown),
            ("echo x > \"$OUT\"", B, Unknown),
            ("Write-Output \"$(Remove-Item x)\"", P, Unknown),
            ("Write-Output \"${x}\"", P, Unknown),
            ("Write-Output $x.Delete()", P, Unknown),
            ("Write-Output $x[0]", P, Unknown),
            ("Write-Output \"$function:x\"", P, Unknown),
            ("Remove-Item $env:TEMP", P, Unknown),
            ("cargo test $env:ARGS", P, Unknown),
            ("$x = 1", P, Unknown),
            ("$cmd x", P, Unknown),
            // Environment prefixes, in each form, only for keys that cannot redirect a program.
            ("export RUST_BACKTRACE=1 && cargo test", B, ReadOnly),
            ("set -o pipefail; cargo test 2>&1 | tail -20", B, ReadOnly),
            ("set -euo pipefail && cargo test", B, ReadOnly),
            ("set +e; cargo test", B, ReadOnly),
            ("set -- a b; cargo test", B, Unknown),
            ("set -o pipefail x; cargo test", B, Unknown),
            ("export RUST_LOG=debug CI=1; cargo test", B, ReadOnly),
            ("RUST_TEST_THREADS=1 cargo test -p x", B, ReadOnly),
            ("$env:RUST_BACKTRACE=1; cargo test", P, ReadOnly),
            ("$env:RUST_BACKTRACE = '1'; cargo test", P, ReadOnly),
            ("$env:rust_log=\"debug\"; cargo test", P, ReadOnly),
            ("export GIT_DIR=../x && git status", B, Unknown),
            ("export PATH=.:$PATH; ls", B, Unknown),
            ("export CARGO_TARGET_DIR=src && cargo build", B, Unknown),
            ("export -n RUST_LOG", B, Unknown),
            ("export", B, Unknown),
            ("CARGO_TARGET_DIR=target cargo test", B, Unknown),
            ("$env:CARGO_TARGET_DIR='../x'; cargo build", P, Unknown),
            ("$env:PATH += ';x'; ls", P, Unknown),
            ("$env:GIT_DIR = '../x'; git status", P, Unknown),
            ("'$env:PATH=x'", P, ReadOnly),
            // `cd` into the worktree, then allowed commands.
            (cd_wt.as_str(), B, inside(&[wt])),
            (cd_wt_seq.as_str(), B, inside(&[wt])),
            (
                "cd crates/thrust && cargo test --lib",
                B,
                inside(&["crates/thrust"]),
            ),
            (
                "cd src && rm old.ts",
                B,
                mixed(&[within_t("src"), path_t("src/old.ts")]),
            ),
            (
                "cd src && echo x > a.ts && cp a.ts ../lib/",
                B,
                mixed(&[
                    within_t("src"),
                    path_t("src/a.ts"),
                    Target::Into {
                        dest: "src/../lib/".into(),
                        names: vec!["a.ts".into()],
                    },
                ]),
            ),
            (
                "cd src && cd x && rm a",
                B,
                mixed(&[within_t("src"), within_t("src/x"), path_t("src/x/a")]),
            ),
            (
                "cd src && rm /abs/a",
                B,
                mixed(&[within_t("src"), path_t("/abs/a")]),
            ),
            ("cd src && cat a > $null", P, inside(&["src"])),
            // When a later command may run without the `cd` (`;`, `||`, a `cd` after `||`),
            // its paths are judged from both places.
            (
                "cd src; rm a",
                B,
                mixed(&[within_t("src"), path_t("a"), path_t("src/a")]),
            ),
            (
                "cd src && ls || rm a",
                B,
                mixed(&[within_t("src"), path_t("a"), path_t("src/a")]),
            ),
            (
                "false || cd src && rm a",
                B,
                mixed(&[within_t("src"), path_t("a"), path_t("src/a")]),
            ),
            (
                "Set-Location src; Remove-Item a",
                P,
                mixed(&[within_t("src"), path_t("a"), path_t("src/a")]),
            ),
            (
                "cd src && Remove-Item a",
                P,
                mixed(&[within_t("src"), path_t("src/a")]),
            ),
            (
                "Set-Location -LiteralPath 'src' && Remove-Item a",
                P,
                mixed(&[within_t("src"), path_t("src/a")]),
            ),
            // A `cd` the gate cannot follow.
            ("cd", B, Unknown),
            ("cd -", B, Unknown),
            ("cd ~", B, Unknown),
            ("cd $D && rm a", B, Unknown),
            ("cd sr* && rm a", B, Unknown),
            ("cd -P src && rm a", B, Unknown),
            ("cd a b", B, Unknown),
            ("ls | cd src && rm a", B, Unknown),
            ("cd src | rm a", B, Unknown),
            ("cd src & rm a", B, Unknown),
            ("pushd src && rm a", B, Unknown),
            ("Set-Location s* ; Remove-Item a", P, Unknown),
            ("cd env: ; Remove-Item a", P, Unknown),
            ("Push-Location src; Remove-Item a", P, Unknown),
            ("Set-Location -Path src -PassThru", P, Unknown),
            // Pipelines ending in a filter.
            (
                "git diff | grep \"^[-+]\" | grep -v \"^+++\" | head -12",
                B,
                ReadOnly,
            ),
            (
                "cargo clippy --all-targets -- -D warnings 2>&1 | grep --color=never -E 'error|warning' | tail -n 20",
                B,
                ReadOnly,
            ),
            (
                "cargo test --workspace 2>&1 | Select-String -Pattern \"^test result|FAILED|panicked\" | Select-Object -Last 30",
                P,
                ReadOnly,
            ),
            (
                "cargo build --workspace --all-targets 2>&1 | Select-String -Pattern \"^(error|warning)\" -Context 0,6 | Select-Object -First 40; \"exit: $LASTEXITCODE\"",
                P,
                ReadOnly,
            ),
            ("cargo test | tee out.txt | tail", B, w(&["out.txt"])),
        ];
        let bad: Vec<String> = rows
            .iter()
            .filter_map(|(cmd, d, want)| {
                let got = write_targets_on(cmd, *d, true, None);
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
            ("git commit -m 'fix > tests'", B, ReadOnly),
            ("git add -A && git commit -m 'fix > tests'", B, Unknown),
            ("git commit -am x", B, Unknown),
            ("git commit --amend -m x", B, Unknown),
            ("cargo test -p x", B, ReadOnly),
            ("cargo build --release", B, ReadOnly),
            ("npm test", B, ReadOnly),
            ("pnpm test", B, ReadOnly),
            ("pnpm run test -- --watch=false", B, Unknown),
            ("pytest -q tests", B, inside(&["tests"])),
            ("go test ./...", B, inside(&["."])),
            ("go test -C hello ./...", B, inside(&["hello", "hello/."])),
            (
                "go vet -C hello ./a/...",
                B,
                inside(&["hello", "hello/./a"]),
            ),
            ("go test -C hello", B, inside(&["hello"])),
            ("go test -C", B, Unknown),
            (
                "go -C hello test -count=1 ./...",
                B,
                inside(&["hello", "hello/."]),
            ),
            ("go -C hello vet ./...", B, inside(&["hello", "hello/."])),
            ("go -C hello build ./...", B, Unknown),
            ("go -C hello test -C other ./...", B, Unknown),
            ("go -C", B, Unknown),
            ("go test -C hello -o x ./...", B, Unknown),
            ("go test -C hello github.com/x/y", B, Unknown),
            ("gofmt -l hello sum", B, inside(&["hello", "sum"])),
            ("gofmt -d a.go", B, inside(&["a.go"])),
            ("gofmt -w a.go", B, Unknown),
            ("gofmt -l -w a.go", B, Unknown),
            ("gofmt -l -cpuprofile=x a.go", B, Unknown),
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
            (
                "mkdir -p src/x/y",
                B,
                ShellVerdict::Writes(vec![Target::MkDir("src/x/y".into())]),
            ),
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
            // A `cd` is followed: its directory must stay inside, later paths are from it.
            ("cd .. && rm x", B, mixed(&[within_t(".."), path_t("../x")])),
            ("git checkout main", B, Unknown),
            ("git reset --hard", B, Unknown),
            ("git stash", B, Unknown),
            ("npm install left-pad", B, Unknown),
            ("cargo fmt", B, inside(&["."])),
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
            (
                "Set-Location ..; Remove-Item x",
                P,
                mixed(&[within_t(".."), path_t("x"), path_t("../x")]),
            ),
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
            ("git worktree list --porcelain", B, ReadOnly),
            ("git worktree prune", B, Unknown),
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
            // 1. A directory change is followed (it used to make the command unknown): its
            // directory must stay inside the worktree, so these are denied by the gate.
            ("cd ../../other && pytest", B, inside(&["../../other"])),
            ("cd ../../other && cargo test", B, inside(&["../../other"])),
            ("cd ../../other && npm test", B, inside(&["../../other"])),
            ("cd ../../other && mvn test", B, inside(&["../../other"])),
            (
                "cd ../../other && go test ./...",
                B,
                inside(&["../../other", "../../other/."]),
            ),
            (
                "cd ../../other && tsc --noEmit",
                B,
                inside(&["../../other"]),
            ),
            ("cd ../../other && git commit -am x", B, Unknown),
            (
                "cd ../../other && git commit -m x",
                B,
                inside(&["../../other"]),
            ),
            ("pushd ../../other; pytest; popd", B, Unknown),
            ("cd src", B, inside(&["src"])),
            (
                "Set-Location ..\\..\\other; cargo test",
                P,
                inside(&["..\\..\\other"]),
            ),
            ("sl ..; npm test", P, inside(&[".."])),
            ("chdir ..; git status", P, inside(&[".."])),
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

    /// Gate friction: a heredoc fed to `python -` or `bash` is the program; `git add` names
    /// what it stages.
    #[test]
    fn interpreter_heredocs_and_staged_paths() {
        use Dialect::Bash as B;
        let w = |p: &[&str]| {
            ShellVerdict::Writes(p.iter().map(|s| Target::Path(s.to_string())).collect())
        };
        let py = |body: &str| format!("python - <<'EOF'\n{body}\nEOF");
        let rows: Vec<(String, ShellVerdict)> = vec![
            // Literal writes, through a name bound only to literals, `Path(..).write_text`.
            (
                py(
                    "import re\np='src/a.rs'\ns=open(p,encoding='utf-8').read()\nopen(p,'w',encoding='utf-8',newline='\\n').write(s.replace('a','b'))",
                ),
                w(&["src/a.rs"]),
            ),
            (
                py("with open('docs/x.md', mode='a') as f:\n    f.write('x')"),
                w(&["docs/x.md"]),
            ),
            (
                py("from pathlib import Path\nPath('src/b.rs').write_text('x')"),
                w(&["src/b.rs"]),
            ),
            (
                py("import json\nprint(json.load(open('a.json')))"),
                ReadOnly,
            ),
            (
                py("import os\nfor r, d, f in os.walk('src'):\n    print(r)"),
                ReadOnly,
            ),
            (
                py("p = 'a.txt'\nwith open(p, 'w') as f:\n    f.write('x')"),
                w(&["a.txt"]),
            ),
            (py("p = 'a.txt'\na, p = 'x', y\nopen(p, 'w')"), Unknown),
            (py("p = 'a.txt'\ndef f(q, p):\n    open(p, 'w')"), Unknown),
            // Unreadable: computed paths and modes, rebinding, code runners, other writers.
            (py("p='a'\np = p + 'b'\nopen(p,'w')"), Unknown),
            (py("p='a'\nfor p in x: pass\nopen(p,'w')"), Unknown),
            (py("open('src/' + n, 'w')"), Unknown),
            (py("open('a', m)"), Unknown),
            (py("import subprocess\nsubprocess.run(['rm','x'])"), Unknown),
            (py("import os\nos.remove('x')"), Unknown),
            (py("import os as o\no.remove('x')"), Unknown),
            (py("from os import remove\nremove('x')"), Unknown),
            (py("import shutil"), Unknown),
            (py("exec('open(1)')"), Unknown),
            (py("o = open\no('x','w')"), Unknown),
            (py("f'{open(\"x\",\"w\")}'"), Unknown),
            (py("().__class__.__base__"), Unknown),
            (
                py("from pathlib import Path\nPath('a').rename('b')"),
                Unknown,
            ),
            (
                py("from pathlib import Path\nPath(n).write_text('x')"),
                Unknown,
            ),
            (py("import io\nio.open('x','w')"), Unknown),
            ("python script.py <<'EOF'\nx\nEOF".to_owned(), Unknown),
            ("python - <<EOF\nopen('a','w')\nEOF".to_owned(), Unknown),
            // A shell heredoc is read like the command it holds.
            (
                "bash <<'EOF'\ncargo fmt --check\necho x > src/a.rs\nEOF".to_owned(),
                w(&["src/a.rs"]),
            ),
            (
                "cd src && sh -s <<'EOF'\necho x > a.rs\nEOF".to_owned(),
                ShellVerdict::Writes(vec![
                    Target::Within("src".into()),
                    Target::Path("src/a.rs".into()),
                ]),
            ),
            ("bash <<'EOF'\neval x\nEOF".to_owned(), Unknown),
            ("bash -c x <<'EOF'\nls\nEOF".to_owned(), Unknown),
            // Other heredocs stay stdin data.
            (
                "git commit -q -F - <<'EOF'\nfeat: x > y\nEOF".to_owned(),
                ReadOnly,
            ),
            (
                "cat > src/a.rs <<'EOF'\nimport os; os.remove('x')\nEOF".to_owned(),
                w(&["src/a.rs"]),
            ),
            // `git add` stages.
            (
                "git add src docs/a.md".to_owned(),
                ShellVerdict::Writes(vec![
                    Target::Staged("src".into()),
                    Target::Staged("docs/a.md".into()),
                ]),
            ),
        ];
        let bad: Vec<String> = rows
            .iter()
            .filter_map(|(cmd, want)| {
                let got = write_targets(cmd, B);
                (got != *want).then(|| format!("{cmd:?}: want {want:?}, got {got:?}"))
            })
            .collect();
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }
}
