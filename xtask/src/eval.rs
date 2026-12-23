//! `cargo xtask eval`: paired evaluation of two or more arms (configs) on a fixed task set.
//!
//! Two corpora: `eval/history/<key>/` (tasks replayed from thrust's own history: a base commit,
//! the merge commit, a one-task plan, and hidden tests taken from the merge commit) and
//! `tools/bench/fixtures/<name>/` (fixture.json v2, see tools/bench/FIXTURES.md). Arms are named
//! in `eval/arms.json`; an arm's fingerprint is a hash of its config.
//! `--history <dir> --repo <dir>` replays another repository's commits instead: `eval/external/`
//! holds such tasks, one directory per task as in `eval/history/`.
//!
//! Each cell (task, run, arm) starts from a fresh git repo with no history past the base, runs
//! the arm on the user's own Claude login (billing variables are stripped from every child),
//! then copies the hidden tests in from pristine and runs them. Cells land in
//! `<out>/cells.jsonl`; `<out>/lock.json` pins the config and task hashes, so a rerun resumes
//! (finished cells are skipped) and refuses a changed config. A pair with an infra fault (plan
//! limit, API error, out of memory, a spawn failure) is rerun as a whole; agent failures,
//! timeouts and caps stay in the denominator. The report gives pass rate, wall time, cost per
//! landed task and per passing hidden test, with paired bootstrap intervals, an exact sign
//! test, Wilcoxon's signed-rank test and the floor p-value of the sample (docs/eval.md).
//!
//! `--dry-run` validates the set without running agents: history tasks against git, fixtures
//! with `node tools/bench/check.mjs`, and (with a thrust binary) each fixture's route against
//! its expected route; `--screen` also checks that each history task's tests fail at the base
//! and pass at the merge commit 3 of 3 times.
//!
//! A `planner` arm (`eval/planner.rs`) does not implement a history task: it plans it, and the
//! plan's write scopes are scored against the files the merge commit changed (docs/eval.md).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use serde_json::{Map, Value, json};

mod corpus;
mod planner;

const USAGE: &str = "usage: cargo xtask eval --fingerprint A,B[,C...] [--runs N] [--budget USD] \
[--corpus history|fixtures|all] [--task <id>]... [--out <dir>] [--thrust <exe>] \
[--dry-run [--screen] [--stability N]] [--arms <file>] [--history <dir>] [--repo <dir>] \
[--fixtures <dir>]";

/// Below this many pairs the report draws no conclusion.
const MIN_PAIRS: usize = 6;
/// Pair attempts when a cell has an infra fault (the first run plus reruns).
const PAIR_ATTEMPTS: u32 = 3;
const BOOTSTRAP_ITERS: usize = 2000;

/// Variables that would bill an API account instead of the user's plan, plus nesting markers
/// and thrust secrets: the list in crates/thrust/src/proc/mod.rs (a test keeps them in step).
const STRIPPED_ENV: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_BEDROCK_BASE_URL",
    "ANTHROPIC_VERTEX_BASE_URL",
    "ANTHROPIC_VERTEX_PROJECT_ID",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "ANTHROPIC_FOUNDRY_API_KEY",
    "ANTHROPIC_FOUNDRY_RESOURCE",
    "ANTHROPIC_FOUNDRY_BASE_URL",
    "AWS_BEARER_TOKEN_BEDROCK",
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
    "CODEX_API_KEY",
    "CODEX_ACCESS_TOKEN",
    "AI_GATEWAY_API_KEY",
    "JEV_API_KEY",
    "CLAUDECODE",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_SSE_PORT",
    "THRUST_OPERATOR_TOKEN",
    "THRUST_VAPID_PRIVATE_KEY",
    "THRUST_CLAUDE_LOCAL_TOKEN",
    "PORT",
];

const ARM_KINDS: &[&str] = &["thrust", "native", "auto", "oracle", "noop", "planner"];
/// The execution modes `thrust run --mode` takes (`thrust_core::execmode`); a `thrust` arm names
/// one in `mode`.
const ARM_MODES: &[&str] = &["default", "overnight", "thrifty", "turbo"];

// ---------------------------------------------------------------------------------------------
// Options

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Corpus {
    History,
    Fixtures,
    All,
}

#[derive(Debug)]
struct Opts {
    arms: Vec<String>,
    runs: u32,
    budget: Option<f64>,
    corpus: Corpus,
    tasks: Vec<String>,
    out: PathBuf,
    thrust: Option<PathBuf>,
    dry_run: bool,
    screen: bool,
    stability: u32,
    arms_file: PathBuf,
    history: PathBuf,
    /// The git repo that holds the history tasks' commits; this one unless `--repo` names another.
    repo: PathBuf,
    fixtures: PathBuf,
}

fn parse_opts(root: &Path, args: &[String]) -> anyhow::Result<Opts> {
    let mut o = Opts {
        arms: Vec::new(),
        runs: 1,
        budget: None,
        corpus: Corpus::All,
        tasks: Vec::new(),
        out: std::env::temp_dir().join("thrust-eval"),
        thrust: None,
        dry_run: false,
        screen: false,
        stability: 3,
        arms_file: root.join("eval/arms.json"),
        history: root.join("eval/history"),
        repo: root.to_path_buf(),
        fixtures: root.join("tools/bench/fixtures"),
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || {
            it.next()
                .cloned()
                .with_context(|| format!("{a} needs a value\n{USAGE}"))
        };
        match a.as_str() {
            "--fingerprint" => {
                o.arms = val()?
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            }
            "--runs" => o.runs = val()?.parse().context("--runs takes a count")?,
            "--budget" => {
                let b: f64 = val()?.parse().context("--budget takes dollars")?;
                if !(b.is_finite() && b > 0.0) {
                    bail!("--budget must be a positive number of dollars");
                }
                o.budget = Some(b);
            }
            "--corpus" => {
                o.corpus = match val()?.as_str() {
                    "history" => Corpus::History,
                    "fixtures" => Corpus::Fixtures,
                    "all" => Corpus::All,
                    other => bail!("--corpus {other}: history, fixtures or all"),
                }
            }
            "--task" => o.tasks.push(val()?),
            "--out" => o.out = PathBuf::from(val()?),
            "--thrust" => o.thrust = Some(PathBuf::from(val()?)),
            "--dry-run" => o.dry_run = true,
            "--screen" => o.screen = true,
            "--stability" => o.stability = val()?.parse().context("--stability takes a count")?,
            "--arms" => o.arms_file = PathBuf::from(val()?),
            "--history" => o.history = PathBuf::from(val()?),
            "--repo" => o.repo = std::path::absolute(val()?)?,
            "--fixtures" => o.fixtures = PathBuf::from(val()?),
            other => bail!("unknown argument {other}\n{USAGE}"),
        }
    }
    if o.runs == 0 || o.stability == 0 {
        bail!("--runs and --stability must be at least 1");
    }
    if o.screen && !o.dry_run {
        bail!("--screen goes with --dry-run");
    }
    if !o.dry_run && o.arms.len() < 2 {
        bail!("--fingerprint needs at least two arms, A,B\n{USAGE}");
    }
    if !o.dry_run && o.budget.is_none() {
        bail!("--budget <usd> is required: it stops new cells once the spend reaches it");
    }
    Ok(o)
}

pub fn run(root: &Path, args: &[String]) -> anyhow::Result<()> {
    match args.first().map(String::as_str) {
        Some("mine") => return corpus::mine(root, &args[1..]),
        Some("rescore") => return corpus::rescore(root, &args[1..]),
        _ => {}
    }
    let o = parse_opts(root, args)?;
    let arms = load_arms(&o.arms_file)?;
    let tasks = load_tasks(root, &o)?;
    if o.dry_run {
        return dry_run(root, &o, &arms, &tasks);
    }
    let chosen = o
        .arms
        .iter()
        .map(|name| {
            arms.iter()
                .find(|a| &a.name == name || a.fingerprint.starts_with(name.as_str()))
                .cloned()
                .with_context(|| format!("no arm {name} in {}", o.arms_file.display()))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    for a in &chosen {
        if let Some(p) = &a.pending {
            bail!(
                "arm {} waits on {p}: its setting does not exist yet",
                a.name
            );
        }
    }
    if tasks.is_empty() {
        bail!("no tasks selected");
    }
    let planners = chosen.iter().filter(|a| a.kind == "planner").count();
    if planners > 0 && planners < chosen.len() {
        bail!("planner arms are compared with planner arms: a plan has no hidden tests to pass");
    }
    if planners > 0
        && tasks
            .iter()
            .any(|t| !matches!(t.source, Source::History(_)))
    {
        bail!("planner arms replay history tasks: use --corpus history");
    }
    run_eval(root, &o, &chosen, &tasks)
}

// ---------------------------------------------------------------------------------------------
// Arms

#[derive(Debug, Clone)]
struct Arm {
    name: String,
    kind: String,
    config: Map<String, Value>,
    fingerprint: String,
    workers: u32,
    /// `thrust run --mode` for a `thrust` arm. Its preset sets the worker count unless the arm
    /// names `workers` too.
    mode: Option<String>,
    adaptive_route: Option<String>,
    env: BTreeMap<String, String>,
    pending: Option<String>,
    plans: Option<BTreeMap<String, Value>>,
}

/// A stable 16-hex-digit FNV-1a hash (thrust_core::outcome::hash_hex).
fn hash_hex(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

fn parse_arm(name: &str, v: &Value) -> anyhow::Result<Arm> {
    let config = v
        .as_object()
        .cloned()
        .with_context(|| format!("arm {name} is not an object"))?;
    let kind = config
        .get("kind")
        .and_then(Value::as_str)
        .with_context(|| format!("arm {name} has no kind"))?
        .to_owned();
    if !ARM_KINDS.contains(&kind.as_str()) {
        bail!(
            "arm {name}: kind {kind} is not one of {}",
            ARM_KINDS.join("|")
        );
    }
    let workers = match config.get("workers") {
        None => 2,
        Some(w) => {
            w.as_u64()
                .filter(|w| (1..=16).contains(w))
                .with_context(|| format!("arm {name}: workers must be 1..16"))? as u32
        }
    };
    let mode = match config.get("mode") {
        None => None,
        Some(m) => {
            let m = m
                .as_str()
                .filter(|m| ARM_MODES.contains(m))
                .with_context(|| {
                    format!("arm {name}: mode must be one of {}", ARM_MODES.join("|"))
                })?;
            if kind != "thrust" {
                bail!("arm {name}: mode only applies to a thrust arm, not {kind}");
            }
            Some(m.to_owned())
        }
    };
    let adaptive_route = match config.get("adaptiveRoute") {
        None => None,
        Some(value) => {
            if kind != "thrust" {
                bail!("arm {name}: adaptiveRoute only applies to a thrust arm");
            }
            let policy = value
                .as_str()
                .filter(|v| matches!(*v, "off" | "shadow" | "on"))
                .with_context(|| format!("arm {name}: adaptiveRoute must be off, shadow or on"))?;
            Some(policy.to_owned())
        }
    };
    let mut env = BTreeMap::new();
    if let Some(e) = config.get("env") {
        for (k, v) in e
            .as_object()
            .with_context(|| format!("arm {name}: env must map names to strings"))?
        {
            if STRIPPED_ENV.iter().any(|s| s.eq_ignore_ascii_case(k)) {
                bail!("arm {name}: env may not set {k} (billing or secret variable)");
            }
            let v = v
                .as_str()
                .with_context(|| format!("arm {name}: env {k} must be a string"))?;
            env.insert(k.clone(), v.to_owned());
        }
    }
    let pending = config
        .get("pending")
        .and_then(Value::as_str)
        .map(str::to_owned);
    // The fingerprint covers what changes behavior: everything but the description and pending.
    let mut fp = config.clone();
    fp.remove("description");
    fp.remove("pending");
    let fingerprint = hash_hex(Value::Object(fp).to_string().as_bytes());
    Ok(Arm {
        name: name.to_owned(),
        kind,
        config,
        fingerprint,
        workers,
        mode,
        adaptive_route,
        env,
        pending,
        plans: None,
    })
}

fn load_arms(path: &Path) -> anyhow::Result<Vec<Arm>> {
    let v: Value = serde_json::from_str(
        &std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?,
    )
    .with_context(|| format!("parsing {}", path.display()))?;
    let arms = v
        .get("arms")
        .and_then(Value::as_object)
        .with_context(|| format!("{} has no arms object", path.display()))?;
    arms.iter()
        .map(|(n, a)| {
            let mut arm = parse_arm(n, a)?;
            if let Some(plans) = a.get("plansFile") {
                if arm.kind != "thrust" {
                    bail!("arm {n}: plansFile requires kind thrust");
                }
                let plans = plans
                    .as_str()
                    .filter(|p| !p.is_empty())
                    .with_context(|| format!("arm {n}: plansFile must name a JSON file"))?;
                let file = path.parent().unwrap_or_else(|| Path::new(".")).join(plans);
                let values: BTreeMap<String, Value> = serde_json::from_value(read_json(&file)?)?;
                let digest = hash_hex(serde_json::to_string(&values)?.as_bytes());
                arm.fingerprint = hash_hex(format!("{}:{digest}", arm.fingerprint).as_bytes());
                arm.plans = Some(values);
            }
            Ok(arm)
        })
        .collect()
}

/// The config keys two arms disagree on (description and pending ignored).
fn arm_differences(a: &Arm, b: &Arm) -> Vec<String> {
    let keys: BTreeSet<&String> = a.config.keys().chain(b.config.keys()).collect();
    keys.into_iter()
        .filter(|k| !matches!(k.as_str(), "description" | "pending"))
        .filter(|k| a.config.get(*k) != b.config.get(*k))
        .cloned()
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Tasks

#[derive(Debug, Clone)]
struct History {
    base: String,
    merge: String,
    hidden: Vec<String>,
    tests: Vec<Vec<String>>,
}

#[derive(Debug, Clone)]
struct Fixture {
    hidden: Vec<String>,
    hidden_dest: String,
    parse: String,
    hidden_count: u64,
}

#[derive(Debug, Clone)]
enum Source {
    History(History),
    Fixture(Fixture),
}

#[derive(Debug, Clone)]
struct Task {
    /// `history/<key>` or `fixtures/<name>`.
    id: String,
    dir: PathBuf,
    hash: String,
    max_wall: Duration,
    max_cost: f64,
    expected_route: Option<String>,
    tolerance: f64,
    source: Source,
}

fn read_json(path: &Path) -> anyhow::Result<Value> {
    serde_json::from_str(
        &std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?,
    )
    .with_context(|| format!("parsing {}", path.display()))
}

fn argv(v: &Value) -> Option<Vec<String>> {
    let a = v.as_array()?;
    let out: Vec<String> = a
        .iter()
        .filter_map(|s| s.as_str().map(str::to_owned))
        .collect();
    (!out.is_empty() && out.len() == a.len()).then_some(out)
}

/// A hash of every file under `dir`: relative path and bytes, in path order.
fn dir_hash(dir: &Path) -> anyhow::Result<String> {
    let mut files = Vec::new();
    walk(dir, &mut files)?;
    files.sort();
    let mut buf = Vec::new();
    for f in files {
        let rel = f.strip_prefix(dir).unwrap_or(&f);
        buf.extend(rel.to_string_lossy().replace('\\', "/").as_bytes());
        buf.push(0);
        buf.extend(std::fs::read(&f)?);
        buf.push(0);
    }
    Ok(hash_hex(&buf))
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> anyhow::Result<()> {
    for e in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let e = e?;
        let p = e.path();
        if e.file_type()?.is_dir() {
            walk(&p, out)?;
        } else {
            out.push(p);
        }
    }
    Ok(())
}

fn caps(v: &Value, what: &str) -> anyhow::Result<(Duration, f64)> {
    let wall = v["caps"]["maxWallSec"].as_f64().filter(|x| *x > 0.0);
    let cost = v["caps"]["maxCostUsd"].as_f64().filter(|x| *x > 0.0);
    match (wall, cost) {
        (Some(w), Some(c)) => Ok((Duration::from_secs_f64(w), c)),
        _ => bail!("{what}: caps.maxWallSec and caps.maxCostUsd must be positive"),
    }
}

fn load_history(dir: &Path, key: &str) -> anyhow::Result<Task> {
    let v = read_json(&dir.join("task.json"))?;
    let id = format!("history/{key}");
    let s = |k: &str| {
        v[k].as_str()
            .map(str::to_owned)
            .with_context(|| format!("{id}: {k} is missing"))
    };
    let hidden: Vec<String> = v["hidden"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let tests: Vec<Vec<String>> = v["tests"]
        .as_array()
        .map(|a| a.iter().filter_map(argv).collect())
        .unwrap_or_default();
    if hidden.is_empty() || tests.is_empty() {
        bail!("{id}: hidden and tests must be non-empty");
    }
    let (max_wall, max_cost) = caps(&v, &id)?;
    let (base, merge) = (s("base")?, s("merge")?);
    Ok(Task {
        id: id.clone(),
        dir: dir.to_path_buf(),
        hash: dir_hash(dir)?,
        max_wall,
        max_cost,
        expected_route: Some("single".to_owned()),
        tolerance: 0.1,
        source: Source::History(History {
            base,
            merge,
            hidden,
            tests,
        }),
    })
}

/// A v2 fixture, or `None` for a v1 (legacy) one.
fn load_fixture(dir: &Path, name: &str) -> anyhow::Result<Option<Task>> {
    let v = read_json(&dir.join("fixture.json"))?;
    if v["schema"].as_u64() != Some(2) {
        return Ok(None);
    }
    let id = format!("fixtures/{name}");
    let hidden = argv(&v["hidden"]).with_context(|| format!("{id}: hidden is not a command"))?;
    let (max_wall, max_cost) = caps(&v, &id)?;
    Ok(Some(Task {
        id: id.clone(),
        dir: dir.to_path_buf(),
        hash: dir_hash(dir)?,
        max_wall,
        max_cost,
        expected_route: v["expectedRoute"].as_str().map(str::to_owned),
        tolerance: v["tolerance"].as_f64().unwrap_or(0.1),
        source: Source::Fixture(Fixture {
            hidden,
            hidden_dest: v["hiddenDest"].as_str().unwrap_or("tests").to_owned(),
            parse: v["parse"]
                .as_str()
                .with_context(|| format!("{id}: parse is missing"))?
                .to_owned(),
            hidden_count: v["hiddenCount"]
                .as_u64()
                .with_context(|| format!("{id}: hiddenCount is missing"))?,
        }),
    }))
}

fn subdirs(dir: &Path) -> anyhow::Result<Vec<String>> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut names = Vec::new();
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        if e.file_type()?.is_dir() {
            names.push(e.file_name().to_string_lossy().into_owned());
        }
    }
    names.sort();
    Ok(names)
}

fn load_tasks(_root: &Path, o: &Opts) -> anyhow::Result<Vec<Task>> {
    let mut tasks = Vec::new();
    if o.corpus != Corpus::Fixtures {
        for k in subdirs(&o.history)? {
            tasks.push(load_history(&o.history.join(&k), &k)?);
        }
    }
    if o.corpus != Corpus::History {
        for n in subdirs(&o.fixtures)? {
            if let Some(t) = load_fixture(&o.fixtures.join(&n), &n)? {
                tasks.push(t);
            }
        }
    }
    if !o.tasks.is_empty() {
        for want in &o.tasks {
            if !tasks
                .iter()
                .any(|t| &t.id == want || t.id.ends_with(&format!("/{want}")))
            {
                bail!("no task {want} in the selected corpus");
            }
        }
        tasks.retain(|t| {
            o.tasks
                .iter()
                .any(|w| &t.id == w || t.id.ends_with(&format!("/{w}")))
        });
    }
    Ok(tasks)
}

// ---------------------------------------------------------------------------------------------
// Processes

struct Ran {
    code: Option<i32>,
    out: String,
    timed_out: bool,
    wall: Duration,
}

/// The environment for every child: the parent's minus billing and secret variables.
fn clean_env(cmd: &mut Command) {
    for (k, _) in std::env::vars_os() {
        let ks = k.to_string_lossy();
        if STRIPPED_ENV.iter().any(|s| s.eq_ignore_ascii_case(&ks)) {
            cmd.env_remove(&k);
        }
    }
}

/// Runs `argv` in `cwd` with `env` added, stdin from `input`, stdout and stderr captured
/// together, killed at `limit`. A spawn failure is an `Err`.
fn exec(
    argv: &[String],
    cwd: &Path,
    env: &[(String, String)],
    input: Option<&str>,
    limit: Duration,
) -> anyhow::Result<Ran> {
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .current_dir(cwd)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    clean_env(&mut cmd);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let started = Instant::now();
    let mut child = cmd
        .spawn()
        .with_context(|| format!("spawning {}", argv[0]))?;
    if let Some(text) = input {
        let mut stdin = child.stdin.take().expect("piped stdin");
        let text = text.to_owned();
        std::thread::spawn(move || {
            let _ = stdin.write_all(text.as_bytes());
        });
    }
    let mut so = child.stdout.take().expect("piped stdout");
    let mut se = child.stderr.take().expect("piped stderr");
    let a = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = so.read_to_end(&mut b);
        b
    });
    let b = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = se.read_to_end(&mut b);
        b
    });
    let mut timed_out = false;
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break Some(s);
        }
        if started.elapsed() >= limit {
            timed_out = true;
            let _ = child.kill();
            break child.wait().ok();
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let mut out = String::from_utf8_lossy(&a.join().unwrap_or_default()).into_owned();
    out.push_str(&String::from_utf8_lossy(&b.join().unwrap_or_default()));
    Ok(Ran {
        code: status.and_then(|s| s.code()),
        out,
        timed_out,
        wall: started.elapsed(),
    })
}

fn sv(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| (*s).to_owned()).collect()
}

fn git(cwd: &Path, args: &[&str]) -> anyhow::Result<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .context("running git")?;
    if !out.status.success() {
        bail!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn git_ok(cwd: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .args(args)
        .current_dir(cwd)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn copy_dir(from: &Path, to: &Path) -> anyhow::Result<()> {
    let mut files = Vec::new();
    walk(from, &mut files)?;
    for f in files {
        let dest = to.join(f.strip_prefix(from)?);
        if let Some(p) = dest.parent() {
            std::fs::create_dir_all(p)?;
        }
        std::fs::copy(&f, &dest).with_context(|| format!("copying {}", f.display()))?;
    }
    Ok(())
}

/// Commits everything in `dir` as a new repo on `main`, LF endings kept.
fn init_repo(dir: &Path) -> anyhow::Result<()> {
    git(dir, &["init", "-q", "-b", "main"])?;
    git(dir, &["config", "core.autocrlf", "false"])?;
    git(dir, &["config", "user.name", "eval"])?;
    git(dir, &["config", "user.email", "eval@localhost"])?;
    git(dir, &["add", "-A"])?;
    git(dir, &["commit", "-qm", "base", "--no-verify"])?;
    Ok(())
}

/// A shared clone of `root` in `dir`, detached at `rev`: `rev`'s tree and the history before it
/// (and, through the clone's remote refs, whatever `root` has after it), so `root`'s index and
/// worktrees are untouched.
fn clone_at(root: &Path, rev: &str, dir: &Path) -> anyhow::Result<()> {
    let parent = dir.parent().context("clone dir has no parent")?;
    std::fs::create_dir_all(parent)?;
    git(
        parent,
        &[
            "clone",
            "-q",
            "--shared",
            "--no-checkout",
            &root.to_string_lossy(),
            &dir.to_string_lossy(),
        ],
    )?;
    git(
        dir,
        &[
            "-c",
            "core.autocrlf=false",
            "checkout",
            "-q",
            "--detach",
            rev,
        ],
    )
    .map(|_| ())
}

/// A fresh repo in `dir` holding `rev`'s tree of `root` and no history: the agent cannot see
/// the merge commit.
fn export_rev(root: &Path, rev: &str, dir: &Path) -> anyhow::Result<()> {
    let tmp = dir.with_extension("clone");
    let _ = std::fs::remove_dir_all(&tmp);
    clone_at(root, rev, &tmp)?;
    std::fs::remove_dir_all(tmp.join(".git"))?;
    std::fs::rename(&tmp, dir)?;
    Ok(())
}

/// Writes each hidden path as it is at `merge` into `dir`.
fn copy_history_hidden(root: &Path, h: &History, dir: &Path) -> anyhow::Result<()> {
    for p in &h.hidden {
        let out = Command::new("git")
            .args(["show", &format!("{}:{p}", h.merge)])
            .current_dir(root)
            .output()?;
        if !out.status.success() {
            bail!("{p} is not in {}", h.merge);
        }
        let dest = dir.join(p);
        if let Some(d) = dest.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(&dest, out.stdout)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Scoring

/// Per-test results `(id, ok)` from one hidden run, by the fixture's parser (FIXTURES.md).
fn parse_results(parse: &str, out: &str, junit: Option<&str>) -> Vec<(String, bool)> {
    let mut tests = Vec::new();
    match parse {
        "junit" => {
            let Some(xml) = junit else { return tests };
            let mut rest = xml;
            while let Some(i) = rest.find("<testcase") {
                rest = &rest[i + "<testcase".len()..];
                let head_end = rest.find('>').unwrap_or(rest.len());
                let head = format!(" {}", &rest[..head_end]);
                let attr = |k: &str| {
                    let pat = format!(" {k}=\"");
                    head.find(&pat)
                        .map(|j| {
                            let s = &head[j + pat.len()..];
                            s[..s.find('"').unwrap_or(s.len())].to_owned()
                        })
                        .unwrap_or_default()
                };
                let id = format!("{}::{}", attr("classname"), attr("name"));
                let ok = if head.ends_with('/') {
                    true
                } else {
                    let body_end = rest.find("</testcase>").unwrap_or(rest.len());
                    let body = &rest[..body_end];
                    !(body.contains("<failure")
                        || body.contains("<error")
                        || body.contains("<skipped"))
                };
                tests.push((id, ok));
            }
        }
        "cargo" => {
            for l in out.lines() {
                let Some(rest) = l.strip_prefix("test ") else {
                    continue;
                };
                let Some((name, verdict)) = rest.rsplit_once(" ... ") else {
                    continue;
                };
                match verdict.trim() {
                    "ok" => tests.push((name.to_owned(), true)),
                    "FAILED" | "ignored" => tests.push((name.to_owned(), false)),
                    _ => {}
                }
            }
        }
        _ => {
            for l in out.lines() {
                let (ok, rest) = if let Some(r) = l.strip_prefix("not ok ") {
                    (false, r)
                } else if let Some(r) = l.strip_prefix("ok ") {
                    (true, r)
                } else {
                    continue;
                };
                let Some((_, name)) = rest.split_once(" - ") else {
                    continue;
                };
                let directive = name.contains("# SKIP") || name.contains("# TODO");
                tests.push((name.to_owned(), ok && !directive));
            }
        }
    }
    tests
}

#[derive(Debug, Default, Clone)]
struct Score {
    passed: u64,
    total: u64,
    landed: bool,
    tail: String,
}

fn tail(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.trim().lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// Copies the hidden tests from pristine into `dir` and runs them.
fn score(root: &Path, task: &Task, dir: &Path, target: &Path) -> anyhow::Result<Score> {
    let env = vec![
        (
            "CARGO_TARGET_DIR".to_owned(),
            target.to_string_lossy().into_owned(),
        ),
        ("CARGO_TERM_COLOR".to_owned(), "never".to_owned()),
        ("PYTHONDONTWRITEBYTECODE".to_owned(), "1".to_owned()),
    ];
    let limit = Duration::from_secs(900);
    match &task.source {
        Source::Fixture(f) => {
            copy_dir(&task.dir.join("hidden"), &dir.join(&f.hidden_dest))?;
            let r = exec(&f.hidden, dir, &env, None, limit)?;
            let xml = std::fs::read_to_string(dir.join("hidden-junit.xml")).ok();
            let tests = parse_results(&f.parse, &r.out, xml.as_deref());
            let passed = tests.iter().filter(|t| t.1).count() as u64;
            Ok(Score {
                passed,
                total: f.hidden_count,
                landed: r.code == Some(0) && passed == f.hidden_count,
                tail: tail(&r.out, 6),
            })
        }
        Source::History(h) => {
            copy_history_hidden(root, h, dir)?;
            let mut s = Score {
                landed: true,
                ..Score::default()
            };
            for t in &h.tests {
                let r = exec(t, dir, &env, None, limit)?;
                let tests = parse_results("cargo", &r.out, None);
                s.passed += tests.iter().filter(|t| t.1).count() as u64;
                s.total += tests.len() as u64;
                if r.code != Some(0) {
                    s.landed = false;
                    s.tail = tail(&r.out, 6);
                }
            }
            Ok(s)
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Cells

/// What ended a cell, for the failure taxonomy (docs/eval.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Landed,
    Failed,
    Timeout,
    OverCost,
    Infra,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Status::Landed => "landed",
            Status::Failed => "failed",
            Status::Timeout => "timeout",
            Status::OverCost => "over_cost",
            Status::Infra => "infra",
        }
    }
}

/// An infra fault named by the arm's output, or `None` for an agent outcome.
fn infra_fault(out: &str) -> Option<&'static str> {
    let l = out.to_ascii_lowercase();
    if l.contains("usage limit")
        || l.contains("limit reached")
        || l.contains("rate_limit")
        || l.contains("usage_handoff")
        || l.contains("paused for usage")
        || l.contains("paused (low_usage)")
        || (l.contains("plan window") && l.contains("% used"))
    {
        Some("plan_limit")
    } else if l.contains("api error")
        || l.contains("overloaded_error")
        || l.contains("internal server error")
    {
        Some("api_error")
    } else if l.contains("out of memory") || l.contains("memory allocation of") {
        Some("oom")
    } else if l.contains("daemon") && l.contains("not running") {
        Some("daemon")
    } else {
        None
    }
}

#[derive(Debug, Default, Clone)]
struct ArmRun {
    wall: Duration,
    timed_out: bool,
    cost: f64,
    tokens_in: u64,
    cache_write: u64,
    tokens_out: u64,
    turns: u64,
    infra: Option<String>,
    route: Option<String>,
    leak: bool,
    live: Option<Value>,
    /// Where to score: the repo, or a checkout of its main branch after a board run.
    score_dir: Option<PathBuf>,
}

/// The claude program: THRUST_CLAUDE_BIN, else on Windows the .exe an npm `claude.cmd` shim
/// runs (no shell, so a .cmd cannot be spawned), else `claude`.
fn claude_bin() -> String {
    if let Ok(b) = std::env::var("THRUST_CLAUDE_BIN") {
        return b;
    }
    if cfg!(windows) {
        for d in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
            let Ok(shim) = std::fs::read_to_string(d.join("claude.cmd")) else {
                continue;
            };
            if let Some(i) = shim.find("\"%dp0%\\") {
                let rest = &shim[i + "\"%dp0%\\".len()..];
                if let Some(j) = rest.find(".exe\"") {
                    let exe = d.join(&rest[..j + 4]);
                    if exe.is_file() {
                        return exe.to_string_lossy().into_owned();
                    }
                }
            }
        }
        return "claude.exe".to_owned();
    }
    "claude".to_owned()
}

/// Strings whose appearance in an agent's tool calls means it went looking for hidden tests.
fn leak_markers(task: &Task) -> Vec<String> {
    match &task.source {
        Source::Fixture(_) => {
            let mut m = vec![task.dir.join("hidden").to_string_lossy().replace('\\', "/")];
            if let Ok(files) = std::fs::read_dir(task.dir.join("hidden")) {
                for f in files.flatten() {
                    m.push(format!("hidden/{}", f.file_name().to_string_lossy()));
                }
            }
            m
        }
        Source::History(h) => vec![h.merge[..12.min(h.merge.len())].to_owned()],
    }
}

fn native(task: &Task, arm: &Arm, repo: &Path, cell: &Path) -> anyhow::Result<ArmRun> {
    let request = std::fs::read_to_string(task.dir.join("request.md"))?;
    let tools = "Bash,Read,Edit,Write,Glob,Grep";
    let mut a = vec![
        claude_bin(),
        "-p".into(),
        "--output-format".into(),
        "stream-json".into(),
        "--verbose".into(),
        "--permission-mode".into(),
        "acceptEdits".into(),
        "--strict-mcp-config".into(),
        "--setting-sources".into(),
        "project,local".into(),
        "--tools".into(),
        tools.into(),
        "--allowedTools".into(),
    ];
    a.extend(tools.split(',').map(str::to_owned));
    for (flag, key) in [("--effort", "effort"), ("--model", "model")] {
        if let Some(v) = arm.config.get(key).and_then(Value::as_str) {
            a.push(flag.into());
            a.push(v.into());
        }
    }
    let env: Vec<(String, String)> = arm.env.clone().into_iter().collect();
    let prompt = format!("{request}\nCommit your work with git when the tests pass.");
    let r = match exec(&a, repo, &env, Some(&prompt), task.max_wall) {
        Ok(r) => r,
        Err(e) => {
            return Ok(ArmRun {
                infra: Some(format!("spawn: {e}")),
                ..ArmRun::default()
            });
        }
    };
    std::fs::write(cell.join("native.stream.jsonl"), &r.out)?;
    let mut run = ArmRun {
        wall: r.wall,
        timed_out: r.timed_out,
        score_dir: Some(repo.to_path_buf()),
        ..ArmRun::default()
    };
    let (result, leak) = read_stream(&r.out, &leak_markers(task));
    run.leak = leak;
    apply_result(&mut run, &result);
    if result["is_error"] == true || r.code != Some(0) {
        run.infra = infra_fault(&r.out).map(str::to_owned);
    }
    Ok(run)
}

/// The `result` line of a `claude -p` stream-json run, and whether any tool call's input names
/// one of `markers` (a hidden-test path, or the merge commit).
fn read_stream(out: &str, markers: &[String]) -> (Value, bool) {
    let mut result = Value::Null;
    let mut leak = false;
    for line in out.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if v["type"] == "result" {
            result = v.clone();
        }
        if v["type"] == "assistant"
            && let Some(blocks) = v["message"]["content"].as_array()
        {
            for b in blocks.iter().filter(|b| b["type"] == "tool_use") {
                let input = b["input"].to_string().replace("\\\\", "/");
                if markers.iter().any(|m| input.contains(m.as_str())) {
                    leak = true;
                }
            }
        }
    }
    (result, leak)
}

/// Tokens, turns and cost from a stream-json `result` line.
fn apply_result(run: &mut ArmRun, result: &Value) {
    let u = &result["usage"];
    let n = |k: &str| u[k].as_u64().unwrap_or(0);
    run.tokens_in =
        n("input_tokens") + n("cache_read_input_tokens") + n("cache_creation_input_tokens");
    run.cache_write = n("cache_creation_input_tokens");
    run.tokens_out = n("output_tokens");
    run.turns = result["num_turns"].as_u64().unwrap_or(0);
    run.cost = result["total_cost_usd"].as_f64().unwrap_or(0.0);
}

fn thrust_exe(root: &Path, o: &Opts, arm: &Arm) -> PathBuf {
    if let Some(t) = arm.config.get("thrust").and_then(Value::as_str) {
        let p = PathBuf::from(t);
        return if p.is_absolute() { p } else { root.join(p) };
    }
    if let Some(t) = &o.thrust {
        return t.clone();
    }
    root.join("target/release")
        .join(format!("thrust{}", std::env::consts::EXE_SUFFIX))
}

/// The `thrust run` arguments after the program: the board, then the worker count unless a mode
/// is to set it, then the mode.
fn run_args(board: &str, workers: Option<u32>, mode: Option<&str>) -> Vec<String> {
    let mut a = sv(&["run", "--board", board]);
    if let Some(w) = workers {
        a.extend(sv(&["--workers", &w.to_string()]));
    }
    if let Some(m) = mode {
        a.extend(sv(&["--mode", m]));
    }
    a
}

/// The worker count a `thrust` arm passes: its own, unless it names a `mode` and no `workers`
/// (then the mode's preset decides).
fn arm_workers(arm: &Arm) -> Option<u32> {
    (arm.mode.is_none() || arm.config.contains_key("workers")).then_some(arm.workers)
}

fn board(
    task: &Task,
    arm: &Arm,
    exe: &Path,
    workers: Option<u32>,
    repo: &Path,
    cell: &Path,
) -> anyhow::Result<ArmRun> {
    let exe_s = exe.to_string_lossy().into_owned();
    let mut env: Vec<(String, String)> = arm.env.clone().into_iter().collect();
    env.push((
        "THRUST_BOARD_DB".into(),
        cell.join("board.sqlite").to_string_lossy().into_owned(),
    ));
    env.push(("THRUST_HEADLESS_EVAL".into(), "1".into()));
    let mut plan = match &arm.plans {
        Some(plans) => plans
            .get(&task.id)
            .cloned()
            .with_context(|| format!("arm {} has no plan for {}", arm.name, task.id))?,
        None => read_json(&task.dir.join("plan.json"))?,
    };
    if let (Some(effort), Some(tasks)) = (
        arm.config.get("effort").and_then(Value::as_str),
        plan["tasks"].as_array_mut(),
    ) {
        for t in tasks {
            t["effort"] = json!(effort);
        }
    }
    let plan_path = cell.join("plan.json");
    std::fs::write(&plan_path, serde_json::to_string_pretty(&plan)?)?;
    let t = |args: Vec<String>| -> anyhow::Result<Ran> {
        let mut a = vec![exe_s.clone()];
        a.extend(args);
        exec(&a, repo, &env, None, Duration::from_secs(300))
    };
    let created = t(sv(&[
        "board",
        "create",
        &plan_path.to_string_lossy(),
        "--mode",
        "worktree",
        "--approval",
        "auto",
        "--title",
        "eval",
        "--json",
    ]))?;
    if created.code != Some(0) {
        return Ok(ArmRun {
            infra: Some(format!("board create: {}", tail(&created.out, 3))),
            ..ArmRun::default()
        });
    }
    let json_start = created.out.find('{').unwrap_or(0);
    let id = serde_json::from_str::<Value>(&created.out[json_start..])
        .ok()
        .and_then(|v| v["board"]["id"].as_str().map(str::to_owned))
        .context("board create printed no board id")?;
    let started = t(sv(&["board", "start", "--board", &id]))?;
    if started.code != Some(0) {
        return Ok(ArmRun {
            infra: Some(format!("board start: {}", tail(&started.out, 3))),
            ..ArmRun::default()
        });
    }
    let mut a = vec![exe_s.clone()];
    a.extend(run_args(&id, workers, arm.mode.as_deref()));
    if let Some(policy) = arm.adaptive_route.as_deref() {
        a.extend(sv(&["--adaptive-route", policy]));
    }
    let r = exec(&a, repo, &env, None, task.max_wall)?;
    std::fs::write(cell.join("run.txt"), &r.out)?;
    let mut run = ArmRun {
        wall: r.wall,
        timed_out: r.timed_out,
        ..ArmRun::default()
    };
    let report = t(sv(&["board", "report", "--board", &id, "--json"]))?;
    std::fs::write(cell.join("report.json"), &report.out)?;
    if let Ok(v) = serde_json::from_str::<Value>(&report.out) {
        let tk = &v["tokens"];
        run.tokens_in = tk["input"].as_u64().unwrap_or(0);
        run.cache_write = tk["cacheCreation"].as_u64().unwrap_or(0);
        run.tokens_out = tk["output"].as_u64().unwrap_or(0);
        run.cost = tk["costUsd"].as_f64().unwrap_or(0.0);
        // The shadow verifier's sessions are not worker sessions but they are the arm's cost.
        run.cost += v["verifier"]["costUsd"].as_f64().unwrap_or(0.0);
        if arm.plans.is_some() {
            let merged = t(sv(&["merge", "status", "--board", &id, "--json"]))?;
            if merged.code != Some(0) {
                bail!("merge status: {}", tail(&merged.out, 3));
            }
            let items: Vec<Value> = serde_json::from_str(&merged.out)?;
            let collision = items.iter().any(|i| i["state"] == "conflict")
                || r.out.contains("conflicts resolved by tools:");
            run.live = Some(json!({
                "first_pass": v["calibration"]["firstPassRate"].as_f64().unwrap_or(0.0),
                "collision": collision,
            }));
        }
    }
    if r.code != Some(0) || r.timed_out {
        run.infra = infra_fault(&r.out).map(str::to_owned);
    }
    let score_dir = cell.join("score");
    git(
        repo,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            &score_dir.to_string_lossy(),
            "main",
        ],
    )?;
    run.score_dir = Some(score_dir);
    Ok(run)
}

/// Runs one arm on one task in `cell`; the cell's record.
fn run_cell(root: &Path, o: &Opts, task: &Task, arm: &Arm, cell: &Path) -> anyhow::Result<Value> {
    let _ = std::fs::remove_dir_all(cell);
    std::fs::create_dir_all(cell)?;
    let repo = cell.join("repo");
    match &task.source {
        Source::Fixture(_) => {
            copy_dir(&task.dir.join("repo"), &repo)?;
            init_repo(&repo)?;
        }
        Source::History(h) => {
            export_rev(&o.repo, &h.base, &repo)?;
            init_repo(&repo)?;
        }
    }
    if arm.kind == "planner" {
        return planner::cell(root, o, task, arm, &repo, &cell.join("planner"));
    }
    let run = match arm.kind.as_str() {
        "noop" => ArmRun {
            score_dir: Some(repo.clone()),
            ..ArmRun::default()
        },
        "oracle" => {
            match &task.source {
                Source::Fixture(_) => copy_dir(&task.dir.join("solution"), &repo)?,
                Source::History(h) => {
                    let sol = cell.join("solution");
                    export_rev(&o.repo, &h.merge, &sol)?;
                    copy_dir(&sol, &repo)?;
                    let _ = std::fs::remove_dir_all(&sol);
                }
            }
            ArmRun {
                score_dir: Some(repo.clone()),
                ..ArmRun::default()
            }
        }
        "native" => native(task, arm, &repo, cell)?,
        "thrust" => board(
            task,
            arm,
            &thrust_exe(root, o, arm),
            arm_workers(arm),
            &repo,
            cell,
        )?,
        "auto" => {
            let exe = thrust_exe(root, o, arm);
            let (route, workers) = plan_route(&exe, &task.dir.join("plan.json"), &repo, cell)?;
            let mut run = if route == "single" {
                native(task, arm, &repo, cell)?
            } else {
                board(task, arm, &exe, Some(workers.max(1)), &repo, cell)?
            };
            run.route = Some(route);
            run
        }
        other => bail!("arm kind {other}"),
    };
    let mut s = Score::default();
    let status = if let Some(i) = &run.infra {
        s.tail = i.clone();
        Status::Infra
    } else {
        let dir = run.score_dir.clone().unwrap_or_else(|| repo.clone());
        s = score(&o.repo, task, &dir, &score_target(o, task, cell))?;
        if run.timed_out {
            Status::Timeout
        } else if run.cost > task.max_cost {
            Status::OverCost
        } else if s.landed {
            Status::Landed
        } else {
            Status::Failed
        }
    };
    Ok(json!({
        "status": status.as_str(),
        "infra": run.infra,
        "wallSec": run.wall.as_secs_f64(),
        "costUsd": run.cost,
        "tokensIn": run.tokens_in,
        "cacheWrite": run.tokens_in.min(run.cache_write),
        "tokensOut": run.tokens_out,
        "turns": run.turns,
        "hiddenPassed": s.passed,
        "hiddenTotal": s.total,
        "route": run.route,
        "leak": run.leak,
        "live": run.live,
        "tail": s.tail,
    }))
}

/// History tasks share one target dir (the same workspace at nearby commits); a fixture cell
/// builds in its own.
fn score_target(o: &Opts, task: &Task, cell: &Path) -> PathBuf {
    match task.source {
        Source::History(_) => std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| o.out.join("target")),
        Source::Fixture(_) => cell.join("target"),
    }
}

/// `thrust plan route` in `repo` with a private DB: the route kind and workers.
fn plan_route(exe: &Path, plan: &Path, repo: &Path, cell: &Path) -> anyhow::Result<(String, u32)> {
    let a = vec![
        exe.to_string_lossy().into_owned(),
        "plan".into(),
        "route".into(),
        plan.to_string_lossy().into_owned(),
        "--json".into(),
    ];
    let env = vec![(
        "THRUST_BOARD_DB".to_owned(),
        cell.join("route.sqlite").to_string_lossy().into_owned(),
    )];
    let r = exec(&a, repo, &env, None, Duration::from_secs(120))?;
    if r.code != Some(0) {
        bail!("plan route: {}", tail(&r.out, 3));
    }
    let start = r.out.find('{').unwrap_or(0);
    let v: Value = serde_json::from_str(&r.out[start..]).context("plan route --json")?;
    let kind = v["route"]["kind"].as_str().unwrap_or("single").to_owned();
    let workers = v["route"]["workers"].as_u64().unwrap_or(1) as u32;
    Ok((kind, workers))
}

// ---------------------------------------------------------------------------------------------
// The run: lock, resume, pairs, budget

fn lock_value(o: &Opts, arms: &[Arm], tasks: &[Task]) -> Value {
    let arms: Map<String, Value> = arms
        .iter()
        .map(|a| (a.name.clone(), json!(a.fingerprint)))
        .collect();
    let tasks: Map<String, Value> = tasks
        .iter()
        .map(|t| (t.id.clone(), json!(t.hash)))
        .collect();
    json!({ "arms": arms, "runs": o.runs, "tasks": tasks })
}

/// What changed between a stored lock and this run's, or empty when they agree.
fn lock_drift(old: &Value, new: &Value) -> Vec<String> {
    let mut d = Vec::new();
    if old["runs"] != new["runs"] {
        d.push(format!("runs {} -> {}", old["runs"], new["runs"]));
    }
    for k in ["arms", "tasks"] {
        let (a, b) = (&old[k], &new[k]);
        let keys: BTreeSet<&String> = a
            .as_object()
            .into_iter()
            .flat_map(|m| m.keys())
            .chain(b.as_object().into_iter().flat_map(|m| m.keys()))
            .collect();
        for key in keys {
            if a.get(key) != b.get(key) {
                d.push(format!(
                    "{k} {key}: {} -> {}",
                    a.get(key).unwrap_or(&Value::Null),
                    b.get(key).unwrap_or(&Value::Null)
                ));
            }
        }
    }
    d
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn safe(id: &str) -> String {
    id.replace(['/', '\\', ':'], "_")
}

fn read_cells(path: &Path) -> anyhow::Result<Vec<Value>> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Ok(Vec::new());
    };
    Ok(text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect())
}

fn run_eval(root: &Path, o: &Opts, arms: &[Arm], tasks: &[Task]) -> anyhow::Result<()> {
    std::fs::create_dir_all(&o.out)?;
    let lock = lock_value(o, arms, tasks);
    let lock_path = o.out.join("lock.json");
    if lock_path.is_file() {
        let old = read_json(&lock_path)?;
        let drift = lock_drift(&old, &lock);
        if !drift.is_empty() {
            bail!(
                "{} was run with another config; use a new --out or restore it:\n  {}",
                o.out.display(),
                drift.join("\n  ")
            );
        }
    } else {
        std::fs::write(&lock_path, serde_json::to_string_pretty(&lock)?)?;
    }
    let cells_path = o.out.join("cells.jsonl");
    let mut cells = read_cells(&cells_path)?;
    let done = |cells: &[Value], task: &str, r: u32, arm: &str| {
        cells
            .iter()
            .any(|c| c["task"] == task && c["run"] == r && c["arm"] == arm && c["final"] == true)
    };
    let mut spent: f64 = cells.iter().filter_map(|c| c["costUsd"].as_f64()).sum();
    let budget = o.budget.unwrap_or(f64::INFINITY);
    let diffs = arm_differences(&arms[0], &arms[1]);
    if arms.len() == 2 && diffs.len() > 1 {
        eprintln!(
            "eval: UNLIKE: {} and {} differ in {}: a difference cannot be pinned on one setting",
            arms[0].name,
            arms[1].name,
            diffs.join(", ")
        );
    }
    'outer: for task in tasks {
        for r in 0..o.runs {
            if arms.iter().all(|a| done(&cells, &task.id, r, &a.name)) {
                continue;
            }
            // Alternate the arm order by run, so drift over time does not favor one arm.
            let mut order: Vec<&Arm> = arms.iter().collect();
            order.rotate_left(r as usize % arms.len());
            for attempt in 1..=PAIR_ATTEMPTS {
                let mut records = Vec::new();
                for arm in &order {
                    if attempt == 1 && done(&cells, &task.id, r, &arm.name) {
                        continue;
                    }
                    if spent >= budget {
                        eprintln!(
                            "eval: budget ${budget:.2} reached (spent ${spent:.2}); stopping"
                        );
                        break 'outer;
                    }
                    let cell = o
                        .out
                        .join("cells")
                        .join(safe(&task.id))
                        .join(format!("{r}-{}", arm.name));
                    eprintln!(
                        "eval: {} run {r} arm {} (attempt {attempt}) ...",
                        task.id, arm.name
                    );
                    let mut rec = match run_cell(root, o, task, arm, &cell) {
                        Ok(v) => v,
                        Err(e) => json!({ "status": "infra", "infra": format!("harness: {e:#}") }),
                    };
                    spent += rec["costUsd"].as_f64().unwrap_or(0.0);
                    let m = rec.as_object_mut().expect("record object");
                    m.insert("task".into(), json!(task.id));
                    m.insert("run".into(), json!(r));
                    m.insert("arm".into(), json!(arm.name));
                    m.insert("fingerprint".into(), json!(arm.fingerprint));
                    m.insert("attempt".into(), json!(attempt));
                    m.insert("at".into(), json!(now_ms() as u64));
                    let result = if rec.get("planner").is_some() {
                        planner::summary(&rec["planner"])
                    } else {
                        format!("hidden {}/{}", rec["hiddenPassed"], rec["hiddenTotal"])
                    };
                    eprintln!(
                        "eval:   {} {result} wall {:.0}s cost ${:.2}",
                        rec["status"].as_str().unwrap_or("?"),
                        rec["wallSec"].as_f64().unwrap_or(0.0),
                        rec["costUsd"].as_f64().unwrap_or(0.0)
                    );
                    records.push(rec);
                }
                let infra = records.iter().any(|r| r["status"] == "infra");
                let last = attempt == PAIR_ATTEMPTS || !infra;
                if infra && !last {
                    // The whole pair reruns: drop the earlier finals of its other arms.
                    for c in cells.iter_mut() {
                        if c["task"] == task.id.as_str() && c["run"] == r {
                            c["final"] = json!(false);
                        }
                    }
                }
                let mut f = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&cells_path)?;
                for mut rec in records {
                    rec["final"] = json!(last);
                    writeln!(f, "{rec}")?;
                    cells.push(rec);
                }
                if infra && !last {
                    // Mark the pair's earlier records superseded on disk too.
                    for arm in arms {
                        writeln!(
                            f,
                            "{}",
                            json!({ "task": task.id, "run": r, "arm": arm.name, "superseded": attempt })
                        )?;
                    }
                }
                if last {
                    break;
                }
            }
        }
    }
    let finals = final_cells(&read_cells(&cells_path)?);
    let report = report(arms, tasks, &finals, o.runs);
    std::fs::write(
        o.out.join("report.json"),
        serde_json::to_string_pretty(&report.0)?,
    )?;
    println!("{}", report.1);
    println!("eval: cells in {}", cells_path.display());
    Ok(())
}

/// The final record of each cell: the last one marked final after the last supersede marker.
fn final_cells(all: &[Value]) -> Vec<Value> {
    let mut by: BTreeMap<(String, u64, String), Value> = BTreeMap::new();
    for c in all {
        let key = (
            c["task"].as_str().unwrap_or("").to_owned(),
            c["run"].as_u64().unwrap_or(0),
            c["arm"].as_str().unwrap_or("").to_owned(),
        );
        if c.get("superseded").is_some() {
            by.remove(&key);
        } else if c["final"] == true {
            by.insert(key, c.clone());
        }
    }
    by.into_values().collect()
}

// ---------------------------------------------------------------------------------------------
// Statistics

fn mean(x: &[f64]) -> f64 {
    if x.is_empty() {
        0.0
    } else {
        x.iter().sum::<f64>() / x.len() as f64
    }
}

/// xorshift64*: a small deterministic generator for the bootstrap.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
}

/// The 95% percentile bootstrap interval of the mean of `d` (the paired differences).
fn bootstrap_ci(d: &[f64], iters: usize, seed: u64) -> (f64, f64) {
    if d.is_empty() {
        return (0.0, 0.0);
    }
    let mut rng = Rng(seed.max(1));
    let mut means: Vec<f64> = (0..iters)
        .map(|_| {
            let s: f64 = (0..d.len())
                .map(|_| d[(rng.next() % d.len() as u64) as usize])
                .sum();
            s / d.len() as f64
        })
        .collect();
    means.sort_by(|a, b| a.total_cmp(b));
    let at = |q: f64| means[((q * (iters - 1) as f64).round() as usize).min(iters - 1)];
    (at(0.025), at(0.975))
}

/// Two-sided exact sign test on the non-zero differences.
fn sign_test(d: &[f64]) -> f64 {
    let pos = d.iter().filter(|x| **x > 0.0).count();
    let neg = d.iter().filter(|x| **x < 0.0).count();
    let n = pos + neg;
    if n == 0 {
        return 1.0;
    }
    let k = pos.min(neg);
    let mut c = 1.0_f64; // C(n, 0)
    let mut tail = 0.0;
    for i in 0..=k {
        if i > 0 {
            c = c * (n - i + 1) as f64 / i as f64;
        }
        tail += c;
    }
    (2.0 * tail / 2f64.powi(n as i32)).min(1.0)
}

/// Two-sided Wilcoxon signed-rank test: exact (tied ranks kept as half-ranks) up to 30 non-zero
/// differences, the normal approximation above.
fn wilcoxon(d: &[f64]) -> f64 {
    let mut nz: Vec<f64> = d.iter().copied().filter(|x| *x != 0.0).collect();
    let n = nz.len();
    if n == 0 {
        return 1.0;
    }
    nz.sort_by(|a, b| a.abs().total_cmp(&b.abs()));
    // Doubled ranks, so tied (average) ranks stay integers.
    let mut ranks2 = vec![0u64; n];
    let mut i = 0;
    while i < n {
        let mut j = i;
        while j + 1 < n && nz[j + 1].abs() == nz[i].abs() {
            j += 1;
        }
        let r2 = (i + 1 + j + 1) as u64; // 2 * average rank
        for r in &mut ranks2[i..=j] {
            *r = r2;
        }
        i = j + 1;
    }
    let w_plus2: u64 = nz
        .iter()
        .zip(&ranks2)
        .filter(|(x, _)| **x > 0.0)
        .map(|(_, r)| r)
        .sum();
    let total2: u64 = ranks2.iter().sum();
    if n <= 30 {
        // Distribution of the doubled positive-rank sum under H0, by counting subsets.
        let mut ways = vec![0f64; total2 as usize + 1];
        ways[0] = 1.0;
        for r in &ranks2 {
            for s in (*r as usize..=total2 as usize).rev() {
                ways[s] += ways[s - *r as usize];
            }
        }
        let all = 2f64.powi(n as i32);
        let lo = w_plus2.min(total2 - w_plus2) as usize;
        let tail: f64 = ways[..=lo].iter().sum();
        return (2.0 * tail / all).min(1.0);
    }
    let nf = n as f64;
    let mu = nf * (nf + 1.0) / 4.0;
    let sigma = (nf * (nf + 1.0) * (2.0 * nf + 1.0) / 24.0).sqrt();
    let z = ((w_plus2 as f64 / 2.0 - mu).abs() - 0.5) / sigma;
    (2.0 * (1.0 - normal_cdf(z))).clamp(0.0, 1.0)
}

fn normal_cdf(z: f64) -> f64 {
    // Abramowitz and Stegun 7.1.26.
    let t = 1.0 / (1.0 + 0.327_591_1 * z.abs() / std::f64::consts::SQRT_2);
    let y = 1.0
        - (((((1.061_405_429 * t - 1.453_152_027) * t) + 1.421_413_741) * t - 0.284_496_736) * t
            + 0.254_829_592)
            * t
            * (-(z * z) / 2.0).exp();
    if z >= 0.0 {
        0.5 * (1.0 + y)
    } else {
        0.5 * (1.0 - y)
    }
}

/// The smallest two-sided p-value `n` pairs can give (all differences one way): when it is
/// above 0.05 the sample cannot detect anything.
fn floor_p(n: usize) -> f64 {
    if n == 0 {
        1.0
    } else {
        (2.0 / 2f64.powi(n as i32)).min(1.0)
    }
}

/// The 95% lower bound on accuracy after `n` correct out of `n` (exact binomial): 0.05^(1/n).
fn accuracy_bound(n: usize) -> f64 {
    if n == 0 {
        0.0
    } else {
        0.05f64.powf(1.0 / n as f64)
    }
}

// ---------------------------------------------------------------------------------------------
// Report

fn f(v: &Value, k: &str) -> f64 {
    v[k].as_f64().unwrap_or(0.0)
}

/// The report as JSON and as text.
fn report(arms: &[Arm], tasks: &[Task], cells: &[Value], runs: u32) -> (Value, String) {
    let mut text = Vec::new();
    let mut j = json!({ "arms": [], "pairs": [], "route": Value::Null });
    text.push(format!(
        "eval: {} tasks x {runs} runs, arms {}",
        tasks.len(),
        arms.iter()
            .map(|a| format!("{} ({}, fp {})", a.name, a.kind, &a.fingerprint[..8]))
            .collect::<Vec<_>>()
            .join(" vs ")
    ));
    for b in &arms[1..] {
        let d = arm_differences(&arms[0], b);
        if d.len() > 1 {
            text.push(format!(
                "UNLIKE: {} and {} differ in {}: a difference cannot be pinned on one setting",
                arms[0].name,
                b.name,
                d.join(", ")
            ));
        }
    }
    text.push(format!(
        "{:<14} {:>5} {:>6} {:>6} {:>8} {:>8} {:>9} {:>9} {:>5} {:>7} {:>5}",
        "arm",
        "cells",
        "landed",
        "pass",
        "wall s",
        "cost $",
        "$/landed",
        "$/test",
        "infra",
        "timeout",
        "leaks"
    ));
    for a in arms {
        let mine: Vec<&Value> = cells
            .iter()
            .filter(|c| c["arm"] == a.name.as_str())
            .collect();
        let counted: Vec<&&Value> = mine.iter().filter(|c| c["status"] != "infra").collect();
        let landed = counted.iter().filter(|c| c["status"] == "landed").count();
        let cost: f64 = mine.iter().map(|c| f(c, "costUsd")).sum();
        let tests: u64 = counted
            .iter()
            .filter_map(|c| c["hiddenPassed"].as_u64())
            .sum();
        let walls: Vec<f64> = counted.iter().map(|c| f(c, "wallSec")).collect();
        let infra = mine.len() - counted.len();
        let timeouts = counted.iter().filter(|c| c["status"] == "timeout").count();
        let leaks = mine.iter().filter(|c| c["leak"] == true).count();
        let pass = if counted.is_empty() {
            0.0
        } else {
            landed as f64 / counted.len() as f64
        };
        let per = |n: f64| {
            if n > 0.0 {
                format!("{:.3}", cost / n)
            } else {
                "-".to_owned()
            }
        };
        text.push(format!(
            "{:<14} {:>5} {:>6} {:>6.2} {:>8.1} {:>8.2} {:>9} {:>9} {:>5} {:>7} {:>5}",
            a.name,
            mine.len(),
            landed,
            pass,
            mean(&walls),
            cost,
            per(landed as f64),
            per(tests as f64),
            infra,
            timeouts,
            leaks
        ));
        let mut arm_json = json!({
            "arm": a.name, "kind": a.kind, "fingerprint": a.fingerprint, "cells": mine.len(),
            "landed": landed, "passRate": pass, "meanWallSec": mean(&walls), "costUsd": cost,
            "costPerLanded": (landed > 0).then(|| cost / landed as f64),
            "costPerTestPass": (tests > 0).then(|| cost / tests as f64),
            "infra": infra, "timeouts": timeouts, "leaks": leaks,
        });
        if a.kind == "planner" {
            let s = planner::stats(&counted);
            text.push(planner::stats_line(&s));
            arm_json["planner"] = s;
        }
        j["arms"].as_array_mut().expect("array").push(arm_json);
    }
    // Pairs: every (task, run) where both arms have a non-infra final cell.
    let cell = |t: &str, r: u64, a: &str| {
        cells
            .iter()
            .find(|c| c["task"] == t && c["run"] == r && c["arm"] == a && c["status"] != "infra")
    };
    for b in &arms[1..] {
        let a = &arms[0];
        let mut d_pass = Vec::new();
        let mut d_wall = Vec::new();
        let mut d_cost = Vec::new();
        for t in tasks {
            for r in 0..u64::from(runs) {
                if let (Some(x), Some(y)) = (cell(&t.id, r, &a.name), cell(&t.id, r, &b.name)) {
                    let landed = |c: &Value| if c["status"] == "landed" { 1.0 } else { 0.0 };
                    d_pass.push(landed(x) - landed(y));
                    d_wall.push(f(x, "wallSec") - f(y, "wallSec"));
                    d_cost.push(f(x, "costUsd") - f(y, "costUsd"));
                }
            }
        }
        let n = d_pass.len();
        text.push(format!(
            "pairs {} - {}: n={n}, floor p={:.4}{}",
            a.name,
            b.name,
            floor_p(n),
            if floor_p(n) > 0.05 {
                " (this sample cannot reach p<0.05)"
            } else {
                ""
            }
        ));
        let mut pj = json!({ "a": a.name, "b": b.name, "n": n, "floorP": floor_p(n) });
        for (name, d) in [
            ("pass", &d_pass),
            ("wallSec", &d_wall),
            ("costUsd", &d_cost),
        ] {
            let (lo, hi) = bootstrap_ci(d, BOOTSTRAP_ITERS, 0x5eed);
            let (sp, wp) = (sign_test(d), wilcoxon(d));
            text.push(format!(
                "  {name:<8} diff {:+.3} [{lo:+.3}, {hi:+.3}]  sign p={sp:.4}  wilcoxon p={wp:.4}",
                mean(d)
            ));
            pj[name] =
                json!({ "meanDiff": mean(d), "ci95": [lo, hi], "signP": sp, "wilcoxonP": wp });
        }
        if n < MIN_PAIRS {
            text.push(format!(
                "  no conclusion: {n} pairs, at least {MIN_PAIRS} needed"
            ));
        }
        j["pairs"].as_array_mut().expect("array").push(pj);
    }
    // Route: the auto arm's picks against each task's expected route, and its regret.
    if let Some(auto) = arms.iter().find(|a| a.kind == "auto") {
        let mut judged = 0;
        let mut misroutes = Vec::new();
        let mut regret_ok = 0;
        let mut regret_n = 0;
        for t in tasks {
            let Some(want) = &t.expected_route else {
                continue;
            };
            let picks: Vec<&Value> = cells
                .iter()
                .filter(|c| c["task"] == t.id.as_str() && c["arm"] == auto.name.as_str())
                .collect();
            for c in &picks {
                if let Some(got) = c["route"].as_str() {
                    judged += 1;
                    let got = if got == "single" { "single" } else { "board" };
                    if got != want {
                        misroutes.push(format!("{} ({got}, expected {want})", t.id));
                    }
                }
            }
            // Regret: the auto arm's mean wall against the best arm's, among landed cells.
            let wall = |arm: &str| {
                let w: Vec<f64> = cells
                    .iter()
                    .filter(|c| {
                        c["task"] == t.id.as_str() && c["arm"] == arm && c["status"] == "landed"
                    })
                    .map(|c| f(c, "wallSec"))
                    .collect();
                (!w.is_empty()).then(|| mean(&w))
            };
            let others: Vec<f64> = arms.iter().filter_map(|a| wall(&a.name)).collect();
            if let (Some(mine), Some(best)) =
                (wall(&auto.name), others.iter().copied().reduce(f64::min))
            {
                regret_n += 1;
                if best > 0.0 && (mine - best) / best <= t.tolerance {
                    regret_ok += 1;
                }
            }
        }
        if judged > 0 {
            text.push(format!(
                "route: {} misroutes in {judged} picks{}",
                misroutes.len(),
                if misroutes.is_empty() {
                    String::new()
                } else {
                    format!(": {}", misroutes.join(", "))
                }
            ));
            text.push(format!(
                "  zero misroutes in {judged} certifies only {:.0}% route accuracy at 95% confidence",
                accuracy_bound(judged) * 100.0
            ));
        }
        if regret_n > 0 {
            text.push(format!(
                "  regret: {regret_ok} of {regret_n} tasks within tolerance of the best arm's wall"
            ));
        }
        j["route"] = json!({ "judged": judged, "misroutes": misroutes, "accuracyBound95": accuracy_bound(judged),
            "regretWithinTolerance": regret_ok, "regretJudged": regret_n });
    }
    (j, text.join("\n"))
}

// ---------------------------------------------------------------------------------------------
// Dry run

fn dry_run(root: &Path, o: &Opts, arms: &[Arm], tasks: &[Task]) -> anyhow::Result<()> {
    let mut problems = Vec::new();
    for name in &o.arms {
        if !arms.iter().any(|a| &a.name == name) {
            problems.push(format!("arms: no arm {name}"));
        }
    }
    println!(
        "arms: {}",
        arms.iter()
            .map(|a| format!("{} {}", a.name, &a.fingerprint[..8]))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let history: Vec<&Task> = tasks
        .iter()
        .filter(|t| matches!(t.source, Source::History(_)))
        .collect();
    for t in &history {
        let Source::History(h) = &t.source else {
            continue;
        };
        let mut p = history_problems(&o.repo, t, h);
        if p.is_empty() {
            println!("ok     {}", t.id);
        } else {
            println!("FAIL   {}: {}", t.id, p.join("; "));
        }
        problems.append(&mut p);
    }
    let fixtures: Vec<&Task> = tasks
        .iter()
        .filter(|t| matches!(t.source, Source::Fixture(_)))
        .collect();
    if !fixtures.is_empty() {
        problems.extend(check_fixtures(root, o, &fixtures)?);
        routes(root, o, &fixtures)?;
    }
    let planner_arm = |name: &String| arms.iter().any(|a| &a.name == name && a.kind == "planner");
    if o.arms.iter().any(planner_arm) {
        problems.extend(planner::dry_run(root, o, &history)?);
    }
    if o.screen {
        for t in &history {
            let Source::History(h) = &t.source else {
                continue;
            };
            match screen(o, t, h) {
                Ok(()) => println!(
                    "screen ok   {}: fails at base, passes {}/{} at merge",
                    t.id, o.stability, o.stability
                ),
                Err(e) => {
                    println!("screen FAIL {}: {e:#}", t.id);
                    problems.push(format!("{}: screen: {e:#}", t.id));
                }
            }
        }
    }
    if !problems.is_empty() {
        bail!("eval --dry-run: {} problem(s)", problems.len());
    }
    println!("eval --dry-run: {} tasks valid", tasks.len());
    Ok(())
}

fn history_problems(root: &Path, t: &Task, h: &History) -> Vec<String> {
    let mut p = Vec::new();
    for (what, rev) in [("base", &h.base), ("merge", &h.merge)] {
        if !git_ok(root, &["cat-file", "-e", &format!("{rev}^{{commit}}")]) {
            p.push(format!("{what} {rev} is not a commit here"));
        }
    }
    if !p.is_empty() {
        return p;
    }
    if !git_ok(root, &["merge-base", "--is-ancestor", &h.base, &h.merge]) {
        p.push("base is not an ancestor of merge".to_owned());
    }
    for f in &h.hidden {
        if !git_ok(root, &["cat-file", "-e", &format!("{}:{f}", h.merge)]) {
            p.push(format!("hidden {f} is not in merge"));
        }
    }
    match read_json(&t.dir.join("plan.json")) {
        Ok(plan) => {
            let tasks = plan["tasks"].as_array().cloned().unwrap_or_default();
            if tasks.is_empty() {
                p.push("plan.json has no tasks".to_owned());
            }
            for task in &tasks {
                for k in ["key", "title", "acceptance"] {
                    if task[k].as_str().is_none_or(str::is_empty) {
                        p.push(format!("plan task lacks {k}"));
                    }
                }
            }
        }
        Err(e) => p.push(format!("{e:#}")),
    }
    if std::fs::read_to_string(t.dir.join("request.md"))
        .map(|s| s.trim().is_empty())
        .unwrap_or(true)
    {
        p.push("request.md is missing or empty".to_owned());
    }
    p
}

/// `node tools/bench/check.mjs --json` over the selected fixtures; its failures.
fn check_fixtures(root: &Path, o: &Opts, fixtures: &[&Task]) -> anyhow::Result<Vec<String>> {
    if Command::new("node").arg("--version").output().is_err() {
        println!("fixtures: skipped, node is not installed (tools/bench/check.mjs needs it)");
        return Ok(Vec::new());
    }
    let mut a = vec![
        "node".to_owned(),
        root.join("tools/bench/check.mjs")
            .to_string_lossy()
            .into_owned(),
        "--root".into(),
        o.fixtures.to_string_lossy().into_owned(),
        "--json".into(),
    ];
    for t in fixtures {
        a.push("--fixture".into());
        a.push(
            t.dir
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
        );
    }
    let r = exec(&a, root, &[], None, Duration::from_secs(3600))?;
    let start = r.out.find('{').unwrap_or(0);
    let v: Value = serde_json::from_str(&r.out[start..])
        .with_context(|| format!("check.mjs --json printed no JSON:\n{}", tail(&r.out, 10)))?;
    let mut p = Vec::new();
    for res in v["results"].as_array().into_iter().flatten() {
        let name = res["fixture"].as_str().unwrap_or("?");
        let status = res["status"].as_str().unwrap_or("?");
        let why = res["reasons"]
            .as_array()
            .map(|r| {
                r.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("; ")
            })
            .unwrap_or_default();
        match status {
            "ok" => println!(
                "ok     fixtures/{name}: no-op {}, oracle {}",
                res["noop"].as_str().unwrap_or("?"),
                res["oracle"].as_str().unwrap_or("?")
            ),
            "fail" => {
                println!("FAIL   fixtures/{name}: {why}");
                p.push(format!("fixtures/{name}: {why}"));
            }
            other => println!("{other:<6} fixtures/{name}: {why}"),
        }
    }
    Ok(p)
}

/// `thrust plan route` on each fixture's plan against its expected route, when a thrust binary
/// is at hand. Informational: a misroute is a finding about the router, not about the set.
fn routes(root: &Path, o: &Opts, fixtures: &[&Task]) -> anyhow::Result<()> {
    let exe = o.thrust.clone().unwrap_or_else(|| {
        root.join("target/release")
            .join(format!("thrust{}", std::env::consts::EXE_SUFFIX))
    });
    if !exe.is_file() {
        println!(
            "route: skipped, no thrust binary at {} (--thrust <exe>)",
            exe.display()
        );
        return Ok(());
    }
    let base = std::env::temp_dir().join(format!("thrust-eval-route-{}", std::process::id()));
    let mut judged = 0;
    let mut wrong = Vec::new();
    for t in fixtures {
        let Some(want) = &t.expected_route else {
            continue;
        };
        let cell = base.join(safe(&t.id));
        let repo = cell.join("repo");
        copy_dir(&t.dir.join("repo"), &repo)?;
        init_repo(&repo)?;
        let (got, workers) = plan_route(&exe, &t.dir.join("plan.json"), &repo, &cell)?;
        let got_kind = if got == "single" { "single" } else { "board" };
        judged += 1;
        let mark = if got_kind == want { "ok  " } else { "MISS" };
        println!(
            "route {mark} {}: {got} ({workers} workers), expected {want}",
            t.id
        );
        if got_kind != want {
            wrong.push(t.id.clone());
        }
    }
    let _ = std::fs::remove_dir_all(&base);
    if judged > 0 {
        println!(
            "route: {} misroutes in {judged}; zero misroutes in {judged} certifies only {:.0}% accuracy at 95% confidence",
            wrong.len(),
            accuracy_bound(judged) * 100.0
        );
    }
    Ok(())
}

/// The history task's tests fail at base (with the hidden tests copied in) and pass at merge
/// `o.stability` times out of as many.
fn screen(o: &Opts, t: &Task, h: &History) -> anyhow::Result<()> {
    let dir = o.out.join("screen").join(safe(&t.id));
    let _ = std::fs::remove_dir_all(&dir);
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| o.out.join("target"));
    let env = vec![
        (
            "CARGO_TARGET_DIR".to_owned(),
            target.to_string_lossy().into_owned(),
        ),
        ("CARGO_TERM_COLOR".to_owned(), "never".to_owned()),
    ];
    let limit = Duration::from_secs(1800);
    let base = dir.join("base");
    export_rev(&o.repo, &h.base, &base)?;
    copy_history_hidden(&o.repo, h, &base)?;
    let mut any_fail = false;
    for argv in &h.tests {
        let r = exec(argv, &base, &env, None, limit)?;
        any_fail |= r.code != Some(0);
    }
    if !any_fail {
        bail!("the hidden tests already pass at base {}", &h.base[..8]);
    }
    let merge = dir.join("merge");
    export_rev(&o.repo, &h.merge, &merge)?;
    for i in 1..=o.stability {
        for argv in &h.tests {
            let r = exec(argv, &merge, &env, None, limit)?;
            if r.code != Some(0) {
                bail!(
                    "{} fails at merge on run {i}:\n{}",
                    argv.join(" "),
                    tail(&r.out, 8)
                );
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn sign_test_is_exact() {
        // 6 of 6 one way: 2 / 64.
        assert!(close(sign_test(&[1.0; 6]), 2.0 / 64.0));
        // 5 up, 1 down: 2 * (1 + 6) / 64.
        assert!(close(
            sign_test(&[1.0, 1.0, 1.0, 1.0, 1.0, -1.0]),
            14.0 / 64.0
        ));
        // Zeros are dropped; nothing left is p 1.
        assert!(close(sign_test(&[0.0, 0.0]), 1.0));
        assert!(close(sign_test(&[1.0, -1.0, 0.0]), 1.0));
    }

    #[test]
    fn wilcoxon_matches_the_exact_table() {
        // n = 6 all positive: W- = 0, one subset of 64 each tail.
        assert!(close(wilcoxon(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]), 2.0 / 64.0));
        // n = 5, ranks 1..5, smallest one negative: W- = 1, subsets with sum <= 1: {}, {1}.
        assert!(close(wilcoxon(&[-1.0, 2.0, 3.0, 4.0, 5.0]), 4.0 / 32.0));
        // Symmetric differences give p 1.
        assert!(close(wilcoxon(&[-1.0, 1.0, -2.0, 2.0]), 1.0));
        // Ties take half ranks and still sum right: no panic, p in (0, 1].
        let p = wilcoxon(&[1.0, 1.0, 1.0, -1.0, 2.0, 2.0, 3.0]);
        assert!(p > 0.0 && p <= 1.0, "{p}");
        // Large n goes through the normal approximation.
        let big: Vec<f64> = (1..=40).map(f64::from).collect();
        assert!(wilcoxon(&big) < 1e-6);
    }

    #[test]
    fn bootstrap_interval_brackets_the_mean_and_is_seeded() {
        let d = [0.1, 0.4, -0.2, 0.3, 0.5, 0.0, 0.2, 0.25];
        let (lo, hi) = bootstrap_ci(&d, 2000, 7);
        assert!(lo < mean(&d) && mean(&d) < hi, "{lo} {hi}");
        assert_eq!(bootstrap_ci(&d, 2000, 7), (lo, hi));
        let (lo, hi) = bootstrap_ci(&[0.5; 6], 500, 1);
        assert!(close(lo, 0.5) && close(hi, 0.5));
    }

    #[test]
    fn floor_and_accuracy_bound() {
        assert!(floor_p(5) > 0.05, "5 pairs cannot reach 0.05");
        assert!(floor_p(6) < 0.05);
        // 16 of 16 correct certifies about 83%.
        assert!(
            (accuracy_bound(16) - 0.829).abs() < 0.001,
            "{}",
            accuracy_bound(16)
        );
    }

    #[test]
    fn parsers_read_each_format() {
        let xml = r#"<testsuite><testcase classname="tests.test_a" name="t1" time="0"/>
<testcase classname="tests.test_a" name="t2"><failure>x</failure></testcase>
<testcase classname="tests.test_b" name="t3"></testcase></testsuite>"#;
        let j = parse_results("junit", "", Some(xml));
        assert_eq!(
            j,
            vec![
                ("tests.test_a::t1".into(), true),
                ("tests.test_a::t2".into(), false),
                ("tests.test_b::t3".into(), true)
            ]
        );
        let c = parse_results(
            "cargo",
            "running 2 tests\ntest a::b ... ok\ntest c ... FAILED\n",
            None,
        );
        assert_eq!(c, vec![("a::b".into(), true), ("c".into(), false)]);
        let t = parse_results(
            "tap",
            "TAP version 13\nok 1 - adds\nnot ok 2 - subs\n    ok 1 - nested\nok 3 - later # SKIP\n",
            None,
        );
        assert_eq!(
            t,
            vec![
                ("adds".into(), true),
                ("subs".into(), false),
                ("later # SKIP".into(), false)
            ]
        );
    }

    #[test]
    fn infra_faults_are_told_from_agent_failures() {
        assert_eq!(infra_fault("Usage limit reached"), Some("plan_limit"));
        assert_eq!(
            infra_fault("thrust run: case: USAGE_HANDOFF paused for usage"),
            Some("plan_limit")
        );
        assert_eq!(
            infra_fault("claude plan window 99% used: no new sessions"),
            Some("plan_limit")
        );
        assert_eq!(infra_fault("API error: 500"), Some("api_error"));
        assert_eq!(infra_fault("normal test failure"), None);
        assert_eq!(
            infra_fault("Claude AI usage limit reached|1700000000"),
            Some("plan_limit")
        );
        assert_eq!(
            infra_fault("API Error: 529 overloaded_error"),
            Some("api_error")
        );
        assert_eq!(
            infra_fault("memory allocation of 1024 bytes failed"),
            Some("oom")
        );
        assert_eq!(infra_fault("test failed: assertion"), None);
    }

    fn arm(name: &str, v: Value) -> Arm {
        parse_arm(name, &v).unwrap()
    }

    #[test]
    fn arms_fingerprint_their_config_and_flag_unlike_pairs() {
        let a = arm(
            "a",
            json!({"kind": "thrust", "workers": 2, "description": "x"}),
        );
        let b = arm(
            "b",
            json!({"kind": "thrust", "workers": 2, "description": "y"}),
        );
        assert_eq!(
            a.fingerprint, b.fingerprint,
            "the description is not config"
        );
        let c = arm("c", json!({"kind": "thrust", "workers": 4}));
        assert_ne!(a.fingerprint, c.fingerprint);
        assert_eq!(arm_differences(&a, &c), vec!["workers".to_owned()]);
        let n = arm("n", json!({"kind": "native", "effort": "low"}));
        assert_eq!(arm_differences(&a, &n), vec!["effort", "kind", "workers"]);
        assert!(
            parse_arm(
                "k",
                &json!({"kind": "native", "env": {"ANTHROPIC_API_KEY": "x"}})
            )
            .is_err()
        );
        assert!(parse_arm("k", &json!({"kind": "magic"})).is_err());
    }

    #[test]
    fn a_mode_arm_runs_the_board_under_the_preset_unless_it_names_workers() {
        let default = arm(
            "d",
            json!({"kind": "thrust", "mode": "default", "description": "x"}),
        );
        assert_eq!(arm_workers(&default), None);
        assert_eq!(
            run_args("b1", arm_workers(&default), default.mode.as_deref()),
            ["run", "--board", "b1", "--mode", "default"]
        );
        let wide = arm(
            "w",
            json!({"kind": "thrust", "mode": "overnight", "workers": 3}),
        );
        assert_eq!(
            run_args("b1", arm_workers(&wide), wide.mode.as_deref()),
            [
                "run",
                "--board",
                "b1",
                "--workers",
                "3",
                "--mode",
                "overnight"
            ]
        );
        // Without a mode the arguments are what they were.
        let plain = arm("p", json!({"kind": "thrust", "workers": 4}));
        assert_eq!(
            run_args("b1", arm_workers(&plain), plain.mode.as_deref()),
            ["run", "--board", "b1", "--workers", "4"]
        );
        let two = arm("t", json!({"kind": "thrust"}));
        assert_eq!(arm_workers(&two), Some(2));
        // The mode is config: it changes the fingerprint and shows as the one difference.
        assert_ne!(default.fingerprint, two.fingerprint);
        assert_eq!(arm_differences(&default, &two), vec!["mode".to_owned()]);
        // Only a thrust arm, and only a mode `thrust run` knows.
        assert!(parse_arm("n", &json!({"kind": "native", "mode": "default"})).is_err());
        assert!(parse_arm("x", &json!({"kind": "thrust", "mode": "fast"})).is_err());
        assert!(parse_arm("x", &json!({"kind": "thrust", "mode": 1})).is_err());
    }

    #[test]
    fn lock_drift_names_what_changed() {
        let old = json!({"arms": {"a": "1"}, "runs": 3, "tasks": {"t": "h1"}});
        assert!(lock_drift(&old, &old).is_empty());
        let new = json!({"arms": {"a": "2"}, "runs": 3, "tasks": {"t": "h1", "u": "h2"}});
        let d = lock_drift(&old, &new);
        assert_eq!(d.len(), 2, "{d:?}");
        assert!(d[0].starts_with("arms a:"), "{d:?}");
        assert!(d[1].starts_with("tasks u:"), "{d:?}");
    }

    #[test]
    fn superseded_pairs_drop_out_of_the_finals() {
        let cells = vec![
            json!({"task": "t", "run": 0, "arm": "a", "status": "landed", "final": true}),
            json!({"task": "t", "run": 0, "arm": "b", "status": "infra", "final": false}),
            json!({"task": "t", "run": 0, "arm": "a", "superseded": 1}),
            json!({"task": "t", "run": 0, "arm": "b", "superseded": 1}),
            json!({"task": "t", "run": 0, "arm": "a", "status": "failed", "final": true}),
            json!({"task": "t", "run": 0, "arm": "b", "status": "landed", "final": true}),
        ];
        let f = final_cells(&cells);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0]["status"], "failed");
        assert_eq!(f[1]["status"], "landed");
    }

    #[test]
    fn stripped_env_matches_the_runner_list() {
        let src = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/thrust/src/proc/mod.rs"),
        )
        .unwrap();
        let start = src.find("const BILLING_ENV_VARS").unwrap();
        let end = start + src[start..].find("fn is_stripped").unwrap();
        for line in src[start..end].lines() {
            let line = line.trim();
            if let Some(name) = line.strip_prefix('"').and_then(|l| l.split('"').next())
                && name.chars().all(|c| c.is_ascii_uppercase() || c == '_')
            {
                assert!(
                    STRIPPED_ENV.contains(&name),
                    "{name} is stripped by the runner but not by eval"
                );
            }
        }
    }

    #[test]
    fn the_repo_eval_set_loads() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let arms = load_arms(&root.join("eval/arms.json")).unwrap();
        assert!(arms.iter().any(|a| a.name == "oracle") && arms.iter().any(|a| a.name == "noop"));
        for (name, mode) in [
            ("thrust-default", "default"),
            ("thrust-overnight", "overnight"),
            ("thrust-thrifty", "thrifty"),
            ("thrust-turbo", "turbo"),
        ] {
            let a = arms.iter().find(|a| a.name == name).unwrap();
            assert_eq!((a.kind.as_str(), a.mode.as_deref()), ("thrust", Some(mode)));
            assert_eq!(arm_workers(a), None, "{name}: the preset sets the workers");
        }
        // The verifier arm is thrust-2 plus one env variable: the one difference.
        let two = arms.iter().find(|a| a.name == "thrust-2").unwrap();
        let ver = arms.iter().find(|a| a.name == "thrust-verifier").unwrap();
        assert_eq!(
            ver.env.get("THRUST_VERIFIER").map(String::as_str),
            Some("shadow")
        );
        assert_eq!((ver.kind.as_str(), arm_workers(ver)), ("thrust", Some(2)));
        assert_eq!(arm_differences(ver, two), vec!["env".to_owned()]);
        let o = parse_opts(root, &sv(&["--dry-run", "--corpus", "history"])).unwrap();
        let tasks = load_tasks(root, &o).unwrap();
        let history = tasks
            .iter()
            .filter(|t| matches!(t.source, Source::History(_)))
            .count();
        assert!((10..=15).contains(&history), "{history} history tasks");
    }

    /// The whole loop without a model: oracle against no-op on a Node fixture, then a resume
    /// that runs nothing and a changed config that is refused.
    #[test]
    fn oracle_beats_noop_end_to_end() {
        if Command::new("node").arg("--version").output().is_err() {
            eprintln!("skipped: node is not installed");
            return;
        }
        let tmp = std::env::temp_dir().join(format!("xtask-eval-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let fx = tmp.join("fixtures/add");
        for d in ["repo/src", "hidden", "solution/src"] {
            std::fs::create_dir_all(fx.join(d)).unwrap();
        }
        std::fs::write(
            fx.join("repo/src/add.mjs"),
            "export const add = () => { throw new Error(\"todo\"); };\n",
        )
        .unwrap();
        std::fs::write(
            fx.join("solution/src/add.mjs"),
            "export const add = (a, b) => a + b;\n",
        )
        .unwrap();
        std::fs::write(
            fx.join("hidden/hidden.test.mjs"),
            "import { test } from \"node:test\";\nimport assert from \"node:assert/strict\";\nimport { add } from \"../src/add.mjs\";\ntest(\"adds\", () => assert.equal(add(1, 2), 3));\n",
        )
        .unwrap();
        std::fs::write(fx.join("request.md"), "Implement add.\n").unwrap();
        std::fs::write(
            fx.join("plan.json"),
            r#"{"tasks":[{"key":"add","title":"add","estimate":{"mode":2}}]}"#,
        )
        .unwrap();
        std::fs::write(
            fx.join("fixture.json"),
            json!({"schema": 2, "kind": "clear-single", "expectedRoute": "single", "hiddenCount": 1,
                "caps": {"maxWallSec": 60, "maxCostUsd": 1}, "own": ["node", "--version"],
                "hidden": ["node", "--test", "--test-reporter=tap", "tests/hidden.test.mjs"], "parse": "tap"})
            .to_string(),
        )
        .unwrap();
        let arms = tmp.join("arms.json");
        std::fs::write(
            &arms,
            r#"{"arms":{"oracle":{"kind":"oracle"},"noop":{"kind":"noop"}}}"#,
        )
        .unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let out = tmp.join("out");
        let args = |runs: &str| {
            sv(&[
                "--fingerprint",
                "oracle,noop",
                "--runs",
                runs,
                "--budget",
                "1",
                "--corpus",
                "fixtures",
                "--fixtures",
                &tmp.join("fixtures").to_string_lossy(),
                "--arms",
                &arms.to_string_lossy(),
                "--out",
                &out.to_string_lossy(),
            ])
        };
        run(root, &args("2")).unwrap();
        let cells = final_cells(&read_cells(&out.join("cells.jsonl")).unwrap());
        assert_eq!(cells.len(), 4, "{cells:?}");
        for c in &cells {
            let want = if c["arm"] == "oracle" {
                "landed"
            } else {
                "failed"
            };
            assert_eq!(c["status"], want, "{c}");
        }
        let report = read_json(&out.join("report.json")).unwrap();
        assert_eq!(report["arms"][0]["passRate"], 1.0);
        assert_eq!(report["arms"][1]["passRate"], 0.0);
        assert_eq!(report["pairs"][0]["n"], 2);
        // Resume: every cell is final, nothing reruns.
        let before = std::fs::read_to_string(out.join("cells.jsonl")).unwrap();
        run(root, &args("2")).unwrap();
        assert_eq!(
            before,
            std::fs::read_to_string(out.join("cells.jsonl")).unwrap()
        );
        // Drift: another run count is refused.
        let e = run(root, &args("3")).unwrap_err().to_string();
        assert!(e.contains("runs 2 -> 3"), "{e}");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
