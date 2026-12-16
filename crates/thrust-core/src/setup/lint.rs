//! Skill-file lint: frontmatter, size limit and untrusted quoting (task `skill-lint`).
//!
//! Every problem names its 1-based line. Lines split on `\n`; a trailing `\r` is ignored.
//!
//! - **Frontmatter** ([`SkillCode::Frontmatter`]): line 1 is `---` and a later line closes it with
//!   `---`. Inside, top-level `key: value` lines (a quoted value is unquoted; `|`, `>` or an empty
//!   value takes the indented lines below it). `name` is required, non-empty, at most
//!   [`MAX_NAME`] chars of lower-case ASCII letters, digits, `-` and `:`. `description` is
//!   required, non-empty and at most [`MAX_DESCRIPTION`] chars. A missing key, or no frontmatter
//!   at all, is reported at line 1; a bad or repeated key at its own line.
//! - **Size** ([`SkillCode::TooLong`]): at most [`MAX_LINES`] lines and [`MAX_BYTES`] bytes,
//!   reported at the first line past the cap. The repo's own skills
//!   (`plugins/thrust-board/skills/*/SKILL.md`) are at most 99 lines and 11 758 bytes; Claude
//!   Code's guidance keeps a `SKILL.md` under 500 lines.
//! - **Untrusted** ([`SkillCode::Untrusted`]): repo-derived text (paths, script and module
//!   names, commands) appears only inside `<untrusted-board-content>` ...
//!   `</untrusted-board-content>`, on their own lines or inline on one line. A tag inside a code
//!   span (backticks) is prose about the tag, not a block. Checked after the frontmatter:
//!   - a close tag with no open block, an open tag inside a block (nesting) and a block still
//!     open at the end of the file (reported at its open tag);
//!   - a raw `<` inside a block other than its close tag: block text escapes it as `&lt;`;
//!   - "quoting repo text outside the block", made checkable: a skill quotes text verbatim in a
//!     fenced code block (a line starting with ```` ``` ```` or `~~~`), so a fence that opens
//!     outside a block is reported at its line. A generator puts repo excerpts (the verify
//!     command, a file list) inside the block, fences and all. Prose and inline code spans are
//!     the author's words and not checked.

use super::{SkillCode, SkillProblem};

/// The most lines a skill file may have.
pub const MAX_LINES: usize = 500;
/// The most bytes a skill file may have.
pub const MAX_BYTES: usize = 32 * 1024;
/// The longest `name`, in chars.
pub const MAX_NAME: usize = 64;
/// The longest `description`, in chars.
pub const MAX_DESCRIPTION: usize = 1024;

const OPEN: &str = "<untrusted-board-content>";
const CLOSE: &str = "</untrusted-board-content>";

/// Lint a skill file's text; empty when it passes. Problems are sorted by line.
pub fn lint_skill(text: &str) -> Vec<SkillProblem> {
    let lines: Vec<&str> = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    // A final newline ends the last line; it does not start another one.
    let count = if text.ends_with('\n') {
        lines.len() - 1
    } else {
        lines.len()
    };
    let lines = &lines[..count];
    let mut out = Vec::new();
    size(text, count, &mut out);
    let body = frontmatter(lines, &mut out);
    untrusted(lines, body, &mut out);
    out.sort_by_key(|p| p.line);
    out
}

fn problem(out: &mut Vec<SkillProblem>, line: usize, code: SkillCode, message: impl Into<String>) {
    out.push(SkillProblem {
        line,
        code,
        message: message.into(),
    });
}

fn size(text: &str, count: usize, out: &mut Vec<SkillProblem>) {
    if count > MAX_LINES {
        problem(
            out,
            MAX_LINES + 1,
            SkillCode::TooLong,
            format!("{count} lines, over the {MAX_LINES}-line limit"),
        );
    }
    if text.len() > MAX_BYTES {
        // The line holding byte MAX_BYTES + 1.
        let line = text.as_bytes()[..MAX_BYTES]
            .iter()
            .filter(|&&b| b == b'\n')
            .count()
            + 1;
        problem(
            out,
            line,
            SkillCode::TooLong,
            format!("{} bytes, over the {MAX_BYTES}-byte limit", text.len()),
        );
    }
}

/// Checks the frontmatter and returns the index of the first body line (0 without one).
fn frontmatter(lines: &[&str], out: &mut Vec<SkillProblem>) -> usize {
    if lines.first().map(|l| l.trim_end()) != Some("---") {
        problem(
            out,
            1,
            SkillCode::Frontmatter,
            "the file does not start with a `---` frontmatter line",
        );
        return 0;
    }
    let Some(close) = lines.iter().skip(1).position(|l| l.trim_end() == "---") else {
        problem(
            out,
            1,
            SkillCode::Frontmatter,
            "the frontmatter has no closing `---` line",
        );
        return 0;
    };
    let close = close + 1;
    let mut name = None;
    let mut description = None;
    let mut i = 1;
    while i < close {
        let line = lines[i];
        i += 1;
        if line.starts_with([' ', '\t', '#']) || line.trim().is_empty() {
            continue;
        }
        let Some((key, raw)) = line.split_once(':') else {
            continue;
        };
        let slot = match key.trim_end() {
            "name" => &mut name,
            "description" => &mut description,
            _ => continue,
        };
        let at = i; // 1-based line of this key
        let raw = raw.trim();
        let value = if raw.is_empty() || is_block_indicator(raw) {
            let start = i;
            while i < close && (lines[i].starts_with([' ', '\t']) || lines[i].trim().is_empty()) {
                i += 1;
            }
            let sep = if raw.starts_with('|') { "\n" } else { " " };
            lines[start..i]
                .iter()
                .map(|l| l.trim())
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
                .join(sep)
        } else {
            unquote(raw).to_owned()
        };
        if slot.is_some() {
            problem(
                out,
                at,
                SkillCode::Frontmatter,
                format!("`{}` appears twice", key.trim_end()),
            );
            continue;
        }
        *slot = Some((at, value));
    }
    match name {
        None => problem(
            out,
            1,
            SkillCode::Frontmatter,
            "the frontmatter has no `name`",
        ),
        Some((at, v)) => {
            if v.is_empty() {
                problem(out, at, SkillCode::Frontmatter, "`name` is empty");
            } else if v.chars().count() > MAX_NAME {
                problem(
                    out,
                    at,
                    SkillCode::Frontmatter,
                    format!("`name` is over {MAX_NAME} chars"),
                );
            } else if !v
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == ':')
            {
                problem(
                    out,
                    at,
                    SkillCode::Frontmatter,
                    "`name` may hold only lower-case letters, digits, `-` and `:`",
                );
            }
        }
    }
    match description {
        None => problem(
            out,
            1,
            SkillCode::Frontmatter,
            "the frontmatter has no `description`",
        ),
        Some((at, v)) => {
            if v.is_empty() {
                problem(out, at, SkillCode::Frontmatter, "`description` is empty");
            } else if v.chars().count() > MAX_DESCRIPTION {
                problem(
                    out,
                    at,
                    SkillCode::Frontmatter,
                    format!("`description` is over {MAX_DESCRIPTION} chars"),
                );
            }
        }
    }
    close + 1
}

/// A YAML block scalar indicator: `|` or `>`, with an optional chomping `-`/`+`.
fn is_block_indicator(raw: &str) -> bool {
    matches!(raw, "|" | ">" | "|-" | ">-" | "|+" | ">+")
}

fn unquote(raw: &str) -> &str {
    for q in ['"', '\''] {
        if raw.len() >= 2 && raw.starts_with(q) && raw.ends_with(q) {
            return &raw[1..raw.len() - 1];
        }
    }
    raw
}

/// Checks the untrusted blocks and fences from line index `from` on.
fn untrusted(lines: &[&str], from: usize, out: &mut Vec<SkillProblem>) {
    // 1-based line of the open block's tag, while inside one.
    let mut open: Option<usize> = None;
    let mut i = from;
    while i < lines.len() {
        let line = lines[i];
        let at = i + 1;
        i += 1;
        if open.is_none() {
            if let Some(fence) = fence(line) {
                problem(
                    out,
                    at,
                    SkillCode::Untrusted,
                    "a fenced excerpt outside `<untrusted-board-content>`: quote repo text only inside the block",
                );
                // Skip to the closing fence: its content is code, not tags.
                while i < lines.len() && !closes_fence(lines[i], fence) {
                    i += 1;
                }
                i += 1;
                continue;
            }
        }
        scan_line(line, at, &mut open, out);
    }
    if let Some(at) = open {
        problem(
            out,
            at,
            SkillCode::Untrusted,
            "`<untrusted-board-content>` is never closed",
        );
    }
}

/// Walks one line's tags, tracking whether a block is open.
fn scan_line(line: &str, at: usize, open: &mut Option<usize>, out: &mut Vec<SkillProblem>) {
    let b = line.as_bytes();
    let mut j = 0;
    let mut raw_reported = false;
    // Bytes, not chars: every tag and marker is ASCII, so a match never splits a char.
    while j < b.len() {
        let rest = &b[j..];
        if open.is_some() {
            if rest.starts_with(CLOSE.as_bytes()) {
                *open = None;
                j += CLOSE.len();
            } else if rest.starts_with(OPEN.as_bytes()) {
                problem(
                    out,
                    at,
                    SkillCode::Untrusted,
                    "`<untrusted-board-content>` nested inside another block",
                );
                j += OPEN.len();
            } else if b[j] == b'<' {
                if !raw_reported {
                    problem(
                        out,
                        at,
                        SkillCode::Untrusted,
                        "a raw `<` inside `<untrusted-board-content>`: escape it as `&lt;`",
                    );
                    raw_reported = true;
                }
                j += 1;
            } else {
                j += 1;
            }
            continue;
        }
        if b[j] == b'`' {
            // A code span: the same run of backticks closes it; unclosed, the run is literal.
            let run = rest.iter().take_while(|&&c| c == b'`').count();
            j += run;
            if let Some(end) = find_run(&b[j..], run) {
                j += end + run;
            }
        } else if rest.starts_with(OPEN.as_bytes()) {
            *open = Some(at);
            j += OPEN.len();
        } else if rest.starts_with(CLOSE.as_bytes()) {
            problem(
                out,
                at,
                SkillCode::Untrusted,
                "`</untrusted-board-content>` with no open block",
            );
            j += CLOSE.len();
        } else {
            j += 1;
        }
    }
}

/// The byte offset of the first run of exactly `len` backticks in `s`.
fn find_run(b: &[u8], len: usize) -> Option<usize> {
    let mut j = 0;
    while j < b.len() {
        if b[j] == b'`' {
            let run = b[j..].iter().take_while(|&&c| c == b'`').count();
            if run == len {
                return Some(j);
            }
            j += run;
        } else {
            j += 1;
        }
    }
    None
}

/// The fence a line opens: its marker char and run length (three or more), indented at most 3.
fn fence(line: &str) -> Option<(u8, usize)> {
    let t = line.trim_start_matches(' ');
    if line.len() - t.len() > 3 {
        return None;
    }
    let c = *t.as_bytes().first()?;
    if c != b'`' && c != b'~' {
        return None;
    }
    let run = t.bytes().take_while(|&x| x == c).count();
    (run >= 3).then_some((c, run))
}

fn closes_fence(line: &str, (c, run): (u8, usize)) -> bool {
    let t = line.trim();
    !t.is_empty() && t.bytes().all(|x| x == c) && t.len() >= run
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "---\nname: self-test\ndescription: Run the verify command.\n---\n";

    fn lines_codes(text: &str) -> Vec<(usize, SkillCode)> {
        lint_skill(text).iter().map(|p| (p.line, p.code)).collect()
    }

    #[test]
    fn a_well_formed_skill_passes() {
        let text = format!(
            "{HEAD}# Self test\n\nRun `cargo test` and read `<untrusted-board-content>` notes.\n\
             <untrusted-board-content>\n```\ncargo xtask ci &lt;args>\n```\n</untrusted-board-content>\n\
             Inline: <untrusted-board-content>src/main.rs</untrusted-board-content> ok.\n"
        );
        assert_eq!(lint_skill(&text), vec![]);
        assert_eq!(lint_skill(&text.replace('\n', "\r\n")), vec![]);
    }

    #[test]
    fn frontmatter_problems_name_their_line() {
        assert_eq!(lines_codes(""), [(1, SkillCode::Frontmatter)]);
        assert_eq!(lines_codes("# x\n"), [(1, SkillCode::Frontmatter)]);
        assert_eq!(
            lines_codes("---\nname: a\ndescription: d\n"),
            [(1, SkillCode::Frontmatter)]
        );
        assert_eq!(
            lines_codes("---\nname: a\n---\n"),
            [(1, SkillCode::Frontmatter)]
        );
        assert_eq!(
            lines_codes("---\ndescription: d\nname: Bad_Name\n---\n"),
            [(3, SkillCode::Frontmatter)]
        );
        assert_eq!(
            lines_codes("---\nname: ''\ndescription: d\n---\n"),
            [(2, SkillCode::Frontmatter)]
        );
        let long = format!("---\nname: a\ndescription: {}\n---\n", "d".repeat(1025));
        assert_eq!(lines_codes(&long), [(3, SkillCode::Frontmatter)]);
        let max = format!(
            "---\nname: {}\ndescription: {}\n---\n",
            "a".repeat(64),
            "é".repeat(1024)
        );
        assert_eq!(lines_codes(&max), []);
        let name = format!("---\nname: {}\ndescription: d\n---\n", "a".repeat(65));
        assert_eq!(lines_codes(&name), [(2, SkillCode::Frontmatter)]);
        assert_eq!(
            lines_codes("---\nname: a\nname: b\ndescription: d\n---\n"),
            [(3, SkillCode::Frontmatter)]
        );
        assert_eq!(
            lines_codes("---\nname: plugin:my-skill2\ndescription: >-\n  folded\n  text\n---\n"),
            []
        );
        assert_eq!(
            lines_codes("---\nname: a\ndescription: >\n\n---\n"),
            [(3, SkillCode::Frontmatter)]
        );
    }

    #[test]
    fn size_caps_name_the_first_line_past_them() {
        let lines = format!("{HEAD}{}", "x\n".repeat(MAX_LINES - 4));
        assert_eq!(lines_codes(&lines), []);
        let over = format!("{lines}x\n");
        assert_eq!(lines_codes(&over), [(MAX_LINES + 1, SkillCode::TooLong)]);
        // 4 head lines (61 bytes), then 100-byte lines: byte 32 769 is in row 327 (0-based).
        assert_eq!(HEAD.len(), 61);
        let row = format!("{}\n", "y".repeat(99));
        let big = format!("{HEAD}{}", row.repeat(330));
        assert_eq!(lines_codes(&big), [(4 + 328, SkillCode::TooLong)]);
    }

    #[test]
    fn untrusted_problems_name_their_line() {
        let codes = |body: &str| lines_codes(&format!("{HEAD}{body}"));
        assert_eq!(
            codes("a\n```sh\nnpm test\n```\n"),
            [(6, SkillCode::Untrusted)]
        );
        assert_eq!(codes("~~~\n<x>\n~~~\n"), [(5, SkillCode::Untrusted)]);
        assert_eq!(
            codes("<untrusted-board-content>\na <b> c\n</untrusted-board-content>\n"),
            [(6, SkillCode::Untrusted)]
        );
        assert_eq!(
            codes("a\n</untrusted-board-content>\n"),
            [(6, SkillCode::Untrusted)]
        );
        assert_eq!(
            codes("x\n<untrusted-board-content>\nkept open\n"),
            [(6, SkillCode::Untrusted)]
        );
        assert_eq!(
            codes(
                "<untrusted-board-content>\n<untrusted-board-content>\n</untrusted-board-content>\n"
            ),
            [(6, SkillCode::Untrusted)]
        );
        // A tag in a code span is prose about the tag, not a block.
        assert_eq!(codes("`</untrusted-board-content>` and ``<x>``\n"), []);
        // Multi-byte text around tags and `<` never splits a char.
        assert_eq!(
            codes("é — <untrusted-board-content>ü — <é</untrusted-board-content> —\n"),
            [(5, SkillCode::Untrusted)]
        );
    }
}
