//! `thrust setup`: report the repo's stack, verify command, Claude assets, tool versions and
//! architecture summary with plugin recommendations (`--json` writes nothing); `--write` writes
//! `.thrust/settings.json`, `.thrust/architecture.md`, a starter `.thrust/structure.json` (only
//! where there is none) and the worker profile under `.thrust/worker` (`--force` over edited
//! files, `--skills` also `.claude/skills/self-test/SKILL.md` and
//! `.claude/skills/repo-architecture/SKILL.md`). Never opens or creates the board DB; no
//! network. The work is in [`crate::service::setup`].

use serde::Serialize;
use thrust_core::setup::{
    Approval, IntakeAnswers, IntakeQuestion, Mode, Recommendation, Settings, SetupReport,
    WorkerProfile, intake_questions, worker,
};
use thrust_core::structure::{self, STRUCTURE_FILE};

use crate::cli::*;
use crate::service::setup::{self, Written, workers_ok};

/// `thrust setup`'s parsed command line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::cli) struct SetupArgs {
    pub json: bool,
    pub write: bool,
    pub force: bool,
    pub skills: bool,
    /// Leave the intake questions out of the report (workers, headless runs).
    pub no_intake: bool,
    pub answers: IntakeAnswers,
}

impl SetupArgs {
    pub(in crate::cli) fn parse(a: &Args) -> Result<SetupArgs, CliError> {
        if a.pos.len() > 1 {
            return Err(usage(format!(
                "setup takes no arguments: {}",
                a.pos[1..].join(" ")
            )));
        }
        let write = a.has("write");
        for f in ["force", "skills"] {
            if a.has(f) && !write {
                return Err(usage(format!("--{f} needs --write")));
            }
        }
        let mode = match a.value("mode") {
            None => None,
            Some("shared") => Some(Mode::Shared),
            Some("worktree") => Some(Mode::Worktree),
            Some(m) => return Err(usage(format!("--mode is shared or worktree, not {m}"))),
        };
        let approval = match a.value("approval") {
            None => None,
            Some("auto") => Some(Approval::Auto),
            Some("manual") => Some(Approval::Manual),
            Some(v) => return Err(usage(format!("--approval is auto or manual, not {v}"))),
        };
        let workers = match a.value("workers") {
            None => None,
            Some(w) if workers_ok(w) => Some(w.to_owned()),
            Some(w) => {
                return Err(usage(format!(
                    "--workers is auto, auto:N, N (N > 0) or unlimited, not {w}"
                )));
            }
        };
        Ok(SetupArgs {
            json: a.has("json"),
            write,
            force: a.has("force"),
            skills: a.has("skills"),
            no_intake: a.has("no-intake"),
            answers: IntakeAnswers {
                mode,
                approval,
                workers,
            },
        })
    }
}

/// What `thrust setup --json` prints: the report, the recommendations, the intake questions
/// (none with `--no-intake`), the settings as `--write` writes them and, with `--write`, what
/// happened to each file.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SetupOut<'a> {
    report: &'a SetupReport,
    /// The repo tooling workers get: approved MCP servers, those left out, the plugin dir.
    worker_profile: &'a WorkerProfile,
    recommendations: &'a [Recommendation],
    intake: Vec<IntakeQuestion>,
    settings: &'a Settings,
    #[serde(skip_serializing_if = "Option::is_none")]
    written: Option<&'a [Written]>,
}

impl Cx {
    pub(in crate::cli) fn setup(&self, e: &Emit) -> Out {
        let args = SetupArgs::parse(&self.a)?;
        let g = setup::gather(&self.cwd)?;
        let settings = setup::settings(&g.root, &g.report, &args.answers);
        let written = if args.write {
            let mut files = vec![
                (
                    setup::SETTINGS_FILE,
                    setup::settings_json(&g.root, &settings),
                ),
                (setup::ARCH_FILE, g.architecture_md.clone()),
            ];
            if args.skills {
                // Rendered and linted before anything is written.
                files.extend(setup::render_skills(&g)?);
            }
            // The structure guide is the person's once it exists (even unreadable or a dangling
            // link): only a missing one is handed to the writer, so no run replaces it.
            if std::fs::symlink_metadata(g.root.join(STRUCTURE_FILE))
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            {
                files.push((STRUCTURE_FILE, structure::starter()));
            }
            // The worker profile last: an edited profile file is kept, never refused.
            files.extend(g.worker_files.iter().cloned());
            Some(setup::write_files(&g.root, &files, args.force)?)
        } else {
            None
        };
        let intake = if args.no_intake {
            Vec::new()
        } else {
            intake_questions()
        };
        let out = SetupOut {
            report: &g.report,
            worker_profile: &g.worker,
            recommendations: &g.recommendations,
            intake,
            settings: &settings,
            written: written.as_deref(),
        };
        e.ok(&out, || setup_text(&out))
    }
}

/// The text form. Our own words, the catalog (shipped with thrust) and the intake print as
/// they are; everything read from the repo or from a program's output goes in the untrusted
/// block.
fn setup_text(o: &SetupOut<'_>) -> String {
    let r = o.report;
    let yes = |b: bool| if b { "yes" } else { "no" };
    let mut lines = vec![
        format!(
            "setup: {} stack(s), verify command {}, {} plugin recommendation(s)",
            r.stacks.len(),
            if r.verify.is_some() {
                "found"
            } else {
                "not found"
            },
            o.recommendations.len()
        ),
        format!(
            "claude: {} agent(s), {} skill(s), {} MCP server(s), CLAUDE.md {}",
            r.claude.agents.len(),
            r.claude.skills.len(),
            r.claude.mcp_servers.len(),
            yes(r.claude.claude_md)
        ),
        match &r.architecture {
            Some(a) => format!(
                "architecture: {} files, {} module(s), {} contract(s), {} hotspot(s)",
                a.files,
                a.modules.len(),
                a.contracts.len(),
                a.hotspots.len()
            ),
            None => "architecture: no map".to_owned(),
        },
        format!(
            "tools: {}",
            if r.tools.is_empty() {
                "none found".to_owned()
            } else {
                r.tools.keys().cloned().collect::<Vec<_>>().join(", ")
            }
        ),
        format!(
            "settings: mode {}, approval {}",
            json_word(&o.settings.mode),
            json_word(&o.settings.approval)
        ),
        format!(
            "worker profile: {} repo MCP server(s) approved by the catalog, {} left out, plugin \
             dir {}",
            o.worker_profile.mcp_servers.len(),
            o.worker_profile.left_out.len(),
            if o.worker_profile.plugin_dir.is_some() {
                "found"
            } else {
                "not found"
            }
        ),
    ];

    let mut items = Vec::new();
    for s in &r.stacks {
        let root = if s.root.is_empty() { "." } else { &s.root };
        let mut item = format!("stack {} at {root}", s.name);
        if let Some(m) = &s.manager {
            item.push_str(&format!(" ({m})"));
        }
        if !s.frameworks.is_empty() {
            item.push_str(&format!(", frameworks: {}", s.frameworks.join(", ")));
        }
        items.push(item);
    }
    if let Some(v) = &r.verify {
        items.push(format!("verify: {}", v.join(" ")));
    }
    items.extend(r.claude.agents.iter().map(|a| format!("agent: {a}")));
    items.extend(r.claude.skills.iter().map(|s| format!("skill: {s}")));
    items.extend(
        r.claude
            .mcp_servers
            .iter()
            .map(|m| format!("MCP server: {m}")),
    );
    items.extend(r.tools.iter().map(|(k, v)| format!("tool {k}: {v}")));
    if let Some(a) = &r.architecture {
        items.extend(
            a.modules
                .iter()
                .map(|m| format!("module: {}", if m.is_empty() { "." } else { m.as_str() })),
        );
        items.extend(a.contracts.iter().map(|c| format!("contract: {c}")));
        items.extend(a.hotspots.iter().map(|h| format!("hotspot: {h}")));
    }
    let wp = o.worker_profile;
    items.extend(
        wp.mcp_servers
            .iter()
            .map(|m| format!("worker MCP server: {m}")),
    );
    items.extend(
        wp.left_out
            .iter()
            .map(|m| format!("worker MCP server left out (not in the catalog): {m}")),
    );
    if let Some(d) = &wp.plugin_dir {
        items.push(format!("worker plugin dir: {d}"));
    }
    items.push(format!("settings workers: {}", o.settings.workers));
    items.extend(r.warnings.iter().map(|w| format!("warning: {w}")));
    lines.push(untrusted(&items, Cap::ALL));

    if !o.recommendations.is_empty() {
        lines.push(
            "recommended plugins (thrust installs nothing; run one after you confirm it):"
                .to_owned(),
        );
        for rec in o.recommendations {
            lines.push(format!(
                "  {} ({}): {}",
                rec.name, rec.reason, rec.description
            ));
            lines.push(format!("    {}", rec.install.join(" ")));
            if let Some(w) = &rec.warning {
                lines.push(format!("    warning: {w}"));
            }
        }
    }
    if !o.intake.is_empty() {
        lines.push("intake (answer with --mode, --approval, --workers):".to_owned());
        for q in &o.intake {
            lines.push(format!(
                "  {}: {} [{}] default {}",
                q.id,
                q.question,
                q.options.join("|"),
                q.default
            ));
        }
    }
    match o.written {
        None => lines.push(format!(
            "nothing written; --write writes {}, {}, {} (only if there is none) and the worker \
             profile ({}, {}, {}) (--skills also {} and {})",
            setup::SETTINGS_FILE,
            setup::ARCH_FILE,
            STRUCTURE_FILE,
            worker::WORKER_MCP,
            worker::WORKER_CLAUDE_MD,
            worker::WORKER_PLUGIN,
            setup::SELF_TEST_SKILL,
            setup::ARCH_SKILL
        )),
        Some(w) => {
            lines.extend(
                w.iter()
                    .map(|f| format!("{}: {}", f.path, json_word(&f.action))),
            );
            let new_guide =
                |f: &&Written| f.path == STRUCTURE_FILE && json_word(&f.action) == "created";
            if w.iter().any(|f| new_guide(&f)) {
                lines.push(format!(
                    "Commit {STRUCTURE_FILE} to the target branch: the merge gate and the workers \
                     read it there."
                ));
            }
        }
    }
    lines.join("\n")
}

/// A unit enum's JSON name (`worktree`, `created`).
fn json_word(v: &impl Serialize) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    fn parse(a: &[&str]) -> Result<SetupArgs, CliError> {
        SetupArgs::parse(&Args::parse(&argv(a)).map_err(CliError::from)?)
    }

    // `setup --write --skills` end to end (it probes tools and writes files) is in
    // tests/cli_setup_skills.rs, which pins THRUST_CLAUDE_BIN for the spawned binary.

    #[test]
    fn setup_stub_args_parse() {
        let s = parse(&[
            "setup",
            "--json",
            "--write",
            "--force",
            "--skills",
            "--no-intake",
            "--mode",
            "shared",
            "--approval",
            "manual",
            "--workers",
            "auto:2",
        ])
        .unwrap();
        assert!(s.json && s.write && s.force && s.skills && s.no_intake);
        assert_eq!(
            s.answers,
            IntakeAnswers {
                mode: Some(Mode::Shared),
                approval: Some(Approval::Manual),
                workers: Some("auto:2".into()),
            }
        );
        assert_eq!(parse(&["setup"]).unwrap(), SetupArgs::default());
    }

    #[test]
    fn setup_stub_refuses_bad_args() {
        for (a, want) in [
            (&["setup", "--force"][..], "--force needs --write"),
            (&["setup", "--skills"], "--skills needs --write"),
            (&["setup", "now"], "setup takes no arguments: now"),
            (
                &["setup", "--mode", "x"],
                "--mode is shared or worktree, not x",
            ),
            (
                &["setup", "--approval", "x"],
                "--approval is auto or manual, not x",
            ),
            (
                &["setup", "--workers", "0"],
                "--workers is auto, auto:N, N (N > 0) or unlimited, not 0",
            ),
            (
                &["setup", "--workers", "auto:"],
                "--workers is auto, auto:N, N (N > 0) or unlimited, not auto:",
            ),
        ] {
            match parse(a) {
                Err(CliError::Usage(m)) => assert_eq!(m, want),
                other => panic!("{a:?}: {other:?}"),
            }
        }
    }
}
