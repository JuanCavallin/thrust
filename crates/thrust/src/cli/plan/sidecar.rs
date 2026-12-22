//! Optional loopback planner. A reply is only a draft, and no command in it is run.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use thrust_core::execmode::ExecMode;
use thrust_core::plan::{check_plan, parse_plan_file};
use thrust_core::planreward::{Facts, score};

/// No DNS, proxies or redirects. Repo text stays on the host.
fn endpoint(raw: &str) -> Option<String> {
    let socket: SocketAddr = raw
        .strip_prefix("http://")?
        .trim_end_matches('/')
        .parse()
        .ok()?;
    socket
        .ip()
        .is_loopback()
        .then(|| format!("http://{socket}/v1/chat/completions"))
}

pub(super) fn draft(prompt: &str, fold_case: bool) -> Option<Value> {
    let url = endpoint(&std::env::var("THRUST_PLANNER_SIDECAR").ok()?)?;
    let model =
        std::env::var("THRUST_PLANNER_SIDECAR_MODEL").unwrap_or_else(|_| "thrust-planner".into());
    let count = match std::env::var("THRUST_PLANNER_SIDECAR_MODE").as_deref() {
        Ok("rerank_n") => std::env::var("THRUST_PLANNER_SIDECAR_N")
            .ok()
            .and_then(|n| n.parse::<usize>().ok())
            .unwrap_or(3)
            .clamp(2, 8),
        Ok("draft_only") | Err(_) => 1,
        _ => return None,
    };
    let mode = std::env::var("THRUST_PLANNER_EXEC_MODE")
        .ok()
        .and_then(|m| ExecMode::parse(&m).ok())
        .unwrap_or(ExecMode::Default);
    let budget = std::env::var("THRUST_PLANNER_SIDECAR_TIMEOUT_SECS")
        .ok()
        .and_then(|n| n.parse::<u64>().ok())
        .unwrap_or(30)
        .clamp(1, 300);
    let deadline = Instant::now() + Duration::from_secs(budget);
    let prompt = format!(
        "Execution mode: {}\n\n{prompt}\n\nReturn only one complete thrust plan as JSON.",
        mode.as_str()
    );
    let mut best: Option<(f64, Value)> = None;
    let mut accepted = 0;
    let mut retried = false;
    let mut messages = vec![json!({"role": "user", "content": prompt})];
    while accepted < count {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(deadline.checked_duration_since(Instant::now())?))
            .proxy(None)
            .max_redirects(0)
            .build()
            .into();
        let request = json!({
            "model": model, "messages": messages, "stream": false,
            "chat_template_kwargs": {"enable_thinking": false},
            "max_tokens": 6144, "temperature": if count == 1 { 0.0 } else { 0.7 },
        });
        let mut response = agent
            .post(&url)
            .header("Content-Type", "application/json")
            .send(request.to_string().as_bytes())
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        let body = response
            .body_mut()
            .with_config()
            .limit(256 * 1024)
            .read_to_string()
            .ok()?;
        let reply: Value = serde_json::from_str(&body).ok()?;
        let choice = &reply["choices"][0];
        let text = choice["message"]["content"].as_str().unwrap_or_default();
        let text = text.trim();
        let parsed = parse_plan_file(text)
            .ok()
            .filter(|p| choice["finish_reason"] == "stop" && check_plan(&p.tasks, fold_case).ok);
        if parsed.is_none() {
            if retried {
                return None;
            }
            retried = true;
            messages.push(json!({"role": "assistant", "content": text}));
            messages.push(json!({"role": "user", "content": "That draft did not pass schema and dependency checks. Return a complete valid plan as bare JSON."}));
            continue;
        }
        messages.truncate(1);
        accepted += 1;
        // The sidecar has no landing diff. Reranking uses observable structure and verification.
        let rank = if count == 1 {
            0.0
        } else {
            score(text, &[], &Facts::default(), mode).scalar
        };
        if best.as_ref().is_none_or(|(previous, _)| rank > *previous) {
            best = Some((rank, serde_json::from_str(text).ok()?));
        }
    }
    best.map(|(_, value)| value)
}

#[cfg(test)]
mod tests {
    use super::endpoint;

    #[test]
    fn only_literal_loopback_sockets_are_accepted() {
        assert_eq!(
            endpoint("http://127.0.0.1:8080").as_deref(),
            Some("http://127.0.0.1:8080/v1/chat/completions")
        );
        assert!(endpoint("http://[::1]:11434/").is_some());
        for url in [
            "http://example.com:80",
            "http://127.0.0.1:80@10.0.0.1",
            "http://10.0.0.1:80",
        ] {
            assert!(endpoint(url).is_none());
        }
    }
}
