//! Runs of comment-only lines in Rust source, for the structure guide's comment limits.

use std::collections::BTreeSet;

use super::{Lang, lang_of, rust};

/// Consecutive comment-only lines; `line` is 1-based.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommentRun {
    pub line: u32,
    pub len: u32,
}

/// The header is the run at the top of the file; `blocks` are all other runs. A license run
/// is in neither.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Comments {
    pub header: Option<CommentRun>,
    pub blocks: Vec<CommentRun>,
}

/// Empty unless `path` is Rust. Inline `#[cfg(test)]` items are skipped.
pub fn comments(path: &str, text: &str) -> Comments {
    if lang_of(path) != Lang::Rust {
        return Comments::default();
    }
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let skip = rust::scan(path, text, &BTreeSet::new()).skip;
    let lines: Vec<&str> = text.lines().collect();
    let comment: Vec<bool> = rust::lex_lines(text)
        .iter()
        .enumerate()
        .map(|(i, (_, comment))| *comment && !skip.get(i).copied().unwrap_or(false))
        .collect();

    let mut start = license_end(&lines, &comment);
    let top = start
        + lines[start..]
            .iter()
            .take_while(|l| l.trim().is_empty())
            .count();
    let mut found = Comments::default();
    while start < lines.len() {
        let len = comment[start..].iter().take_while(|&&c| c).count();
        if len > 0 {
            let run = CommentRun {
                line: start as u32 + 1,
                len: len as u32,
            };
            if start == top {
                found.header = Some(run);
            } else {
                found.blocks.push(run);
            }
        }
        start += len.max(1);
    }
    found
}

/// The number of lines of a leading `//` license run, which ends where a doc comment starts.
/// Its marker is in its first two lines.
fn license_end(lines: &[&str], comment: &[bool]) -> usize {
    let len = lines
        .iter()
        .zip(comment)
        .take_while(|(l, c)| {
            let l = l.trim_start();
            let outer = l.starts_with("///") && !l.starts_with("////");
            **c && !outer && !l.starts_with("//!")
        })
        .count();
    let license = lines[..len.min(2)].iter().any(|l| {
        ["SPDX", "Copyright", "License"]
            .iter()
            .any(|w| l.contains(w))
    });
    if license { len } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(line: u32, len: u32) -> CommentRun {
        CommentRun { line, len }
    }

    fn of(text: &str) -> Comments {
        comments("src/a.rs", text)
    }

    fn parts(header: Option<CommentRun>, blocks: &[CommentRun]) -> Comments {
        Comments {
            header,
            blocks: blocks.to_vec(),
        }
    }

    #[test]
    fn header_and_blocks() {
        let text = "//! a\n//! b\n\nuse x;\n/// c\n/// d\nfn f() {}\n";
        assert_eq!(of(text), parts(Some(run(1, 2)), &[run(5, 2)]));
    }

    #[test]
    fn a_blank_line_ends_a_run() {
        assert_eq!(of("//! a\n\n//! b\n"), parts(Some(run(1, 1)), &[run(3, 1)]));
    }

    #[test]
    fn a_comment_below_code_is_not_the_header() {
        assert_eq!(of("use x;\n// a\n"), parts(None, &[run(2, 1)]));
    }

    #[test]
    fn a_license_is_not_the_header() {
        let text = "// SPDX-License-Identifier: MIT\n//! a\n";
        assert_eq!(of(text), parts(Some(run(2, 1)), &[]));
        let text = "// Copyright 2026\n// All rights reserved.\n\n//! a\n";
        assert_eq!(of(text), parts(Some(run(4, 1)), &[]));
    }

    #[test]
    fn raw_string_lines_are_not_comments() {
        assert_eq!(
            of("const A: &str = r\"\n// x\n// y\n\";\n"),
            parts(None, &[])
        );
    }

    #[test]
    fn trailing_comments_do_not_count() {
        assert_eq!(of("let a = 1; // x\n"), parts(None, &[]));
    }

    #[test]
    fn inline_tests_are_skipped() {
        let text = "fn f() {}\n#[cfg(test)]\nmod tests {\n    // a\n    // b\n}\n";
        assert_eq!(of(text), parts(None, &[]));
    }

    #[test]
    fn other_languages_have_none() {
        assert_eq!(comments("web/a.ts", "// a\n"), Comments::default());
    }

    #[test]
    fn a_license_marker_must_be_in_the_first_two_lines() {
        let text = "// a\n// SPDX-License-Identifier: MIT\n\nfn f() {}\n";
        assert_eq!(of(text), parts(None, &[]));
        let text = "// a\n// b\n// License handling\n";
        assert_eq!(of(text), parts(Some(run(1, 3)), &[]));
    }

    #[test]
    fn a_doc_comment_is_never_a_license() {
        let text = "/// License keys.\n/// b\nfn f() {}\n";
        assert_eq!(of(text), parts(Some(run(1, 2)), &[]));
    }

    #[test]
    fn a_byte_order_mark_does_not_hide_the_first_comment() {
        assert_eq!(of("\u{feff}// a\n// b\n"), parts(Some(run(1, 2)), &[]));
    }
}
