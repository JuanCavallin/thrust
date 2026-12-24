//! `~/.thrust/autonomy.json`: what the person allowed `thrust loop` to do on its own, per
//! repository. It lives outside every worktree, so a cloned repository cannot grant itself
//! anything, and only `thrust loop allow` writes it.
//!
//! Who counts as the person: a command typed at a terminal, without a session id, outside an
//! agent's environment, that then types the confirmation word. The process tree is not looked
//! at: a person's own terminal panel can be a child of the agent's app. An agent runs under the
//! same account and could get round all of this on purpose; the command gate denies it the
//! commands and the file, and that is the limit of what the same account allows.

use std::collections::BTreeMap;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thrust_core::limits::Limits;
use thrust_core::outcome::hash_hex;
use thrust_core::study::{STUDIES_FILE, Study, StudyFile};

pub const GRANT_FILE: &str = "autonomy.json";
const SCHEMA_VERSION: u32 = 1;

/// Set in the environment of an agent's tool calls, or of a worker.
const AGENT_ENV: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_ENTRYPOINT",
    "CODEX_SANDBOX",
    "CODEX_SANDBOX_NETWORK_DISABLED",
    "CODEX_THREAD_ID",
    "THRUST_SESSION",
    "THRUST_HEADLESS",
];

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    /// Whether the loop may act on its own, within `limits`.
    pub full: bool,
    #[serde(default)]
    pub limits: Limits,
    /// The verify command of every board the loop makes.
    #[serde(default)]
    pub verify: Vec<String>,
    /// Study name to the hash of its definition and scripts, as approved.
    #[serde(default)]
    pub studies: BTreeMap<String, String>,
    /// The person's own SSH host alias that study commands connect with.
    #[serde(default)]
    pub ssh_host: Option<String>,
    /// The remote branch landed work is pushed to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push: Option<super::integration::PushTarget>,
    #[serde(default)]
    pub at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GrantFile {
    schema_version: u32,
    repos: BTreeMap<String, Grant>,
}

/// `~/.thrust`. No environment variable moves it: one would let an agent point the loop at a
/// grant of its own.
pub fn default_dir() -> PathBuf {
    thrust_store::home_dir().join(".thrust")
}

fn load_file(dir: &Path) -> Result<GrantFile, String> {
    let path = dir.join(GRANT_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(GrantFile {
                schema_version: SCHEMA_VERSION,
                repos: BTreeMap::new(),
            });
        }
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let f: GrantFile =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    if f.schema_version != SCHEMA_VERSION {
        return Err(format!(
            "{}: schema_version {} is not {SCHEMA_VERSION}",
            path.display(),
            f.schema_version
        ));
    }
    Ok(f)
}

/// The repository's grant, `None` when the person never gave one. A file that cannot be read is
/// an error, never "nothing granted, use defaults".
pub fn load(dir: &Path, repo_root: &str) -> Result<Option<Grant>, String> {
    Ok(load_file(dir)?.repos.remove(repo_root))
}

pub fn save(dir: &Path, repo_root: &str, grant: &Grant) -> Result<(), String> {
    let mut f = load_file(dir)?;
    f.repos.insert(repo_root.to_owned(), grant.clone());
    let text = serde_json::to_string_pretty(&f).map_err(|e| e.to_string())? + "\n";
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    super::setup::write_atomic(&dir.join(GRANT_FILE), &text).map_err(|e| e.to_string())
}

/// Reads `.thrust/studies.json` of a checkout; `None` when there is none.
pub fn studies(root: &Path) -> Result<Option<StudyFile>, String> {
    match std::fs::read_to_string(root.join(STUDIES_FILE)) {
        Ok(t) => StudyFile::parse(&t).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{STUDIES_FILE}: {e}")),
    }
}

/// The hash an approval is tied to: the study as written, and the bytes of each script.
pub fn study_hash(root: &Path, s: &Study) -> Result<String, String> {
    let mut buf = serde_json::to_vec(s).map_err(|e| e.to_string())?;
    for script in &s.scripts {
        let bytes = std::fs::read(root.join(script)).map_err(|e| format!("{script}: {e}"))?;
        buf.extend_from_slice(format!("\n{script} {}\n", hash_hex(&bytes)).as_bytes());
    }
    Ok(hash_hex(&buf))
}

impl Grant {
    /// What `full` still needs before it can start.
    pub fn missing(&self) -> Vec<&'static str> {
        let mut m = self.limits.missing();
        if self.verify.is_empty() {
            m.push("verify");
        }
        m
    }

    pub fn approves(&self, root: &Path, s: &Study) -> bool {
        study_hash(root, s).is_ok_and(|h| self.studies.get(&s.name) == Some(&h))
    }
}

/// Why this process is not the person at a terminal, if it is not.
fn not_a_person(
    has_session: bool,
    env: impl Fn(&str) -> bool,
    terminal: bool,
) -> Option<&'static str> {
    if has_session {
        Some("it takes no --session")
    } else if AGENT_ENV.iter().any(|k| env(k)) {
        Some("this is an agent's environment")
    } else if !terminal {
        Some("it needs an interactive terminal")
    } else {
        None
    }
}

/// Only a person passes: at a terminal, with no session, who then types `word`.
pub fn confirm_person(has_session: bool, what: &str, word: &str) -> Result<(), String> {
    let terminal = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    if let Some(why) = not_a_person(
        has_session,
        |k| std::env::var_os(k).is_some_and(|v| !v.is_empty()),
        terminal,
    ) {
        return Err(format!("only you can {what}: {why}"));
    }
    print!("Type {word} to {what}: ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    if line.trim() == word {
        Ok(())
    } else {
        Err("not confirmed; nothing changed".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_grant_is_kept_per_repo_and_a_broken_file_is_an_error() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(load(d.path(), "a").unwrap(), None);
        let g = Grant {
            full: true,
            verify: vec!["cargo".into(), "test".into()],
            ..Grant::default()
        };
        save(d.path(), "a", &g).unwrap();
        save(d.path(), "b", &Grant::default()).unwrap();
        assert_eq!(load(d.path(), "a").unwrap(), Some(g));
        assert_eq!(load(d.path(), "c").unwrap(), None);
        std::fs::write(d.path().join(GRANT_FILE), "{").unwrap();
        assert!(load(d.path(), "a").is_err());
        assert!(save(d.path(), "a", &Grant::default()).is_err());
    }

    #[test]
    fn full_needs_every_limit_and_a_verify_command() {
        let m = Grant::default().missing();
        assert!(
            m.contains(&"verify") && m.contains(&"tokens-per-day"),
            "{m:?}"
        );
    }

    #[test]
    fn only_a_terminal_without_an_agent_is_a_person() {
        assert_eq!(not_a_person(false, |_| false, true), None);
        assert!(not_a_person(true, |_| false, true).is_some());
        assert!(not_a_person(false, |k| k == "CLAUDECODE", true).is_some());
        assert!(not_a_person(false, |k| k == "THRUST_HEADLESS", true).is_some());
        assert!(not_a_person(false, |_| false, false).is_some());
    }
}
