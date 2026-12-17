//! Windows companion, one process. Claude starts it with piped stdin and stdout (the inherited
//! pipes of $.process.open are its only connection: no socket, credentials, named shared files
//! or second agent). It swaps its hidden console for a new visible window and ends when stdin
//! closes, `/close` is typed, or the process that opened it dies. The opener is watched on a
//! thread because the pipes alone do not end it: other processes can hold copies of the write ends.
use std::fs::OpenOptions;
use std::io::{self, BufRead, Write};

pub(super) fn run(argv: &[String]) -> i32 {
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_CHAR, FILE_TYPE_PIPE, GetFileType};
    use windows_sys::Win32::System::Console::{
        AllocConsole, FreeConsole, GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE,
        STD_OUTPUT_HANDLE, SetStdHandle,
    };
    use windows_sys::Win32::System::Threading::{INFINITE, WaitForSingleObject};

    if argv.len() != 2 {
        return 2;
    }
    // Swapping consoles would cut a terminal-started viewer off from its own output.
    // SAFETY: plain queries of this process's standard output handle.
    if unsafe { GetFileType(GetStdHandle(STD_OUTPUT_HANDLE)) } != FILE_TYPE_PIPE {
        eprintln!("viewer: stdout must be a pipe");
        return 2;
    }
    let opener = match opener() {
        Opener::Gone => return 0,
        Opener::Watch(h) => Some(h),
        Opener::Unknown => None,
    };
    // AllocConsole points the standard handles at the new window, so the pipes are put back.
    // Handles that are consoles die with the old one and are left to the new one; they are
    // told apart now, as a dead console handle no longer reads as one after the swap.
    let std_handles = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].map(|id| {
        // SAFETY: plain queries of this process's standard handles.
        let h = unsafe { GetStdHandle(id) };
        (id, h, unsafe { GetFileType(h) } != FILE_TYPE_CHAR)
    });
    // A process started without a console (DETACHED_PROCESS) has none to free, so only a
    // failed AllocConsole is fatal.
    // SAFETY: no console handle is held across the swap.
    unsafe { FreeConsole() };
    // SAFETY: called with no console attached.
    if unsafe { AllocConsole() } == 0 {
        eprintln!("viewer: {}", io::Error::last_os_error());
        return 1;
    }
    for (id, h, keep) in std_handles {
        if keep {
            // SAFETY: `h` is a valid non-console handle of this process, which survives the swap.
            unsafe { SetStdHandle(id, h) };
        }
    }
    if let Some(h) = opener {
        let h = h as usize;
        std::thread::spawn(move || {
            // SAFETY: the handle was opened with SYNCHRONIZE and lives as long as the process.
            unsafe { WaitForSingleObject(h as _, INFINITE) };
            std::process::exit(0);
        });
    }
    match console() {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("viewer: {e}");
            1
        }
    }
}

/// This process's parent, the viewer's opener.
enum Opener {
    /// A waitable handle to it, kept open for the life of the process by the thread that
    /// watches it.
    Watch(windows_sys::Win32::Foundation::HANDLE),
    /// It has already exited: no such process, or its pid now names a newer process.
    Gone,
    /// It cannot be looked up or opened, so nothing is watched.
    Unknown,
}

fn opener() -> Opener {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INVALID_PARAMETER, FILETIME, GetLastError, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE,
    };

    let me = std::process::id();
    // SAFETY: the snapshot handle is checked and closed; `entry` is sized as the API requires.
    let parent = unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return Opener::Unknown;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut found = None;
        let mut ok = Process32FirstW(snap, &mut entry);
        while ok != 0 {
            if entry.th32ProcessID == me {
                found = Some(entry.th32ParentProcessID);
                break;
            }
            ok = Process32NextW(snap, &mut entry);
        }
        CloseHandle(snap);
        match found {
            Some(pid) => pid,
            None => return Opener::Unknown,
        }
    };
    let created = |h| {
        let zero = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut c, mut e, mut k, mut u) = (zero, zero, zero, zero);
        // SAFETY: `h` is a valid process handle; all four are valid out-parameters.
        let ok = unsafe { GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) };
        (ok != 0).then(|| (u64::from(c.dwHighDateTime) << 32) | u64::from(c.dwLowDateTime))
    };
    // SAFETY: the handle is checked; it is handed to the caller, or closed on reuse.
    let h = unsafe {
        OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            parent,
        )
    };
    if h.is_null() {
        // SAFETY: reads this thread's last error, set by the failed OpenProcess.
        return if unsafe { GetLastError() } == ERROR_INVALID_PARAMETER {
            Opener::Gone
        } else {
            Opener::Unknown
        };
    }
    // SAFETY: the pseudo handle needs no closing.
    let mine = created(unsafe { GetCurrentProcess() });
    match (created(h), mine) {
        (Some(p), Some(m)) if p > m => {
            // SAFETY: closed exactly once.
            unsafe { CloseHandle(h) };
            Opener::Gone
        }
        _ => Opener::Watch(h),
    }
}

fn console() -> io::Result<()> {
    let input = OpenOptions::new().read(true).write(true).open("CONIN$")?;
    let mut out = OpenOptions::new().read(true).write(true).open("CONOUT$")?;
    writeln!(out, "THRUST  |  /close to leave this view")?;
    println!("ready");
    io::stdout().flush()?;
    std::thread::spawn(move || {
        for line in io::BufReader::new(input).lines().map_while(Result::ok) {
            if line.trim() == "/close" {
                break;
            }
            if !line.trim().is_empty() && line.len() <= 4096 {
                println!("input {line}");
                if io::stdout().flush().is_err() {
                    break;
                }
            }
        }
        std::process::exit(0);
    });
    for line in io::stdin().lock().lines() {
        let line = line?;
        // Pipe text is display-only. Never interpret it as commands or ANSI.
        writeln!(
            out,
            "{}",
            line.chars()
                .filter(|c| !c.is_control())
                .take(4096)
                .collect::<String>()
        )?;
    }
    Ok(())
}
