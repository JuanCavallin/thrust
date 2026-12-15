//! Unix: the child leads a new process group, and the tree is killed with `killpg(SIGKILL)`.
//!
//! After a normal exit the group is killed too, so a grandchild cannot outlive the run (the
//! same as `KILL_ON_JOB_CLOSE` on Windows). The pgid could in theory be reused once the whole
//! group is gone; that needs a new process to take the pid and lead a group within
//! milliseconds, which is accepted.
//!
//! Known gap: a descendant that calls `setsid` or `setpgid` leaves the group and escapes
//! `killpg`. Unix has no portable equivalent of a Job Object; the spec accepts this.

use std::io;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command};

pub(super) struct Tree {
    pgid: libc::pid_t,
}

impl Tree {
    pub(super) fn kill(&self) {
        // SAFETY: killpg has no memory-safety preconditions; ESRCH (group gone) is fine.
        unsafe { libc::killpg(self.pgid, libc::SIGKILL) };
    }
}

pub(super) fn kill_orphan_group(pid: u32, session: &str) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: getpgid has no memory-safety preconditions.
    if pid <= 1 || unsafe { libc::getpgid(pid) } != pid || !is_session(pid, session) {
        return false;
    }
    // SAFETY: killpg has no memory-safety preconditions.
    unsafe { libc::killpg(pid, libc::SIGKILL) == 0 }
}

/// Whether `pid`'s environment holds exactly `THRUST_SESSION=<session>`.
#[cfg(target_os = "linux")]
fn is_session(pid: libc::pid_t, session: &str) -> bool {
    let Ok(env) = std::fs::read(format!("/proc/{pid}/environ")) else {
        return false;
    };
    let want = format!("THRUST_SESSION={session}");
    !session.is_empty() && env.split(|&b| b == 0).any(|kv| kv == want.as_bytes())
}

/// No identity proof without `/proc`: never kill.
#[cfg(not(target_os = "linux"))]
fn is_session(_pid: libc::pid_t, _session: &str) -> bool {
    false
}

pub(super) fn spawn(cmd: &mut Command) -> io::Result<(Child, Tree)> {
    cmd.process_group(0);
    let child = cmd.spawn()?;
    let pgid = libc::pid_t::try_from(child.id()).map_err(io::Error::other)?;
    Ok((child, Tree { pgid }))
}

pub(super) fn is_runnable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

pub(super) fn pid_alive(pid: u32) -> bool {
    // pid 0 would address our own process group.
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    // A zombie still answers signal 0. Killed grandchildren are reparented to init, which
    // reaps them; in a container without a reaping init they would read as alive.
    // SAFETY: signal 0 only checks for existence.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return true;
    }
    // EPERM: the process exists but belongs to another user.
    io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}
