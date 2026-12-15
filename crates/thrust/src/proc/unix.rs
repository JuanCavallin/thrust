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

    /// The summed `VmRSS` of every process in the group, scanning `/proc/*/stat`. `None` when
    /// no member is found (the group is gone) or `/proc` cannot be read.
    #[cfg(target_os = "linux")]
    pub(super) fn memory_bytes(&self) -> Option<u64> {
        let mut total = 0u64;
        for entry in std::fs::read_dir("/proc").ok()?.flatten() {
            let name = entry.file_name();
            let Some(pid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            // A process may exit between the listing and the reads: skip it.
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                continue;
            };
            if stat_pgid(&stat) != Some(self.pgid) {
                continue;
            }
            let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/status")) else {
                continue;
            };
            if let Some(kb) = status_vm_rss_kb(&status) {
                total = total.saturating_add(kb.saturating_mul(1024));
            }
        }
        (total > 0).then_some(total)
    }

    /// No cheap per-group memory without `/proc`.
    #[cfg(not(target_os = "linux"))]
    pub(super) fn memory_bytes(&self) -> Option<u64> {
        None
    }
}

/// The pgrp field of a `/proc/<pid>/stat` line. The command name may hold spaces and
/// parentheses, so the fields are read after its last `)`: state, ppid, pgrp.
#[cfg(any(target_os = "linux", test))]
pub(super) fn stat_pgid(stat: &str) -> Option<libc::pid_t> {
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(2)?.parse().ok()
}

/// `VmRSS` in kB from `/proc/<pid>/status` (absent for a zombie or kernel thread).
#[cfg(any(target_os = "linux", test))]
pub(super) fn status_vm_rss_kb(status: &str) -> Option<u64> {
    status
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_parsers() {
        assert_eq!(stat_pgid("42 (a) b) S 1 77 77 0 -1"), Some(77));
        assert_eq!(stat_pgid("42 (sh) S 1"), None);
        assert_eq!(stat_pgid("garbage"), None);
        let status = "Name:\tsh\nVmPeak:\t  9000 kB\nVmRSS:\t    1234 kB\nThreads:\t1\n";
        assert_eq!(status_vm_rss_kb(status), Some(1234));
        assert_eq!(status_vm_rss_kb("Name:\tkworker\n"), None);
    }
}
