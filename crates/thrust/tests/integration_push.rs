//! Pushing landed commits to the one branch the person allowed. Every remote is a local bare
//! repository.

mod common;
mod gitrepo;

use std::path::{Path, PathBuf};

use common::{Fixture, setup};
use gitrepo::{Repo, commit_all, git, write};
use serde_json::Value;
use thrust_board::service::grant::{self, Grant};
use thrust_board::service::integration::{self, PushTarget};

struct World {
    f: Fixture,
    repo: Repo,
    dirs: tempfile::TempDir,
}

impl World {
    fn new() -> World {
        let w = World {
            f: setup(),
            repo: Repo::new(),
            dirs: tempfile::tempdir().unwrap(),
        };
        std::fs::create_dir_all(w.bare()).unwrap();
        git(&w.bare(), &["init", "-q", "--bare", "-b", "trunk"]);
        let url = w.bare().to_string_lossy().into_owned();
        git(&w.repo.root, &["remote", "add", "origin", &url]);
        git(
            &w.repo.root,
            &["push", "-q", "origin", "HEAD:refs/heads/trunk"],
        );
        w
    }

    fn bare(&self) -> PathBuf {
        self.dirs.path().join("bare.git")
    }

    fn home(&self) -> PathBuf {
        self.dirs.path().join("home")
    }

    fn target(&self, text: &str) -> Result<PushTarget, String> {
        integration::target(&self.repo.root, text)
    }

    fn allow(&self, text: &str) {
        let g = Grant {
            push: Some(self.target(text).unwrap()),
            ..Grant::default()
        };
        grant::save(&self.home(), &self.repo.id().key, &g).unwrap();
    }

    /// Commits on the main branch and does what the merge queue does after a landing.
    fn land(&self, name: &str) -> String {
        write(&self.repo.root, name, name);
        commit_all(&self.repo.root, name);
        let sha = head(&self.repo.root, "HEAD");
        self.after(&sha);
        sha
    }

    fn after(&self, sha: &str) {
        integration::after_landing(&self.f.svc(), &self.home(), &self.repo.id().key, sha);
    }

    fn last(&self) -> Value {
        integration::last(&self.f.svc(), &self.repo.id().key).unwrap()
    }
}

fn head(at: &Path, rev: &str) -> String {
    git(at, &["rev-parse", rev]).trim().to_owned()
}

#[test]
fn a_landing_reaches_the_allowed_branch_only() {
    let w = World::new();
    let trunk = head(&w.bare(), "trunk");
    w.land("before.txt");
    assert!(w.last().is_null(), "nothing was allowed yet");
    w.allow("origin/agents/work");
    // A hook of the person's own does not run.
    write(&w.repo.root, ".git/hooks/pre-push", "#!/bin/sh\nexit 1\n");
    for name in ["one.txt", "two.txt"] {
        let sha = w.land(name);
        assert_eq!(w.last()["error"], Value::Null, "{}", w.last());
        assert_eq!(head(&w.bare(), "agents/work"), sha);
    }
    assert_eq!(head(&w.bare(), "trunk"), trunk);
}

#[test]
fn a_moved_remote_branch_is_named_and_never_forced() {
    let w = World::new();
    w.allow("origin/agents");
    w.land("one.txt");
    // Someone else pushed to it.
    let other = w.dirs.path().join("other");
    git(
        w.dirs.path(),
        &["clone", "-q", "-b", "agents", "bare.git", "other"],
    );
    git(&other, &["config", "user.name", "o"]);
    git(&other, &["config", "user.email", "o@example.com"]);
    write(&other, "theirs.txt", "x");
    commit_all(&other, "theirs");
    git(&other, &["push", "-q", "origin", "agents"]);
    let theirs = head(&other, "HEAD");

    w.land("two.txt");
    let error = w.last()["error"].as_str().unwrap().to_owned();
    assert!(error.contains("git push exited"), "{error}");
    assert_eq!(head(&w.bare(), "agents"), theirs);

    // The person merges it; the next landing goes through.
    git(&w.repo.root, &["fetch", "-q", "origin"]);
    git(&w.repo.root, &["merge", "-q", "--no-edit", "origin/agents"]);
    let sha = w.land("three.txt");
    assert_eq!(w.last()["error"], Value::Null, "{}", w.last());
    assert_eq!(head(&w.bare(), "agents"), sha);
}

#[test]
fn main_branches_and_unknown_remotes_are_refused() {
    let w = World::new();
    for t in [
        "origin/main",
        "origin/Master",
        "origin/trunk",
        "upstream/x",
        "origin",
        "origin/refs/heads/x",
        "origin/a..b",
    ] {
        assert!(w.target(t).is_err(), "{t}");
    }
    // It became the default branch, or the address changed, after it was allowed.
    w.allow("origin/agents");
    w.land("one.txt");
    git(&w.bare(), &["symbolic-ref", "HEAD", "refs/heads/agents"]);
    let pushed = head(&w.bare(), "agents");
    w.land("two.txt");
    let why = w.last()["error"].as_str().unwrap().to_owned();
    assert!(why.contains("default branch"), "{why}");
    assert_eq!(head(&w.bare(), "agents"), pushed);
    git(&w.repo.root, &["remote", "set-url", "origin", "elsewhere"]);
    w.land("three.txt");
    let why = w.last()["error"].as_str().unwrap().to_owned();
    assert!(why.contains("address"), "{why}");
}

#[test]
fn the_default_branch_is_asked_where_pushes_go() {
    let w = World::new();
    let other = w.dirs.path().join("other.git");
    std::fs::create_dir_all(&other).unwrap();
    git(&other, &["init", "-q", "--bare", "-b", "release"]);
    let url = other.to_string_lossy().into_owned();
    git(
        &w.repo.root,
        &["push", "-q", &url, "HEAD:refs/heads/release"],
    );
    git(
        &w.repo.root,
        &["remote", "set-url", "--push", "origin", &url],
    );
    let why = w.target("origin/release").unwrap_err();
    assert!(why.contains("default branch"), "{why}");
    assert!(w.target("origin/agents").is_ok());
}

#[test]
fn a_landing_on_another_branch_stays_here() {
    let w = World::new();
    w.allow("origin/agents");
    let back = git(&w.repo.root, &["branch", "--show-current"]);
    git(&w.repo.root, &["switch", "-q", "-c", "side"]);
    write(&w.repo.root, "side.txt", "x");
    commit_all(&w.repo.root, "side");
    let sha = head(&w.repo.root, "HEAD");
    git(&w.repo.root, &["switch", "-q", back.trim()]);
    w.after(&sha);
    assert!(w.last().is_null());
}
