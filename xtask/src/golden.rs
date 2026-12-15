//! Golden-output normalizer, the Rust twin of `tools/record-golden/normalize.mjs`. The recorder
//! normalizes the TS bundle's outputs with the JS copy; the Task 11 harness normalizes `thrust`'s
//! with this one. Both run the shared vectors in `tests/golden/normalize-cases.json`.
//!
//! Three passes, in this order:
//! 1. temp paths become `<repo>`, `<wt1>`, `<db>`, `<tmp>` ... (ASCII case-insensitive; native,
//!    forward-slash, JSON-escaped and doubly JSON-escaped spellings) and literals such as the
//!    CLI prefix become `<cli>` (case-sensitive; raw or JSON-escaped), longest candidate first.
//!    Backslash separators right after a matched path become `/`;
//! 2. `x_<uuid>` ids become `<x1>`, `<x2>` ..., numbered per prefix by first appearance in the
//!    scenario; other uuids become `<uuid>`;
//! 3. ISO-8601 timestamps become `<ts>`.

// Used by the thrust golden harness (`#[path]`-included there) and by this crate's tests; the
// xtask binary itself does not call it yet.
#![cfg_attr(not(test), allow(dead_code))]

use std::collections::HashMap;

struct Candidate {
    text: String,
    /// The separator spelling that follows this path variant; empty for literals.
    sep: &'static str,
    placeholder: String,
    path: bool,
}

/// One scenario's context: what to replace, and the id table it fills as outputs go by.
#[derive(Default)]
pub struct NormCtx {
    candidates: Vec<Candidate>,
    names: HashMap<String, String>,
    ids: HashMap<String, String>,
    rev: HashMap<String, String>,
    counters: HashMap<u8, usize>,
}

impl NormCtx {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `path` under `name` (placeholder `<name>`).
    pub fn add_path(&mut self, name: &str, path: &str) {
        let placeholder = format!("<{name}>");
        self.names.insert(name.to_string(), path.to_string());
        let native_sep = if path.contains('\\') { "\\" } else { "/" };
        let mut variants = vec![(path.to_string(), native_sep)];
        if path.contains('\\') {
            variants.push((path.replace('\\', "/"), "/"));
            variants.push((path.replace('\\', "\\\\"), "\\\\"));
            // JSON inside a JSON string, e.g. hook input kept as text in an event's data.
            variants.push((path.replace('\\', "\\\\\\\\"), "\\\\\\\\"));
        }
        for (text, sep) in variants {
            self.candidates.push(Candidate {
                text,
                sep,
                placeholder: placeholder.clone(),
                path: true,
            });
        }
        self.sort();
    }

    /// Registers a literal string, such as the CLI prefix, under `name`.
    pub fn add_literal(&mut self, name: &str, text: &str) {
        let placeholder = format!("<{name}>");
        self.names.insert(name.to_string(), text.to_string());
        let json = json_escape(text);
        let mut variants = vec![text.to_string()];
        if json != text {
            variants.push(json);
        }
        for text in variants {
            self.candidates.push(Candidate {
                text,
                sep: "",
                placeholder: placeholder.clone(),
                path: false,
            });
        }
        self.sort();
    }

    fn sort(&mut self) {
        // Stable, like the JS sort: equal lengths keep registration order.
        self.candidates
            .sort_by_key(|c| std::cmp::Reverse(c.text.len()));
    }
}

/// The body of `JSON.stringify(s)` without its quotes, for the characters paths and argv hold.
fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn is_path_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'~' | b'/' | b'+' | b'@')
}

fn matches_at(s: &[u8], i: usize, cand: &Candidate) -> bool {
    let t = cand.text.as_bytes();
    if i + t.len() > s.len() {
        return false;
    }
    let hay = &s[i..i + t.len()];
    if cand.path {
        hay.eq_ignore_ascii_case(t)
    } else {
        hay == t
    }
}

fn replace_paths(raw: &str, ctx: &NormCtx) -> String {
    let s = raw.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(s.len());
    let mut i = 0;
    'outer: while i < s.len() {
        for cand in &ctx.candidates {
            if !matches_at(s, i, cand) {
                continue;
            }
            out.extend_from_slice(cand.placeholder.as_bytes());
            i += cand.text.len();
            if cand.path {
                loop {
                    if cand.sep != "/" && s[i..].starts_with(cand.sep.as_bytes()) {
                        out.push(b'/');
                        i += cand.sep.len();
                    } else if i < s.len() && is_path_char(s[i]) {
                        out.push(s[i]);
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            continue 'outer;
        }
        out.push(s[i]);
        i += 1;
    }
    // Placeholders replace whole ASCII-led matches and every other byte is copied, so the
    // result is still UTF-8.
    String::from_utf8(out).expect("normalizer keeps UTF-8 intact")
}

fn is_uuid_at(s: &[u8], i: usize, lower_only: bool) -> bool {
    if i + 36 > s.len() {
        return false;
    }
    s[i..i + 36].iter().enumerate().all(|(k, &c)| {
        if matches!(k, 8 | 13 | 18 | 23) {
            c == b'-'
        } else if lower_only {
            c.is_ascii_digit() || (b'a'..=b'f').contains(&c)
        } else {
            c.is_ascii_hexdigit()
        }
    })
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn replace_ids(raw: &str, ctx: &mut NormCtx) -> String {
    let s = raw.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        let c = s[i];
        let boundary = i == 0 || !is_word(s[i - 1]);
        if boundary
            && c.is_ascii_lowercase()
            && s.get(i + 1) == Some(&b'_')
            && is_uuid_at(s, i + 2, true)
            && !s.get(i + 38).is_some_and(|b| b.is_ascii_alphanumeric())
        {
            let id = &raw[i..i + 38];
            let ph = match ctx.ids.get(id) {
                Some(ph) => ph.clone(),
                None => {
                    let n = ctx.counters.entry(c).or_insert(0);
                    *n += 1;
                    let ph = format!("<{}{}>", c as char, n);
                    ctx.ids.insert(id.to_string(), ph.clone());
                    ctx.rev
                        .insert(ph[1..ph.len() - 1].to_string(), id.to_string());
                    ph
                }
            };
            out.extend_from_slice(ph.as_bytes());
            i += 38;
            continue;
        }
        if (i == 0 || !s[i - 1].is_ascii_alphanumeric())
            && is_uuid_at(s, i, false)
            && !s.get(i + 36).is_some_and(|b| b.is_ascii_alphanumeric())
        {
            out.extend_from_slice(b"<uuid>");
            i += 36;
            continue;
        }
        out.push(c);
        i += 1;
    }
    String::from_utf8(out).expect("normalizer keeps UTF-8 intact")
}

fn digits_at(s: &[u8], i: usize, n: usize) -> bool {
    (0..n).all(|k| s.get(i + k).is_some_and(u8::is_ascii_digit))
}

/// Length of an ISO-8601 timestamp starting at `i`, or 0.
fn timestamp_at(s: &[u8], i: usize) -> usize {
    if i > 0 && s[i - 1].is_ascii_digit() {
        return 0;
    }
    const SHAPE: &[u8] = b"dddd-dd-ddTdd:dd:dd";
    for (k, &want) in SHAPE.iter().enumerate() {
        let Some(&c) = s.get(i + k) else { return 0 };
        let ok = if want == b'd' {
            c.is_ascii_digit()
        } else {
            c == want
        };
        if !ok {
            return 0;
        }
    }
    let mut j = i + SHAPE.len();
    if s.get(j) == Some(&b'.') && digits_at(s, j + 1, 1) {
        j += 1;
        while s.get(j).is_some_and(u8::is_ascii_digit) {
            j += 1;
        }
    }
    match s.get(j) {
        Some(b'Z') => j += 1,
        Some(b'+' | b'-')
            if digits_at(s, j + 1, 2) && s.get(j + 3) == Some(&b':') && digits_at(s, j + 4, 2) =>
        {
            j += 6
        }
        _ => {}
    }
    j - i
}

fn replace_timestamps(raw: &str) -> String {
    let s = raw.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        let n = timestamp_at(s, i);
        if n > 0 {
            out.extend_from_slice(b"<ts>");
            i += n;
        } else {
            out.push(s[i]);
            i += 1;
        }
    }
    String::from_utf8(out).expect("normalizer keeps UTF-8 intact")
}

/// Normalizes one output. Ids seen for the first time are numbered and remembered in `ctx`,
/// which is why it is `&mut`: numbering is by first appearance across the whole scenario.
pub fn normalize(raw: &str, ctx: &mut NormCtx) -> String {
    let paths = replace_paths(raw, ctx);
    let ids = replace_ids(&paths, ctx);
    replace_timestamps(&ids)
}

/// Replaces `<name>` placeholders of known paths, literals and ids with their raw values, so a
/// scenario's argv can name `<t2>` or `<wt1>`. Unknown `<...>` text is left alone.
pub fn expand(s: &str, ctx: &NormCtx) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        let tail = &rest[start + 1..];
        let name_len = tail
            .bytes()
            .take_while(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            .count();
        let name = &tail[..name_len];
        let known = name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
            && tail.as_bytes().get(name_len) == Some(&b'>');
        match known
            .then(|| ctx.names.get(name).or_else(|| ctx.rev.get(name)))
            .flatten()
        {
            Some(v) => {
                out.push_str(v);
                rest = &tail[name_len + 1..];
            }
            None => {
                out.push('<');
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const B1: &str = "b_0f8c3a8e-1d2b-4c3d-9e4f-5a6b7c8d9e0f";
    const T1: &str = "t_11111111-2222-4333-8444-555555555555";
    const T2: &str = "t_aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";

    fn win() -> NormCtx {
        let mut c = NormCtx::new();
        c.add_path("repo", r"C:\T\g-1\repo");
        c.add_path("db", r"C:\T\g-1\board.sqlite");
        c.add_path("tmp", r"C:\T\g-1");
        c.add_path("wt1", r"C:\T\g-1\wt1");
        c
    }

    #[test]
    fn native_path_and_trailing_backslashes() {
        let out = normalize("ran in C:\\T\\g-1\\repo\\sub\nverified", &mut win());
        assert_eq!(out, "ran in <repo>/sub\nverified");
    }

    #[test]
    fn json_escaped_path_keeps_json_escapes() {
        let raw = r#"{"w":"C:\\T\\g-1\\wt1\\a.txt\n"}"#;
        assert_eq!(normalize(raw, &mut win()), r#"{"w":"<wt1>/a.txt\n"}"#);
    }

    #[test]
    fn forward_slash_and_lowercased_repo_key() {
        let out = normalize("c:/t/g-1/repo/.git C:/T/g-1/board.sqlite", &mut win());
        assert_eq!(out, "<repo>/.git <db>");
    }

    #[test]
    fn longest_path_wins_over_its_parent() {
        assert_eq!(
            normalize(r"C:\T\g-1\home C:\T\g-1\wt1", &mut win()),
            "<tmp>/home <wt1>"
        );
    }

    #[test]
    fn literal_is_case_sensitive_raw_or_json() {
        let mut c = NormCtx::new();
        c.add_literal("cli", r#"node --no-warnings "C:\b\x.mjs""#);
        assert_eq!(
            normalize(r#"use node --no-warnings "C:\b\x.mjs" now"#, &mut c),
            "use <cli> now"
        );
        assert_eq!(
            normalize(r#""use node --no-warnings \"C:\\b\\x.mjs\" now""#, &mut c),
            r#""use <cli> now""#
        );
        assert_eq!(
            normalize(r#"NODE --no-warnings "C:\b\x.mjs""#, &mut c),
            r#"NODE --no-warnings "C:\b\x.mjs""#
        );
    }

    #[test]
    fn ids_numbered_by_first_appearance_across_calls() {
        let mut c = NormCtx::new();
        assert_eq!(
            normalize(&format!("{B1} {T1} {B1}:{T2}"), &mut c),
            "<b1> <t1> <b1>:<t2>"
        );
        assert_eq!(normalize(&format!("{T2} {T1}"), &mut c), "<t2> <t1>");
    }

    #[test]
    fn prefixed_id_needs_a_word_boundary() {
        let mut c = NormCtx::new();
        assert_eq!(normalize(&format!("x{B1}"), &mut c), "xb_<uuid>");
    }

    #[test]
    fn bare_uuid_becomes_uuid() {
        let out = normalize(
            "req 123E4567-e89b-42d3-a456-426614174000.",
            &mut NormCtx::new(),
        );
        assert_eq!(out, "req <uuid>.");
    }

    #[test]
    fn timestamps_with_and_without_fraction_or_offset() {
        let out = normalize(
            "a 2026-12-14T10:00:00.000Z b 2026-12-14T10:30:00Z c 2026-01-01T00:00:00+00:00 d 2026-01-01",
            &mut NormCtx::new(),
        );
        assert_eq!(out, "a <ts> b <ts> c <ts> d 2026-01-01");
    }

    #[test]
    fn timestamp_needs_a_digit_boundary() {
        let raw = "12026-01-01T00:00:00Z";
        assert_eq!(normalize(raw, &mut NormCtx::new()), raw);
    }

    #[test]
    fn non_ascii_text_survives() {
        let out = normalize("caf\u{e9} C:\\T\\g-1\\repo\\caf\u{e9}", &mut win());
        assert_eq!(out, "caf\u{e9} <repo>/caf\u{e9}");
    }

    #[test]
    fn expand_paths_ids_and_leaves_unknown() {
        let mut c = win();
        normalize(T2, &mut c);
        assert_eq!(
            expand("claim <t1> --cwd <wt1> <untrusted-board-content> <zz9>", &c),
            format!("claim {T2} --cwd C:\\T\\g-1\\wt1 <untrusted-board-content> <zz9>")
        );
    }

    /// The shared vectors the JS normalizer also checks before every recording.
    #[test]
    fn shared_vectors_match_the_js_normalizer() {
        // The first ancestor holding the vectors: this module is also compiled into the
        // `thrust` golden harness (`crates/thrust/tests/golden.rs`), two levels deeper.
        let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .map(|d| d.join("tests/golden/normalize-cases.json"))
            .find(|f| f.is_file())
            .expect("tests/golden/normalize-cases.json above the crate");
        let text = std::fs::read_to_string(file).expect("read normalize-cases.json");
        let cases: serde_json::Value = serde_json::from_str(&text).expect("parse vectors");
        // `[[name, value], ...]`: pairs, so registration order survives parsing.
        let pairs = |v: &serde_json::Value| -> Vec<(String, String)> {
            v.as_array()
                .expect("an array of pairs")
                .iter()
                .map(|p| {
                    let s = |i: usize| p[i].as_str().expect("a string").to_string();
                    (s(0), s(1))
                })
                .collect()
        };
        let mut checked = 0;
        for case in cases.as_array().expect("an array of cases") {
            let mut ctx = NormCtx::new();
            for (name, p) in pairs(&case["paths"]) {
                ctx.add_path(&name, &p);
            }
            for (name, t) in pairs(&case["literals"]) {
                ctx.add_literal(&name, &t);
            }
            let inputs = case["inputs"].as_array().unwrap();
            let expected = case["expected"].as_array().unwrap();
            for (input, want) in inputs.iter().zip(expected) {
                assert_eq!(
                    normalize(input.as_str().unwrap(), &mut ctx),
                    want.as_str().unwrap(),
                    "case {}",
                    case["name"]
                );
                checked += 1;
            }
            for (from, to) in pairs(&case["expand"]) {
                assert_eq!(expand(&from, &ctx), to, "expand in case {}", case["name"]);
            }
        }
        assert!(checked >= 10, "only {checked} vectors");
    }
}
