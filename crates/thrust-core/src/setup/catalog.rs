//! The plugin catalog: parsing `plugins/thrust-board/catalog.toml` and matching its entries to a
//! [`SetupReport`] (task `setup-catalog`).
//!
//! The format is the strict TOML subset in `docs/setup.md`, parsed here by hand: `[[plugin]]`
//! headers, one `key = "string"` or `key = ["a", "b"]` per line, comments and blank lines. Every
//! refusal names its 1-based line. An install argv is shown to a person and run by the setup
//! skill after they confirm it, so it must be exactly `claude plugin install <plugin>[@<market>]`
//! with the plugin matching the entry's name and every character in a shell-inert set.

use std::collections::HashSet;

use super::{Catalog, CatalogEntry, CatalogError, McpEntry, Recommendation, SetupReport, When};

const HEADER: &str = "[[plugin]]";
/// A repo MCP server the worker profile may carry (`name` and `description` only).
const MCP_HEADER: &str = "[[mcp]]";
const INSTALL_PREFIX: [&str; 3] = ["claude", "plugin", "install"];
const KEYS: [&str; 5] = ["name", "description", "install", "when", "warn"];
const NAME: usize = 0;
const DESCRIPTION: usize = 1;
const INSTALL: usize = 2;
const WHEN: usize = 3;
const WARN: usize = 4;

/// A parsed right-hand side.
enum Value {
    Str(String),
    Array(Vec<String>),
}

/// One `[[plugin]]` or `[[mcp]]` entry being read: its header line, kind and each key's line
/// and value.
struct Pending {
    header: usize,
    mcp: bool,
    fields: [Option<(usize, Value)>; 5],
}

/// What has been read so far, with the names seen of each kind.
#[derive(Default)]
struct Parsed {
    catalog: Catalog,
    names: HashSet<String>,
    mcp_names: HashSet<String>,
}

impl Parsed {
    fn close(&mut self, p: Pending) -> Result<(), CatalogError> {
        if p.mcp {
            let e = finish_mcp(p, &mut self.mcp_names)?;
            self.catalog.mcp.push(e);
        } else {
            let e = finish(p, &mut self.names)?;
            self.catalog.entries.push(e);
        }
        Ok(())
    }
}

fn err(line: usize, message: impl Into<String>) -> CatalogError {
    CatalogError {
        line,
        message: message.into(),
    }
}

/// Parse the catalog text (format: `docs/setup.md`). An empty file is a catalog with no entries.
pub fn parse_catalog(text: &str) -> Result<Catalog, CatalogError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut parsed = Parsed::default();
    let mut current: Option<Pending> = None;
    for (i, raw) in text.lines().enumerate() {
        let n = i + 1;
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line == HEADER || line == MCP_HEADER {
            if let Some(p) = current.take() {
                parsed.close(p)?;
            }
            current = Some(Pending {
                header: n,
                mcp: line == MCP_HEADER,
                fields: Default::default(),
            });
            continue;
        }
        if line.starts_with('[') {
            return Err(err(
                n,
                "only `[[plugin]]` headers (and `[[mcp]]`) are allowed",
            ));
        }
        let (key, value) = parse_pair(line, n)?;
        let Some(p) = current.as_mut() else {
            return Err(err(n, "a key before the first `[[plugin]]` header"));
        };
        set(p, key, value, n)?;
    }
    if let Some(p) = current.take() {
        parsed.close(p)?;
    }
    Ok(parsed.catalog)
}

/// Split `key = value` and parse both halves.
fn parse_pair(line: &str, n: usize) -> Result<(&str, Value), CatalogError> {
    let Some((key, rest)) = line.split_once('=') else {
        return Err(err(n, "expected `[[plugin]]` or `key = value`"));
    };
    let key = key.trim();
    if key.is_empty()
        || !key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(err(n, "a key is one bare word (no quoted or dotted keys)"));
    }
    Ok((key, parse_value(rest.trim(), n)?))
}

/// A double-quoted string or a one-line array of them, with nothing after it.
fn parse_value(s: &str, n: usize) -> Result<Value, CatalogError> {
    if s.starts_with("\"\"\"") {
        return Err(err(n, "multi-line strings are not allowed"));
    }
    if s.starts_with('\'') {
        return Err(err(
            n,
            "literal '...' strings are not allowed; use double quotes",
        ));
    }
    if s.starts_with('"') {
        let (v, rest) = parse_string(s, n)?;
        end_of_line(rest, n)?;
        return Ok(Value::Str(v));
    }
    let Some(inner) = s.strip_prefix('[') else {
        return Err(err(
            n,
            "a value is a double-quoted string or a one-line array of them",
        ));
    };
    let mut items = Vec::new();
    let mut rest = inner.trim_start();
    if let Some(after) = rest.strip_prefix(']') {
        end_of_line(after, n)?;
        return Ok(Value::Array(items));
    }
    loop {
        if !rest.starts_with('"') {
            return Err(err(n, "an array holds double-quoted strings only"));
        }
        let (v, after) = parse_string(rest, n)?;
        items.push(v);
        let after = after.trim_start();
        if let Some(a) = after.strip_prefix(',') {
            rest = a.trim_start();
        } else if let Some(a) = after.strip_prefix(']') {
            end_of_line(a, n)?;
            return Ok(Value::Array(items));
        } else {
            return Err(err(n, "expected `,` or `]` (an array is one line)"));
        }
    }
}

fn end_of_line(rest: &str, n: usize) -> Result<(), CatalogError> {
    if rest.trim().is_empty() {
        Ok(())
    } else {
        Err(err(
            n,
            "unexpected text after the value (trailing comments are not allowed)",
        ))
    }
}

/// A basic string starting at `s[0] == '"'`: its value and the text after its closing quote.
/// Escapes are `\"` and `\\` only; control characters are refused.
fn parse_string(s: &str, n: usize) -> Result<(String, &str), CatalogError> {
    let mut out = String::new();
    let mut chars = s.char_indices().skip(1);
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Ok((out, &s[i + 1..])),
            '\\' => match chars.next() {
                Some((_, '"')) => out.push('"'),
                Some((_, '\\')) => out.push('\\'),
                _ => return Err(err(n, "bad escape: only \\\" and \\\\ are allowed")),
            },
            c if c.is_control() => return Err(err(n, "control character in a string")),
            c => out.push(c),
        }
    }
    Err(err(n, "unterminated string"))
}

/// Record one key of an entry, checking the key, its type and its value on its own line.
fn set(p: &mut Pending, key: &str, value: Value, n: usize) -> Result<(), CatalogError> {
    let Some(k) = KEYS.iter().position(|known| *known == key) else {
        return Err(err(n, format!("unknown key `{key}`")));
    };
    if p.mcp && k != NAME && k != DESCRIPTION {
        return Err(err(
            n,
            format!("`{key}` is not a key of an `[[mcp]]` entry (name, description)"),
        ));
    }
    if p.fields[k].is_some() {
        return Err(err(n, format!("duplicate key `{key}`")));
    }
    match (&value, k == INSTALL) {
        (Value::Array(_), false) => return Err(err(n, format!("`{key}` must be a string"))),
        (Value::Str(_), true) => return Err(err(n, "`install` must be an array of strings")),
        _ => {}
    }
    match (k, &value) {
        (NAME, Value::Str(s)) if !is_name(s) => {
            return Err(err(n, "`name` must be letters, digits, `-`, `_` or `.`"));
        }
        (DESCRIPTION | WARN, Value::Str(s)) if s.trim().is_empty() => {
            return Err(err(n, format!("`{key}` must not be empty")));
        }
        (INSTALL, Value::Array(args)) => check_install(args, n)?,
        (WHEN, Value::Str(s)) => {
            parse_when(s, n)?;
        }
        _ => {}
    }
    p.fields[k] = Some((n, value));
    Ok(())
}

fn is_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// `claude plugin install <plugin>[@<marketplace>]` and nothing else: the argv is run after a
/// person confirms it, so every argument stays inside a set no shell gives meaning to.
fn check_install(args: &[String], n: usize) -> Result<(), CatalogError> {
    if args.len() < INSTALL_PREFIX.len()
        || args.iter().zip(INSTALL_PREFIX).any(|(a, want)| a != want)
    {
        return Err(err(
            n,
            "`install` must start with \"claude\", \"plugin\", \"install\"",
        ));
    }
    let [spec] = &args[INSTALL_PREFIX.len()..] else {
        return Err(err(
            n,
            "`install` names exactly one plugin after `claude plugin install`",
        ));
    };
    let safe = spec.starts_with(|c: char| c.is_ascii_alphanumeric())
        && spec
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '@'));
    if !safe {
        return Err(err(
            n,
            "`install` plugin argument is outside the safe set (letters, digits, `-`, `_`, `.`, \
             `@`, starting with a letter or digit)",
        ));
    }
    let mut parts = spec.split('@');
    let plugin = parts.next().unwrap_or_default();
    let market = parts.next();
    if !is_name(plugin) || market.is_some_and(|m| !is_name(m)) || parts.next().is_some() {
        return Err(err(
            n,
            "`install` plugin argument must be `<plugin>` or `<plugin>@<marketplace>`",
        ));
    }
    Ok(())
}

/// `always`, `warn` (its text filled in by [`finish`]) or `stack:<a>[,<b>...]`, lower-cased.
fn parse_when(s: &str, n: usize) -> Result<When, CatalogError> {
    match s {
        "always" => return Ok(When::Always),
        "warn" => return Ok(When::Warn(String::new())),
        _ => {}
    }
    let bad = || {
        err(
            n,
            "`when` must be \"always\", \"warn\" or \"stack:<a>[,<b>...]\"",
        )
    };
    let list = s.strip_prefix("stack:").ok_or_else(bad)?;
    let names: Vec<String> = list.split(',').map(|x| x.trim().to_lowercase()).collect();
    if names.iter().any(|x| !is_name(x)) {
        return Err(bad());
    }
    Ok(When::Stack(names))
}

/// Close an entry: required keys, the `when`/`warn` pairing, the install naming this plugin and
/// the name being unique in the catalog.
fn finish(p: Pending, names: &mut HashSet<String>) -> Result<CatalogEntry, CatalogError> {
    let [name, description, install, when, warn] = p.fields;
    let missing = |key: &str| err(p.header, format!("missing required key `{key}`"));
    let str_of = |f: Option<(usize, Value)>, key: &str| match f {
        Some((line, Value::Str(s))) => Ok((line, s)),
        _ => Err(missing(key)),
    };
    let (name_line, name) = str_of(name, "name")?;
    let (_, description) = str_of(description, "description")?;
    let Some((install_line, Value::Array(install))) = install else {
        return Err(missing("install"));
    };
    let (when_line, when) = str_of(when, "when")?;
    let when = match (parse_when(&when, when_line)?, warn) {
        (When::Warn(_), Some((_, Value::Str(text)))) => When::Warn(text),
        (When::Warn(_), _) => {
            return Err(err(
                p.header,
                "missing required key `warn` (required with when = \"warn\")",
            ));
        }
        (_, Some((line, _))) => {
            return Err(err(line, "`warn` is allowed only with when = \"warn\""));
        }
        (other, None) => other,
    };
    let plugin = install[INSTALL_PREFIX.len()]
        .split('@')
        .next()
        .unwrap_or_default();
    if plugin != name {
        return Err(err(
            install_line,
            format!("`install` names plugin `{plugin}` but the entry is `{name}`"),
        ));
    }
    if !names.insert(name.clone()) {
        return Err(err(name_line, format!("duplicate plugin name `{name}`")));
    }
    Ok(CatalogEntry {
        name,
        description,
        install,
        when,
    })
}

/// Close an `[[mcp]]` entry: `name` and `description` required, the name unique among them.
fn finish_mcp(p: Pending, names: &mut HashSet<String>) -> Result<McpEntry, CatalogError> {
    let [name, description, ..] = p.fields;
    let missing = |key: &str| err(p.header, format!("missing required key `{key}`"));
    let Some((name_line, Value::Str(name))) = name else {
        return Err(missing("name"));
    };
    let Some((_, Value::Str(description))) = description else {
        return Err(missing("description"));
    };
    if !names.insert(name.clone()) {
        return Err(err(
            name_line,
            format!("duplicate MCP server name `{name}`"),
        ));
    }
    Ok(McpEntry { name, description })
}

/// The entries for this report, in catalog order: every `always` and `warn` entry, and each
/// `stack` entry whose list names a detected stack or framework (compared in lower case). A
/// stack entry's reason names the first of its listed names that was detected.
pub fn recommend(report: &SetupReport, catalog: &Catalog) -> Vec<Recommendation> {
    let detected: HashSet<String> = report
        .stacks
        .iter()
        .flat_map(|s| std::iter::once(&s.name).chain(&s.frameworks))
        .map(|x| x.to_lowercase())
        .collect();
    catalog
        .entries
        .iter()
        .filter_map(|e| {
            let (reason, warning) = match &e.when {
                When::Always => ("always".to_owned(), None),
                When::Warn(text) => ("warn".to_owned(), Some(text.clone())),
                When::Stack(list) => {
                    let hit = list
                        .iter()
                        .map(|x| x.to_lowercase())
                        .find(|x| detected.contains(x))?;
                    (format!("stack:{hit}"), None)
                }
            };
            Some(Recommendation {
                name: e.name.clone(),
                description: e.description.clone(),
                install: e.install.clone(),
                reason,
                warning,
            })
        })
        .collect()
}
