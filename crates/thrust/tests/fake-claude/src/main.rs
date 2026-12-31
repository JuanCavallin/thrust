//! A stand-in for `claude -p --output-format stream-json --verbose`, driven by a script file, for
//! `thrust run`'s tests. It never talks to a model and never bills anything.
//!
//! The script is the file named by `FAKE_CLAUDE_SCRIPT`, one step per line (blank lines and
//! `#` comments skipped). With no script it runs `init` then `result`. Steps:
//!
//! - `init [apiKeySource]`: the `system/init` line (`none` by default).
//! - `text <words>`: an assistant text message.
//! - `tool <Name> <json input>`: an assistant `tool_use` (usage 10 in, 5 out), then the
//!   `PreToolUse` hooks from `--settings` run with Claude's hook stdin. A deny (exit 2, or
//!   `permissionDecision: deny`) becomes an error `tool_result` carrying the reason; otherwise
//!   `PostToolUse` hooks run and the result is `ok`.
//! - `slowtool <ms|hang> <Name> [json input]`: a `tool` step whose call takes `ms` (or never
//!   returns), between the `tool_use` and its `tool_result` (a long build or test).
//! - `retry <ms>`: a `system/api_retry` line stating a `retry_delay_ms` of `ms`, then a wait of
//!   that long (the CLI waiting out an overload or a rate limit).
//! - `raw <text>` / `stderr <text>`: a non-JSON line on stdout / a line on stderr (the CLI's own
//!   output, where plan-limit text appears).
//! - `ratelimit <resetsAt>`: a rejected `rate_limit_event`.
//! - `limit <text>`: an error result with subtype `success` and that text (how the CLI reports
//!   an API-level limit), then exit 1. `{in:N}` in the text becomes the Unix time N seconds after
//!   the step runs, so a slow start cannot put a reset in the past.
//! - `result [subtype] [text]`: the final result (`success` by default, usage 100 in, 20 out,
//!   cost $0.0125); exits 0 on success, 1 otherwise.
//! - `ctx <tokens>`: an assistant turn (a new message id) whose usage puts the session's context
//!   at `tokens` (all of it `input_tokens`, 1 out), as a turn of a long session reports it.
//! - `sleep <ms>` / `hang`: wait (forever for `hang`).
//! - `child <pidfile>`: start a grandchild that hangs and write its pid (process-tree kills).
//! - `env <path>` / `args <path>` / `stdin <path>`: dump the environment, argv or the prompt
//!   read from stdin as JSON (`stdin` as text).
//! - `replay <path>`: print the lines of a captured real stream as they are (no exit).
//! - `exit <code>`: exit now.
//! - `first <path> <step>`: run `step` only if `path` does not exist yet (and create it), so
//!   only the first session of a run takes it.
//! - `count <path>`: append this process's pid to `path` (sessions started).
//! - `enter <dir>` / `leave <dir>`: register in `dir` and append the number registered to
//!   `<dir>.count` (peak concurrency) / unregister.
//! - `done`: run the `task done` command line the prompt ends with (what a worker does when its
//!   acceptance is met), in the session's cwd.
//! - `block <reason> [--until <cond>]`: run that command line as `task block` with `reason` instead (a worker that
//!   cannot go on).
//! - `commit <dir>`: write `<dir>/fake-<pid>.txt` under the cwd and commit it (progress: HEAD
//!   moves).
//! - `mcp <path>`: start every server of `--mcp-config` as Claude would (its env on top of this
//!   process's), list its tools over MCP, and write `{name: {config, tools}}` to `path`.
//!
//! - `when <key> <step>`: run `step` only in a session whose prompt names task `key` (a
//!   `Task <key>:` line), so one script scripts each task of a board differently.
//! - `has <word> <step>`: run `step` only in a session whose prompt contains `word`.
//! - `prompts <dir>`: write the prompt to `<dir>/<pid>.txt` (many sessions of one script).
//! - `stamp <label>`: append `<unix ms> <label> <prompt bytes>` to the file `FAKE_CLAUDE_STAMPS`
//!   names, if set (the timeline `cargo xtask bench orch` reads).
//! - `edit <path> <text>`: write `text` to `path` under the cwd and commit it (two tasks editing
//!   one file make a merge conflict).
//!
//! When the script ends (a `result`, `limit` or `exit` step, or its last line) the `SessionEnd`
//! hooks run, as the real CLI's do on exit, unless `FAKE_CLAUDE_NO_SESSION_END` is set. With
//! `FAKE_CLAUDE_LINGER_MS` the process then waits that long before exiting (a slow shutdown).
//!
//! With `FAKE_CLAUDE_HOOK_LOG` set, every `tool` step appends `{tool, input, denied, reason}`
//! as a JSON line to that file.
//!
//! The prompt is read from stdin to EOF before the first step, as `claude -p` does.
//!
//! `--help` prints a help in the real CLI's layout and exits 0 without reading stdin or the
//! script. It lists `--agent` and `--effort <level> (low, medium, high, xhigh, max)` unless
//! `FAKE_CLAUDE_HELP_OMIT` names them (comma-separated, e.g. `--effort`); with
//! `FAKE_CLAUDE_HELP_EXIT` set it prints nothing and exits with that code instead. With
//! `FAKE_CLAUDE_ARGV_LOG` set, every invocation (`--help` included) appends its argv as a JSON
//! line to that file.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

use serde_json::{Value, json};

/// Exercise the same fake work and completion path over Codex JSON-RPC.
fn fake_codex() -> ExitCode {
    assert_eq!(std::env::var("THRUST_PROVIDER").unwrap(), "codex");
    assert!(std::env::var_os("OPENAI_API_KEY").is_none());
    for line in std::io::stdin().lines().map_while(Result::ok) {
        let v: Value = serde_json::from_str(&line).unwrap();
        let result = match v["method"].as_str().unwrap() {
            "initialize" => json!({}),
            "initialized" => continue,
            "account/read" => json!({"account":{"type":"chatgpt"}}),
            "account/rateLimits/read" => json!({"rateLimits":{"primary":{"usedPercent":10}}}),
            "thread/start" => {
                json!({"sandbox":{"type":"workspaceWrite"},"thread":{"id":"fake-thread"},"modelProvider":"openai"})
            }
            "hooks/list" => json!({"data":[{"hooks":[
                {"pluginId":"thrust-board-codex@thrust","eventName":"preToolUse","command":"thrust hook PreToolUse","matcher":".*","enabled":true,"async":false,"trustStatus":"trusted"},
                {"pluginId":"thrust-board-codex@thrust","eventName":"postToolUse","command":"thrust hook PostToolUse","matcher":".*","enabled":true,"async":false,"trustStatus":"trusted"}
            ]}]}),
            "turn/start" => {
                let prompt = v["params"]["input"][0]["text"].as_str().unwrap();
                assert!(prompt.contains("apply_patch"));
                if let Some(path) = std::env::var_os("FAKE_CODEX_PROMPT") {
                    std::fs::write(path, prompt).unwrap();
                }
                let task = prompt
                    .split_once("call task_done with taskId ")
                    .unwrap()
                    .1
                    .split_whitespace()
                    .next()
                    .unwrap();
                std::fs::create_dir_all("src/b").unwrap();
                std::fs::write("src/b/codex.txt", "codex work").unwrap();
                let mut mcp = Command::new("thrust")
                    .arg("mcp")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()
                    .unwrap();
                let mut stdin = mcp.stdin.take().unwrap();
                for (id, path) in [(1, "README.md"), (2, "src/b/codex.txt")] {
                    writeln!(stdin,"{}",json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"task_done","arguments":{"taskId":task,"commitPaths":[path]}}})).unwrap();
                }
                drop(stdin);
                let replies = mcp.wait_with_output().unwrap();
                let stdout = String::from_utf8(replies.stdout).unwrap();
                let responses: Vec<Value> = stdout
                    .lines()
                    .map(|l| serde_json::from_str(l).unwrap())
                    .collect();
                assert_eq!(responses[0]["result"]["isError"], true, "{stdout}");
                assert!(
                    responses[1]["result"]["isError"] != true && responses[1]["error"].is_null(),
                    "{stdout}"
                );
                println!(
                    "{}",
                    json!({"method":"thread/tokenUsage/updated","params":{"tokenUsage":{"total":{"inputTokens":100,"cachedInputTokens":40,"outputTokens":20}}}})
                );
                println!(
                    "{}",
                    json!({"method":"turn/completed","params":{"turn":{"status":"completed"}}})
                );
                return ExitCode::SUCCESS;
            }
            _ => panic!("unexpected request"),
        };
        println!("{}", json!({"id":v["id"],"result":result}));
    }
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if let Some(log) = std::env::var_os("FAKE_CLAUDE_ARGV_LOG") {
        append_line(&PathBuf::from(log), &json!(argv).to_string());
    }
    if argv.iter().any(|a| a == "--help" || a == "-h") {
        return help();
    }
    match argv.first().map(String::as_str) {
        Some("--fake-hang") => hang(),
        Some("app-server") => return fake_codex(),
        Some("login") => {
            println!("Logged in using ChatGPT");
            return ExitCode::SUCCESS;
        }
        Some("auth") => {
            println!("{}", json!({"loggedIn":true,"authMethod":"claude.ai"}));
            return ExitCode::SUCCESS;
        }
        // A hook command for tests of this fake: prints a PreToolUse deny with the reason.
        Some("--fake-hook-deny") => {
            let mut sink = String::new();
            let _ = std::io::stdin().read_to_string(&mut sink);
            let reason = argv.get(1).cloned().unwrap_or_default();
            println!(
                "{}",
                json!({"hookSpecificOutput": {"hookEventName": "PreToolUse",
                    "permissionDecision": "deny", "permissionDecisionReason": reason}})
            );
            return ExitCode::SUCCESS;
        }
        _ => {}
    }
    let mut prompt = String::new();
    let _ = std::io::stdin().read_to_string(&mut prompt);
    let fake = Fake::new(argv, prompt);
    let script = match std::env::var_os("FAKE_CLAUDE_SCRIPT") {
        Some(p) => match std::fs::read_to_string(&p) {
            Ok(s) => s,
            Err(e) => {
                eprintln!(
                    "fake-claude: cannot read {}: {e}",
                    PathBuf::from(p).display()
                );
                return ExitCode::from(3);
            }
        },
        None => "init\nresult".to_owned(),
    };
    fake.run(&script)
}

/// The options the fake's `--help` lists, as the real CLI lays them out.
const HELP_OPTIONS: &[(&str, &str)] = &[
    (
        "--agent <agent>",
        "Agent for the current session. Overrides\nthe 'agent' setting.",
    ),
    (
        "--effort <level>",
        "Effort level for the current session\n(low, medium, high, xhigh, max)",
    ),
    ("--max-turns <turns>", "Maximum number of agentic turns"),
    (
        "--output-format <format>",
        "Output format (only works with --print)",
    ),
    ("-p, --print", "Print response and exit"),
    ("--session-id <uuid>", "Use a specific session ID"),
    ("--settings <file-or-json>", "Settings file or JSON string"),
    ("--verbose", "Override the verbose setting"),
];

fn help() -> ExitCode {
    if let Some(code) = std::env::var("FAKE_CLAUDE_HELP_EXIT")
        .ok()
        .and_then(|c| c.parse::<u8>().ok())
    {
        return ExitCode::from(code);
    }
    let omit = std::env::var("FAKE_CLAUDE_HELP_OMIT").unwrap_or_default();
    let omitted: Vec<&str> = omit.split(',').map(str::trim).collect();
    let mut out = String::from("Usage: claude [options] [command] [prompt]\n\nOptions:\n");
    for (names, desc) in HELP_OPTIONS {
        // `-p, --print` is omitted as `--print`, `--agent <agent>` as `--agent`.
        let flag = names
            .split_whitespace()
            .map(|w| w.trim_end_matches(','))
            .rfind(|w| w.starts_with('-'))
            .unwrap_or("");
        if omitted.contains(&flag) {
            continue;
        }
        for (i, line) in desc.lines().enumerate() {
            let head = if i == 0 { *names } else { "" };
            out.push_str(&format!("  {head:<36}  {line}\n"));
        }
    }
    print!("{out}");
    flush();
    ExitCode::SUCCESS
}

fn append_line(path: &std::path::Path, line: &str) {
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(path)
    {
        let _ = writeln!(f, "{line}");
    }
}

fn hang() -> ! {
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

struct Fake {
    argv: Vec<String>,
    prompt: String,
    session: String,
    settings: Value,
    cwd: String,
    tool_seq: u32,
}

impl Fake {
    fn new(argv: Vec<String>, prompt: String) -> Fake {
        let flag = |name: &str| {
            argv.iter()
                .position(|a| a == name)
                .and_then(|i| argv.get(i + 1).cloned())
        };
        let settings = flag("--settings")
            .map(|s| {
                let text = if s.trim_start().starts_with('{') {
                    s
                } else {
                    std::fs::read_to_string(&s).unwrap_or_default()
                };
                serde_json::from_str(&text).unwrap_or(Value::Null)
            })
            .unwrap_or(Value::Null);
        Fake {
            session: flag("--session-id").unwrap_or_else(|| "fake-session".to_owned()),
            prompt,
            settings,
            cwd: std::env::current_dir()
                .map(|d| d.display().to_string())
                .unwrap_or_default(),
            tool_seq: 0,
            argv,
        }
    }

    fn run(mut self, script: &str) -> ExitCode {
        for line in script.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(code) = self.step(line) {
                self.session_end();
                return code;
            }
        }
        self.session_end();
        ExitCode::SUCCESS
    }

    /// The `SessionEnd` hooks, as the CLI runs them on its way out.
    fn session_end(&self) {
        if std::env::var_os("FAKE_CLAUDE_NO_SESSION_END").is_none() {
            let input = json!({
                "session_id": self.session, "transcript_path": "", "cwd": self.cwd,
                "hook_event_name": "SessionEnd", "reason": "other",
            });
            for cmd in self.hooks("SessionEnd", "") {
                let _ = run_hook(&cmd, &input);
            }
        }
        if let Some(ms) = std::env::var("FAKE_CLAUDE_LINGER_MS")
            .ok()
            .and_then(|v| v.parse().ok())
        {
            std::thread::sleep(Duration::from_millis(ms));
        }
    }

    /// `done`: the `task done` command in the prompt's `..., then <command>, chained with &&.`
    /// finish line, run without a shell.
    /// With `block` set the same task is blocked for that reason instead.
    fn done(&self, block: Option<&str>) {
        let Some(cmd) = self.prompt.lines().find_map(|l| {
            let (_, rest) = l.split_once(" task done ")?;
            let start = l[..l.len() - rest.len()].rfind(", then ")? + ", then ".len();
            let end = l.find(", chained with &&")?;
            l.get(start..end)
        }) else {
            eprintln!("fake-claude: no task done command in the prompt");
            return;
        };
        let mut argv = split_command(cmd);
        if let Some(reason) = block
            && let Some(at) = argv.iter().position(|a| a == "done")
        {
            argv[at] = "block".into();
            let (reason, until) = match reason.split_once(" --until ") {
                Some((r, u)) => (r, Some(u)),
                None => (reason, None),
            };
            argv.insert(at + 2, reason.into());
            if let Some(u) = until {
                argv.extend(["--until".into(), u.into()]);
            }
        }
        let Some((prog, args)) = argv.split_first() else {
            return;
        };
        match Command::new(prog).args(args).stdin(Stdio::null()).output() {
            Ok(o) if o.status.success() => {}
            Ok(o) => eprintln!(
                "fake-claude: task done failed: {}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            ),
            Err(e) => eprintln!("fake-claude: cannot run task done: {e}"),
        }
    }

    /// `commit <dir>`: one new file in `dir` (relative to the cwd), committed.
    fn commit(&self, dir: &str) {
        let dir = if dir.is_empty() { "." } else { dir };
        let _ = std::fs::create_dir_all(dir);
        let name = format!("{dir}/fake-{}.txt", std::process::id());
        write(&name, "fake work\n");
        self.commit_paths(&[name.as_str()]);
    }

    /// `git add` then commit `paths`, as the fake worker's one commit.
    fn commit_paths(&self, paths: &[&str]) {
        let mut add = vec!["add", "--"];
        add.extend_from_slice(paths);
        for a in [
            add,
            vec![
                "-c",
                "user.name=fake",
                "-c",
                "user.email=fake@example.invalid",
                "commit",
                "-q",
                "-m",
                "fake work",
            ],
        ] {
            match Command::new("git").args(&a).stdin(Stdio::null()).output() {
                Ok(o) if o.status.success() => {}
                Ok(o) => {
                    eprintln!(
                        "fake-claude: git {a:?} failed: {}",
                        String::from_utf8_lossy(&o.stderr)
                    );
                    return;
                }
                Err(e) => {
                    eprintln!("fake-claude: cannot run git: {e}");
                    return;
                }
            }
        }
    }

    /// `mcp <path>`: each `--mcp-config` server's config and the tools it lists.
    fn mcp(&self, path: &str) {
        let flag = self
            .argv
            .iter()
            .position(|a| a == "--mcp-config")
            .and_then(|i| self.argv.get(i + 1));
        let config: Value = flag
            .and_then(|f| std::fs::read_to_string(f).ok())
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(Value::Null);
        let mut out = serde_json::Map::new();
        for (name, server) in config
            .get("mcpServers")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            out.insert(
                name.clone(),
                json!({"config": server, "tools": mcp_tools(server)}),
            );
        }
        write(path, &Value::Object(out).to_string());
    }

    /// Runs one step; `Some` ends the session with that exit code.
    fn step(&mut self, line: &str) -> Option<ExitCode> {
        let (op, rest) = line.split_once(' ').unwrap_or((line, ""));
        let rest = rest.trim();
        match op {
            "init" => self.out(json!({
                "type": "system", "subtype": "init", "session_id": self.session,
                "model": "fake-model", "cwd": self.cwd, "tools": ["Bash", "Edit", "Write"],
                "apiKeySource": if rest.is_empty() { "none" } else { rest },
            })),
            "text" => self.out(json!({
                "type": "assistant", "session_id": self.session,
                "message": {"id": "msg_fake", "role": "assistant",
                    "content": [{"type": "text", "text": rest}]},
            })),
            "tool" => self.tool(rest, Some(0)),
            "ctx" => {
                self.tool_seq += 1;
                self.out(json!({
                    "type": "assistant", "session_id": self.session,
                    "message": {"id": format!("msg_ctx_{}", self.tool_seq), "role": "assistant",
                        "content": [{"type": "text", "text": "working"}],
                        "usage": {"input_tokens": rest.parse::<u64>().unwrap_or(0),
                            "output_tokens": 1}},
                }));
            }
            "slowtool" => {
                let (wait, rest) = rest.split_once(' ').unwrap_or((rest, ""));
                let wait = if wait == "hang" {
                    None
                } else {
                    Some(wait.parse().unwrap_or(0))
                };
                self.tool(rest.trim(), wait);
            }
            "retry" => {
                let ms: u64 = rest.parse().unwrap_or(0);
                self.out(json!({
                    "type": "system", "subtype": "api_retry", "session_id": self.session,
                    "attempt": 1, "max_retries": 10, "retry_delay_ms": ms,
                    "error_status": 529, "error": "overloaded",
                }));
                std::thread::sleep(Duration::from_millis(ms));
            }
            "raw" => {
                println!("{rest}");
                flush();
            }
            "stderr" => eprintln!("{rest}"),
            "ratelimit" => self.out(json!({
                "type": "rate_limit_event",
                "rate_limit_info": {"status": "rejected",
                    "resetsAt": rest.parse::<i64>().unwrap_or(0)},
            })),
            "limit" => {
                self.result("success", true, &resets(rest));
                return Some(ExitCode::from(1));
            }
            "result" => {
                let (subtype, text) = rest.split_once(' ').unwrap_or((rest, ""));
                let subtype = if subtype.is_empty() {
                    "success"
                } else {
                    subtype
                };
                let ok = subtype == "success";
                self.result(subtype, !ok, if text.is_empty() { "done" } else { text });
                return Some(if ok {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(1)
                });
            }
            "first" => {
                // `first <path> <step>`: the step runs only in the first session that gets here.
                let (path, step) = rest.split_once(' ').unwrap_or((rest, ""));
                if std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(path)
                    .is_ok()
                {
                    return self.step(step);
                }
            }
            "count" => {
                use std::io::Write as _;
                if let Ok(mut f) = std::fs::OpenOptions::new()
                    .append(true)
                    .create(true)
                    .open(rest)
                {
                    let _ = writeln!(f, "{}", std::process::id());
                }
            }
            "enter" => {
                // `enter <dir>`: registers this session in <dir> and appends how many are there
                // now to <dir>.count, so a test reads the peak concurrency.
                use std::io::Write as _;
                let _ = std::fs::create_dir_all(rest);
                write(&format!("{rest}/{}", std::process::id()), "");
                let n = std::fs::read_dir(rest).map(|d| d.count()).unwrap_or(0);
                if let Ok(mut f) = std::fs::OpenOptions::new()
                    .append(true)
                    .create(true)
                    .open(format!("{rest}.count"))
                {
                    let _ = writeln!(f, "{n}");
                }
            }
            "waitfile" => {
                // `waitfile <path> <ms>`: waits until <path> exists, or <ms> pass: a test's
                // signal that it has finished setting up, in place of a guessed sleep.
                let (path, ms) = rest.rsplit_once(' ').unwrap_or((rest, "0"));
                let end =
                    std::time::Instant::now() + Duration::from_millis(ms.parse().unwrap_or(0));
                while std::time::Instant::now() < end && !std::path::Path::new(path).exists() {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            "await" => {
                // `await <dir> <n> <ms>`: waits until <dir> holds n sessions, or <ms> pass, so
                // a test does not depend on how long the runner takes to start the others.
                // The first to see all n leaves <dir>.met<n>: it may be gone before the rest look.
                let mut it = rest.rsplitn(3, ' ');
                let ms: u64 = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
                let n: usize = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
                let dir = it.next().unwrap_or("");
                let end = std::time::Instant::now() + Duration::from_millis(ms);
                let met = format!("{dir}.met{n}");
                while std::time::Instant::now() < end && !std::path::Path::new(&met).exists() {
                    if std::fs::read_dir(dir).map(|d| d.count()).unwrap_or(0) >= n {
                        write(&met, "");
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            "leave" => {
                let _ = std::fs::remove_file(format!("{rest}/{}", std::process::id()));
            }
            "replay" => {
                // `replay <path>`: print the lines of a captured stream as they are.
                match std::fs::read_to_string(rest) {
                    Ok(s) => {
                        for l in s.lines() {
                            println!("{l}");
                        }
                        flush();
                    }
                    Err(e) => {
                        eprintln!("fake-claude: cannot replay {rest}: {e}");
                        return Some(ExitCode::from(3));
                    }
                }
            }
            "sleep" => std::thread::sleep(Duration::from_millis(rest.parse().unwrap_or(0))),
            "hang" => hang(),
            // Never waited on: the grandchild must outlive this process unless the runner
            // kills the whole tree.
            #[allow(clippy::zombie_processes)]
            "child" => {
                let exe = std::env::current_exe().expect("current exe");
                let child = Command::new(exe)
                    .arg("--fake-hang")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .expect("spawn grandchild");
                write(rest, &child.id().to_string());
            }
            "env" => {
                let env: serde_json::Map<String, Value> = std::env::vars_os()
                    .map(|(k, v)| {
                        let v = v.to_string_lossy().into_owned();
                        (k.to_string_lossy().into_owned(), Value::String(v))
                    })
                    .collect();
                write(rest, &Value::Object(env).to_string());
            }
            "args" => write(rest, &json!(self.argv).to_string()),
            "when" => {
                let (key, step) = rest.split_once(' ').unwrap_or((rest, ""));
                let header = format!("Task {key}:");
                if self
                    .prompt
                    .lines()
                    .any(|l| l.trim_start().starts_with(&header))
                {
                    return self.step(step.trim());
                }
            }
            "has" => {
                let (word, step) = rest.split_once(' ').unwrap_or((rest, ""));
                if self.prompt.contains(word) {
                    return self.step(step.trim());
                }
            }
            "next" => {
                // `next <dir>`: runs the steps in the directory's first `*.txt`, which no later
                // session runs again, and ends. None left: ends as a failed session.
                let mut files: Vec<PathBuf> = std::fs::read_dir(rest)
                    .into_iter()
                    .flatten()
                    .filter_map(|e| Some(e.ok()?.path()))
                    .filter(|p| p.extension().is_some_and(|x| x == "txt"))
                    .collect();
                files.sort();
                let Some(file) = files.first() else {
                    eprintln!("fake-claude: nothing left in {rest}");
                    return Some(ExitCode::from(4));
                };
                let used = file.with_extension("used");
                let _ = std::fs::rename(file, &used);
                let steps = std::fs::read_to_string(&used).unwrap_or_default();
                for step in steps.lines().filter(|l| !l.trim().is_empty()) {
                    if let Some(code) = self.step(step) {
                        return Some(code);
                    }
                }
                return Some(ExitCode::SUCCESS);
            }
            "prompts" => write(&format!("{rest}/{}.txt", std::process::id()), &self.prompt),
            "stamp" => {
                let ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis());
                if let Some(path) = std::env::var_os("FAKE_CLAUDE_STAMPS") {
                    let line = format!("{ms} {rest} {}", self.prompt.len());
                    append_line(&PathBuf::from(path), &line);
                }
            }
            "edit" => {
                let (path, text) = rest.split_once(' ').unwrap_or((rest, ""));
                if let Some(parent) = std::path::Path::new(path).parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                write(path, &format!("{text}\n"));
                self.commit_paths(&[path]);
            }
            "done" => self.done(None),
            "block" => self.done(Some(rest)),
            "commit" => self.commit(rest),
            "mcp" => self.mcp(rest),
            "stdin" => write(rest, &self.prompt),
            "exit" => return Some(ExitCode::from(rest.parse::<u8>().unwrap_or(0))),
            other => {
                eprintln!("fake-claude: unknown step {other:?}");
                return Some(ExitCode::from(3));
            }
        }
        None
    }

    fn out(&self, v: Value) {
        println!("{v}");
        flush();
    }

    fn result(&self, subtype: &str, is_error: bool, text: &str) {
        self.out(json!({
            "type": "result", "subtype": subtype, "is_error": is_error, "num_turns": 2,
            "session_id": self.session, "result": text, "total_cost_usd": 0.0125,
            "usage": {"input_tokens": 100, "output_tokens": 20},
        }));
    }

    /// One tool call; it takes `wait` ms between its `tool_use` and its `tool_result` (`None`:
    /// it never returns).
    fn tool(&mut self, rest: &str, wait: Option<u64>) {
        let (name, input) = rest.split_once(' ').unwrap_or((rest, "{}"));
        let input: Value = serde_json::from_str(input).unwrap_or_else(|_| json!({}));
        self.tool_seq += 1;
        let id = format!("toolu_fake_{}", self.tool_seq);
        self.out(json!({
            "type": "assistant", "session_id": self.session,
            "message": {"id": format!("msg_tool_{}", self.tool_seq), "role": "assistant",
                "content": [{"type": "tool_use", "id": id, "name": name, "input": input}],
                "usage": {"input_tokens": 10, "output_tokens": 5}},
        }));
        let hook_input = |event: &str| {
            let mut v = json!({
                "session_id": self.session, "transcript_path": "", "cwd": self.cwd,
                "permission_mode": "default", "hook_event_name": event,
                "tool_name": name, "tool_input": input, "tool_use_id": id,
            });
            if event == "PostToolUse" {
                v["tool_response"] = json!({"success": true});
            }
            v
        };
        let denied = self
            .hooks("PreToolUse", name)
            .into_iter()
            .find_map(|cmd| run_hook(&cmd, &hook_input("PreToolUse")));
        if let Some(log) = std::env::var_os("FAKE_CLAUDE_HOOK_LOG") {
            use std::io::Write as _;
            let entry = json!({"tool": name, "input": input, "denied": denied.is_some(),
                "reason": denied});
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(log)
            {
                let _ = writeln!(f, "{entry}");
            }
        }
        match wait {
            Some(0) => {}
            Some(ms) => std::thread::sleep(Duration::from_millis(ms)),
            None => hang(),
        }
        let (is_error, content) = match denied {
            Some(reason) => (true, reason),
            None => {
                for cmd in self.hooks("PostToolUse", name) {
                    let _ = run_hook(&cmd, &hook_input("PostToolUse"));
                }
                (false, "ok".to_owned())
            }
        };
        self.out(json!({
            "type": "user", "session_id": self.session,
            "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": id,
                "is_error": is_error, "content": content}]},
        }));
    }

    /// The commands registered for `event` whose matcher covers `tool`.
    fn hooks(&self, event: &str, tool: &str) -> Vec<String> {
        let Some(groups) = self.settings.pointer(&format!("/hooks/{event}")) else {
            return Vec::new();
        };
        groups
            .as_array()
            .into_iter()
            .flatten()
            .filter(|g| {
                let m = g.get("matcher").and_then(Value::as_str).unwrap_or("");
                m.is_empty() || m == "*" || m.split('|').any(|t| t == tool)
            })
            .flat_map(|g| {
                g.get("hooks")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
            })
            .filter_map(|h| h.get("command").and_then(Value::as_str).map(str::to_owned))
            .collect()
    }
}

/// Runs one hook command (split on whitespace, double quotes grouping; no shell) with `input`
/// on stdin. `Some(reason)` when it denies the tool call.
fn run_hook(cmd: &str, input: &Value) -> Option<String> {
    let argv = split_command(cmd);
    let (prog, args) = argv.split_first()?;
    let mut child = match Command::new(prog)
        .args(args)
        .env(
            "CLAUDE_PROJECT_DIR",
            std::env::current_dir().unwrap_or_default(),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("fake-claude: hook {cmd:?} failed to start: {e}");
            return None;
        }
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input.to_string().as_bytes());
    }
    let out = child.wait_with_output().ok()?;
    if out.status.code() == Some(2) {
        return Some(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    let v: Value = serde_json::from_slice(&out.stdout).ok()?;
    let hso = v.get("hookSpecificOutput")?;
    (hso.get("permissionDecision").and_then(Value::as_str) == Some("deny")).then(|| {
        hso.get("permissionDecisionReason")
            .and_then(Value::as_str)
            .unwrap_or("denied by hook")
            .to_owned()
    })
}

/// Starts one stdio MCP server from its config, asks for its tools and returns their names
/// (`[]` when it cannot be started or answers nothing usable).
fn mcp_tools(server: &Value) -> Vec<String> {
    let Some(prog) = server.get("command").and_then(Value::as_str) else {
        return Vec::new();
    };
    let args: Vec<&str> = server
        .get("args")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut cmd = Command::new(prog);
    cmd.args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for (k, v) in server
        .get("env")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        cmd.env(k, v.as_str().unwrap_or_default());
    }
    let Ok(mut child) = cmd.spawn() else {
        return Vec::new();
    };
    if let Some(mut stdin) = child.stdin.take() {
        let requests = [
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": {"name": "fake-claude", "version": "0"}}}),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        ];
        for r in requests {
            let _ = writeln!(stdin, "{r}");
        }
        // Dropped here: the server stops at the end of stdin.
    }
    let Ok(out) = child.wait_with_output() else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v.get("id") == Some(&json!(2)))
        .flat_map(|v| {
            v.pointer("/result/tools")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        })
        .filter_map(|t| t.get("name").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

fn split_command(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut any = false;
    for c in cmd.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => {
                cur.push(c);
                any = true;
            }
        }
    }
    if any {
        out.push(cur);
    }
    out
}

fn write(path: &str, content: &str) {
    if let Err(e) = std::fs::write(path, content) {
        eprintln!("fake-claude: cannot write {path}: {e}");
    }
}

fn flush() {
    let _ = std::io::stdout().flush();
}

/// `text` with the first `{in:N}` replaced by the Unix time N seconds from now.
fn resets(text: &str) -> String {
    let Some((before, rest)) = text.split_once("{in:") else {
        return text.to_owned();
    };
    let (secs, after) = rest.split_once('}').expect("{in:N}");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("a clock after 1970")
        .as_secs();
    format!(
        "{before}{}{after}",
        now + secs.parse::<u64>().expect("{in:N}")
    )
}
