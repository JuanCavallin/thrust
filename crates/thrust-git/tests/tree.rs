use std::fs;

use thrust_git::{Git, GitError, tree::blobs_at};

fn git(dir: &std::path::Path, args: &[&str]) {
    let mut all = vec![
        "-c",
        "user.name=thrust-test",
        "-c",
        "user.email=thrust@test.invalid",
        "-c",
        "commit.gpgsign=false",
    ];
    all.extend_from_slice(args);
    Git::new(dir).run(&all).unwrap();
}

#[test]
fn blobs_at_maps_existing_paths_only() {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q", "-b", "main"]);
    fs::create_dir(dir.path().join("dir")).unwrap();
    fs::write(dir.path().join("a.rs"), "fn a() {}\n").unwrap();
    fs::write(dir.path().join("dir/b.rs"), "fn b() {}\n").unwrap();
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-q", "-m", "init"]);
    let g = Git::new(dir.path());
    let want: Vec<String> = ["a.rs", "missing.rs", "dir", "dir/b.rs"]
        .map(String::from)
        .into();
    let m = blobs_at(&g, "HEAD", &want).unwrap();
    let keys: Vec<&str> = m.keys().map(String::as_str).collect();
    assert_eq!(keys, ["a.rs", "dir/b.rs"]);
    let expect = g.run(&["rev-parse", "HEAD:a.rs"]).unwrap().text();
    assert_eq!(m["a.rs"], expect);
    assert!(blobs_at(&g, "HEAD", &[]).unwrap().is_empty());
    assert!(matches!(
        blobs_at(&g, "--evil", &want),
        Err(GitError::InvalidRev(_))
    ));
}
