//! The plugin catalog (task `setup-catalog`): the shipped `plugins/thrust-board/catalog.toml`
//! parses, each malformed entry is refused with its line, and recommendations for a Rust and a
//! React report match the recorded lists.

use thrust_core::setup::{
    Catalog, CatalogEntry, SetupReport, Stack, When, parse_catalog, recommend,
};

const SHIPPED: &str = include_str!("../../../plugins/thrust-board/catalog.toml");

fn shipped() -> Catalog {
    parse_catalog(SHIPPED).unwrap_or_else(|e| panic!("shipped catalog: {e}"))
}

fn argv(plugin: &str) -> Vec<String> {
    ["claude", "plugin", "install", plugin]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

#[test]
fn shipped_catalog_parses() {
    let catalog = shipped();
    assert!(!catalog.entries.is_empty());
    let mut names = std::collections::HashSet::new();
    for e in &catalog.entries {
        assert!(names.insert(e.name.clone()), "duplicate {}", e.name);
        // Each install names its own plugin and the marketplace it comes from.
        let spec = &e.install[3];
        let (plugin, market) = spec.split_once('@').expect("plugin@marketplace");
        assert_eq!(plugin, e.name);
        assert!(
            ["claude-plugins-official", "thrust-board"].contains(&market),
            "{spec}"
        );
        assert!(e.description.contains(market), "{}: source", e.name);
        if let When::Warn(text) = &e.when {
            assert!(!text.is_empty(), "{}", e.name);
        }
    }
    let fd = catalog
        .entries
        .iter()
        .find(|e| e.name == "frontend-design")
        .expect("frontend-design");
    assert_eq!(
        fd.when,
        When::Stack(
            ["react", "next", "vite", "vue", "svelte"]
                .map(String::from)
                .to_vec()
        )
    );
}

#[test]
fn parses_the_documented_example() {
    let text = r#"# Comments and blank lines are ignored.
[[plugin]]
name = "rust-analyzer-lsp"
description = "Rust language server for go-to-definition and diagnostics"
install = ["claude", "plugin", "install", "rust-analyzer-lsp@claude-plugins-official"]
when = "stack:rust"

[[plugin]]
name = "heavy-thing"
description = "Deep \"reviews\" \\ more"
install = ["claude", "plugin", "install", "heavy-thing@some-marketplace"]
when = "warn"
warn = "Adds several seconds to every session start."
"#;
    let catalog = parse_catalog(text).unwrap();
    assert_eq!(
        catalog.entries,
        vec![
            CatalogEntry {
                name: "rust-analyzer-lsp".into(),
                description: "Rust language server for go-to-definition and diagnostics".into(),
                install: argv("rust-analyzer-lsp@claude-plugins-official"),
                when: When::Stack(vec!["rust".into()]),
            },
            CatalogEntry {
                name: "heavy-thing".into(),
                description: "Deep \"reviews\" \\ more".into(),
                install: argv("heavy-thing@some-marketplace"),
                when: When::Warn("Adds several seconds to every session start.".into()),
            },
        ]
    );
}

#[test]
fn empty_and_comment_only_files_are_empty_catalogs() {
    assert_eq!(parse_catalog("").unwrap(), Catalog::default());
    assert_eq!(
        parse_catalog("# nothing\n\n   # here\r\n").unwrap(),
        Catalog::default()
    );
}

#[test]
fn crlf_keys_in_any_order_and_stack_lists_lower_cased() {
    let text = "[[plugin]]\r\nwhen = \"stack:React, Next\"\r\ninstall = [ \"claude\",\"plugin\" , \"install\", \"x\" ]\r\ndescription = \"d\"\r\nname = \"x\"\r\n";
    let catalog = parse_catalog(text).unwrap();
    assert_eq!(
        catalog.entries[0].when,
        When::Stack(vec!["react".into(), "next".into()])
    );
    assert_eq!(catalog.entries[0].install, argv("x"));
}

const GOOD: &str = r#"name = "x"
description = "d"
install = ["claude", "plugin", "install", "x@m"]
when = "always""#;

/// `GOOD` under a header, with `line` (1-based, counting the header as line 1) replaced.
fn with_line(line: usize, text: &str) -> String {
    let mut lines: Vec<&str> = std::iter::once("[[plugin]]").chain(GOOD.lines()).collect();
    lines[line - 1] = text;
    lines.join("\n")
}

#[track_caller]
fn refused(text: &str, line: usize, needle: &str) {
    let e = parse_catalog(text).expect_err(text);
    assert_eq!(e.line, line, "{text}\n{e}");
    assert!(e.message.contains(needle), "{text}\n{e}");
}

#[test]
fn mcp_entries_approve_repo_servers_for_the_worker_profile() {
    let text = "[[mcp]]\nname = \"db\"\ndescription = \"the repo's database server\"\n\n[[plugin]]\nname = \"x\"\ndescription = \"d\"\ninstall = [\"claude\", \"plugin\", \"install\", \"x\"]\nwhen = \"always\"\n";
    let catalog = parse_catalog(text).unwrap();
    assert_eq!(catalog.entries.len(), 1);
    assert_eq!(
        catalog.mcp,
        vec![thrust_core::setup::McpEntry {
            name: "db".into(),
            description: "the repo's database server".into(),
        }]
    );
    refused(
        "[[mcp]]\nname = \"db\"\nwhen = \"always\"",
        3,
        "not a key of an `[[mcp]]`",
    );
    refused(
        "[[mcp]]\nname = \"db\"",
        1,
        "missing required key `description`",
    );
    refused(
        "[[mcp]]\nname = \"a\"\ndescription = \"d\"\n[[mcp]]\nname = \"a\"\ndescription = \"d\"",
        5,
        "duplicate MCP server name `a`",
    );
    // The shipped catalog approves no repo server unless it lists one.
    let (ok, out) = thrust_core::setup::worker::approved_mcp(
        Some(r#"{"mcpServers": {"db": {"command": "x"}, "other": {"command": "y"}}}"#),
        &catalog,
    );
    assert_eq!(ok.keys().collect::<Vec<_>>(), ["db"]);
    assert_eq!(out, ["other"]);
}

#[test]
fn bad_entries_are_refused_with_their_line() {
    // Unknown, duplicate and malformed keys.
    refused(&with_line(3, "color = \"red\""), 3, "unknown key `color`");
    refused(
        &format!("[[plugin]]\n{GOOD}\nname = \"y\""),
        6,
        "duplicate key `name`",
    );
    refused(&with_line(2, "plugin.name = \"x\""), 2, "bare word");
    refused(&with_line(2, "\"name\" = \"x\""), 2, "bare word");
    refused(&with_line(3, "description"), 3, "key = value");
    // Quoting and escapes.
    refused(&with_line(3, "description = 'd'"), 3, "literal");
    refused(&with_line(3, "description = \"d"), 3, "unterminated");
    refused(&with_line(3, "description = \"a\\nb\""), 3, "bad escape");
    refused(
        &with_line(3, "description = \"a\tb\""),
        3,
        "control character",
    );
    refused(&with_line(3, "description = d"), 3, "double-quoted");
    refused(
        &with_line(3, "description = \"d\" # note"),
        3,
        "trailing comments",
    );
    refused(
        &with_line(3, "description = \"\"\"d\"\"\""),
        3,
        "multi-line",
    );
    refused(&with_line(3, "description = \"\""), 3, "must not be empty");
    refused(
        &with_line(3, "description = [\"d\"]"),
        3,
        "must be a string",
    );
    refused(
        &with_line(4, "install = \"claude plugin install x\""),
        4,
        "array",
    );
    refused(
        &with_line(4, "install = [\"claude\", \"plugin\","),
        4,
        "double-quoted",
    );
    refused(
        &with_line(4, "install = [\"claude\" \"plugin\"]"),
        4,
        "`,` or `]`",
    );
    refused(
        &with_line(4, "install = [\"claude\", 1]"),
        4,
        "double-quoted",
    );
    refused(
        &with_line(4, "install = [\"claude\", \"plugin\", \"install\", \"x\",]"),
        4,
        "double-quoted",
    );
    // Install argv rules.
    refused(
        &with_line(4, "install = [\"npm\", \"install\", \"x\"]"),
        4,
        "must start with",
    );
    refused(
        &with_line(4, "install = [\"claude\", \"plugin\", \"add\", \"x\"]"),
        4,
        "must start with",
    );
    refused(
        &with_line(4, "install = [\"claude\", \"plugin\", \"install\"]"),
        4,
        "exactly one plugin",
    );
    refused(
        &with_line(
            4,
            "install = [\"claude\", \"plugin\", \"install\", \"x\", \"y\"]",
        ),
        4,
        "exactly one plugin",
    );
    for bad in [
        "x;rm", "x && y", "x|y", "$(x)", "`x`", "x>y", "--scope", "x y", "x'", "x%PATH%", "x^", "",
    ] {
        let line = format!("install = [\"claude\", \"plugin\", \"install\", \"{bad}\"]");
        refused(&with_line(4, &line), 4, "safe set");
    }
    for bad in ["x@", "x@@m", "x@m@n", "x.@m"] {
        let line = format!("install = [\"claude\", \"plugin\", \"install\", \"{bad}\"]");
        let e = parse_catalog(&with_line(4, &line)).expect_err(bad);
        if bad == "x.@m" {
            // A name may contain `.`: this one parses the argv but names plugin `x.`.
            assert_eq!(e.line, 4, "{e}");
            assert!(e.message.contains("names plugin `x.`"), "{e}");
        } else {
            assert_eq!(e.line, 4, "{bad}: {e}");
            assert!(e.message.contains("<plugin>@<marketplace>"), "{bad}: {e}");
        }
    }
    refused(
        &with_line(
            4,
            "install = [\"claude\", \"plugin\", \"install\", \"other@m\"]",
        ),
        4,
        "names plugin `other` but the entry is `x`",
    );
    // Name and when.
    refused(&with_line(2, "name = \"x y\""), 2, "`name` must be");
    refused(&with_line(2, "name = \"\""), 2, "`name` must be");
    refused(&with_line(5, "when = \"sometimes\""), 5, "`when` must be");
    refused(&with_line(5, "when = \"stack:\""), 5, "`when` must be");
    refused(&with_line(5, "when = \"stack:rust,\""), 5, "`when` must be");
    refused(&with_line(5, "when = \"Always\""), 5, "`when` must be");
    // warn only with when = "warn", and required there (at the header).
    refused(&format!("[[plugin]]\n{GOOD}\nwarn = \"w\""), 6, "only with");
    refused(
        &format!("\n[[plugin]]\n{}", GOOD.replace("\"always\"", "\"warn\"")),
        2,
        "missing required key `warn`",
    );
    refused(&with_line(5, "warn = \"\""), 5, "must not be empty");
    // Missing required keys are reported at the entry's header.
    for (i, key) in ["name", "description", "install", "when"]
        .iter()
        .enumerate()
    {
        let text = format!("# c\n[[plugin]]\n{}", {
            let mut l: Vec<&str> = GOOD.lines().collect();
            l.remove(i);
            l.join("\n")
        });
        refused(&text, 2, &format!("missing required key `{key}`"));
    }
    // Structure: pairs before a header, other headers.
    refused(&format!("# c\n{GOOD}"), 2, "before the first `[[plugin]]`");
    refused("[plugin]\nname = \"x\"", 1, "only `[[plugin]]` headers");
    refused("[[plugins]]", 1, "only `[[plugin]]` headers");
    // Duplicate plugin names, at the second entry's name line.
    refused(
        &format!("[[plugin]]\n{GOOD}\n\n[[plugin]]\n{GOOD}"),
        8,
        "duplicate plugin name `x`",
    );
}

fn stack(name: &str, manager: &str, frameworks: &[&str]) -> Stack {
    Stack {
        name: name.into(),
        root: String::new(),
        manager: Some(manager.into()),
        frameworks: frameworks.iter().map(|f| f.to_string()).collect(),
    }
}

fn summary(report: &SetupReport) -> Vec<(String, String, Option<String>)> {
    recommend(report, &shipped())
        .into_iter()
        .map(|r| {
            let catalog = shipped();
            let entry = catalog.entries.iter().find(|e| e.name == r.name).unwrap();
            assert_eq!(r.install, entry.install);
            assert_eq!(r.description, entry.description);
            (r.name, r.reason, r.warning.map(|_| "warning".to_owned()))
        })
        .collect()
}

fn recorded(rows: &[(&str, &str, bool)]) -> Vec<(String, String, Option<String>)> {
    rows.iter()
        .map(|(n, r, w)| (n.to_string(), r.to_string(), w.then(|| "warning".into())))
        .collect()
}

const COMMON_HEAD: [(&str, &str, bool); 5] = [
    ("thrust-board-ui", "always", false),
    ("superpowers", "always", false),
    ("pr-review-toolkit", "always", false),
    ("code-simplifier", "always", false),
    ("claude-md-management", "always", false),
];
const COMMON_TAIL: [(&str, &str, bool); 3] = [
    ("security-guidance", "warn", true),
    ("feature-dev", "warn", true),
    ("ralph-loop", "warn", true),
];

#[test]
fn recommend_for_a_rust_repo_matches_the_recorded_list() {
    let report = SetupReport {
        stacks: vec![stack("rust", "cargo", &[])],
        verify: Some(vec!["cargo".into(), "xtask".into(), "ci".into()]),
        ..SetupReport::default()
    };
    let mut want = COMMON_HEAD.to_vec();
    want.push(("rust-analyzer-lsp", "stack:rust", false));
    want.extend(COMMON_TAIL);
    assert_eq!(summary(&report), recorded(&want));
}

#[test]
fn recommend_for_a_react_repo_matches_the_recorded_list() {
    let report = SetupReport {
        stacks: vec![stack("node", "pnpm", &["react", "vite"])],
        ..SetupReport::default()
    };
    let mut want = COMMON_HEAD.to_vec();
    want.push(("frontend-design", "stack:react", false));
    want.push(("typescript-lsp", "stack:node", false));
    want.extend(COMMON_TAIL);
    assert_eq!(summary(&report), recorded(&want));
}

#[test]
fn recommend_keeps_catalog_order_and_sets_reason_and_warning() {
    let text = r#"
[[plugin]]
name = "w"
description = "d"
install = ["claude", "plugin", "install", "w@m"]
when = "warn"
warn = "careful"

[[plugin]]
name = "s"
description = "d"
install = ["claude", "plugin", "install", "s@m"]
when = "stack:vue,next"

[[plugin]]
name = "a"
description = "d"
install = ["claude", "plugin", "install", "a@m"]
when = "always"
"#;
    let catalog = parse_catalog(text).unwrap();
    let none = recommend(&SetupReport::default(), &catalog);
    assert_eq!(
        none.iter()
            .map(|r| (r.name.as_str(), r.reason.as_str(), r.warning.as_deref()))
            .collect::<Vec<_>>(),
        vec![("w", "warn", Some("careful")), ("a", "always", None)]
    );
    // Frameworks match in lower case; the reason names the first listed name detected.
    let report = SetupReport {
        stacks: vec![
            stack("python", "uv", &[]),
            stack("node", "npm", &["Next", "VUE"]),
        ],
        ..SetupReport::default()
    };
    let got = recommend(&report, &catalog);
    assert_eq!(
        got.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
        ["w", "s", "a"]
    );
    assert_eq!(got[1].reason, "stack:vue");
    assert_eq!(got[1].warning, None);
    assert_eq!(got[1].install, argv("s@m"));
}
