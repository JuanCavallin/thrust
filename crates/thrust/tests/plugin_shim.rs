//! The core plugin's hook shim, `plugins/thrust-board/hooks/run.sh`, run through `sh` with a fake
//! `thrust` on a fake PATH, so none of this needs the real binary. On Windows `sh` is Git Bash's
//! (what Claude Code runs hooks with); without one the shim tests skip and say so.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

#[path = "../../../xtask/src/sync_skills.rs"]
#[allow(dead_code)]
mod sync_skills;

const EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "Stop",
    "SessionEnd",
    "SubagentStart",
    "SubagentStop",
    "TaskCreated",
    "TaskCompleted",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

/// A path as sh takes it on every OS: forward slashes, no `\\?\` prefix.
fn sh_path(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    s.strip_prefix("//?/").map(str::to_owned).unwrap_or(s)
}

fn works(sh: &Path) -> bool {
    Command::new(sh)
        .args(["-c", "exit 0"])
        .stdin(Stdio::null())
        .output()
        .is_ok_and(|o| o.status.success())
}

/// An absolute `sh`: `THRUST_TEST_SH`, then the first `sh` on PATH, then Git for Windows' copies.
/// Absolute, so the fake PATH can carry the shell's own directory.
fn find_sh() -> Option<PathBuf> {
    let exe = if cfg!(windows) { "sh.exe" } else { "sh" };
    let mut c: Vec<PathBuf> = std::env::var_os("THRUST_TEST_SH")
        .map(PathBuf::from)
        .into_iter()
        .collect();
    if let Some(path) = std::env::var_os("PATH") {
        c.extend(std::env::split_paths(&path).map(|d| d.join(exe)));
    }
    if cfg!(windows) {
        for base in ["C:/Program Files/Git", "C:/Program Files (x86)/Git"] {
            c.push(format!("{base}/usr/bin/sh.exe").into());
            c.push(format!("{base}/bin/sh.exe").into());
        }
    }
    c.into_iter()
        .find(|p| p.is_absolute() && p.is_file() && works(p))
}

/// The shell's own directory and its sibling `usr/bin` / `bin` (Git for Windows keeps the
/// coreutils in `usr/bin`), plus `/usr/bin:/bin` off Windows: every fake PATH keeps these.
fn tool_dirs(sh: &Path) -> OsString {
    let dir = sh.parent().unwrap().to_path_buf();
    let mut dirs = vec![
        dir.clone(),
        dir.join("../usr/bin"),
        dir.join("../bin"),
        dir.join("../../usr/bin"),
    ];
    if !cfg!(windows) {
        dirs.push("/usr/bin".into());
        dirs.push("/bin".into());
    }
    let dirs: Vec<PathBuf> = dirs
        .into_iter()
        .filter_map(|d| d.canonicalize().ok())
        .map(|d| PathBuf::from(sh_path(&d)))
        .collect();
    std::env::join_paths(dirs).unwrap()
}

struct Shim {
    sh: PathBuf,
    /// The shell's tool directories (mkdir, mv, rm), kept on every fake PATH.
    tools: OsString,
    tmp: tempfile::TempDir,
    /// The shim to run: the repo's, or a copy (see `shim_runs_from_a_path_with_spaces`).
    run_sh: PathBuf,
}

impl Shim {
    fn new() -> Option<Shim> {
        let Some(sh) = find_sh() else {
            eprintln!("SKIP: no working `sh` (set THRUST_TEST_SH, or install Git for Windows)");
            return None;
        };
        let tools = tool_dirs(&sh);
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("bin")).unwrap();
        let run_sh = repo().join("plugins/thrust-board/hooks/run.sh");
        Some(Shim {
            sh,
            tools,
            tmp,
            run_sh,
        })
    }

    fn bin(&self) -> PathBuf {
        self.tmp.path().join("bin")
    }

    /// A fake `thrust` in `bin/` that reports `version`, counts `--version` calls in
    /// `bin/version-calls`, and otherwise prints its args and its stdin.
    fn fake_thrust(&self, version: &str) {
        let script = "#!/bin/sh\n\
            d=${0%/*}\n\
            if [ \"$1\" = --version ]; then echo x >> \"$d/version-calls\"; echo \"thrust $(cat \"$d/version\")\"; exit 0; fi\n\
            printf 'fake-thrust %s\\n' \"$*\"\n\
            cat\n";
        let path = self.bin().join("thrust");
        std::fs::write(&path, script).unwrap();
        std::fs::write(self.bin().join("version"), version).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    fn version_calls(&self) -> usize {
        std::fs::read_to_string(self.bin().join("version-calls"))
            .map(|s| s.lines().count())
            .unwrap_or(0)
    }

    fn run(&self, event: &str, with_bin_on_path: bool, env: &[(&str, &str)]) -> Output {
        let mut path = OsString::new();
        if with_bin_on_path {
            path.push(self.bin());
            path.push(if cfg!(windows) { ";" } else { ":" });
        }
        path.push(&self.tools);
        let mut cmd = Command::new(&self.sh);
        cmd.arg(sh_path(&self.run_sh))
            .arg(event)
            .env("PATH", path)
            .env("THRUST_HOME", sh_path(&self.tmp.path().join("home")))
            .env_remove("THRUST_BIN")
            .env_remove("CLAUDE_PLUGIN_OPTION_BINARYPATH")
            .env_remove("CLAUDE_PLUGIN_OPTION_binaryPath")
            .env_remove("THRUST_HEADLESS")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().unwrap();
        let sent = child
            .stdin
            .take()
            .unwrap()
            .write_all(b"{\"hook\":\"input\"}");
        // A shim with no binary to call exits without reading its input.
        if let Err(e) = sent {
            assert_eq!(e.kind(), std::io::ErrorKind::BrokenPipe, "{e}");
        }
        child.wait_with_output().unwrap()
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn shim_missing_binary_is_silent() {
    let Some(s) = Shim::new() else { return };
    for ev in EVENTS {
        let o = s.run(ev, false, &[]);
        assert!(o.status.success(), "{ev}: {o:?}");
        assert!(o.stderr.is_empty(), "{ev}: {o:?}");
        let out = stdout(&o);
        if *ev == "SessionStart" {
            // serde_json is not a dev-dependency of this package; the shape is fixed text.
            let ctx = out
                .trim()
                .strip_prefix(
                    r#"{"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":""#,
                )
                .and_then(|r| r.strip_suffix(r#""}}"#))
                .unwrap_or_else(|| panic!("not the SessionStart JSON: {out}"));
            assert!(!ctx.contains('"') && !ctx.contains('\\'), "{ctx}");
            for want in ["install.sh", "install.ps1", "cargo install thrust-board"] {
                assert!(ctx.contains(want), "{ctx}");
            }
            assert_eq!(out.lines().count(), 1, "{out}");
        } else {
            assert_eq!(out, "", "{ev}");
        }
    }
    // A THRUST_BIN or binaryPath that does not exist falls through to PATH, still missing.
    let o = s.run(
        "SessionStart",
        false,
        &[
            ("THRUST_BIN", "/nowhere/thrust"),
            ("CLAUDE_PLUGIN_OPTION_BINARYPATH", "/nowhere/either"),
        ],
    );
    assert!(o.status.success());
    assert!(stdout(&o).contains("was not found"), "{o:?}");
}

#[test]
fn shim_version_mismatch_hint_once() {
    let Some(s) = Shim::new() else { return };
    s.fake_thrust("0.9.0");
    let first = s.run("SessionStart", true, &[]);
    assert!(first.status.success(), "{first:?}");
    let out = stdout(&first);
    assert_eq!(out.lines().count(), 1, "{out}");
    assert!(out.contains("thrust 0.9.0 is outside the range"), "{out}");
    assert!(out.contains("cargo install thrust-board"), "{out}");
    assert_eq!(s.version_calls(), 1);
    // Later events read the cache: no second --version, no hint, no exec of the wrong binary.
    for ev in ["UserPromptSubmit", "PreToolUse", "PostToolUse", "Stop"] {
        let o = s.run(ev, true, &[]);
        assert!(o.status.success(), "{ev}: {o:?}");
        assert_eq!(stdout(&o), "", "{ev}");
    }
    assert_eq!(s.version_calls(), 1, "checked once per session");
    let cache = std::fs::read_to_string(s.tmp.path().join("home/version-check")).unwrap();
    assert!(cache.trim_end().ends_with("|bad|0.9.0"), "{cache}");
}

#[test]
fn shim_execs_binary() {
    let Some(s) = Shim::new() else { return };
    s.fake_thrust("0.1.0");
    let o = s.run("SessionStart", true, &[]);
    assert!(o.status.success(), "{o:?}");
    assert_eq!(
        stdout(&o),
        "fake-thrust hook SessionStart\n{\"hook\":\"input\"}"
    );
    let o = s.run("PreToolUse", true, &[]);
    assert_eq!(
        stdout(&o),
        "fake-thrust hook PreToolUse\n{\"hook\":\"input\"}"
    );
    assert_eq!(
        s.version_calls(),
        1,
        "PreToolUse reused the SessionStart check"
    );
}

/// Final review M4: a `thrust run` session already gets every hook from the runner's
/// `--settings`; the plugin's copy would run each one twice.
#[test]
fn shim_is_silent_in_headless_sessions() {
    let Some(s) = Shim::new() else { return };
    s.fake_thrust("0.1.0");
    for ev in EVENTS {
        let o = s.run(ev, true, &[("THRUST_HEADLESS", "1")]);
        assert!(o.status.success(), "{ev}: {o:?}");
        assert_eq!(stdout(&o), "", "{ev}");
        assert!(o.stderr.is_empty(), "{ev}: {o:?}");
    }
    assert_eq!(s.version_calls(), 0, "not even the version check");
    // Any other value is not headless.
    let o = s.run("Stop", true, &[("THRUST_HEADLESS", "0")]);
    assert_eq!(stdout(&o), "fake-thrust hook Stop\n{\"hook\":\"input\"}");
}

#[test]
fn shim_prefers_thrust_bin_then_binary_path_option() {
    let Some(s) = Shim::new() else { return };
    s.fake_thrust("0.1.0");
    let fake = sh_path(&s.bin().join("thrust"));
    // Not on PATH: found through each variable alone.
    for var in ["THRUST_BIN", "CLAUDE_PLUGIN_OPTION_BINARYPATH"] {
        let o = s.run("Stop", false, &[(var, &fake)]);
        assert!(
            stdout(&o).starts_with("fake-thrust hook Stop"),
            "{var}: {o:?}"
        );
    }
}

#[test]
fn shim_compares_versions_by_field_without_octal() {
    let Some(s) = Shim::new() else { return };
    // required-version is >=0.0.1 <0.2.0; a leading zero must not read as octal.
    for (version, runs) in [
        ("0.1.08", true),
        ("0.1.999", true),
        ("0.0.1", true),
        ("0.1.9-rc1", true),
        ("0.09.0", false),
        ("0.2.0", false),
        ("0.0.0", false),
        ("1.0", false),
    ] {
        s.fake_thrust(version);
        let o = s.run("SessionStart", true, &[]);
        assert!(o.status.success(), "{version}: {o:?}");
        assert!(o.stderr.is_empty(), "{version}: {o:?}");
        assert_eq!(
            stdout(&o).starts_with("fake-thrust hook SessionStart"),
            runs,
            "{version}: {o:?}"
        );
    }
}

#[test]
fn shim_runs_from_a_path_with_spaces() {
    let Some(mut s) = Shim::new() else { return };
    s.fake_thrust("0.1.0");
    let hooks = s.tmp.path().join("plugin root with spaces/hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    let src = repo().join("plugins/thrust-board/hooks");
    for f in ["run.sh", "required-version"] {
        std::fs::copy(src.join(f), hooks.join(f)).unwrap();
    }
    s.run_sh = hooks.join("run.sh");
    let o = s.run("PreToolUse", true, &[]);
    assert!(o.status.success(), "{o:?}");
    assert_eq!(
        stdout(&o),
        "fake-thrust hook PreToolUse\n{\"hook\":\"input\"}"
    );
}

#[test]
fn skills_in_sync() {
    let drifted = sync_skills::sync(&repo(), true).expect("plan-format sources readable");
    assert!(
        drifted.is_empty(),
        "run `cargo xtask sync-skills`: {drifted:?}"
    );
}
