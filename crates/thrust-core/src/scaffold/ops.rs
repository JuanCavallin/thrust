//! Ordering and merging of scaffold file ops. Pure.
//!
//! Contract: the module exists so the ops task adds to it without touching `mod.rs`.
//!
//! [`apply`] is idempotent: a `Create` never overwrites, an `Append` of a module line lands after
//! the file's last `mod` line unless the module is already declared, and any other `Append`
//! is skipped when its text is already in the file. In a `.go` file an append's `import` lines go
//! below the package clause ([`super::go`]).

use std::collections::BTreeMap;

use super::{FileOp, OpKind, Role};

/// The visibility prefix (`""`, `"pub "`, `"pub(crate) "`...) and name of a `mod x;` line.
pub fn mod_line(line: &str) -> Option<(String, String)> {
    let t = line.trim();
    let body = t.strip_suffix(';')?.trim_end();
    let (vis, rest) = if let Some(r) = body.strip_prefix("pub") {
        let r2 = r.trim_start();
        if let Some(inner) = r2.strip_prefix('(') {
            let close = inner.find(')')?;
            let vis = format!("pub({}) ", inner[..close].trim());
            (vis, inner[close + 1..].trim_start())
        } else if r.starts_with(char::is_whitespace) {
            ("pub ".to_owned(), r2)
        } else {
            return None;
        }
    } else {
        (String::new(), body)
    };
    let name = rest.strip_prefix("mod")?;
    if !name.starts_with(char::is_whitespace) {
        return None;
    }
    let name = name.trim();
    super::sig::is_ident(name).then(|| (vis, name.to_owned()))
}

/// The index of the last non-test `mod x;` line of `lines`, if any.
pub fn last_mod_line(lines: &[&str]) -> Option<usize> {
    (0..lines.len()).rev().find(|&i| {
        mod_line(lines[i]).is_some_and(|(_, n)| n != "tests" && n != "test")
            && !(i > 0 && lines[i - 1].trim() == "#[cfg(test)]")
    })
}

fn insert_mod(text: &str, line: &str) -> String {
    let Some((_, name)) = mod_line(line) else {
        return append_text(text, line);
    };
    let lines: Vec<&str> = text.lines().collect();
    if lines
        .iter()
        .any(|l| mod_line(l).is_some_and(|(_, n)| n == name))
    {
        return text.to_owned();
    }
    let Some(at) = last_mod_line(&lines) else {
        return append_text(text, line);
    };
    let mut out = String::with_capacity(text.len() + line.len() + 1);
    for (i, l) in lines.iter().enumerate() {
        out.push_str(l);
        out.push('\n');
        if i == at {
            out.push_str(line.trim_end());
            out.push('\n');
        }
    }
    out
}

fn append_text(text: &str, add: &str) -> String {
    if text.contains(add.trim()) {
        return text.to_owned();
    }
    let mut out = text.to_owned();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(add);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// `tree` (path -> text) after `ops`. Applying the result's ops again changes nothing.
pub fn apply(tree: &BTreeMap<String, String>, ops: &[FileOp]) -> BTreeMap<String, String> {
    let mut out = tree.clone();
    for op in ops {
        match op.kind {
            OpKind::Create => {
                out.entry(op.path.clone())
                    .or_insert_with(|| op.content.clone());
            }
            OpKind::Replace => {
                out.insert(op.path.clone(), op.content.clone());
            }
            OpKind::Append => {
                let cur = out.get(&op.path).cloned().unwrap_or_default();
                let next = if op.path.ends_with(".go") {
                    super::go::append(&cur, &op.content)
                } else if op.role == Role::Module {
                    insert_mod(&cur, &op.content)
                } else {
                    append_text(&cur, &op.content)
                };
                out.insert(op.path.clone(), next);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_mod_lines() {
        assert_eq!(mod_line("pub mod a;"), Some(("pub ".into(), "a".into())));
        assert_eq!(mod_line("mod a;"), Some((String::new(), "a".into())));
        assert_eq!(
            mod_line("pub(crate) mod a;"),
            Some(("pub(crate) ".into(), "a".into()))
        );
        assert_eq!(mod_line("mod a {"), None);
        assert_eq!(mod_line("pubmod a;"), None);
        assert_eq!(mod_line("model a;"), None);
    }

    #[test]
    fn inserts_after_the_last_mod_line() {
        let t = "//! x\npub mod a;\npub mod b;\n\nuse c;\n#[cfg(test)]\nmod tests;\n";
        let r = insert_mod(t, "pub mod z;\n");
        assert_eq!(
            r,
            "//! x\npub mod a;\npub mod b;\npub mod z;\n\nuse c;\n#[cfg(test)]\nmod tests;\n"
        );
        assert_eq!(insert_mod(&r, "pub mod z;\n"), r);
    }
}
