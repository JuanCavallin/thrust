use std::fs;
use std::path::Path;
use std::thread;
use std::time::Duration;

use thrust_git::{Git, GitError, repo_key, validate_rev};

/// Identity and signing come from `-c` so the tests never depend on the user's git config.
const ID: [&str; 6] = [
    "-c",
    "user.name=thrust-test",
    "-c",
    "user.email=thrust@test.invalid",
    "-c",
    "commit.gpgsign=false",
];

fn git(dir: &Path, args: &[&str]) -> thrust_git::Output {
    let mut all: Vec<&str> = ID.to_vec();
    all.extend_from_slice(args);
    Git::new(dir)
        .run(&all)
        .unwrap_or_else(|e| panic!("git {args:?}: {e}"))
}

fn init_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q", "-b", "main"]);
    fs::write(dir.path().join("a.txt"), "a\n").unwrap();
    git(dir.path(), &["add", "a.txt"]);
    git(dir.path(), &["commit", "-q", "-m", "init"]);
    dir
}

#[test]
fn hooks_never_run() {
    let dir = init_repo();
    let hook = dir.path().join(".git/hooks/pre-commit");
    fs::write(&hook, "#!/bin/sh\necho hook-ran >&2\nexit 1\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    }
    // Prove the hook is live for plain git, so the pass below means something.
    fs::write(dir.path().join("b.txt"), "b\n").unwrap();
    git(dir.path(), &["add", "b.txt"]);
    let plain = std::process::Command::new("git")
        .args(ID)
        .args(["commit", "-q", "-m", "plain"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        !plain.status.success(),
        "the hook should block a plain git commit"
    );

    let out = git(dir.path(), &["commit", "-q", "-m", "through thrust"]);
    assert_eq!(out.code, Some(0));
    assert!(!out.stderr.contains("hook-ran"));
}

#[test]
fn repo_key_same_for_worktrees() {
    let dir = init_repo();
    let wt = tempfile::tempdir().unwrap();
    let wt_path = wt.path().join("wt");
    git(
        dir.path(),
        &[
            "worktree",
            "add",
            "-q",
            wt_path.to_str().unwrap(),
            "-b",
            "side",
        ],
    );
    fs::create_dir(dir.path().join("sub")).unwrap();

    let main = repo_key(dir.path())
        .unwrap()
        .expect("main checkout is a repo");
    let sub = repo_key(&dir.path().join("sub")).unwrap().unwrap();
    let other = repo_key(&wt_path).unwrap().unwrap();
    assert_eq!(main.key, other.key);
    assert_eq!(main.key, sub.key);
    assert!(
        main.key.ends_with("/.git"),
        "key is the common dir: {}",
        main.key
    );
    assert!(!main.key.contains('\\'));
    assert_ne!(main.toplevel, other.toplevel);
    assert_eq!(main.toplevel, sub.toplevel);
    assert!(main.toplevel.is_absolute());
}

#[test]
fn repo_key_sees_a_changed_config_and_a_new_repository() {
    let dir = init_repo();
    let set = |v: &str| {
        git(dir.path(), &["config", "core.ignorecase", v]);
        repo_key(dir.path()).unwrap().unwrap().fold_case
    };
    assert!(set("true"));
    assert!(!set("false"));

    // A repository made inside the first one after its directory was looked up.
    let sub = dir.path().join("sub");
    fs::create_dir(&sub).unwrap();
    let outer = repo_key(&sub).unwrap().unwrap();
    git(&sub, &["init", "-q", "-b", "main"]);
    assert_ne!(repo_key(&sub).unwrap().unwrap().key, outer.key);
}

/// A temp dir can be reached by its short name, as `C:\Users\RUNNER~1` on GitHub's runners.
#[cfg(windows)]
#[test]
fn repo_key_is_the_same_by_short_name_and_from_a_linked_worktree() {
    let dir = init_repo();
    let long = dir.path().join("a long directory name");
    fs::create_dir(&long).unwrap();
    git(&long, &["init", "-q", "-b", "main"]);
    git(&long, &["commit", "-q", "--allow-empty", "-m", "one"]);
    let short = dir.path().join("ALONGD~1");
    if !short.is_dir() {
        return; // This volume makes no short names.
    }
    let wt = dir.path().join("wt");
    git(&short, &["worktree", "add", "-q", wt.to_str().unwrap()]);
    let key = |p: &Path| repo_key(p).unwrap().unwrap().key;
    assert_eq!(key(&short), key(&long));
    assert_eq!(key(&short), key(&wt));
}

#[cfg(windows)]
#[test]
fn repo_key_lowercase_on_windows() {
    let dir = init_repo();
    let id = repo_key(dir.path()).unwrap().unwrap();
    assert_eq!(id.key, id.key.to_lowercase());
    assert!(id.fold_case, "NTFS repos have core.ignorecase=true");
    let upper = dir
        .path()
        .to_str()
        .unwrap()
        .to_uppercase()
        .replace('/', "\\");
    let again = repo_key(Path::new(&upper)).unwrap().unwrap();
    assert_eq!(id.key, again.key);
}

#[test]
fn retries_index_lock() {
    let dir = init_repo();
    fs::write(dir.path().join("c.txt"), "c\n").unwrap();
    let lock = dir.path().join(".git/index.lock");
    fs::write(&lock, "").unwrap();
    let releaser = thread::spawn(move || {
        thread::sleep(Duration::from_millis(250));
        fs::remove_file(lock).unwrap();
    });
    let out = git(dir.path(), &["add", "c.txt"]);
    releaser.join().unwrap();
    assert_eq!(out.code, Some(0));
}

#[test]
fn failure_is_an_error_with_stderr() {
    let dir = init_repo();
    match Git::new(dir.path()).run(&["rev-parse", "--verify", "no-such-ref"]) {
        Err(GitError::Failed { code, .. }) => assert_eq!(code, Some(128)),
        other => panic!("expected Failed, got {other:?}"),
    }
}

#[test]
fn timeout_kills_the_child() {
    let dir = init_repo();
    // `git hash-object --stdin` would block on stdin; stdin is null, so use a config alias
    // that sleeps through the shell instead, proving the timeout path end to end.
    let start = std::time::Instant::now();
    let r = Git::new(dir.path())
        .with_timeout(Duration::from_millis(300))
        .run(&["-c", "alias.nap=!sleep 5", "nap"]);
    assert!(matches!(r, Err(GitError::Timeout { .. })), "got {r:?}");
    assert!(start.elapsed() < Duration::from_secs(4));
}

#[test]
fn run_admin_locks_worktree_commands() {
    let dir = init_repo();
    let wt = tempfile::tempdir().unwrap();
    let p = wt.path().join("w");
    let g = Git::new(dir.path());
    g.run_admin(&["worktree", "add", "-q", p.to_str().unwrap(), "-b", "w"])
        .unwrap();
    assert!(dir.path().join(".git/thrust-worktree.lock").exists());
    let list = g.run_admin(&["worktree", "list", "--porcelain"]).unwrap();
    assert!(String::from_utf8_lossy(&list.stdout).contains("branch refs/heads/w"));
}

#[test]
fn rejects_option_like_rev() {
    assert!(matches!(
        validate_rev("--output=/tmp/x"),
        Err(GitError::InvalidRev(_))
    ));
    assert!(validate_rev("-n").is_err());
    assert!(validate_rev("main branch").is_err());
    assert!(validate_rev("main\n").is_err());
    assert!(validate_rev("ma\0in").is_err());
    assert!(validate_rev("").is_err());
    assert!(validate_rev("main").is_ok());
    assert!(validate_rev("origin/feat-x~2").is_ok());
    assert!(validate_rev("HEAD@{1}").is_ok());
}

#[test]
fn background_child_holding_pipes_does_not_hang() {
    let dir = init_repo();
    // The alias exits at once but leaves `sleep` running with git's stdout and stderr open.
    let start = std::time::Instant::now();
    let out = Git::new(dir.path())
        .run(&["-c", "alias.bg=!echo hi; sleep 8 &", "bg"])
        .unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(6),
        "took {:?}",
        start.elapsed()
    );
    assert_eq!(out.text(), "hi");
}

#[test]
fn repo_key_reports_real_errors() {
    let dir = init_repo();
    fs::write(dir.path().join(".git/config"), "[core\nbroken").unwrap();
    match repo_key(dir.path()) {
        Err(GitError::Failed { stderr, .. }) => assert!(stderr.contains("config"), "{stderr}"),
        other => panic!("expected Failed, got {other:?}"),
    }
}

#[test]
fn git_runs_in_the_c_locale() {
    // Callers match English stderr ("not a git repository", "index.lock"), so a translated
    // git would break them; the child env pins the C locale whatever the user's is.
    let dir = init_repo();
    let out = git(
        dir.path(),
        &["-c", "alias.loc=!echo \"$LC_ALL|$LANGUAGE|$LANG\"", "loc"],
    );
    assert_eq!(out.text(), "C|C|C");
}
