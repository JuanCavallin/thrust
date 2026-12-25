//! `thrust setup` through the binary, in a fixture repo built at runtime: `--json` reports and
//! writes nothing (no file, no DB); `--write` writes the settings and the architecture summary,
//! leaves identical files alone and refuses an edited one without `--force`.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

const SETTINGS: &str = ".thrust/settings.json";
const ARCH: &str = ".thrust/architecture.md";
const STRUCTURE: &str = ".thrust/structure.json";
const WORKER_MCP: &str = ".thrust/worker/mcp.json";
const WORKER_MD: &str = ".thrust/worker/CLAUDE.md";
const WORKER_PLUGIN: &str = ".thrust/worker/plugin-dir.json";

struct Fixture {
    repo: tempfile::TempDir,
    /// Holds the DB path that must never appear.
    scratch: tempfile::TempDir,
}

impl Fixture {
    fn db(&self) -> PathBuf {
        self.scratch.path().join("nested").join("board.sqlite")
    }

    fn path(&self) -> &Path {
        self.repo.path()
    }

    fn setup(&self, args: &[&str]) -> (i32, String, String) {
        setup_in(self.path(), &self.db(), args)
    }
}

fn setup_in(cwd: &Path, db: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .arg("setup")
        .args(args)
        .current_dir(cwd)
        .env("THRUST_BOARD_DB", db)
        // Never run the person's own claude CLI.
        .env("THRUST_CLAUDE_BIN", cwd.join("no-claude-here"))
        .env_remove("THRUST_ASCII")
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn git(cwd: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .status()
        .unwrap()
        .success();
    assert!(ok, "git {args:?}");
}

fn put(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// A committed Cargo workspace with one member, an agent and a skill (created here, at test
/// runtime).
fn fixture() -> Fixture {
    let repo = tempfile::tempdir().unwrap();
    let r = repo.path();
    git(r, &["init", "-q", "-b", "main"]);
    put(
        r,
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/core\"]\nresolver = \"2\"\n",
    );
    put(
        r,
        "crates/core/Cargo.toml",
        "[package]\nname = \"core\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    put(
        r,
        "crates/core/src/lib.rs",
        "pub fn add(a: u32, b: u32) -> u32 {\n    a + b\n}\n",
    );
    put(
        r,
        ".claude/agents/reviewer.md",
        "---\nname: reviewer\n---\n",
    );
    put(
        r,
        ".claude/skills/self-test/SKILL.md",
        "---\nname: self-test\ndescription: d\n---\n",
    );
    put(r, "CLAUDE.md", "# fixture\n");
    git(r, &["add", "-A"]);
    git(r, &["commit", "-q", "-m", "init"]);
    Fixture {
        repo,
        scratch: tempfile::tempdir().unwrap(),
    }
}

/// Every file under `root` except `.git`, sorted, with its content.
fn snapshot(root: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            if e.file_name() == ".git" {
                continue;
            }
            let p = e.path();
            if e.file_type().unwrap().is_dir() {
                dirs.push(p);
            } else {
                let rel = p.strip_prefix(root).unwrap().display().to_string();
                out.push((rel, std::fs::read(&p).unwrap()));
            }
        }
    }
    out.sort();
    out
}

fn json(out: &str) -> Value {
    assert_eq!(out.lines().count(), 1, "--json prints one line: {out}");
    serde_json::from_str(out).unwrap()
}

#[test]
fn json_writes_nothing() {
    let f = fixture();
    let before = snapshot(f.path());

    let (code, out, err) = f.setup(&["--json"]);
    assert_eq!(code, 0, "{err}");
    let v = json(&out);
    let report = &v["report"];
    assert_eq!(report["stacks"][0]["name"], "rust", "{v}");
    assert_eq!(report["stacks"][0]["manager"], "cargo");
    assert_eq!(report["claude"]["agents"], serde_json::json!(["reviewer"]));
    assert_eq!(report["claude"]["skills"], serde_json::json!(["self-test"]));
    assert_eq!(report["claude"]["claudeMd"], true);
    assert!(report["tools"]["git"].is_string(), "{v}");
    assert!(report["tools"].get("claude").is_none(), "no claude binary");
    let arch = &report["architecture"];
    assert!(arch["files"].as_u64().unwrap() >= 1, "{v}");
    assert!(arch["modules"].is_array());
    // Recommendations carry the install argv only (D1); a rust repo gets a rust entry.
    let recs = v["recommendations"].as_array().unwrap();
    assert!(!recs.is_empty());
    for r in recs {
        let install: Vec<&str> = r["install"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap())
            .collect();
        assert_eq!(&install[..3], ["claude", "plugin", "install"], "{r}");
    }
    assert!(recs.iter().any(|r| r["reason"] == "stack:rust"), "{recs:?}");
    assert_eq!(v["intake"].as_array().unwrap().len(), 3);
    assert_eq!(v["settings"]["version"], 1);
    assert_eq!(v["settings"]["mode"], "worktree");
    assert!(v.get("written").is_none(), "{v}");

    // --no-intake drops the questions; answers show in the rendered settings.
    let (code, out, err) = f.setup(&["--json", "--no-intake", "--mode", "shared"]);
    assert_eq!(code, 0, "{err}");
    let v = json(&out);
    assert_eq!(v["intake"], serde_json::json!([]));
    assert_eq!(v["settings"]["mode"], "shared");

    // The text form: repo-derived names only inside the untrusted block.
    let (code, text, err) = f.setup(&[]);
    assert_eq!(code, 0, "{err}");
    let start = text.find("<untrusted-board-content>").expect(&text);
    let end = text.find("</untrusted-board-content>").expect(&text);
    let block = &text[start..end];
    assert!(block.contains("agent: reviewer"), "{text}");
    assert!(!text[..start].contains("reviewer") && !text[end..].contains("reviewer"));
    assert!(text.contains("nothing written"), "{text}");

    assert_eq!(
        snapshot(f.path()),
        before,
        "setup without --write wrote a file"
    );
    assert!(!f.db().exists(), "setup must never create the DB");
    assert!(!f.db().parent().unwrap().exists());
}

#[test]
fn json_outside_git_walks_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), "package.json", "{\"name\":\"x\"}\n");
    put(
        dir.path(),
        "node_modules/y/package.json",
        "{\"name\":\"y\"}\n",
    );
    let db = dir.path().join("db").join("board.sqlite");
    let before = snapshot(dir.path());
    let (code, out, err) = setup_in(dir.path(), &db, &["--json"]);
    assert_eq!(code, 0, "{err}");
    let v = json(&out);
    let stacks = v["report"]["stacks"].as_array().unwrap();
    assert_eq!(stacks.len(), 1, "node_modules is skipped: {v}");
    assert_eq!(stacks[0]["name"], "node");
    assert!(v["report"]["architecture"].is_null());
    assert!(
        v["report"]["warnings"]
            .to_string()
            .contains("not a git repository")
    );
    assert_eq!(snapshot(dir.path()), before);
    assert!(!db.exists());
}

#[test]
fn write_refuses_edits() {
    let f = fixture();
    let root = f.path();

    let (code, out, err) = f.setup(&["--write", "--no-intake", "--json"]);
    assert_eq!(code, 0, "{err}");
    let v = json(&out);
    assert_eq!(
        v["written"],
        serde_json::json!([
            {"path": SETTINGS, "action": "created"},
            {"path": ARCH, "action": "created"},
            {"path": STRUCTURE, "action": "created"},
            {"path": WORKER_MCP, "action": "created"},
            {"path": WORKER_MD, "action": "created"},
            {"path": WORKER_PLUGIN, "action": "created"}
        ])
    );
    let settings = std::fs::read_to_string(root.join(SETTINGS)).unwrap();
    assert!(
        settings.ends_with("}\n") && !settings.contains('\r'),
        "{settings:?}"
    );
    let s: Value = serde_json::from_str(&settings).unwrap();
    assert_eq!(s, v["settings"]);
    assert_eq!(s["verify"][0], "cargo", "{s}");
    let arch = std::fs::read_to_string(root.join(ARCH)).unwrap();
    assert!(arch.starts_with("# Architecture\n"), "{arch}");
    assert!(arch.contains("<untrusted-board-content>\n"), "{arch}");
    assert!(arch.ends_with("</untrusted-board-content>\n"), "{arch}");
    assert!(!f.db().exists());

    // An identical re-run changes nothing.
    let written = snapshot(root);
    let (code, out, err) = f.setup(&["--write", "--no-intake", "--json"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        json(&out)["written"],
        serde_json::json!([
            {"path": SETTINGS, "action": "unchanged"},
            {"path": ARCH, "action": "unchanged"},
            {"path": WORKER_MCP, "action": "unchanged"},
            {"path": WORKER_MD, "action": "unchanged"},
            {"path": WORKER_PLUGIN, "action": "unchanged"}
        ])
    );
    assert_eq!(snapshot(root), written, "an identical re-run wrote a file");

    // New answers over setup's own file: replaced without --force, and kept by the next run.
    let (code, out, err) = f.setup(&["--write", "--mode", "shared", "--json"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(json(&out)["written"][0]["action"], "updated");
    let (code, out, _) = f.setup(&["--write", "--json"]);
    assert_eq!(code, 0);
    let v = json(&out);
    assert_eq!(v["written"][0]["action"], "unchanged");
    assert_eq!(v["settings"]["mode"], "shared");

    // A person's edit is refused, naming the file, and left as it is.
    let mut edit: Value = serde_json::from_str(&settings).unwrap();
    edit["verify"][0] = "mine".into();
    edit["rails"]["timeout"] = "2h".into();
    let edited = edit.to_string();
    std::fs::write(root.join(SETTINGS), &edited).unwrap();
    let (code, out, err) = f.setup(&["--write"]);
    assert_eq!(code, 1, "{out} {err}");
    assert!(err.contains("CONFLICT"), "{err}");
    assert!(err.contains(SETTINGS) && err.contains("--force"), "{err}");
    assert!(!err.contains(ARCH), "{err}");
    assert_eq!(
        std::fs::read_to_string(root.join(SETTINGS)).unwrap(),
        edited
    );

    // --force replaces what setup works out itself and keeps the choices only a person makes.
    let (code, out, err) = f.setup(&["--write", "--force", "--json"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(json(&out)["written"][0]["action"], "overwritten");
    let s: Value =
        serde_json::from_str(&std::fs::read_to_string(root.join(SETTINGS)).unwrap()).unwrap();
    assert_eq!(s["verify"][0], "cargo");
    assert_eq!(s["rails"]["timeout"], "2h");

    // --skills over the fixture's hand-written self-test skill: refused like any edited file,
    // and nothing changes (tests/cli_setup_skills.rs covers the skills themselves).
    let before = snapshot(root);
    let (code, _, err) = f.setup(&["--write", "--skills"]);
    assert_eq!(code, 1, "{err}");
    assert!(
        err.contains("CONFLICT") && err.contains(".claude/skills/self-test/SKILL.md"),
        "{err}"
    );
    assert_eq!(snapshot(root), before);
    assert!(!f.db().exists());
}

#[test]
fn write_puts_the_worker_profile_and_keeps_edited_profile_files() {
    let f = fixture();
    let root = f.path();
    // A repo MCP server the shipped catalog does not approve, and a worker CLAUDE.md the person
    // wrote before setup ever ran.
    put(
        root,
        ".mcp.json",
        r#"{"mcpServers": {"db": {"command": "db-mcp", "env": {"ANTHROPIC_API_KEY": "k"}}}}"#,
    );
    put(root, WORKER_MD, "# my own worker notes\n");

    let (code, out, err) = f.setup(&["--write", "--no-intake", "--json"]);
    assert_eq!(code, 0, "{out} {err}");
    let v = json(&out);
    let action = |path: &str| {
        v["written"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["path"] == path)
            .map(|w| w["action"].as_str().unwrap().to_owned())
    };
    assert_eq!(action(WORKER_MCP).as_deref(), Some("created"));
    assert_eq!(action(WORKER_PLUGIN).as_deref(), Some("created"));
    assert_eq!(action(WORKER_MD).as_deref(), Some("kept"));
    assert_eq!(
        std::fs::read_to_string(root.join(WORKER_MD)).unwrap(),
        "# my own worker notes\n",
        "a person's file is never overwritten"
    );
    // The planner sees what workers get: the repo server is reported as left out.
    assert_eq!(v["workerProfile"]["mcpServers"], serde_json::json!([]));
    assert_eq!(v["workerProfile"]["leftOut"], serde_json::json!(["db"]));

    let mcp: Value =
        serde_json::from_str(&std::fs::read_to_string(root.join(WORKER_MCP)).unwrap()).unwrap();
    let servers = mcp["mcpServers"].as_object().unwrap();
    assert_eq!(servers.keys().collect::<Vec<_>>(), ["thrust"], "{mcp}");
    assert_eq!(servers["thrust"]["args"], serde_json::json!(["mcp"]));
    let mcp_text = std::fs::read_to_string(root.join(WORKER_MCP)).unwrap();
    assert!(!mcp_text.contains("ANTHROPIC"), "{mcp_text}");
    let plugin: Value =
        serde_json::from_str(&std::fs::read_to_string(root.join(WORKER_PLUGIN)).unwrap()).unwrap();
    assert_eq!(plugin["version"], 1);

    // An edit to setup's own profile file is kept too, with no error, and survives re-runs.
    let edited = format!("{mcp_text}\n");
    std::fs::write(root.join(WORKER_MCP), &edited).unwrap();
    let (code, out, err) = f.setup(&["--write", "--json"]);
    assert_eq!(code, 0, "{out} {err}");
    assert!(
        out.contains(r#"{"path":".thrust/worker/mcp.json","action":"kept"}"#),
        "{out}"
    );
    assert_eq!(
        std::fs::read_to_string(root.join(WORKER_MCP)).unwrap(),
        edited
    );

    // The text form names the profile and keeps repo names inside the untrusted block.
    let (code, text, err) = f.setup(&["--no-intake"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        text.contains("worker profile: 0 repo MCP server(s)"),
        "{text}"
    );
    let start = text.find("<untrusted-board-content>").unwrap();
    let end = text.find("</untrusted-board-content>").unwrap();
    assert!(
        text[start..end].contains("left out (not in the catalog): db"),
        "{text}"
    );
    assert!(!text[end..].contains("db-mcp"));
    assert!(!f.db().exists());
}

#[test]
fn map_arch_write_records_the_lock_so_setup_does_not_refuse() {
    let f = fixture();
    let root = f.path();
    let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(["map", "arch", "--write", "--json"])
        .current_dir(root)
        .env("THRUST_BOARD_DB", f.scratch.path().join("map.sqlite"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(root.join(ARCH).is_file());
    let lock = std::fs::read_to_string(root.join(".thrust/setup.lock")).unwrap();
    assert!(lock.contains(ARCH), "{lock}");

    // setup --write replaces map's output as its own, without --force.
    let (code, out, err) = f.setup(&["--write", "--no-intake", "--json"]);
    assert_eq!(code, 0, "{out} {err}");
    assert_eq!(json(&out)["written"][1]["action"], "updated");
}

#[test]
fn write_creates_a_starter_structure_file() {
    let f = fixture();
    let path = f.path().join(STRUCTURE);
    let (code, out, err) = f.setup(&["--write", "--no-intake"]);
    assert_eq!(code, 0, "{out} {err}");
    assert!(out.contains(".thrust/structure.json: created"), "{out}");
    let commit = "Commit .thrust/structure.json to the target branch";
    assert!(out.contains(commit), "{out}");
    let starter = thrust_core::structure::starter();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), starter);

    // A re-run over the untouched starter neither lists nor refuses it, forced or not.
    for args in [
        &["--write", "--json"][..],
        &["--write", "--force", "--json"],
    ] {
        let (code, out, err) = f.setup(args);
        assert_eq!(code, 0, "{out} {err}");
        assert!(!out.contains(STRUCTURE), "{out}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), starter);
    }
    let (code, out, err) = f.setup(&["--write", "--no-intake"]);
    assert_eq!(code, 0, "{out} {err}");
    assert!(!out.contains(commit), "{out}");
}

#[test]
fn write_never_touches_an_existing_structure_file() {
    // Setup's own starter, edited; then a file setup never wrote and cannot parse.
    for written_by_setup in [true, false] {
        let f = fixture();
        if written_by_setup {
            let (code, out, err) = f.setup(&["--write"]);
            assert_eq!(code, 0, "{out} {err}");
        }
        let mine = "{ not json\n";
        put(f.path(), STRUCTURE, mine);
        for args in [&["--write"][..], &["--write", "--force"]] {
            let (code, out, err) = f.setup(args);
            assert_eq!(code, 0, "{out} {err}");
            assert!(!out.contains(STRUCTURE), "{out}");
            let text = std::fs::read_to_string(f.path().join(STRUCTURE)).unwrap();
            assert_eq!(text, mine);
        }
    }
}

#[test]
fn write_leaves_a_dangling_structure_link() {
    let f = fixture();
    let link = f.path().join(STRUCTURE);
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink("missing.json", &link);
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_file("missing.json", &link);
    // Windows without developer mode cannot create links.
    if made.is_err() {
        return;
    }
    let (code, out, err) = f.setup(&["--write", "--force"]);
    assert_eq!(code, 0, "{out} {err}");
    assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
    assert!(!link.exists());
}
