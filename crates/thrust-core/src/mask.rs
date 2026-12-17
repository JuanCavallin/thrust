//! Secret masking for text the board stores or sends on: notes, messages, run steps, a
//! session's last words and a pushed board. Pure.
//!
//! What counts as a secret: `sk-` keys, GitHub tokens (`ghp_`, `gho_`, `ghu_`, `ghs_`, `ghr_`,
//! `github_pat_`), AWS access key ids (`AKIA`/`ASIA`), JWTs, private key blocks, the password in
//! `scheme://user:password@host`, and any run of 32 or more ASCII letters and digits that mixes
//! upper case, lower case and digits. Hex SHAs (no upper case), paths, task ids and ordinary code
//! identifiers do not match.

use std::borrow::Cow;

/// What a masked secret is replaced with.
pub const MARKER: &str = "[masked]";

/// The shortest letter-and-digit run that counts as a secret when it mixes cases and digits.
const MIN_MIXED_RUN: usize = 32;
/// The shortest body after a known key prefix.
const MIN_KEY_BODY: usize = 20;

const GITHUB_PREFIXES: [&str; 5] = ["ghp_", "gho_", "ghu_", "ghs_", "ghr_"];

/// `s` with anything that reads as a secret (API keys, tokens, private keys, passwords in URLs)
/// replaced by [`MARKER`]; borrowed when nothing was masked.
pub fn mask_secrets(s: &str) -> Cow<'_, str> {
    let mut spans = Vec::new();
    private_keys(s, &mut spans);
    url_passwords(s, &mut spans);
    for (start, end) in tokens(s) {
        token_secrets(s, start, end, &mut spans);
    }
    if spans.is_empty() {
        return Cow::Borrowed(s);
    }
    spans.sort_unstable();
    let mut out = String::with_capacity(s.len());
    let mut at = 0;
    for (start, end) in spans {
        if end <= at {
            continue;
        }
        let start = start.max(at);
        out.push_str(&s[at..start]);
        out.push_str(MARKER);
        at = end;
    }
    out.push_str(&s[at..]);
    Cow::Owned(out)
}

fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
}

/// Maximal runs of `[A-Za-z0-9_.-]`, with trailing dots (sentence ends) left out.
fn tokens(s: &str) -> Vec<(usize, usize)> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if !is_token_byte(b[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && is_token_byte(b[i]) {
            i += 1;
        }
        let mut end = i;
        while end > start && b[end - 1] == b'.' {
            end -= 1;
        }
        if end > start {
            out.push((start, end));
        }
    }
    out
}

fn all(s: &str, f: impl Fn(u8) -> bool) -> bool {
    s.bytes().all(f)
}

fn key_body(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}

/// Spans of the token `s[start..end]` that are secrets: the whole token for a known key shape,
/// else each mixed-case letter-and-digit run of [`MIN_MIXED_RUN`] or more.
fn token_secrets(s: &str, start: usize, end: usize, spans: &mut Vec<(usize, usize)>) {
    let t = &s[start..end];
    let whole = t
        .strip_prefix("sk-")
        .is_some_and(|r| r.len() >= MIN_KEY_BODY && all(r, key_body))
        || t.strip_prefix("github_pat_")
            .is_some_and(|r| r.len() >= MIN_KEY_BODY && all(r, key_body))
        || GITHUB_PREFIXES.iter().any(|p| {
            t.strip_prefix(p)
                .is_some_and(|r| r.len() >= MIN_KEY_BODY && all(r, |b| b.is_ascii_alphanumeric()))
        })
        || ["AKIA", "ASIA"].iter().any(|p| {
            t.strip_prefix(p).is_some_and(|r| {
                r.len() == 16 && all(r, |b| b.is_ascii_uppercase() || b.is_ascii_digit())
            })
        })
        || is_jwt(t);
    if whole {
        spans.push((start, end));
        return;
    }
    let b = t.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if !b[i].is_ascii_alphanumeric() {
            i += 1;
            continue;
        }
        let run = i;
        while i < b.len() && b[i].is_ascii_alphanumeric() {
            i += 1;
        }
        let r = &t[run..i];
        if r.len() >= MIN_MIXED_RUN
            && r.bytes().any(|b| b.is_ascii_uppercase())
            && r.bytes().any(|b| b.is_ascii_lowercase())
            && r.bytes().any(|b| b.is_ascii_digit())
        {
            spans.push((start + run, start + i));
        }
    }
}

/// `eyJ<header>.<payload>.<signature>`, base64url parts.
fn is_jwt(t: &str) -> bool {
    let parts: Vec<&str> = t.split('.').collect();
    parts.len() == 3
        && parts[0].starts_with("eyJ")
        && parts.iter().all(|p| {
            p.len() >= 4 && all(p, |b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        })
}

/// `-----BEGIN ... PRIVATE KEY-----` through the matching END line (or the end of the text).
fn private_keys(s: &str, spans: &mut Vec<(usize, usize)>) {
    const BEGIN: &str = "-----BEGIN ";
    const END: &str = "-----END ";
    let mut from = 0;
    while let Some(off) = s[from..].find(BEGIN) {
        let start = from + off;
        let Some(head_end) = s[start + BEGIN.len()..].find("-----") else {
            break;
        };
        let head = &s[start + BEGIN.len()..start + BEGIN.len() + head_end];
        let after_head = start + BEGIN.len() + head_end + 5;
        if !head.ends_with("PRIVATE KEY") {
            from = after_head;
            continue;
        }
        let end = match s[after_head..].find(END) {
            Some(e) => {
                let e = after_head + e + END.len();
                s[e..].find("-----").map_or(s.len(), |x| e + x + 5)
            }
            None => s.len(),
        };
        spans.push((start, end));
        from = end;
    }
}

/// The password of `scheme://user:password@host`.
fn url_passwords(s: &str, spans: &mut Vec<(usize, usize)>) {
    let mut from = 0;
    while let Some(off) = s[from..].find("://") {
        let auth = from + off + 3;
        let stop = s[auth..]
            .find(|c: char| c.is_whitespace() || matches!(c, '/' | '"' | '\'' | '`' | '<' | '>'))
            .map_or(s.len(), |x| auth + x);
        let seg = &s[auth..stop];
        if let Some(at) = seg.rfind('@')
            && let Some(colon) = seg[..at].find(':')
            && colon + 1 < at
        {
            spans.push((auth + colon + 1, auth + at));
        }
        from = stop.max(auth);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_is_borrowed_unchanged() {
        assert!(matches!(
            mask_secrets("cargo test"),
            Cow::Borrowed("cargo test")
        ));
    }

    #[test]
    fn masks_a_key_inside_a_sentence() {
        let key = format!("sk-ant-{}", "a1B2".repeat(8));
        assert_eq!(
            mask_secrets(&format!("use {key}.")),
            format!("use {MARKER}.")
        );
    }
}
