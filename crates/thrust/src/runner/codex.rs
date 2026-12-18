//! Codex App Server over private stdio. A thread has no user turn until
//! account, sandbox and trusted Thrust hooks have all been checked.
use super::{
    claude::ReadLine,
    events::*,
    limits::{self, LimitScope, LimitSource, PlanLimit, PlanWindow},
    spawn::SessionConfig,
};
use jiff::Timestamp;
use serde_json::{Value, json};
use std::{ffi::OsString, io::Write, path::Path, process::ChildStdin, sync::mpsc};

pub fn argv(cfg: &SessionConfig, session: &str) -> Vec<OsString> {
    let mut args = vec![
        std::env::var_os("THRUST_CODEX_BIN")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "codex".into()),
        "app-server".into(),
    ];
    let toml = |s: &str| serde_json::to_string(s).expect("string");
    for setting in [
        "features.hooks=true".to_owned(),
        "features.multi_agent=false".to_owned(),
        "web_search=\"disabled\"".to_owned(),
        "model_provider=\"openai\"".to_owned(),
        "forced_login_method=\"chatgpt\"".to_owned(),
        format!(
            "mcp_servers.thrust.command={}",
            toml(&cfg.thrust.to_string_lossy())
        ),
        "mcp_servers.thrust.args=[\"mcp\"]".to_owned(),
        "mcp_servers.thrust.required=true".to_owned(),
        format!(
            "mcp_servers.thrust.env={{THRUST_HEADLESS=\"1\",THRUST_SESSION={},THRUST_PROVIDER=\"codex\",THRUST_BOARD_DB={}}}",
            toml(session),
            toml(&cfg.db.to_string_lossy())
        ),
    ] {
        args.extend(["-c".into(), setting.into()]);
    }
    args
}

fn window(v: &Value) -> Option<PlanWindow> {
    ["primary", "secondary"]
        .into_iter()
        .filter_map(|name| {
            let w = &v[name];
            Some(PlanWindow {
                utilization: (w["usedPercent"].as_f64()? / 100.).clamp(0., 1.),
                resets_at: w["resetsAt"]
                    .as_i64()
                    .and_then(|n| Timestamp::from_second(n).ok()),
            })
        })
        .max_by(|a, b| {
            a.utilization
                .total_cmp(&b.utilization)
                .then(a.resets_at.cmp(&b.resets_at))
        })
}

fn trusted(result: &Value) -> bool {
    let Some(groups) = result["data"].as_array() else {
        return false;
    };
    let hooks: Vec<_> = groups
        .iter()
        .flat_map(|g| g["hooks"].as_array().into_iter().flatten())
        .filter(|h| h["enabled"] == true)
        .collect();
    [
        ("preToolUse", "thrust hook PreToolUse"),
        ("postToolUse", "thrust hook PostToolUse"),
    ]
    .iter()
    .all(|(event, cmd)| {
        hooks.iter().any(|h| {
            h["eventName"] == *event
                && h["pluginId"] == "thrust-board-codex@thrust"
                && h["command"] == *cmd
                && h["async"] == false
                && h["matcher"] == ".*"
                && h["trustStatus"] == "trusted"
        })
    })
}

pub struct Client {
    writer: mpsc::Sender<Value>,
    cwd: String,
    prompt: String,
    thread: String,
    expected: u64,
    usage: Usage,
}
type Update = Result<(Option<StreamEvent>, Option<PlanWindow>), &'static str>;

impl Client {
    pub fn new(mut stdin: ChildStdin, cwd: &Path, prompt: String) -> Self {
        let (writer, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for msg in rx {
                if writeln!(stdin, "{msg}").is_err() {
                    break;
                }
            }
        });
        let mut c = Self {
            writer,
            cwd: cwd.to_string_lossy().into_owned(),
            prompt,
            thread: String::new(),
            expected: 0,
            usage: Usage::default(),
        };
        c.send("initialize",json!({"clientInfo":{"name":"thrust","version":env!("CARGO_PKG_VERSION")},"capabilities":{"experimentalApi":true}}));
        c
    }
    fn send(&mut self, method: &str, params: Value) {
        self.expected += 1;
        let _ = self
            .writer
            .send(json!({"id":self.expected,"method":method,"params":params}));
    }

    pub fn receive(&mut self, line: ReadLine) -> Update {
        if line.truncated {
            return Err("oversized Codex event");
        }
        let msg: Value = serde_json::from_str(&line.text).map_err(|_| "invalid Codex event")?;
        let r = &msg["result"];
        let p = &msg["params"];
        let mut event = None;
        let mut reading = None;
        if let Some(method) = msg["method"].as_str() {
            if let Some(id) = msg.get("id") {
                // Never grant sandbox escapes, permissions or user input automatically.
                let _=self.writer.send(json!({"id":id,"error":{"code":-32601,"message":"unavailable in headless mode"}}));
                return Ok((None, None));
            }
            match method {
                "account/rateLimits/updated" => reading = window(&p["rateLimits"]),
                "item/started" | "item/completed" => {
                    let item = &p["item"];
                    let id = item["id"].as_str().map(str::to_owned);
                    let name = item["type"].as_str().unwrap_or_default();
                    let start = method == "item/started";
                    if name == "agentMessage" && !start {
                        event = Some(StreamEvent::Assistant(vec![Block::Text(
                            item["text"]
                                .as_str()
                                .unwrap_or_default()
                                .chars()
                                .take(65536)
                                .collect(),
                        )]));
                    } else if matches!(
                        name,
                        "commandExecution" | "fileChange" | "mcpToolCall" | "dynamicToolCall"
                    ) {
                        if start {
                            let tool = match name {
                                "commandExecution" => "Bash",
                                "fileChange" => "Write",
                                _ => item["tool"].as_str().unwrap_or(name),
                            };
                            event = Some(StreamEvent::Assistant(vec![Block::ToolUse {
                                id,
                                name: tool.into(),
                                input: json!({"command":item["command"]}),
                            }]));
                        } else {
                            let summary = item["aggregatedOutput"]
                                .as_str()
                                .and_then(|s| s.lines().next_back())
                                .map(|s| s.chars().take(120).collect());
                            event = Some(StreamEvent::ToolResults(vec![ToolResult {
                                id,
                                is_error: item["status"] == "failed",
                                exit_code: item["exitCode"].as_i64(),
                                error_text: None,
                                summary,
                            }]));
                        }
                    }
                }
                "thread/tokenUsage/updated" => {
                    let total = &p["tokenUsage"]["total"];
                    let cache_read = total["cachedInputTokens"].as_u64().unwrap_or(0);
                    let current = Usage {
                        input: total["inputTokens"]
                            .as_u64()
                            .unwrap_or(0)
                            .saturating_sub(cache_read),
                        output: total["outputTokens"].as_u64().unwrap_or(0),
                        cache_read,
                        cache_creation: 0,
                    };
                    if current != self.usage {
                        let usage = Usage {
                            input: current.input.saturating_sub(self.usage.input),
                            output: current.output.saturating_sub(self.usage.output),
                            cache_read: current.cache_read.saturating_sub(self.usage.cache_read),
                            cache_creation: 0,
                        };
                        self.usage = current;
                        event = Some(StreamEvent::Assistant(vec![Block::Usage {
                            id: None,
                            usage,
                        }]));
                    }
                }
                "turn/completed" => {
                    let turn = &p["turn"];
                    let outcome = if turn["status"] == "completed" {
                        Outcome::Done
                    } else {
                        let err = &turn["error"];
                        let text = err["message"].as_str().unwrap_or("Codex turn failed");
                        if err["codexErrorInfo"] == "usageLimitExceeded" {
                            Outcome::PlanLimit(limit(None))
                        } else if let Some(l) = limits::detect(text) {
                            Outcome::PlanLimit(l)
                        } else {
                            Outcome::Failed {
                                code: FailCode::CliError,
                                detail: text.chars().take(500).collect(),
                            }
                        }
                    };
                    event = Some(StreamEvent::Result {
                        session_id: Some(self.thread.clone()),
                        num_turns: 1,
                        text: String::new(),
                        outcome,
                        cost_usd: None,
                        usage: Some(self.usage),
                    });
                }
                _ => {}
            }
        } else if msg["id"].as_u64() == Some(self.expected) {
            if msg.get("error").is_some() && self.expected != 3 {
                return Err("Codex app-server request failed; check login, hooks and CLI version");
            }
            match self.expected {
                1 => {
                    let _ = self
                        .writer
                        .send(json!({"method":"initialized","params":{}}));
                    self.send("account/read", json!({"refreshToken":false}));
                }
                2 => {
                    if r["account"]["type"] != "chatgpt" {
                        if r["account"].is_null() {
                            let mut auth = limit(None);
                            auth.message = "codex login required".into();
                            return Ok((Some(StreamEvent::PlanLimit(auth)), None));
                        }
                        return Err("Codex requires a ChatGPT subscription login");
                    }
                    self.send("account/rateLimits/read", json!({}));
                }
                3 => {
                    reading = window(&r["rateLimits"]);
                    if let Some(w) = reading.filter(|w| w.utilization >= limits::WINDOW_CLOSED_AT) {
                        return Ok((Some(StreamEvent::PlanLimit(limit(w.resets_at))), reading));
                    }
                    self.send("thread/start",json!({"cwd":self.cwd,"sandbox":"workspace-write","approvalPolicy":"never","modelProvider":"openai","ephemeral":true}));
                }
                4 => {
                    if r["sandbox"]["type"] != "workspaceWrite" || r["modelProvider"] != "openai" {
                        return Err("Codex did not confirm its workspace sandbox and provider");
                    }
                    self.thread = r["thread"]["id"]
                        .as_str()
                        .ok_or("missing Codex thread")?
                        .to_owned();
                    self.send("hooks/list", json!({"threadId":self.thread}));
                }
                5 => {
                    if !trusted(r) {
                        return Err(
                            "install thrust-board-codex and trust its PreToolUse and PostToolUse hooks in /hooks",
                        );
                    }
                    self.send("turn/start",json!({"threadId":self.thread,"input":[{"type":"text","text":self.prompt}]}));
                }
                _ => {}
            }
        }
        Ok((event, reading))
    }
}

fn limit(reset_at: Option<Timestamp>) -> PlanLimit {
    PlanLimit {
        reset_at,
        scope: LimitScope::Provider,
        source: LimitSource::Codex,
        message: "Codex usage limit".into(),
    }
}
