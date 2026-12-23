//! The merge gate's infra rule: build-infrastructure failures (a target dir shared across
//! checkouts, a linker or disk out of resources, a timeout) are retried twice, after a backoff,
//! in a clean target dir and then held, never turned into fix tasks or a base-red pause.
//! Classifier fixtures are real gate outputs from Windows runs.

mod common;
mod gitrepo;

use std::cell::RefCell;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use common::*;
use gitrepo::*;
use thrust_board::proc::RunResult;
use thrust_board::proc::{DiskGuard, EXIT_TIMEOUT};
use thrust_board::service::merge::classify::{
    InfraKind, Verdict, classify, failing_test_files, signature,
};
use thrust_board::service::merge::lock::{Acquire, MergeLock};
use thrust_board::service::merge::runner::{
    DrainOptions, DrainReport, EnvVerifyFn, TARGET_DIR_ENV, VerifyFn, drain_with, real_verify_env,
};
use thrust_board::service::merge::{self, ItemState, MergeItem};
use thrust_board::service::{BoardMode, Service};
use thrust_core::state::TaskStatus;

// ---- fixtures: real gate outputs ---------------------------------------------------------------

/// The checkout the classifier fixtures' gate ran in.
const GATE_WT: &str = r"C:\Users\juanc\Local Development\thrust\.thrust\worktrees\merge-infra";

/// A shared CARGO_TARGET_DIR: another build holds the binary cargo wants to replace.
const OS_ERROR_5: &str = "   Compiling thrust-board v0.1.0 (C:\\Users\\juanc\\Local Development\\thrust\\.thrust\\worktrees\\merge-infra\\crates\\thrust)
error: failed to remove file `C:/Users/juanc/Local Development/thrust/target/board-shared\\debug\\xtask.exe`

Caused by:
  Access is denied. (os error 5)
";

/// A shared CARGO_TARGET_DIR: the linker cannot open the test binary another build holds.
const LNK1104: &str = "  = note: some arguments are omitted. use `--verbose` to show all linker arguments
  = note: LINK : fatal error LNK1104: cannot open file 'C:\\Users\\juanc\\Local Development\\thrust\\target\\board-shared\\debug\\build\\thrust-board\\93bda04de53d91d2\\out\\merge-93bda04de53d91d2.exe'\r


error: could not compile `thrust-board` (test \"merge\") due to 1 previous error
warning: build failed, waiting for other jobs to finish...
Error: cargo test --workspace failed (exit code: 101)
";

/// A test binary built in another worktree (shared target dir) reads its fixtures from there.
const STALE_FIXTURE: &str = "running 3 tests
test tokenizer_table ... ok
test scores_match_ts_within_1e9 ... FAILED
test fixture_actions_match ... FAILED

failures:

---- scores_match_ts_within_1e9 stdout ----

thread 'scores_match_ts_within_1e9' (15620) panicked at crates\\thrust-core\\tests\\related_cases.rs:17:66:
C:\\Users\\juanc\\Local Development\\thrust\\.thrust\\worktrees\\prompt-apply\\crates\\thrust-core\\../../tests/fixtures\\related-scores.json: The system cannot find the path specified. (os error 3)

---- fixture_actions_match stdout ----

thread 'fixture_actions_match' (32096) panicked at crates\\thrust-core\\tests\\related_cases.rs:17:66:
C:\\Users\\juanc\\Local Development\\thrust\\.thrust\\worktrees\\prompt-apply\\crates\\thrust-core\\../../tests/fixtures\\related-cases.json: The system cannot find the path specified. (os error 3)

error: test failed, to rerun pass `-p thrust-core --test related_cases`
Error: cargo test --workspace failed (exit code: 101)
";

/// A stale xtask binary whose compiled-in workspace dir was a removed worktree.
const STALE_XTASK_DIR: &str = "xtask ci: cargo fmt --all --check
Error: The directory name is invalid. (os error 267)
";

/// insta compared against the snapshots of another checkout (the base check's scratch worktree).
const STALE_SNAPSHOT: &str = "Snapshot: narrow_width_falls_back_to_list
Source: C:\\Users\\juanc\\Local Development\\thrust\\.thrust\\worktrees\\.base-77094c61a7cd\\crates\\thrust-core:85
───────────────────────────────────────────────────────────────────────────────
Expression: text(&diamond(), &[], 39, false)
───────────────────────────────────────────────────────────────────────────────
+new results
────────────┬──────────────────────────────────────────────────────────────────
          1 │+layer 0
────────────┴──────────────────────────────────────────────────────────────────
To update snapshots run `cargo insta review` or set `INSTA_UPDATE=always`
Stopped on the first failure. Run `cargo insta test` to run all snapshots.

thread 'narrow_width_falls_back_to_list' (8912) panicked at C:\\Users\\juanc\\.cargo\\registry\\src\\index.crates.io-1949cf8c6b5b557f\\insta-1.49.0\\src\\runtime.rs:734:13:
snapshot assertion for 'narrow_width_falls_back_to_list' failed in line 85

error: test failed, to rerun pass `-p thrust-core --test map_snapshots`
Error: cargo test --workspace failed (exit code: 101)
";

/// A real test failure in the task's own code.
const REAL_RED: &str = "running 1 test
test owned_red_creates_fix ... FAILED

failures:

---- owned_red_creates_fix stdout ----

thread 'owned_red_creates_fix' (4120) panicked at crates\\thrust\\tests\\merge.rs:452:5:
assertion `left == right` failed
  left: Held
 right: Red

failures:
    owned_red_creates_fix

test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 30 filtered out; finished in 1.92s

error: test failed, to rerun pass `-p thrust-board --test merge`
Error: cargo test --workspace failed (exit code: 101)
";

/// A real compile error.
const REAL_COMPILE: &str = "error[E0308]: mismatched types
  --> crates\\thrust\\src\\service\\merge\\runner.rs:12:5
   |
12 |     1u8
   |     ^^^ expected `String`, found `u8`

error: could not compile `thrust-board` (lib) due to 1 previous error
Error: cargo test --workspace failed (exit code: 101)
";

/// The fixture's own checkout is missing a file: a real failure, not a stale path.
const OWN_MISSING_FILE: &str = "thread 'fixture_actions_match' (22724) panicked at crates\\thrust-core\\tests\\related_cases.rs:17:66:
C:\\Users\\juanc\\Local Development\\thrust\\.thrust\\worktrees\\merge-infra\\crates\\thrust-core\\../../tests/fixtures\\related-cases.json: The system cannot find the path specified. (os error 3)
error: test failed, to rerun pass `-p thrust-core --test related_cases`
";

/// The task's own snapshot changed: a real failure.
const OWN_SNAPSHOT: &str = "Snapshot: map_diamond
Source: C:\\Users\\juanc\\Local Development\\thrust\\.thrust\\worktrees\\merge-infra\\crates\\thrust-core:85
To update snapshots run `cargo insta review` or set `INSTA_UPDATE=always`
thread 'map_diamond' (8912) panicked at C:\\Users\\juanc\\.cargo\\registry\\src\\index.crates.io-1949cf8c6b5b557f\\insta-1.49.0\\src\\runtime.rs:734:13:
snapshot assertion for 'map_diamond' failed in line 85
";

/// A task's own code denied access: no cargo removal behind it, so red.
const OWN_ACCESS_DENIED: &str =
    "thread 'writes_lock' (77) panicked at crates\\thrust\\tests\\lock.rs:9:5:
called `Result::unwrap()` on an `Err` value: Access is denied. (os error 5)
";

/// Windows ran out of commit memory while cargo started rustc.
const OOM_PAGING: &str = "error: could not compile `thrust-board` (lib)

Caused by:
  could not execute process `rustc --crate-name thrust_board` (never executed)

Caused by:
  The paging file is too small for this operation to complete. (os error 1455)
";

/// Rust's allocator gave up.
const OOM_ALLOC: &str = "memory allocation of 1073741824 bytes failed
error: could not compile `thrust-board` (lib)
";

/// The OOM killer took rustc.
const OOM_KILLED: &str = "error: could not compile `thrust-board` (lib)

Caused by:
  process didn't exit successfully: `rustc --crate-name thrust_board` (signal: 9, SIGKILL: kill)
";

/// link.exe out of resources on a loaded box (real gate outputs, task notes of the 2026-12-17
/// tuning board): the build script could not be written, then the PDB hit a limit.
const LNK1108: &str = "  = note: C:\\Users\\juanc\\Local Development\\thrust\\.thrust\\worktrees\\.target-m9fa5972f20e\\debug\\build\\anyhow\\9f059d796ade87c0\\out\\build_script_build.exe : fatal error LNK1108: cannot write file at 0x30000
error: could not compile `anyhow` (build script) due to 1 previous error
";

const LNK1318: &str = "  = note: LINK : fatal error LNK1318: Unexpected PDB error; LIMIT (12) 'C:\\Users\\juanc\\Local Development\\thrust\\.thrust\\worktrees\\preflight-core\\target\\debug\\build\\anyhow\\9f059d796ade87c0\\out\\build_script_build.pdb'
error: could not compile `anyhow` (build script) due to 1 previous error
";

/// link.exe messages as Microsoft documents them (no real run of ours kept these two).
const LNK1140: &str = "  = note: LINK : fatal error LNK1140: too many modules for program database; link with /PDB:NONE
";
const LNK1180: &str =
    "  = note: LINK : fatal error LNK1180: insufficient disk space to complete link
";

/// Git Bash after the runner removed the temp dir its /tmp mount was pinned to: the plugin shim
/// test sees a warning on stderr (real, from the gate run of rust-codegen).
const STALE_TMP: &str = "---- shim_is_silent_in_headless_sessions stdout ----

thread 'shim_is_silent_in_headless_sessions' (7204) panicked at crates\\thrust\\tests\\plugin_shim.rs:88:5:
the shim wrote to stderr: \"bash.exe: warning: could not find /tmp, please create!\\n\"

failures:
    shim_is_silent_in_headless_sessions

error: test failed, to rerun pass `-p thrust-board --test plugin_shim`
";

/// A hung rustc held the build-dir lock; the next check waited for it until the runner killed it.
const LOCK_TIMEOUT: &str = "    Blocking waiting for file lock on build directory
    Blocking waiting for file lock on build directory
timed out after 1200000ms";

/// A test that hangs: the same ending without a lock.
const HUNG_TEST: &str = "running 1 test
test never_ends ... 
timed out after 1200000ms";

const DISK_FULL: &str = "error: failed to write `target/debug/deps/x.rmeta`

Caused by:
  No space left on device (os error 28)
";

const DISK_FULL_WINDOWS: &str = "error: failed to link
  There is not enough space on the disk. (os error 112)
";

fn kind(output: &str, wt: &str) -> Option<InfraKind> {
    match classify(output, Path::new(wt)) {
        Verdict::Infra(i) => Some(i.kind),
        Verdict::Red => None,
    }
}

#[test]
fn classify_shared_target_dir_failures_are_infra() {
    assert_eq!(kind(OS_ERROR_5, GATE_WT), Some(InfraKind::LockedFile));
    assert_eq!(kind(LNK1104, GATE_WT), Some(InfraKind::LinkerLocked));
}

#[test]
fn classify_stale_compile_time_paths_are_infra() {
    assert_eq!(kind(STALE_FIXTURE, GATE_WT), Some(InfraKind::StalePath));
    assert_eq!(kind(STALE_XTASK_DIR, GATE_WT), Some(InfraKind::StalePath));
    assert_eq!(
        kind(STALE_SNAPSHOT, GATE_WT),
        Some(InfraKind::StaleSnapshot)
    );
    // The same path, matched without regard to case or separators.
    let mixed = r"c:/users/JUANC/Local Development/thrust/.thrust/worktrees\merge-infra";
    assert_eq!(kind(STALE_FIXTURE, mixed), Some(InfraKind::StalePath));
    // Unix paths too.
    let unix = "/home/u/repo/.thrust/worktrees/other/crates/core/../../tests/fixtures/x.json: The system cannot find the path specified. (os error 3)";
    assert_eq!(
        kind(unix, "/home/u/repo/.thrust/worktrees/a"),
        Some(InfraKind::StalePath)
    );
    assert_eq!(kind(unix, "/home/u/repo/.thrust/worktrees/other"), None);
}

#[test]
fn classify_real_failures_are_red() {
    for out in [
        REAL_RED,
        REAL_COMPILE,
        OWN_MISSING_FILE,
        OWN_SNAPSHOT,
        OWN_ACCESS_DENIED,
        "",
    ] {
        assert_eq!(kind(out, GATE_WT), None, "{out}");
    }
    // A stale path seen from the checkout it belongs to is that checkout's own failure.
    let base = r"C:\Users\juanc\Local Development\thrust\.thrust\worktrees\.base-77094c61a7cd";
    assert_eq!(kind(STALE_SNAPSHOT, base), None);
    let other = r"C:\Users\juanc\Local Development\thrust\.thrust\worktrees\prompt-apply";
    assert_eq!(kind(STALE_FIXTURE, other), None);
}

#[test]
fn classify_memory_and_disk_exhaustion_are_infra() {
    const NO_RESOURCES: &str = "error: could not compile `x` (lib)\n\nCaused by:\n  Insufficient system resources exist to complete the requested service. (os error 1450)\n";
    const NO_WRITE: &str =
        "error: could not write output to target/debug/deps/x-1.x.00-cgu.0.rcgu.o: unknown error\n";
    for out in [OOM_PAGING, OOM_ALLOC, OOM_KILLED, NO_RESOURCES, NO_WRITE] {
        assert_eq!(kind(out, GATE_WT), Some(InfraKind::OutOfMemory), "{out}");
    }
    for out in [DISK_FULL, DISK_FULL_WINDOWS] {
        assert_eq!(kind(out, GATE_WT), Some(InfraKind::DiskFull), "{out}");
    }
}

#[test]
fn classify_linker_resource_failures_are_infra() {
    for out in [LNK1108, LNK1318, LNK1140] {
        assert_eq!(
            kind(out, GATE_WT),
            Some(InfraKind::LinkerResources),
            "{out}"
        );
    }
    assert_eq!(kind(LNK1180, GATE_WT), Some(InfraKind::DiskFull));
    assert_eq!(kind(LNK1104, GATE_WT), Some(InfraKind::LinkerLocked));
}

/// What rustc prints for a failed link on its own line (real, from the board-2 gate reds of
/// worktree-pool and preflight-core): the LNK number is only the exit code.
const LINK_EXIT_1108: &str = "error: linking with `link.exe` failed: exit code: 1108\n";
const LINK_EXIT_1140: &str = "error: linking with `link.exe` failed: exit code: 1140\n";

#[test]
fn classify_rustcs_link_exit_codes_for_resources_and_locks_are_infra() {
    for (code, want) in [
        (1102, InfraKind::OutOfMemory),
        (1104, InfraKind::LinkerLocked),
        (1108, InfraKind::LinkerResources),
        (1140, InfraKind::LinkerResources),
        (1180, InfraKind::DiskFull),
        (1318, InfraKind::LinkerResources),
    ] {
        let out = format!(
            "  = note: some arguments are omitted\n\nerror: linking with `link.exe` failed: exit code: {code}\r\n\nerror: could not compile `thrust-board` (lib test) due to 1 previous error\n"
        );
        assert_eq!(kind(&out, GATE_WT), Some(want), "{out}");
    }
    assert_eq!(
        kind(LINK_EXIT_1108, GATE_WT),
        Some(InfraKind::LinkerResources)
    );
    assert_eq!(
        kind(LINK_EXIT_1140, GATE_WT),
        Some(InfraKind::LinkerResources)
    );
}

#[test]
fn classify_other_link_failures_stay_red() {
    // Unresolved symbols and missing libraries are the code's own errors.
    for code in [1120, 1181, 1561, 2001, 2019] {
        let out = format!("error: linking with `link.exe` failed: exit code: {code}\n");
        assert_eq!(kind(&out, GATE_WT), None, "{out}");
    }
    assert_eq!(
        kind(
            "error: linking with `link.exe` failed: exit code: \n",
            GATE_WT
        ),
        None
    );
}

#[test]
fn classify_stale_tmp_mount_is_infra_even_when_a_test_panicked() {
    // A panic location is in the output, and so is the warning: the warning decides.
    let out = "thread 'shim_is_silent_in_headless_sessions' (20988) panicked at crates\\thrust\\tests\\plugin_shim.rs:277:5:\nassertion `left == right` failed\n  left: \"bash.exe: warning: could not find /tmp, please create\"\n right: \"\"\n";
    assert_eq!(kind(out, GATE_WT), Some(InfraKind::StaleTmp));
}

#[test]
fn classify_stale_tmp_mount_is_infra() {
    assert_eq!(kind(STALE_TMP, GATE_WT), Some(InfraKind::StaleTmp));
}

#[test]
fn classify_rustc_killed_on_windows_is_out_of_memory() {
    let out = "error: could not compile `thrust-board` (lib)\n\nCaused by:\n  process didn't exit successfully: `rustc --crate-name thrust_board` (exit code: 0xc000012d)\n";
    assert_eq!(kind(out, GATE_WT), Some(InfraKind::OutOfMemory));
}

#[test]
fn classify_a_timeout_is_infra_only_as_the_last_line() {
    assert_eq!(kind(LOCK_TIMEOUT, GATE_WT), Some(InfraKind::BuildLock));
    assert_eq!(kind(HUNG_TEST, GATE_WT), Some(InfraKind::Timeout));
    let Verdict::Infra(i) = classify(HUNG_TEST, Path::new(GATE_WT)) else {
        panic!("not infra");
    };
    assert_eq!(i.line, "timed out after 1200000ms");
    // The words in the middle of a test's own output are no timeout.
    let said = "test says: timed out after 5ms\nthread 'x' panicked at crates\\a\\tests\\t.rs:1:1:\nassertion failed\n";
    assert_eq!(kind(said, GATE_WT), None);
    // Cargo waiting for a lock, then a real failure, is a real failure.
    let waited = format!("    Blocking waiting for file lock on build directory\n{REAL_COMPILE}");
    assert_eq!(kind(&waited, GATE_WT), None);
    assert_eq!(kind("timed out after soon", GATE_WT), None);
}

#[test]
fn signature_ignores_what_differs_between_runs() {
    let again = REAL_RED
        .replace("(4120)", "(9)")
        .replace("452:5", "460:9")
        .replace("1.92s", "3.01s");
    assert_ne!(again, REAL_RED);
    assert_eq!(signature(&again), signature(REAL_RED));
    let colored = REAL_RED.replace("FAILED", "\u{1b}[31mFAILED\u{1b}[0m");
    assert_eq!(signature(&colored), signature(REAL_RED));
    assert_ne!(signature(REAL_COMPILE), signature(REAL_RED));
    // Another assertion is another failure.
    let other = REAL_RED.replace("left: Held", "left: Landed");
    assert_ne!(signature(&other), signature(REAL_RED));
    assert_eq!(signature(""), "");
    // Hashes in build paths do not count.
    let a = "error: could not open `target/debug/deps/merge-93bda04de53d91d2.exe`";
    let b = "error: could not open `target/debug/deps/merge-0c1f2e3d4a5b6c7d.exe`";
    assert_eq!(signature(a), signature(b));
}

#[test]
fn failing_test_files_are_the_checkouts_own_test_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for f in [
        "crates/thrust/tests/merge.rs",
        "crates/thrust/src/lib.rs",
        "tests/test_x.py",
    ] {
        std::fs::create_dir_all(root.join(f).parent().unwrap()).unwrap();
        std::fs::write(root.join(f), "").unwrap();
    }
    // Rust: where the test panicked, relative or absolute inside the checkout.
    assert_eq!(
        failing_test_files(REAL_RED, root),
        vec!["crates/thrust/tests/merge.rs".to_owned()]
    );
    let abs = format!(
        "thread 'x' (1) panicked at {}:3:5:\n",
        root.join("crates")
            .join("thrust")
            .join("tests")
            .join("merge.rs")
            .display()
    );
    assert_eq!(
        failing_test_files(&abs, root),
        vec!["crates/thrust/tests/merge.rs".to_owned()]
    );
    // A dependency's source is not the checkout's.
    assert!(failing_test_files(STALE_SNAPSHOT, root).is_empty());
    // A compile error counts only in a test file.
    assert!(failing_test_files(REAL_COMPILE, root).is_empty());
    let compile = "error[E0425]: cannot find value `x`\n  --> crates/thrust/tests/merge.rs:3:3\n  --> crates/thrust/src/lib.rs:1:1\n";
    assert_eq!(
        failing_test_files(compile, root),
        vec!["crates/thrust/tests/merge.rs".to_owned()]
    );
    // pytest; a file that is not there is left out.
    let py = "FAILED tests/test_x.py::test_a - assert 1 == 2\nFAILED tests/test_gone.py::test_b\n";
    assert_eq!(
        failing_test_files(py, root),
        vec!["tests/test_x.py".to_owned()]
    );
}

#[test]
fn classify_keeps_the_line_that_showed_it() {
    let Verdict::Infra(i) = classify(OS_ERROR_5, Path::new(GATE_WT)) else {
        panic!("not infra");
    };
    assert_eq!(i.line, "Access is denied. (os error 5)");
}

// ---- the runner --------------------------------------------------------------------------------

fn ran(exit: i32, out: &str) -> RunResult {
    RunResult {
        exit,
        output_tail: out.into(),
        timed_out: false,
    }
}

fn is_base(cwd: &Path) -> bool {
    cwd.to_string_lossy().contains(".base-")
}

/// A plain verify: `task` in the task's worktree, `base` in the base check's scratch worktree.
fn plain(calls: &Rc<RefCell<Vec<PathBuf>>>, task: RunResult, base: RunResult) -> VerifyFn<'static> {
    let calls = calls.clone();
    Box::new(move |_, cwd| {
        calls.borrow_mut().push(cwd.to_path_buf());
        if is_base(cwd) {
            base.clone()
        } else {
            task.clone()
        }
    })
}

/// The clean retry's executor: records each cwd with its CARGO_TARGET_DIR.
type EnvCalls = Rc<RefCell<Vec<(PathBuf, PathBuf)>>>;

fn with_env(calls: &EnvCalls, task: RunResult, base: RunResult) -> EnvVerifyFn<'static> {
    let calls = calls.clone();
    Box::new(move |_, cwd, env, _| {
        let dir = env
            .iter()
            .find(|(k, _)| k == &OsString::from(TARGET_DIR_ENV))
            .map(|(_, v)| PathBuf::from(v))
            .expect("the retry sets CARGO_TARGET_DIR");
        // As cargo would: the dir exists once a build ran in it.
        std::fs::create_dir_all(&dir).unwrap();
        calls.borrow_mut().push((cwd.to_path_buf(), dir));
        if is_base(cwd) {
            base.clone()
        } else {
            task.clone()
        }
    })
}

/// Where the retry must put the target dir for a verify in `cwd`.
fn assert_clean_dir(cwd: &Path, dir: &Path, main: &Path) {
    match std::env::var_os(TARGET_DIR_ENV).filter(|v| !v.is_empty()) {
        Some(shared) => {
            assert_ne!(dir, Path::new(&shared));
            assert_eq!(dir, cwd.join("target"));
        }
        None => {
            assert_eq!(
                dunce(dir.parent().unwrap()),
                dunce(&main.join(".thrust/worktrees"))
            );
            assert!(
                dir.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".target-"),
                "{dir:?}"
            );
        }
    }
}

fn opts<'a>(verify: VerifyFn<'a>, verify_env: EnvVerifyFn<'a>) -> DrainOptions<'a> {
    DrainOptions {
        verify,
        verify_env,
        // No waiting between retries here (the backoff has its own tests), and the host's free
        // disk is nobody's business.
        infra_backoff: Duration::ZERO,
        disk: DiskGuard::off(),
        ..DrainOptions::new(true)
    }
}

fn run(svc: &Service<'_>, f: &Fixture, o: DrainOptions<'_>) -> DrainReport {
    let l = match MergeLock::acquire(&f.path()).unwrap() {
        Acquire::Got(l) => l,
        Acquire::Held(h) => panic!("lock held: {h:?}"),
    };
    drain_with(svc, &l, o).unwrap()
}

/// A started worktree-mode board on `main` with one task `a`, done with one commit.
fn one_task(svc: &Service<'_>, repo: &Repo) -> (String, String, PathBuf) {
    let b = board(
        svc,
        repo,
        BoardMode::Worktree,
        Some("main"),
        &[("a", "src/a/**")],
        Some(&["check"]),
    );
    let t = task_by_key(svc, &b, "a");
    let (_, wt) = svc.start_task(&t.id, "s1", None, &repo.root).unwrap();
    write(&wt.path, "src/a/new.txt", "new\n");
    commit_all(&wt.path, "edit");
    svc.mark_review(&t.id, "s1", Some(&info(&wt.path))).unwrap();
    (b, t.id, wt.path)
}

fn item(svc: &Service<'_>, task: &str) -> MergeItem {
    merge::queue::list(svc, None)
        .unwrap()
        .into_iter()
        .rev()
        .find(|i| i.task_id == task)
        .unwrap_or_else(|| panic!("no item for {task}"))
}

fn no_fix_tasks(svc: &Service<'_>, b: &str) -> bool {
    svc.show(b)
        .unwrap()
        .tasks
        .iter()
        .all(|t| !t.key.contains("-fix-"))
}

#[test]
fn retry_then_hold_lands_after_a_clean_pass() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let (b, a, wt) = one_task(&svc, &repo);
    let calls = Rc::new(RefCell::new(Vec::new()));
    let env_calls: EnvCalls = Default::default();
    // Infra in the task's worktree twice, green at the base: a red owned by infrastructure.
    let r = run(
        &svc,
        &f,
        opts(
            plain(&calls, ran(101, OS_ERROR_5), ran(0, "ok")),
            with_env(&env_calls, ran(0, "ok"), ran(0, "ok")),
        ),
    );
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Landed, "{r:?}");
    assert!(
        it.reason
            .as_deref()
            .unwrap_or("")
            .contains("clean target dir"),
        "{:?}",
        it.reason
    );
    assert_eq!(repo.sha("refs/heads/main"), it.gate_sha.clone().unwrap());
    assert_eq!(svc.get_task(&a).unwrap().unwrap().status, TaskStatus::Done);
    assert!(no_fix_tasks(&svc, &b));
    assert_eq!(calls.borrow().len(), 3, "two runs and the base check");
    let env_calls = env_calls.borrow();
    assert_eq!(env_calls.len(), 1, "one clean run, green");
    let (cwd, dir) = &env_calls[0];
    // The worktree is gone once its work landed: compare by name.
    assert_eq!(cwd.file_name(), wt.file_name());
    assert!(!is_base(cwd));
    assert_clean_dir(cwd, dir, &repo.root);
    if std::env::var_os(TARGET_DIR_ENV).is_none_or(|v| v.is_empty()) {
        assert!(!dir.exists(), "the fresh target dir is removed");
    }
}

#[test]
fn retry_then_hold_second_infra_holds_without_fix_or_pause() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let (b, a, _) = one_task(&svc, &repo);
    let before = repo.sha("refs/heads/main");
    let calls = Rc::new(RefCell::new(Vec::new()));
    let env_calls: EnvCalls = Default::default();
    // Infra everywhere, the base check included: no base red, no fix task.
    let r = run(
        &svc,
        &f,
        opts(
            plain(&calls, ran(101, LNK1104), ran(101, STALE_XTASK_DIR)),
            with_env(&env_calls, ran(101, OS_ERROR_5), ran(101, LNK1104)),
        ),
    );
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Held, "{r:?}");
    let reason = it.reason.unwrap();
    assert!(reason.starts_with("infra:"), "{reason}");
    assert!(
        !reason.contains("os error"),
        "no output in the reason: {reason}"
    );
    assert!(r.paused.is_empty(), "infra never pauses the board: {r:?}");
    assert_eq!(
        svc.get_task(&a).unwrap().unwrap().status,
        TaskStatus::Review
    );
    assert!(no_fix_tasks(&svc, &b));
    assert_eq!(repo.sha("refs/heads/main"), before);
    assert!(
        svc.inbox("planner", &b)
            .unwrap()
            .iter()
            .any(|m| m.body.contains("held: infra"))
    );
    assert!(
        reason.contains("2 retries"),
        "the reason says how many tries it took: {reason}"
    );
    // Two clean retries, each a whole gate: the task run twice and the base check.
    let env_calls = env_calls.borrow();
    assert_eq!(env_calls.len(), 6, "{env_calls:?}");
    assert!(is_base(&env_calls[2].0) && is_base(&env_calls[5].0));
    assert_ne!(env_calls[0].1, env_calls[2].1, "the base has its own dir");
    assert_eq!(
        env_calls[0].1, env_calls[3].1,
        "the retries share the item's dirs"
    );
    for (cwd, dir) in env_calls.iter() {
        assert_clean_dir(cwd, dir, &repo.root);
    }

    // Nothing paused: a later drain runs the item again once approved.
    merge::approve(&svc, &a).unwrap();
    run(
        &svc,
        &f,
        opts(
            plain(&calls, ran(0, "ok"), ran(0, "ok")),
            with_env(&EnvCalls::default(), ran(0, "ok"), ran(0, "ok")),
        ),
    );
    assert_eq!(item(&svc, &a).state, ItemState::Landed);
}

#[test]
fn retry_then_hold_owned_infra_twice_holds() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let (b, a, _) = one_task(&svc, &repo);
    let calls = Rc::new(RefCell::new(Vec::new()));
    let env_calls: EnvCalls = Default::default();
    run(
        &svc,
        &f,
        opts(
            plain(&calls, ran(101, STALE_FIXTURE), ran(0, "ok")),
            with_env(&env_calls, ran(101, STALE_SNAPSHOT), ran(0, "ok")),
        ),
    );
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Held);
    assert!(it.reason.unwrap().starts_with("infra:"));
    assert!(no_fix_tasks(&svc, &b));
    // The base was green and stays cached: the clean gates ran only in the task's worktree,
    // twice (one retry each, the task run and its rerun).
    assert_eq!(env_calls.borrow().len(), 4);
    assert!(env_calls.borrow().iter().all(|(c, _)| !is_base(c)));
}

#[test]
fn retry_then_hold_real_red_after_the_retry_makes_a_fix_task() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let (b, a, _) = one_task(&svc, &repo);
    let calls = Rc::new(RefCell::new(Vec::new()));
    let env_calls: EnvCalls = Default::default();
    run(
        &svc,
        &f,
        opts(
            plain(&calls, ran(101, LNK1104), ran(0, "ok")),
            with_env(&env_calls, ran(101, REAL_RED), ran(0, "ok")),
        ),
    );
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Red);
    assert_eq!(it.reason.as_deref(), Some("gate_red → a-fix-1"));
    let fix = task_by_key(&svc, &b, "a-fix-1");
    assert!(fix.note.unwrap().contains("left: Held"));
}

#[test]
fn retry_then_hold_real_red_is_unchanged() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let (b, a, _) = one_task(&svc, &repo);
    let calls = Rc::new(RefCell::new(Vec::new()));
    let env_calls: EnvCalls = Default::default();
    run(
        &svc,
        &f,
        opts(
            plain(&calls, ran(101, REAL_RED), ran(0, "ok")),
            with_env(&env_calls, ran(0, "ok"), ran(0, "ok")),
        ),
    );
    assert_eq!(item(&svc, &a).state, ItemState::Red);
    assert!(task_by_key(&svc, &b, "a-fix-1").note.is_some());
    assert!(env_calls.borrow().is_empty(), "no retry for a real red");
}

#[test]
fn a_plain_timeout_goes_on_in_the_same_target_dir() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let (b, a, _) = one_task(&svc, &repo);
    let calls = Rc::new(RefCell::new(Vec::<PathBuf>::new()));
    let env_calls: EnvCalls = Default::default();
    // Killed at its time limit, with no build lock held: what it built is good, and the retry
    // goes on from there.
    let mut results = vec![ran(0, "ok"), ran(124, "timed out after 1200000ms")];
    let seen = calls.clone();
    let verify: VerifyFn<'static> = Box::new(move |_, cwd| {
        seen.borrow_mut().push(cwd.to_path_buf());
        results.pop().expect("one run and one retry")
    });
    let r = run(
        &svc,
        &f,
        opts(verify, with_env(&env_calls, ran(0, "ok"), ran(0, "ok"))),
    );
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Landed, "{r:?}");
    assert!(
        it.reason
            .as_deref()
            .unwrap_or("")
            .contains("green on the retry"),
        "{:?}",
        it.reason
    );
    assert_eq!(calls.borrow().len(), 2, "one run and its retry");
    assert!(env_calls.borrow().is_empty(), "no clean target dir");
    assert!(no_fix_tasks(&svc, &b));
    assert!(
        svc.list_evidence(&a)
            .unwrap()
            .iter()
            .any(|e| e.data["infra"] == serde_json::json!("timeout")),
        "the retry is recorded as infra"
    );
}

#[test]
fn env_failure_twice_holds_without_fix() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let (b, a, _) = one_task(&svc, &repo);
    let before = repo.sha("refs/heads/main");
    let calls = Rc::new(RefCell::new(Vec::new()));
    let env_calls: EnvCalls = Default::default();
    let r = run(
        &svc,
        &f,
        opts(
            plain(&calls, ran(127, "missing"), ran(0, "ok")),
            with_env(&env_calls, ran(127, "missing"), ran(0, "ok")),
        ),
    );
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Held, "{r:?}");
    let reason = it.reason.unwrap();
    assert!(reason.contains("127"), "{reason}");
    assert!(reason.contains("clean target dir"), "{reason}");
    assert_eq!(env_calls.borrow().len(), 1, "one retry only");
    assert!(no_fix_tasks(&svc, &b));
    assert!(r.paused.is_empty());
    assert_eq!(
        svc.get_task(&a).unwrap().unwrap().status,
        TaskStatus::Review
    );
    assert_eq!(repo.sha("refs/heads/main"), before);
}

#[test]
fn out_of_memory_red_retries_and_never_makes_a_fix() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let (b, a, _) = one_task(&svc, &repo);
    let calls = Rc::new(RefCell::new(Vec::new()));
    let env_calls: EnvCalls = Default::default();
    run(
        &svc,
        &f,
        opts(
            plain(&calls, ran(101, OOM_ALLOC), ran(0, "ok")),
            with_env(&env_calls, ran(101, OOM_KILLED), ran(0, "ok")),
        ),
    );
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Held);
    let reason = it.reason.unwrap();
    assert!(reason.starts_with("infra:"), "{reason}");
    assert!(reason.contains("out of memory"), "{reason}");
    assert!(no_fix_tasks(&svc, &b));
}

#[test]
fn real_verify_env_sets_the_variable_on_the_child() {
    let dir = tempfile::tempdir().unwrap();
    let argv: Vec<String> = if cfg!(windows) {
        &["cmd", "/c", "echo", "%CARGO_TARGET_DIR%"][..]
    } else {
        &["sh", "-c", "echo \"$CARGO_TARGET_DIR\"; exit 3"][..]
    }
    .iter()
    .map(|s| s.to_string())
    .collect();
    let env = [(
        OsString::from(TARGET_DIR_ENV),
        OsString::from("clean-target-marker"),
    )];
    let r = real_verify_env(
        &argv,
        dir.path(),
        &env,
        Duration::from_secs(30),
        &AtomicBool::new(false),
    );
    assert!(r.output_tail.contains("clean-target-marker"), "{r:?}");
    assert_eq!(r.exit, if cfg!(windows) { 0 } else { 3 });
    // Cancelled before it starts: nothing runs.
    let r = real_verify_env(
        &argv,
        dir.path(),
        &env,
        Duration::from_secs(30),
        &AtomicBool::new(true),
    );
    assert_eq!(r.exit, thrust_board::proc::EXIT_CANCELLED);
}

// ---- retries, backoff, timeouts, disk -----------------------------------------------------------

/// A clean-retry executor that is infra for the first `bad` runs in the task's worktree and green
/// after, and green at the base.
fn infra_then_green(
    bad: usize,
    out: &'static str,
    seen: &Rc<RefCell<usize>>,
) -> EnvVerifyFn<'static> {
    let seen = seen.clone();
    Box::new(move |_, cwd, _, _| {
        if is_base(cwd) {
            return ran(0, "ok");
        }
        *seen.borrow_mut() += 1;
        if *seen.borrow() <= bad {
            ran(101, out)
        } else {
            ran(0, "ok")
        }
    })
}

#[test]
fn a_second_retry_lands_when_the_first_is_still_infra() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let (b, a, _) = one_task(&svc, &repo);
    let calls = Rc::new(RefCell::new(Vec::new()));
    let seen = Rc::new(RefCell::new(0));
    // First try and the first retry are infra (the task run and its rerun each), the second
    // retry is green.
    let r = run(
        &svc,
        &f,
        opts(
            plain(&calls, ran(101, LNK1108), ran(0, "ok")),
            infra_then_green(2, LNK1318, &seen),
        ),
    );
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Landed, "{r:?}");
    assert!(no_fix_tasks(&svc, &b));
    assert_eq!(
        *seen.borrow(),
        3,
        "two infra runs in the first retry, one green in the second"
    );
    let recorded: Vec<_> = svc
        .list_evidence(&a)
        .unwrap()
        .into_iter()
        .filter(|e| e.data["infra"] == serde_json::json!("linker_resources"))
        .map(|e| e.data["retries"].clone())
        .collect();
    assert_eq!(
        recorded,
        vec![serde_json::json!(0), serde_json::json!(1)],
        "each failed try is recorded with the retries used before it"
    );
}

#[test]
fn infra_is_retried_at_most_twice() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let (b, a, _) = one_task(&svc, &repo);
    let calls = Rc::new(RefCell::new(Vec::new()));
    let seen = Rc::new(RefCell::new(0));
    run(
        &svc,
        &f,
        opts(
            plain(&calls, ran(101, STALE_TMP), ran(0, "ok")),
            infra_then_green(usize::MAX, STALE_TMP, &seen),
        ),
    );
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Held);
    let reason = it.reason.unwrap();
    assert!(reason.starts_with("infra:"), "{reason}");
    assert!(reason.contains("2 retries"), "{reason}");
    assert!(reason.contains("/tmp"), "{reason}");
    assert!(no_fix_tasks(&svc, &b));
    assert_eq!(
        *seen.borrow(),
        4,
        "the task run and its rerun, in each of two retries"
    );
}

#[test]
fn retries_wait_with_a_doubling_backoff() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let (_, a, _) = one_task(&svc, &repo);
    let calls = Rc::new(RefCell::new(Vec::new()));
    let seen = Rc::new(RefCell::new(0));
    let mut o = opts(
        plain(&calls, ran(101, LNK1104), ran(0, "ok")),
        infra_then_green(usize::MAX, LNK1104, &seen),
    );
    o.infra_backoff = Duration::from_millis(200);
    let t = std::time::Instant::now();
    run(&svc, &f, o);
    // 200 ms before the first retry, 400 ms before the second.
    assert!(
        t.elapsed() >= Duration::from_millis(600),
        "{:?}",
        t.elapsed()
    );
    assert_eq!(item(&svc, &a).state, ItemState::Held);
}

#[test]
fn a_stop_ends_the_backoff_and_leaves_the_item_for_the_next_drain() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let (_, a, _) = one_task(&svc, &repo);
    let calls = Rc::new(RefCell::new(Vec::new()));
    let seen = Rc::new(RefCell::new(0));
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let mut o = opts(
        plain(&calls, ran(101, LNK1104), ran(0, "ok")),
        infra_then_green(usize::MAX, LNK1104, &seen),
    );
    o.infra_backoff = Duration::from_secs(60);
    o.stop = Some(stop.clone());
    let flag = stop.clone();
    let h = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
    });
    let t = std::time::Instant::now();
    let r = run(&svc, &f, o);
    h.join().unwrap();
    assert!(t.elapsed() < Duration::from_secs(30), "{:?}", t.elapsed());
    assert_eq!(r.stopped.as_deref(), Some("stopped"), "{r:?}");
    assert_eq!(*seen.borrow(), 0, "no retry ran");
    // Left running: the next drain recovers it.
    assert_eq!(item(&svc, &a).state, ItemState::Running);
}

#[test]
fn a_timeout_with_a_held_build_lock_is_retried_then_held_as_infra() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let (b, a, _) = one_task(&svc, &repo);
    let calls = Rc::new(RefCell::new(Vec::new()));
    let env_calls: EnvCalls = Default::default();
    let r = run(
        &svc,
        &f,
        opts(
            plain(&calls, ran(EXIT_TIMEOUT, LOCK_TIMEOUT), ran(0, "ok")),
            with_env(&env_calls, ran(EXIT_TIMEOUT, LOCK_TIMEOUT), ran(0, "ok")),
        ),
    );
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Held, "{r:?}");
    let reason = it.reason.unwrap();
    assert!(reason.starts_with("infra:"), "{reason}");
    assert!(reason.contains("build-dir lock"), "{reason}");
    assert!(no_fix_tasks(&svc, &b));
    assert!(r.paused.is_empty());
    assert_eq!(calls.borrow().len(), 1, "a timeout is not rerun as a red");
    assert_eq!(env_calls.borrow().len(), 2, "two retries");
    assert!(
        svc.list_evidence(&a)
            .unwrap()
            .iter()
            .any(|e| e.data["infra"] == serde_json::json!("build_lock")),
    );
}

#[test]
fn a_hung_check_is_killed_at_its_timeout_and_reads_as_infra() {
    let dir = tempfile::tempdir().unwrap();
    let argv: Vec<String> = if cfg!(windows) {
        [
            "powershell",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Start-Sleep 60",
        ]
    } else {
        ["sh", "-c", "sleep 60", "", ""]
    }
    .iter()
    .filter(|s| !s.is_empty())
    .map(|s| s.to_string())
    .collect();
    let t = std::time::Instant::now();
    let r = thrust_board::service::merge::runner::real_verify(
        &argv,
        dir.path(),
        Duration::from_millis(500),
    );
    assert!(t.elapsed() < Duration::from_secs(30), "{:?}", t.elapsed());
    assert!(r.timed_out, "{r:?}");
    assert_eq!(r.exit, EXIT_TIMEOUT);
    assert!(
        matches!(
            classify(&r.output_tail, dir.path()),
            Verdict::Infra(i) if i.kind == InfraKind::Timeout
        ),
        "{}",
        r.output_tail
    );
}

#[test]
fn low_disk_starts_no_gate_and_leaves_the_queue_alone() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let (b, a, _) = one_task(&svc, &repo);
    let calls = Rc::new(RefCell::new(Vec::new()));
    let gib = 1u64 << 30;
    let mut o = opts(
        plain(&calls, ran(0, "ok"), ran(0, "ok")),
        with_env(&EnvCalls::default(), ran(0, "ok"), ran(0, "ok")),
    );
    o.disk = DiskGuard::with_probe(10 * gib, std::sync::Arc::new(move |_| Some(gib)));
    let r = run(&svc, &f, o);
    let why = r.stopped.clone().expect("the drain says why it stopped");
    assert!(why.starts_with("waiting: low disk"), "{why}");
    assert!(r.items.is_empty(), "{r:?}");
    assert!(calls.borrow().is_empty(), "no verify ran");
    assert_eq!(item(&svc, &a).state, ItemState::Queued);
    assert!(no_fix_tasks(&svc, &b));

    // Space freed: the same item goes through.
    let mut o = opts(
        plain(&calls, ran(0, "ok"), ran(0, "ok")),
        with_env(&EnvCalls::default(), ran(0, "ok"), ran(0, "ok")),
    );
    o.disk = DiskGuard::with_probe(10 * gib, std::sync::Arc::new(move |_| Some(64 * gib)));
    run(&svc, &f, o);
    assert_eq!(item(&svc, &a).state, ItemState::Landed);
}
