//! `cargo xtask bench orch [--check] [--thresholds <file>]`: the orchestration benchmark.
//!
//! Runs the scripted boards in `tests/bench/orch/` with `thrust run` on the fake `claude`
//! (`crates/thrust/tests/fake-claude`), each in a fresh git repository and board DB under the
//! temp dir, and reports:
//!
//! - `overhead_per_task_ms`: the `durations` board's wall time past its ideal makespan (the
//!   scripted sleeps on two workers), per task: worktrees, prompts, hooks, merges, ticks.
//! - `queue_latency_ms`: the longest gap from a task's last scripted step (its `task done`) to
//!   the start of the task waiting on it: merge, unblock and claim.
//! - `conflict_overhead_per_task_ms`: the same overhead on the `conflict` board, two ready tasks
//!   whose write scopes overlap and that rewrite one file.
//! - `recovery_ms`: on the `envfail` board, from the launch of a session that dies before any
//!   output to the launch of its relaunch.
//! - `stall_detection_ms`: on the `stall` board, how long past the run's `--timeout` a session
//!   that hangs takes to be killed and the run to end.
//! - `prompt_bytes_mean`: the mean worker prompt size (informational, no threshold).
//!
//! The fake has fixed usage and only sleeps for duration, so this is a conformance check of
//! orchestration overhead, not a forecast of model time. `--check` fails when a metric is above
//! its threshold in `tests/bench/orch/thresholds.txt` (or `--thresholds <file>`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};

const USAGE: &str = "usage: cargo xtask bench orch [--check] [--thresholds <file>]";

/// The `stall` board's `--timeout`, in ms.
const STALL_TIMEOUT_MS: u64 = 2000;

/// One scripted board: `<name>.plan.json` and `<name>.script.txt` in the bench directory.
struct Scenario {
    name: &'static str,
    workers: u32,
    timeout: &'static str,
}

const SCENARIOS: [Scenario; 4] = [
    Scenario {
        name: "durations",
        workers: 2,
        timeout: "2m",
    },
    Scenario {
        name: "conflict",
        workers: 2,
        timeout: "2m",
    },
    Scenario {
        name: "envfail",
        workers: 1,
        timeout: "2m",
    },
    Scenario {
        name: "stall",
        workers: 1,
        timeout: "2s",
    },
];

/// What one scenario's run left behind.
struct Outcome {
    /// Unix ms when `thrust run` started and ended.
    started: u64,
    ended: u64,
    /// `(unix ms, label, task key, prompt bytes)` from the fake's `stamp` steps.
    stamps: Vec<(u64, String, String, u64)>,
    /// The sessions' outcomes in the run report, in order.
    outcomes: Vec<String>,
}

impl Outcome {
    fn wall(&self) -> u64 {
        self.ended.saturating_sub(self.started)
    }

    /// The `n`th (0-based) stamp `label` of task `key`.
    fn stamp(&self, label: &str, key: &str, n: usize) -> anyhow::Result<u64> {
        self.stamps
            .iter()
            .filter(|(_, l, k, _)| l == label && k == key)
            .nth(n)
            .map(|s| s.0)
            .with_context(|| format!("no stamp #{n} `{label} {key}`"))
    }

    fn count(&self, outcome: &str) -> usize {
        self.outcomes.iter().filter(|o| *o == outcome).count()
    }
}

pub fn run(root: &Path, args: &[String]) -> anyhow::Result<()> {
    let mut check = false;
    let mut thresholds = root.join("tests/bench/orch/thresholds.txt");
    let mut it = args.iter();
    match it.next().map(String::as_str) {
        Some("orch") => {}
        _ => bail!("{USAGE}"),
    }
    while let Some(a) = it.next() {
        match a.as_str() {
            "--check" => check = true,
            "--thresholds" => {
                thresholds = PathBuf::from(it.next().context("--thresholds needs a file")?)
            }
            other => bail!("unknown argument {other}\n{USAGE}"),
        }
    }
    let limits = if check {
        Some(parse_thresholds(
            &std::fs::read_to_string(&thresholds)
                .with_context(|| format!("reading {}", thresholds.display()))?,
        )?)
    } else {
        None
    };
    let metrics = measure(root, &target_dir(root))?;
    for (name, v) in &metrics {
        let limit = limits.as_ref().and_then(|l| l.get(*name));
        match limit {
            Some(l) => println!("{name:<32} {v:>8}  (max {l})"),
            None => println!("{name:<32} {v:>8}"),
        }
    }
    if let Some(limits) = limits {
        check_limits(&metrics, &limits)?;
        println!("bench orch: every metric within {}", thresholds.display());
    }
    Ok(())
}

/// Fails naming every metric above its threshold, or a threshold for a metric not measured.
fn check_limits(
    metrics: &BTreeMap<&'static str, u64>,
    limits: &BTreeMap<String, u64>,
) -> anyhow::Result<()> {
    let mut over = Vec::new();
    for (name, max) in limits {
        let Some(v) = metrics.get(name.as_str()) else {
            bail!("threshold {name} names no metric the bench measures");
        };
        if v > max {
            over.push(format!("{name} {v} > {max}"));
        }
    }
    if !over.is_empty() {
        bail!("bench orch over threshold: {}", over.join(", "));
    }
    Ok(())
}

/// Builds the binaries under `target` and runs every scenario once; the metrics by name.
fn measure(root: &Path, target: &Path) -> anyhow::Result<BTreeMap<&'static str, u64>> {
    let (thrust, fake) = build(root, target)?;
    let base = std::env::temp_dir().join(format!("thrust-bench-orch-{}", std::process::id()));
    let base_s = slash(&base);
    if base_s.contains(char::is_whitespace) {
        bail!("the temp dir {base_s} has a space; the fake's script steps cannot name it");
    }
    let _ = std::fs::remove_dir_all(&base);
    let bench = root.join("tests/bench/orch");
    let mut runs = BTreeMap::new();
    for s in &SCENARIOS {
        eprintln!("bench orch: {} ...", s.name);
        let out = scenario(&bench, &base.join(s.name), s, &thrust, &fake);
        let out = match out {
            Ok(o) => {
                eprintln!(
                    "bench orch: {} took {} ms, sessions {:?}",
                    s.name,
                    o.wall(),
                    o.outcomes
                );
                o
            }
            Err(e) => {
                let _ = std::fs::remove_dir_all(&base);
                return Err(e);
            }
        };
        runs.insert(s.name, out);
    }
    let _ = std::fs::remove_dir_all(&base);
    metrics(&runs)
}

/// The workspace's target directory: `CARGO_TARGET_DIR` (relative to the root) or `target`.
fn target_dir(root: &Path) -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .map(|t| if t.is_absolute() { t } else { root.join(t) })
        .unwrap_or_else(|| root.join("target"))
}

/// The metrics, by name, from each scenario's run; fails when a board did not behave as
/// scripted (the numbers would mean nothing).
fn metrics(runs: &BTreeMap<&str, Outcome>) -> anyhow::Result<BTreeMap<&'static str, u64>> {
    let mut m = BTreeMap::new();
    let d = &runs["durations"];
    if d.count("done") != 4 {
        bail!("durations: expected 4 done sessions, got {:?}", d.outcomes);
    }
    // a 300 then c 200 on one worker, b 500 then d 400 on the other.
    m.insert("overhead_per_task_ms", d.wall().saturating_sub(900) / 4);
    let mut queue = 0;
    for (first, then) in [("a", "c"), ("b", "d")] {
        let gap = d
            .stamp("start", then, 0)?
            .saturating_sub(d.stamp("end", first, 0)?);
        queue = queue.max(gap);
    }
    m.insert("queue_latency_ms", queue);

    let c = &runs["conflict"];
    if c.count("done") < 2 {
        bail!("conflict: expected both tasks done, got {:?}", c.outcomes);
    }
    m.insert(
        "conflict_overhead_per_task_ms",
        c.wall().saturating_sub(400) / 2,
    );

    let e = &runs["envfail"];
    if e.outcomes != ["LAUNCH_FAILED", "done"] {
        bail!(
            "envfail: expected a LAUNCH_FAILED then a done session, got {:?}",
            e.outcomes
        );
    }
    m.insert(
        "recovery_ms",
        e.stamp("launch", "e", 1)?
            .saturating_sub(e.stamp("launch", "e", 0)?),
    );

    let s = &runs["stall"];
    if s.outcomes != ["TIMEOUT"] {
        bail!("stall: expected one TIMEOUT session, got {:?}", s.outcomes);
    }
    let deadline = s.stamp("start", "s", 0)? + STALL_TIMEOUT_MS;
    m.insert("stall_detection_ms", s.ended.saturating_sub(deadline));

    let prompts: Vec<u64> = runs
        .values()
        .flat_map(|o| o.stamps.iter())
        .filter(|s| s.1 == "start" || s.1 == "launch")
        .map(|s| s.3)
        .collect();
    let mean = prompts.iter().sum::<u64>() / (prompts.len() as u64).max(1);
    m.insert("prompt_bytes_mean", mean);
    Ok(m)
}

/// `name value` lines; blank lines and `#` comments skipped.
fn parse_thresholds(text: &str) -> anyhow::Result<BTreeMap<String, u64>> {
    let mut out = BTreeMap::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut w = line.split_whitespace();
        let (Some(name), Some(v), None) = (w.next(), w.next(), w.next()) else {
            bail!("bad threshold line {line:?}: want `name value`");
        };
        let v = v
            .parse()
            .with_context(|| format!("bad threshold value in {line:?}"))?;
        out.insert(name.to_owned(), v);
    }
    Ok(out)
}

/// Builds the debug `thrust` under `target` and the fake `claude` under `<target>/fake-claude`
/// (where the tests' helper builds it, so the two share one build); returns their paths.
fn build(root: &Path, target: &Path) -> anyhow::Result<(PathBuf, PathBuf)> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let fake_target = target.join("fake-claude");
    let steps: [Vec<&std::ffi::OsStr>; 2] = [
        [
            "build",
            "--quiet",
            "-p",
            "thrust-board",
            "--bin",
            "thrust",
            "--target-dir",
        ]
        .map(std::ffi::OsStr::new)
        .into_iter()
        .chain([target.as_os_str()])
        .collect(),
        [
            "build",
            "--quiet",
            "--locked",
            "-p",
            "fake-claude",
            "--target-dir",
        ]
        .map(std::ffi::OsStr::new)
        .into_iter()
        .chain([fake_target.as_os_str()])
        .collect(),
    ];
    for args in steps {
        let status = Command::new(&cargo)
            .args(&args)
            .current_dir(root)
            .status()?;
        if !status.success() {
            bail!("cargo {args:?} failed ({status})");
        }
    }
    let exe = std::env::consts::EXE_SUFFIX;
    Ok((
        target.join("debug").join(format!("thrust{exe}")),
        fake_target.join("debug").join(format!("fake-claude{exe}")),
    ))
}

/// One scenario: a fresh repository and DB in `dir`, its plan as a started worktree board, then
/// `thrust run` on the fake with its script.
fn scenario(
    bench: &Path,
    dir: &Path,
    s: &Scenario,
    thrust: &Path,
    fake: &Path,
) -> anyhow::Result<Outcome> {
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo)?;
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.name", "Bench"],
        &["config", "user.email", "bench@example.invalid"],
        &["config", "commit.gpgsign", "false"],
        &["config", "core.autocrlf", "false"],
    ] {
        git(&repo, args)?;
    }
    std::fs::write(repo.join("README.md"), "bench\n")?;
    std::fs::create_dir_all(repo.join("src/shared"))?;
    std::fs::write(repo.join("src/shared/s.txt"), "base\n")?;
    git(&repo, &["add", "-A"])?;
    git(&repo, &["commit", "-q", "-m", "init"])?;

    let plan = dir.join("plan.json");
    std::fs::copy(bench.join(format!("{}.plan.json", s.name)), &plan)?;
    let script = std::fs::read_to_string(bench.join(format!("{}.script.txt", s.name)))?
        .replace("{dir}", &slash(dir));
    let script_path = dir.join("script.txt");
    std::fs::write(&script_path, script)?;
    let stamps = dir.join("stamps.txt");
    let db = dir.join("board.sqlite");

    let thrust_cmd = |args: &[&str]| {
        let mut c = Command::new(thrust);
        c.args(args)
            .current_dir(&repo)
            .env("THRUST_BOARD_DB", &db)
            .env("THRUST_CLAUDE_BIN", fake)
            .env("FAKE_CLAUDE_SCRIPT", &script_path)
            .env("FAKE_CLAUDE_STAMPS", &stamps)
            // A roomy pinned machine, so the host's free memory never changes the workers.
            .env(
                "THRUST_TEST_MEM",
                format!("{},{}", 64u64 << 30, 64u64 << 30),
            )
            .env("THRUST_TEST_CPUS", "8")
            .env_remove("THRUST_RUN_RESERVE")
            .env_remove("THRUST_SESSION")
            .env_remove("THRUST_HEADLESS")
            .env_remove("THRUST_ASCII")
            .stdin(Stdio::null());
        c
    };
    let created = output(thrust_cmd(&[
        "board",
        "create",
        &slash(&plan),
        "--mode",
        "worktree",
        "--target",
        "main",
        "--session",
        "bench",
        "--json",
    ]))?;
    let board = json_str(&created, "id")
        .with_context(|| format!("{}: no board id in {created}", s.name))?;
    output(thrust_cmd(&[
        "board",
        "start",
        "--board",
        &board,
        "--session",
        "bench",
    ]))?;

    let workers = s.workers.to_string();
    let started = now_ms();
    let t = Instant::now();
    let out = thrust_cmd(&[
        "run",
        "--board",
        &board,
        "--workers",
        &workers,
        "--timeout",
        s.timeout,
        "--json",
    ])
    .output()?;
    let ended = started + t.elapsed().as_millis() as u64;
    let stdout = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() {
        bail!(
            "{}: thrust run failed ({}):\n{stdout}{}",
            s.name,
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let stamps = std::fs::read_to_string(&stamps).unwrap_or_default();
    Ok(Outcome {
        started,
        ended,
        stamps: parse_stamps(&stamps),
        outcomes: json_strs(&stdout, "outcome"),
    })
}

/// `<ms> <label> <key> <prompt bytes>` lines.
fn parse_stamps(text: &str) -> Vec<(u64, String, String, u64)> {
    text.lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            let ms = w.next()?.parse().ok()?;
            let label = w.next()?.to_owned();
            let key = w.next()?.to_owned();
            let bytes = w.next()?.parse().ok()?;
            Some((ms, label, key, bytes))
        })
        .collect()
}

/// Every string value of `"key":"..."` in compact JSON (values with no escapes: ids, codes).
fn json_strs(json: &str, key: &str) -> Vec<String> {
    let pat = format!("\"{key}\":\"");
    json.match_indices(&pat)
        .filter_map(|(i, _)| {
            let rest = &json[i + pat.len()..];
            rest.find('"').map(|end| rest[..end].to_owned())
        })
        .collect()
}

fn json_str(json: &str, key: &str) -> Option<String> {
    json_strs(json, key).into_iter().next()
}

fn git(dir: &Path, args: &[&str]) -> anyhow::Result<()> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()?;
    if !out.status.success() {
        bail!(
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(())
}

/// Stdout of a command that must succeed.
fn output(mut c: Command) -> anyhow::Result<String> {
    let out = c.output()?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.status.success() {
        bail!(
            "{c:?} failed ({}):\n{stdout}{}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(stdout)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn slash(p: &Path) -> String {
    p.display().to_string().replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The whole bench (`cargo test -p xtask -- --ignored`): it passes the stored thresholds and
    /// fails once one is lowered below its measured value. Built in `<target>/fake-claude`, since
    /// `cargo test` holds the main build directory's lock.
    #[test]
    #[ignore = "runs every scripted board; CI runs `cargo xtask bench orch --check`"]
    fn bench_passes_stored_thresholds_and_fails_a_lowered_one() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let target = target_dir(root).join("fake-claude");
        let metrics = measure(root, &target).unwrap();
        println!("{metrics:?}");
        let text = std::fs::read_to_string(root.join("tests/bench/orch/thresholds.txt")).unwrap();
        let limits = parse_thresholds(&text).unwrap();
        check_limits(&metrics, &limits).unwrap();
        for name in limits.keys() {
            let mut lowered = limits.clone();
            let measured = metrics[name.as_str()];
            if measured == 0 {
                continue;
            }
            lowered.insert(name.clone(), measured - 1);
            let err = check_limits(&metrics, &lowered).unwrap_err().to_string();
            assert!(err.contains(name.as_str()), "{err}");
        }
    }

    #[test]
    fn check_names_each_metric_over_its_threshold() {
        let metrics = BTreeMap::from([("recovery_ms", 100), ("queue_latency_ms", 50)]);
        let ok = BTreeMap::from([("recovery_ms".to_owned(), 100)]);
        assert!(check_limits(&metrics, &ok).is_ok());
        let low = BTreeMap::from([
            ("recovery_ms".to_owned(), 99),
            ("queue_latency_ms".to_owned(), 10),
        ]);
        let err = check_limits(&metrics, &low).unwrap_err().to_string();
        assert!(err.contains("recovery_ms 100 > 99"), "{err}");
        assert!(err.contains("queue_latency_ms 50 > 10"), "{err}");
        let unknown = BTreeMap::from([("nope".to_owned(), 1)]);
        assert!(check_limits(&metrics, &unknown).is_err());
    }

    #[test]
    fn thresholds_parse_and_refuse_junk() {
        let t = parse_thresholds("# c\n\nqueue_latency_ms 900\nrecovery_ms  50\n").unwrap();
        assert_eq!(t["queue_latency_ms"], 900);
        assert_eq!(t["recovery_ms"], 50);
        assert!(parse_thresholds("x\n").is_err());
        assert!(parse_thresholds("x 1 2\n").is_err());
        assert!(parse_thresholds("x many\n").is_err());
    }

    #[test]
    fn stamps_and_report_fields_parse() {
        let s = parse_stamps("100 start a 42\nbad\n250 end a 42\n");
        assert_eq!(s.len(), 2);
        assert_eq!(s[1], (250, "end".into(), "a".into(), 42));
        let rep = r#"{"sessions":[{"outcome":"LAUNCH_FAILED"},{"outcome":"done"}]}"#;
        assert_eq!(json_strs(rep, "outcome"), ["LAUNCH_FAILED", "done"]);
        assert_eq!(json_str(rep, "missing"), None);
    }
}
