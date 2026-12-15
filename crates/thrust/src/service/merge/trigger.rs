//! The hook trigger (spec §5): `TaskCompleted` and `Stop` start `thrust merge run --once`,
//! detached, when a worktree-mode board has queued items. The merge lock makes extra triggers
//! cheap no-ops.

use std::path::Path;
use std::process::{Command, Stdio};

use thrust_store::Store;

/// Whether any worktree-mode board has a queued item.
pub fn has_queued(store: &Store) -> bool {
    store
        .read(|c| {
            Ok(c.query_row(
                "SELECT EXISTS (SELECT 1 FROM merge_items m JOIN boards b ON b.id = m.board_id
                   WHERE m.state = 'queued' AND b.mode = 'worktree'
                     AND b.status IN ('draft','running','paused'))",
                [],
                |r| r.get::<_, bool>(0),
            )?)
        })
        .unwrap_or(false)
}

/// Spawns `thrust merge run --once` detached when there is queued work. Best effort: returns
/// whether a runner was started. Only the `thrust` binary spawns itself (never a test harness).
pub fn maybe_spawn(store: &Store) -> bool {
    if !has_queued(store) {
        return false;
    }
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    if exe.file_stem().and_then(|s| s.to_str()) != Some("thrust") {
        return false;
    }
    spawn_detached(&exe, store.path()).is_ok()
}

/// The runner keeps only the DB it drains: a hook's `THRUST_HEADLESS` and `THRUST_SESSION` would
/// reach the merge gate's verify commands, and `THRUST_SESSION` marks a process as that
/// session's, for orphan recovery to kill.
fn command(exe: &Path, db: &Path) -> Command {
    let mut cmd = Command::new(exe);
    cmd.args(["merge", "run", "--once"])
        .env("THRUST_BOARD_DB", db)
        .env_remove("THRUST_HEADLESS")
        .env_remove("THRUST_SESSION")
        .current_dir(db.parent().unwrap_or_else(|| Path::new(".")))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

#[cfg(windows)]
fn spawn_detached(exe: &Path, db: &Path) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    // CreateProcess runs with bInheritHandles=TRUE, so every inheritable handle of this hook
    // would reach the runner; the hook's own stdio pipes are, and Claude Code reads them to
    // EOF. Clear the flag on them first: the runner gets fresh null handles anyway.
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
        for h in [
            std::io::stdin().as_raw_handle(),
            std::io::stdout().as_raw_handle(),
            std::io::stderr().as_raw_handle(),
        ] {
            if !h.is_null() {
                // SAFETY: a handle this process owns; only its inherit flag changes.
                unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0) };
            }
        }
    }
    // Out of the session's job object when it allows it, so the runner outlives the hook.
    let first = command(exe, db)
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB)
        .spawn();
    match first {
        Ok(_) => Ok(()),
        Err(_) => command(exe, db)
            .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
            .spawn()
            .map(|_| ()),
    }
}

#[cfg(unix)]
fn spawn_detached(exe: &Path, db: &Path) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    let mut cmd = command(exe, db);
    // SAFETY: setsid is async-signal-safe and touches no memory of the parent.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.spawn().map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_runner_drops_session_env() {
        let cmd = command(Path::new("thrust"), Path::new("/x/board.sqlite"));
        let envs: Vec<_> = cmd.get_envs().collect();
        for k in ["THRUST_HEADLESS", "THRUST_SESSION"] {
            assert!(envs.contains(&(k.as_ref(), None)), "{k}: {envs:?}");
        }
        assert!(
            envs.contains(&("THRUST_BOARD_DB".as_ref(), Some("/x/board.sqlite".as_ref()))),
            "{envs:?}"
        );
    }
}
