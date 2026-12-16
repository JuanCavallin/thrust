//! `detect` against fake repos under `tests/fixtures/setup/<name>/`, each with its recorded report
//! in `tests/fixtures/setup/<name>.json`, plus in-memory listings for the edge cases.
//!
//! Workers may not write `CLAUDE.md` or `.claude/` files, so fixtures keep Claude assets under
//! placeholder names the listing builder maps: a leading `dot-claude/` is listed as `.claude/`
//! and a root `claude-md` as `CLAUDE.md`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use thrust_core::setup::{
    CONTENT_CAP, ClaudeAssets, MAX_CONTENT_FILES, RepoListing, SetupReport, Stack, detect,
};

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/setup")
}

/// The path a fixture file is listed under.
fn listed(rel: &str) -> String {
    if rel == "claude-md" {
        return "CLAUDE.md".to_owned();
    }
    match rel.strip_prefix("dot-claude/") {
        Some(rest) => format!(".claude/{rest}"),
        None => rel.to_owned(),
    }
}

fn walk(base: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    for entry in fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let path = entry.unwrap().path();
        if path.is_dir() {
            walk(base, &path, out);
        } else {
            let rel = path.strip_prefix(base).unwrap();
            let rel: Vec<String> = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            out.push((listed(&rel.join("/")), path));
        }
    }
}

/// A listing as the service builds it: every path, and the content of the wanted files up to
/// the caps.
fn listing_of(dir: &Path) -> RepoListing {
    let mut files = Vec::new();
    walk(dir, dir, &mut files);
    files.sort();
    let mut contents = BTreeMap::new();
    for (rel, path) in &files {
        if contents.len() >= MAX_CONTENT_FILES || !RepoListing::wants(rel) {
            continue;
        }
        let bytes = fs::read(path).unwrap();
        if bytes.len() > CONTENT_CAP {
            continue;
        }
        if let Ok(text) = String::from_utf8(bytes) {
            contents.insert(rel.clone(), text);
        }
    }
    RepoListing {
        paths: files.into_iter().map(|(rel, _)| rel).collect(),
        contents,
    }
}

fn check(name: &str) {
    let report = detect(&listing_of(&fixtures().join(name)));
    let path = fixtures().join(format!("{name}.json"));
    let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let expected: SetupReport = serde_json::from_str(&text).unwrap();
    assert_eq!(
        report,
        expected,
        "{name}: got {}",
        serde_json::to_string_pretty(&report).unwrap()
    );
}

#[test]
fn rust_workspace_with_xtask() {
    check("rust");
}

#[test]
fn node_pnpm_workspace() {
    check("node-pnpm");
}

#[test]
fn python_uv_project() {
    check("python");
}

#[test]
fn go_module() {
    check("go");
}

#[test]
fn mixed_repo_warns_about_its_ambiguities() {
    check("mixed");
}

/// An in-memory listing: `(path, content)`; `None` lists the path without content.
fn mem(files: &[(&str, Option<&str>)]) -> RepoListing {
    let mut paths: Vec<String> = files.iter().map(|(p, _)| (*p).to_owned()).collect();
    paths.sort();
    RepoListing {
        paths,
        contents: files
            .iter()
            .filter_map(|(p, c)| c.map(|c| ((*p).to_owned(), c.to_owned())))
            .collect(),
    }
}

fn stack(name: &str, root: &str, manager: Option<&str>, frameworks: &[&str]) -> Stack {
    Stack {
        name: name.into(),
        root: root.into(),
        manager: manager.map(Into::into),
        frameworks: frameworks.iter().map(|f| (*f).to_owned()).collect(),
    }
}

fn argv(parts: &[&str]) -> Option<Vec<String>> {
    Some(parts.iter().map(|s| (*s).to_owned()).collect())
}

#[test]
fn an_empty_listing_reports_nothing() {
    assert_eq!(detect(&RepoListing::default()), SetupReport::default());
}

#[test]
fn names_from_the_repo_lose_control_characters_and_are_bounded() {
    let long = "a".repeat(200);
    let agent = ".claude/agents/bad\u{1b}[31mname.md".to_owned();
    let skill = format!(".claude/skills/{long}/SKILL.md");
    let mcp = r#"{"mcpServers": {"db\nrm -rf": {}, "": {}, "ok": {}}}"#;
    let r = detect(&mem(&[
        (&agent, None),
        (".claude/agents/.md", None),
        (&skill, None),
        (".mcp.json", Some(mcp)),
    ]));
    assert_eq!(
        r.claude,
        ClaudeAssets {
            agents: vec!["bad[31mname".into()],
            skills: vec!["a".repeat(64)],
            mcp_servers: vec!["dbrm -rf".into(), "ok".into()],
            claude_md: false,
        }
    );
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
}

#[test]
fn unread_and_unparseable_manifests_still_count_as_stacks_with_a_warning() {
    let r = detect(&mem(&[
        ("Cargo.toml", None),
        ("api/pyproject.toml", Some("[project\nname = \"x\"\n")),
        (
            "cfg/pyproject.toml",
            Some("[project]\ndependencies = [\n  \"a\",\n"),
        ),
        (".mcp.json", None),
    ]));
    assert_eq!(
        r.stacks,
        vec![
            stack("rust", "", Some("cargo"), &[]),
            stack("python", "api", Some("pip"), &[]),
            stack("python", "cfg", Some("pip"), &[]),
        ]
    );
    assert_eq!(r.verify, argv(&["cargo", "test", "--workspace"]));
    assert_eq!(
        r.warnings,
        vec![
            "Cargo.toml: not read (over 64 KiB, not UTF-8 or past the first 200 files)",
            "api/pyproject.toml: could not parse (line 1: bad table header)",
            "cfg/pyproject.toml: could not parse (line 2: unterminated value)",
            ".mcp.json: not read (over 64 KiB, not UTF-8 or past the first 200 files)",
        ]
    );
}

#[test]
fn an_xtask_crate_without_an_alias_falls_back_to_cargo_test() {
    let ws = "[workspace]\nmembers = [\"xtask\"]\n";
    let pkg = "[package]\nname = \"xtask\"\n";
    let r = detect(&mem(&[
        ("Cargo.toml", Some(ws)),
        ("xtask/Cargo.toml", Some(pkg)),
        (".cargo/config.toml", Some("[build]\njobs = 2\n")),
    ]));
    assert_eq!(r.stacks, vec![stack("rust", "", Some("cargo"), &[])]);
    assert_eq!(r.verify, argv(&["cargo", "test", "--workspace"]));
    assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
    assert!(r.warnings[0].contains("no `xtask` alias"));

    // A config listed without content gets the benefit of the doubt.
    let r = detect(&mem(&[
        ("Cargo.toml", Some(ws)),
        ("xtask/Cargo.toml", Some(pkg)),
        (".cargo/config", None),
    ]));
    assert_eq!(r.verify, argv(&["cargo", "xtask", "ci"]));
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
}

#[test]
fn nested_stacks_name_their_directory_in_the_verify_argv() {
    let pkg = r#"{"scripts": {"test": "jest"}}"#;
    for (lock, want) in [
        (None, vec!["npm", "--prefix", "app", "test"]),
        (
            Some("app/pnpm-lock.yaml"),
            vec!["pnpm", "--dir", "app", "test"],
        ),
        (Some("app/yarn.lock"), vec!["yarn", "--cwd", "app", "test"]),
        (
            Some("app/bun.lockb"),
            vec!["bun", "--cwd", "app", "run", "test"],
        ),
    ] {
        let mut files = vec![("app/package.json", Some(pkg))];
        files.extend(lock.map(|l| (l, None)));
        let r = detect(&mem(&files));
        assert_eq!(r.verify, argv(&want), "{lock:?}");
    }

    let poetry = "[tool.poetry.dependencies]\npython = \"^3.11\"\nDjango = \"^5\"\n\n\
                  [tool.poetry.group.dev.dependencies]\npytest = \"*\"\n";
    let r = detect(&mem(&[("api/pyproject.toml", Some(poetry))]));
    assert_eq!(
        r.stacks,
        vec![stack("python", "api", Some("poetry"), &["django"])]
    );
    assert_eq!(
        r.verify,
        argv(&["poetry", "--directory", "api", "run", "pytest"])
    );

    let r = detect(&mem(&[("-x/go.mod", Some("module m\n"))]));
    assert_eq!(r.verify, argv(&["go", "-C", "./-x", "test", "./..."]));

    let r = detect(&mem(&[(
        "core/Cargo.toml",
        Some("[package]\nname = \"c\"\n"),
    )]));
    assert_eq!(
        r.verify,
        argv(&[
            "cargo",
            "test",
            "--manifest-path",
            "core/Cargo.toml",
            "--workspace"
        ])
    );
}

#[test]
fn workspaces_merge_their_members_and_nested_roots_stay_apart() {
    let gin = "module b\n\nrequire github.com/gin-gonic/gin v1.10.0\n";
    let r = detect(&mem(&[
        ("go.work", None),
        ("a/go.mod", Some("module a\n")),
        ("b/go.mod", Some(gin)),
    ]));
    assert_eq!(r.stacks, vec![stack("go", "", Some("go"), &["gin"])]);
    assert_eq!(r.verify, argv(&["go", "test", "./..."]));

    let root = "[project]\nname = \"r\"\n\n[tool.uv.workspace]\nmembers = [\"packages/*\"]\n";
    let member = "[project]\ndependencies = [\"flask\"]\n";
    // Membership is by ancestry: anything below a workspace root joins it.
    let r = detect(&mem(&[
        ("svc/pyproject.toml", Some(root)),
        ("svc/packages/web/pyproject.toml", Some(member)),
        ("svc/packages/web/tests/conftest.py", None),
        ("svc/scripts/requirements.txt", Some("httpx\n")),
        ("tools/requirements.txt", Some("django\n")),
    ]));
    assert_eq!(
        r.stacks,
        vec![
            stack("python", "svc", Some("uv"), &["flask"]),
            stack("python", "tools", Some("pip"), &["django"]),
        ]
    );
    assert_eq!(
        r.verify,
        argv(&["uv", "run", "--directory", "svc", "pytest"])
    );
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
}

#[test]
fn dependency_and_fixture_directories_are_not_stacks() {
    let r = detect(&mem(&[
        ("node_modules/react/package.json", Some("{}")),
        ("vendor/x/go.mod", Some("module x\n")),
        ("tests/fixtures/a/Cargo.toml", Some("[package]\n")),
        (".github/actions/x/package.json", Some("{}")),
    ]));
    assert_eq!(r, SetupReport::default());
}

#[test]
fn npm_placeholder_test_script_is_not_a_verify_command() {
    let pkg = r#"{"scripts": {"test": "echo \"Error: no test specified\" && exit 1"}}"#;
    let r = detect(&mem(&[
        ("package.json", Some(pkg)),
        ("package-lock.json", None),
    ]));
    assert_eq!(r.stacks, vec![stack("node", "", Some("npm"), &[])]);
    assert_eq!(r.verify, None);
}
