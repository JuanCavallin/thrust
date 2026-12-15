//! Its own test binary: it sets an env var, which is only sound with no other test threads.

use std::fs;

#[test]
fn repo_key_none_outside_repo() {
    let dir = tempfile::tempdir().unwrap();
    let inner = dir.path().join("x");
    fs::create_dir(&inner).unwrap();
    // The ceiling stops discovery at the temp dir even if the temp dir sits inside a repo.
    // SAFETY: this binary has a single test, so no other thread reads the environment.
    unsafe { std::env::set_var("GIT_CEILING_DIRECTORIES", dir.path()) };
    let r = thrust_git::repo_key(&inner).unwrap();
    assert!(r.is_none(), "got {r:?}");
}
