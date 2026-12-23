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

    /// The summed resident size of every process in the group.
    #[cfg(target_os = "macos")]
    pub(super) fn memory_bytes(&self) -> Option<u64> {
        let total = mac::group_pids(self.pgid)?
            .into_iter()
            .filter_map(mac::resident_bytes)
            .fold(0u64, u64::saturating_add);
        (total > 0).then_some(total)
    }

    /// No cheap per-group memory on other systems.
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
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

/// As on Linux, from `KERN_PROCARGS2`. macOS leaves the environment out for its own protected
/// programs; those are never proven, so never killed.
#[cfg(target_os = "macos")]
fn is_session(pid: libc::pid_t, session: &str) -> bool {
    mac::procargs(pid).is_some_and(|buf| {
        let want = format!("THRUST_SESSION={session}");
        !session.is_empty()
            && procargs_env(&buf)
                .is_some_and(|env| env.split(|&b| b == 0).any(|kv| kv == want.as_bytes()))
    })
}

/// The environment part of a `KERN_PROCARGS2` buffer: `argc` (a C int), the executable's path,
/// NUL padding, `argc` NUL-terminated arguments, then the variables.
#[cfg(any(target_os = "macos", test))]
fn procargs_env(buf: &[u8]) -> Option<&[u8]> {
    let (argc, rest) = buf.split_first_chunk::<4>()?;
    let argc = usize::try_from(i32::from_ne_bytes(*argc)).ok()?;
    let path_end = rest.iter().position(|&b| b == 0)?;
    let mut rest = &rest[path_end..];
    rest = &rest[rest.iter().position(|&b| b != 0)?..];
    for _ in 0..argc {
        rest = &rest[rest.iter().position(|&b| b == 0)? + 1..];
    }
    Some(rest)
}

/// libproc and sysctl reads; each is `None` when the process is gone or not ours.
#[cfg(target_os = "macos")]
mod mac {
    /// `sys/proc_info.h`; not in the libc crate.
    const PROC_PGRP_ONLY: u32 = 2;

    pub(super) fn group_pids(pgid: libc::pid_t) -> Option<Vec<libc::pid_t>> {
        const SIZE: usize = std::mem::size_of::<libc::pid_t>();
        let group = u32::try_from(pgid).ok()?;
        let mut pids = vec![0 as libc::pid_t; 256];
        loop {
            let bytes = libc::c_int::try_from(pids.len() * SIZE).ok()?;
            // SAFETY: `pids` holds `bytes` writable bytes.
            let got = unsafe {
                libc::proc_listpids(PROC_PGRP_ONLY, group, pids.as_mut_ptr().cast(), bytes)
            };
            let n = usize::try_from(got).ok()? / SIZE;
            // A full buffer may have cut the list.
            if n < pids.len() {
                pids.truncate(n);
                pids.retain(|&p| p > 0);
                return Some(pids);
            }
            pids.resize(pids.len() * 2, 0);
        }
    }

    pub(super) fn resident_bytes(pid: libc::pid_t) -> Option<u64> {
        // SAFETY: proc_taskinfo is plain data that proc_pidinfo fills.
        let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
        let size = libc::c_int::try_from(std::mem::size_of_val(&info)).ok()?;
        // SAFETY: `info` holds `size` writable bytes.
        let got = unsafe {
            libc::proc_pidinfo(pid, libc::PROC_PIDTASKINFO, 0, (&raw mut info).cast(), size)
        };
        (got == size).then_some(info.pti_resident_size)
    }

    pub(super) fn procargs(pid: libc::pid_t) -> Option<Vec<u8>> {
        // KERN_ARGMAX bounds it; 1 MiB is the value on every current macOS.
        let mut buf = vec![0u8; 1 << 20];
        let mut len: libc::size_t = buf.len();
        let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
        // SAFETY: `name` has three entries, `buf` holds `len` writable bytes; no new value.
        let rc = unsafe {
            libc::sysctl(
                name.as_mut_ptr(),
                3,
                buf.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        (rc == 0).then(|| {
            buf.truncate(len);
            buf
        })
    }
}

/// No identity proof on other systems: never kill.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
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
    fn procargs_environment_starts_after_the_arguments() {
        let mut buf = 2i32.to_ne_bytes().to_vec();
        // An argument that looks like the variable is not the variable.
        buf.extend(b"/bin/x\0\0\0\0x\0THRUST_SESSION=arg\0A=1\0THRUST_SESSION=s1\0\0");
        let env = procargs_env(&buf).unwrap();
        assert_eq!(env, b"A=1\0THRUST_SESSION=s1\0\0");
        assert_eq!(procargs_env(b"\x01"), None);
        assert_eq!(procargs_env(&[5, 0, 0, 0, b'x', 0, b'x', 0]), None);
        assert_eq!(procargs_env(&(-1i32).to_ne_bytes()), None);
    }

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
