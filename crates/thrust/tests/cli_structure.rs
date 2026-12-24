//! The structure check over real repositories: two commits judged against a guide.

mod gitrepo;

use std::path::Path;

use gitrepo::{Repo, commit_all, git, write};
use thrust_board::service::structure::{check_revs, head_with_changes, load, load_at};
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
