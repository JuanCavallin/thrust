//! Windows: the child is created suspended, put in a Job Object with
//! `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, then resumed.
//!
//! Race choice: creating it suspended (rather than assigning right after a normal spawn)
//! means the child cannot start a grandchild before it is in the job, so nothing escapes the
//! kill. std does not hand back the primary thread handle, so the threads are resumed by
//! enumerating them with Toolhelp. Nested jobs (Windows 8+) let this work when `thrust` itself
//! already runs inside a job, as it does under CI and many terminals.

use std::io;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
};

/// The child's process tree. Dropping it closes the job, which kills what is left.
pub(super) struct Tree {
    job: HANDLE,
}

impl Tree {
    pub(super) fn kill(&self) {
        // SAFETY: `job` is a valid job handle owned by this value until drop.
        unsafe { TerminateJobObject(self.job, 1) };
    }

    /// The job's peak committed memory (`PeakJobMemoryUsed`): Windows keeps no current total
    /// for a job, and the peak is an upper estimate. `None` when the query fails or is 0.
    pub(super) fn memory_bytes(&self) -> Option<u64> {
        // SAFETY: a zeroed JOBOBJECT_EXTENDED_LIMIT_INFORMATION is a valid out-parameter.
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `job` is valid until drop; `info` lives across the call and the size matches
        // the information class.
        let ok = unsafe {
            QueryInformationJobObject(
                self.job,
                JobObjectExtendedLimitInformation,
                (&mut info as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                std::ptr::null_mut(),
            )
        };
        let peak = u64::try_from(info.PeakJobMemoryUsed).ok()?;
        (ok != 0 && peak > 0).then_some(peak)
    }
}

// SAFETY: a job handle may be used from any thread; TerminateJobObject and CloseHandle are
// thread-safe, and the handle is closed only in drop.
unsafe impl Send for Tree {}
unsafe impl Sync for Tree {}

pub(super) fn kill_orphan_group(_pid: u32, _session: &str) -> bool {
    false
}

impl Drop for Tree {
    fn drop(&mut self) {
        // SAFETY: closed exactly once; KILL_ON_JOB_CLOSE ends any process still in the job.
        unsafe { CloseHandle(self.job) };
    }
}

fn new_job() -> io::Result<Tree> {
    // SAFETY: null attributes and name are allowed; the handle is checked before use.
    let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if job.is_null() {
        return Err(io::Error::last_os_error());
    }
    let tree = Tree { job };
    // SAFETY: a zeroed JOBOBJECT_EXTENDED_LIMIT_INFORMATION is a valid "no limits" value.
    let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: `info` lives across the call and the size matches the information class.
    let ok = unsafe {
        SetInformationJobObject(
            tree.job,
            JobObjectExtendedLimitInformation,
            (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(tree)
}

pub(super) fn spawn(cmd: &mut Command) -> io::Result<(Child, Tree)> {
    let tree = new_job()?;
    cmd.creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW);
    let mut child = cmd.spawn()?;
    // SAFETY: both handles are valid; the child is suspended, so it has run no code yet.
    let assigned = unsafe { AssignProcessToJobObject(tree.job, child.as_raw_handle()) };
    let started = if assigned == 0 {
        Err(io::Error::last_os_error())
    } else {
        resume(child.id())
    };
    if let Err(e) = started {
        // Never let a process outside the job run: fail the spawn instead.
        let _ = child.kill();
        let _ = child.wait();
        return Err(e);
    }
    Ok((child, tree))
}

/// Resume every thread of `pid` (a suspended new process has exactly one).
///
/// Cost: the Toolhelp snapshot lists every thread on the system (about 1 ms). Fine for verify
/// and runner spawns; keep it off hot paths such as the PreToolUse gate, which spawns nothing.
fn resume(pid: u32) -> io::Result<()> {
    // SAFETY: the snapshot handle is checked and closed below.
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snap == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: zeroed THREADENTRY32 with dwSize set is what Thread32First expects.
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
    let mut resumed = 0;
    let mut error = None;
    // SAFETY: `snap` is a valid snapshot and `entry` is a properly sized out-parameter.
    let mut more = unsafe { Thread32First(snap, &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == pid {
            // SAFETY: the thread handle is checked and closed.
            unsafe {
                let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                if thread.is_null() {
                    error = Some(io::Error::last_os_error());
                } else {
                    if ResumeThread(thread) == u32::MAX {
                        error = Some(io::Error::last_os_error());
                    } else {
                        resumed += 1;
                    }
                    CloseHandle(thread);
                }
            }
        }
        // SAFETY: as for Thread32First.
        more = unsafe { Thread32Next(snap, &mut entry) } != 0;
    }
    // SAFETY: closed exactly once.
    unsafe { CloseHandle(snap) };
    match (resumed, error) {
        (0, Some(e)) => Err(e),
        (0, None) => Err(io::Error::other("no thread to resume")),
        _ => Ok(()),
    }
}

pub(super) fn is_runnable(path: &Path) -> bool {
    path.is_file()
}

pub(super) fn pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, GetLastError, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: the handle is checked and closed; `code` is a valid out-parameter.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            // A protected process exists but refuses even a limited query.
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        let mut code = 0u32;
        let ok = GetExitCodeProcess(h, &mut code);
        CloseHandle(h);
        ok != 0 && code == STILL_ACTIVE as u32
    }
}
