//! Opens a terminal window on macOS and Linux that runs one thrust helper command
//! (`thrust ui session-window`, `thrust ui viewer-window`).
//!
//! Linux: the person's `$TERMINAL`, else the first known emulator on PATH, started with an argv
//! (no shell). macOS: Terminal (or iTerm when Claude runs in it) opens a `.command` file, the
//! one way in that needs no automation permission. That file is a shell script, so every word in
//! it is single-quoted; it sits in a private directory and deletes itself.
use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, Stdio};

/// Whether a window could open here: a macOS desktop login, or a Linux display with a terminal.
pub(super) fn available() -> bool {
    #[cfg(target_os = "macos")]
    {
        // Over ssh the window would open on the machine's own screen, away from the person.
        std::env::var_os("SSH_CONNECTION").is_none()
    }
    #[cfg(not(target_os = "macos"))]
    {
        has_display() && !candidates().is_empty()
    }
}

/// Opens a window running `thrust <args>` in `cwd`, detached from this process.
pub(super) fn open(
    args: &[OsString],
    cwd: &Path,
    env: &[(OsString, OsString)],
) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("cannot find thrust itself: {e}"))?;
    let mut argv = vec![exe.into_os_string()];
    argv.extend(args.iter().cloned());
    launch(&argv, cwd, env)
}

#[cfg(not(target_os = "macos"))]
fn has_display() -> bool {
    ["WAYLAND_DISPLAY", "DISPLAY"]
        .iter()
        .any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()))
}

/// Known emulators, in the order they are tried, and what goes between the program and the
/// command it runs. The first two are the desktop's own choice of terminal.
#[cfg(not(target_os = "macos"))]
const EMULATORS: &[(&str, &[&str])] = &[
    ("xdg-terminal-exec", &[]),
    ("x-terminal-emulator", &["-e"]),
    ("ptyxis", &["--new-window", "--"]),
    ("gnome-terminal", &["--"]),
    ("konsole", &["-e"]),
    ("xfce4-terminal", &["-x"]),
    ("mate-terminal", &["-x"]),
    ("ghostty", &["-e"]),
    ("kitty", &[]),
    ("alacritty", &["-e"]),
    ("wezterm", &["start", "--"]),
    ("foot", &[]),
    ("xterm", &["-e"]),
];

/// The words between terminal `program` and its command; `-e` for one that is not known.
#[cfg(not(target_os = "macos"))]
fn prefix(program: &Path) -> &'static [&'static str] {
    let name = program.file_name().and_then(|n| n.to_str()).unwrap_or("");
    EMULATORS
        .iter()
        .find(|(n, _)| *n == name)
        .map_or(&["-e"], |(_, p)| p)
}

/// The installed terminals: `$TERMINAL` first, then [`EMULATORS`].
#[cfg(not(target_os = "macos"))]
fn candidates() -> Vec<std::path::PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::var("TERMINAL")
        .ok()
        .filter(|t| !t.is_empty())
        .iter()
        .map(String::as_str)
        .chain(EMULATORS.iter().map(|(n, _)| *n))
        .filter_map(|n| crate::proc::resolve_binary(n, &path))
        .collect()
}

#[cfg(not(target_os = "macos"))]
fn launch(argv: &[OsString], cwd: &Path, env: &[(OsString, OsString)]) -> Result<(), String> {
    if !has_display() {
        return Err("No graphical display here, so no window can open.".into());
    }
    let mut last = String::from(
        "No terminal emulator found. Install one (e.g. xterm) or set TERMINAL to yours.",
    );
    for term in candidates() {
        let mut cmd = Command::new(&term);
        cmd.args(prefix(&term)).args(argv);
        match start(cmd, cwd, env) {
            Ok(()) => return Ok(()),
            Err(e) => last = format!("{}: {e}", term.display()),
        }
    }
    Err(last)
}

#[cfg(target_os = "macos")]
fn launch(argv: &[OsString], cwd: &Path, env: &[(OsString, OsString)]) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let dir = private_dir().map_err(|e| e.to_string())?;
    let file = dir.join("thrust.command");
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .open(&file)
        .and_then(|mut f| f.write_all(&command_file(argv, &dir)));
    let app = match std::env::var("TERM_PROGRAM").as_deref() {
        Ok("iTerm.app") => "iTerm",
        _ => "Terminal",
    };
    let opened = written.map_err(|e| e.to_string()).and_then(|()| {
        let mut cmd = Command::new("/usr/bin/open");
        cmd.args(["-a", app]).arg(&file);
        start(cmd, cwd, env)
    });
    if opened.is_err() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    opened
}

/// The script Terminal runs: remove the file and its directory, then become `argv`.
#[cfg(any(target_os = "macos", test))]
fn command_file(argv: &[OsString], dir: &Path) -> Vec<u8> {
    let mut out = b"#!/bin/sh\nrm -f \"$0\"\nrmdir ".to_vec();
    quote(dir.as_os_str(), &mut out);
    out.extend_from_slice(b"\nexec");
    for a in argv {
        out.push(b' ');
        quote(a, &mut out);
    }
    out.push(b'\n');
    out
}

/// One word in POSIX single quotes, where nothing is special but the quote itself.
#[cfg(any(target_os = "macos", test))]
fn quote(word: &std::ffi::OsStr, out: &mut Vec<u8>) {
    use std::os::unix::ffi::OsStrExt;
    out.push(b'\'');
    for &b in word.as_bytes() {
        if b == b'\'' {
            out.extend_from_slice(b"'\\''");
        } else {
            out.push(b);
        }
    }
    out.push(b'\'');
}

/// A new directory only this user can enter, with an unguessable name.
pub(super) fn private_dir() -> std::io::Result<std::path::PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let dir = std::env::temp_dir().join(format!("thrust-{}", uuid::Uuid::new_v4().simple()));
    std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    Ok(dir)
}

/// Starts `cmd` in a session of its own, so closing the pane leaves it running. One that fails
/// within a moment (no display, a bad option) is an error; one still running, or that handed
/// over to its server and exited cleanly, has opened.
fn start(mut cmd: Command, cwd: &Path, env: &[(OsString, OsString)]) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    cmd.current_dir(cwd)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: setsid is async-signal-safe and touches no memory of this process.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let end = std::time::Instant::now() + std::time::Duration::from_millis(800);
    while std::time::Instant::now() < end {
        match child.try_wait() {
            Ok(Some(s)) if s.success() => return Ok(()),
            Ok(Some(s)) => return Err(format!("the terminal did not start ({s})")),
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(20)),
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_file_survives_hostile_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("it's $(touch pwned) `x` \"q\"");
        std::fs::create_dir(&dir).unwrap();
        let word = "a'b $HOME $(touch pwned) `id` \\ \"c\"\nd";
        let argv: Vec<OsString> = ["/usr/bin/printf", "%s|", word, ""]
            .iter()
            .map(OsString::from)
            .collect();
        let file = dir.join("t.command");
        std::fs::write(&file, command_file(&argv, &dir)).unwrap();
        let out = Command::new("/bin/sh")
            .arg(&file)
            .current_dir(tmp.path())
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), format!("{word}||"));
        assert!(!dir.exists(), "the script removes itself and its directory");
        assert!(!tmp.path().join("pwned").exists());
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn each_terminal_gets_its_own_prefix() {
        assert_eq!(prefix(Path::new("/usr/bin/gnome-terminal")), ["--"]);
        assert_eq!(prefix(Path::new("/usr/bin/kitty")), [""; 0]);
        assert_eq!(prefix(Path::new("/opt/my-term")), ["-e"]);
    }

    #[test]
    fn a_terminal_that_fails_at_once_is_an_error() {
        let env = [];
        let dir = std::env::temp_dir();
        let sh = |script: &str| {
            let mut c = Command::new("/bin/sh");
            c.args(["-c", script]);
            c
        };
        assert!(start(sh("exit 3"), &dir, &env).is_err());
        assert!(start(sh("exit 0"), &dir, &env).is_ok());
        assert!(start(sh("sleep 2"), &dir, &env).is_ok());
    }

    #[test]
    fn private_dirs_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let d = private_dir().unwrap();
        let mode = std::fs::metadata(&d).unwrap().permissions().mode();
        std::fs::remove_dir(&d).unwrap();
        assert_eq!(mode & 0o777, 0o700);
    }
}
