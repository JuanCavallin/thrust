//! Windows companion. The only connection to Claude is the inherited pipes of
//! $.process.open. No socket, credentials, named shared files or second agent.
use std::fs::OpenOptions;
use std::io::{self, BufRead, Write};
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};

pub(super) fn run(argv: &[String]) -> i32 {
    if argv.len() == 2 {
        let result = std::env::current_exe().and_then(|exe| {
            Command::new(exe)
                .args(["ui", "viewer", "console"])
                .creation_flags(windows_sys::Win32::System::Threading::CREATE_NEW_CONSOLE)
                .stdin(Stdio::inherit())
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit())
                .status()
        });
        return result.ok().and_then(|s| s.code()).unwrap_or(1);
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
