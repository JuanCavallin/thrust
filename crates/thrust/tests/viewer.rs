//! `thrust ui viewer` must not outlive the process that opened it.
#![cfg(windows)]

use assert_cmd::cargo::cargo_bin;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// `cmd` starts the viewer without waiting, runs `then`, and exits. Returns the viewer's stdout
/// lines once it closes, or panics if the viewer is still running 15s after `cmd` exited. The
/// test keeps the viewer's stdin open, so only the opener's death can end it.
fn viewer_output_after_opener(then: &str) -> Vec<String> {
    let exe = assert_cmd::cargo::cargo_bin("thrust");
    // cmd parses its own command line, so it is passed raw rather than with Rust's quoting.
    let mut opener = Command::new("cmd");
    std::os::windows::process::CommandExt::raw_arg(
        &mut opener,
        format!("/d /c start \"\" /b \"{}\" ui viewer {then}", exe.display()),
    );
    let mut opener = opener
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start cmd");
    let _stdin = opener.stdin.take();
    let stdout = opener.stdout.take().expect("stdout");
    opener.wait().expect("cmd exits");

    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let lines: Vec<String> = BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
            .collect();
        let _ = tx.send(lines);
    });
    rx.recv_timeout(Duration::from_secs(15))
        .expect("viewer still running 15s after its opener exited")
}

/// The opener exits at once, possibly before the viewer even looks it up.
#[test]
fn viewer_exits_when_its_opener_is_already_gone() {
    let lines = viewer_output_after_opener("");
    assert!(lines.len() <= 1, "unexpected output: {lines:?}");
}

/// The opener outlives the viewer's start (the console says "ready"), then dies.
#[test]
fn viewer_exits_when_its_opener_dies_later() {
    let lines = viewer_output_after_opener("& ping -n 4 127.0.0.1 >nul");
    assert_eq!(lines, ["ready"]);
}

/// Number of direct child processes of `pid`, not counting the `conhost.exe` that serves its own
/// console window.
fn children_of(pid: u32) -> usize {
    let out = Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            &format!("@(Get-CimInstance Win32_Process -Filter 'ParentProcessId={pid}' | Where-Object {{ $_.Name -ne 'conhost.exe' }}).Count"),
        ])
        .output()
        .expect("run powershell");
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .expect("child count")
}

fn wait_secs(child: &mut Child, secs: u64) -> ExitStatus {
    let end = std::time::Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            return status;
        }
        if std::time::Instant::now() > end {
            let _ = child.kill();
            panic!("process still running after {secs}s");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn viewer_is_one_process() {
    let mut v = Command::new(cargo_bin("thrust"))
        .args(["ui", "viewer"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut out = BufReader::new(v.stdout.take().unwrap());
    let mut first = String::new();
    out.read_line(&mut first).unwrap();
    assert_eq!(first.trim(), "ready");
    assert_eq!(
        children_of(v.id()),
        0,
        "the viewer must not start a console child"
    );
    drop(v.stdin.take()); // EOF on stdin ends it, as before
    assert_eq!(wait_secs(&mut v, 5).code(), Some(0));
}

#[test]
fn viewer_refuses_non_pipe_stdout() {
    let out = Command::new(cargo_bin("thrust"))
        .args(["ui", "viewer"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("viewer: stdout must be a pipe"));
}
