//! Provider-independent task routing. Callers supply only unexpired windows.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Executor {
    #[default]
    Claude,
    Codex,
}

impl Executor {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "claude" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            _ => None,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }
    pub fn other(self) -> Self {
        match self {
            Self::Claude => Self::Codex,
            Self::Codex => Self::Claude,
        }
    }
}

pub const LOW_USAGE: f64 = 0.95;

/// The person's standing answer to a usage handoff (`usage.onLimit`, `thrust run
/// --on-usage-limit`): `ask` each time, `switch` to the other CLI until the reset, or `wait`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnLimit {
    #[default]
    Ask,
    Switch,
    Wait,
}

impl OnLimit {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "ask" => Some(Self::Ask),
            "switch" => Some(Self::Switch),
            "wait" => Some(Self::Wait),
            _ => None,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Switch => "switch",
            Self::Wait => "wait",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsagePause {
    pub id: i64,
    pub provider: Executor,
    pub until: String,
    pub reason: String,
    pub decision: String,
    /// `user` or `policy` once answered; `None` while pending or when no switch was possible.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
}

pub fn route(executor: Executor, pauses: &[UsagePause]) -> Option<Executor> {
    let Some(pause) = pauses.iter().find(|p| p.provider == executor) else {
        return Some(executor);
    };
    let other = executor.other();
    (pause.decision == "accepted" && !pauses.iter().any(|p| p.provider == other)).then_some(other)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_approved_routes_cross_providers() {
        for source in [Executor::Claude, Executor::Codex] {
            let mut pauses = vec![UsagePause {
                id: 1,
                provider: source,
                until: String::new(),
                reason: "low_usage".into(),
                decision: "pending".into(),
                decided_by: None,
            }];
            assert_eq!(route(source, &pauses), None);
            assert_eq!(route(source.other(), &pauses), Some(source.other()));
            pauses[0].decision = "accepted".into();
            assert_eq!(route(source, &pauses), Some(source.other()));
            pauses.push(UsagePause {
                provider: source.other(),
                ..pauses[0].clone()
            });
            assert_eq!(route(source, &pauses), None);
            assert_eq!(route(source.other(), &pauses), None);
            assert_eq!(route(source, &[]), Some(source));
        }
    }
}

#[cfg(test)]
mod on_limit_tests {
    use super::OnLimit;
    #[test]
    fn on_limit_round_trips() {
        for p in [OnLimit::Ask, OnLimit::Switch, OnLimit::Wait] {
            assert_eq!(OnLimit::parse(p.name()), Some(p));
            assert_eq!(
                serde_json::to_string(&p).unwrap(),
                format!("\"{}\"", p.name())
            );
        }
        assert_eq!(OnLimit::parse("auto"), None);
        assert_eq!(OnLimit::default(), OnLimit::Ask);
    }
}
