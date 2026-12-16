//! A dev build must not change the installed thrust's database: `--help` (and every usage path)
//! exits before the DB is opened, and a debug build refuses to create or migrate the default
//! database (`~/.thrust/board.sqlite`) unless `THRUST_ALLOW_MIGRATE=1`. Every run here points
//! HOME and USERPROFILE at a temp dir, so the "default" file is a temp file, never the real one.

use std::path::{Path, PathBuf};
use std::process::Command;

use thrust_store::rusqlite::Connection;
use thrust_store::{MIGRATIONS, SCHEMA_VERSION};

/// Runs the binary in `home` with that dir as HOME/USERPROFILE; `db` sets THRUST_BOARD_DB.
fn thrust(home: &Path, db: Option<&Path>, extra: &[(&str, &str)], args: &[&str]) -> Out {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_thrust"));
    cmd.args(args)
        .current_dir(home)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env_remove("THRUST_BOARD_DB")
        .env_remove("THRUST_ALLOW_MIGRATE")
        .env_remove("THRUST_SESSION")
        .env_remove("THRUST_HEADLESS")
        .env("GIT_CEILING_DIRECTORIES", home.parent().unwrap_or(home));
    if let Some(db) = db {
        cmd.env("THRUST_BOARD_DB", db);
    }
    for (k, v) in extra {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    Out {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

#[derive(Debug)]
struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

/// A temp dir that is both the home and a git repo (`board list` needs one).
fn home() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let ok = Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(d.path())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()
        .unwrap()
        .success();
    assert!(ok, "git init");
    d
}

fn default_db(home: &Path) -> PathBuf {
    home.join(".thrust").join("board.sqlite")
}

/// A board file at the schema one behind this binary's, as an older release left it.
fn old_db(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let c = Connection::open(path).unwrap();
    for (i, sql) in MIGRATIONS
        .iter()
        .enumerate()
        .take(SCHEMA_VERSION as usize - 1)
    {
        c.execute_batch(sql).unwrap();
        c.execute(
            "INSERT INTO meta (key, value) VALUES ('version', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [(i + 1).to_string()],
        )
        .unwrap();
    }
}

fn version(path: &Path) -> i64 {
    let c = Connection::open(path).unwrap();
    c.query_row("SELECT value FROM meta WHERE key = 'version'", [], |r| {
        r.get::<_, String>(0)
    })
    .unwrap()
    .parse()
    .unwrap()
}

/// No `.v<N>.bak`, `-wal` or `-shm` beside the file: nothing opened it for writing.
fn untouched(path: &Path, bytes: &[u8]) {
    assert_eq!(
        std::fs::read(path).unwrap(),
        bytes,
        "{} changed",
        path.display()
    );
    assert_eq!(version(path), SCHEMA_VERSION - 1);
    let dir = path.parent().unwrap();
    let names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["board.sqlite"], "files beside the DB: {names:?}");
}

const HELP_LINES: &[&[&str]] = &[
    &["plan", "prompt", "--help"],
    &["plan", "prompt", "-h"],
    &["--help"],
    &["-h"],
    &["help"],
    &["help", "plan"],
    &["board", "list", "--help"],
    &["plan", "apply", "plan.json", "--yes", "--help"],
    &["task", "claim", "--session", "s1", "--help"],
    &["ui", "snapshot", "--help"],
    &["db", "check", "--help"],
    &["run", "--board", "b1", "--help"],
    &["mcp", "--help"],
];

#[test]
fn help_never_opens() {
    let home = home();
    // An explicit path would migrate on any open, so it shows whether usage opened the DB.
    let explicit = home.path().join("explicit").join("board.sqlite");
    old_db(&explicit);
    let bytes = std::fs::read(&explicit).unwrap();
    for args in HELP_LINES {
        let o = thrust(home.path(), Some(&explicit), &[], args);
        assert_eq!(o.code, 0, "{args:?}: {o:?}");
        assert!(o.stdout.starts_with("usage: thrust "), "{args:?}: {o:?}");
        untouched(&explicit, &bytes);
    }
    // The default path, in the same way.
    let default = default_db(home.path());
    old_db(&default);
    let bytes = std::fs::read(&default).unwrap();
    for args in HELP_LINES {
        let o = thrust(home.path(), None, &[], args);
        assert_eq!(o.code, 0, "{args:?}: {o:?}");
        untouched(&default, &bytes);
    }
    // The control: the same file is migrated by a command that opens it.
    let o = thrust(home.path(), Some(&explicit), &[], &["board", "list"]);
    assert_eq!(o.code, 0, "{o:?}");
    assert_eq!(version(&explicit), SCHEMA_VERSION);
}

#[test]
fn help_is_not_free_text_or_a_flag_value() {
    let home = home();
    let db = home.path().join("b.sqlite");
    // `-h` past the command's id is note text, and `--title --help` sets the title: both reach
    // the command (and fail there for want of a board), not the usage text.
    for args in [
        &["task", "note", "t1", "-h", "--session", "s1"][..],
        &[
            "task",
            "add",
            "--title",
            "--help",
            "--acceptance",
            "a",
            "--scope",
            "x",
        ][..],
    ] {
        let o = thrust(home.path(), Some(&db), &[], args);
        assert_ne!(o.code, 0, "{args:?}: {o:?}");
        assert!(!o.stdout.starts_with("usage: thrust "), "{args:?}: {o:?}");
    }
}

#[test]
fn debug_refuses_migrate() {
    if !cfg!(debug_assertions) {
        // `cargo test --release` builds a release binary, which migrates as it always has.
        return;
    }
    let home = home();
    let default = default_db(home.path());

    // Missing: not created.
    let o = thrust(home.path(), None, &[], &["board", "list"]);
    assert_eq!(o.code, 1, "{o:?}");
    assert!(o.stderr.contains("THRUST_ALLOW_MIGRATE"), "{o:?}");
    assert!(!default.exists() && !default.parent().unwrap().exists());

    // Older: refused, the file and its directory as they were.
    old_db(&default);
    let bytes = std::fs::read(&default).unwrap();
    for args in [
        &["board", "list"][..],
        &["plan", "prompt"][..],
        &["msg", "inbox", "--session", "s1"][..],
    ] {
        let o = thrust(home.path(), None, &[], args);
        assert_ne!(o.code, 0, "{args:?}: {o:?}");
        assert!(o.stderr.contains("THRUST_ALLOW_MIGRATE"), "{args:?}: {o:?}");
        untouched(&default, &bytes);
    }
    // Only `1` allows it.
    let o = thrust(
        home.path(),
        None,
        &[("THRUST_ALLOW_MIGRATE", "yes")],
        &["board", "list"],
    );
    assert_eq!(o.code, 1, "{o:?}");
    untouched(&default, &bytes);

    // THRUST_ALLOW_MIGRATE=1 migrates, with the usual backup.
    let o = thrust(
        home.path(),
        None,
        &[("THRUST_ALLOW_MIGRATE", "1")],
        &["board", "list"],
    );
    assert_eq!(o.code, 0, "{o:?}");
    assert_eq!(version(&default), SCHEMA_VERSION);
    assert!(thrust_store::backup_path(&default, SCHEMA_VERSION - 1).exists());

    // Up to date: no refusal, no env var needed.
    let o = thrust(home.path(), None, &[], &["board", "list"]);
    assert_eq!(o.code, 0, "{o:?}");
}

#[test]
fn explicit_path_still_migrates() {
    let home = home();
    // Even when THRUST_BOARD_DB names the default file: an explicit choice is the caller's.
    let default = default_db(home.path());
    old_db(&default);
    let o = thrust(home.path(), Some(&default), &[], &["board", "list"]);
    assert_eq!(o.code, 0, "{o:?}");
    assert_eq!(version(&default), SCHEMA_VERSION);
}

#[test]
fn help_lists_flags() {
    let home = home();
    let db = home.path().join("b.sqlite");
    let o = thrust(home.path(), Some(&db), &[], &["plan", "apply", "--help"]);
    assert_eq!(o.code, 0, "{o:?}");
    assert!(!db.exists(), "usage created the DB");
    // The `plan apply` entry and its continuation lines.
    let entry: Vec<&str> = o
        .stdout
        .lines()
        .skip_while(|l| !l.starts_with("  plan apply "))
        .take_while({
            let mut first = true;
            move |l| std::mem::take(&mut first) || l.starts_with("   ")
        })
        .collect();
    let entry = entry.join("\n");
    for flag in [
        "--parent",
        "--board",
        "--mode",
        "--target",
        "--approval",
        "--yes",
    ] {
        assert!(
            entry.contains(flag),
            "plan apply usage lacks {flag}:\n{}",
            o.stdout
        );
    }
    // A group's help shows that group only.
    assert!(!o.stdout.contains("  task add "), "{}", o.stdout);
    // `thrust help` and a group nobody has print it all.
    let all = thrust(home.path(), Some(&db), &[], &["help"]);
    assert!(all.stdout.contains("  task add ") && all.stdout.contains("  plan apply "));
    let none = thrust(home.path(), Some(&db), &[], &["nope", "--help"]);
    assert_eq!(none.stdout, all.stdout);
}
