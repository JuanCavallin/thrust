//! Golden parity: replays `tests/golden/scenarios/*.json` against the built `thrust` binary, the
//! way `tools/record-golden/record.mjs` replayed them against the TS bundle, and compares the
//! normalized outputs with `tests/golden/expected/` (or `expected-rust/` for a scenario whose
//! difference is recorded in `DIVERGENCES.md`).
//!
//! Each scenario gets a fresh temp root: `repo/` (git init -b main, one commit by a fixed author
//! at a fixed date), its worktrees, `plain/` (not a repository), `home/` (HOME and USERPROFILE,
//! an isolated git config) and `board.sqlite` (THRUST_BOARD_DB).
//!
//! Two comparisons are loosened, both listed in DIVERGENCES.md:
//! - usage errors: the message before the usage text must match; the usage text itself is
//!   `thrust`'s own (`usage: thrust ...`, with the new commands);
//! - a stdout that is JSON on every line matches when the parsed values are equal, since
//!   stored plan and event JSON have serde's sorted key order.
//!
//! Hook steps get the recorder's stdin: an object `stdin` is sent as JSON in the scenario file's
//! key order with `session_id` and `cwd` filled in, and the `cli` literal is the prefix
//! `thrust hook` prints (`thrust_board::hooks::cli_prefix`).
//!
//! `GOLDEN_ONLY=a,b` runs only those scenarios; `GOLDEN_WRITE=<dir>` writes every actual
//! output there in the expected format, for reviewing a divergence.

#[path = "../../../xtask/src/golden.rs"]
#[allow(dead_code)]
mod golden;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

use golden::{NormCtx, expand, normalize};
use serde_json::{Map, Value, json};
use thrust_board::hooks::adapter::{raw_elements, raw_member, raw_members};
use thrust_store::rusqlite;

const FIXED_DATE: &str = "2026-01-01T00:00:00+00:00";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .map(strip_verbatim)
        .expect("workspace root")
}

/// `\\?\C:\x` -> `C:\x`: `canonicalize` gives verbatim paths on Windows, which no tool prints.
fn strip_verbatim(p: PathBuf) -> PathBuf {
    match p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) if !rest.starts_with("UNC") => PathBuf::from(rest),
        _ => p,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Record {
    exit: i32,
    stdout: String,
    stderr: String,
}

/// A minimal, fixed environment: nothing from the caller's git or thrust config leaks in.
fn base_env(tmp: &Path) -> BTreeMap<String, String> {
    const KEEP: [&str; 8] = [
        "path",
        "systemroot",
        "windir",
        "comspec",
        "pathext",
        "systemdrive",
        "temp",
        "tmp",
    ];
    let mut env: BTreeMap<String, String> = std::env::vars()
        .filter(|(k, _)| KEEP.contains(&k.to_lowercase().as_str()))
        .collect();
    let home = tmp.join("home");
    let s = |p: PathBuf| p.display().to_string();
    for (k, v) in [
        ("HOME", s(home.clone())),
        ("USERPROFILE", s(home.clone())),
        ("LANG", "C".into()),
        ("LC_ALL", "C".into()),
        ("THRUST_BOARD_DB", s(tmp.join("board.sqlite"))),
        ("GIT_CONFIG_NOSYSTEM", "1".into()),
        ("GIT_CONFIG_GLOBAL", s(home.join(".gitconfig"))),
        ("GIT_AUTHOR_NAME", "Golden".into()),
        ("GIT_AUTHOR_EMAIL", "golden@example.invalid".into()),
        ("GIT_COMMITTER_NAME", "Golden".into()),
        ("GIT_COMMITTER_EMAIL", "golden@example.invalid".into()),
        ("GIT_AUTHOR_DATE", FIXED_DATE.into()),
        ("GIT_COMMITTER_DATE", FIXED_DATE.into()),
    ] {
        env.insert(k.into(), v);
    }
    env
}

fn git(args: &[&str], cwd: &Path, env: &BTreeMap<String, String>) {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .envs(env)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn expand_deep(v: &Value, ctx: &NormCtx) -> Value {
    match v {
        Value::String(s) => Value::String(expand(s, ctx)),
        Value::Array(a) => Value::Array(a.iter().map(|x| expand_deep(x, ctx)).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| (k.clone(), expand_deep(x, ctx)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// `JSON.stringify` of `v` with object keys in the scenario file's order (`raw`), then the
/// keys record.mjs appends (`session_id`, `cwd`): serde_json's map sorts keys, and hooks that
/// store raw input (TaskCreated, SendMessage) record the order they were sent in.
fn stringify_in_order(v: &Value, raw: Option<&str>) -> String {
    match v {
        Value::Object(o) => {
            let members = raw.and_then(raw_members).unwrap_or_default();
            let mut keys: Vec<&str> = members
                .iter()
                .map(|(k, _)| k.as_str())
                .filter(|k| o.contains_key(*k))
                .collect();
            for k in ["session_id", "cwd"]
                .into_iter()
                .chain(o.keys().map(String::as_str))
            {
                if o.contains_key(k) && !keys.contains(&k) {
                    keys.push(k);
                }
            }
            let parts: Vec<String> = keys
                .iter()
                .map(|k| {
                    let sub = members.iter().find(|(m, _)| m == k).map(|(_, r)| *r);
                    format!("{}:{}", json!(k), stringify_in_order(&o[*k], sub))
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(a) => {
            let elems = raw.and_then(raw_elements).unwrap_or_default();
            let parts: Vec<String> = a
                .iter()
                .enumerate()
                .map(|(i, x)| stringify_in_order(x, elems.get(i).copied()))
                .collect();
            format!("[{}]", parts.join(","))
        }
        other => js_stringify(other),
    }
}

/// `JSON.stringify` of a value that kept the scenario file's key order.
fn js_stringify(v: &Value) -> String {
    serde_json::to_string(v).expect("json")
}

fn write_files(dir: &Path, files: Option<&Value>, ctx: &NormCtx) {
    let Some(Value::Object(files)) = files else {
        return;
    };
    for (rel, content) in files {
        let file = dir.join(expand(rel, ctx));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let text = match content {
            Value::String(s) => expand(s, ctx),
            other => js_stringify(&expand_deep(other, ctx)),
        };
        std::fs::write(&file, text).unwrap();
    }
}

fn sql_value(v: rusqlite::types::ValueRef<'_>) -> Value {
    use rusqlite::types::ValueRef;
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => json!(i),
        ValueRef::Real(f) => json!(f),
        ValueRef::Text(t) => Value::String(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => json!(b),
    }
}

/// A statement on the DB: rows as one sorted-key JSON object per line (`*_json` columns parsed),
/// or `{"changes":n}`.
fn run_sql(db: &Path, sql: &str) -> Record {
    if !db.exists() {
        return Record {
            exit: 1,
            stdout: String::new(),
            stderr: "no database\n".into(),
        };
    }
    let conn = rusqlite::Connection::open(db).expect("open db");
    let first = sql.trim_start().to_lowercase();
    let is_query = ["select", "with", "pragma"].iter().any(|k| {
        first.starts_with(k)
            && !first[k.len()..]
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric() || c == '_')
    });
    if !is_query {
        let n = conn.execute(sql, []).expect("sql step");
        return Record {
            exit: 0,
            stdout: format!("{}\n", json!({ "changes": n })),
            stderr: String::new(),
        };
    }
    let mut st = conn.prepare(sql).expect("prepare sql step");
    let names: Vec<String> = st.column_names().map(|s| s.to_string()).collect();
    let mut rows = st.query([]).unwrap();
    let mut out = String::new();
    while let Some(r) = rows.next().unwrap() {
        // serde_json's Map is sorted, as the recorder's sortKeys is.
        let mut o = Map::new();
        for (i, n) in names.iter().enumerate() {
            let mut v = sql_value(r.get_ref(i).unwrap());
            if n.ends_with("_json")
                && let Value::String(s) = &v
                && let Ok(parsed) = serde_json::from_str::<Value>(s)
            {
                v = sorted(parsed);
            }
            o.insert(n.clone(), v);
        }
        out.push_str(&serde_json::to_string(&Value::Object(o)).unwrap());
        out.push('\n');
    }
    Record {
        exit: 0,
        stdout: out,
        stderr: String::new(),
    }
}

fn sorted(v: Value) -> Value {
    // Without serde_json's preserve_order, rebuilding the value sorts every map.
    serde_json::from_str(&serde_json::to_string(&v).unwrap()).unwrap()
}

/// `<cli>`: the binary as `thrust hook` names it (`current_exe`, canonical) and as cargo
/// spelled it (relative or mixed separators with a custom `CARGO_TARGET_DIR`), in either
/// separator. The canonical form goes last: `expand` uses the last one registered.
fn add_cli(ctx: &mut NormCtx) {
    let given = PathBuf::from(env!("CARGO_BIN_EXE_thrust"));
    let real = given
        .canonicalize()
        .map(strip_verbatim)
        .unwrap_or_else(|_| given.clone());
    let mut seen = Vec::new();
    for p in [given.display().to_string(), real.display().to_string()] {
        for v in [p.clone(), p.replace('\\', "/"), p.replace('/', "\\")] {
            if !seen.contains(&v) {
                seen.push(v);
            }
        }
    }
    let canonical = real.display().to_string();
    seen.retain(|v| *v != canonical);
    seen.push(canonical);
    for v in seen {
        ctx.add_literal("cli", &thrust_board::hooks::cli_prefix(Path::new(&v)));
    }
}

fn add_path_both(ctx: &mut NormCtx, name: &str, raw: &Path, real: &Path) {
    // Raw first: `expand` then gives the real path, which is what the tools print.
    if raw != real {
        ctx.add_path(name, &raw.display().to_string());
    }
    ctx.add_path(name, &real.display().to_string());
}

fn setup_repo(tmp: &Path, scenario: &Value, env: &BTreeMap<String, String>, ctx: &mut NormCtx) {
    let home = tmp.join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join(".gitconfig"), "[core]\n\tautocrlf = false\n").unwrap();
    std::fs::create_dir(tmp.join("plain")).unwrap();
    let spec = scenario.get("repo").cloned().unwrap_or(json!({}));
    let mk_repo = |dir: &Path, files: Option<&Value>, ctx: &NormCtx| {
        git(
            &["init", "-q", "-b", "main", &dir.display().to_string()],
            tmp,
            env,
        );
        let readme = json!({ "README.md": "golden\n" });
        write_files(dir, Some(files.unwrap_or(&readme)), ctx);
        git(&["add", "-A"], dir, env);
        git(&["commit", "-q", "--allow-empty", "-m", "init"], dir, env);
    };
    mk_repo(&tmp.join("repo"), spec.get("files"), ctx);
    for name in spec
        .get("worktrees")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let name = name.as_str().unwrap();
        let wt = tmp.join(name);
        git(
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                name,
                &wt.display().to_string(),
            ],
            &tmp.join("repo"),
            env,
        );
        ctx.add_path(name, &wt.display().to_string());
    }
    for name in spec
        .get("others")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let name = name.as_str().unwrap();
        let dir = tmp.join(name);
        mk_repo(&dir, None, ctx);
        ctx.add_path(name, &dir.display().to_string());
    }
}

fn resolve_cwd(tmp: &Path, cwd: Option<&str>) -> PathBuf {
    let cwd = cwd.unwrap_or("repo");
    let mut parts = cwd.split('/');
    let first = parts.next().unwrap();
    let mut p = if first == "tmp" {
        tmp.to_path_buf()
    } else {
        tmp.join(first)
    };
    for r in parts {
        p.push(r);
    }
    p
}

/// `<x1>`-style ids that no earlier output named.
fn unresolved(s: &str) -> Option<String> {
    let b = s.as_bytes();
    for i in 0..b.len() {
        if b[i] == b'<' && i + 2 < b.len() && b[i + 1].is_ascii_lowercase() {
            let mut j = i + 2;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 2 && j < b.len() && b[j] == b'>' {
                return Some(s[i..=j].to_owned());
            }
        }
    }
    None
}

fn run_scenario(scenario: &Value, raw: &str) -> Vec<Record> {
    let raw_steps = raw_member(raw, "steps")
        .and_then(raw_elements)
        .unwrap_or_default();
    let raw_tmp = tempfile::Builder::new()
        .prefix("thrust-golden-")
        .tempdir()
        .expect("temp dir");
    let tmp = strip_verbatim(raw_tmp.path().canonicalize().unwrap());
    let mut ctx = NormCtx::new();
    add_path_both(
        &mut ctx,
        "repo",
        &raw_tmp.path().join("repo"),
        &tmp.join("repo"),
    );
    add_path_both(
        &mut ctx,
        "db",
        &raw_tmp.path().join("board.sqlite"),
        &tmp.join("board.sqlite"),
    );
    add_path_both(&mut ctx, "tmp", raw_tmp.path(), &tmp);
    add_cli(&mut ctx);
    let env = base_env(&tmp);
    let name = scenario["name"].as_str().unwrap();
    setup_repo(&tmp, scenario, &env, &mut ctx);
    let mut records = Vec::new();
    for (n, step) in scenario["steps"].as_array().unwrap().iter().enumerate() {
        let cwd_name = step.get("cwd").and_then(Value::as_str);
        let cwd = resolve_cwd(&tmp, cwd_name);
        if cwd_name.is_some() || !cwd.exists() {
            std::fs::create_dir_all(&cwd).unwrap();
        }
        write_files(&cwd, step.get("files"), &ctx);
        let mut step_env = env.clone();
        if let Some(Value::Object(e)) = step.get("env") {
            for (k, v) in e {
                step_env.insert(k.clone(), expand(v.as_str().unwrap_or_default(), &ctx));
            }
        }
        let r = if let Some(sql) = step.get("sql").and_then(Value::as_str) {
            run_sql(&tmp.join("board.sqlite"), &expand(sql, &ctx))
        } else {
            let is_git = step.get("git").is_some();
            let list = if is_git { &step["git"] } else { &step["argv"] };
            let mut argv: Vec<String> = list
                .as_array()
                .unwrap()
                .iter()
                .map(|a| expand(a.as_str().unwrap(), &ctx))
                .collect();
            let is_hook = !is_git && argv.first().map(String::as_str) == Some("hook");
            if !is_git
                && !is_hook
                && let Some(s) = step.get("session").and_then(Value::as_str)
            {
                argv.push("--session".into());
                argv.push(s.into());
            }
            let input = match step.get("stdin") {
                Some(Value::String(s)) => expand(s, &ctx),
                // A hook's object stdin gets session_id and cwd filled in, as record.mjs does.
                Some(o @ Value::Object(_)) => {
                    let mut o = expand_deep(o, &ctx);
                    if is_hook {
                        if let Some(s) = step.get("session").and_then(Value::as_str)
                            && o.get("session_id").is_none()
                        {
                            o["session_id"] = json!(s);
                        }
                        if o.get("cwd").is_none() {
                            o["cwd"] = json!(cwd.display().to_string());
                        }
                    }
                    let raw_stdin = raw_steps.get(n).and_then(|s| raw_member(s, "stdin"));
                    stringify_in_order(&o, raw_stdin)
                }
                _ => String::new(),
            };
            if let Some(id) = unresolved(&format!("{} {input}", argv.join(" "))) {
                panic!("{name} step {}: {id} has not appeared yet", n + 1);
            }
            let program = if is_git {
                "git".to_owned()
            } else {
                env!("CARGO_BIN_EXE_thrust").to_owned()
            };
            let mut child = Command::new(program)
                .args(&argv)
                .current_dir(&cwd)
                .env_clear()
                .envs(&step_env)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap_or_else(|e| panic!("{name} step {}: {e}", n + 1));
            {
                use std::io::Write;
                let mut stdin = child.stdin.take().unwrap();
                let _ = stdin.write_all(input.as_bytes());
            }
            let out = child.wait_with_output().unwrap();
            Record {
                exit: out.status.code().unwrap_or(-1),
                stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            }
        };
        let stdout = normalize(&r.stdout, &mut ctx);
        let stderr = normalize(&r.stderr, &mut ctx);
        records.push(Record {
            exit: r.exit,
            stdout,
            stderr,
        });
    }
    records
}

/// Scenarios not run yet: they need `thrust hook` (Task 12), whose work shrinks this list. Each
/// must name a scenario; any other scenario runs and must match.
const PENDING_TASK_12: &[&str] = &[];

/// Why a scenario is not run yet, if it is not.
fn pending(scenario: &Value) -> Option<&'static str> {
    let name = scenario["name"].as_str().unwrap();
    PENDING_TASK_12
        .contains(&name)
        .then_some("pending Task 12 (thrust hook)")
}

/// Whether a fresh repo in the temp dir gets `core.ignorecase = true`.
const FOLDS_CASE: bool = cfg!(any(windows, target_os = "macos"));

const TS_USAGE: &str = "\nusage: tide-board ";
const RUST_USAGE: &str = "\nusage: thrust ";

fn stderr_matches(want: &str, got: &str) -> bool {
    if want == got {
        return true;
    }
    // The expected text may come from TS (`expected/`) or from thrust (`expected-rust/`).
    let want_usage = want.find(TS_USAGE).or_else(|| want.find(RUST_USAGE));
    match (want_usage, got.find(RUST_USAGE)) {
        (Some(i), Some(j)) => want[..i] == got[..j],
        _ => false,
    }
}

fn json_lines(s: &str) -> Option<Vec<Value>> {
    if s.is_empty() {
        return None;
    }
    s.lines().map(|l| serde_json::from_str(l).ok()).collect()
}

fn stdout_matches(want: &str, got: &str) -> bool {
    want == got || matches!((json_lines(want), json_lines(got)), (Some(a), Some(b)) if a == b)
}

/// `Ok(true)` when some stdout matched only as parsed JSON (key order differs).
fn compare(want: &[Record], got: &[Record]) -> Result<bool, String> {
    if want.len() != got.len() {
        return Err(format!("{} steps expected, {} ran", want.len(), got.len()));
    }
    let mut reordered = false;
    for (i, (w, g)) in want.iter().zip(got).enumerate() {
        reordered |= w.stdout != g.stdout;
        if w.exit != g.exit
            || !stdout_matches(&w.stdout, &g.stdout)
            || !stderr_matches(&w.stderr, &g.stderr)
        {
            return Err(format!(
                "step {}:\n  want exit {} stdout {:?}\n       stderr {:?}\n  got  exit {} stdout {:?}\n       stderr {:?}",
                i + 1,
                w.exit,
                w.stdout,
                w.stderr,
                g.exit,
                g.stdout,
                g.stderr
            ));
        }
    }
    Ok(reordered)
}

#[test]
fn golden_scenarios_match_the_ts_bundle() {
    let golden_dir = root().join("tests/golden");
    let divergences =
        std::fs::read_to_string(golden_dir.join("DIVERGENCES.md")).expect("DIVERGENCES.md");
    let only: Option<Vec<String>> = std::env::var("GOLDEN_ONLY")
        .ok()
        .map(|v| v.split(',').map(str::to_owned).collect());
    let write_dir = std::env::var_os("GOLDEN_WRITE").map(PathBuf::from);
    let mut files: Vec<PathBuf> = std::fs::read_dir(golden_dir.join("scenarios"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();

    // Every expected-rust file must say why in DIVERGENCES.md.
    let rust_dir = golden_dir.join("expected-rust");
    if let Ok(entries) = std::fs::read_dir(&rust_dir) {
        for e in entries {
            let p = e.unwrap().path();
            let stem = p.file_stem().unwrap().to_string_lossy().into_owned();
            assert!(
                divergences.contains(&format!("`{stem}`")),
                "expected-rust/{stem}.json has no DIVERGENCES.md entry"
            );
        }
    }

    let names: Vec<String> = files
        .iter()
        .map(|p| p.file_stem().unwrap().to_string_lossy().into_owned())
        .collect();
    for p in PENDING_TASK_12 {
        assert!(
            names.iter().any(|n| n == p),
            "PENDING_TASK_12 names {p}, which is not a scenario"
        );
    }
    if let Some(o) = &only {
        let unknown: Vec<&String> = o.iter().filter(|n| !names.contains(n)).collect();
        assert!(
            unknown.is_empty(),
            "GOLDEN_ONLY names no scenario: {unknown:?}"
        );
    }

    let queue = Mutex::new(files.into_iter());
    let results: Mutex<Vec<(String, Result<&'static str, String>)>> = Mutex::new(Vec::new());
    // `xtask suite` shares the cores between programs and says how many threads each may use.
    let workers = std::env::var("RUST_TEST_THREADS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .or_else(|| std::thread::available_parallelism().ok().map(usize::from))
        .map_or(4, |n| n.clamp(1, 8));
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let Some(path) = queue.lock().unwrap().next() else {
                        return;
                    };
                    let text = std::fs::read_to_string(&path).unwrap();
                    let scenario: Value = serde_json::from_str(&text).unwrap();
                    let name = scenario["name"].as_str().unwrap().to_owned();
                    if only.as_ref().is_some_and(|o| !o.contains(&name)) {
                        continue;
                    }
                    if let Some(why) = pending(&scenario) {
                        results.lock().unwrap().push((name, Ok(why)));
                        continue;
                    }
                    let got = run_scenario(&scenario, &text);
                    if let Some(dir) = &write_dir {
                        std::fs::create_dir_all(dir).unwrap();
                        let text = serde_json::to_string_pretty(&got).unwrap() + "\n";
                        std::fs::write(dir.join(format!("{name}.json")), text).unwrap();
                    }
                    let rust = rust_dir.join(format!("{name}.json"));
                    // Spec §9.1 folds case only where the filesystem does (`core.ignorecase`,
                    // which git sets on Windows and macOS); elsewhere thrust matches TS.
                    let applies = !name.starts_with("div-case-") || FOLDS_CASE;
                    let (file, kind) = if applies && rust.is_file() {
                        (rust, "divergence (expected-rust)")
                    } else {
                        (golden_dir.join(format!("expected/{name}.json")), "pass")
                    };
                    let want: Vec<Record> =
                        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
                    let r = compare(&want, &got).map(|reordered| match (kind, reordered) {
                        ("pass", true) => "pass (JSON key order differs)",
                        (k, _) => k,
                    });
                    results.lock().unwrap().push((name, r));
                }
            });
        }
    });

    let mut results = results.into_inner().unwrap();
    results.sort_by(|a, b| a.0.cmp(&b.0));
    let mut counts: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut failures = Vec::new();
    for (name, r) in &results {
        match r {
            Ok(kind) => counts.entry(kind).or_default().push(name),
            Err(why) => {
                counts.entry("FAIL").or_default().push(name);
                failures.push(format!("--- {name}\n{why}"));
            }
        }
    }
    for (kind, names) in &counts {
        eprintln!("golden {kind}: {} [{}]", names.len(), names.join(", "));
    }
    assert!(
        failures.is_empty(),
        "{} golden scenarios differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
