//! Reading `claude -p --output-format stream-json --verbose`: one JSON event per stdout line.
//! Ported from the TS `claudeStreamParser` (claudeCli.ts) and `Tail` (spawn.ts).
//!
//! [`parse_line`] turns one line into a [`StreamEvent`]; [`StreamEvent::abort`] says when the
//! session must be killed at once (an `apiKeySource` other than `none` would bill an API key).
//! Lines that are not JSON are the CLI's own output (and stderr): [`Stream`] keeps the last
//! [`TAIL_LINES`] of them, each capped at [`LINE_CAP`] chars, for failure details and for
//! plan-limit text the CLI prints outside the stream.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{self, BufRead};
use std::path::PathBuf;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde_json::Value;
use thrust_core::setup::{Settings, model_for_tier};

use super::limits::{self, PlanLimit};

/// Lines of non-JSON output kept per session.
pub const TAIL_LINES: usize = 60;
/// Chars kept of one tail line; longer lines end in `…`.
pub const LINE_CAP: usize = 2000;
/// Chars kept of a failed result's text.
pub const DETAIL_CAP: usize = 500;
/// Chars kept of a failed tool's output.
pub const TOOL_ERROR_TEXT_MAX: usize = 2000;
/// Chars kept of assistant text, a result's text, and a serialized tool input; a session's
/// stream can carry whole files, and the runner holds these per worker.
pub const TEXT_CAP: usize = 64 * 1024;
/// Chars kept of a tool result's one-line summary.
pub const SUMMARY_CAP: usize = 120;
/// Bytes read of one stdout line; the rest of a longer line is drained, never buffered.
pub const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    /// `system/init`: the first line of a session.
    Init {
        session_id: Option<String>,
        model: Option<String>,
        api_key_source: Option<String>,
    },
    /// An assistant message's text and tool calls, in order.
    Assistant(Vec<Block>),
    /// Tool results the CLI fed back (a `user` message).
    ToolResults(Vec<ToolResult>),
    /// A rejected `rate_limit_event`.
    PlanLimit(PlanLimit),
    /// The final `result` line.
    Result {
        session_id: Option<String>,
        num_turns: u64,
        text: String,
        outcome: Outcome,
        /// `total_cost_usd`, when the CLI reports it.
        cost_usd: Option<f64>,
        /// The session's token totals from the `result` line's `usage`.
        usage: Option<Usage>,
    },
}

/// Token counts of one message (or of a whole session, on the `result` line).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_creation: u64,
}

impl Usage {
    /// Prompt-side tokens: fresh input plus both cache kinds.
    pub fn tokens_in(&self) -> u64 {
        self.input
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_creation)
    }

    fn from_json(v: &Value) -> Option<Usage> {
        let n = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
        v.is_object().then(|| Usage {
            input: n("input_tokens"),
            output: n("output_tokens"),
            cache_read: n("cache_read_input_tokens"),
            cache_creation: n("cache_creation_input_tokens"),
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Text(String),
    ToolUse {
        id: Option<String>,
        name: String,
        input: Value,
    },
    /// The message's `usage`, last in the assistant's blocks and only when the line has one.
    /// The CLI repeats one message id (and its usage) on each of the message's content lines, so
    /// a sum must keep one usage per `id`.
    Usage {
        id: Option<String>,
        usage: Usage,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolResult {
    pub id: Option<String>,
    pub is_error: bool,
    /// From a failed Bash result's leading `Exit code N`; a denial has none.
    pub exit_code: Option<i64>,
    pub error_text: Option<String>,
    /// A successful result's last non-empty output line, at most [`SUMMARY_CAP`] chars.
    pub summary: Option<String>,
}

/// How a `result` line ended the session.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Done,
    PlanLimit(PlanLimit),
    Failed { code: FailCode, detail: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailCode {
    /// `result` subtype `error_max_turns`: the turn cap ran out.
    MaxTurns,
    CliError,
}

impl FailCode {
    pub fn as_str(self) -> &'static str {
        match self {
            FailCode::MaxTurns => "MAX_TURNS",
            FailCode::CliError => "CLI_ERROR",
        }
    }
}

/// Why a session must be killed now, before its next line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Abort {
    pub code: &'static str,
    pub detail: String,
}

/// The abort code for a session that would bill an API key.
pub const API_KEY_BILLING: &str = "API_KEY_BILLING";

impl StreamEvent {
    /// `Some` when the session must be killed: its init reports an `apiKeySource` other than
    /// `none`, so it would bill an API key instead of the user's plan. An init without the
    /// field (older CLIs) passes, as in TS; `strip_billing_env` is the first line of defence.
    pub fn abort(&self) -> Option<Abort> {
        match self {
            StreamEvent::Init {
                api_key_source: Some(source),
                ..
            } if source != "none" => Some(Abort {
                code: API_KEY_BILLING,
                detail: format!(
                    "claude would bill an API key (apiKeySource={source}); subscription runs must use the user's login"
                ),
            }),
            _ => None,
        }
    }
}

/// Parses one stdout line at the current time. `None` for non-JSON lines and for events the
/// runner does not use; [`Stream`] keeps the former in its tail.
pub fn parse_line(line: &str) -> Option<StreamEvent> {
    parse_line_at(line, crate::clock::Clock::now(), &TimeZone::system())
}

/// [`parse_line`] with an explicit clock, for plan-limit reset times in result text.
pub fn parse_line_at(line: &str, now: Timestamp, tz: &TimeZone) -> Option<StreamEvent> {
    event(&json_line(line)?, now, tz)
}

/// The abort for a `system/init` line that reports API-key billing, checked where the line is
/// read so the kill does not wait for the runner's loop. Other lines cost a substring scan.
pub fn line_abort(line: &str) -> Option<Abort> {
    if !line.contains("init") {
        return None;
    }
    let v = json_line(line)?;
    let init = v.get("type").and_then(Value::as_str) == Some("system")
        && v.get("subtype").and_then(Value::as_str) == Some("init");
    if !init {
        return None;
    }
    event(&v, Timestamp::UNIX_EPOCH, &TimeZone::UTC)?.abort()
}

/// The plan window a `rate_limit_event` line reports ([`limits::plan_window`]), whatever its
/// status: every such line is read, not only a rejection. Other lines cost a substring scan.
pub fn line_plan_window(line: &str) -> Option<limits::PlanWindow> {
    if !line.contains("rate_limit") {
        return None;
    }
    limits::plan_window(&json_line(line)?)
}

/// The line as a JSON object, or `None` for the CLI's own (non-JSON) output.
fn json_line(line: &str) -> Option<Value> {
    let line = line.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    if !line.starts_with('{') {
        return None;
    }
    serde_json::from_str::<Value>(line)
        .ok()
        .filter(Value::is_object)
}

/// A tool input as JSON, or its serialization cut to [`TEXT_CAP`] chars when longer.
fn capped_input(input: Option<&Value>) -> Value {
    let Some(v) = input else {
        return Value::Null;
    };
    let text = v.to_string();
    if text.chars().nth(TEXT_CAP).is_some() {
        Value::String(cap(&text, TEXT_CAP))
    } else {
        v.clone()
    }
}

fn str_of(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn event(ev: &Value, now: Timestamp, tz: &TimeZone) -> Option<StreamEvent> {
    if let Some(limit) = limits::detect_event(ev) {
        return Some(StreamEvent::PlanLimit(limit));
    }
    let ty = ev.get("type").and_then(Value::as_str)?;
    let subtype = ev.get("subtype").and_then(Value::as_str);
    match (ty, subtype) {
        ("system", Some("init")) => Some(StreamEvent::Init {
            session_id: str_of(ev, "session_id"),
            model: str_of(ev, "model"),
            // Present but not a string (null, a number, an object) is kept as its JSON text so
            // `abort` fails closed on it; only a missing field reads as `None`.
            api_key_source: ev.get("apiKeySource").map(|v| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            }),
        }),
        ("assistant", _) => {
            let mut blocks: Vec<Block> = content(ev)
                .filter_map(|b| match b.get("type").and_then(Value::as_str) {
                    Some("text") => str_of(b, "text").map(|t| Block::Text(cap(&t, TEXT_CAP))),
                    Some("tool_use") => Some(Block::ToolUse {
                        id: str_of(b, "id"),
                        name: str_of(b, "name")?,
                        input: capped_input(b.get("input")),
                    }),
                    _ => None,
                })
                .collect();
            if let Some(usage) = ev.pointer("/message/usage").and_then(Usage::from_json) {
                blocks.push(Block::Usage {
                    id: ev
                        .pointer("/message/id")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    usage,
                });
            }
            Some(StreamEvent::Assistant(blocks))
        }
        ("user", _) => Some(StreamEvent::ToolResults(
            content(ev)
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
                .map(tool_result)
                .collect(),
        )),
        ("result", _) => Some(result(ev, subtype, now, tz)),
        _ => None,
    }
}

fn content(ev: &Value) -> impl Iterator<Item = &Value> {
    ev.pointer("/message/content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

/// A tool result's text: a string, or the text parts of a content array.
fn result_text(b: &Value) -> String {
    match b.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn tool_result(b: &Value) -> ToolResult {
    let id = str_of(b, "tool_use_id");
    if b.get("is_error").and_then(Value::as_bool) != Some(true) {
        let text = result_text(b);
        let summary = text
            .lines()
            .rev()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(|l| clip(l, SUMMARY_CAP));
        return ToolResult {
            id,
            is_error: false,
            exit_code: None,
            error_text: None,
            summary,
        };
    }
    let text = result_text(b);
    // Claude's Bash tool starts a failed result with `Exit code N`; a denial has no such line.
    let exit_code = text.strip_prefix("Exit code ").and_then(|rest| {
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        let boundary = rest[digits.len()..]
            .chars()
            .next()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        if boundary { digits.parse().ok() } else { None }
    });
    ToolResult {
        id,
        is_error: true,
        exit_code,
        error_text: (!text.is_empty()).then(|| cap(&text, TOOL_ERROR_TEXT_MAX)),
        summary: None,
    }
}

fn result(ev: &Value, subtype: Option<&str>, now: Timestamp, tz: &TimeZone) -> StreamEvent {
    let text = cap(&str_of(ev, "result").unwrap_or_default(), TEXT_CAP);
    let is_error = ev.get("is_error").and_then(Value::as_bool) == Some(true)
        || subtype.is_some_and(|s| s != "success");
    let outcome = if !is_error {
        Outcome::Done
    } else if let Some(limit) = matches!(subtype, None | Some("success"))
        .then(|| limits::detect_at(&text, now, tz))
        .flatten()
    {
        // The CLI reports API-level errors (limits among them) as an error result with subtype
        // "success"; other error subtypes carry the agent's own text.
        Outcome::PlanLimit(limit)
    } else {
        let code = if subtype == Some("error_max_turns") {
            FailCode::MaxTurns
        } else {
            FailCode::CliError
        };
        let detail = if text.is_empty() {
            subtype.unwrap_or("error").to_owned()
        } else {
            text.clone()
        };
        Outcome::Failed {
            code,
            detail: detail.chars().take(DETAIL_CAP).collect(),
        }
    };
    StreamEvent::Result {
        session_id: str_of(ev, "session_id"),
        num_turns: ev.get("num_turns").and_then(Value::as_u64).unwrap_or(0),
        text,
        outcome,
        cost_usd: ev.get("total_cost_usd").and_then(Value::as_f64),
        usage: ev.get("usage").and_then(Usage::from_json),
    }
}

/// At most `max` chars; a longer string is cut and ends in `…`.
fn cap(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_owned(),
    }
}

/// At most `max` chars in all: a longer string is cut and its last char becomes `…`.
pub fn clip(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some(_) if max > 0 => {
            let end = s.char_indices().nth(max - 1).map_or(s.len(), |(i, _)| i);
            format!("{}…", &s[..end])
        }
        Some(_) => String::new(),
        None => s.to_owned(),
    }
}

/// One stdout line from [`read_line_capped`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadLine {
    /// The line without its `\n` / `\r\n`, lossily decoded, at most the cap in bytes.
    pub text: String,
    /// The line was longer than the cap; the rest was read and dropped.
    pub truncated: bool,
}

/// Reads one line, keeping at most `max` bytes of it and draining the rest, so a session that
/// prints a huge line cannot grow the runner's memory. `None` at end of input.
pub fn read_line_capped<R: BufRead>(r: &mut R, max: usize) -> io::Result<Option<ReadLine>> {
    let mut kept = Vec::new();
    let mut truncated = false;
    let mut any = false;
    loop {
        let buf = match r.fill_buf() {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if buf.is_empty() {
            break;
        }
        any = true;
        let (chunk, done) = match buf.iter().position(|&b| b == b'\n') {
            Some(i) => (&buf[..i], Some(i + 1)),
            None => (buf, None),
        };
        let room = max.saturating_sub(kept.len());
        if chunk.len() > room {
            truncated = true;
        }
        kept.extend_from_slice(&chunk[..chunk.len().min(room)]);
        let used = done.unwrap_or(buf.len());
        r.consume(used);
        if done.is_some() {
            break;
        }
    }
    if !any {
        return Ok(None);
    }
    if !truncated && kept.last() == Some(&b'\r') {
        kept.pop();
    }
    Ok(Some(ReadLine {
        text: String::from_utf8_lossy(&kept).into_owned(),
        truncated,
    }))
}

/// The last [`TAIL_LINES`] lines, each capped at [`LINE_CAP`] chars.
#[derive(Debug, Default, Clone)]
pub struct Tail {
    lines: VecDeque<String>,
}

impl Tail {
    pub fn push(&mut self, line: &str) {
        if self.lines.len() == TAIL_LINES {
            self.lines.pop_front();
        }
        self.lines.push_back(cap(line, LINE_CAP));
    }

    pub fn lines(&self) -> impl Iterator<Item = &str> {
        self.lines.iter().map(String::as_str)
    }

    pub fn text(&self) -> String {
        self.lines
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// One session's stdout and stderr: events out, the CLI's own output into the tail.
#[derive(Debug, Default, Clone)]
pub struct Stream {
    pub tail: Tail,
}

impl Stream {
    pub fn stdout_line(&mut self, line: &str) -> Option<StreamEvent> {
        self.stdout_line_at(line, crate::clock::Clock::now(), &TimeZone::system())
    }

    pub fn stdout_line_at(
        &mut self,
        line: &str,
        now: Timestamp,
        tz: &TimeZone,
    ) -> Option<StreamEvent> {
        match json_line(line) {
            Some(v) => event(&v, now, tz),
            None => {
                self.tail.push(line);
                None
            }
        }
    }

    /// A line from [`read_line_capped`]: a truncated line is never parsed (its JSON is cut), it
    /// goes to the tail as the CLI's own output.
    pub fn stdout_read_line(
        &mut self,
        line: &ReadLine,
        now: Timestamp,
        tz: &TimeZone,
    ) -> Option<StreamEvent> {
        if line.truncated {
            self.tail.push(&line.text);
            return None;
        }
        self.stdout_line_at(&line.text, now, tz)
    }

    pub fn stderr_line(&mut self, line: &str) {
        self.tail.push(&format!("[stderr] {line}"));
    }

    /// A plan limit in what the CLI printed itself (never the JSON stream, whose tool output
    /// may mention "usage limit reached"). Consult it only when the session did not succeed.
    pub fn tail_plan_limit(&self, now: Timestamp, tz: &TimeZone) -> Option<PlanLimit> {
        limits::detect_at(&self.tail.text(), now, tz)
    }
}

/// The effort levels a plan may set (thrust-core's plan check allows exactly these).
pub const EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
/// Chars allowed in an agent or skill name.
pub const NAME_MAX: usize = 64;
/// Skills read from one plan; the plan check allows no more.
pub const SKILLS_MAX: usize = 20;

/// The built-in tools every headless worker gets with `--tools`: a shell, files and search. Git
/// Bash is the shell on Windows too (the hooks already need it), so no PowerShell tool, whose
/// definition alone is about 4k prompt tokens.
pub const WORKER_TOOLS: &[&str] = &["Bash", "Read", "Edit", "Write", "Glob", "Grep"];

/// Tools a worker gets only when its task needs them, since each adds to every turn's prompt:
/// `Skill` (with its listing) when the repo has skills, `Agent` when the plan lists subagents.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExtraTools {
    pub skill: bool,
    pub agent: bool,
}

/// What the installed `claude` lists in its `--help`: a plan's per-task options are passed only
/// as flags it lists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CliSupport {
    flags: Vec<String>,
    /// The levels `--effort`'s description lists, when it lists them.
    effort_levels: Option<Vec<String>>,
    /// Why `--help` could not be read; nothing is then passed.
    error: Option<String>,
}

impl CliSupport {
    pub fn from_help(help: &str) -> CliSupport {
        let lines: Vec<&str> = help.lines().collect();
        let mut flags = Vec::new();
        let mut effort_levels = None;
        for (i, line) in lines.iter().enumerate() {
            let names = option_names(line);
            if names.iter().any(|n| n == "--effort") {
                // The description wraps onto the lines up to the next option.
                let mut desc = (*line).to_owned();
                for l in &lines[i + 1..] {
                    if l.trim().is_empty() || !option_names(l).is_empty() {
                        break;
                    }
                    desc.push(' ');
                    desc.push_str(l.trim());
                }
                effort_levels = listed_values(&desc);
            }
            flags.extend(names);
        }
        CliSupport {
            flags,
            effort_levels,
            error: None,
        }
    }

    /// `--help` could not be read (`why`): no option is passed.
    pub fn unreadable(why: impl Into<String>) -> CliSupport {
        CliSupport {
            error: Some(why.into()),
            ..CliSupport::default()
        }
    }

    pub fn has(&self, flag: &str) -> bool {
        self.flags.iter().any(|f| f == flag)
    }

    /// The flags that start a headless worker with the repo's setup and thrust's own, not the
    /// person's: no other MCP server, no user settings (their plugins, hooks and CLAUDE.md), the
    /// per-machine prompt sections out of the cached system prompt (each worktree has its own
    /// cwd), and only the built-in tools a worker uses. Each one only when `--help` lists it.
    /// Together they cut a session's fixed prompt by about half, which every turn re-reads.
    pub fn isolation_args(&self, extra: ExtraTools) -> Vec<String> {
        let mut args = Vec::new();
        if self.error.is_some() {
            return args;
        }
        if self.has("--strict-mcp-config") {
            args.push("--strict-mcp-config".to_owned());
        }
        if self.has("--setting-sources") {
            args.extend(["--setting-sources".to_owned(), "project,local".to_owned()]);
        }
        if self.has("--exclude-dynamic-system-prompt-sections") {
            args.push("--exclude-dynamic-system-prompt-sections".to_owned());
        }
        if self.has("--tools") {
            let mut tools = WORKER_TOOLS.to_vec();
            if extra.skill {
                tools.push("Skill");
            }
            if extra.agent {
                tools.push("Agent");
            }
            args.extend(["--tools".to_owned(), tools.join(",")]);
        }
        args
    }

    /// The flags that shape a worker beyond isolation ([`Launch`]): the thrust-board plugin,
    /// no web tools, the tier's model and its fallback, and the read-only searcher subagent.
    /// Each one only when `--help` lists it (either spelling of a camelCase flag); the same
    /// argv starts and resumes a session.
    pub fn launch_args(&self, launch: &Launch) -> Vec<OsString> {
        let mut args: Vec<OsString> = Vec::new();
        if self.error.is_some() {
            return args;
        }
        if let Some(dir) = &launch.plugin_dir
            && self.has("--plugin-dir")
        {
            args.extend(["--plugin-dir".into(), dir.clone().into_os_string()]);
        }
        if let Some(flag) = self.spelled(&["--disallowedTools", "--disallowed-tools"]) {
            args.extend([flag.into(), DISALLOWED_TOOLS.join(",").into()]);
        }
        if let Some(model) = &launch.model
            && self.has("--model")
        {
            args.extend(["--model".into(), model.into()]);
            if let Some(fallback) = &launch.fallback_model
                && let Some(flag) = self.spelled(&["--fallback-model", "--fallbackModel"])
            {
                args.extend([flag.into(), fallback.into()]);
            }
        }
        if let Some(agents) = &launch.agents
            && self.has("--agents")
        {
            args.extend(["--agents".into(), agents.into()]);
        }
        args
    }

    /// The first of `names` that `--help` lists.
    fn spelled(&self, names: &[&'static str]) -> Option<&'static str> {
        names.iter().copied().find(|n| self.has(n))
    }

    /// Why an option that needs `flag` is skipped, or `None` when the flag is listed.
    fn missing(&self, flag: &str) -> Option<String> {
        match &self.error {
            Some(e) => Some(format!("could not read `claude --help` ({e})")),
            None if !self.has(flag) => Some(format!("the installed claude has no {flag} flag")),
            None => None,
        }
    }
}

/// The option names an option line of `--help` starts with: `  -c, --continue  Continue…`
/// gives `-c` and `--continue`. Wrapped description lines give none.
fn option_names(line: &str) -> Vec<String> {
    let t = line.trim_start();
    if !t.starts_with('-') {
        return Vec::new();
    }
    t.split_whitespace()
        .map(|w| w.trim_end_matches(','))
        .map_while(|w| {
            let body = w.strip_prefix("--").or_else(|| w.strip_prefix('-'))?;
            let ok = body
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric())
                && body.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
            ok.then(|| w.to_owned())
        })
        .collect()
}

/// The words of a description's last parenthesized list: `(low, medium, high)` or
/// `(choices: "a", "b")`. `None` when it has no such list.
fn listed_values(desc: &str) -> Option<Vec<String>> {
    let open = desc.rfind('(')?;
    let inner = &desc[open + 1..];
    let inner = &inner[..inner.find(')')?];
    let inner = inner.trim().strip_prefix("choices:").unwrap_or(inner);
    let words: Vec<String> = inner
        .split(',')
        .map(|w| w.trim().trim_matches('"').to_owned())
        .collect();
    words
        .iter()
        .all(|w| !w.is_empty() && w.chars().all(|c| c.is_ascii_alphanumeric()))
        .then_some(words)
}

/// A per-task option the session starts without, and why. Names the option, never the plan's
/// value (plan text is untrusted), except an effort level, which is one of [`EFFORT_LEVELS`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OptionWarning {
    /// `effort`, `agent` or `skills`.
    pub option: &'static str,
    pub detail: String,
}

impl std::fmt::Display for OptionWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "task option {} skipped: {}", self.option, self.detail)
    }
}

/// The plan's per-task options for the headless session: `effort`, `agent` and `skills` (see
/// `thrust_core::plan::EXTRA_FIELDS`), validated.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskOptions {
    pub effort: Option<String>,
    pub agent: Option<String>,
    pub skills: Vec<String>,
}

/// An agent or skill name safe to pass as one argv element: 1..=[`NAME_MAX`] chars of
/// `[A-Za-z0-9._:-]`, starting with a letter or digit (so never read as a flag).
pub fn safe_name(s: &str) -> bool {
    s.len() <= NAME_MAX
        && s.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-'))
}

impl TaskOptions {
    /// Reads the options from a plan's extra fields. An absent, null or empty field is unset;
    /// a value that does not validate is dropped with a warning.
    pub fn from_plan(extra: &serde_json::Map<String, Value>) -> (TaskOptions, Vec<OptionWarning>) {
        let mut opts = TaskOptions::default();
        let mut warnings = Vec::new();
        let mut warn = |option, detail: &str| {
            warnings.push(OptionWarning {
                option,
                detail: detail.to_owned(),
            })
        };
        match extra.get("effort") {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) if s.is_empty() => {}
            Some(Value::String(s)) if EFFORT_LEVELS.contains(&s.as_str()) => {
                opts.effort = Some(s.clone())
            }
            Some(_) => warn(
                "effort",
                "the plan's value is not one of low, medium, high, xhigh, max",
            ),
        }
        match extra.get("agent") {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) if s.is_empty() => {}
            Some(Value::String(s)) if safe_name(s) => opts.agent = Some(s.clone()),
            Some(_) => warn("agent", "the plan's value is not a valid agent name"),
        }
        match extra.get("skills") {
            None | Some(Value::Null) => {}
            Some(Value::Array(list)) => {
                let names: Vec<&str> = list.iter().filter_map(Value::as_str).collect();
                let bad = list.len() - names.iter().filter(|n| safe_name(n)).count();
                opts.skills = names
                    .into_iter()
                    .filter(|n| safe_name(n))
                    .take(SKILLS_MAX)
                    .map(str::to_owned)
                    .collect();
                if bad > 0 {
                    warn(
                        "skills",
                        &format!("{bad} of the plan's names are not valid skill names"),
                    );
                }
            }
            Some(_) => warn("skills", "the plan's value is not a list of names"),
        }
        (opts, warnings)
    }

    pub fn is_empty(&self) -> bool {
        self.effort.is_none() && self.agent.is_none() && self.skills.is_empty()
    }

    /// The argv for each option `support` lists, and a warning for each one it does not.
    pub fn args(&self, support: &CliSupport) -> (Vec<String>, Vec<OptionWarning>) {
        let mut args = Vec::new();
        let mut warnings = Vec::new();
        if let Some(agent) = &self.agent {
            match support.missing("--agent") {
                Some(detail) => warnings.push(OptionWarning {
                    option: "agent",
                    detail,
                }),
                None => args.extend(["--agent".to_owned(), agent.clone()]),
            }
        }
        if let Some(level) = &self.effort {
            let detail = support.missing("--effort").or_else(|| {
                support
                    .effort_levels
                    .as_ref()
                    .filter(|l| !l.contains(level))
                    .map(|_| format!("the installed claude's --effort does not take {level}"))
            });
            match detail {
                Some(detail) => warnings.push(OptionWarning {
                    option: "effort",
                    detail,
                }),
                None => args.extend(["--effort".to_owned(), level.clone()]),
            }
        }
        if !self.skills.is_empty() {
            // `claude --help` has no flag that loads skills, and no settings key does either.
            warnings.push(OptionWarning {
                option: "skills",
                detail: "claude has no flag that loads skills".to_owned(),
            });
        }
        (args, warnings)
    }
}

/// Tools no headless worker gets: a worker has no network (`--tools` already leaves them out;
/// this also covers a plugin or settings that would add them back).
pub const DISALLOWED_TOOLS: &[&str] = &["WebFetch", "WebSearch"];

/// The plan's tiers, cheapest first (thrust-core's plan check allows exactly these). A tier's
/// fallback model is the next tier up's.
pub const TIER_ORDER: [&str; 4] = ["local", "cheap", "standard", "frontier"];

/// Chars allowed in a model id from the settings.
pub const MODEL_MAX: usize = 128;

/// The read-only searcher subagent a worker may dispatch, as the plugin ships it.
pub const SEARCHER_MD: &str = include_str!("../../../../plugins/thrust-board/agents/searcher.md");

/// What [`CliSupport::launch_args`] passes beyond isolation: the same for a session's start
/// and every resume of it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Launch {
    /// The thrust-board plugin's directory, for `--plugin-dir`.
    pub plugin_dir: Option<PathBuf>,
    /// The task tier's model, for `--model`.
    pub model: Option<String>,
    /// The next tier up's model, for `--fallback-model` (only with `model`).
    pub fallback_model: Option<String>,
    /// The `--agents` JSON ([`searcher_agents`]).
    pub agents: Option<String>,
}

impl Launch {
    /// A warning when the tier names a model the installed claude cannot take.
    pub fn warnings(&self, support: &CliSupport) -> Vec<OptionWarning> {
        let mut out = Vec::new();
        if self.model.is_some()
            && let Some(detail) = support.missing("--model")
        {
            out.push(OptionWarning {
                option: "model",
                detail,
            });
        }
        out
    }
}

/// A model id safe to pass as one argv element: 1..=[`MODEL_MAX`] chars of
/// `[A-Za-z0-9._:/@\[\]-]`, starting with a letter or digit.
pub fn safe_model(s: &str) -> bool {
    s.len() <= MODEL_MAX
        && s.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && s.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-' | '/' | '@' | '[' | ']')
        })
}

/// The tier's model and its fallback, one tier up (the first higher tier whose model differs),
/// from the settings' `tiers`. No fallback without a model; a value that is not a
/// [`safe_model`] is treated as unset.
pub fn tier_models(settings: &Settings, tier: &str) -> (Option<String>, Option<String>) {
    let model_of = |t: &str| {
        model_for_tier(settings, t)
            .map(|m| m.model.trim().to_owned())
            .filter(|m| safe_model(m))
    };
    let Some(model) = model_of(tier) else {
        return (None, None);
    };
    let fallback = TIER_ORDER.iter().position(|t| *t == tier).and_then(|i| {
        TIER_ORDER[i + 1..]
            .iter()
            .find_map(|t| model_of(t).filter(|m| *m != model))
    });
    (Some(model), fallback)
}

/// The `--agents` JSON that defines the searcher from [`SEARCHER_MD`]'s frontmatter (`name`,
/// `description`, `tools`, `model`, `effort`, `maxTurns`) and body (its prompt).
pub fn searcher_agents() -> String {
    let (front, body) = split_frontmatter(SEARCHER_MD);
    let field = |k: &str| {
        front.lines().find_map(|l| {
            let (key, v) = l.split_once(':')?;
            (key.trim() == k).then(|| v.trim().to_owned())
        })
    };
    let name = field("name").unwrap_or_else(|| "searcher".to_owned());
    let tools: Vec<String> = field("tools")
        .unwrap_or_default()
        .split(',')
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
        .collect();
    let mut def = serde_json::Map::new();
    def.insert(
        "description".into(),
        Value::String(field("description").unwrap_or_default()),
    );
    def.insert("prompt".into(), Value::String(body.trim().to_owned()));
    def.insert("tools".into(), serde_json::json!(tools));
    if let Some(m) = field("model") {
        def.insert("model".into(), Value::String(m));
    }
    if let Some(e) = field("effort") {
        def.insert("effort".into(), Value::String(e));
    }
    if let Some(n) = field("maxTurns").and_then(|n| n.parse::<u64>().ok()) {
        def.insert("maxTurns".into(), Value::from(n));
    }
    let mut agents = serde_json::Map::new();
    agents.insert(name, Value::Object(def));
    Value::Object(agents).to_string()
}

/// A markdown file's `---` frontmatter and the body after it; no frontmatter gives `("", md)`.
fn split_frontmatter(md: &str) -> (&str, &str) {
    let md = md.strip_prefix('\u{feff}').unwrap_or(md);
    let Some(rest) = md
        .strip_prefix("---\n")
        .or_else(|| md.strip_prefix("---\r\n"))
    else {
        return ("", md);
    };
    match rest.find("\n---") {
        Some(i) => {
            let after = &rest[i + 4..];
            let body = after.split_once('\n').map_or("", |(_, b)| b);
            (&rest[..i], body)
        }
        None => ("", md),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::limits::LimitScope;
    use serde_json::json;

    fn now() -> Timestamp {
        "2026-11-05T12:00:00Z".parse().unwrap()
    }

    fn parse(v: Value) -> Option<StreamEvent> {
        parse_line_at(&v.to_string(), now(), &TimeZone::UTC)
    }

    fn init(source: Option<&str>) -> StreamEvent {
        let mut v = json!({"type": "system", "subtype": "init", "session_id": "s1",
            "model": "claude-x", "cwd": "/w"});
        if let Some(s) = source {
            v["apiKeySource"] = json!(s);
        }
        parse(v).unwrap()
    }

    fn outcome(v: Value) -> Outcome {
        match parse(v) {
            Some(StreamEvent::Result { outcome, .. }) => outcome,
            other => panic!("not a result: {other:?}"),
        }
    }

    #[test]
    fn assistant_lines_carry_message_id_and_usage() {
        let ev = parse(json!({"type": "assistant", "message": {"id": "msg_1",
            "content": [{"type": "text", "text": "hi"}],
            "usage": {"input_tokens": 3, "output_tokens": 7,
                      "cache_read_input_tokens": 100, "cache_creation_input_tokens": 5}}}))
        .unwrap();
        let usage = Usage {
            input: 3,
            output: 7,
            cache_read: 100,
            cache_creation: 5,
        };
        assert_eq!(usage.tokens_in(), 108);
        assert_eq!(
            ev,
            StreamEvent::Assistant(vec![
                Block::Text("hi".into()),
                Block::Usage {
                    id: Some("msg_1".into()),
                    usage
                }
            ])
        );
        // No usage on the line: no usage block.
        let plain = parse(json!({"type": "assistant", "message": {"content": []}})).unwrap();
        assert_eq!(plain, StreamEvent::Assistant(vec![]));
    }

    #[test]
    fn result_line_carries_cost_and_usage_totals() {
        let ev = parse(
            json!({"type": "result", "subtype": "success", "result": "ok",
            "total_cost_usd": 0.0425, "usage": {"input_tokens": 10, "output_tokens": 20,
            "cache_read_input_tokens": 30}}),
        )
        .unwrap();
        match ev {
            StreamEvent::Result {
                cost_usd, usage, ..
            } => {
                assert_eq!(cost_usd, Some(0.0425));
                let u = usage.unwrap();
                assert_eq!(
                    (u.input, u.output, u.cache_read, u.cache_creation),
                    (10, 20, 30, 0)
                );
            }
            other => panic!("{other:?}"),
        }
        match parse(json!({"type": "result", "subtype": "success", "result": ""})).unwrap() {
            StreamEvent::Result {
                cost_usd, usage, ..
            } => assert_eq!((cost_usd, usage), (None, None)),
            other => panic!("{other:?}"),
        }
    }

    /// A capture of a real `claude -p --output-format stream-json --verbose` run (Claude Code
    /// 2.1.351): the parser's synthetic lines elsewhere do not prove the real shape is counted.
    const REAL_STREAM: &str = include_str!("../../tests/fixtures/claude-stream-2.1.351.jsonl");

    #[test]
    fn a_real_cli_stream_is_counted() {
        let events: Vec<Option<StreamEvent>> = REAL_STREAM
            .lines()
            .map(|l| parse_line_at(l, now(), &TimeZone::UTC))
            .collect();
        assert_eq!(events.len(), 3);
        // assistant: its text and usage (2 fresh + 22434 cache written + 19939 cache read in).
        let usage = Usage {
            input: 2,
            output: 4,
            cache_read: 19939,
            cache_creation: 22434,
        };
        assert_eq!(usage.tokens_in(), 42375);
        assert_eq!(
            events[0],
            Some(StreamEvent::Assistant(vec![
                Block::Text("ok".into()),
                Block::Usage {
                    id: Some("msg_011Ci6jbXQV6jCHPXXX86rzA".into()),
                    usage
                }
            ]))
        );
        // An allowed rate-limit event is neither a limit nor activity, but its plan window is
        // read: the seven-day window, the fuller one.
        assert_eq!(events[1], None);
        let window = REAL_STREAM.lines().find_map(line_plan_window).unwrap();
        assert_eq!(window.utilization, 0.57);
        assert_eq!(
            window.resets_at,
            Some(Timestamp::from_second(1_797_872_400).unwrap())
        );
        assert_eq!(line_plan_window("rate_limit in plain text"), None);
        match events[2].as_ref().unwrap() {
            StreamEvent::Result {
                outcome,
                cost_usd,
                usage: total,
                num_turns,
                text,
                ..
            } => {
                assert_eq!(*outcome, Outcome::Done);
                // (serde_json's fast float parse may differ from the literal in the last digit.)
                assert!((cost_usd.unwrap() - 0.1835478).abs() < 1e-9, "{cost_usd:?}");
                assert_eq!(*total, Some(usage));
                assert_eq!((*num_turns, text.as_str()), (1, "ok"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_real_clis_other_system_events_are_ignored() {
        for sub in [
            "hook_started",
            "hook_response",
            "hook_progress",
            "status",
            "task_started",
        ] {
            let v = json!({"type": "system", "subtype": sub, "hook_name": "PreToolUse",
                "output": "text that is not the agent's", "session_id": "s"});
            assert_eq!(parse(v), None, "{sub}");
        }
        // A real init carries many more fields than the parser reads.
        let init = parse(
            json!({"type": "system", "subtype": "init", "session_id": "s",
            "model": "claude-opus-5-5", "apiKeySource": "none", "tools": ["Bash"],
            "mcp_servers": [], "permissionMode": "default", "slash_commands": []}),
        )
        .unwrap();
        assert!(matches!(init, StreamEvent::Init { .. }));
    }

    #[test]
    fn successful_tool_results_keep_their_last_nonblank_line() {
        let ev = parse(json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "a", "content": "running\n23/24 passed\n\n"},
            {"type": "tool_result", "tool_use_id": "b",
             "content": [{"type": "text", "text": "x".repeat(300)}]},
            {"type": "tool_result", "tool_use_id": "c", "is_error": true,
             "content": "Exit code 2\nboom"}]}}))
        .unwrap();
        let StreamEvent::ToolResults(rs) = ev else {
            panic!("not tool results")
        };
        assert_eq!(rs[0].summary.as_deref(), Some("23/24 passed"));
        let long = rs[1].summary.as_deref().unwrap();
        assert_eq!(long.chars().count(), SUMMARY_CAP);
        assert!(long.ends_with('…'));
        assert_eq!(rs[2].summary, None);
        assert_eq!(rs[2].exit_code, Some(2));
    }

    #[test]
    fn clip_bounds_by_chars() {
        assert_eq!(clip("abc", 3), "abc");
        assert_eq!(clip("abcd", 3), "ab…");
        assert_eq!(clip("ééééé", 3), "éé…");
        assert_eq!(clip("abc", 0), "");
    }

    #[test]
    fn init_with_an_api_key_source_aborts_the_session() {
        let ok = init(Some("none"));
        assert_eq!(
            ok,
            StreamEvent::Init {
                session_id: Some("s1".into()),
                model: Some("claude-x".into()),
                api_key_source: Some("none".into()),
            }
        );
        assert_eq!(ok.abort(), None);
        for source in ["ANTHROPIC_API_KEY", "apiKeyHelper", "/login managed key"] {
            let a = init(Some(source)).abort().expect(source);
            assert_eq!(a.code, API_KEY_BILLING);
            assert!(a.detail.contains(source), "{}", a.detail);
        }
        assert_eq!(init(None).abort(), None, "older CLIs omit the field");
        assert_eq!(StreamEvent::Assistant(vec![]).abort(), None);
    }

    #[test]
    fn result_subtypes_map_to_outcomes() {
        let r = parse(
            json!({"type": "result", "subtype": "success", "is_error": false,
            "num_turns": 3, "session_id": "s1", "result": "all done"}),
        );
        assert_eq!(
            r,
            Some(StreamEvent::Result {
                session_id: Some("s1".into()),
                num_turns: 3,
                text: "all done".into(),
                outcome: Outcome::Done,
                cost_usd: None,
                usage: None,
            })
        );
        assert_eq!(
            outcome(
                json!({"type": "result", "subtype": "error_max_turns", "is_error": true,
                "num_turns": 30})
            ),
            Outcome::Failed {
                code: FailCode::MaxTurns,
                detail: "error_max_turns".into()
            }
        );
        // Other error subtypes carry the agent's own text, never read as a limit.
        assert_eq!(
            outcome(
                json!({"type": "result", "subtype": "error_during_execution",
                "result": "usage limit reached"})
            ),
            Outcome::Failed {
                code: FailCode::CliError,
                detail: "usage limit reached".into()
            }
        );
        let long = "x".repeat(900);
        match outcome(
            json!({"type": "result", "subtype": "success", "is_error": true,
            "result": long}),
        ) {
            Outcome::Failed {
                code: FailCode::CliError,
                detail,
            } => {
                assert_eq!(detail.len(), DETAIL_CAP)
            }
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn an_error_result_with_limit_text_is_a_plan_limit() {
        match outcome(
            json!({"type": "result", "subtype": "success", "is_error": true,
            "result": "Claude AI usage limit reached|1793000000"}),
        ) {
            Outcome::PlanLimit(l) => {
                assert_eq!(
                    l.reset_at,
                    Some(Timestamp::from_second(1_793_000_000).unwrap())
                );
                assert_eq!(l.scope, LimitScope::Provider);
            }
            o => panic!("{o:?}"),
        }
        // A successful result that merely mentions a limit is done.
        assert_eq!(
            outcome(
                json!({"type": "result", "subtype": "success", "is_error": false,
                "result": "documented the usage limit reached message"})
            ),
            Outcome::Done
        );
    }

    #[test]
    fn assistant_blocks_and_tool_results() {
        let ev = parse(
            json!({"type": "assistant", "message": {"id": "m1", "content": [
                {"type": "text", "text": "editing"},
                {"type": "tool_use", "id": "t1", "name": "Edit", "input": {"file_path": "a.rs"}},
                {"type": "thinking", "thinking": "hm"},
            ]}}),
        );
        assert_eq!(
            ev,
            Some(StreamEvent::Assistant(vec![
                Block::Text("editing".into()),
                Block::ToolUse {
                    id: Some("t1".into()),
                    name: "Edit".into(),
                    input: json!({"file_path": "a.rs"}),
                },
            ]))
        );
        let ev = parse(json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "t1", "is_error": false, "content": "ok"},
            {"type": "tool_result", "tool_use_id": "t2", "is_error": true,
             "content": [{"type": "text", "text": "Exit code 2\nboom"}]},
            {"type": "tool_result", "tool_use_id": "t3", "is_error": true,
             "content": "denied: outside the task's writeScope"},
        ]}}));
        assert_eq!(
            ev,
            Some(StreamEvent::ToolResults(vec![
                ToolResult {
                    id: Some("t1".into()),
                    is_error: false,
                    exit_code: None,
                    error_text: None,
                    summary: Some("ok".into()),
                },
                ToolResult {
                    id: Some("t2".into()),
                    is_error: true,
                    exit_code: Some(2),
                    error_text: Some("Exit code 2\nboom".into()),
                    summary: None,
                },
                ToolResult {
                    id: Some("t3".into()),
                    is_error: true,
                    exit_code: None,
                    error_text: Some("denied: outside the task's writeScope".into()),
                    summary: None,
                },
            ]))
        );
    }

    #[test]
    fn rate_limit_events_and_ignored_lines() {
        match parse(json!({"type": "rate_limit_event",
            "rate_limit_info": {"status": "rejected", "resetsAt": 1_793_000_000}}))
        {
            Some(StreamEvent::PlanLimit(l)) => {
                assert_eq!(
                    l.reset_at,
                    Some(Timestamp::from_second(1_793_000_000).unwrap())
                )
            }
            o => panic!("{o:?}"),
        }
        for v in [
            json!({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed"}}),
            json!({"type": "system", "subtype": "compact_boundary"}),
            json!({"type": "stream_event"}),
            json!([1, 2]),
        ] {
            assert_eq!(parse(v.clone()), None, "{v}");
        }
        assert_eq!(parse_line_at("not json", now(), &TimeZone::UTC), None);
        assert_eq!(parse_line_at("{broken", now(), &TimeZone::UTC), None);
    }

    #[test]
    fn non_json_lines_go_to_a_capped_ring_buffer() {
        let mut s = Stream::default();
        assert_eq!(
            s.stdout_line(&json!({"type": "assistant", "message": {}}).to_string()),
            Some(StreamEvent::Assistant(vec![]))
        );
        assert_eq!(
            s.stdout_line("Claude AI usage limit reached|1793000000"),
            None
        );
        assert_eq!(s.stdout_line("{not json either"), None);
        s.stderr_line("warning: something");
        assert_eq!(
            s.tail.lines().collect::<Vec<_>>(),
            [
                "Claude AI usage limit reached|1793000000",
                "{not json either",
                "[stderr] warning: something"
            ],
            "JSON events never enter the tail"
        );
        let l = s.tail_plan_limit(now(), &TimeZone::UTC).unwrap();
        assert_eq!(
            l.reset_at,
            Some(Timestamp::from_second(1_793_000_000).unwrap())
        );

        let mut t = Tail::default();
        for i in 0..100 {
            t.push(&format!("line {i}"));
        }
        let lines: Vec<_> = t.lines().collect();
        assert_eq!(lines.len(), TAIL_LINES);
        assert_eq!(lines[0], "line 40");
        assert_eq!(lines[59], "line 99");
        t.push(&"é".repeat(2500));
        let last = t.lines().last().unwrap();
        assert_eq!(last.chars().count(), LINE_CAP + 1);
        assert!(last.ends_with("é…"));
        t.push(&"a".repeat(LINE_CAP));
        assert_eq!(
            t.lines().last().unwrap().len(),
            LINE_CAP,
            "a line at the cap is kept whole"
        );
    }
    #[test]
    fn malformed_api_key_source_fails_closed() {
        for v in [
            json!(null),
            json!(5),
            json!({}),
            json!([]),
            json!(""),
            json!("ANTHROPIC_API_KEY"),
        ] {
            let ev =
                parse(json!({"type": "system", "subtype": "init", "apiKeySource": v})).unwrap();
            let a = ev.abort().unwrap_or_else(|| panic!("{v} must abort"));
            assert_eq!(a.code, API_KEY_BILLING);
        }
        // Only the exact string "none" passes; a missing field passes as in TS (older CLIs).
        let ok = parse(json!({"type": "system", "subtype": "init", "apiKeySource": "none"}));
        assert_eq!(ok.unwrap().abort(), None);
        let missing = parse(json!({"type": "system", "subtype": "init"})).unwrap();
        assert_eq!(missing.abort(), None);
    }

    #[test]
    fn line_abort_only_for_billing_inits() {
        let line = |v: Value| v.to_string();
        let bill = line(json!({"type": "system", "subtype": "init", "apiKeySource": "x"}));
        assert_eq!(line_abort(&bill).unwrap().code, API_KEY_BILLING);
        let ok = line(json!({"type": "system", "subtype": "init", "apiKeySource": "none"}));
        assert_eq!(line_abort(&ok), None);
        let text = line(json!({"type": "assistant", "apiKeySource": "init"}));
        assert_eq!(line_abort(&text), None);
        assert_eq!(line_abort("init but not json"), None);
    }

    #[test]
    fn json_lines_may_start_with_whitespace_or_a_bom() {
        let line = format!(
            "\u{feff}  {}",
            json!({"type": "system", "subtype": "init", "apiKeySource": "none"})
        );
        assert!(matches!(
            parse_line_at(&line, now(), &TimeZone::UTC),
            Some(StreamEvent::Init { .. })
        ));
    }

    #[test]
    fn retained_text_and_input_are_capped() {
        let big = "x".repeat(TEXT_CAP * 2);
        match parse(json!({"type": "assistant", "message": {"content": [
            {"type": "text", "text": big},
            {"type": "tool_use", "id": "t", "name": "Write", "input": {"content": big}},
        ]}})) {
            Some(StreamEvent::Assistant(blocks)) => {
                match &blocks[0] {
                    Block::Text(t) => assert_eq!(t.chars().count(), TEXT_CAP + 1),
                    b => panic!("{b:?}"),
                }
                match &blocks[1] {
                    Block::ToolUse {
                        input: Value::String(s),
                        ..
                    } => {
                        assert_eq!(s.chars().count(), TEXT_CAP + 1)
                    }
                    b => panic!("{b:?}"),
                }
            }
            o => panic!("{o:?}"),
        }
        match parse(json!({"type": "result", "subtype": "success", "result": big})) {
            Some(StreamEvent::Result { text, .. }) => {
                assert_eq!(text.chars().count(), TEXT_CAP + 1)
            }
            o => panic!("{o:?}"),
        }
        // A small input is kept as JSON.
        match parse(json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "name": "Edit", "input": {"a": 1}}]}}))
        {
            Some(StreamEvent::Assistant(b)) => {
                assert!(matches!(&b[0], Block::ToolUse { input, .. } if *input == json!({"a": 1})))
            }
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn read_line_capped_bounds_memory_and_drains_oversized_lines() {
        use std::io::BufReader;
        let long = "y".repeat(100);
        let data = format!("short\r\n{long}\nlast-no-newline");
        // A tiny internal buffer exercises lines spanning several fills.
        let mut r = BufReader::with_capacity(7, data.as_bytes());
        let a = read_line_capped(&mut r, 10).unwrap().unwrap();
        assert_eq!((a.text.as_str(), a.truncated), ("short", false));
        let b = read_line_capped(&mut r, 10).unwrap().unwrap();
        assert_eq!((b.text.as_str(), b.truncated), ("yyyyyyyyyy", true));
        let c = read_line_capped(&mut r, 10).unwrap().unwrap();
        assert_eq!((c.text.as_str(), c.truncated), ("last-no-ne", true));
        assert!(read_line_capped(&mut r, 10).unwrap().is_none());

        // An oversized JSON line is not parsed: it goes to the tail as the CLI's own output.
        let mut s = Stream::default();
        let line = ReadLine {
            text: "{\"type\":\"result\"".into(),
            truncated: true,
        };
        assert_eq!(s.stdout_read_line(&line, now(), &TimeZone::UTC), None);
        assert_eq!(s.tail.lines().count(), 1);
        let ok = ReadLine {
            text: json!({"type": "result", "subtype": "success"}).to_string(),
            truncated: false,
        };
        assert!(s.stdout_read_line(&ok, now(), &TimeZone::UTC).is_some());
    }

    /// Excerpts of `claude --help` (2.1.349), wrapping as the CLI wraps.
    const HELP: &str = "Usage: claude [options] [command] [prompt]

Options:
  --agent <agent>                       Agent for the current session. Overrides
                                        the 'agent' setting.
  --agents <json-or-file>               JSON object defining custom agents
  --allowedTools, --allowed-tools <tools...>
      Comma or space-separated list of tool names to allow
  -d, --debug [filter]                  Enable debug mode with optional category
                                        filtering (e.g., --debug=hooks,mcp or
                                        --debug='!hooks,!mcp')
  --effort <level>                      Effort level for the current session
                                        (low, medium, high, xhigh, max)
  --output-format <format>              Output format (choices: \"text\", \"json\")
";

    #[test]
    fn help_lists_flags_and_effort_levels() {
        let s = CliSupport::from_help(HELP);
        for f in [
            "--agent",
            "--agents",
            "--allowedTools",
            "--allowed-tools",
            "-d",
            "--debug",
            "--effort",
            "--output-format",
        ] {
            assert!(s.has(f), "{f}");
        }
        assert!(!s.has("--skills"));
        assert!(!s.has("--debug=hooks,mcp"), "wrapped description lines");
        assert_eq!(
            s.effort_levels.as_deref(),
            Some(&EFFORT_LEVELS.map(str::to_owned)[..])
        );
        assert_eq!(
            listed_values("Output format (choices: \"text\", \"json\")"),
            Some(vec!["text".to_owned(), "json".to_owned()])
        );
        assert_eq!(listed_values("Effort (default: high)"), None);
        assert_eq!(listed_values("no list"), None);
    }

    fn plan(v: Value) -> (TaskOptions, Vec<OptionWarning>) {
        TaskOptions::from_plan(v.as_object().unwrap())
    }

    #[test]
    fn plan_values_are_validated_and_never_echoed() {
        let (o, w) = plan(json!({"effort": "high", "agent": "plugin:impl-1", "skills": ["tdd"]}));
        assert_eq!(
            o,
            TaskOptions {
                effort: Some("high".into()),
                agent: Some("plugin:impl-1".into()),
                skills: vec!["tdd".into()],
            }
        );
        assert!(w.is_empty());
        let (o, w) = plan(json!({"effort": "", "agent": null}));
        assert!(o.is_empty() && w.is_empty(), "empty and null are unset");

        let evil = "--dangerously-skip-permissions";
        let (o, w) = plan(json!({"effort": "turbo", "agent": evil,
            "skills": ["ok", "a b", 5, "<x>", "x".repeat(NAME_MAX + 1)]}));
        assert_eq!(o.effort, None);
        assert_eq!(o.agent, None);
        assert_eq!(o.skills, ["ok"]);
        let opts: Vec<_> = w.iter().map(|w| w.option).collect();
        assert_eq!(opts, ["effort", "agent", "skills"]);
        assert!(w[2].detail.starts_with("4 of"), "{}", w[2].detail);
        for w in &w {
            let text = w.to_string();
            assert!(!text.contains("turbo") && !text.contains(evil), "{text}");
        }
        assert!(safe_name(&"a".repeat(NAME_MAX)));
        for bad in ["", "-x", ".x", "a/b", "a\\b", "a\"b", "é"] {
            assert!(!safe_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn options_become_flags_the_help_lists_and_warnings_otherwise() {
        let all = TaskOptions {
            effort: Some("xhigh".into()),
            agent: Some("impl".into()),
            skills: vec!["tdd".into()],
        };
        let (args, w) = all.args(&CliSupport::from_help(HELP));
        assert_eq!(args, ["--agent", "impl", "--effort", "xhigh"]);
        assert_eq!(w.len(), 1);
        assert_eq!(
            w[0].to_string(),
            "task option skills skipped: claude has no flag that loads skills"
        );

        let old =
            CliSupport::from_help("  --agent <agent>  Agent\n  --effort <level>  (low, high)\n");
        let (args, w) = all.args(&old);
        assert_eq!(args, ["--agent", "impl"]);
        assert_eq!(w[0].option, "effort");
        assert!(
            w[0].detail.contains("does not take xhigh"),
            "{}",
            w[0].detail
        );

        let (args, w) = all.args(&CliSupport::from_help("  -p, --print  Print\n"));
        assert!(args.is_empty());
        assert_eq!(
            w.iter().map(|w| w.option).collect::<Vec<_>>(),
            ["agent", "effort", "skills"]
        );
        assert!(w[0].detail.contains("no --agent flag"));

        let (args, w) = all.args(&CliSupport::unreadable("exited with 1"));
        assert!(args.is_empty());
        assert!(
            w[0].detail
                .contains("could not read `claude --help` (exited with 1)")
        );
    }

    #[test]
    fn launch_flags_follow_help_and_tiers() {
        let settings: Settings = serde_json::from_value(json!({"tiers": {
            "local": {"model": "m-local"}, "cheap": {"model": "m-cheap"},
            "standard": {"model": "m-cheap"}, "frontier": {"model": "m-top"}}}))
        .unwrap();
        assert_eq!(
            tier_models(&settings, "cheap"),
            (Some("m-cheap".into()), Some("m-top".into())),
            "a tier up with the same model is skipped"
        );
        assert_eq!(
            tier_models(&settings, "frontier"),
            (Some("m-top".into()), None)
        );
        assert_eq!(tier_models(&settings, "nope"), (None, None));
        let bad: Settings =
            serde_json::from_value(json!({"tiers": {"cheap": {"model": "--evil"}}})).unwrap();
        assert_eq!(tier_models(&bad, "cheap"), (None, None));
        assert!(safe_model("claude-opus-5-5[1m]") && !safe_model("a b"));

        let launch = Launch {
            plugin_dir: Some(PathBuf::from("/p")),
            model: Some("m".into()),
            fallback_model: Some("f".into()),
            agents: Some("{}".into()),
        };
        let help = "  --plugin-dir <paths...>  x\n  --disallowed-tools <tools...>  x\n\
                    \x20 --model <model>  x\n  --fallback-model <model>  x\n  --agents <json>  x\n";
        let args = CliSupport::from_help(help).launch_args(&launch);
        let want: Vec<OsString> = [
            "--plugin-dir",
            "/p",
            "--disallowed-tools",
            "WebFetch,WebSearch",
            "--model",
            "m",
            "--fallback-model",
            "f",
            "--agents",
            "{}",
        ]
        .map(OsString::from)
        .into();
        assert_eq!(args, want);
        let none = CliSupport::from_help("  -p, --print  x\n");
        assert!(none.launch_args(&launch).is_empty());
        assert_eq!(launch.warnings(&none)[0].option, "model");
        assert!(CliSupport::unreadable("x").launch_args(&launch).is_empty());
    }

    #[test]
    fn the_searcher_definition_is_read_only_haiku() {
        let v: Value = serde_json::from_str(&searcher_agents()).unwrap();
        let s = &v["searcher"];
        assert_eq!(s["model"], "haiku");
        assert_eq!(s["effort"], "low");
        assert_eq!(s["maxTurns"], 12);
        assert_eq!(s["tools"], json!(["Read", "Grep", "Glob"]));
        assert!(!s["description"].as_str().unwrap().is_empty());
        let prompt = s["prompt"].as_str().unwrap();
        assert!(!prompt.starts_with("---") && !prompt.contains("model: haiku"));
        assert_eq!(split_frontmatter("no front"), ("", "no front"));
    }

    #[test]
    fn isolation_flags_are_passed_only_when_help_lists_them() {
        let help = "  --strict-mcp-config                   Only use MCP servers from --mcp-config,
                                        ignoring all other MCP configurations
  --setting-sources <sources>           Comma-separated list of setting sources
  --exclude-dynamic-system-prompt-sections
      Move per-machine sections (cwd, env info, memory paths, git status) from
  --tools <tools...>                    Built-in tools to make available
";
        let s = CliSupport::from_help(help);
        let args = s.isolation_args(ExtraTools::default());
        assert_eq!(
            args,
            [
                "--strict-mcp-config".to_owned(),
                "--setting-sources".into(),
                "project,local".into(),
                "--exclude-dynamic-system-prompt-sections".into(),
                "--tools".into(),
                WORKER_TOOLS.join(","),
            ]
        );
        assert!(WORKER_TOOLS.contains(&"Bash") && WORKER_TOOLS.contains(&"Edit"));
        let both = s.isolation_args(ExtraTools {
            skill: true,
            agent: true,
        });
        assert_eq!(
            both.last().unwrap(),
            &format!("{},Skill,Agent", WORKER_TOOLS.join(","))
        );
        assert_eq!(
            CliSupport::from_help("  --tools <tools...>  Built-in tools\n")
                .isolation_args(ExtraTools::default()),
            ["--tools".to_owned(), WORKER_TOOLS.join(",")]
        );
        let none = ExtraTools::default();
        assert!(CliSupport::from_help(HELP).isolation_args(none).is_empty());
        assert!(CliSupport::unreadable("t").isolation_args(none).is_empty());
    }
}
