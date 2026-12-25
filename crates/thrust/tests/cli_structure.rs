//! The structure check over real repositories: two commits judged against a guide.

mod gitrepo;

use std::path::Path;

use gitrepo::{Repo, commit_all, git, write};
use thrust_board::service::structure::{base_of, check_revs, head_with_changes, load, load_at};
use thrust_core::structure::{Finding, Guide, Rule, STRUCTURE_FILE};
use thrust_git::Git;

fn guide() -> Guide {
    Guide::parse(
        r#"{"version":1,"mode":"block","limits":{"fileLines":800},
        "areas":[{"path":"src/service/**","mayNotImport":["src/cli/**"]},{"path":"src/**"}]}"#,
    )
    .unwrap()
}

fn lines(prefix: &str, n: usize) -> String {
    (0..n)
        .map(|i| format!("pub const {prefix}{i}: u32 = 0;\n"))
        .collect()
}

fn check(root: &Path, base: &str, head: &str) -> Vec<Finding> {
    check_revs(&Git::new(root), &guide(), base, head).unwrap()
}

fn found(findings: &[Finding]) -> Vec<(Rule, &str)> {
    findings.iter().map(|f| (f.rule, f.path.as_str())).collect()
}

/// A repo whose base commit holds `files`.
fn repo(files: &[(&str, String)]) -> (Repo, String) {
    let repo = Repo::new();
    for (path, text) in files {
        write(&repo.root, path, text);
    }
    git(&repo.root, &["add", "-A"]);
    git(&repo.root, &["commit", "-q", "--allow-empty", "-m", "base"]);
    let base = repo.sha("HEAD");
    (repo, base)
}

#[test]
fn a_grown_file_fails_and_a_shrunk_one_passes() {
    let (repo, base) = repo(&[("src/a.rs", lines("A", 850))]);
    write(&repo.root, "src/a.rs", &lines("A", 851));
    let grown = commit_all(&repo.root, "grow");
    let out = check(&repo.root, &base, &grown);
    assert_eq!(found(&out), [(Rule::FileTooLarge, "src/a.rs")]);
    assert_eq!((out[0].actual, out[0].base), (851, Some(850)));

    write(&repo.root, "src/a.rs", &lines("A", 820));
    let shrunk = commit_all(&repo.root, "shrink");
    assert_eq!(check(&repo.root, &grown, &shrunk), []);
}

#[test]
fn a_rename_compares_with_the_old_path() {
    let (repo, base) = repo(&[("src/a.rs", lines("A", 900))]);
    git(&repo.root, &["mv", "src/a.rs", "src/b.rs"]);
    let head = commit_all(&repo.root, "move");
    assert_eq!(check(&repo.root, &base, &head), []);
}

#[test]
fn a_renamed_files_old_imports_resolve_against_the_base_tree() {
    let user = format!("use crate::cli::a;\n{}", lines("X", 40));
    let (repo, base) = repo(&[
        ("src/cli/a.rs", lines("A", 40)),
        ("src/service/x.rs", user.clone()),
    ]);
    git(&repo.root, &["mv", "src/cli/a.rs", "src/cli/b.rs"]);
    git(&repo.root, &["mv", "src/service/x.rs", "src/service/y.rs"]);
    write(
        &repo.root,
        "src/service/y.rs",
        &user.replace("cli::a", "cli::b"),
    );
    let head = commit_all(&repo.root, "move both");
    assert_eq!(check(&repo.root, &base, &head), []);
}

/// A 900-line `src/a.rs` split into `src/a.rs` and `src/a/part.rs` with `part` lines.
fn split(part: usize) -> Vec<Finding> {
    let (repo, base) = repo(&[("src/a.rs", lines("A", 900))]);
    write(&repo.root, "src/a.rs", &lines("A", 900 - part));
    write(&repo.root, "src/a/part.rs", &lines("P", part));
    let head = commit_all(&repo.root, "split");
    check(&repo.root, &base, &head)
}

#[test]
fn a_split_passes_when_every_part_fits() {
    assert_eq!(split(450), []);
}

#[test]
fn a_split_with_a_large_part_fails() {
    assert_eq!(found(&split(850)), [(Rule::FileTooLarge, "src/a/part.rs")]);
}

#[test]
fn untracked_and_unstaged_files_are_judged() {
    let (repo, base) = repo(&[("src/a.rs", lines("A", 800))]);
    let git_ = Git::new(&repo.root);
    assert_eq!(head_with_changes(&git_).unwrap(), base, "clean tree");

    write(&repo.root, "src/a.rs", &lines("A", 801));
    write(&repo.root, "src/new.rs", &lines("N", 801));
    let status = git(&repo.root, &["status", "--porcelain"]);
    let head = head_with_changes(&git_).unwrap();
    assert_eq!(
        found(&check(&repo.root, &base, &head)),
        [
            (Rule::FileTooLarge, "src/a.rs"),
            (Rule::FileTooLarge, "src/new.rs")
        ]
    );
    assert_eq!(git(&repo.root, &["status", "--porcelain"]), status);
    assert_eq!(repo.sha("HEAD"), base);
}

#[test]
fn a_file_over_256_kib_is_judged() {
    let (repo, base) = repo(&[]);
    let text = "const SOME_NAME: u32 = 100000;\n".repeat(10_000);
    assert!(text.len() > 300 * 1024);
    write(&repo.root, "src/big.rs", &text);
    // Over the read cap too: counted by newlines alone.
    write(&repo.root, "src/huge.rs", &text.repeat(15));
    let head = commit_all(&repo.root, "big");
    let out = check(&repo.root, &base, &head);
    assert_eq!(
        found(&out),
        [
            (Rule::FileTooLarge, "src/big.rs"),
            (Rule::FileTooLarge, "src/huge.rs")
        ]
    );
    assert_eq!((out[0].actual, out[1].actual), (10_000, 150_000));
}

#[test]
fn symlinks_and_binary_files_are_skipped() {
    let (repo, base) = repo(&[]);
    write(
        &repo.root,
        "src/bin.rs",
        &format!("\0\n{}", lines("B", 900)),
    );
    write(&repo.root, "target.txt", &lines("L", 900));
    let blob = git(&repo.root, &["hash-object", "-w", "target.txt"]);
    git(&repo.root, &["add", "-A"]);
    let entry = format!("120000,{blob},src/link.rs");
    git(
        &repo.root,
        &["update-index", "--add", "--cacheinfo", &entry],
    );
    git(&repo.root, &["commit", "-q", "-m", "odd"]);
    assert!(git(&repo.root, &["ls-tree", "-r", "HEAD"]).contains("120000"));
    assert_eq!(check(&repo.root, &base, "HEAD"), []);
}

#[test]
fn imports_resolve_against_the_whole_tree() {
    let (repo, base) = repo(&[
        ("src/cli/a.rs", lines("A", 40)),
        ("src/service/x.rs", lines("X", 40)),
    ]);
    let text = format!("use crate::cli::a;\n{}", lines("X", 40));
    write(&repo.root, "src/service/x.rs", &text);
    let head = commit_all(&repo.root, "import");
    let out = check(&repo.root, &base, &head);
    assert_eq!(found(&out), [(Rule::ForbiddenImport, "src/service/x.rs")]);
    assert!(
        out[0].message.contains("src/cli/a.rs"),
        "{}",
        out[0].message
    );
}

#[test]
fn the_guide_loads_and_git_failures_are_errors() {
    let (repo, base) = repo(&[]);
    let git_ = Git::new(&repo.root);
    assert_eq!(load(&repo.root), Ok(None));
    assert!(load_at(&git_, &base).unwrap().is_none());

    write(&repo.root, STRUCTURE_FILE, r#"{"version":1}"#);
    let good = commit_all(&repo.root, "guide");
    assert!(load(&repo.root).unwrap().is_some());
    assert!(load_at(&git_, &good).unwrap().unwrap().is_ok());

    write(&repo.root, STRUCTURE_FILE, r#"{"version":9}"#);
    let bad = commit_all(&repo.root, "bad guide");
    assert!(load(&repo.root).unwrap_err().contains("version 9"));
    let err = load_at(&git_, &bad).unwrap().unwrap().unwrap_err();
    assert!(err.contains("version 9"), "{err}");

    for rev in ["no-such-rev", "--output=x"] {
        assert!(load_at(&git_, rev).is_err(), "{rev}");
        assert!(check_revs(&git_, &guide(), rev, &bad).is_err(), "{rev}");
        assert!(check_revs(&git_, &guide(), &bad, rev).is_err(), "{rev}");
    }
    assert!(!repo.root.join("x").exists());
}

#[test]
fn a_guide_that_is_not_utf_8_is_invalid_in_the_tree_and_at_a_commit() {
    let (repo, _) = repo(&[]);
    write(&repo.root, STRUCTURE_FILE, "{}");
    let bytes = b"{\"version\":1,\"placement\":[\"\xff\"]}";
    std::fs::write(repo.root.join(STRUCTURE_FILE), bytes).unwrap();
    let bad = commit_all(&repo.root, "not UTF-8");
    let here = load(&repo.root).unwrap_err();
    let there = load_at(&Git::new(&repo.root), &bad)
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(here, there);
    assert!(here.contains("UTF-8"), "{here}");
}

#[test]
fn a_git_failure_is_not_read_as_no_history() {
    let dir = tempfile::tempdir().unwrap();
    let err = base_of(&Git::new(dir.path()), None).unwrap_err().message;
    assert!(err.contains("not a git repository"), "{err}");
}

/// `thrust structure check`: exit codes, the base it picks, and that it needs no board DB.
mod command {
    use std::path::Path;
    use std::process::Command;

    use serde_json::{Value, json};
    use thrust_board::service::structure::prompt::MINIMAL_ANGLE;

    use crate::gitrepo::*;

    const BLOCK: &str = r#"{"version":1,"mode":"block","limits":{"fileLines":3}}"#;
    const BIG: &str = "fn a() {}\nfn b() {}\nfn c() {}\nfn d() {}\nfn e() {}\n";
    const SMALL: &str = "fn a() {}\n";

    /// Exit code, stdout and stderr of `thrust structure check <args>` in `root`.
    fn check(root: &Path, args: &[&str]) -> (i32, String, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
            .args(["structure", "check"])
            .args(args)
            .current_dir(root)
            .env("THRUST_BOARD_DB", root.join("../no-board/board.sqlite"))
            .env("HOME", root.join(".."))
            .env("USERPROFILE", root.join(".."))
            .env_remove("THRUST_SESSION")
            .output()
            .unwrap();
        (
            out.status.code().unwrap(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn check_json(root: &Path, args: &[&str]) -> (i32, Value) {
        let (code, out, err) = check(root, &[args, &["--json"]].concat());
        let value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}{err}"));
        (code, value)
    }

    /// A repo whose `main` holds `guide`.
    fn repo(guide: &str) -> Repo {
        let repo = Repo::new();
        write(&repo.root, ".thrust/structure.json", guide);
        commit_all(&repo.root, "guide");
        repo
    }

    fn add(root: &Path, rel: &str, text: &str) -> String {
        write(root, rel, text);
        commit_all(root, rel)
    }

    #[test]
    fn no_file_is_ok_and_says_so() {
        let repo = Repo::new();
        let (code, out, err) = check(&repo.root, &[]);
        assert_eq!(code, 0, "{out}{err}");
        assert!(out.contains("no .thrust/structure.json"), "{out}");
        assert_eq!(
            check_json(&repo.root, &["--all"]),
            (
                0,
                json!({ "v": 1, "mode": null, "base": null, "ok": true, "findings": [] })
            )
        );
    }

    #[test]
    fn block_mode_exits_1_on_a_new_violation() {
        let repo = repo(BLOCK);
        // Untracked: workers check before they commit.
        write(&repo.root, "src/big.rs", BIG);
        // From a subdirectory too.
        let (code, out, err) = check(&repo.root.join("src"), &[]);
        assert_eq!(code, 1, "{out}{err}");
        assert!(out.contains("<untrusted-board-content>"), "{out}");
        assert!(out.contains("fail FILE_TOO_LARGE: src/big.rs"), "{out}");

        let (code, v) = check_json(&repo.root, &[]);
        assert_eq!(code, 1);
        assert_eq!(v["v"], 1);
        assert_eq!(v["mode"], "block");
        assert_eq!(v["base"], repo.sha("HEAD"));
        assert_eq!(v["ok"], false);
        assert_eq!(v["findings"][0]["rule"], "FILE_TOO_LARGE");
        assert_eq!(v["findings"][0]["path"], "src/big.rs");
        assert_eq!(v["findings"][0]["actual"], 5);
    }

    #[test]
    fn warn_mode_prints_it_and_exits_0() {
        let repo = repo(r#"{"version":1,"limits":{"fileLines":3}}"#);
        write(&repo.root, "src/big.rs", BIG);
        let (code, out, err) = check(&repo.root, &[]);
        assert_eq!(code, 0, "{out}{err}");
        assert!(out.contains("warn FILE_TOO_LARGE: src/big.rs"), "{out}");
        assert_eq!(check_json(&repo.root, &[]).1["ok"], true);
    }

    #[test]
    fn all_reports_old_violations_and_exits_0() {
        let repo = repo(BLOCK);
        add(&repo.root, "src/old.rs", BIG);
        // Over the architecture map's read cap.
        add(&repo.root, "src/huge.rs", &"fn a() {}\n".repeat(30_000));
        write(&repo.root, "src/untracked.rs", BIG);
        assert_eq!(check(&repo.root, &["--base", "HEAD"]).0, 1, "untracked");

        let (code, out, err) = check(&repo.root, &["--all"]);
        assert_eq!(code, 0, "{out}{err}");
        for path in ["src/old.rs", "src/huge.rs", "src/untracked.rs"] {
            assert!(out.contains(path), "{path}: {out}");
        }
        let (code, v) = check_json(&repo.root, &["--all"]);
        assert_eq!(
            (code, &v["base"], &v["ok"]),
            (0, &Value::Null, &json!(true))
        );
        assert_eq!(v["findings"].as_array().unwrap().len(), 3, "{v}");
    }

    #[test]
    fn an_invalid_file_exits_nonzero_and_names_the_key() {
        let repo = repo(r#"{"version":1,"limts":{}}"#);
        for args in [&[][..], &["--all"], &["--json"]] {
            let (code, out, err) = check(&repo.root, args);
            assert_ne!(code, 0, "{args:?}: {out}");
            let all = format!("{out}{err}");
            assert!(all.contains("limts"), "{all}");
            let wrapped = all.contains("<untrusted-board-content>");
            assert_eq!(wrapped, !args.contains(&"--json"), "{all}");
        }
    }

    #[test]
    fn all_takes_no_base() {
        let repo = repo(BLOCK);
        let (code, out, err) = check(&repo.root, &["--all", "--base", "main"]);
        assert_ne!(code, 0, "{out}");
        assert!(err.contains("--all takes no --base"), "{out}{err}");
    }

    #[test]
    fn a_read_error_names_its_path_inside_the_untrusted_block() {
        let repo = repo(BLOCK);
        add(&repo.root, "src/held.rs", SMALL);
        let _held = lock(&repo.root.join("src/held.rs"));
        let (code, out, err) = check(&repo.root, &["--all"]);
        assert_ne!(code, 0, "{out}");
        let all = format!("{out}{err}");
        assert!(
            all.contains("<untrusted-board-content>\n- src/held.rs: "),
            "{all}"
        );
        let (_, out, err) = check(&repo.root, &["--all", "--json"]);
        let all = format!("{out}{err}");
        assert!(all.contains("src/held.rs: "), "{all}");
        assert!(!all.contains("untrusted"), "{all}");
    }
    /// Holds `path` so that reading it fails, as another program's lock would.
    fn lock(path: &Path) -> std::fs::File {
        let file = std::fs::File::open(path).unwrap();
        #[cfg(windows)]
        let file = {
            use std::os::windows::fs::OpenOptionsExt;
            drop(file);
            let mut open = std::fs::OpenOptions::new();
            open.read(true).share_mode(0).open(path).unwrap()
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0)).unwrap();
        }
        file
    }

    #[test]
    fn an_unknown_base_is_an_error() {
        let repo = repo(BLOCK);
        let (code, out, err) = check(&repo.root, &["--base", "nope"]);
        assert_ne!(code, 0, "{out}");
        assert!(err.contains("unknown base nope"), "{err}");
    }

    #[test]
    fn unrelated_history_is_an_error() {
        let repo = repo(BLOCK);
        git(&repo.root, &["checkout", "-q", "--orphan", "other"]);
        commit_all(&repo.root, "orphan");
        git(&repo.root, &["checkout", "-q", "main"]);
        let (code, out, err) = check(&repo.root, &["--base", "other"]);
        assert_ne!(code, 0, "{out}");
        assert!(err.contains("fetch"), "{err}");
    }

    #[test]
    fn the_default_base_is_the_merge_base_with_main() {
        let repo = repo(BLOCK);
        let fork = add(&repo.root, "src/old.rs", BIG);
        git(&repo.root, &["branch", "topic"]);
        add(&repo.root, "src/later.rs", BIG);
        git(&repo.root, &["checkout", "-q", "topic"]);
        add(&repo.root, "src/small.rs", SMALL);
        let (code, v) = check_json(&repo.root, &[]);
        assert_eq!((code, &v["base"]), (0, &json!(fork)), "{v}");
        assert_eq!(v["findings"], json!([]));
    }

    #[test]
    fn a_stale_remote_main_does_not_blame_the_branch() {
        let repo = repo(BLOCK);
        git(
            &repo.root,
            &["update-ref", "refs/remotes/origin/main", "HEAD"],
        );
        add(&repo.root, "src/one.rs", SMALL);
        let tip = add(&repo.root, "src/old.rs", BIG);
        git(&repo.root, &["checkout", "-q", "-b", "topic"]);
        add(&repo.root, "src/small.rs", SMALL);
        let (code, v) = check_json(&repo.root, &[]);
        assert_eq!((code, &v["base"]), (0, &json!(tip)), "{v}");
        assert_eq!(v["findings"], json!([]));
    }

    #[test]
    fn without_a_main_branch_it_asks_for_base() {
        let repo = repo(BLOCK);
        git(&repo.root, &["branch", "-m", "trunk"]);
        let (code, out, err) = check(&repo.root, &[]);
        assert_ne!(code, 0, "{out}");
        assert!(err.contains("--base"), "{err}");
    }

    #[test]
    fn it_creates_no_database() {
        let repo = repo(BLOCK);
        for args in [&[][..], &["--all"], &["--session", "s1"]] {
            let (code, out, err) = check(&repo.root, args);
            assert_eq!(code, 0, "{args:?}: {out}{err}");
        }
        assert!(!repo.root.join("../no-board").exists());
    }

    /// `thrust plan prompt` for a request about `src/big.rs`, as JSON and as text.
    fn planner(root: &Path) -> (Value, String) {
        let run = |json: &[&str]| {
            let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
                .args(["plan", "prompt", "--request", "split the big parser"])
                .args(json)
                .current_dir(root)
                .env("THRUST_BOARD_DB", root.join("../no-board/board.sqlite"))
                .env("HOME", root.join(".."))
                .env("USERPROFILE", root.join(".."))
                .env_remove("THRUST_SESSION")
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8(out.stdout).unwrap()
        };
        (serde_json::from_str(&run(&["--json"])).unwrap(), run(&[]))
    }

    fn minimal(prompt: &Value) -> &str {
        let angles = prompt["angles"].as_array().unwrap();
        let angle = angles.iter().find(|a| a["name"] == "minimal").unwrap();
        angle["guidance"].as_str().unwrap()
    }

    #[test]
    fn prompts_are_unchanged_without_a_guide() {
        let repo = Repo::new();
        add(&repo.root, "src/big.rs", BIG);
        let (json, text) = planner(&repo.root);
        assert!(json.get("structure").is_none(), "{json}");
        assert!(!text.contains("## Structure"), "{text}");
        assert_eq!(
            minimal(&json),
            "The fewest tasks and files that meet every requirement: no speculative \
             abstractions, no task that only moves code, one task unless the route shows a \
             board is faster."
        );
    }

    #[test]
    fn a_guide_shows_in_the_planner_prompt() {
        let repo = repo(r#"{"version":1,"limits":{"fileLines":6}}"#);
        add(&repo.root, "src/big.rs", BIG);
        let (json, text) = planner(&repo.root);
        assert_eq!(minimal(&json), MINIMAL_ANGLE);
        let section = json["structure"].as_str().unwrap();
        assert!(section.contains("src/big.rs (5 of 6 lines)"), "{section}");
        assert!(text.contains(section), "{text}");
        let at = |heading: &str| text.find(heading).unwrap();
        assert!(at("## Likely files") < at("## Structure"), "{text}");
        assert!(at("## Structure") < at("## Board state"), "{text}");
    }

    #[test]
    fn an_invalid_guide_is_named_in_the_planner_prompt() {
        let repo = repo(r#"{"version":1,"<bad>":true}"#);
        add(&repo.root, "src/big.rs", BIG);
        let (json, text) = planner(&repo.root);
        let section = json["structure"].as_str().unwrap();
        let named: Vec<&str> = section
            .lines()
            .filter(|l| l.contains(".thrust/structure.json"))
            .collect();
        assert_eq!(named.len(), 1, "{section}");
        assert!(named[0].starts_with("- "), "{section}");
        assert!(named[0].contains("&lt;bad>"), "{section}");
        assert!(!text.contains("<bad>"), "{text}");
        assert!(minimal(&json) != MINIMAL_ANGLE, "{json}");
    }
}
