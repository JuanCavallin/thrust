//! The companion window on macOS and Linux, two processes. Claude starts `thrust ui viewer` with
//! piped stdin and stdout; a terminal window cannot inherit those, so the viewer opens one that
//! runs `thrust ui viewer-window <socket>` and carries the lines between them.
//!
//! The socket is the only connection: it lives in a new directory only this user can enter,
//! takes one client, which must run as this user, and is deleted as soon as that client is in
//! (or [`OPEN_WAIT`] has passed). The window ends when the viewer does; the viewer ends when its
//! stdin closes, the window closes (`/close` included), or the process that opened it dies.
use super::terminal;
use std::io::{self, BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::time::{Duration, Instant};

/// How long the window has to open and connect.
const OPEN_WAIT: Duration = Duration::from_secs(20);
/// Longest line carried either way.
const LINE_MAX: usize = 4096;

pub(super) fn run(argv: &[String]) -> i32 {
    if argv.len() != 2 {
        return 2;
    }
    if !is_pipe(libc::STDOUT_FILENO) {
        eprintln!("viewer: stdout must be a pipe");
        return 2;
    }
    // SAFETY: getppid has no preconditions.
    let opener = unsafe { libc::getppid() };
    if opener == 1 {
        return 0; // Already gone: orphans belong to init.
    }
    let dir = match terminal::private_dir() {
        Ok(d) => d,
        Err(e) => return fail(&e.to_string()),
    };
    let window = connect(&dir, opener);
    let _ = std::fs::remove_dir_all(&dir);
    match window {
        Ok(Some(window)) => match bridge(window, opener) {
            Ok(()) => 0,
            Err(e) => fail(&e.to_string()),
        },
        Ok(None) => 0,
        Err(e) => fail(&e),
    }
}

fn fail(why: &str) -> i32 {
    eprintln!("viewer: {why}");
    1
}

/// A pipe, or the socket pair Node uses as one.
fn is_pipe(fd: i32) -> bool {
    // SAFETY: stat is plain data that fstat fills.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `st` is a valid out-parameter.
    let rc = unsafe { libc::fstat(fd, &mut st) };
    rc == 0 && matches!(st.st_mode & libc::S_IFMT, libc::S_IFIFO | libc::S_IFSOCK)
}

/// Whether the process that started this one has exited: it is then no longer the parent.
fn orphaned(opener: libc::pid_t) -> bool {
    // SAFETY: getppid has no preconditions.
    let parent = unsafe { libc::getppid() };
    parent != opener
}

/// Opens the window and waits for it to connect; `None` when the opener died meanwhile.
fn connect(dir: &Path, opener: libc::pid_t) -> Result<Option<UnixStream>, String> {
    let path = dir.join("s");
    let listener = UnixListener::bind(&path).map_err(|e| e.to_string())?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let args = ["ui".into(), "viewer-window".into(), path.into_os_string()];
    let cwd = std::env::current_dir().unwrap_or_else(|_| "/".into());
    terminal::open(&args, &cwd, &super::session_window::env())?;
    let end = Instant::now() + OPEN_WAIT;
    while Instant::now() < end {
        if orphaned(opener) {
            return Ok(None);
        }
        match listener.accept() {
            Ok((s, _)) if same_user(&s) => {
                s.set_nonblocking(false).map_err(|e| e.to_string())?;
                return Ok(Some(s));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("the window did not open".into())
}

#[cfg(target_os = "linux")]
fn same_user(s: &UnixStream) -> bool {
    let mut cred = libc::ucred {
        pid: 0,
        uid: libc::uid_t::MAX,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` and `len` are valid out-parameters of the size given; geteuid has no
    // preconditions.
    unsafe {
        libc::getsockopt(
            s.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast(),
            &mut len,
        ) == 0
            && cred.uid == libc::geteuid()
    }
}

#[cfg(not(target_os = "linux"))]
fn same_user(s: &UnixStream) -> bool {
    let (mut uid, mut gid) = (libc::uid_t::MAX, libc::gid_t::MAX);
    // SAFETY: both are valid out-parameters; geteuid has no preconditions.
    unsafe { libc::getpeereid(s.as_raw_fd(), &mut uid, &mut gid) == 0 && uid == libc::geteuid() }
}

/// Carries stdin to the window and the window's lines to stdout until either side ends.
fn bridge(mut window: UnixStream, opener: libc::pid_t) -> io::Result<()> {
    println!("ready");
    io::stdout().flush()?;
    // The pipes alone do not end it: other processes can hold copies of the write ends.
    std::thread::spawn(move || {
        while !orphaned(opener) {
            std::thread::sleep(Duration::from_millis(500));
        }
        std::process::exit(0);
    });
    let typed = BufReader::new(window.try_clone()?);
    std::thread::spawn(move || {
        for line in typed.lines().map_while(Result::ok) {
            if !line.trim().is_empty() && line.len() <= LINE_MAX {
                println!("input {line}");
                if io::stdout().flush().is_err() {
                    break;
                }
            }
        }
        std::process::exit(0);
    });
    for line in io::stdin().lock().lines() {
        writeln!(window, "{}", line?)?;
    }
    Ok(())
}

/// `thrust ui viewer-window <socket>`: the side in the terminal window.
pub(super) fn window(argv: &[String]) -> i32 {
    let [_, _, path] = argv else { return 2 };
    let shown = UnixStream::connect(path).and_then(|s| show(s, io::stdout()));
    match shown {
        Ok(()) => 0,
        Err(e) => fail(&e.to_string()),
    }
}

fn show(viewer: UnixStream, mut out: impl Write) -> io::Result<()> {
    writeln!(out, "THRUST  |  /close to leave this view")?;
    out.flush()?;
    let mut to = viewer.try_clone()?;
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            if line.trim() == "/close" || writeln!(to, "{line}").is_err() {
                break;
            }
        }
        std::process::exit(0);
    });
    for line in BufReader::new(viewer).lines() {
        writeln!(out, "{}", plain(&line?))?;
        out.flush()?;
    }
    Ok(())
}

/// Pipe text is display-only. Never interpret it as commands or ANSI.
fn plain(line: &str) -> String {
    line.chars()
        .filter(|c| !c.is_control())
        .take(LINE_MAX)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shown_text_has_no_escapes() {
        assert_eq!(plain("a\x1b[2Jb\u{9b}31mc\x07"), "a[2Jb31mc");
        assert_eq!(plain(&"x".repeat(5000)).len(), LINE_MAX);
    }

    #[test]
    fn a_socket_of_this_user_is_accepted() {
        let (a, _b) = UnixStream::pair().unwrap();
        assert!(same_user(&a));
    }
}
