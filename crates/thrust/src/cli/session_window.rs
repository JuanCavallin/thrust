//! `thrust ui session`: opens a task's headless Claude session for the person to talk to.
//!
//! The runner's session keeps running untouched: the window resumes a fork of its transcript
//! (`claude --resume <id> --fork-session`), so the fork gets a new session id and its own
//! transcript, in plan mode so it reads and answers but does not edit the task's worktree. It is
//! started in its own console, outside the pane's job when the job allows it, and outlives the
//! pane: it is the person's session from then on. On macOS and Linux the console is a terminal
//! window running `thrust ui session-window`, which cleans the environment the terminal gave it
//! (its server's or login shell's, not ours) and becomes `claude`.
use super::*;
use crate::proc::{self, EnvPolicy};
use crate::service::{self, BoardError};
use std::ffi::OsString;
use thrust_store::{Conn, rusqlite::OptionalExtension};

/// The headless session to fork and where it ran.
pub(super) struct Target {
    pub session: String,
    pub worktree: PathBuf,
}

/// Session ids are the runner's UUIDs: anything else is refused before it reaches an argv.
fn valid_session(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// The task's latest headless session and its worktree, which must still exist.
pub(super) fn target(c: &Conn, task_id: &str) -> service::Result<Target> {
    let row: Option<(String, Option<String>)> = c
        .query_row(
            "SELECT id, worktree FROM run_sessions WHERE task_id = ?1 \
             ORDER BY started_at DESC, rowid DESC LIMIT 1",
            [task_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((session, worktree)) = row else {
        return Err(BoardError::new(
            Code::NotFound,
            "This task has no headless session to open.",
        ));
    };
    if !valid_session(&session) {
        return Err(BoardError::new(Code::Invalid, "Unexpected session id."));
    }
    let worktree = worktree
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .ok_or_else(|| BoardError::new(Code::NotFound, "The session's worktree is gone."))?;
    Ok(Target { session, worktree })
}

/// The argv after the program.
pub(super) fn args(session: &str) -> [&str; 5] {
    [
        "--resume",
        session,
        "--fork-session",
        "--permission-mode",
        "plan",
    ]
}

/// The Claude binary: `THRUST_CLAUDE_BIN`, else `claude` on PATH, as the runner finds it.
fn claude() -> Result<(PathBuf, Vec<OsString>), String> {
    let name = std::env::var("THRUST_CLAUDE_BIN")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "claude".into());
    let path = proc::fresh_path()
        .or_else(|| std::env::var_os("PATH"))
        .unwrap_or_default();
    let found = proc::resolve_binary(&name, &path).ok_or_else(|| format!("{name} not found"))?;
    let script = found
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "js" | "mjs" | "cjs"));
    if !script {
        return Ok((found, Vec::new()));
    }
    let node = proc::resolve_binary("node", &path).ok_or("node not found")?;
    Ok((node, vec![found.into_os_string()]))
}

/// The child's environment: no billing keys, no Claude nesting markers, and none of the
/// headless session's Thrust identity, so the fork is a session of its own.
pub(super) fn env() -> Vec<(OsString, OsString)> {
    proc::env_for(&EnvPolicy::StripBilling.with_overrides(
        Vec::new(),
        vec!["THRUST_SESSION".into(), "THRUST_HEADLESS".into()],
    ))
}

/// Opens the window; returns the command it ran, for the pane to show.
pub(super) fn open(t: &Target) -> Result<String, String> {
    let (program, pre) = claude()?;
    let mut argv: Vec<OsString> = vec![program.into_os_string()];
    argv.extend(pre);
    argv.extend(args(&t.session).iter().map(OsString::from));
    let shown = argv
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ");
    spawn(&argv, &t.worktree, &env())?;
    Ok(shown)
}

#[cfg(windows)]
fn spawn(argv: &[OsString], cwd: &Path, env: &[(OsString, OsString)]) -> Result<(), String> {
    win::spawn(argv, cwd, env).map_err(|e| e.to_string())
}

/// Whether a window can open here.
pub(super) fn available() -> bool {
    #[cfg(windows)]
    {
        true
    }
    #[cfg(unix)]
    {
        terminal::available()
    }
}

#[cfg(unix)]
fn spawn(argv: &[OsString], cwd: &Path, env: &[(OsString, OsString)]) -> Result<(), String> {
    let mut args: Vec<OsString> = vec!["ui".into(), "session-window".into(), cwd.into()];
    args.extend_from_slice(argv);
    terminal::open(&args, cwd, env)
}

/// `thrust ui session-window <dir> <claude> [args]`, inside the new window: becomes the command,
/// in `dir`, with [`env()`]. Returns only when that fails, after a key so the reason can be read.
#[cfg(unix)]
pub(super) fn window() -> i32 {
    use std::os::unix::process::CommandExt;
    // Read here, not from the UTF-8 argv: a path may hold any bytes.
    let mut words = std::env::args_os().skip(3);
    let (Some(dir), Some(program)) = (words.next(), words.next()) else {
        return 2;
    };
    let e = std::process::Command::new(&program)
        .args(words)
        .current_dir(&dir)
        .env_clear()
        .envs(env())
        .exec();
    eprintln!("{}: {e}\nPress Enter to close.", program.to_string_lossy());
    let _ = std::io::stdin().read_line(&mut String::new());
    1
}

#[cfg(windows)]
mod win {
    use std::ffi::OsString;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_CONSOLE, CREATE_NEW_PROCESS_GROUP,
        CREATE_UNICODE_ENVIRONMENT, CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW,
    };

    /// One argument quoted as `CommandLineToArgvW` reads it back.
    pub(super) fn quote(arg: &[u16], out: &mut Vec<u16>) {
        let q = u16::from(b'"');
        let bs = u16::from(b'\\');
        let plain = !arg.is_empty()
            && !arg
                .iter()
                .any(|&c| c == q || c == u16::from(b' ') || c == u16::from(b'\t'));
        if plain {
            out.extend_from_slice(arg);
            return;
        }
        out.push(q);
        let mut slashes = 0;
        for &c in arg {
            if c == bs {
                slashes += 1;
                continue;
            }
            let n = if c == q { slashes * 2 + 1 } else { slashes };
            out.extend(std::iter::repeat_n(bs, n));
            slashes = 0;
            out.push(c);
        }
        out.extend(std::iter::repeat_n(bs, slashes * 2));
        out.push(q);
    }

    pub(super) fn command_line(argv: &[OsString]) -> Vec<u16> {
        let mut line = Vec::new();
        for (i, a) in argv.iter().enumerate() {
            if i > 0 {
                line.push(u16::from(b' '));
            }
            quote(&a.encode_wide().collect::<Vec<_>>(), &mut line);
        }
        line.push(0);
        line
    }

    /// A sorted, double-NUL-terminated UTF-16 environment block.
    fn env_block(env: &[(OsString, OsString)]) -> Vec<u16> {
        let mut vars: Vec<_> = env.iter().collect();
        vars.sort_by_key(|(k, _)| k.to_string_lossy().to_uppercase());
        let mut block = Vec::new();
        for (k, v) in vars {
            block.extend(k.encode_wide());
            block.push(u16::from(b'='));
            block.extend(v.encode_wide());
            block.push(0);
        }
        if block.is_empty() {
            block.push(0);
        }
        block.push(0);
        block
    }

    /// `CreateProcessW` without `STARTF_USESTDHANDLES` and without inheriting handles, so the
    /// child gets its new console's own input and output: Claude sees a terminal, not the pane's
    /// pipes.
    pub(super) fn spawn(
        argv: &[OsString],
        cwd: &Path,
        env: &[(OsString, OsString)],
    ) -> io::Result<()> {
        let app: Vec<u16> = argv[0].encode_wide().chain([0]).collect();
        let dir: Vec<u16> = cwd.as_os_str().encode_wide().chain([0]).collect();
        let mut block = env_block(env);
        let base = CREATE_NEW_CONSOLE | CREATE_NEW_PROCESS_GROUP | CREATE_UNICODE_ENVIRONMENT;
        let mut last = None;
        // Out of the pane's job when it allows it, so closing the pane leaves the window open.
        for flags in [base | CREATE_BREAKAWAY_FROM_JOB, base] {
            let mut line = command_line(argv);
            // SAFETY: zeroed STARTUPINFOW/PROCESS_INFORMATION are valid initial states; every
            // pointer passed is a NUL-terminated buffer that outlives the call, `line` is
            // mutable as CreateProcessW requires, and both returned handles are closed below.
            unsafe {
                let mut si: STARTUPINFOW = std::mem::zeroed();
                si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
                let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
                let ok = CreateProcessW(
                    app.as_ptr(),
                    line.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    0,
                    flags,
                    block.as_mut_ptr().cast(),
                    dir.as_ptr(),
                    &si,
                    &mut pi,
                );
                if ok != 0 {
                    CloseHandle(pi.hThread);
                    CloseHandle(pi.hProcess);
                    return Ok(());
                }
            }
            last = Some(io::Error::last_os_error());
        }
        Err(last.unwrap_or_else(|| io::Error::other("CreateProcessW failed")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_ids_are_checked() {
        assert!(valid_session("0b6c5f1e-2d3a-4c55-9e8f-112233445566"));
        for bad in ["", "a b", "x;rm", "--help\"", &"a".repeat(65)] {
            assert!(!valid_session(bad), "{bad}");
        }
    }

    #[test]
    fn forks_in_plan_mode() {
        let a = args("s1");
        assert_eq!(
            a,
            [
                "--resume",
                "s1",
                "--fork-session",
                "--permission-mode",
                "plan"
            ]
        );
    }

    #[test]
    fn env_drops_the_headless_identity_and_billing_keys() {
        // SAFETY: tests in this module do not read these variables concurrently.
        unsafe {
            std::env::set_var("THRUST_SESSION", "headless");
            std::env::set_var("THRUST_HEADLESS", "1");
            std::env::set_var("ANTHROPIC_API_KEY", "sk-test");
        }
        let names: Vec<String> = env()
            .into_iter()
            .map(|(k, _)| k.to_string_lossy().to_uppercase())
            .collect();
        // SAFETY: as above.
        unsafe {
            for k in ["THRUST_SESSION", "THRUST_HEADLESS", "ANTHROPIC_API_KEY"] {
                std::env::remove_var(k);
            }
        }
        for gone in ["THRUST_SESSION", "THRUST_HEADLESS", "ANTHROPIC_API_KEY"] {
            assert!(!names.iter().any(|n| n == gone), "{gone}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn command_line_round_trips_spaces_and_quotes() {
        let argv: Vec<OsString> = [
            r"C:\Program Files\claude\claude.exe",
            "--resume",
            "s1",
            r#"a "b" c\"#,
            "",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        let line = String::from_utf16(&win::command_line(&argv)).unwrap();
        assert_eq!(
            line.trim_end_matches('\0'),
            r#""C:\Program Files\claude\claude.exe" --resume s1 "a \"b\" c\\" """#
        );
    }
}
