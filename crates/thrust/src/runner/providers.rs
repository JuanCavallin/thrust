//! CLI discovery and subscription probes. Only the result of a probe leaves this module.
use crate::service::setup::{claude_bin, probe};
use std::path::{Path, PathBuf};
use thrust_core::executor::Executor;

pub fn codex_bin() -> Option<PathBuf> {
    match std::env::var_os("THRUST_CODEX_BIN").filter(|v| !v.is_empty()) {
        Some(path) => Some(PathBuf::from(path)).filter(|p| p.is_file()),
        None => crate::proc::resolve_binary("codex", &std::env::var_os("PATH").unwrap_or_default()),
    }
}

pub fn connected(provider: Executor, cwd: &Path) -> bool {
    match provider {
        Executor::Claude => claude_bin()
            .and_then(|p| probe(cwd, vec![p.into(), "auth".into(), "status".into()]))
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .is_some_and(|v| v["loggedIn"] == true && v["authMethod"] == "claude.ai"),
        Executor::Codex => codex_bin()
            .and_then(|p| probe(cwd, vec![p.into(), "login".into(), "status".into()]))
            .is_some_and(|s| s.to_lowercase().contains("logged in using chatgpt")),
    }
}
