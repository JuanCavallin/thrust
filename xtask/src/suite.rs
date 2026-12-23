//! `cargo xtask suite`: every test program of the workspace, several at a time. `cargo test` runs
//! them one after another, so each program's slowest test holds up the rest.
//!
//! Passed programs are noted under the target dir while the run goes on. A run that was killed
//! (a verify at its time limit) leaves the note, and the next run on the same clean tree goes on
//! with the programs that had not passed; a run that ends, green or red, removes it. The output
//! reads like `cargo test --no-fail-fast`, so whatever finds failing tests in it still does.

use std::collections::{HashSet, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, PoisonError};

use serde_json::Value;

/// How many programs run at once: `THRUST_TEST_JOBS`, else a quarter of the cores, at most 4.
const JOBS_ENV: &str = "THRUST_TEST_JOBS";

#[derive(Debug, Clone, PartialEq, Eq)]
struct Program {
    exe: PathBuf,
    /// The package's directory: where cargo runs its tests.
    dir: PathBuf,
    src: PathBuf,
    /// What reruns it: `-p thrust-board --test merge`.
    selector: String,
    /// The package's own binaries, as cargo names them to its tests at run time.
    bins: Vec<(String, PathBuf)>,
}

impl Program {
    /// The file name holds cargo's hash of the profile, features and compiler.
    fn id(&self) -> String {
        self.exe
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    }
}

pub fn run(root: &Path) -> anyhow::Result<()> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let built = Command::new(cargo)
        .args(["test", "--workspace", "--no-run", "--message-format=json"])
        .current_dir(root)
        .stderr(std::process::Stdio::inherit())
        .output()?;
    let messages = String::from_utf8_lossy(&built.stdout);
    if !built.status.success() {
        for m in messages
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        {
            if let Some(text) = m["message"]["rendered"].as_str() {
                eprint!("{text}");
            }
        }
        anyhow::bail!("the tests do not build");
    }
    let mut programs = programs(&messages);
    anyhow::ensure!(!programs.is_empty(), "cargo named no test program");
    // The longest first, so none is left to run alone at the end; the source's size stands in
    // for a duration.
    programs.sort_by_key(|p| std::cmp::Reverse(std::fs::metadata(&p.src).map_or(0, |m| m.len())));

    let note = note_path(root);
    let tree = clean_tree(root);
    let passed = tree
        .as_deref()
        .map(|t| read_note(&note, t))
        .unwrap_or_default();
    let before = programs.len();
    programs.retain(|p| !passed.contains(&p.id()));
    if programs.len() < before {
        eprintln!(
            "xtask suite: {} of {before} test programs passed on this tree in the stopped run; \
             running the other {}",
            before - programs.len(),
            programs.len()
        );
    }
    if let Some(t) = &tree
        && passed.is_empty()
    {
        std::fs::write(&note, format!("{t}\n"))?;
    }

    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    let jobs = std::env::var(JOBS_ENV)
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or((cores / 4).min(4))
        .max(1);
    let failed = run_all(programs, jobs, cores, |p| {
        if tree.is_some() {
            add_to_note(&note, &p.id());
        }
    });
    let _ = std::fs::remove_file(&note);
    match failed.as_slice() {
        [] => Ok(()),
        [one] => anyhow::bail!("test failed, to rerun pass `{one}`"),
        many => {
            eprintln!("error: {} targets failed:", many.len());
            for s in many {
                eprintln!("    `{s}`");
            }
            anyhow::bail!("tests failed")
        }
    }
}

/// Runs `programs`, `jobs` at a time, and returns the selectors of the failed ones in the order
/// their output was printed.
fn run_all(
    programs: Vec<Program>,
    jobs: usize,
    cores: usize,
    passed: impl Fn(&Program) + Sync,
) -> Vec<String> {
    // Together the programs get one thread per core. Most tests start processes, and Windows
    // starts fewer of them per second, or none (os error 1450), when more ask at once.
    let threads = (cores / jobs).max(2);
    let queue = Mutex::new(VecDeque::from(programs));
    let failed = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..jobs {
            s.spawn(|| {
                loop {
                    let next = queue
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .pop_front();
                    let Some(p) = next else { break };
                    let out = Command::new(&p.exe)
                        .current_dir(&p.dir)
                        .env("CARGO_MANIFEST_DIR", &p.dir)
                        .envs(p.bins.iter().map(|(k, v)| (k, v)))
                        .env("RUST_TEST_THREADS", threads.to_string())
                        .output();
                    // Held while printing: a program's lines stay together, in `failed`'s order.
                    let mut failed = failed.lock().unwrap_or_else(PoisonError::into_inner);
                    let mut text = format!("     Running {} ({})\n", p.src.display(), p.id());
                    let ok = match out {
                        Ok(o) => {
                            text.push_str(&String::from_utf8_lossy(&o.stderr));
                            text.push_str(&String::from_utf8_lossy(&o.stdout));
                            if !o.status.success() {
                                text.push_str(&format!("process ended with {}\n", o.status));
                            }
                            o.status.success()
                        }
                        Err(e) => {
                            text.push_str(&format!("could not start: {e}\n"));
                            false
                        }
                    };
                    let mut stdout = std::io::stdout().lock();
                    let _ = stdout.write_all(text.as_bytes());
                    let _ = stdout.flush();
                    if ok {
                        passed(&p);
                    } else {
                        failed.push(p.selector);
                    }
                }
            });
        }
    });
    failed.into_inner().unwrap_or_else(PoisonError::into_inner)
}

/// The test programs in cargo's `--message-format=json` output.
fn programs(messages: &str) -> Vec<Program> {
    let built: Vec<Value> = messages
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .filter(|m: &Value| m["reason"] == "compiler-artifact")
        .collect();
    let bins = |package: &Value| {
        built
            .iter()
            .filter(|m| {
                m["package_id"] == *package
                    && m["target"]["kind"][0] == "bin"
                    && m["profile"]["test"] == false
            })
            .filter_map(|m| {
                let name = m["target"]["name"].as_str()?;
                Some((
                    format!("CARGO_BIN_EXE_{name}"),
                    m["executable"].as_str()?.into(),
                ))
            })
            .collect()
    };
    built
        .iter()
        .filter(|m| m["profile"]["test"] == true)
        .filter_map(|m| {
            let name = m["target"]["name"].as_str()?;
            let kind = match m["target"]["kind"][0].as_str()? {
                "test" => format!("--test {name}"),
                "bin" => format!("--bin {name}"),
                "example" => format!("--example {name}"),
                "bench" => format!("--bench {name}"),
                _ => "--lib".to_owned(),
            };
            Some(Program {
                exe: m["executable"].as_str()?.into(),
                dir: Path::new(m["manifest_path"].as_str()?).parent()?.into(),
                src: m["target"]["src_path"].as_str()?.into(),
                selector: format!("-p {} {kind}", package(m["package_id"].as_str()?)?),
                bins: bins(&m["package_id"]),
            })
        })
        .collect()
}

/// The package a cargo id names: `path+file:///r/crates/thrust#thrust-board@0.1.0`, or without
/// the name where it is the directory's (`path+file:///r/xtask#0.1.0`).
fn package(id: &str) -> Option<&str> {
    let (url, rest) = id.rsplit_once('#')?;
    match rest.split_once('@') {
        Some((name, _)) => Some(name),
        None => url.rsplit('/').next(),
    }
}

fn note_path(root: &Path) -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .filter(|v| !v.is_empty())
        .map_or_else(|| PathBuf::from("target"), PathBuf::from);
    root.join(target).join("xtask-suite-passed")
}

/// HEAD's tree, when the checkout holds exactly that; `None` keeps no note.
fn clean_tree(root: &Path) -> Option<String> {
    let git = |args: &[&str]| {
        let o = Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .ok()?;
        o.status
            .success()
            .then(|| String::from_utf8_lossy(&o.stdout).trim().to_owned())
    };
    git(&["status", "--porcelain"])?
        .is_empty()
        .then(|| git(&["rev-parse", "HEAD^{tree}"]))?
}

/// The programs noted as passed on `tree`: the note's first line names its tree.
fn read_note(path: &Path, tree: &str) -> HashSet<String> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let mut lines = text.lines();
    if lines.next() != Some(tree) {
        return HashSet::new();
    }
    lines.map(str::to_owned).collect()
}

fn add_to_note(path: &Path, id: &str) {
    if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(path) {
        let _ = f.write_all(format!("{id}\n").as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_test_programs_in_cargos_messages() {
        let line = |id: &str, kind: &str, name: &str, test: bool| {
            serde_json::json!({
                "reason": "compiler-artifact",
                "package_id": id,
                "manifest_path": "/r/crates/thrust/Cargo.toml",
                "target": {"kind": [kind], "name": name, "src_path": "/r/x.rs"},
                "profile": {"test": test},
                "executable": "/r/target/debug/deps/x-1",
            })
            .to_string()
        };
        let out = [
            line(
                "path+file:///r/crates/thrust#thrust-board@0.1.0",
                "test",
                "merge",
                true,
            ),
            line(
                "path+file:///r/crates/thrust#thrust-board@0.1.0",
                "bin",
                "thrust",
                false,
            ),
            line(
                "path+file:///r/crates/thrust-core#0.1.0",
                "lib",
                "thrust_core",
                true,
            ),
            r#"{"reason":"build-finished","success":true}"#.to_owned(),
        ]
        .join("\n");
        let found = programs(&out);
        let selectors: Vec<&str> = found.iter().map(|p| p.selector.as_str()).collect();
        assert_eq!(
            selectors,
            ["-p thrust-board --test merge", "-p thrust-core --lib"]
        );
        assert_eq!(found[0].dir, Path::new("/r/crates/thrust"));
        let exe = PathBuf::from("/r/target/debug/deps/x-1");
        assert_eq!(found[0].bins, [("CARGO_BIN_EXE_thrust".to_owned(), exe)]);
        assert!(found[1].bins.is_empty());
    }

    #[test]
    fn the_note_counts_only_for_its_own_tree() {
        let dir = tempfile::tempdir().unwrap();
        let note = dir.path().join("passed");
        assert!(read_note(&note, "t1").is_empty());
        std::fs::write(&note, "t1\n").unwrap();
        add_to_note(&note, "merge-1.exe");
        add_to_note(&note, "gate-2.exe");
        assert_eq!(read_note(&note, "t1").len(), 2);
        assert!(read_note(&note, "t1").contains("merge-1.exe"));
        assert!(read_note(&note, "t2").is_empty());
    }
}
