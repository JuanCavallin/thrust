//! `thrust ui viewer` and `ui session-window` on macOS and Linux. The viewer tests that need a
//! window use a stand-in terminal through `TERMINAL`, which macOS does not read: there `open`
//! would put a real Terminal window on the screen.
#![cfg(unix)]

use assert_cmd::cargo::cargo_bin;
use std::process::{Command, Stdio};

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

/// The terminal's own environment is not trusted: the new session is the person's, so it is not
/// headless and carries no billing key.
#[test]
fn session_window_cleans_the_environment_and_keeps_arguments() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("work tree");
    std::fs::create_dir(&dir).unwrap();
    let out = Command::new(cargo_bin("thrust"))
        .args(["ui", "session-window"])
        .arg(&dir)
        .args(["/bin/sh", "-c", "pwd; echo \"$1\"; env", "sh", "a b;$(c)"])
        .env("THRUST_HEADLESS", "1")
        .env("THRUST_SESSION", "s1")
        .env("ANTHROPIC_API_KEY", "not-a-real-key")
        .env("KEPT", "yes")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines();
    assert!(lines.next().unwrap().ends_with("/work tree"), "{text}");
    assert_eq!(lines.next(), Some("a b;$(c)"));
    assert!(text.contains("KEPT=yes"));
    for gone in ["THRUST_HEADLESS=", "THRUST_SESSION=", "ANTHROPIC_API_KEY="] {
        assert!(!text.contains(gone), "{gone} reached the session");
    }
}

#[test]
fn session_window_says_why_it_could_not_start() {
    let out = Command::new(cargo_bin("thrust"))
        .args(["ui", "session-window", "/", "/no/such/claude"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("/no/such/claude: "));
}

#[cfg(target_os = "linux")]
mod window {
    use super::*;
    use std::fs::File;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, ExitStatus};
    use std::time::{Duration, Instant};

    /// A directory with a space in its name, holding a "terminal" that runs its command with
    /// the keyboard on the fifo `keys` and the screen in the file `screen`.
    struct Terminal {
        _tmp: tempfile::TempDir,
        dir: PathBuf,
    }

    impl Terminal {
        fn new() -> Terminal {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path().join("my term");
            std::fs::create_dir_all(dir.join("tmp")).unwrap();
            let made = Command::new("mkfifo").arg(dir.join("keys")).status();
            assert!(made.unwrap().success());
            script(
                &dir.join("term"),
                "d=$(dirname \"$0\")\n[ \"$1\" = -e ] || exit 9\nshift\necho $$ > \"$d/pid\"\nexec \"$@\" < \"$d/keys\" > \"$d/screen\"",
            );
            Terminal { _tmp: tmp, dir }
        }

        fn viewer(&self) -> Command {
            let mut c = Command::new(cargo_bin("thrust"));
            c.args(["ui", "viewer"])
                .env("DISPLAY", ":99")
                .env("TERMINAL", self.dir.join("term"))
                .env("TMPDIR", self.dir.join("tmp"))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit());
            c
        }

        /// Blocks until the window has its keyboard open.
        fn keys(&self) -> File {
            File::options()
                .write(true)
                .open(self.dir.join("keys"))
                .unwrap()
        }

        fn shows(&self, want: &str) {
            let screen = self.dir.join("screen");
            until(&format!("{want:?} on the screen"), || {
                std::fs::read_to_string(&screen).is_ok_and(|s| s.contains(want))
            });
        }

        fn window_ends(&self) {
            let pid = std::fs::read_to_string(self.dir.join("pid")).unwrap();
            let pid: u32 = pid.trim().parse().unwrap();
            until("the window to end", || !thrust_board::proc::pid_alive(pid));
        }
    }

    fn script(path: &Path, body: &str) {
        std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn until(what: &str, mut done: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < end, "still waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn end(v: &mut Child) -> ExitStatus {
        let mut status = None;
        until("the viewer to end", || {
            status = v.try_wait().unwrap();
            status.is_some()
        });
        status.unwrap()
    }

    #[test]
    fn viewer_carries_lines_both_ways_until_close() {
        let t = Terminal::new();
        let mut v = t.viewer().spawn().unwrap();
        let mut keys = t.keys();
        let mut out = BufReader::new(v.stdout.take().unwrap()).lines();
        assert_eq!(out.next().unwrap().unwrap(), "ready");
        let left = std::fs::read_dir(t.dir.join("tmp")).unwrap().count();
        assert_eq!(left, 0, "the socket is gone once the window is in");
        let mut stdin = v.stdin.take().unwrap();
        writeln!(stdin, "status \x1b[31mred").unwrap();
        t.shows("/close to leave this view");
        t.shows("status [31mred\n");
        writeln!(keys, "hello there\n\n{}\nagain", "x".repeat(5000)).unwrap();
        assert_eq!(out.next().unwrap().unwrap(), "input hello there");
        assert_eq!(out.next().unwrap().unwrap(), "input again");
        writeln!(keys, "/close").unwrap();
        assert_eq!(end(&mut v).code(), Some(0));
        assert!(out.next().is_none());
        t.window_ends();
    }

    #[test]
    fn window_ends_with_the_viewers_stdin() {
        let t = Terminal::new();
        let mut v = t.viewer().spawn().unwrap();
        let _keys = t.keys();
        let mut first = String::new();
        let mut out = BufReader::new(v.stdout.take().unwrap());
        out.read_line(&mut first).unwrap();
        assert_eq!(first, "ready\n");
        drop(v.stdin.take());
        assert_eq!(end(&mut v).code(), Some(0));
        t.window_ends();
    }

    /// The test keeps the viewer's stdin open, so only its opener's death can end it.
    #[test]
    fn viewer_and_window_end_when_the_opener_dies() {
        let t = Terminal::new();
        let mut opener = Command::new("/bin/sh");
        opener
            .args(["-c", "exec 3<&0; \"$0\" ui viewer <&3 & sleep 4"])
            .arg(cargo_bin("thrust"));
        for (k, v) in t.viewer().get_envs() {
            opener.env(k, v.unwrap());
        }
        let mut opener = opener
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let _stdin = opener.stdin.take();
        let _keys = t.keys();
        let out = BufReader::new(opener.stdout.take().unwrap());
        opener.wait().unwrap();
        // The end of the output is the end of the viewer, the last holder of the pipe.
        let lines: Vec<String> = out.lines().map_while(Result::ok).collect();
        assert_eq!(lines, ["ready"]);
        t.window_ends();
    }

    #[test]
    fn viewer_reports_a_terminal_that_does_not_start() {
        let t = Terminal::new();
        script(&t.dir.join("term"), "exit 1");
        let out = t
            .viewer()
            .env("PATH", "")
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&out.stderr).contains("the terminal did not start"));
        let out = t
            .viewer()
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&out.stderr).contains("No graphical display"));
    }
}
