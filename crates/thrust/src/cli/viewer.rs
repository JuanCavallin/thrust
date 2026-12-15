//! Windows companion. The only connection to Claude is the inherited pipes of
//! $.process.open. No socket, credentials, named shared files or second agent.
use std::fs::OpenOptions;
use std::io::{self, BufRead, Write};
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};

pub(super) fn run(argv: &[String]) -> i32 {
    if argv.len() == 2 {
        return match launch() {
            Ok(code) => code,
            Err(e) => {
                eprintln!("viewer: {e}");
                1
            }
        };
    }
    if argv.get(2).map(String::as_str) != Some("console") {
        return 2;
    }
    match console() {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("viewer: {e}");
            1
        }
    }
}
/// Starts the console window and waits for it. If the process that opened the viewer (the
/// Claude session) dies first, the window is closed: its pipes alone do not end it, because
/// other processes can hold copies of the write ends.
fn launch() -> io::Result<i32> {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::WaitForSingleObject;

    let opener = match opener() {
        Opener::Gone => return Ok(0),
        Opener::Watch(h) => Some(h),
        Opener::Unknown => None,
    };
    let mut child = Command::new(std::env::current_exe()?)
        .args(["ui", "viewer", "console"])
        .creation_flags(windows_sys::Win32::System::Threading::CREATE_NEW_CONSOLE)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()?;
    let Some(opener) = opener else {
        return Ok(child.wait()?.code().unwrap_or(1));
    };
    let code = loop {
        if let Some(status) = child.try_wait()? {
            break status.code().unwrap_or(1);
        }
        // SAFETY: `opener` is a valid handle opened with SYNCHRONIZE and closed below.
        if unsafe { WaitForSingleObject(opener, 250) } == WAIT_OBJECT_0 {
            let _ = child.kill();
            let _ = child.wait();
            break 0;
        }
    };
    // SAFETY: closed exactly once.
    unsafe { CloseHandle(opener) };
    Ok(code)
}

/// This process's parent, the viewer's opener.
enum Opener {
    /// A waitable handle to it, which the caller closes.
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
