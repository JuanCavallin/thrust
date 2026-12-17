//! `board push` and the remote half of `board show`: the only network calls `thrust` makes (spec
//! §3), to a Thrust server the person names (`--api`, `THRUST_URL`, else the local default).
//!
//! The server's non-GET routes need its local control cookie, which `POST
//! /api/credentials/session` sets for a same-origin caller; it is held in memory for this
//! process only, as the TS client does.

use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};
use thrust_core::state::{BoardStatus, TaskStatus};
use thrust_store::{EventType, rusqlite};

use crate::service::{BoardError, Code, Result, Service};

pub const DEFAULT_API: &str = "http://127.0.0.1:8787";
const COOKIE: &str = "agentos_local_control";
const HEALTH_TIMEOUT: Duration = Duration::from_secs(2);
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

struct Client {
    base: String,
    agent: ureq::Agent,
    cookie: Option<String>,
}

/// `scheme://host[:port]` of a base URL.
fn origin(base: &str) -> &str {
    let after = base.find("://").map_or(0, |i| i + 3);
    match base[after..].find('/') {
        Some(i) => &base[..after + i],
        None => base,
    }
}

/// An agent that never follows a redirect, so the control cookie can only reach the server the
/// person named. TLS uses rustls with the ring provider (see the workspace Cargo.toml).
fn agent(timeout: Duration) -> ureq::Agent {
    // Fails only when a provider is already installed, which is just as good. rustls marks
    // ring's provider deprecated for lacking post-quantum key exchange; aws-lc-rs has it but
    // costs most of the binary budget, and this path only reaches the person's own server.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into()
}

impl Client {
    fn new(base: &str) -> Client {
        Client {
            base: base.trim_end_matches('/').to_owned(),
            agent: agent(CALL_TIMEOUT),
            cookie: None,
        }
    }

    /// True when `/api/health` answers 2xx within 2 s.
    fn healthy(&self) -> bool {
        agent(HEALTH_TIMEOUT)
            .get(format!("{}/api/health", self.base))
            .call()
            .is_ok_and(|r| r.status().is_success())
    }

    fn session(&mut self) -> std::result::Result<(), String> {
        if self.cookie.is_some() {
            return Ok(());
        }
        let res = self
            .agent
            .post(format!("{}/api/credentials/session", self.base))
            .header("Origin", origin(&self.base))
            .send_empty()
            .map_err(net_error)?;
        if !res.status().is_success() {
            return Err(http_error(res));
        }
        let cookie = res
            .headers()
            .get_all("set-cookie")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find(|c| c.trim().starts_with(&format!("{COOKIE}=")))
            .map(|c| c.split(';').next().unwrap_or("").trim().to_owned())
            .ok_or("The server did not set a local control cookie.")?;
        self.cookie = Some(cookie);
        Ok(())
    }

    fn get(&self, path: &str) -> std::result::Result<Value, String> {
        let res = self
            .agent
            .get(format!("{}{path}", self.base))
            .header("Origin", origin(&self.base))
            .call()
            .map_err(net_error)?;
        read_json(res)
    }

    /// POSTs carry an Idempotency-Key, so a retry replays the first response.
    fn post(&mut self, path: &str, body: &Value) -> std::result::Result<Value, String> {
        self.session()?;
        let mut req = self
            .agent
            .post(format!("{}{path}", self.base))
            .header("Origin", origin(&self.base))
            .header("Idempotency-Key", uuid::Uuid::new_v4().to_string())
            .header("Content-Type", "application/json");
        if let Some(c) = &self.cookie {
            req = req.header("Cookie", c);
        }
        // A pushed board leaves this machine: secrets in its text are masked first.
        let text = serde_json::to_string(body).expect("json serializes");
        let res = req
            .send(thrust_core::mask::mask_secrets(&text).as_bytes())
            .map_err(net_error)?;
        read_json(res)
    }
}

/// A transport failure in words that read the same on every platform: an io error by its kind
/// (`connection refused`), not the OS text and code.
fn net_error(e: ureq::Error) -> String {
    match e {
        ureq::Error::Io(io) => io.kind().to_string(),
        other => other.to_string(),
    }
}

fn read_json(mut res: ureq::http::Response<ureq::Body>) -> std::result::Result<Value, String> {
    if !res.status().is_success() {
        return Err(http_error(res));
    }
    let text = res.body_mut().read_to_string().map_err(|e| e.to_string())?;
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

/// `<status> <code>: <message>`, from the server's `{error}` body when it has one.
fn http_error(mut res: ureq::http::Response<ureq::Body>) -> String {
    let status = res.status();
    let mut code = format!("HTTP_{}", status.as_u16());
    let mut message = status
        .canonical_reason()
        .unwrap_or("request failed")
        .to_owned();
    if let Ok(text) = res.body_mut().read_to_string()
        && let Ok(v) = serde_json::from_str::<Value>(&text)
    {
        match v.get("error") {
            Some(Value::String(s)) => message = s.clone(),
            Some(e) => {
                if let Some(c) = e.get("code").and_then(Value::as_str) {
                    code = c.to_owned();
                }
                if let Some(m) = e.get("message").and_then(Value::as_str) {
                    message = m.to_owned();
                }
            }
            None => {}
        }
    }
    format!("{} {code}: {message}", status.as_u16())
}

/// A pushed board's results from its server (`thrust results`).
pub fn results(url: &str, board_id: &str) -> std::result::Result<Value, String> {
    Client::new(url).get(&format!("/api/tasks/{}/results", encode(board_id)))
}

/// Percent-encodes a path segment like `encodeURIComponent`.
fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The server's results as text. Every title and detail came from agents, so the whole report
/// sits inside the untrusted block.
pub fn format_results(r: &Value) -> String {
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
    let n = |v: &Value, k: &str| v.get(k).and_then(Value::as_i64).unwrap_or(0);
    let b = |v: &Value, k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
    let mut lines = vec![format!(
        "Board {} \"{}\": {}{}{}",
        s(r, "boardId"),
        s(r, "title"),
        s(r, "status"),
        if b(r, "finished") {
            ""
        } else {
            " (not finished)"
        },
        if b(r, "needsYou") {
            " · needs you"
        } else {
            ""
        }
    )];
    for t in r
        .get("tasks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let tests = t.get("tests").filter(|x| b(x, "ran"));
        let mut line = format!("{:<8} {}", s(t, "status"), s(t, "title"));
        if !s(t, "branch").is_empty() {
            line.push_str(&format!("  [{}]", s(t, "branch")));
        }
        if let Some(x) = tests {
            line.push_str(&format!(
                "  tests {} passed, {} failed",
                n(x, "passed"),
                n(x, "failed")
            ));
        }
        lines.push(line);
        if let Some(m) = t.get("merge").filter(|m| m.is_object()) {
            let detail = s(m, "detail");
            lines.push(format!(
                "merge: {}{}",
                s(m, "outcome"),
                if detail.is_empty() {
                    String::new()
                } else {
                    format!(" ({detail})")
                }
            ));
        }
        if let Some(f) = t.get("failure").filter(|f| f.is_object()) {
            lines.push(format!("failure {}: {}", s(f, "id"), s(f, "cause")));
        }
        for f in t
            .get("tests")
            .and_then(|x| x.get("failedTests"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            lines.push(format!("failing: {}", f.as_str().unwrap_or("")));
        }
    }
    if let Some(d) = r.get("diff").filter(|d| d.is_object()) {
        lines.push(format!(
            "Diff {}..{}: {} files, +{} -{}",
            s(d, "base"),
            s(d, "branch"),
            n(d, "files"),
            n(d, "insertions"),
            n(d, "deletions")
        ));
    }
    super::output::untrusted(&lines, super::output::Cap::ALL)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pushed {
    pub remote_board_id: String,
    pub started: bool,
    pub url: String,
}

fn unavailable(why: String) -> BoardError {
    BoardError::new(Code::Unavailable, format!("push failed: {why}"))
}

/// Pushes a board to a Thrust server and, unless `plan_only`, starts it there; local claims then
/// close. Ported from board-lite `pushBoard`.
pub fn push(svc: &Service<'_>, board_id: &str, base: &str, plan_only: bool) -> Result<Pushed> {
    let view = svc.show(board_id)?;
    let prior = super::remote_of(&view.board);
    // Resumable only when an earlier push created the remote board but never started it.
    let resume = matches!(&prior, Some((_, _, Some(false)))) && !plan_only;
    if view.board.remote.is_some() && !resume {
        let (where_, never_started) = match &prior {
            Some((url, id, started)) => (format!(" as {id} at {url}"), *started == Some(false)),
            None => (String::new(), false),
        };
        return Err(BoardError::new(
            Code::Conflict,
            format!(
                "board already pushed{where_}; {}",
                if never_started {
                    "start it on the server or drop --plan-only"
                } else {
                    "manage it on the server"
                }
            ),
        ));
    }
    // Work in flight here would be redone on the server; the holder must finish or release.
    let running: Vec<&str> = view
        .tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Running)
        .map(|t| t.id.as_str())
        .collect();
    if !running.is_empty() {
        return Err(BoardError::new(
            Code::Conflict,
            format!(
                "tasks still running locally: {}; finish or release them before pushing",
                running.join(", ")
            ),
        ));
    }
    // Done work is satisfied and must not be redone; cancelled work is not wanted.
    let live: Vec<_> = view
        .tasks
        .iter()
        .filter(|t| !matches!(t.status, TaskStatus::Cancelled | TaskStatus::Done))
        .collect();
    if !resume && live.is_empty() {
        return Err(BoardError::new(
            Code::Invalid,
            "nothing to push: every task is done or cancelled",
        ));
    }
    let keys: Vec<&str> = live.iter().map(|t| t.key.as_str()).collect();
    // Before the health check: a local problem should not be reported as a server problem.
    let mut inputs = Vec::with_capacity(live.len());
    for t in &live {
        let Some(mut p) = t.plan.clone() else {
            return Err(BoardError::new(
                Code::Invalid,
                format!("task {} has no stored plan input", t.key),
            ));
        };
        p.depends_on_keys.retain(|k| keys.contains(&k.as_str()));
        inputs.push(p);
    }
    // The remote board lives where it was created, whatever --api or THRUST_URL say now.
    let target = match (&prior, resume) {
        (Some((url, _, _)), true) => url.clone(),
        _ => base.to_owned(),
    };
    let mut client = Client::new(&target);
    if !client.healthy() {
        return Err(BoardError::new(
            Code::Unavailable,
            format!("No Thrust server at {}", client.base),
        ));
    }
    let url = client.base.clone();
    let record = |id: &str, started: bool| -> Result<()> {
        let info = json!({ "url": url, "boardId": id, "started": started });
        svc.tx(|tx| {
            tx.execute(
                "UPDATE boards SET remote_json = ?1, updated_at = ?2 WHERE id = ?3",
                rusqlite::params![info.to_string(), tx.now(), board_id],
            )?;
            Service::event(
                tx,
                board_id,
                EventType::RemotePushed,
                info.clone(),
                None,
                None,
            )?;
            // Stop local claims; a draft board stays draft (it was never claimable).
            if started
                && crate::service::get_board(tx, board_id)?
                    .is_some_and(|b| b.status == BoardStatus::Running)
            {
                svc.pause(board_id)?;
            }
            Ok(())
        })
    };
    let run = |client: &mut Client, id: &str| {
        client
            .post(&format!("/api/tasks/{}/run", encode(id)), &json!({}))
            .map(|_| ())
            .map_err(unavailable)
    };
    if resume && let Some((_, id, _)) = &prior {
        run(&mut client, id)?;
        record(id, true)?;
        return Ok(Pushed {
            remote_board_id: id.clone(),
            started: true,
            url,
        });
    }
    let created = client
        .post(
            "/api/tasks",
            &json!({ "request": view.board.title, "tasks": inputs }),
        )
        .map_err(unavailable)?;
    let id = created
        .get("run")
        .and_then(|r| r.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| unavailable("the server answered without a run id".into()))?
        .to_owned();
    if plan_only {
        record(&id, false)?;
        return Ok(Pushed {
            remote_board_id: id,
            started: false,
            url,
        });
    }
    if let Err(e) = run(&mut client, &id) {
        record(&id, false)?;
        return Err(e);
    }
    record(&id, true)?;
    Ok(Pushed {
        remote_board_id: id,
        started: true,
        url,
    })
}
